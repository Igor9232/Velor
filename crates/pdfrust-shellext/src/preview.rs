//! The preview handler: `IInitializeWithStream`, `IPreviewHandler`,
//! `IObjectWithSite`, `IOleWindow`, `IPreviewHandlerVisuals`.
//!
//! `DoPreview` opens the file read in `Initialize` and creates a child
//! window in the host's window: the pages one below the other, fitted to
//! the width, scrolled with the scroll bar, the mouse wheel and PgUp /
//! PgDn / Home / End / arrows / space. Pages are rendered on the CPU when
//! they come into view (on the window's thread, one at a time, through
//! `render::Document::render`), at the window's pixel size (so at its DPI),
//! and the last few are kept; a resize renders them again at the new size.
//! Painting is plain GDI (`StretchDIBits` into a back buffer, `BitBlt`).
//! A file that needs a password, a broken file, or one too large shows a
//! short message instead; a page that cannot be rendered stays blank.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::com::*;
use crate::render::{self, Bitmap, Document, Error};
use crate::win::*;

const CLASS_NAME: &str = "PDFRUST.ShellPreview.1";
/// Pages kept rendered, and the most bytes they may take.
const CACHE_PAGES: usize = 8;
const CACHE_BYTES: usize = 160 << 20;

// ---------------------------------------------------------------------------
// The COM object.

