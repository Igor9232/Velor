//! Loads the built `pdfrust_shell.dll` into this process the way a shell
//! host does (LoadLibrary -> DllGetClassObject -> IClassFactory ->
//! CreateInstance) and drives both classes through their COM interfaces
//! with in-memory streams (`SHCreateMemStream`) of the test PDFs. Nothing
//! is registered: the class objects are asked for directly.
#![cfg(windows)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;

type HRESULT = i32;
type HWND = isize;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct GUID(u32, u16, u16, [u8; 8]);

const IID_ICLASSFACTORY: GUID = GUID(0x00000001, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_ITHUMBNAILPROVIDER: GUID = GUID(0xE357FCCD, 0xA995, 0x4576, [0xB0, 0x1F, 0x23, 0x46, 0x30, 0x15, 0x4E, 0x96]);
const IID_IINITIALIZEWITHSTREAM: GUID = GUID(0xB824B49D, 0x22AC, 0x4161, [0xAC, 0x8A, 0x99, 0x16, 0xE8, 0xFA, 0x3F, 0x7F]);
const IID_IPREVIEWHANDLER: GUID = GUID(0x8895B1C6, 0xB41F, 0x4C1C, [0xA5, 0x62, 0x0D, 0x56, 0x42, 0x50, 0x83, 0x6F]);
const IID_IOLEWINDOW: GUID = GUID(0x00000114, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_IPREVIEWHANDLERVISUALS: GUID = GUID(0x196BF9A5, 0xB346, 0x4EF0, [0xAA, 0x1E, 0x5D, 0xCD, 0xB7, 0x67, 0x68, 0xB1]);
const IID_IOBJECTWITHSITE: GUID = GUID(0xFC4801A3, 0x2BA9, 0x11CF, [0xA2, 0x29, 0x00, 0xAA, 0x00, 0x3D, 0x73, 0x52]);
const IID_UNKNOWN_OTHER: GUID = GUID(0x12345678, 0x1234, 0x1234, [1, 2, 3, 4, 5, 6, 7, 8]);
// {7C3B1A52-4E0D-4F8B-9A61-2D5E8C40B7F1}, {A4E9C2D7-5B13-4C6E-8F02-91D7B3E6A5C8}
const CLSID_THUMBNAIL: GUID = GUID(0x7C3B1A52, 0x4E0D, 0x4F8B, [0x9A, 0x61, 0x2D, 0x5E, 0x8C, 0x40, 0xB7, 0xF1]);
const CLSID_PREVIEW: GUID = GUID(0xA4E9C2D7, 0x5B13, 0x4C6E, [0x8F, 0x02, 0x91, 0xD7, 0xB3, 0xE6, 0xA5, 0xC8]);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default)]
struct SCROLLINFO {
    size: u32,
    mask: u32,
    min: i32,
    max: i32,
    page: u32,
    pos: i32,
    track: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BITMAPINFOHEADER {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x: i32,
    y: i32,
    used: u32,
    important: u32,
}

#[repr(C)]
struct DIBSECTION {
    bm_type: i32,
    bm_width: i32,
    bm_height: i32,
    bm_width_bytes: i32,
    bm_planes: u16,
    bm_bits_pixel: u16,
    bm_bits: *mut c_void,
    header: BITMAPINFOHEADER,
    bitfields: [u32; 3],
    section: isize,
    offset: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> isize;
    fn FreeLibrary(module: isize) -> i32;
    fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
}
#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHCreateMemStream(data: *const u8, len: u32) -> *mut c_void;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: HWND, menu: isize, inst: isize, param: *mut c_void) -> HWND;
    fn DestroyWindow(hwnd: HWND) -> i32;
    fn IsWindow(hwnd: HWND) -> i32;
    fn IsChild(parent: HWND, hwnd: HWND) -> i32;
    fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> i32;
    fn SendMessageW(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize;
    fn GetScrollInfo(hwnd: HWND, bar: i32, si: *mut SCROLLINFO) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetObjectW(obj: isize, size: i32, out: *mut c_void) -> i32;
    fn DeleteObject(obj: isize) -> i32;
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn CreateDIBSection(hdc: isize, bmi: *const BITMAPINFOHEADER, usage: u32, bits: *mut *mut c_void, s: isize, o: u32) -> isize;
}

type Unk = *mut c_void;

unsafe fn vtbl(p: Unk) -> *const usize {
    unsafe { *(p as *const *const usize) }
}

/// Method `index` of the interface `p`, as `F`.
unsafe fn method<F: Copy>(p: Unk, index: usize) -> F {
    unsafe {
        let f = *vtbl(p).add(index);
        std::mem::transmute_copy(&f)
    }
}

unsafe fn qi(p: Unk, iid: &GUID) -> Result<Unk, HRESULT> {
    let f: unsafe extern "system" fn(Unk, *const GUID, *mut Unk) -> HRESULT = unsafe { method(p, 0) };
    let mut out = null_mut();
    let hr = unsafe { f(p, iid, &mut out) };
    if hr == 0 { Ok(out) } else { Err(hr) }
}

unsafe fn release(p: Unk) -> u32 {
    let f: unsafe extern "system" fn(Unk) -> u32 = unsafe { method(p, 2) };
    unsafe { f(p) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Dll {
    module: isize,
    get_class_object: unsafe extern "system" fn(*const GUID, *const GUID, *mut Unk) -> HRESULT,
    can_unload_now: unsafe extern "system" fn() -> HRESULT,
}

fn dll_path() -> PathBuf {
    // Cargo puts the DLL next to the test (classic `target/<profile>/deps`)
    // or, with the per-unit build directory layout, in a sibling unit
    // directory below `build/pdfrust-shellext/`: take the newest one found
    // near the test executable.
    let exe = std::env::current_exe().unwrap();
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut look = |p: PathBuf| {
        if let Ok(m) = std::fs::metadata(&p) {
            found.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), p));
        }
    };
    let mut dir = exe.parent();
    for _ in 0..4 {
        let Some(d) = dir else { break };
        look(d.join("pdfrust_shell.dll"));
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                look(e.path().join("pdfrust_shell.dll"));
                look(e.path().join("out").join("pdfrust_shell.dll"));
            }
        }
        dir = d.parent();
    }
    found.sort();
    found.pop().map(|f| f.1).unwrap_or_else(|| panic!("pdfrust_shell.dll not found near {}", exe.display()))
}

