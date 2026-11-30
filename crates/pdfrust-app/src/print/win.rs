//! Windows printing through raw Win32 calls: the system print dialog
//! (`PrintDlgExW`: printer, its properties, copies, collation, page range
//! including "current page"), and a printer device context that takes the
//! bands with `StretchDIBits` between `StartDoc`/`StartPage`/`EndPage`/`EndDoc`.
//!
//! * The dialog runs on the print thread, owned by a hidden window of that
//!   thread (a cross-thread owner would attach the two threads' input
//!   queues and let either one hang the other); the application covers its
//!   window meanwhile and can raise or close the dialog
//!   ([`raise_thread_windows`], [`close_thread_windows`]).
//! * Every GDI call is checked; a failure abandons the job (`AbortDoc`) so
//!   no half-written job is left in the spooler.
//! * The printer's own settings (`DEVMODE`) are kept: copies and collation
//!   go to the driver when it can make them (duplex and stapling stay
//!   right), grayscale asks it for monochrome, and the paper is turned per
//!   page with `ResetDCW` for mixed orientations (not in duplex jobs).

#![allow(clippy::upper_case_acronyms, non_snake_case)]

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use super::device::{band_dest, Target};
use super::layout::{Paper, Placement};
use super::range::PageSel;
use super::raster::Band;
use super::{text, PrintError};

type HANDLE = isize;
type HDC = isize;
type HWND = isize;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PRINTPAGERANGE {
    nFromPage: u32,
    nToPage: u32,
}

#[repr(C)]
struct PRINTDLGEXW {
    lStructSize: u32,
    hwndOwner: HANDLE,
    hDevMode: HANDLE,
    hDevNames: HANDLE,
    hDC: HDC,
    Flags: u32,
    Flags2: u32,
    ExclusionFlags: u32,
    nPageRanges: u32,
    nMaxPageRanges: u32,
    lpPageRanges: *mut PRINTPAGERANGE,
    nMinPage: u32,
    nMaxPage: u32,
    nCopies: u32,
    hInstance: HANDLE,
    lpPrintTemplateName: *const u16,
    lpCallback: *mut c_void,
    nPropertyPages: u32,
    lphPropertyPages: *mut c_void,
    nStartPage: u32,
    dwResultAction: u32,
}

#[repr(C)]
struct DOCINFOW {
    cbSize: i32,
    lpszDocName: *const u16,
    lpszOutput: *const u16,
    lpszDatatype: *const u16,
    fwType: u32,
}

#[repr(C)]
struct BITMAPINFOHEADER {
    biSize: u32,
    biWidth: i32,
    biHeight: i32,
    biPlanes: u16,
    biBitCount: u16,
    biCompression: u32,
    biSizeImage: u32,
    biXPelsPerMeter: i32,
    biYPelsPerMeter: i32,
    biClrUsed: u32,
    biClrImportant: u32,
}

#[repr(C)]
#[derive(Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "comdlg32")]
extern "system" {
    fn PrintDlgExW(p: *mut PRINTDLGEXW) -> i32;
    fn CommDlgExtendedError() -> u32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateDCW(driver: *const u16, device: *const u16, port: *const u16, devmode: *const c_void) -> HDC;
    fn CreateICW(driver: *const u16, device: *const u16, port: *const u16, devmode: *const c_void) -> HDC;
    fn ResetDCW(hdc: HDC, devmode: *const c_void) -> HDC;
    fn DeleteDC(hdc: HDC) -> i32;
    fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
    fn StartDocW(hdc: HDC, di: *const DOCINFOW) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
    fn AbortDoc(hdc: HDC) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn SetStretchBltMode(hdc: HDC, mode: i32) -> i32;
    fn SetBrushOrgEx(hdc: HDC, x: i32, y: i32, old: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn StretchDIBits(
        hdc: HDC,
        xd: i32,
        yd: i32,
        wd: i32,
        hd: i32,
        xs: i32,
        ys: i32,
        ws: i32,
        hs: i32,
        bits: *const c_void,
        info: *const BITMAPINFOHEADER,
        usage: u32,
        rop: u32,
    ) -> i32;
}

#[link(name = "winspool")]
extern "system" {
    fn DeviceCapabilitiesW(device: *const u16, port: *const u16, cap: u16, output: *mut u16, devmode: *const c_void) -> i32;
    fn GetDefaultPrinterW(buffer: *mut u16, size: *mut u32) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: HANDLE,
        instance: HANDLE,
        param: *const c_void,
    ) -> HWND;
    fn DestroyWindow(hwnd: HWND) -> i32;
    fn GetWindowRect(hwnd: HWND, r: *mut RECT) -> i32;
    fn EnumThreadWindows(thread: u32, f: extern "system" fn(HWND, isize) -> i32, l: isize) -> i32;
    fn IsWindowVisible(hwnd: HWND) -> i32;
    fn IsWindowEnabled(hwnd: HWND) -> i32;
    fn PostMessageW(hwnd: HWND, msg: u32, w: usize, l: isize) -> i32;
    fn SetForegroundWindow(hwnd: HWND) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> HANDLE;
    fn GlobalLock(h: HANDLE) -> *mut c_void;
    fn GlobalUnlock(h: HANDLE) -> i32;
    fn GlobalFree(h: HANDLE) -> HANDLE;
    fn GlobalSize(h: HANDLE) -> usize;
    fn GetLastError() -> u32;
    fn GetCurrentThreadId() -> u32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> i32;
    fn CoUninitialize();
}