#[repr(C)]
struct InitVtbl {
    unknown: IUnknownVtbl,
    initialize: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct HandlerVtbl {
    unknown: IUnknownVtbl,
    set_window: unsafe extern "system" fn(*mut c_void, HWND, *const RECT) -> HRESULT,
    set_rect: unsafe extern "system" fn(*mut c_void, *const RECT) -> HRESULT,
    do_preview: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    unload: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    set_focus: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    query_focus: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT,
    translate_accelerator: unsafe extern "system" fn(*mut c_void, *const MSG) -> HRESULT,
}

#[repr(C)]
struct SiteVtbl {
    unknown: IUnknownVtbl,
    set_site: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_site: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct OleWindowVtbl {
    unknown: IUnknownVtbl,
    get_window: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT,
    context_sensitive_help: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

#[repr(C)]
struct VisualsVtbl {
    unknown: IUnknownVtbl,
    set_background_color: unsafe extern "system" fn(*mut c_void, COLORREF) -> HRESULT,
    set_font: unsafe extern "system" fn(*mut c_void, *const LOGFONTW) -> HRESULT,
    set_text_color: unsafe extern "system" fn(*mut c_void, COLORREF) -> HRESULT,
}

/// `IPreviewHandlerFrame` (only `TranslateAccelerator` is called).
#[repr(C)]
struct FrameVtbl {
    unknown: IUnknownVtbl,
    get_window_context: usize,
    translate_accelerator: unsafe extern "system" fn(*mut c_void, *const MSG) -> HRESULT,
}

#[repr(C)]
pub struct Preview {
    init: *const InitVtbl,
    handler: *const HandlerVtbl,
    site_vtbl: *const SiteVtbl,
    ole_window: *const OleWindowVtbl,
    visuals: *const VisualsVtbl,
    refs: AtomicU32,
    state: RefCell<State>,
    /// Shared with the window (which holds a reference while it exists).
    view: Rc<View>,
}

struct State {
    bytes: Option<Vec<u8>>,
    initialized: bool,
    parent: HWND,
    rect: RECT,
    hwnd: HWND,
    /// `IUnknown` of the site and its `IPreviewHandlerFrame` (both
    /// referenced), or null.
    site: *mut c_void,
    frame: *mut c_void,
}

const INIT: usize = std::mem::offset_of!(Preview, init);
const HANDLER: usize = std::mem::offset_of!(Preview, handler);
const SITE: usize = std::mem::offset_of!(Preview, site_vtbl);
const OLEWIN: usize = std::mem::offset_of!(Preview, ole_window);
const VISUALS: usize = std::mem::offset_of!(Preview, visuals);

static INIT_VTBL: InitVtbl = InitVtbl { unknown: unknown_vtbl::<Preview, INIT>(), initialize };
static HANDLER_VTBL: HandlerVtbl = HandlerVtbl {
    unknown: unknown_vtbl::<Preview, HANDLER>(),
    set_window,
    set_rect,
    do_preview,
    unload,
    set_focus,
    query_focus,
    translate_accelerator,
};
static SITE_VTBL: SiteVtbl = SiteVtbl { unknown: unknown_vtbl::<Preview, SITE>(), set_site, get_site };
static OLEWIN_VTBL: OleWindowVtbl = OleWindowVtbl { unknown: unknown_vtbl::<Preview, OLEWIN>(), get_window, context_sensitive_help };
static VISUALS_VTBL: VisualsVtbl =
    VisualsVtbl { unknown: unknown_vtbl::<Preview, VISUALS>(), set_background_color, set_font, set_text_color };

unsafe impl ComObject for Preview {
    fn refs(&self) -> &AtomicU32 {
        &self.refs
    }
    fn interface(&self, iid: &GUID) -> *mut c_void {
        let field: *const *const c_void = if *iid == IID_IUNKNOWN || *iid == IID_IPREVIEWHANDLER {
            &self.handler as *const _ as *const _
        } else if *iid == IID_IINITIALIZEWITHSTREAM {
            &self.init as *const _ as *const _
        } else if *iid == IID_IOBJECTWITHSITE {
            &self.site_vtbl as *const _ as *const _
        } else if *iid == IID_IOLEWINDOW {
            &self.ole_window as *const _ as *const _
        } else if *iid == IID_IPREVIEWHANDLERVISUALS {
            &self.visuals as *const _ as *const _
        } else {
            std::ptr::null()
        };
        field as *mut c_void
    }
}

/// `IClassFactory::CreateInstance` of the preview class.
pub unsafe fn create(iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let obj = Preview {
        init: &INIT_VTBL,
        handler: &HANDLER_VTBL,
        site_vtbl: &SITE_VTBL,
        ole_window: &OLEWIN_VTBL,
        visuals: &VISUALS_VTBL,
        refs: AtomicU32::new(0),
        state: RefCell::new(State {
            bytes: None,
            initialized: false,
            parent: 0,
            rect: RECT::default(),
            hwnd: 0,
            site: std::ptr::null_mut(),
            frame: std::ptr::null_mut(),
        }),
        view: Rc::new(View::new()),
    };
    unsafe { crate::com::create(obj, iid, ppv) }
}

impl Drop for Preview {
    fn drop(&mut self) {
        destroy_window(&self.state);
        let st = self.state.get_mut();
        unsafe {
            release_raw(st.frame);
            release_raw(st.site);
        }
        st.frame = std::ptr::null_mut();
        st.site = std::ptr::null_mut();
    }
}

fn destroy_window(state: &RefCell<State>) {
    let hwnd = match state.try_borrow_mut() {
        Ok(mut st) => std::mem::replace(&mut st.hwnd, 0),
        Err(_) => return,
    };
    if hwnd != 0 {
        // SAFETY: our window, on its own thread (the apartment's).
        unsafe { DestroyWindow(hwnd) };
        if WINDOWS.load(Ordering::SeqCst) == 0 {
            let class = wide(CLASS_NAME);
            unsafe { UnregisterClassW(class.as_ptr(), this_module()) };
        }
    }
}

unsafe extern "system" fn initialize(me: *mut c_void, stream: *mut c_void, _mode: u32) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, INIT>(me) };
        let Ok(mut st) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
        if st.initialized {
            return E_ALREADY_INITIALIZED;
        }
        match unsafe { read_stream(stream, render::MAX_FILE_BYTES) } {
            Ok(bytes) => {
                st.bytes = Some(bytes);
                st.initialized = true;
                S_OK
            }
            // Too large: shown as a message rather than an empty pane.
            Err(E_FILE_TOO_LARGE) => {
                st.initialized = true;
                this.view.set_content(Content::Message(Message::TooLarge));
                S_OK
            }
            Err(hr) => hr,
        }
    })
}

unsafe extern "system" fn set_window(me: *mut c_void, parent: HWND, rect: *const RECT) -> HRESULT {
    guard(|| {
        if rect.is_null() {
            return E_INVALIDARG;
        }
        let this = unsafe { this::<Preview, HANDLER>(me) };
        let rect = unsafe { *rect };
        let hwnd = {
            let Ok(mut st) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
            st.parent = parent;
            st.rect = rect;
            st.hwnd
        };
        if hwnd != 0 {
            unsafe {
                SetParent(hwnd, parent);
                place(hwnd, &rect);
            }
        }
        S_OK
    })
}

unsafe fn place(hwnd: HWND, r: &RECT) {
    unsafe { SetWindowPos(hwnd, 0, r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0), SWP_NOZORDER | SWP_NOACTIVATE) };
}

