//! The COM plumbing, written by hand: GUIDs, HRESULTs, the `IUnknown`
//! part every interface starts with, the class factory, the DLL's object
//! count, reading an `IStream`, and the panic guard every entry point
//! goes through.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub type HRESULT = i32;

pub const S_OK: HRESULT = 0;
pub const S_FALSE: HRESULT = 1;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_UNEXPECTED: HRESULT = 0x8000_FFFF_u32 as i32;
pub const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const CLASS_E_NOAGGREGATION: HRESULT = 0x8004_0110_u32 as i32;
pub const CLASS_E_CLASSNOTAVAILABLE: HRESULT = 0x8004_0111_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_ALREADY_INITIALIZED)`: `Initialize` twice.
pub const E_ALREADY_INITIALIZED: HRESULT = 0x8007_04DF_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_FILE_TOO_LARGE)`.
pub const E_FILE_TOO_LARGE: HRESULT = 0x8007_00DF_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_PASSWORD)`: the file needs a password.
pub const E_PASSWORD: HRESULT = 0x8007_0056_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_BAD_FORMAT)`: not a PDF we can read.
pub const E_BAD_FORMAT: HRESULT = 0x8007_000B_u32 as i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const fn hex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => panic!("not a GUID"),
    }
}

/// A GUID from its registry form `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`
/// (at compile time).
pub const fn guid(s: &str) -> GUID {
    let b = s.as_bytes();
    assert!(b.len() == 38 && b[0] == b'{' && b[37] == b'}');
    let mut digits = [0u8; 32];
    let (mut i, mut n) = (1, 0);
    while i < 37 {
        if b[i] != b'-' {
            digits[n] = hex(b[i]);
            n += 1;
        }
        i += 1;
    }
    assert!(n == 32);
    let mut v = [0u8; 16];
    let mut k = 0;
    while k < 16 {
        v[k] = digits[2 * k] << 4 | digits[2 * k + 1];
        k += 1;
    }
    GUID {
        data1: u32::from_be_bytes([v[0], v[1], v[2], v[3]]),
        data2: u16::from_be_bytes([v[4], v[5]]),
        data3: u16::from_be_bytes([v[6], v[7]]),
        data4: [v[8], v[9], v[10], v[11], v[12], v[13], v[14], v[15]],
    }
}

pub const IID_IUNKNOWN: GUID = guid("{00000000-0000-0000-C000-000000000046}");
pub const IID_ICLASSFACTORY: GUID = guid("{00000001-0000-0000-C000-000000000046}");
pub const IID_IINITIALIZEWITHSTREAM: GUID = guid("{B824B49D-22AC-4161-AC8A-9916E8FA3F7F}");
pub const IID_ITHUMBNAILPROVIDER: GUID = guid("{E357FCCD-A995-4576-B01F-234630154E96}");
pub const IID_IPREVIEWHANDLER: GUID = guid("{8895B1C6-B41F-4C1C-A562-0D564250836F}");
pub const IID_IPREVIEWHANDLERVISUALS: GUID = guid("{196BF9A5-B346-4EF0-AA1E-5DCDB76768B1}");
pub const IID_IPREVIEWHANDLERFRAME: GUID = guid("{FEC87AAF-35F9-447A-ADB7-20234491401A}");
pub const IID_IOBJECTWITHSITE: GUID = guid("{FC4801A3-2BA9-11CF-A229-00AA003D7352}");
pub const IID_IOLEWINDOW: GUID = guid("{00000114-0000-0000-C000-000000000046}");

/// Objects of this DLL alive (class factories included) plus
/// `IClassFactory::LockServer` locks: `DllCanUnloadNow` says yes at 0.
static ALIVE: AtomicUsize = AtomicUsize::new(0);

pub fn alive() -> usize {
    ALIVE.load(Ordering::SeqCst)
}

pub fn retain_module() {
    ALIVE.fetch_add(1, Ordering::SeqCst);
}

pub fn release_module() {
    // Never below 0, whatever a host does with LockServer.
    let mut n = ALIVE.load(Ordering::SeqCst);
    while n > 0 {
        match ALIVE.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(now) => n = now,
        }
    }
}

/// Run an entry point; a panic becomes `E_UNEXPECTED` instead of unwinding
/// into the host (which would abort it).
pub fn guard(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_UNEXPECTED)
}

/// The first three entries of every vtable.
#[repr(C)]
pub struct IUnknownVtbl {
    pub query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// Call `IUnknown::AddRef` / `Release` / `QueryInterface` on any interface
/// pointer.
pub unsafe fn unknown(p: *mut c_void) -> &'static IUnknownVtbl {
    unsafe { &**(p as *const *const IUnknownVtbl) }
}