const PD_PAGENUMS: u32 = 0x2;
const PD_NOSELECTION: u32 = 0x4;
const PD_COLLATE: u32 = 0x10;
const PD_RETURNDC: u32 = 0x100;
const PD_HIDEPRINTTOFILE: u32 = 0x10_0000;
const PD_CURRENTPAGE: u32 = 0x40_0000;
const START_PAGE_GENERAL: u32 = 0xFFFF_FFFF;
const PD_RESULT_PRINT: u32 = 1;
const PDERR_NODEFAULTPRN: u32 = 0x1008;
const COINIT_APARTMENTTHREADED: u32 = 0x2;

const HORZRES: i32 = 8;
const VERTRES: i32 = 10;
const LOGPIXELSX: i32 = 88;
const LOGPIXELSY: i32 = 90;
const PHYSICALWIDTH: i32 = 110;
const PHYSICALHEIGHT: i32 = 111;
const PHYSICALOFFSETX: i32 = 112;
const PHYSICALOFFSETY: i32 = 113;
const COLORONCOLOR: i32 = 3;
const HALFTONE: i32 = 4;
const DIB_RGB_COLORS: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const GDI_ERROR: i32 = -1;
const ERROR_CANCELLED: u32 = 1223;
const ERROR_PRINT_CANCELLED: u32 = 63;
/// `EndPage`/`StartPage` results: the user deleted the job in the spooler.
const SP_USERABORT: i32 = -3;
const SP_APPABORT: i32 = -2;

const DC_DUPLEX: u16 = 7;
const DC_COPIES: u16 = 18;
const DC_COLLATE: u16 = 22;

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOOLWINDOW: u32 = 0x80;
const WM_CLOSE: u32 = 0x10;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The NUL-terminated string at `at` of `block`, never reading past it.
fn wide_at(block: &[u16], at: usize) -> Option<String> {
    let s = block.get(at..)?;
    let n = s.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&s[..n]))
}

/// The driver, device and port names of a `DEVNAMES` block (offsets in
/// characters from its start). `None` for a malformed block.
pub fn parse_devnames(block: &[u16]) -> Option<(String, String, String)> {
    if block.len() < 4 {
        return None;
    }
    let (d, n, o) = (block[0] as usize, block[1] as usize, block[2] as usize);
    // The strings follow the four header words.
    if d < 4 || n < 4 || o < 4 {
        return None;
    }
    Some((wide_at(block, d)?, wide_at(block, n)?, wide_at(block, o).unwrap_or_default()))
}

/// The bytes of a global memory block, bounded by `GlobalSize`.
fn global_bytes(h: HANDLE) -> Option<Vec<u8>> {
    if h == 0 {
        return None;
    }
    // SAFETY: `h` is a global memory handle the dialog allocated; at most
    // `GlobalSize(h)` bytes are read while it is locked.
    unsafe {
        let size = GlobalSize(h);
        if size == 0 {
            return None;
        }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, size).to_vec();
        GlobalUnlock(h);
        Some(v)
    }
}

/// A copy of a printer's `DEVMODEW` (with the driver's private part), as
/// the dialog left it.
#[derive(Clone)]
pub struct DevMode {
    /// 4-byte aligned storage of `len` bytes.
    words: Vec<u32>,
    len: usize,
}

const DM_ORIENTATION: u32 = 0x1;
const DM_COPIES: u32 = 0x100;
const DM_COLOR: u32 = 0x800;
const DM_DUPLEX: u32 = 0x1000;
const DM_COLLATE: u32 = 0x8000;
const OFF_SIZE: usize = 68;
const OFF_DRIVER_EXTRA: usize = 70;
const OFF_FIELDS: usize = 72;
const OFF_ORIENTATION: usize = 76;
const OFF_COPIES: usize = 86;
const OFF_COLOR: usize = 92;
const OFF_DUPLEX: usize = 94;
const OFF_COLLATE: usize = 100;

