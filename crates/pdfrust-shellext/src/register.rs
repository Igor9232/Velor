//! `DllRegisterServer` / `DllUnregisterServer`: the per-user registry data
//! of `pdfrust-app`'s `install/shellext.rs` (compiled in here as
//! `crate::regdata`), written below `HKEY_CURRENT_USER`. The installer
//! writes the same list itself; these exports exist for `regsvr32` and
//! are never called by the program or the tests.

use crate::com::*;
use crate::regdata::{RegData, RegKey, entries, removal};
use crate::win::*;

fn path_of_this_dll() -> Option<std::path::PathBuf> {
    let mut buf = vec![0u16; 32768];
    // SAFETY: the buffer's length is passed.
    let n = unsafe { GetModuleFileNameW(this_module(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    use std::os::windows::ffi::OsStringExt;
    Some(std::ffi::OsString::from_wide(&buf[..n]).into())
}

pub fn register() -> HRESULT {
    let Some(path) = path_of_this_dll() else { return E_FAIL };
    for e in entries(&path) {
        let key = wide(&e.key);
        let mut hkey: HKEY = 0;
        // SAFETY: plain registry calls with NUL-terminated strings.
        let rc = unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut hkey, std::ptr::null_mut())
        };
        if rc != ERROR_SUCCESS {
            return hresult_from_win32(rc);
        }
        let (kind, text) = match &e.data {
            RegData::Sz(s) => (REG_SZ, s),
            RegData::ExpandSz(s) => (REG_EXPAND_SZ, s),
        };
        let data = wide(text);
        let name = e.name.as_deref().map(wide);
        let rc = unsafe {
            RegSetValueExW(
                hkey,
                name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                0,
                kind,
                data.as_ptr() as *const u8,
                (data.len() * 2) as u32,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if rc != ERROR_SUCCESS {
            return hresult_from_win32(rc);
        }
    }
    notify();
    S_OK
}

pub fn unregister() -> HRESULT {
    let mut result = S_OK;
    for k in removal() {
        let rc = match &k {
            RegKey::Tree(key) => delete_tree(key),
            RegKey::TreeIfDefault { key, expected } => {
                if default_value(key).is_some_and(|v| v.eq_ignore_ascii_case(expected)) {
                    delete_tree(key)
                } else {
                    ERROR_SUCCESS
                }
            }
            RegKey::Value { key, name } => {
                let (key, name) = (wide(key), wide(name));
                unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) }
            }
        };
        if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND && result == S_OK {
            result = hresult_from_win32(rc);
        }
    }
    notify();
    result
}

fn delete_tree(key: &str) -> i32 {
    let k = wide(key);
    // SAFETY: deletes the subtree, then the key itself.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr()) };
    if rc != ERROR_SUCCESS {
        return rc;
    }
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, k.as_ptr()) }
}

fn default_value(key: &str) -> Option<String> {
    let k = wide(key);
    let mut hkey: HKEY = 0;
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        let mut kind = 0u32;
        let rc = RegQueryValueExW(hkey, std::ptr::null(), std::ptr::null_mut(), &mut kind, buf.as_mut_ptr() as *mut u8, &mut len);
        RegCloseKey(hkey);
        if rc != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        let n = (len as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        Some(s.trim_end_matches('\0').to_string())
    }
}

fn notify() {
    // SAFETY: no item lists for this event.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}

fn hresult_from_win32(rc: i32) -> HRESULT {
    if rc <= 0 { rc } else { ((rc as u32 & 0xFFFF) | 0x8007_0000) as i32 }
}