pub unsafe fn add_ref_raw(p: *mut c_void) {
    if !p.is_null() {
        unsafe { (unknown(p).add_ref)(p) };
    }
}

pub unsafe fn release_raw(p: *mut c_void) {
    if !p.is_null() {
        unsafe { (unknown(p).release)(p) };
    }
}

/// A COM object of this DLL: a heap block whose interface fields are
/// vtable pointers. `interface` maps an IID to the address of the field
/// (or null); `IUnknown` gives the first one.
pub unsafe trait ComObject: Sized + 'static {
    fn refs(&self) -> &AtomicU32;
    fn interface(&self, iid: &GUID) -> *mut c_void;
}

/// Put `obj` on the heap with one reference, query `iid` into `ppv`, and
/// drop that first reference again (so a failed query frees it).
pub unsafe fn create<T: ComObject>(obj: T, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    if iid.is_null() {
        return E_POINTER;
    }
    obj.refs().store(1, Ordering::SeqCst);
    retain_module();
    let raw = Box::into_raw(Box::new(obj));
    // SAFETY: `raw` is a live object with one reference.
    let hr = unsafe { query::<T>(&*raw, &*iid, ppv) };
    unsafe { release_object(raw) };
    hr
}

unsafe fn query<T: ComObject>(obj: &T, iid: &GUID, ppv: *mut *mut c_void) -> HRESULT {
    let p = obj.interface(iid);
    if p.is_null() {
        return E_NOINTERFACE;
    }
    obj.refs().fetch_add(1, Ordering::SeqCst);
    unsafe { *ppv = p };
    S_OK
}

unsafe fn release_object<T: ComObject>(raw: *mut T) -> u32 {
    let left = unsafe { (*raw).refs().fetch_sub(1, Ordering::SeqCst) } - 1;
    if left == 0 {
        // A panic in a destructor must not unwind into the host.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(raw) })));
        release_module();
    }
    left
}

/// The object behind interface pointer `this`, whose vtable field is at
/// byte offset `OFF`.
pub unsafe fn this<'a, T, const OFF: usize>(this: *mut c_void) -> &'a T {
    unsafe { &*((this as *mut u8).sub(OFF) as *const T) }
}

pub unsafe extern "system" fn qi<T: ComObject, const OFF: usize>(
    me: *mut c_void,
    iid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    guard(|| {
        if ppv.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if iid.is_null() {
            return E_POINTER;
        }
        unsafe { query(this::<T, OFF>(me), &*iid, ppv) }
    })
}

pub unsafe extern "system" fn add_ref<T: ComObject, const OFF: usize>(me: *mut c_void) -> u32 {
    unsafe { this::<T, OFF>(me) }.refs().fetch_add(1, Ordering::SeqCst) + 1
}

pub unsafe extern "system" fn release<T: ComObject, const OFF: usize>(me: *mut c_void) -> u32 {
    let raw = unsafe { (me as *mut u8).sub(OFF) as *mut T };
    unsafe { release_object(raw) }
}

/// `IUnknownVtbl` of the interface at offset `OFF` of `T`.
pub const fn unknown_vtbl<T: ComObject, const OFF: usize>() -> IUnknownVtbl {
    IUnknownVtbl { query_interface: qi::<T, OFF>, add_ref: add_ref::<T, OFF>, release: release::<T, OFF> }
}

// ---------------------------------------------------------------------------
// Class factory.