impl DevMode {
    /// From the bytes of a `DEVMODEW` block; `None` when its own sizes do
    /// not fit in it.
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < OFF_FIELDS + 4 {
            return None;
        }
        let size = u16::from_le_bytes([b[OFF_SIZE], b[OFF_SIZE + 1]]) as usize;
        let extra = u16::from_le_bytes([b[OFF_DRIVER_EXTRA], b[OFF_DRIVER_EXTRA + 1]]) as usize;
        let len = size + extra;
        if size < OFF_FIELDS + 4 || len > b.len() {
            return None;
        }
        let mut words = vec![0u32; len.div_ceil(4)];
        for (i, &byte) in b[..len].iter().enumerate() {
            words[i / 4] |= (byte as u32) << (8 * (i % 4));
        }
        Some(DevMode { words, len })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `words` holds at least `len` bytes.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr() as *const u8, self.len) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `bytes`.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr() as *mut u8, self.len) }
    }

    fn public_size(&self) -> usize {
        let b = self.bytes();
        u16::from_le_bytes([b[OFF_SIZE], b[OFF_SIZE + 1]]) as usize
    }

    pub fn fields(&self) -> u32 {
        let b = self.bytes();
        u32::from_le_bytes([b[OFF_FIELDS], b[OFF_FIELDS + 1], b[OFF_FIELDS + 2], b[OFF_FIELDS + 3]])
    }

    fn set_fields(&mut self, f: u32) {
        self.bytes_mut()[OFF_FIELDS..OFF_FIELDS + 4].copy_from_slice(&f.to_le_bytes());
    }

    /// A short field, if the driver has it (`field` set and inside the
    /// public part).
    pub fn get(&self, off: usize, field: u32) -> Option<i16> {
        if self.fields() & field == 0 || off + 2 > self.public_size() {
            return None;
        }
        let b = self.bytes();
        Some(i16::from_le_bytes([b[off], b[off + 1]]))
    }

    /// Set a short field (and its flag); false when the structure is too
    /// small for it.
    pub fn set(&mut self, off: usize, field: u32, v: i16) -> bool {
        if off + 2 > self.public_size() {
            return false;
        }
        self.bytes_mut()[off..off + 2].copy_from_slice(&v.to_le_bytes());
        let f = self.fields() | field;
        self.set_fields(f);
        true
    }

    pub fn duplex(&self) -> bool {
        self.get(OFF_DUPLEX, DM_DUPLEX).is_some_and(|d| d > 1)
    }

    /// A bare `DEVMODEW` (no driver part) for the printer `name` asking for
    /// `duplex` (`DMDUP_*`): what the print dialog starts with. `None` when
    /// the name does not fit its 32 characters (the dialog would not find
    /// the printer by it).
    pub fn initial(name: &str, duplex: i16) -> Option<Self> {
        const SIZE: usize = 220;
        const DM_SPECVERSION: u16 = 0x0401;
        let units: Vec<u16> = name.encode_utf16().collect();
        if units.is_empty() || units.len() >= 32 {
            return None;
        }
        let mut b = vec![0u8; SIZE];
        for (i, u) in units.iter().enumerate() {
            b[2 * i..2 * i + 2].copy_from_slice(&u.to_le_bytes());
        }
        b[64..66].copy_from_slice(&DM_SPECVERSION.to_le_bytes());
        b[OFF_SIZE..OFF_SIZE + 2].copy_from_slice(&(SIZE as u16).to_le_bytes());
        let mut dm = DevMode::from_bytes(&b)?;
        dm.set(OFF_DUPLEX, DM_DUPLEX, duplex).then_some(dm)
    }

    pub fn landscape(&self) -> Option<bool> {
        self.get(OFF_ORIENTATION, DM_ORIENTATION).map(|o| o == 2)
    }

    fn ptr(&self) -> *const c_void {
        self.words.as_ptr() as *const c_void
    }
}

/// COM for the calling thread (the print dialog needs it) for as long as
/// this lives.
pub struct Com(bool);

impl Com {
    pub fn init() -> Self {
        // SAFETY: plain call; S_OK/S_FALSE (>= 0) must be balanced by
        // CoUninitialize on this thread, which Drop does.
        Com(unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED) } >= 0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx of this thread.
            unsafe { CoUninitialize() }
        }
    }
}

/// The calling thread's id (to find its windows from another thread).
pub fn current_thread_id() -> u32 {
    // SAFETY: plain call.
    unsafe { GetCurrentThreadId() }
}

