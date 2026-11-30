//! The Windows functions the installer needs, declared by hand (as in
//! `startup.rs`): the registry under `HKEY_CURRENT_USER`, known folders,
//! `.lnk` shortcuts through the shell's COM objects, the shell's change
//! notification, message boxes, finding and closing running copies of the
//! program, and deleting a program file once its process has exited.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

type HKEY = isize;
type HANDLE = isize;
type HWND = isize;
type HRESULT = i32;

/// NUL-terminated UTF-16.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn win32(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

fn hresult(hr: HRESULT) -> io::Result<()> {
    if hr >= 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("HRESULT {:#010x}", hr as u32)))
    }
}

// ------------------------------------------------------------------ registry

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        hkey: HKEY,
        subkey: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        sam: u32,
        sa: *const c_void,
        result: *mut HKEY,
        disposition: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(hkey: HKEY, subkey: *const u16, options: u32, sam: u32, result: *mut HKEY) -> i32;
    fn RegSetValueExW(hkey: HKEY, name: *const u16, reserved: u32, kind: u32, data: *const u8, len: u32) -> i32;
    fn RegQueryValueExW(hkey: HKEY, name: *const u16, reserved: *mut u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32;
    fn RegDeleteValueW(hkey: HKEY, name: *const u16) -> i32;
    fn RegDeleteTreeW(hkey: HKEY, subkey: *const u16) -> i32;
    fn RegDeleteKeyW(hkey: HKEY, subkey: *const u16) -> i32;
    fn RegQueryInfoKeyW(
        hkey: HKEY,
        class: *mut u16,
        class_len: *mut u32,
        reserved: *mut u32,
        subkeys: *mut u32,
        max_subkey_len: *mut u32,
        max_class_len: *mut u32,
        values: *mut u32,
        max_value_name_len: *mut u32,
        max_value_len: *mut u32,
        security_descriptor: *mut u32,
        last_write: *mut u64,
    ) -> i32;
    fn RegCloseKey(hkey: HKEY) -> i32;
}

const HKEY_CURRENT_USER: HKEY = 0x8000_0001u32 as i32 as isize;
const KEY_READ: u32 = 0x2_0019;
const KEY_WRITE: u32 = 0x2_0006;
const REG_NONE: u32 = 0;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_MORE_DATA: i32 = 234;

/// A registry value of the kinds the installer writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(String),
    /// `REG_EXPAND_SZ` (environment variables expanded by the reader).
    ExpandStr(String),
    Dword(u32),
    /// An empty `REG_NONE` value (what `OpenWithProgids` entries are).
    None,
}

/// An open key under `HKEY_CURRENT_USER`.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from RegCreateKeyExW / RegOpenKeyExW.
        unsafe { RegCloseKey(self.0) };
    }
}

/// Opens `path` (below `HKEY_CURRENT_USER`), creating it and its parents.
pub fn create_key(path: &str) -> io::Result<Key> {
    let p = wide(path);
    let mut k: HKEY = 0;
    // SAFETY: valid NUL-terminated string and out pointer.
    let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, null(), 0, KEY_READ | KEY_WRITE, null(), &mut k, null_mut()) };
    if r != ERROR_SUCCESS {
        return Err(win32(r));
    }
    Ok(Key(k))
}

/// Opens `path` for reading and writing; `None` when it does not exist.
pub fn open_key(path: &str) -> io::Result<Option<Key>> {
    let p = wide(path);
    let mut k: HKEY = 0;
    // SAFETY: valid NUL-terminated string and out pointer.
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_READ | KEY_WRITE, &mut k) };
    match r {
        ERROR_SUCCESS => Ok(Some(Key(k))),
        ERROR_FILE_NOT_FOUND => Ok(None),
        e => Err(win32(e)),
    }
}

impl Key {
    /// Sets value `name` (`""`: the key's default value).
    pub fn set(&self, name: &str, value: &Value) -> io::Result<()> {
        let n = wide(name);
        let (kind, bytes): (u32, Vec<u8>) = match value {
            Value::Str(s) => (REG_SZ, wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()),
            Value::ExpandStr(s) => (REG_EXPAND_SZ, wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()),
            Value::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
            Value::None => (REG_NONE, Vec::new()),
        };
        let data = if bytes.is_empty() { null() } else { bytes.as_ptr() };
        // SAFETY: `data` points to `bytes.len()` bytes (or is null for 0).
        let r = unsafe { RegSetValueExW(self.0, n.as_ptr(), 0, kind, data, bytes.len() as u32) };
        if r != ERROR_SUCCESS {
            return Err(win32(r));
        }
        Ok(())
    }