fn load() -> Dll {
    let path = dll_path();
    let w: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain([0]).collect()
    };
    unsafe {
        let module = LoadLibraryW(w.as_ptr());
        assert_ne!(module, 0, "LoadLibrary {}", path.display());
        let gco = GetProcAddress(module, c"DllGetClassObject".as_ptr() as *const u8);
        let can = GetProcAddress(module, c"DllCanUnloadNow".as_ptr() as *const u8);
        assert!(!gco.is_null() && !can.is_null());
        assert!(!GetProcAddress(module, c"DllRegisterServer".as_ptr() as *const u8).is_null());
        assert!(!GetProcAddress(module, c"DllUnregisterServer".as_ptr() as *const u8).is_null());
        type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut Unk) -> HRESULT;
        type CanUnloadNow = unsafe extern "system" fn() -> HRESULT;
        Dll {
            module,
            get_class_object: std::mem::transmute::<*const c_void, GetClassObject>(gco),
            can_unload_now: std::mem::transmute::<*const c_void, CanUnloadNow>(can),
        }
    }
}

/// An object of class `clsid`, queried for `iid`.
unsafe fn create(dll: &Dll, clsid: &GUID, iid: &GUID) -> Result<Unk, HRESULT> {
    unsafe {
        let mut factory = null_mut();
        let hr = (dll.get_class_object)(clsid, &IID_ICLASSFACTORY, &mut factory);
        assert_eq!(hr, 0, "DllGetClassObject");
        let create: unsafe extern "system" fn(Unk, Unk, *const GUID, *mut Unk) -> HRESULT = method(factory, 3);
        let mut obj = null_mut();
        let hr = create(factory, null_mut(), iid, &mut obj);
        release(factory);
        if hr == 0 { Ok(obj) } else { Err(hr) }
    }
}