extern "system" fn collect_window(hwnd: HWND, l: isize) -> i32 {
    // SAFETY: `l` is the `Vec` passed by `thread_windows`, alive for the
    // whole enumeration.
    let v = unsafe { &mut *(l as *mut Vec<HWND>) };
    // SAFETY: plain calls on a window handle the system just gave.
    if unsafe { IsWindowVisible(hwnd) } != 0 {
        v.push(hwnd);
    }
    1
}

fn thread_windows(thread: u32) -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    if thread != 0 {
        // SAFETY: the callback only touches `v`, which outlives the call.
        unsafe { EnumThreadWindows(thread, collect_window, &mut v as *mut Vec<HWND> as isize) };
    }
    v
}

/// Close the print thread's dialogs (as their Cancel would). True if there
/// were any.
pub fn close_thread_windows(thread: u32) -> bool {
    let w = thread_windows(thread);
    for &h in w.iter().rev() {
        // SAFETY: posting to a window of another thread of this process.
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
    !w.is_empty()
}

/// Bring the print thread's dialog (the one taking input) to the front.
pub fn raise_thread_windows(thread: u32) {
    let w = thread_windows(thread);
    // SAFETY: plain calls on windows of this process.
    unsafe {
        if let Some(&h) = w.iter().find(|&&h| IsWindowEnabled(h) != 0).or(w.first()) {
            SetForegroundWindow(h);
        }
    }
}

/// A hidden window of the calling thread, over the middle of `near`, to
/// own the print dialog (which wants an owner and centres on it).
struct HiddenOwner(HWND);

impl HiddenOwner {
    fn new(near: HWND) -> Self {
        let mut r = RECT::default();
        // SAFETY: reading another window's rectangle; a 0 or stale handle
        // just fails.
        let ok = near != 0 && unsafe { GetWindowRect(near, &mut r) } != 0;
        let (x, y) = if ok { ((r.left + r.right) / 2, (r.top + r.bottom) / 3) } else { (200, 200) };
        let class = wide("STATIC");
        let name = wide("Velor");
        // SAFETY: a system window class; no parent.
        let h = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), name.as_ptr(), WS_POPUP, x, y, 0, 0, 0, 0, 0, null()) };
        HiddenOwner(h)
    }
}

impl Drop for HiddenOwner {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: our own window, on this thread.
            unsafe { DestroyWindow(self.0) };
        }
    }
}

/// What the user chose in the print dialog.
pub struct Choice {
    pub printer: Printer,
    pub pages: PageSel,
    pub copies: u32,
    pub collate: bool,
}

/// Show the system print dialog on the calling thread, over the window
/// `near`. `Ok(None)`: the user cancelled.
#[allow(dead_code)]
pub fn print_dialog(near: HWND, page_count: usize, current: usize) -> Result<Option<Choice>, PrintError> {
    print_dialog_with(near, page_count, current, 1, &[], None)
}