    /// Value `name`; `None` when there is none.
    pub fn get(&self, name: &str) -> io::Result<Option<Value>> {
        let n = wide(name);
        let mut buf: Vec<u8> = vec![0; 512];
        loop {
            let mut kind = 0u32;
            let mut len = buf.len() as u32;
            // SAFETY: `buf` has `len` writable bytes.
            let r = unsafe { RegQueryValueExW(self.0, n.as_ptr(), null_mut(), &mut kind, buf.as_mut_ptr(), &mut len) };
            match r {
                ERROR_SUCCESS => {
                    buf.truncate(len as usize);
                    return Ok(Some(match kind {
                        REG_SZ | REG_EXPAND_SZ => {
                            let units: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                            if kind == REG_EXPAND_SZ {
                                Value::ExpandStr(from_wide(&units))
                            } else {
                                Value::Str(from_wide(&units))
                            }
                        }
                        REG_DWORD if buf.len() == 4 => Value::Dword(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
                        _ => Value::None,
                    }));
                }
                ERROR_MORE_DATA => buf.resize(len as usize + 2, 0),
                ERROR_FILE_NOT_FOUND => return Ok(None),
                e => return Err(win32(e)),
            }
        }
    }

    /// Removes value `name` (nothing happens when it does not exist).
    pub fn delete_value(&self, name: &str) -> io::Result<()> {
        let n = wide(name);
        // SAFETY: valid key and string.
        match unsafe { RegDeleteValueW(self.0, n.as_ptr()) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            e => Err(win32(e)),
        }
    }

    /// (subkeys, values) the key has.
    pub fn counts(&self) -> io::Result<(u32, u32)> {
        let (mut subkeys, mut values) = (0u32, 0u32);
        // SAFETY: only the two counters are asked for; the rest are null.
        let r = unsafe {
            RegQueryInfoKeyW(
                self.0,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut subkeys,
                null_mut(),
                null_mut(),
                &mut values,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if r != ERROR_SUCCESS {
            return Err(win32(r));
        }
        Ok((subkeys, values))
    }
}

/// Removes key `path` with everything below it (nothing happens when it
/// does not exist).
pub fn delete_tree(path: &str) -> io::Result<()> {
    let p = wide(path);
    // SAFETY: valid NUL-terminated string.
    match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, p.as_ptr()) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => {}
        e => return Err(win32(e)),
    }
    // RegDeleteTreeW leaves the key itself on some Windows versions.
    // SAFETY: as above.
    match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr()) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        e => Err(win32(e)),
    }
}

/// Removes key `path` if it has neither subkeys nor values.
pub fn delete_if_empty(path: &str) -> io::Result<()> {
    let empty = match open_key(path)? {
        Some(k) => k.counts()? == (0, 0),
        None => return Ok(()),
    };
    if empty {
        let p = wide(path);
        // SAFETY: valid NUL-terminated string.
        match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr()) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => {}
            e => return Err(win32(e)),
        }
    }
    Ok(())
}

// ------------------------------------------------------------- shell, COM

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid(u32, u16, u16, [u8; 8]);

/// `%LOCALAPPDATA%\Programs`.
pub const FOLDER_USER_PROGRAMS: Guid = Guid(0x5CD7_AEE2, 0x2219, 0x4A67, [0xB8, 0x5D, 0x6C, 0x9C, 0xE1, 0x56, 0x60, 0xCB]);
/// The Start menu's `Programs` folder of the user.
pub const FOLDER_START_MENU_PROGRAMS: Guid =
    Guid(0xA77F_5D77, 0x2E2B, 0x44C3, [0xA6, 0xA2, 0xAB, 0xA6, 0x01, 0x05, 0x4A, 0x51]);
pub const FOLDER_DESKTOP: Guid = Guid(0xB4BF_CC3A, 0xDB2C, 0x424C, [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41]);