unsafe extern "system" fn set_rect(me: *mut c_void, rect: *const RECT) -> HRESULT {
    guard(|| {
        if rect.is_null() {
            return E_INVALIDARG;
        }
        let this = unsafe { this::<Preview, HANDLER>(me) };
        let rect = unsafe { *rect };
        let hwnd = {
            let Ok(mut st) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
            st.rect = rect;
            st.hwnd
        };
        if hwnd != 0 {
            unsafe { place(hwnd, &rect) };
        }
        S_OK
    })
}

static WINDOWS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn do_preview(me: *mut c_void) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, HANDLER>(me) };
        let (parent, rect, bytes) = {
            let Ok(mut st) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
            if st.hwnd != 0 {
                return S_OK;
            }
            if !st.initialized {
                return E_UNEXPECTED;
            }
            (st.parent, st.rect, st.bytes.take())
        };
        if let Some(bytes) = bytes {
            this.view.set_content(match Document::open(bytes) {
                Ok(doc) => Content::document(doc),
                Err(e) => Content::Message(Message::from(e)),
            });
        }
        let module = this_module();
        let class = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            wndproc: Some(wndproc),
            cls_extra: 0,
            wnd_extra: 0,
            instance: module,
            icon: 0,
            cursor: unsafe { LoadCursorW(0, IDC_ARROW as *const u16) },
            background: 0,
            menu_name: std::ptr::null(),
            class_name: class.as_ptr(),
            icon_small: 0,
        };
        // Fails harmlessly when another preview registered it already.
        unsafe { RegisterClassExW(&wc) };
        let view = Rc::into_raw(this.view.clone());
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_CLIPSIBLINGS,
                rect.left,
                rect.top,
                (rect.right - rect.left).max(0),
                (rect.bottom - rect.top).max(0),
                parent,
                0,
                module,
                view as *mut c_void,
            )
        };
        if hwnd == 0 {
            // WM_NCCREATE never took the reference (or WM_NCDESTROY gave it back).
            if WINDOWS_TOOK.with(|t| !t.replace(false)) {
                unsafe { drop(Rc::from_raw(view)) };
            }
            return E_FAIL;
        }
        WINDOWS_TOOK.with(|t| t.set(false));
        if let Ok(mut st) = this.state.try_borrow_mut() {
            st.hwnd = hwnd;
        }
        this.view.relayout(hwnd);
        S_OK
    })
}

thread_local! {
    /// Whether the window being created took its reference to the view
    /// (set in WM_NCCREATE).
    static WINDOWS_TOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "system" fn unload(me: *mut c_void) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, HANDLER>(me) };
        destroy_window(&this.state);
        if let Ok(mut st) = this.state.try_borrow_mut() {
            st.bytes = None;
            st.initialized = false;
        }
        this.view.set_content(Content::Empty);
        S_OK
    })
}

unsafe extern "system" fn set_focus(me: *mut c_void) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, HANDLER>(me) };
        let hwnd = this.state.try_borrow().map(|s| s.hwnd).unwrap_or(0);
        if hwnd != 0 {
            unsafe { SetFocus(hwnd) };
        }
        S_OK
    })
}

unsafe extern "system" fn query_focus(_me: *mut c_void, phwnd: *mut HWND) -> HRESULT {
    guard(|| {
        if phwnd.is_null() {
            return E_INVALIDARG;
        }
        let focus = unsafe { GetFocus() };
        unsafe { *phwnd = focus };
        if focus != 0 { S_OK } else { S_FALSE }
    })
}

unsafe extern "system" fn translate_accelerator(me: *mut c_void, msg: *const MSG) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, HANDLER>(me) };
        let frame = this.state.try_borrow().map(|s| s.frame).unwrap_or(std::ptr::null_mut());
        if frame.is_null() || msg.is_null() {
            return S_FALSE;
        }
        // The host's accelerators first (as the documentation asks).
        let vtbl = unsafe { &**(frame as *const *const FrameVtbl) };
        unsafe { (vtbl.translate_accelerator)(frame, msg) }
    })
}