/// The default printer's name.
fn default_printer() -> Option<String> {
    let mut len = 0u32;
    // SAFETY: the first call asks for the size; the second fills `buf`.
    unsafe {
        GetDefaultPrinterW(null_mut(), &mut len);
        if len == 0 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if GetDefaultPrinterW(buf.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// A movable global block with a DEVMODE for the print dialog asking for
/// `duplex` on the default printer, when its driver can print both sides
/// (`DeviceCapabilities(DC_DUPLEX)`); 0 otherwise (the printer's own
/// setting stays). The dialog owns the block afterwards.
fn duplex_devmode(duplex: i16) -> HANDLE {
    const GMEM_MOVEABLE_ZEROINIT: u32 = 0x0002 | 0x0040;
    let Some(name) = default_printer() else { return 0 };
    let device = wide(&name);
    // SAFETY: a NUL-terminated name; no output buffer, no DEVMODE.
    let can = unsafe { DeviceCapabilitiesW(device.as_ptr(), null(), DC_DUPLEX, null_mut(), null()) };
    if can != 1 {
        return 0;
    }
    let Some(dm) = DevMode::initial(&name, duplex) else { return 0 };
    let b = dm.bytes();
    // SAFETY: a new block of `b.len()` bytes, written while locked.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE_ZEROINIT, b.len());
        if h == 0 {
            return 0;
        }
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            GlobalFree(h);
            return 0;
        }
        std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
        GlobalUnlock(h);
        h
    }
}

/// [`print_dialog`] starting with `copies` and the page ranges `initial`
/// (1-based, inclusive; empty: all pages), the document's own print
/// defaults (`print::DocDefaults`), which the user can change.
/// `duplex`: the document's `/Duplex` as `DMDUP_*`, set as the dialog's
/// starting value where the default printer can print both sides.
pub fn print_dialog_with(
    near: HWND,
    page_count: usize,
    current: usize,
    copies: u32,
    initial: &[(u32, u32)],
    duplex: Option<i16>,
) -> Result<Option<Choice>, PrintError> {
    let owner = HiddenOwner::new(near);
    if owner.0 == 0 {
        return Err(PrintError::Failed(crate::l10n::Text::fill(text::T::ErrDialog, &[&"owner"])));
    }
    let mut ranges = [PRINTPAGERANGE::default(); 64];
    let n = page_count.clamp(1, u32::MAX as usize) as u32;
    ranges[0] = PRINTPAGERANGE { nFromPage: 1, nToPage: n };
    let given: Vec<(u32, u32)> = initial.iter().filter(|r| r.0 >= 1 && r.0 <= r.1 && r.1 <= n).take(ranges.len()).copied().collect();
    for (k, r) in given.iter().enumerate() {
        ranges[k] = PRINTPAGERANGE { nFromPage: r.0, nToPage: r.1 };
    }
    let mut pd = PRINTDLGEXW {
        lStructSize: std::mem::size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner.0,
        hDevMode: duplex.map_or(0, duplex_devmode),
        hDevNames: 0,
        hDC: 0,
        // Without PD_USEDEVMODECOPIESANDCOLLATE the dialog reports copies
        // and collation to us (and sets the driver's to 1) on every
        // printer; `Printer::driver_copies` hands them back to drivers
        // that make copies themselves.
        Flags: PD_RETURNDC | PD_NOSELECTION | PD_HIDEPRINTTOFILE | if given.is_empty() { 0 } else { PD_PAGENUMS },
        Flags2: 0,
        ExclusionFlags: 0,
        nPageRanges: given.len() as u32,
        nMaxPageRanges: ranges.len() as u32,
        lpPageRanges: ranges.as_mut_ptr(),
        nMinPage: 1,
        nMaxPage: n,
        nCopies: copies.clamp(1, 999),
        hInstance: 0,
        lpPrintTemplateName: null(),
        lpCallback: null_mut(),
        nPropertyPages: 0,
        lphPropertyPages: null_mut(),
        nStartPage: START_PAGE_GENERAL,
        dwResultAction: 0,
    };
    // SAFETY: `pd` is fully initialized and `ranges` outlives the call.
    let hr = unsafe { PrintDlgExW(&mut pd) };
    drop(owner);
    // Copied out, bounded by their sizes, then freed.
    let names = global_bytes(pd.hDevNames).map(|b| b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<u16>>());
    let devmode = global_bytes(pd.hDevMode).and_then(|b| DevMode::from_bytes(&b));
    // SAFETY: handles the dialog allocated for us (or 0, which is skipped).
    unsafe {
        if pd.hDevMode != 0 {
            GlobalFree(pd.hDevMode);
        }
        if pd.hDevNames != 0 {
            GlobalFree(pd.hDevNames);
        }
    }
    let delete_dc = |hdc: HDC| {
        if hdc != 0 {
            // SAFETY: the DC the dialog created.
            unsafe { DeleteDC(hdc) };
        }
    };
    if hr < 0 {
        // SAFETY: plain call.
        let ext = unsafe { CommDlgExtendedError() };
        delete_dc(pd.hDC);
        return Err(PrintError::Failed(if ext == PDERR_NODEFAULTPRN {
            crate::l10n::Text::get(text::T::ErrNoPrinter).to_owned()
        } else {
            crate::l10n::Text::fill(text::T::ErrDialog, &[&format!("{:#x}/{ext:#x}", hr as u32)])
        }));
    }
    let (_, name, port) = names.as_deref().and_then(parse_devnames).unwrap_or_default();
    if pd.dwResultAction != PD_RESULT_PRINT {
        delete_dc(pd.hDC);
        return Ok(None);
    }
    if pd.hDC == 0 {
        return Err(PrintError::Failed(crate::l10n::Text::fill(text::T::ErrOpenPrinter, &[&name])));
    }
    let pages = if pd.Flags & PD_CURRENTPAGE != 0 {
        PageSel::Current(current)
    } else if pd.Flags & PD_PAGENUMS != 0 && pd.nPageRanges > 0 {
        PageSel::Ranges(ranges[..pd.nPageRanges.min(64) as usize].iter().map(|r| (r.nFromPage, r.nToPage)).collect())
    } else {
        PageSel::All
    };
    Ok(Some(Choice {
        printer: Printer { hdc: pd.hDC, name, port, doc: false, devmode },
        pages,
        copies: pd.nCopies.max(1),
        collate: pd.Flags & PD_COLLATE != 0,
    }))
}

/// The default printer's sheet (for previews before a printer is chosen).
pub fn default_paper() -> Option<Paper> {
    let mut len = 0u32;
    // SAFETY: the first call asks for the size; the second fills `buf`.
    unsafe {
        GetDefaultPrinterW(null_mut(), &mut len);
        if len == 0 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if GetDefaultPrinterW(buf.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        let driver = wide("WINSPOOL");
        let ic = CreateICW(driver.as_ptr(), buf.as_ptr(), null(), null());
        if ic == 0 {
            return None;
        }
        let p = caps(ic);
        DeleteDC(ic);
        (p.printable.0 > 0 && p.printable.1 > 0).then_some(p)
    }
}

/// # Safety
/// `hdc` is a valid printer DC or IC.
unsafe fn caps(hdc: HDC) -> Paper {
    // SAFETY: the caller's.
    let cap = |i| unsafe { GetDeviceCaps(hdc, i) };
    Paper {
        dpi: (cap(LOGPIXELSX).max(1) as f64, cap(LOGPIXELSY).max(1) as f64),
        size: (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT)),
        offset: (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)),
        printable: (cap(HORZRES), cap(VERTRES)),
    }
}