const CLSID_SHELL_LINK: Guid = Guid(0x0002_1401, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_ISHELL_LINK_W: Guid = Guid(0x0002_14F9, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_IPERSIST_FILE: Guid = Guid(0x0000_010B, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

#[link(name = "shell32")]
extern "system" {
    fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: HANDLE, path: *mut *mut u16) -> HRESULT;
    fn SHChangeNotify(event: i32, flags: u32, item1: *const c_void, item2: *const c_void);
    fn ShellExecuteW(hwnd: HWND, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, ctx: u32, iid: *const Guid, out: *mut *mut c_void) -> HRESULT;
    fn CoTaskMemFree(p: *mut c_void);
}

/// A known folder's path (`None` when Windows does not know it).
pub fn known_folder(id: Guid) -> Option<PathBuf> {
    const KF_FLAG_DONT_VERIFY: u32 = 0x4000;
    let mut p: *mut u16 = null_mut();
    // SAFETY: `p` receives a CoTaskMemAlloc'd string, freed below.
    let hr = unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY, 0, &mut p) };
    if p.is_null() {
        return None;
    }
    let out = (hr >= 0).then(|| {
        // SAFETY: a NUL-terminated string from the shell.
        let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        let s = unsafe { std::slice::from_raw_parts(p, len) };
        PathBuf::from(OsString::from_wide(s))
    });
    // SAFETY: allocated by the shell for us.
    unsafe { CoTaskMemFree(p.cast()) };
    out.filter(|p| !p.as_os_str().is_empty())
}

/// Tell Explorer that file associations changed (it refreshes icons and the
/// "Open with" lists).
pub fn notify_associations_changed() {
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0;
    // SAFETY: no items are passed with this event.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, null(), null()) };
}

/// Runs `f` on a thread of its own with COM set up (single-threaded
/// apartment, what the shell's objects want), whatever the caller's thread
/// has done with COM.
fn with_com<T: Send>(f: impl FnOnce() -> io::Result<T> + Send) -> io::Result<T> {
    std::thread::scope(|s| {
        s.spawn(|| {
            const COINIT_APARTMENTTHREADED: u32 = 0x2;
            const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
            // SAFETY: plain call; balanced with CoUninitialize below.
            let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let r = f();
            if hr >= 0 {
                // SAFETY: CoInitializeEx succeeded on this thread.
                unsafe { CoUninitialize() };
            }
            r
        })
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("the shell call panicked")))
    })
}

/// Opens `file` (a folder, a URI such as `ms-settings:`) the way Explorer
/// would; `params` are its arguments.
pub fn shell_open(file: &str, params: Option<&str>) -> io::Result<()> {
    let (file, params) = (file.to_owned(), params.map(str::to_owned));
    with_com(move || {
        let f = wide(&file);
        let p = params.as_deref().map(wide);
        let op = wide("open");
        const SW_SHOWNORMAL: i32 = 1;
        // SAFETY: NUL-terminated strings that outlive the call.
        let r = unsafe { ShellExecuteW(0, op.as_ptr(), f.as_ptr(), p.as_ref().map_or(null(), |p| p.as_ptr()), null(), SW_SHOWNORMAL) };
        if r > 32 {
            Ok(())
        } else {
            Err(io::Error::other(format!("ShellExecute failed ({r})")))
        }
    })
}

type Fn0 = unsafe extern "system" fn(*mut c_void) -> u32;

#[repr(C)]
struct UnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: Fn0,
    release: Fn0,
}

#[repr(C)]
struct ShellLinkVtbl {
    base: UnknownVtbl,
    get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> HRESULT,
    get_id_list: usize,
    set_id_list: usize,
    get_description: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
    set_description: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    get_working_directory: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
    set_working_directory: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    get_arguments: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
    set_arguments: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    get_hotkey: usize,
    set_hotkey: usize,
    get_show_cmd: usize,
    set_show_cmd: usize,
    get_icon_location: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut i32) -> HRESULT,
    set_icon_location: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
    set_relative_path: usize,
    resolve: usize,
    set_path: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
}

#[repr(C)]
struct PersistFileVtbl {
    base: UnknownVtbl,
    get_class_id: usize,
    is_dirty: usize,
    load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> HRESULT,
    save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
    save_completed: usize,
    get_cur_file: usize,
}

/// A COM interface pointer, released when dropped.
struct Com<V>(*mut c_void, std::marker::PhantomData<V>);