unsafe extern "system" fn set_site(me: *mut c_void, site: *mut c_void) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, SITE>(me) };
        let mut frame: *mut c_void = std::ptr::null_mut();
        if !site.is_null() {
            unsafe {
                add_ref_raw(site);
                if (unknown(site).query_interface)(site, &IID_IPREVIEWHANDLERFRAME, &mut frame) < 0 {
                    frame = std::ptr::null_mut();
                }
            }
        }
        let (old_site, old_frame) = {
            let Ok(mut st) = this.state.try_borrow_mut() else {
                unsafe {
                    release_raw(frame);
                    release_raw(site);
                }
                return E_UNEXPECTED;
            };
            (std::mem::replace(&mut st.site, site), std::mem::replace(&mut st.frame, frame))
        };
        unsafe {
            release_raw(old_frame);
            release_raw(old_site);
        }
        S_OK
    })
}

unsafe extern "system" fn get_site(me: *mut c_void, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    guard(|| {
        if ppv.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        let this = unsafe { this::<Preview, SITE>(me) };
        let site = this.state.try_borrow().map(|s| s.site).unwrap_or(std::ptr::null_mut());
        if site.is_null() {
            return E_FAIL;
        }
        unsafe { (unknown(site).query_interface)(site, iid, ppv) }
    })
}

unsafe extern "system" fn get_window(me: *mut c_void, phwnd: *mut HWND) -> HRESULT {
    guard(|| {
        if phwnd.is_null() {
            return E_INVALIDARG;
        }
        let this = unsafe { this::<Preview, OLEWIN>(me) };
        let hwnd = this.state.try_borrow().map(|s| s.hwnd).unwrap_or(0);
        unsafe { *phwnd = hwnd };
        if hwnd != 0 { S_OK } else { E_FAIL }
    })
}

unsafe extern "system" fn context_sensitive_help(_me: *mut c_void, _enter: i32) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn set_background_color(me: *mut c_void, color: COLORREF) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, VISUALS>(me) };
        this.view.set_colors(Some(color), None);
        S_OK
    })
}

unsafe extern "system" fn set_text_color(me: *mut c_void, color: COLORREF) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Preview, VISUALS>(me) };
        this.view.set_colors(None, Some(color));
        S_OK
    })
}

unsafe extern "system" fn set_font(me: *mut c_void, font: *const LOGFONTW) -> HRESULT {
    guard(|| {
        if font.is_null() {
            return E_INVALIDARG;
        }
        let this = unsafe { this::<Preview, VISUALS>(me) };
        this.view.set_font(unsafe { *font });
        S_OK
    })
}

// ---------------------------------------------------------------------------
// What the window shows.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Message {
    Password,
    Encrypted,
    Broken,
    TooLarge,
}

impl From<Error> for Message {
    fn from(e: Error) -> Self {
        match e {
            Error::Password => Message::Password,
            Error::Encrypted => Message::Encrypted,
            Error::FileTooLarge => Message::TooLarge,
            Error::Invalid | Error::NoPage | Error::PageTooComplex | Error::RenderFailed => Message::Broken,
        }
    }
}

impl Message {
    pub fn text(self, croatian: bool) -> &'static str {
        match (self, croatian) {
            (Message::Password, false) => "This PDF is password-protected.\nOpen it in Velor to view it.",
            (Message::Password, true) => "Ovaj PDF je zaštićen lozinkom.\nOtvorite ga u Veloru.",
            (Message::Encrypted, false) => "This PDF is encrypted in a way the preview cannot read.",
            (Message::Encrypted, true) => "Ovaj PDF je šifriran na način koji pregled ne može pročitati.",
            (Message::Broken, false) => "This file cannot be read as a PDF.",
            (Message::Broken, true) => "Ova se datoteka ne može pročitati kao PDF.",
            (Message::TooLarge, false) => "This PDF is too large to preview.",
            (Message::TooLarge, true) => "Ovaj PDF je prevelik za pregled.",
        }
    }
}

fn croatian_ui() -> bool {
    // SAFETY: no arguments.
    let lang = unsafe { GetUserDefaultUILanguage() };
    // hr-HR, hr-BA.
    lang == 0x041A || lang == 0x101A
}

enum Content {
    Empty,
    Message(Message),
    Document { doc: Document, sizes: Vec<(f64, f64)> },
}

impl Content {
    fn document(doc: Document) -> Self {
        let sizes = (0..doc.page_count()).map(|i| doc.page_size(i).unwrap_or((612.0, 792.0))).collect();
        Content::Document { doc, sizes }
    }
}

/// Where the pages are, in window pixels (y from the top of the first
/// page's margin, before scrolling).
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Layout {
    pub client: (i32, i32),
    pub dpi: u32,
    /// Top, left, width, height of each page.
    pub pages: Vec<(i32, i32, i32, i32)>,
    pub total: i32,
}