/// A printer device context.
pub struct Printer {
    hdc: HDC,
    pub name: String,
    port: String,
    doc: bool,
    devmode: Option<DevMode>,
}

// SAFETY: the DC is used by one thread at a time (the print thread owns it).
unsafe impl Send for Printer {}

impl Printer {
    /// Open the printer `name` with its default settings (no dialog).
    pub fn open(name: &str) -> Result<Self, PrintError> {
        let (driver, device) = (wide("WINSPOOL"), wide(name));
        // SAFETY: NUL-terminated strings; no DEVMODE (the printer's defaults).
        let hdc = unsafe { CreateDCW(driver.as_ptr(), device.as_ptr(), null(), null()) };
        if hdc == 0 {
            return Err(PrintError::Failed(crate::l10n::Text::fill(text::T::ErrOpenPrinter, &[&name])));
        }
        Ok(Printer { hdc, name: name.to_owned(), port: String::new(), doc: false, devmode: None })
    }

    /// The job prints on both sides of the sheet.
    pub fn duplex(&self) -> bool {
        self.devmode.as_ref().is_some_and(|d| d.duplex())
    }

    fn capability(&self, cap: u16) -> i32 {
        let Some(dm) = &self.devmode else { return -1 };
        let (device, port) = (wide(&self.name), wide(&self.port));
        // SAFETY: NUL-terminated strings, a complete DEVMODE; no output
        // buffer for these two capabilities.
        unsafe { DeviceCapabilitiesW(device.as_ptr(), if self.port.is_empty() { null() } else { port.as_ptr() }, cap, null_mut(), dm.ptr()) }
    }

    /// Apply a changed DEVMODE to the DC (between pages only).
    fn reset(&mut self, dm: DevMode) -> bool {
        // SAFETY: valid DC, complete DEVMODE.
        let ok = unsafe { ResetDCW(self.hdc, dm.ptr()) } != 0;
        if ok {
            self.devmode = Some(dm);
        }
        ok
    }

    /// Let the driver make `copies` (collated or not) when it can: true if
    /// it does; else the program makes them.
    pub fn driver_copies(&mut self, copies: u32, collate: bool) -> bool {
        if copies <= 1 {
            return true;
        }
        let Some(dm) = self.devmode.clone() else { return false };
        let max = self.capability(DC_COPIES);
        let can_collate = self.capability(DC_COLLATE) == 1;
        if max < copies as i32 || copies > i16::MAX as u32 || (collate && !can_collate) {
            return false;
        }
        let mut dm = dm;
        if !dm.set(OFF_COPIES, DM_COPIES, copies as i16) {
            return false;
        }
        if can_collate {
            dm.set(OFF_COLLATE, DM_COLLATE, collate as i16);
        }
        let ok = self.reset(dm);
        log::info!("print: {copies} copies by the driver: {ok}");
        ok
    }

    /// Ask the driver for monochrome output, where it has the setting.
    pub fn monochrome(&mut self) {
        let Some(dm) = self.devmode.clone() else { return };
        if dm.get(OFF_COLOR, DM_COLOR).is_none_or(|c| c == 1) {
            return;
        }
        let mut dm = dm;
        dm.set(OFF_COLOR, DM_COLOR, 1);
        self.reset(dm);
    }