unsafe fn initialize(obj: Unk, bytes: &[u8]) -> HRESULT {
    unsafe {
        let init = qi(obj, &IID_IINITIALIZEWITHSTREAM).unwrap();
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        assert!(!stream.is_null());
        let f: unsafe extern "system" fn(Unk, Unk, u32) -> HRESULT = method(init, 3);
        let hr = f(init, stream, 0);
        // The handler must not keep the stream.
        assert_eq!(release(stream), 0, "stream released by the handler");
        release(init);
        hr
    }
}

fn testdata(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Size, orientation and the pixels of a DIB section.
unsafe fn dib(hbmp: isize) -> (i32, i32, Vec<u32>) {
    unsafe {
        let mut ds: DIBSECTION = std::mem::zeroed();
        let n = GetObjectW(hbmp, std::mem::size_of::<DIBSECTION>() as i32, &mut ds as *mut _ as *mut c_void);
        assert_eq!(n as usize, std::mem::size_of::<DIBSECTION>(), "a DIB section");
        assert_eq!(ds.bm_bits_pixel, 32);
        // (GetObject reports biHeight as positive even for a top-down
        // section, so the row order is checked by the unit tests instead.)
        assert_eq!(ds.header.bit_count, 32);
        let (w, h) = (ds.bm_width, ds.header.height.abs());
        let px = std::slice::from_raw_parts(ds.bm_bits as *const u32, (w * h) as usize).to_vec();
        (w, h, px)
    }
}

/// The DLL is loaded once per test process (as a host does) and both
/// tests run in one function so that `DllCanUnloadNow` sees every object.
#[test]
fn thumbnail_and_preview_in_process() {
    let dll = load();
    unsafe {
        assert_eq!((dll.can_unload_now)(), 0, "nothing alive yet");
        let mut none = null_mut();
        assert_ne!((dll.get_class_object)(&IID_UNKNOWN_OTHER, &IID_ICLASSFACTORY, &mut none), 0, "unknown class");
        assert!(none.is_null());

        thumbnails(&dll);
        assert_eq!((dll.can_unload_now)(), 0, "every thumbnail object released");
        preview(&dll);
        assert_eq!((dll.can_unload_now)(), 0, "every preview object released");
        FreeLibrary(dll.module);
    }
}

unsafe fn thumbnails(dll: &Dll) {
    unsafe {
        let obj = create(dll, &CLSID_THUMBNAIL, &IID_ITHUMBNAILPROVIDER).unwrap();
        assert_eq!((dll.can_unload_now)(), 1, "S_FALSE while an object lives");
        assert!(qi(obj, &IID_IPREVIEWHANDLER).is_err(), "no other interfaces");
        assert_eq!(initialize(obj, &testdata("text.pdf")), 0);
        let get: unsafe extern "system" fn(Unk, u32, *mut isize, *mut u32) -> HRESULT = method(obj, 3);
        for cx in [256u32, 96, 1024] {
            let (mut hbmp, mut alpha) = (0isize, 99u32);
            let t = std::time::Instant::now();
            assert_eq!(get(obj, cx, &mut hbmp, &mut alpha), 0, "GetThumbnail({cx})");
            eprintln!("thumbnail {cx}: {:?}", t.elapsed());
            assert_eq!(alpha, 1, "WTSAT_RGB");
            let (w, h, px) = dib(hbmp);
            assert_eq!(w.max(h), cx as i32, "fitted into {cx} x {cx}");
            assert!(w.min(h) > cx as i32 / 3);
            assert!(px.iter().all(|p| p >> 24 == 0xFF), "opaque");
            let white = px.iter().filter(|&&p| p == 0xFFFF_FFFF).count();
            let ink = px.iter().filter(|&&p| (p & 0xFF) < 0x80).count();
            assert!(white > px.len() / 2, "mostly paper");
            assert!(ink > 0, "but not blank");
            DeleteObject(hbmp);
        }
        assert_eq!(release(obj), 0);

        // A rotated page comes out turned.
        let obj = create(dll, &CLSID_THUMBNAIL, &IID_ITHUMBNAILPROVIDER).unwrap();
        assert_eq!(initialize(obj, &testdata("rotated.pdf")), 0);
        let mut hbmp = 0isize;
        assert_eq!(get(obj, 128, &mut hbmp, null_mut()), 0);
        let (w, h, _) = dib(hbmp);
        assert_eq!(w.max(h), 128);
        DeleteObject(hbmp);
        release(obj);

        // A file that needs a password, and garbage: errors, no bitmap.
        for bytes in [encrypted_pdf(), b"%PDF-1.4 garbage".to_vec()] {
            let obj = create(dll, &CLSID_THUMBNAIL, &IID_ITHUMBNAILPROVIDER).unwrap();
            assert_eq!(initialize(obj, &bytes), 0);
            let mut hbmp = 0isize;
            assert!(get(obj, 256, &mut hbmp, null_mut()) < 0);
            assert_eq!(hbmp, 0);
            release(obj);
        }
    }
}

const WM_KEYDOWN: u32 = 0x0100;
const WM_PRINTCLIENT: u32 = 0x0318;
const WM_MOUSEWHEEL: u32 = 0x020A;
const VK_NEXT: usize = 0x22;
const VK_HOME: usize = 0x24;
const SB_VERT: i32 = 1;

unsafe fn scroll_pos(hwnd: HWND) -> i32 {
    unsafe {
        let mut si = SCROLLINFO { size: std::mem::size_of::<SCROLLINFO>() as u32, mask: 0x4, ..Default::default() };
        assert_ne!(GetScrollInfo(hwnd, SB_VERT, &mut si), 0);
        si.pos
    }
}

/// The client area of `hwnd` painted into a DIB (WM_PRINTCLIENT).
unsafe fn capture(hwnd: HWND) -> (i32, i32, Vec<u32>) {
    unsafe {
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let (w, h) = (r.right, r.bottom);
        let bmi = BITMAPINFOHEADER { size: 40, width: w, height: -h, planes: 1, bit_count: 32, ..Default::default() };
        let mut bits = null_mut();
        let bmp = CreateDIBSection(0, &bmi, 0, &mut bits, 0, 0);
        let dc = CreateCompatibleDC(0);
        let old = SelectObject(dc, bmp);
        SendMessageW(hwnd, WM_PRINTCLIENT, dc as usize, 0x4);
        let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
        SelectObject(dc, old);
        DeleteDC(dc);
        DeleteObject(bmp);
        (w, h, px)
    }
}

unsafe fn preview(dll: &Dll) {
    unsafe {
        // An invisible top-level window plays the preview pane.
        let class = wide("STATIC");
        let parent = CreateWindowExW(0, class.as_ptr(), null_mut(), 0x8000_0000, 0, 0, 500, 700, 0, 0, 0, null_mut());
        assert_ne!(parent, 0);

        let handler = create(dll, &CLSID_PREVIEW, &IID_IPREVIEWHANDLER).unwrap();
        for iid in [IID_IINITIALIZEWITHSTREAM, IID_IOLEWINDOW, IID_IPREVIEWHANDLERVISUALS, IID_IOBJECTWITHSITE] {
            release(qi(handler, &iid).expect("interface"));
        }
        assert!(qi(handler, &IID_ITHUMBNAILPROVIDER).is_err());
        let visuals = qi(handler, &IID_IPREVIEWHANDLERVISUALS).unwrap();
        let set_bg: unsafe extern "system" fn(Unk, u32) -> HRESULT = method(visuals, 3);
        assert_eq!(set_bg(visuals, 0x0030_2010), 0); // COLORREF: R 0x10, G 0x20, B 0x30
        release(visuals);

        assert_eq!(initialize(handler, &testdata("long.pdf")), 0);
        let set_window: unsafe extern "system" fn(Unk, HWND, *const RECT) -> HRESULT = method(handler, 3);
        let set_rect: unsafe extern "system" fn(Unk, *const RECT) -> HRESULT = method(handler, 4);
        let do_preview: unsafe extern "system" fn(Unk) -> HRESULT = method(handler, 5);
        let unload: unsafe extern "system" fn(Unk) -> HRESULT = method(handler, 6);
        let rect = RECT { left: 0, top: 0, right: 400, bottom: 600 };
        assert_eq!(set_window(handler, parent, &rect), 0);
        let t = std::time::Instant::now();
        assert_eq!(do_preview(handler), 0);

        let olewin = qi(handler, &IID_IOLEWINDOW).unwrap();
        let get_window: unsafe extern "system" fn(Unk, *mut HWND) -> HRESULT = method(olewin, 3);
        let mut hwnd = 0;
        assert_eq!(get_window(olewin, &mut hwnd), 0);
        assert!(IsChild(parent, hwnd) != 0);
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client);
        assert_eq!(client.bottom, 600);
        assert!(client.right > 300 && client.right <= 400, "less the scroll bar");

        let (w, h, px) = capture(hwnd);
        eprintln!("first preview paint: {:?}", t.elapsed());
        let bg = 0x0010_2030u32; // BGRA in memory: B 0x30, G 0x20, R 0x10
        assert_eq!(px[0] & 0xFF_FFFF, bg, "background colour from IPreviewHandlerVisuals");
        let paper = px.iter().filter(|&&p| p & 0xFF_FFFF == 0xFF_FFFF).count();
        let ink = px.iter().filter(|&&p| (p & 0xFF) < 0x60 && p & 0xFF_FFFF != bg).count();
        assert!(paper > (w * h) as usize / 3, "a page fills the width");
        assert!(ink > 0, "with something on it");

        // Scrolling: keys and the wheel.
        assert_eq!(scroll_pos(hwnd), 0);
        SendMessageW(hwnd, WM_KEYDOWN, VK_NEXT, 0);
        let after_page = scroll_pos(hwnd);
        assert!(after_page > 400, "PgDn scrolls about a screen: {after_page}");
        SendMessageW(hwnd, WM_MOUSEWHEEL, ((-120i32 as u32 as usize) & 0xFFFF) << 16, 0);
        assert!(scroll_pos(hwnd) > after_page, "wheel down");
        SendMessageW(hwnd, WM_KEYDOWN, VK_HOME, 0);
        assert_eq!(scroll_pos(hwnd), 0);
        let (_, _, scrolled) = capture(hwnd);
        assert_eq!(scrolled.len(), px.len());

        // Resized: re-laid out for the new width.
        let wide_rect = RECT { left: 0, top: 0, right: 480, bottom: 300 };
        assert_eq!(set_rect(handler, &wide_rect), 0);
        GetClientRect(hwnd, &mut client);
        assert_eq!(client.bottom, 300);
        let (_, _, resized) = capture(hwnd);
        assert!(resized.iter().any(|&p| p & 0xFF_FFFF == 0xFF_FFFF));

        assert_eq!(unload(handler), 0);
        assert_eq!(IsWindow(hwnd), 0, "window gone after Unload");
        release(olewin);
        assert_eq!(release(handler), 0);

        // A password-protected file shows a message, not pages.
        let handler = create(dll, &CLSID_PREVIEW, &IID_IPREVIEWHANDLER).unwrap();
        assert_eq!(initialize(handler, &encrypted_pdf()), 0);
        assert_eq!(set_window(handler, parent, &rect), 0);
        assert_eq!(do_preview(handler), 0);
        let olewin = qi(handler, &IID_IOLEWINDOW).unwrap();
        let get_window: unsafe extern "system" fn(Unk, *mut HWND) -> HRESULT = method(olewin, 3);
        let mut hwnd = 0;
        assert_eq!(get_window(olewin, &mut hwnd), 0);
        let (_, _, px) = capture(hwnd);
        assert!(!px.iter().any(|&p| p & 0xFF_FFFF == 0xFF_FFFF), "no page drawn");
        let text_px = px.iter().filter(|&&p| p != px[0]).count();
        assert!(text_px > 0, "a message is drawn");
        release(olewin);
        // Released without Unload: the window goes with the object.
        assert_eq!(release(handler), 0);
        assert_eq!(IsWindow(hwnd), 0);

        DestroyWindow(parent);
    }
}

/// Standard security handler, revision 2, with a non-empty user password.
fn encrypted_pdf() -> Vec<u8> {
    let o = "4F".repeat(32);
    let u = "A5".repeat(32);
    let id = "01".repeat(16);
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>".to_string(),
        format!("<< /Filter /Standard /V 1 /R 2 /O <{o}> /U <{u}> /P -4 >>"),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R /Encrypt 4 0 R /ID [<{id}> <{id}>] >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1)
            .as_bytes(),
    );
    out
}