/// Pixels for `v` device-independent pixels at `dpi`.
pub fn dip(v: i32, dpi: u32) -> i32 {
    (v as i64 * dpi.max(48) as i64 / 96) as i32
}

impl Layout {
    /// All pages one below the other, fitted to the width of a `client`
    /// window at `dpi` (the widest page fills it; the others keep their
    /// size relative to it).
    pub fn new(sizes: &[(f64, f64)], client: (i32, i32), dpi: u32) -> Self {
        let margin = dip(12, dpi);
        let gap = dip(10, dpi);
        let avail = (client.0 - 2 * margin).max(16) as f64;
        let widest = sizes.iter().map(|s| s.0).fold(0.0f64, f64::max).max(1.0);
        let zoom = avail / widest;
        let mut y = margin;
        let mut pages = Vec::with_capacity(sizes.len());
        for &(w, h) in sizes {
            let pw = ((w * zoom).round() as i64).clamp(1, 1 << 20) as i32;
            let ph = ((h * zoom).round() as i64).clamp(1, 1 << 20) as i32;
            let x = ((client.0 - pw) / 2).max(margin.min((client.0 - pw).max(0)));
            pages.push((y, x, pw, ph));
            y = y.saturating_add(ph).saturating_add(gap);
        }
        let total = if pages.is_empty() { 0 } else { y - gap + margin };
        Layout { client, dpi, pages, total }
    }

    /// The largest scroll position.
    pub fn max_scroll(&self) -> i32 {
        (self.total - self.client.1).max(0)
    }

    /// Indices of the pages that show at scroll position `scroll`.
    pub fn visible(&self, scroll: i32) -> std::ops::Range<usize> {
        let top = scroll;
        let bottom = scroll.saturating_add(self.client.1);
        let first = self.pages.partition_point(|p| p.0 + p.3 <= top);
        let end = self.pages.partition_point(|p| p.0 < bottom);
        first..end.max(first)
    }
}

pub struct View {
    inner: RefCell<ViewState>,
}

struct ViewState {
    content: Content,
    background: COLORREF,
    text: COLORREF,
    font: Option<LOGFONTW>,
    hfont: HFONT,
    layout: Layout,
    scroll: i32,
    wheel_rest: i32,
    cache: VecDeque<(usize, i32, i32, Result<Bitmap, Error>)>,
}

impl Drop for ViewState {
    fn drop(&mut self) {
        if self.hfont != 0 {
            unsafe { DeleteObject(self.hfont) };
        }
    }
}

impl View {
    fn new() -> Self {
        // SAFETY: plain queries.
        let (background, text) = unsafe { (GetSysColor(COLOR_BTNFACE), GetSysColor(COLOR_WINDOWTEXT)) };
        View {
            inner: RefCell::new(ViewState {
                content: Content::Empty,
                background,
                text,
                font: None,
                hfont: 0,
                layout: Layout::default(),
                scroll: 0,
                wheel_rest: 0,
                cache: VecDeque::new(),
            }),
        }
    }

    fn set_content(&self, content: Content) {
        if let Ok(mut v) = self.inner.try_borrow_mut() {
            v.content = content;
            v.cache.clear();
            v.scroll = 0;
            v.layout = Layout::default();
        }
    }

    fn set_colors(&self, background: Option<COLORREF>, text: Option<COLORREF>) {
        if let Ok(mut v) = self.inner.try_borrow_mut() {
            if let Some(c) = background {
                v.background = c;
            }
            if let Some(c) = text {
                v.text = c;
            }
        }
    }

    fn set_font(&self, font: LOGFONTW) {
        if let Ok(mut v) = self.inner.try_borrow_mut() {
            if v.hfont != 0 {
                unsafe { DeleteObject(v.hfont) };
                v.hfont = 0;
            }
            v.font = Some(font);
        }
    }

    /// Lay the pages out for the window's current size and DPI, keeping
    /// the same part of the document in view.
    fn relayout(&self, hwnd: HWND) {
        let Ok(mut v) = self.inner.try_borrow_mut() else {
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            return;
        };
        v.relayout(hwnd);
        drop(v);
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    }

    fn scroll_by(&self, hwnd: HWND, delta: i32) {
        self.scroll_with(hwnd, |v| v.scroll.saturating_add(delta));
    }