    /// Start the print job `title`; with `output` the driver writes the job
    /// to that file (e.g. "Microsoft Print to PDF" without asking).
    pub fn start_doc(&mut self, title: &str, output: Option<&Path>) -> Result<(), PrintError> {
        let title = wide(title);
        let out = output.map(|p| wide(&p.to_string_lossy()));
        let di = DOCINFOW {
            cbSize: std::mem::size_of::<DOCINFOW>() as i32,
            lpszDocName: title.as_ptr(),
            lpszOutput: out.as_ref().map_or(null(), |o| o.as_ptr()),
            lpszDatatype: null(),
            fwType: 0,
        };
        // SAFETY: valid DC and DOCINFOW with strings that outlive the call.
        let id = unsafe { StartDocW(self.hdc, &di) };
        if id <= 0 {
            return Err(self.failure(id));
        }
        self.doc = true;
        Ok(())
    }

    pub fn end_doc(&mut self) -> Result<(), PrintError> {
        // SAFETY: valid DC with a started document.
        let r = unsafe { EndDoc(self.hdc) };
        if r <= 0 {
            let e = self.failure(r);
            self.abort();
            return Err(e);
        }
        self.doc = false;
        Ok(())
    }

    /// Abandon the job: the spooler deletes what was sent of it.
    pub fn abort(&mut self) {
        if self.doc {
            self.doc = false;
            // SAFETY: valid DC with a started document.
            let r = unsafe { AbortDoc(self.hdc) };
            log::info!("print: job aborted ({r})");
        }
    }

    /// The error of a failed call (`r` its result): the user cancelling
    /// (e.g. the "Save as" of a print-to-file driver, or deleting the job in
    /// the queue) or the printer refusing.
    fn failure(&self, r: i32) -> PrintError {
        // SAFETY: plain call.
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED || code == ERROR_PRINT_CANCELLED || r == SP_USERABORT || r == SP_APPABORT {
            PrintError::Cancelled
        } else {
            PrintError::Failed(crate::l10n::Text::fill(text::T::ErrPrinterRefused, &[&self.name, &format!("{code} / {r}")]))
        }
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        // An unfinished document is abandoned, never left half spooled.
        self.abort();
        // SAFETY: the DC is ours.
        unsafe { DeleteDC(self.hdc) };
    }
}

impl Target for Printer {
    fn paper(&self) -> Paper {
        // SAFETY: valid DC.
        unsafe { caps(self.hdc) }
    }

    fn begin_page(&mut self) -> Result<(), PrintError> {
        // SAFETY: valid DC with a started document.
        let r = unsafe { StartPage(self.hdc) };
        if r <= 0 {
            return Err(self.failure(r));
        }
        Ok(())
    }