impl<V> Com<V> {
    fn vtbl(&self) -> &V {
        // SAFETY: a COM object starts with its vtable pointer.
        unsafe { &**(self.0 as *const *const V) }
    }
    fn query<W>(&self, iid: &Guid) -> io::Result<Com<W>> {
        let mut out = null_mut();
        // SAFETY: every vtable starts with IUnknown's.
        let unknown = unsafe { &**(self.0 as *const *const UnknownVtbl) };
        hresult(unsafe { (unknown.query_interface)(self.0, iid, &mut out) })?;
        Ok(Com(out, std::marker::PhantomData))
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        // SAFETY: as in `vtbl`; we hold one reference.
        unsafe {
            let unknown = &**(self.0 as *const *const UnknownVtbl);
            (unknown.release)(self.0);
        }
    }
}

fn shell_link() -> io::Result<Com<ShellLinkVtbl>> {
    const CLSCTX_INPROC_SERVER: u32 = 1;
    let mut out = null_mut();
    // SAFETY: valid GUIDs and out pointer.
    hresult(unsafe { CoCreateInstance(&CLSID_SHELL_LINK, null_mut(), CLSCTX_INPROC_SERVER, &IID_ISHELL_LINK_W, &mut out) })?;
    Ok(Com(out, std::marker::PhantomData))
}

/// What a `.lnk` file points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub target: PathBuf,
    pub arguments: String,
    pub working_dir: PathBuf,
    pub description: String,
    pub icon: PathBuf,
    pub icon_index: i32,
}

/// Writes the shortcut `lnk` (replacing one that is there).
pub fn write_shortcut(lnk: &Path, s: &Shortcut) -> io::Result<()> {
    let (lnk, s) = (lnk.to_owned(), s.clone());
    with_com(move || {
        let link = shell_link()?;
        let v = link.vtbl();
        let (target, args, dir, desc, icon) =
            (wide(&s.target), wide(&s.arguments), wide(&s.working_dir), wide(&s.description), wide(&s.icon));
        // SAFETY: NUL-terminated strings that outlive the calls.
        unsafe {
            hresult((v.set_path)(link.0, target.as_ptr()))?;
            hresult((v.set_arguments)(link.0, args.as_ptr()))?;
            hresult((v.set_working_directory)(link.0, dir.as_ptr()))?;
            hresult((v.set_description)(link.0, desc.as_ptr()))?;
            hresult((v.set_icon_location)(link.0, icon.as_ptr(), s.icon_index))?;
        }
        // The program's AppUserModelID: a pinned shortcut and the running
        // window share one taskbar button and Jump List.
        if let Err(e) = set_app_id(&link, crate::startup::APP_USER_MODEL_ID) {
            log::warn!("shortcut {}: cannot set the AppUserModelID: {e}", lnk.display());
        }
        let file: Com<PersistFileVtbl> = link.query(&IID_IPERSIST_FILE)?;
        let path = wide(&lnk);
        // SAFETY: as above.
        hresult(unsafe { (file.vtbl().save)(file.0, path.as_ptr(), 1) })
    })
}

const IID_IPROPERTY_STORE: Guid = Guid(0x886D_8EEB, 0x8CF2, 0x4446, [0x8D, 0x02, 0xCD, 0xBA, 0x1D, 0xBD, 0xCF, 0x99]);

#[repr(C)]
struct PropertyKey {
    fmtid: Guid,
    pid: u32,
}

/// `PKEY_AppUserModel_ID`.
const PKEY_APP_USER_MODEL_ID: PropertyKey =
    PropertyKey { fmtid: Guid(0x9F4C_2855, 0x9F79, 0x4B39, [0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3]), pid: 5 };

/// A `PROPVARIANT` holding a `VT_LPWSTR`.
#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved: [u16; 3],
    value: *const u16,
    pad: usize,
}