    fn scroll_with(&self, hwnd: HWND, f: impl FnOnce(&ViewState) -> i32) {
        let Ok(mut v) = self.inner.try_borrow_mut() else { return };
        let to = f(&v).clamp(0, v.layout.max_scroll());
        if to != v.scroll {
            v.scroll = to;
            v.update_scrollbar(hwnd);
            drop(v);
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        }
    }

    fn line(&self) -> i32 {
        self.inner.try_borrow().map(|v| dip(48, v.layout.dpi)).unwrap_or(48)
    }

    fn page_step(&self) -> i32 {
        let line = self.line();
        self.inner.try_borrow().map(|v| (v.layout.client.1 - line).max(line)).unwrap_or(line)
    }

    fn on_vscroll(&self, hwnd: HWND, code: u32) {
        let (line, page) = (self.line(), self.page_step());
        match code {
            SB_LINEUP => self.scroll_by(hwnd, -line),
            SB_LINEDOWN => self.scroll_by(hwnd, line),
            SB_PAGEUP => self.scroll_by(hwnd, -page),
            SB_PAGEDOWN => self.scroll_by(hwnd, page),
            SB_TOP => self.scroll_with(hwnd, |_| 0),
            SB_BOTTOM => self.scroll_with(hwnd, |v| v.layout.max_scroll()),
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut si = SCROLLINFO { size: std::mem::size_of::<SCROLLINFO>() as u32, mask: SIF_TRACKPOS, ..Default::default() };
                if unsafe { GetScrollInfo(hwnd, SB_VERT, &mut si) } != 0 {
                    self.scroll_with(hwnd, |_| si.track_pos);
                }
            }
            _ => {}
        }
    }

    fn on_wheel(&self, hwnd: HWND, delta: i16) {
        let mut lines: u32 = 3;
        unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &mut lines as *mut u32 as *mut c_void, 0) };
        let per_notch = if lines == u32::MAX { self.page_step() } else { (lines.min(100) as i32) * self.line() };
        let Ok(mut v) = self.inner.try_borrow_mut() else { return };
        // Fine-grained wheels (touchpads) send less than 120 at a time.
        let total = v.wheel_rest as i64 + delta as i64 * per_notch as i64;
        let step = (total / 120) as i32;
        v.wheel_rest = (total % 120) as i32;
        drop(v);
        self.scroll_by(hwnd, -step);
    }

    fn on_key(&self, hwnd: HWND, key: usize) -> bool {
        let (line, page) = (self.line(), self.page_step());
        match key {
            VK_UP => self.scroll_by(hwnd, -line),
            VK_DOWN => self.scroll_by(hwnd, line),
            VK_PRIOR => self.scroll_by(hwnd, -page),
            VK_NEXT | VK_SPACE => self.scroll_by(hwnd, page),
            VK_HOME => self.scroll_with(hwnd, |_| 0),
            VK_END => self.scroll_with(hwnd, |v| v.layout.max_scroll()),
            _ => return false,
        }
        true
    }

    fn paint(&self, hwnd: HWND, hdc: HDC) {
        let Ok(mut v) = self.inner.try_borrow_mut() else { return };
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) };
        if (client.right, client.bottom) != v.layout.client || v.layout.dpi != window_dpi(hwnd) {
            v.relayout(hwnd);
        }
        let (cw, ch) = (client.right.max(1), client.bottom.max(1));
        // SAFETY: GDI objects created here are selected out and deleted
        // before returning.
        unsafe {
            let mem = CreateCompatibleDC(hdc);
            let buffer = if mem != 0 { CreateCompatibleBitmap(hdc, cw, ch) } else { 0 };
            let (target, old) = if buffer != 0 { (mem, SelectObject(mem, buffer)) } else { (hdc, 0) };
            v.draw(target, cw, ch);
            if buffer != 0 {
                BitBlt(hdc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old);
                DeleteObject(buffer);
            }
            if mem != 0 {
                DeleteDC(mem);
            }
        }
    }
}

fn window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi }
}

