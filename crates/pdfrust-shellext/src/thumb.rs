//! The thumbnail provider: `IInitializeWithStream` + `IThumbnailProvider`.
//!
//! `Initialize` reads the file (at most `render::MAX_FILE_BYTES`) from the
//! stream; `GetThumbnail(cx)` renders page 1 fitted into `cx` x `cx` as a
//! 32-bit top-down DIB section (BGRA, opaque on white, `WTSAT_RGB`). Files
//! that need a password, broken files and pages beyond the bounds fail, so
//! Explorer shows the type's icon instead.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::AtomicU32;

use crate::com::*;
use crate::render::{self, Document, Error};
use crate::win::*;

/// `WTS_ALPHATYPE::WTSAT_RGB`.
const WTSAT_RGB: u32 = 1;

#[repr(C)]
struct InitVtbl {
    unknown: IUnknownVtbl,
    initialize: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct ThumbVtbl {
    unknown: IUnknownVtbl,
    get_thumbnail: unsafe extern "system" fn(*mut c_void, u32, *mut HBITMAP, *mut u32) -> HRESULT,
}

#[repr(C)]
pub struct Thumbnail {
    init: *const InitVtbl,
    thumb: *const ThumbVtbl,
    refs: AtomicU32,
    state: RefCell<State>,
}

enum State {
    Empty,
    Bytes(Vec<u8>),
    Open(Document),
    Failed(Error),
}

const INIT: usize = std::mem::offset_of!(Thumbnail, init);
const THUMB: usize = std::mem::offset_of!(Thumbnail, thumb);

static INIT_VTBL: InitVtbl = InitVtbl { unknown: unknown_vtbl::<Thumbnail, INIT>(), initialize };
static THUMB_VTBL: ThumbVtbl = ThumbVtbl { unknown: unknown_vtbl::<Thumbnail, THUMB>(), get_thumbnail };

unsafe impl ComObject for Thumbnail {
    fn refs(&self) -> &AtomicU32 {
        &self.refs
    }
    fn interface(&self, iid: &GUID) -> *mut c_void {
        if *iid == IID_IUNKNOWN || *iid == IID_IINITIALIZEWITHSTREAM {
            &self.init as *const _ as *mut c_void
        } else if *iid == IID_ITHUMBNAILPROVIDER {
            &self.thumb as *const _ as *mut c_void
        } else {
            std::ptr::null_mut()
        }
    }
}

/// `IClassFactory::CreateInstance` of the thumbnail class.
pub unsafe fn create(iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let obj = Thumbnail { init: &INIT_VTBL, thumb: &THUMB_VTBL, refs: AtomicU32::new(0), state: RefCell::new(State::Empty) };
    unsafe { crate::com::create(obj, iid, ppv) }
}

pub fn hresult(e: Error) -> HRESULT {
    match e {
        Error::FileTooLarge => E_FILE_TOO_LARGE,
        Error::Password | Error::Encrypted => E_PASSWORD,
        Error::Invalid | Error::NoPage => E_BAD_FORMAT,
        Error::PageTooComplex | Error::RenderFailed => E_FAIL,
    }
}

unsafe extern "system" fn initialize(me: *mut c_void, stream: *mut c_void, _mode: u32) -> HRESULT {
    guard(|| {
        let this = unsafe { this::<Thumbnail, INIT>(me) };
        let Ok(mut state) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
        if !matches!(*state, State::Empty) {
            return E_ALREADY_INITIALIZED;
        }
        match unsafe { read_stream(stream, render::MAX_FILE_BYTES) } {
            Ok(bytes) => {
                *state = State::Bytes(bytes);
                S_OK
            }
            Err(hr) => hr,
        }
    })
}

unsafe extern "system" fn get_thumbnail(me: *mut c_void, cx: u32, phbmp: *mut HBITMAP, palpha: *mut u32) -> HRESULT {
    guard(|| {
        if phbmp.is_null() {
            return E_POINTER;
        }
        unsafe { *phbmp = 0 };
        if !palpha.is_null() {
            unsafe { *palpha = 0 };
        }
        if cx == 0 {
            return E_INVALIDARG;
        }
        let this = unsafe { this::<Thumbnail, THUMB>(me) };
        let Ok(mut state) = this.state.try_borrow_mut() else { return E_UNEXPECTED };
        // Opened once; Explorer may ask again for another size.
        if matches!(*state, State::Bytes(_)) {
            if let State::Bytes(bytes) = std::mem::replace(&mut *state, State::Empty) {
                *state = match Document::open(bytes) {
                    Ok(doc) => State::Open(doc),
                    Err(e) => State::Failed(e),
                };
            }
        }
        let bitmap = match &*state {
            State::Open(doc) => doc.render(0, cx, cx),
            State::Failed(e) => Err(*e),
            State::Empty | State::Bytes(_) => return E_UNEXPECTED,
        };
        drop(state);
        let bitmap = match bitmap {
            Ok(b) => b,
            Err(e) => return hresult(e),
        };
        let hbmp = dib_section(&bitmap);
        if hbmp == 0 {
            return E_OUTOFMEMORY;
        }
        unsafe { *phbmp = hbmp };
        if !palpha.is_null() {
            unsafe { *palpha = WTSAT_RGB };
        }
        S_OK
    })
}

/// A top-down 32-bit DIB section holding `b` (0 on failure).
pub fn dib_section(b: &render::Bitmap) -> HBITMAP {
    let bmi = BITMAPINFO::top_down(b.width as i32, b.height as i32);
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: plain GDI calls; the section has exactly width * height * 4
    // bytes (32 bpp rows need no padding).
    unsafe {
        let hbmp = CreateDIBSection(0, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
        if hbmp == 0 || bits.is_null() {
            if hbmp != 0 {
                DeleteObject(hbmp);
            }
            return 0;
        }
        std::ptr::copy_nonoverlapping(b.bgra.as_ptr(), bits as *mut u8, b.bgra.len());
        hbmp
    }
}