    fn band(&mut self, p: &Placement, band: &Band) -> Result<(), PrintError> {
        let (x0, y0, x1, y1) = band_dest(p, band);
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        // 1:1 needs no filtering; a stretched raster is filtered (nearest
        // pixel would make text jagged). Set for every band: some drivers
        // reset the mode at each page.
        let mode = if p.one_to_one() { COLORONCOLOR } else { HALFTONE };
        // SAFETY: valid DC.
        unsafe {
            if SetStretchBltMode(self.hdc, mode) == 0 {
                log::warn!("print: SetStretchBltMode({mode}) failed");
            }
            if mode == HALFTONE {
                // Required after choosing HALFTONE.
                SetBrushOrgEx(self.hdc, 0, 0, null_mut());
            }
        }
        let dib = band.dib;
        let info = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: band.width as i32,
            biHeight: band.rows as i32,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: 0,
            biSizeImage: dib.len() as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        // SAFETY: `dib` holds `rows` bottom-up rows of `width` 24-bit pixels
        // as `info` describes.
        let lines = unsafe {
            StretchDIBits(
                self.hdc,
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                0,
                0,
                band.width as i32,
                band.rows as i32,
                dib.as_ptr() as *const c_void,
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        // 0: nothing drawn; GDI_ERROR: the driver refused the bitmap.
        if lines == 0 || lines == GDI_ERROR {
            return Err(self.failure(lines));
        }
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), PrintError> {
        // SAFETY: valid DC with a started page.
        let r = unsafe { EndPage(self.hdc) };
        if r <= 0 {
            return Err(self.failure(r));
        }
        Ok(())
    }

    fn can_switch_orientation(&self) -> bool {
        self.devmode.as_ref().is_some_and(|d| d.landscape().is_some() && !d.duplex())
    }

    fn gdi(&mut self) -> Option<isize> {
        Some(self.hdc)
    }

    fn set_orientation(&mut self, landscape: bool) -> Result<(), PrintError> {
        let Some(mut dm) = self.devmode.clone() else { return Ok(()) };
        if dm.landscape() == Some(landscape) {
            return Ok(());
        }
        dm.set(OFF_ORIENTATION, DM_ORIENTATION, if landscape { 2 } else { 1 });
        // A driver that refuses keeps its paper; the page is then turned
        // instead (the placement sees the paper unchanged).
        if !self.reset(dm) {
            log::warn!("print: the driver did not turn the paper");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_win64() {
        if cfg!(target_pointer_width = "64") {
            assert_eq!(std::mem::size_of::<PRINTDLGEXW>(), 136);
            assert_eq!(std::mem::size_of::<DOCINFOW>(), 40);
        }
        assert_eq!(std::mem::size_of::<BITMAPINFOHEADER>(), 40);
    }

    #[test]
    fn the_dialog_starts_with_the_documents_duplex() {
        let dm = DevMode::initial("Ured HP", 2).unwrap();
        assert!(dm.duplex(), "both sides");
        assert_eq!(dm.get(OFF_DUPLEX, DM_DUPLEX), Some(2));
        assert_eq!(dm.fields(), DM_DUPLEX, "nothing else asked");
        assert_eq!(dm.bytes().len(), 220);
        assert_eq!(&dm.bytes()[..4], &[b'U', 0, b'r', 0]);
        assert!(!DevMode::initial("Ured HP", 1).unwrap().duplex());
        assert!(DevMode::initial(&"x".repeat(32), 2).is_none(), "too long a name for dmDeviceName");
        assert!(DevMode::initial("", 2).is_none());
    }

    fn devnames(driver: &str, device: &str, port: &str) -> Vec<u16> {
        let mut v = vec![0u16; 4];
        v[0] = v.len() as u16;
        v.extend(driver.encode_utf16().chain([0]));
        v[1] = v.len() as u16;
        v.extend(device.encode_utf16().chain([0]));
        v[2] = v.len() as u16;
        v.extend(port.encode_utf16().chain([0]));
        v
    }

    #[test]
    fn devnames_are_read_within_the_block() {
        let b = devnames("winspool", "HP LaserJet", "USB001");
        assert_eq!(parse_devnames(&b), Some(("winspool".into(), "HP LaserJet".into(), "USB001".into())));
        // An offset past the end, a string without its NUL, a header
        // pointing into itself, a short block: rejected, never read past.
        let mut bad = b.clone();
        bad[1] = 500;
        assert_eq!(parse_devnames(&bad), None);
        let cut = &b[..b.len() - 1];
        assert_eq!(parse_devnames(cut).map(|t| t.2), Some(String::new()), "the port is optional");
        let cut = &b[..b[2] as usize - 2];
        assert_eq!(parse_devnames(cut), None, "the device name has no NUL");
        let mut own = b.clone();
        own[1] = 1;
        assert_eq!(parse_devnames(&own), None);
        assert_eq!(parse_devnames(&[4, 4]), None);
    }

    fn devmode(size: u16, extra: u16, fields: u32) -> Vec<u8> {
        let mut b = vec![0u8; size as usize + extra as usize];
        b[OFF_SIZE..OFF_SIZE + 2].copy_from_slice(&size.to_le_bytes());
        b[OFF_DRIVER_EXTRA..OFF_DRIVER_EXTRA + 2].copy_from_slice(&extra.to_le_bytes());
        b[OFF_FIELDS..OFF_FIELDS + 4].copy_from_slice(&fields.to_le_bytes());
        b
    }

    #[test]
    fn devmode_fields_are_bounded() {
        let mut b = devmode(220, 16, DM_ORIENTATION | DM_DUPLEX);
        b[OFF_ORIENTATION] = 2;
        b[OFF_DUPLEX] = 2;
        let mut dm = DevMode::from_bytes(&b).unwrap();
        assert_eq!(dm.landscape(), Some(true));
        assert!(dm.duplex());
        assert_eq!(dm.get(OFF_COPIES, DM_COPIES), None, "the driver does not have the field");
        assert!(dm.set(OFF_COPIES, DM_COPIES, 3));
        assert_eq!(dm.get(OFF_COPIES, DM_COPIES), Some(3));
        assert_eq!(dm.fields() & DM_COPIES, DM_COPIES);
        assert_eq!(dm.bytes().len(), 236, "the driver's private part is kept");
        // Too short for collation (an old, small DEVMODE).
        let mut small = DevMode::from_bytes(&devmode(96, 0, 0)).unwrap();
        assert!(!small.set(OFF_COLLATE, DM_COLLATE, 1));
        // Sizes that do not fit the block.
        assert!(DevMode::from_bytes(&devmode(220, 16, 0)[..200]).is_none());
        assert!(DevMode::from_bytes(&[0u8; 40]).is_none());
    }
}