impl ViewState {
    fn relayout(&mut self, hwnd: HWND) {
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) };
        let dpi = window_dpi(hwnd);
        let old_total = self.layout.total.max(1) as f64;
        let ratio = self.scroll as f64 / old_total;
        self.layout = match &self.content {
            Content::Document { sizes, .. } => Layout::new(sizes, (client.right, client.bottom), dpi),
            _ => Layout { client: (client.right, client.bottom), dpi, ..Layout::default() },
        };
        self.scroll = ((ratio * self.layout.total as f64).round() as i32).clamp(0, self.layout.max_scroll());
        self.update_scrollbar(hwnd);
    }

    fn update_scrollbar(&self, hwnd: HWND) {
        let si = SCROLLINFO {
            size: std::mem::size_of::<SCROLLINFO>() as u32,
            // The bar stays (disabled when everything fits): the client
            // width never changes under the layout.
            mask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            min: 0,
            max: (self.layout.total - 1).max(0),
            page: self.layout.client.1.max(0) as u32,
            pos: self.scroll,
            track_pos: 0,
        };
        unsafe { SetScrollInfo(hwnd, SB_VERT, &si, 1) };
    }

    /// The page rendered at `w` x `h` (from the cache, or now).
    fn page(&mut self, index: usize, w: i32, h: i32) -> Option<&Bitmap> {
        let pos = self.cache.iter().position(|c| c.0 == index && c.1 == w && c.2 == h);
        let entry = match pos {
            Some(i) => self.cache.remove(i)?,
            None => {
                let Content::Document { doc, .. } = &self.content else { return None };
                let rendered = doc.render(index, w.max(1) as u32, h.max(1) as u32);
                (index, w, h, rendered)
            }
        };
        self.cache.push_back(entry);
        let bytes = |c: &VecDeque<(usize, i32, i32, Result<Bitmap, Error>)>| {
            c.iter().map(|e| e.3.as_ref().map(|b| b.bgra.len()).unwrap_or(0)).sum::<usize>()
        };
        while self.cache.len() > CACHE_PAGES || (self.cache.len() > 1 && bytes(&self.cache) > CACHE_BYTES) {
            self.cache.pop_front();
        }
        self.cache.back()?.3.as_ref().ok()
    }

    unsafe fn draw(&mut self, hdc: HDC, cw: i32, ch: i32) {
        unsafe {
            let all = RECT { left: 0, top: 0, right: cw, bottom: ch };
            let bg = CreateSolidBrush(self.background);
            FillRect(hdc, &all, bg);
            DeleteObject(bg);
            let message = match &self.content {
                Content::Empty => return,
                Content::Message(m) => Some(*m),
                Content::Document { .. } => None,
            };
            match message {
                Some(m) => {
                    let text = m.text(croatian_ui());
                    let margin = dip(16, self.layout.dpi);
                    let rect = RECT { left: margin, top: margin, right: cw - margin, bottom: ch - margin };
                    self.draw_text(hdc, text, rect, self.text);
                }
                None => {
                    let white = CreateSolidBrush(0x00FF_FFFF);
                    let border = CreateSolidBrush(0x00A0_A0A0);
                    SetStretchBltMode(hdc, HALFTONE);
                    SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
                    let scroll = self.scroll;
                    for i in self.layout.visible(scroll) {
                        let (top, x, w, h) = self.layout.pages[i];
                        let y = top - scroll;
                        let rect = RECT { left: x, top: y, right: x + w, bottom: y + h };
                        let drawn = match self.page(i, w, h) {
                            Some(b) => {
                                let bmi = BITMAPINFO::top_down(b.width as i32, b.height as i32);
                                StretchDIBits(
                                    hdc,
                                    x,
                                    y,
                                    w,
                                    h,
                                    0,
                                    0,
                                    b.width as i32,
                                    b.height as i32,
                                    b.bgra.as_ptr() as *const c_void,
                                    &bmi,
                                    DIB_RGB_COLORS,
                                    SRCCOPY,
                                ) != 0
                            }
                            None => false,
                        };
                        if !drawn {
                            FillRect(hdc, &rect, white);
                        }
                        let frame = RECT { left: x - 1, top: y - 1, right: x + w + 1, bottom: y + h + 1 };
                        FrameRect(hdc, &frame, border);
                    }
                    DeleteObject(white);
                    DeleteObject(border);
                }
            }
        }
    }

    unsafe fn draw_text(&mut self, hdc: HDC, text: &str, rect: RECT, color: COLORREF) {
        unsafe {
            if self.hfont == 0 {
                if let Some(lf) = &self.font {
                    self.hfont = CreateFontIndirectW(lf);
                }
            }
            let font = if self.hfont != 0 { self.hfont } else { GetStockObject(DEFAULT_GUI_FONT) };
            let old = SelectObject(hdc, font);
            SetTextColor(hdc, color);
            SetBkMode(hdc, TRANSPARENT);
            let w: Vec<u16> = text.encode_utf16().collect();
            // Centred vertically: measure first.
            let mut measure = rect;
            DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut measure, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT);
            let height = measure.bottom - measure.top;
            let top = rect.top + ((rect.bottom - rect.top - height) / 2).max(0);
            let mut r = RECT { top, bottom: top + height, ..rect };
            DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
            SelectObject(hdc, old);
        }
    }
}