#[repr(C)]
struct PropertyStoreVtbl {
    base: UnknownVtbl,
    get_count: usize,
    get_at: usize,
    get_value: unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> HRESULT,
    set_value: unsafe extern "system" fn(*mut c_void, *const PropertyKey, *const PropVariant) -> HRESULT,
    commit: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

fn set_app_id(link: &Com<ShellLinkVtbl>, id: &str) -> io::Result<()> {
    const VT_LPWSTR: u16 = 31;
    let store: Com<PropertyStoreVtbl> = link.query(&IID_IPROPERTY_STORE)?;
    let w = wide(id);
    let value = PropVariant { vt: VT_LPWSTR, reserved: [0; 3], value: w.as_ptr(), pad: 0 };
    // SAFETY: the store copies the value; `w` outlives the call.
    unsafe {
        hresult((store.vtbl().set_value)(store.0, &PKEY_APP_USER_MODEL_ID, &value))?;
        hresult((store.vtbl().commit)(store.0))
    }
}

#[cfg(test)]
#[link(name = "ole32")]
extern "system" {
    fn PropVariantClear(v: *mut PropVariant) -> HRESULT;
}

/// The AppUserModelID stored in shortcut `lnk` (`None`: none).
#[cfg(test)]
pub fn read_app_id(lnk: &Path) -> io::Result<Option<String>> {
    let lnk = lnk.to_owned();
    with_com(move || {
        const VT_LPWSTR: u16 = 31;
        let link = shell_link()?;
        let file: Com<PersistFileVtbl> = link.query(&IID_IPERSIST_FILE)?;
        let path = wide(&lnk);
        // SAFETY: NUL-terminated path.
        hresult(unsafe { (file.vtbl().load)(file.0, path.as_ptr(), 0) })?;
        let store: Com<PropertyStoreVtbl> = link.query(&IID_IPROPERTY_STORE)?;
        let mut v = PropVariant { vt: 0, reserved: [0; 3], value: null(), pad: 0 };
        // SAFETY: the store fills `v`; it is cleared below.
        unsafe {
            hresult((store.vtbl().get_value)(store.0, &PKEY_APP_USER_MODEL_ID, &mut v))?;
            let out = (v.vt == VT_LPWSTR && !v.value.is_null()).then(|| {
                let len = (0..).take_while(|&i| *v.value.add(i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(v.value, len))
            });
            PropVariantClear(&mut v);
            Ok(out)
        }
    })
}

/// Reads the shortcut `lnk`.
pub fn read_shortcut(lnk: &Path) -> io::Result<Shortcut> {
    let lnk = lnk.to_owned();
    with_com(move || {
        let link = shell_link()?;
        let file: Com<PersistFileVtbl> = link.query(&IID_IPERSIST_FILE)?;
        let path = wide(&lnk);
        const STGM_READ: u32 = 0;
        // SAFETY: NUL-terminated path.
        hresult(unsafe { (file.vtbl().load)(file.0, path.as_ptr(), STGM_READ) })?;
        let v = link.vtbl();
        let mut buf = vec![0u16; 1024];
        let n = buf.len() as i32;
        const SLGP_RAWPATH: u32 = 0x4;
        let mut index = 0i32;
        // SAFETY: `buf` has `n` writable units for each call.
        unsafe {
            hresult((v.get_path)(link.0, buf.as_mut_ptr(), n, null_mut(), SLGP_RAWPATH))?;
            let target = PathBuf::from(from_wide(&buf));
            hresult((v.get_arguments)(link.0, buf.as_mut_ptr(), n))?;
            let arguments = from_wide(&buf);
            hresult((v.get_working_directory)(link.0, buf.as_mut_ptr(), n))?;
            let working_dir = PathBuf::from(from_wide(&buf));
            hresult((v.get_description)(link.0, buf.as_mut_ptr(), n))?;
            let description = from_wide(&buf);
            hresult((v.get_icon_location)(link.0, buf.as_mut_ptr(), n, &mut index))?;
            let icon = PathBuf::from(from_wide(&buf));
            Ok(Shortcut { target, arguments, working_dir, description, icon, icon_index: index })
        }
    })
}

// ------------------------------------------------------------ message boxes

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(hwnd: HWND, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn EnumWindows(callback: unsafe extern "system" fn(HWND, isize) -> i32, lparam: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: HWND, pid: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: HWND) -> i32;
    fn PostMessageW(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Buttons {
    Ok,
    OkCancel,
    YesNo,
    YesNoCancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Info,
    Question,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Ok,
    Yes,
    No,
    Cancel,
}

/// A message box titled "Velor".
pub fn message(text: &str, buttons: Buttons, icon: Icon) -> Answer {
    let b = match buttons {
        Buttons::Ok => 0x0,
        Buttons::OkCancel => 0x1,
        Buttons::YesNoCancel => 0x3,
        Buttons::YesNo => 0x4,
    };
    let i = match icon {
        Icon::Error => 0x10,
        Icon::Question => 0x20,
        Icon::Warning => 0x30,
        Icon::Info => 0x40,
    };
    const MB_SETFOREGROUND: u32 = 0x1_0000;
    let (t, c) = (wide(text), wide("Velor"));
    // SAFETY: NUL-terminated strings that outlive the call.
    match unsafe { MessageBoxW(0, t.as_ptr(), c.as_ptr(), b | i | MB_SETFOREGROUND) } {
        1 => Answer::Ok,
        6 => Answer::Yes,
        7 => Answer::No,
        _ => Answer::Cancel,
    }
}

// ---------------------------------------------------------------- processes

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn QueryFullProcessImageNameW(process: HANDLE, flags: u32, name: *mut u16, len: *mut u32) -> i32;
    fn WaitForSingleObject(handle: HANDLE, ms: u32) -> u32;
    fn CloseHandle(handle: HANDLE) -> i32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
}

#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    exe: [u16; 260],
}

const INVALID_HANDLE: HANDLE = -1;
const SYNCHRONIZE: u32 = 0x0010_0000;

/// Comparable form of a path: `\\?\` dropped, separators unified, lower case.
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

/// Processes (other than this one) running the program file `exe`.
pub fn processes_running(exe: &Path) -> Vec<u32> {
    let want = path_key(exe);
    let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let me = std::process::id();
    let mut out = Vec::new();
    const TH32CS_SNAPPROCESS: u32 = 0x2;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // SAFETY: a snapshot handle, closed below; `entry` has its size set.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE {
            return out;
        }
        let mut entry: ProcessEntry = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            if entry.pid != me && from_wide(&entry.exe).to_lowercase() == name {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.pid);
                if h != 0 {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0
                        && path_key(Path::new(&from_wide(&buf[..len as usize]))) == want
                    {
                        out.push(entry.pid);
                    }
                    CloseHandle(h);
                }
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    out
}

/// Waits until process `pid` has ended; `true` when it has (or never was).
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    // SAFETY: a process handle, closed below.
    unsafe {
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if h == 0 {
            return true;
        }
        let r = WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128 - 1) as u32);
        CloseHandle(h);
        r == 0
    }
}

