//! `pdfrust_shell.dll`: Windows Explorer shell extension for PDF files.
//!
//! * Thumbnail provider (`IInitializeWithStream` + `IThumbnailProvider`):
//!   page 1 on the CPU, fitted into the requested square (`thumb.rs`).
//! * Preview handler (`IInitializeWithStream`, `IPreviewHandler`,
//!   `IObjectWithSite`, `IOleWindow`, `IPreviewHandlerVisuals`): the pages
//!   in a scrolling child window of the preview pane (`preview.rs`).
//!
//! Exports: `DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`,
//! `DllUnregisterServer` (per user; the installer normally writes the same
//! registry data, see `pdfrust-app/src/install/shellext.rs`).
//!
//! Rules for code here (it runs inside explorer.exe's thumbnail host,
//! prevhost.exe or dllhost.exe): every entry point catches panics and
//! returns an HRESULT; no thread outlives a call (`render::isolated`); no
//! GPU, no files written, no logging, no network; bounded input and output
//! (`render`); the object count behind `DllCanUnloadNow` covers every
//! object and class factory handed out.
//!
//! Hand-written COM (vtables as `#[repr(C)]` structs of `extern "system"`
//! functions), like the rest of the project's Windows code.

pub mod render;

#[cfg(windows)]
mod com;
#[cfg(windows)]
mod preview;
// (`dead_code` is allowed inside the file itself.)
#[path = "../../pdfrust-app/src/install/shellext.rs"]
mod regdata;
#[cfg(windows)]
mod register;
#[cfg(windows)]
mod thumb;
#[cfg(windows)]
mod win;

#[cfg(windows)]
mod exports {
    use std::ffi::c_void;

    use crate::com::*;

    pub const CLSID_THUMBNAIL: GUID = guid(crate::regdata::THUMBNAIL_CLSID);
    pub const CLSID_PREVIEW: GUID = guid(crate::regdata::PREVIEW_CLSID);

    /// # Safety
    /// COM calling convention: valid pointers or null.
    #[no_mangle]
    pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        guard(|| {
            if ppv.is_null() {
                return E_POINTER;
            }
            unsafe { *ppv = std::ptr::null_mut() };
            if clsid.is_null() || iid.is_null() {
                return E_INVALIDARG;
            }
            let clsid = unsafe { *clsid };
            let make: unsafe fn(*const GUID, *mut *mut c_void) -> HRESULT = if clsid == CLSID_THUMBNAIL {
                crate::thumb::create
            } else if clsid == CLSID_PREVIEW {
                crate::preview::create
            } else {
                return CLASS_E_CLASSNOTAVAILABLE;
            };
            unsafe { ClassFactory::create(make, iid, ppv) }
        })
    }

    #[no_mangle]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        if alive() == 0 { S_OK } else { S_FALSE }
    }

    #[no_mangle]
    pub extern "system" fn DllRegisterServer() -> HRESULT {
        guard(crate::register::register)
    }

    #[no_mangle]
    pub extern "system" fn DllUnregisterServer() -> HRESULT {
        guard(crate::register::unregister)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn class_ids_match_the_registry_data() {
            assert_eq!(CLSID_THUMBNAIL.data1, 0x7C3B1A52);
            assert_eq!(CLSID_PREVIEW.data1, 0xA4E9C2D7);
            assert_eq!(guid(crate::regdata::THUMBNAIL_SHELLEX), IID_ITHUMBNAILPROVIDER);
            assert_eq!(guid(crate::regdata::PREVIEW_SHELLEX), IID_IPREVIEWHANDLER);
        }
    }
}