// ---------------------------------------------------------------------------
// The window procedure.

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        // lParam: CREATESTRUCTW, whose first field is the creation parameter
        // (a reference to the view, handed over to the window).
        let view = unsafe { *(l as *const *const View) };
        if !view.is_null() {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, view as isize) };
            WINDOWS_TOOK.with(|t| t.set(true));
            WINDOWS.fetch_add(1, Ordering::SeqCst);
        }
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const View;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(ptr));
        }
        WINDOWS.fetch_sub(1, Ordering::SeqCst);
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    // Hold a reference while handling (the window could go meanwhile).
    let view = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if hdc != 0 {
            let _ = catch_unwind(AssertUnwindSafe(|| view.paint(hwnd, hdc)));
            // Always: a paint that never ends would come back forever.
            unsafe { EndPaint(hwnd, &ps) };
        }
        return 0;
    }
    let handled = catch_unwind(AssertUnwindSafe(|| handle(&view, hwnd, msg, w, l)));
    match handled {
        Ok(Some(r)) => r,
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn handle(view: &View, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_ERASEBKGND => Some(1),
        WM_SIZE | WM_DPICHANGED_AFTERPARENT => {
            view.relayout(hwnd);
            Some(0)
        }
        WM_PRINTCLIENT => {
            if w != 0 && (l & PRF_CLIENT) != 0 {
                view.paint(hwnd, w as HDC);
            }
            Some(0)
        }
        WM_VSCROLL => {
            view.on_vscroll(hwnd, (w & 0xFFFF) as u32);
            Some(0)
        }
        WM_MOUSEWHEEL => {
            view.on_wheel(hwnd, ((w >> 16) & 0xFFFF) as u16 as i16);
            Some(0)
        }
        WM_KEYDOWN => view.on_key(hwnd, w).then_some(0),
        WM_LBUTTONDOWN => {
            unsafe { SetFocus(hwnd) };
            Some(0)
        }
        WM_GETDLGCODE => Some(DLGC_WANTARROWS | DLGC_WANTCHARS),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_fits_the_widest_page_and_stacks() {
        let l = Layout::new(&[(612.0, 792.0), (306.0, 396.0), (792.0, 612.0)], (816, 600), 96);
        // The landscape page is the widest: it fills 816 - 2 * 12.
        assert_eq!(l.pages[2].2, 792);
        assert_eq!(l.pages[2].1, 12);
        assert_eq!(l.pages[0].2, 612);
        assert_eq!(l.pages[1].2, 306, "half as large stays half as large");
        assert_eq!(l.pages[0].0, 12);
        assert_eq!(l.pages[1].0, 12 + l.pages[0].3 + 10);
        assert_eq!(l.total, l.pages[2].0 + l.pages[2].3 + 12);
        assert_eq!(l.max_scroll(), l.total - 600);
        assert_eq!(l.visible(0), 0..1);
        assert_eq!(l.visible(l.pages[1].0), 1..3);
        assert_eq!(l.visible(l.max_scroll()).end, 3);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let a = Layout::new(&[(100.0, 100.0)], (400, 400), 96);
        let b = Layout::new(&[(100.0, 100.0)], (800, 800), 192);
        assert_eq!(b.pages[0].0, 2 * a.pages[0].0, "margins in device-independent pixels");
        assert_eq!(b.pages[0].2, 2 * a.pages[0].2);
        assert_eq!(Layout::new(&[], (100, 100), 96).total, 0);
        // A window narrower than the margins still lays out.
        let tiny = Layout::new(&[(100.0, 100.0)], (5, 5), 96);
        assert!(tiny.pages[0].2 >= 1);
    }

    #[test]
    fn messages_for_every_error() {
        for e in [Error::Password, Error::Encrypted, Error::Invalid, Error::NoPage, Error::FileTooLarge] {
            let m = Message::from(e);
            assert!(!m.text(false).is_empty() && !m.text(true).is_empty());
        }
        assert_eq!(Message::from(Error::Password), Message::Password);
    }
}