unsafe extern "system" fn close_windows_of(hwnd: HWND, lparam: isize) -> i32 {
    const WM_CLOSE: u32 = 0x0010;
    // SAFETY: `lparam` is the `&[u32]` passed by `close_processes`.
    let pids = unsafe { &*(lparam as *const Vec<u32>) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pids.contains(&pid) && IsWindowVisible(hwnd) != 0 {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    1
}

/// Asks the processes `pids` to close (as the window's close button does)
/// and waits for them; `true` when all have ended.
pub fn close_processes(pids: &[u32], timeout: Duration) -> bool {
    let list: Vec<u32> = pids.to_vec();
    // SAFETY: the callback only reads `list`, which outlives the call.
    unsafe { EnumWindows(close_windows_of, &list as *const Vec<u32> as isize) };
    let end = Instant::now() + timeout;
    pids.iter().all(|&p| wait_for_exit(p, end.saturating_duration_since(Instant::now())))
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: HANDLE) -> HANDLE;
    fn SetFileInformationByHandle(file: HANDLE, class: i32, info: *const c_void, size: u32) -> i32;
}

/// Deletes the program file `exe` although a process (this one, or another)
/// runs from it, without any helper process: the file's data stream is
/// renamed to an alternate stream (the running image keeps that), then the
/// file is marked for deletion, with POSIX semantics where the file system
/// has them (the name is gone at once), else when the last handle closes.
pub fn delete_running(exe: &Path) -> io::Result<()> {
    const DELETE: u32 = 0x0001_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const SHARE_ALL: u32 = 0x7;
    const OPEN_EXISTING: u32 = 3;
    const FILE_RENAME_INFO: i32 = 3;
    const FILE_DISPOSITION_INFO: i32 = 4;
    const FILE_DISPOSITION_INFO_EX: i32 = 21;
    const FILE_DISPOSITION_FLAG_DELETE: u32 = 0x1;
    const FILE_DISPOSITION_FLAG_POSIX_SEMANTICS: u32 = 0x2;
    const FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE: u32 = 0x10;
    let p = wide(exe);
    let open = || {
        // SAFETY: NUL-terminated path; the handle is checked and closed.
        let h = unsafe { CreateFileW(p.as_ptr(), DELETE | SYNCHRONIZE, SHARE_ALL, null(), OPEN_EXISTING, 0, 0) };
        if h == INVALID_HANDLE || h == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(h)
        }
    };
    // FILE_RENAME_INFO: { union { BOOLEAN ReplaceIfExists; DWORD Flags };
    // HANDLE RootDirectory; DWORD FileNameLength; WCHAR FileName[] }.
    let stream: Vec<u16> = ":pdfrust-deleted".encode_utf16().collect();
    let mut info = vec![0u64; (24 + stream.len() * 2).div_ceil(8) + 1];
    // SAFETY: `info` is large enough and 8-byte aligned for the structure.
    unsafe {
        let base = info.as_mut_ptr().cast::<u8>();
        base.add(16).cast::<u32>().write((stream.len() * 2) as u32);
        std::ptr::copy_nonoverlapping(stream.as_ptr(), base.add(20).cast::<u16>(), stream.len());
    }
    let h = open()?;
    // SAFETY: valid handle and structure of the size given.
    let renamed = unsafe { SetFileInformationByHandle(h, FILE_RENAME_INFO, info.as_ptr().cast(), (info.len() * 8) as u32) } != 0;
    let rename_err = io::Error::last_os_error();
    // SAFETY: we own the handle.
    unsafe { CloseHandle(h) };
    if !renamed {
        return Err(rename_err);
    }
    let h = open()?;
    let flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
    // SAFETY: valid handle; FILE_DISPOSITION_INFO_EX is a DWORD,
    // FILE_DISPOSITION_INFO a BOOLEAN.
    let ok = unsafe {
        SetFileInformationByHandle(h, FILE_DISPOSITION_INFO_EX, (&flags as *const u32).cast(), 4) != 0
            || SetFileInformationByHandle(h, FILE_DISPOSITION_INFO, (&1u8 as *const u8).cast(), 1) != 0
    };
    let err = io::Error::last_os_error();
    // SAFETY: we own the handle; closing it deletes the file.
    unsafe { CloseHandle(h) };
    if ok {
        Ok(())
    } else {
        Err(err)
    }
}