#[repr(C)]
struct ClassFactoryVtbl {
    unknown: IUnknownVtbl,
    create_instance: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

/// Makes the objects of one class.
#[repr(C)]
pub struct ClassFactory {
    vtbl: *const ClassFactoryVtbl,
    refs: AtomicU32,
    make: unsafe fn(*const GUID, *mut *mut c_void) -> HRESULT,
}

const CF_OFF: usize = std::mem::offset_of!(ClassFactory, vtbl);

static CLASS_FACTORY_VTBL: ClassFactoryVtbl = ClassFactoryVtbl {
    unknown: unknown_vtbl::<ClassFactory, CF_OFF>(),
    create_instance: cf_create_instance,
    lock_server: cf_lock_server,
};

unsafe impl ComObject for ClassFactory {
    fn refs(&self) -> &AtomicU32 {
        &self.refs
    }
    fn interface(&self, iid: &GUID) -> *mut c_void {
        if *iid == IID_IUNKNOWN || *iid == IID_ICLASSFACTORY {
            &self.vtbl as *const _ as *mut c_void
        } else {
            std::ptr::null_mut()
        }
    }
}

impl ClassFactory {
    /// A factory whose `CreateInstance` calls `make(riid, ppv)`, queried
    /// for `iid` into `ppv`.
    pub unsafe fn create(make: unsafe fn(*const GUID, *mut *mut c_void) -> HRESULT, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        unsafe { create(ClassFactory { vtbl: &CLASS_FACTORY_VTBL, refs: AtomicU32::new(0), make }, iid, ppv) }
    }
}

unsafe extern "system" fn cf_create_instance(me: *mut c_void, outer: *mut c_void, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    guard(|| {
        if ppv.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if !outer.is_null() {
            return CLASS_E_NOAGGREGATION;
        }
        let f = unsafe { this::<ClassFactory, CF_OFF>(me) };
        unsafe { (f.make)(iid, ppv) }
    })
}

unsafe extern "system" fn cf_lock_server(_me: *mut c_void, lock: i32) -> HRESULT {
    guard(|| {
        if lock != 0 {
            retain_module();
        } else {
            release_module();
        }
        S_OK
    })
}

// ---------------------------------------------------------------------------
// IStream (only `Read` and `Stat` are used).

#[repr(C)]
struct IStreamVtbl {
    unknown: IUnknownVtbl,
    read: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> HRESULT,
    write: usize,
    seek: usize,
    set_size: usize,
    copy_to: usize,
    commit: usize,
    revert: usize,
    lock_region: usize,
    unlock_region: usize,
    stat: unsafe extern "system" fn(*mut c_void, *mut StatStg, u32) -> HRESULT,
    clone: usize,
}

#[repr(C)]
struct StatStg {
    name: *mut u16,
    kind: u32,
    size: u64,
    mtime: u64,
    ctime: u64,
    atime: u64,
    mode: u32,
    locks: u32,
    clsid: GUID,
    state: u32,
    reserved: u32,
}

const STATFLAG_NONAME: u32 = 1;

/// Read the rest of `stream` (from its current position), at most
/// `max` bytes; `Err(E_FILE_TOO_LARGE)` beyond that.
pub unsafe fn read_stream(stream: *mut c_void, max: usize) -> Result<Vec<u8>, HRESULT> {
    if stream.is_null() {
        return Err(E_INVALIDARG);
    }
    let vtbl = unsafe { &**(stream as *const *const IStreamVtbl) };
    // The size, when the stream knows it: refuse early, allocate once.
    let mut st: StatStg = unsafe { std::mem::zeroed() };
    let mut hint = 0usize;
    if unsafe { (vtbl.stat)(stream, &mut st, STATFLAG_NONAME) } >= 0 {
        if st.size > max as u64 {
            return Err(E_FILE_TOO_LARGE);
        }
        hint = st.size as usize;
    }
    let mut data: Vec<u8> = Vec::new();
    data.try_reserve_exact(hint).map_err(|_| E_OUTOFMEMORY)?;
    const CHUNK: usize = 1 << 20;
    loop {
        if data.len() > max {
            return Err(E_FILE_TOO_LARGE);
        }
        if data.capacity() - data.len() < CHUNK {
            data.try_reserve(CHUNK).map_err(|_| E_OUTOFMEMORY)?;
        }
        let spare = data.spare_capacity_mut();
        let want = spare.len().min(CHUNK) as u32;
        let mut got = 0u32;
        let hr = unsafe { (vtbl.read)(stream, spare.as_mut_ptr() as *mut c_void, want, &mut got) };
        if hr < 0 {
            return Err(hr);
        }
        let got = (got as usize).min(want as usize);
        // SAFETY: the stream wrote `got` bytes into the spare capacity.
        unsafe { data.set_len(data.len() + got) };
        if got == 0 || hr == S_FALSE {
            break;
        }
    }
    if data.len() > max {
        return Err(E_FILE_TOO_LARGE);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_parse() {
        let g = guid("{E357FCCD-A995-4576-B01F-234630154E96}");
        assert_eq!(g.data1, 0xE357FCCD);
        assert_eq!(g.data2, 0xA995);
        assert_eq!(g.data3, 0x4576);
        assert_eq!(g.data4, [0xB0, 0x1F, 0x23, 0x46, 0x30, 0x15, 0x4E, 0x96]);
        assert_eq!(guid("{e357fccd-a995-4576-b01f-234630154e96}"), g);
    }

    #[test]
    fn module_count_never_goes_negative() {
        let before = alive();
        release_module();
        assert!(alive() <= before);
        retain_module();
        release_module();
    }
}