/// Asks Windows to delete `path` at the next restart. Only works for
/// administrators (it writes below `HKEY_LOCAL_MACHINE`); the last resort
/// for a file that could not be removed otherwise.
pub fn delete_at_reboot(path: &Path) -> bool {
    const MOVEFILE_DELAY_UNTIL_REBOOT: u32 = 0x4;
    let p = wide(path);
    // SAFETY: NUL-terminated path; a null target means delete.
    unsafe { MoveFileExW(p.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_keys_ignore_case_prefix_and_trailing_separator() {
        assert_eq!(path_key(Path::new(r"\\?\C:\Users\X\")), path_key(Path::new("c:/users/x")));
    }

    #[test]
    fn a_running_program_file_is_deleted_without_a_helper() {
        let dir = std::env::temp_dir().join(format!("pdfrust-selfdelete-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("pdfrust.exe");
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE");
        std::fs::copy(&ping, &exe).unwrap();
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        assert!(std::fs::remove_file(&exe).is_err(), "a running program file cannot be deleted plainly");
        delete_running(&exe).expect("delete the running program file");
        // POSIX semantics (NTFS): the name is gone while it still runs.
        let gone_at_once = !exe.exists();
        assert!(child.try_wait().unwrap().is_none(), "the program still runs");
        let _ = child.kill();
        let _ = child.wait();
        for _ in 0..50 {
            if !exe.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!exe.exists(), "deleted (at once: {gone_at_once})");
        std::fs::remove_dir(&dir).expect("the folder is empty");
    }

    #[test]
    fn known_folders_resolve() {
        // Reading only: these are the folders a real install would use.
        let programs = known_folder(FOLDER_USER_PROGRAMS).expect("user programs folder");
        assert!(programs.ends_with("Programs"), "{}", programs.display());
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            assert_eq!(path_key(&programs), path_key(&Path::new(&local).join("Programs")));
        }
        let start = known_folder(FOLDER_START_MENU_PROGRAMS).expect("start menu");
        assert!(path_key(&start).ends_with(r"start menu\programs"), "{}", start.display());
        assert!(known_folder(FOLDER_DESKTOP).is_some());
    }
}
