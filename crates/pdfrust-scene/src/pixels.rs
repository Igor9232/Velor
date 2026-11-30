//! Storage for decoded image pixels.
//!
//! The pixels of a print image do not belong on the heap: one 240 Mpx image
//! is 1 GB of RGBA plus a third more for its mip pyramid, and a viewer shows
//! only a screenful of it at a time. Buffers of [`MAP_MIN_BYTES`] or more are
//! therefore a memory-mapped temporary file instead of a heap allocation.
//! The operating system keeps as much of it in RAM as is free and drops the
//! rest (after writing it to the file) when memory is needed elsewhere,
//! without touching the page file or the process's commit charge; a tile
//! that needs pixels that were dropped pages in just the rows it reads.
//!
//! The file is created in the system temporary directory and removed by the
//! operating system when the buffer is dropped or the process ends, however
//! it ends. If it cannot be created the buffer falls back to the heap, up to
//! a limit (see [`PixelBuf::try_zeroed`]): past it the image is not decoded,
//! rather than the process running out of memory.
//!
//! On Unix the file is created in a private directory (mode 0700, a name
//! nobody can guess, removed again right away) and unlinked at once; its
//! blocks are reserved (`posix_fallocate`) before it is mapped, so a full
//! disk fails the creation instead of raising SIGBUS on a later write.
//!
//! On Windows the file is sparse. A file that is merely extended has a
//! "valid data length" of zero, and NTFS must write zeros over everything
//! between that length and any page written back to the file before that
//! page. Pixels are written by many threads at once, in no particular order,
//! so the first page the system writes back (under memory pressure, or when
//! it trims dirty mapped pages) can be near the end of a 1 GB file:
//! measured here, writing back the last megabyte of a 1 GB buffer first took
//! 0.4 to 3.7 s (that is up to a gigabyte of zeros written to disk while
//! the file is locked against the page faults of the threads using it),
//! against about 1 ms for a sparse file (see `probe_mmap` in the tests and
//! PLAN.md section 10). A sparse file reserves no space, so instead of the
//! old full-size reservation a buffer is only created when the volume has
//! room for it and for every other live buffer (plus a margin); otherwise
//! it goes to the heap, as before when the reservation failed.

use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};

use memmap2::MmapMut;

/// Buffers of at least this many bytes (16 Mpx of RGBA) are file-backed.
pub(crate) const MAP_MIN_BYTES: usize = 64 << 20;

/// Free disk space left alone when creating file-backed buffers.
const DISK_RESERVE: u64 = 1 << 30;

/// Largest pixel buffer made at all, mapped or not (4 Gpx of RGBA; a print
/// image is a few hundred megapixels).
pub(crate) const MAX_BUF_BYTES: usize = 16 << 30;

/// Largest buffer of [`MAP_MIN_BYTES`] or more that goes to the heap when no
/// temporary file can be made for it: half of the physical memory free
/// right now (less a reserve), between 256 MB and 8 GB.
fn heap_limit() -> usize {
    let free = crate::available_memory().unwrap_or(8 << 30).saturating_sub(512 << 20);
    (free / 2).clamp(256 << 20, 8 << 30) as usize
}

/// Bytes of all live sparse buffers (space they may still take on disk).
static SPARSE_BYTES: AtomicU64 = AtomicU64::new(0);

/// `PDFRUST_NO_MMAP=1` keeps every buffer on the heap (to compare).
fn mapping_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_MMAP").is_some())
}

/// `PDFRUST_NO_SPARSE=1` reserves file-backed buffers at full size instead
/// of making them sparse (the previous behaviour, to compare).
fn sparse_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_SPARSE").is_some())
}

pub(crate) enum PixelBuf {
    Heap(Vec<u8>),
    Mapped {
        map: MmapMut,
        /// Keeps the delete-on-close file alive; dropped after `map`.
        _file: File,
        /// Disk space accounted for this buffer; released last.
        _space: Space,
    },
}

/// A share of [`SPARSE_BYTES`], given back on drop.
pub(crate) struct Space(u64);

impl Drop for Space {
    fn drop(&mut self) {
        SPARSE_BYTES.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// Whether a sparse buffer of `len` bytes may be created on a volume with
/// `free` bytes available while `live` bytes of sparse buffers exist.
fn fits_on_disk(free: u64, live: u64, len: u64) -> bool {
    free.saturating_sub(DISK_RESERVE).saturating_sub(live) >= len
}

impl PixelBuf {
    /// A zero-filled buffer of `len` bytes, on the heap if no temporary file
    /// can be made for it (whatever its size: for buffers derived from one
    /// that exists, like mip levels; decodes use [`PixelBuf::try_zeroed`]).
    pub(crate) fn zeroed(len: usize) -> Self {
        if len >= MAP_MIN_BYTES && !mapping_disabled() {
            match map_temp(len) {
                Ok(buf) => return buf,
                Err(e) => {
                    crate::record::warn_once!("image pixels stay in memory: no temporary file ({e})");
                }
            }
        }
        PixelBuf::Heap(vec![0; len])
    }

    /// A zero-filled buffer of `len` bytes, or `None` if it is larger than
    /// [`MAX_BUF_BYTES`], or no temporary file can be made for it and it is
    /// too large for the heap (see [`heap_limit`]).
    pub(crate) fn try_zeroed(len: usize) -> Option<Self> {
        if len > MAX_BUF_BYTES {
            crate::record::warn_once!("an image of {} MB was not decoded: too large", len >> 20);
            return None;
        }
        if len >= MAP_MIN_BYTES && !mapping_disabled() {
            match map_temp(len) {
                Ok(buf) => return Some(buf),
                Err(e) => {
                    crate::record::warn_once!("image pixels stay in memory: no temporary file ({e})");
                }
            }
        }
        if len >= MAP_MIN_BYTES && len > heap_limit() {
            crate::record::warn_once!(
                "an image of {} MB was not decoded: no temporary file for it and not enough free memory",
                len >> 20
            );
            return None;
        }
        Some(PixelBuf::Heap(vec![0; len]))
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            PixelBuf::Heap(v) => v,
            PixelBuf::Mapped { map, .. } => map,
        }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            PixelBuf::Heap(v) => v,
            PixelBuf::Mapped { map, .. } => map,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// Whether the pixels live in a temporary file rather than on the heap.
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self, PixelBuf::Mapped { .. })
    }
}

impl From<Vec<u8>> for PixelBuf {
    fn from(v: Vec<u8>) -> Self {
        PixelBuf::Heap(v)
    }
}

impl AsRef<[u8]> for PixelBuf {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

fn storage_full(free: u64) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::StorageFull, format!("{} MB free on the temporary volume", free >> 20))
}

/// Create an unnamed-in-practice temporary file of `len` bytes and map it.
/// The volume must have room for it next to the live sparse buffers (and
/// [`DISK_RESERVE`]); a file that is not sparse also has its blocks reserved
/// before it is mapped (`set_len` on Windows, `posix_fallocate` on Unix).
fn map_temp(len: usize) -> std::io::Result<PixelBuf> {
    let dir = temp_root()?;
    let free = free_disk_space(&dir)?;
    let mut space = Space(0);
    let sparse = cfg!(windows) && !sparse_disabled();
    if sparse {
        // Claim the space only if it fits next to the other live buffers
        // (atomically, so concurrent creations see each other, and a request
        // that does not fit never holds a claim).
        let mut live = SPARSE_BYTES.load(Ordering::Relaxed);
        loop {
            if !fits_on_disk(free, live, len as u64) {
                return Err(storage_full(free));
            }
            match SPARSE_BYTES.compare_exchange_weak(live, live + len as u64, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => live = now,
            }
        }
        space = Space(len as u64);
    } else if !fits_on_disk(free, SPARSE_BYTES.load(Ordering::Relaxed), len as u64) {
        return Err(storage_full(free));
    }
    let file = create_temp(&dir)?;
    #[cfg(windows)]
    let sparse = sparse && set_sparse(&file).is_ok();
    if !sparse {
        // Not sparse (disabled, or a file system without sparse files): the
        // file is reserved at full size below, so a full disk fails there.
        space = Space(0);
    }
    // Sets the size; the content reads as zeros without being written.
    file.set_len(len as u64)?;
    #[cfg(unix)]
    reserve_blocks(&file, len as u64)?;
    // SAFETY: the file was just created by this process with a unique name
    // and is deleted when its handle closes; nothing else maps or resizes it.
    let map = unsafe { MmapMut::map_mut(&file)? };
    Ok(PixelBuf::Mapped { map, _file: file, _space: space })
}

/// The directory the temporary files are made in.
#[cfg(windows)]
fn temp_root() -> std::io::Result<std::path::PathBuf> {
    // `%TEMP%` is the user's own; files there are opened exclusively
    // (`create_new`) and deleted on close.
    let dir = std::env::temp_dir().join("pdfrust");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(not(windows))]
fn temp_root() -> std::io::Result<std::path::PathBuf> {
    Ok(std::env::temp_dir())
}

#[cfg(windows)]
fn create_temp(dir: &std::path::Path) -> std::io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!("pixels-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    open_temp(&dir.join(name))
}

/// A file in a fresh private directory of `dir` (shared, e.g. `/tmp`): the
/// directory is created with mode 0700 under a name nobody can guess (and
/// `mkdir` fails rather than reusing anything that exists), the file in it
/// exclusively with mode 0600; both are removed again right away, so only
/// the open handle remains.
#[cfg(unix)]
fn create_temp(dir: &std::path::Path) -> std::io::Result<File> {
    use std::hash::{BuildHasher, Hasher};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut last = None;
    for _ in 0..8 {
        // Keys from the system's random source (std seeds them per process).
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(NEXT.fetch_add(1, Ordering::Relaxed));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        let private = dir.join(format!("pdfrust-{}-{:016x}", std::process::id(), h.finish()));
        match std::fs::DirBuilder::new().mode(0o700).create(&private) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        }
        let path = private.join("pixels");
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path);
        // Unlinked right away: the space is freed when the mapping and the
        // handle are gone, however the process ends.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&private);
        return file;
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no private temporary directory")))
}

#[cfg(not(any(windows, unix)))]
fn create_temp(_: &std::path::Path) -> std::io::Result<File> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no temporary files on this platform"))
}

/// Allocate the blocks of the first `len` bytes of `file`, so that writes
/// through a mapping cannot fail for lack of space later (SIGBUS).
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn reserve_blocks(file: &File, len: u64) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: a valid descriptor; returns an error number, not -1/errno.
    let r = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, len as libc::off_t) };
    match r {
        0 => Ok(()),
        // A file system that cannot reserve blocks (the free-space check
        // above is all there is then).
        libc::EINVAL | libc::EOPNOTSUPP => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(e)),
    }
}

#[cfg(target_os = "macos")]
fn reserve_blocks(file: &File, len: u64) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: len as libc::off_t,
        fst_bytesalloc: 0,
    };
    // SAFETY: a valid descriptor and a properly initialised `fstore_t`.
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
    if r == -1 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ENOSPC) {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "macos"))))]
fn reserve_blocks(_: &File, _: u64) -> std::io::Result<()> {
    Ok(())
}

/// Bytes available to this user on the volume holding `dir`.
#[cfg(windows)]
fn free_disk_space(dir: &std::path::Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: a NUL-terminated path; the optional outputs are null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(available) }
}

/// Bytes available to unprivileged users on the file system holding `dir`.
#[cfg(unix)]
fn free_disk_space(dir: &std::path::Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: an all-zero `statvfs` is a valid value to be overwritten.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a valid output structure.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
fn free_disk_space(_: &std::path::Path) -> std::io::Result<u64> {
    Ok(0)
}

#[cfg(windows)]
fn open_temp(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // The system deletes the file when the last handle closes (also when the
    // process is killed), and prefers keeping its pages in memory to
    // writing them out while there is room.
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_TEMPORARY)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

/// Mark `file` sparse (`FSCTL_SET_SPARSE`).
#[cfg(windows)]
fn set_sparse(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    extern "system" {
        fn DeviceIoControl(
            device: *mut std::ffi::c_void,
            code: u32,
            in_buf: *const std::ffi::c_void,
            in_size: u32,
            out_buf: *mut std::ffi::c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut returned = 0u32;
    // SAFETY: a valid file handle; no input buffer (= set sparse), no output.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as *mut _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Characterize the file-backed buffers (PLAN.md section 10, 1.3f):
    /// creation, first writes in different orders, and write-back of a high
    /// offset before the rest, with and without a sparse file.
    /// `PDFRUST_PROBE_MB=1024 cargo test --release -p pdfrust-scene probe_mmap -- --ignored --nocapture --test-threads=1`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn probe_mmap() {
        use std::time::{Duration, Instant};
        let mb: usize = std::env::var("PDFRUST_PROBE_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(1024);
        let len = mb << 20;
        const CHUNK: usize = 1 << 20;
        let threads = 20;
        // `PDFRUST_PROBE_WS_MB=256`: a hard working-set limit for this
        // process, so the system must trim and write back dirty pages while
        // they are being written (memory pressure, without affecting others).
        if let Some(ws) = std::env::var("PDFRUST_PROBE_WS_MB").ok().and_then(|v| v.parse::<usize>().ok()) {
            extern "system" {
                fn GetCurrentProcess() -> *mut std::ffi::c_void;
                fn SetProcessWorkingSetSizeEx(p: *mut std::ffi::c_void, min: usize, max: usize, flags: u32) -> i32;
            }
            const QUOTA_LIMITS_HARDWS_MIN_DISABLE: u32 = 0x2;
            const QUOTA_LIMITS_HARDWS_MAX_ENABLE: u32 = 0x4;
            // SAFETY: plain call on the current process.
            let ok = unsafe {
                SetProcessWorkingSetSizeEx(
                    GetCurrentProcess(),
                    16 << 20,
                    ws << 20,
                    QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_ENABLE,
                )
            };
            assert!(ok != 0, "{}", std::io::Error::last_os_error());
            println!("working set limited to {ws} MB");
        }
        let dir = std::env::temp_dir().join("pdfrust");
        std::fs::create_dir_all(&dir).unwrap();
        #[derive(Clone, Copy, Debug)]
        enum Order {
            /// Thread k writes the k-th 1/20 of the buffer (high offsets at once).
            Split,
            /// Threads take 1 MB chunks from a shared counter, lowest first.
            Ascending,
            /// One write to the last page first, then `Ascending`.
            HighFirst,
            /// `Ascending`, while the last megabyte is written back to the
            /// file (as the system may do with any dirty page) at the start.
            FlushDuring,
        }
        for sparse in [false, true] {
            for order in [Order::Split, Order::Ascending, Order::HighFirst, Order::FlushDuring] {
                let t0 = Instant::now();
                let path = dir.join(format!("probe-{}-{sparse}-{order:?}.tmp", std::process::id()));
                let file = open_temp(&path).unwrap();
                if sparse {
                    set_sparse(&file).unwrap();
                }
                file.set_len(len as u64).unwrap();
                let mut map = unsafe { MmapMut::map_mut(&file).unwrap() };
                let create = t0.elapsed();
                let t1 = Instant::now();
                let base = map.as_mut_ptr() as usize;
                if let Order::HighFirst | Order::FlushDuring = order {
                    map[len - CHUNK..].fill(1);
                }
                let first_high = t1.elapsed();
                let next = std::sync::atomic::AtomicUsize::new(0);
                let worst = std::sync::Mutex::new(Duration::ZERO);
                let flushed = std::sync::Mutex::new(Duration::ZERO);
                let touched = std::sync::Mutex::new(Duration::ZERO);
                let map_ref = &map;
                std::thread::scope(|s| {
                    if let Order::FlushDuring = order {
                        let flushed = &flushed;
                        s.spawn(move || {
                            let t = Instant::now();
                            map_ref.flush_async_range(len - CHUNK, CHUNK).unwrap();
                            *flushed.lock().unwrap() = t.elapsed();
                        });
                        // A tile touching the pages being written back.
                        let touched = &touched;
                        s.spawn(move || {
                            std::thread::sleep(Duration::from_millis(5));
                            let t = Instant::now();
                            // SAFETY: only this thread writes the last megabyte now.
                            let dst = unsafe { std::slice::from_raw_parts_mut((base + len - CHUNK) as *mut u8, CHUNK) };
                            for k in (0..CHUNK).step_by(4096) {
                                dst[k] = 7;
                            }
                            *touched.lock().unwrap() = t.elapsed();
                        });
                    }
                    for k in 0..threads {
                        let (next, worst) = (&next, &worst);
                        s.spawn(move || {
                            let mut w = Duration::ZERO;
                            let mut write = |c: usize| {
                                let t = Instant::now();
                                // SAFETY: every chunk is written by one thread only.
                                let dst = unsafe { std::slice::from_raw_parts_mut((base + c * CHUNK) as *mut u8, CHUNK) };
                                dst.fill((c & 0xff) as u8 | 1);
                                w = w.max(t.elapsed());
                            };
                            let n = len / CHUNK;
                            match order {
                                Order::Split => (k * n / threads..(k + 1) * n / threads).for_each(&mut write),
                                _ => loop {
                                    let c = next.fetch_add(1, Ordering::Relaxed);
                                    if c >= n {
                                        break;
                                    }
                                    write(c);
                                },
                            }
                            let mut g = worst.lock().unwrap();
                            *g = (*g).max(w);
                        });
                    }
                });
                let fill = t1.elapsed();
                // Write-back as the modified page writer might do it: the
                // last megabyte first, then everything.
                let t2 = Instant::now();
                map.flush_async_range(len - CHUNK, CHUNK).unwrap();
                let flush_high = t2.elapsed();
                let t3 = Instant::now();
                map.flush_async().unwrap();
                let flush_all = t3.elapsed();
                let t4 = Instant::now();
                drop(map);
                drop(file);
                let close = t4.elapsed();
                println!(
                    "{mb} MB sparse={sparse:<5} {order:<11?}: create {:>6.1} ms, first high {:>5.1} ms, fill {:>7.1} ms (worst 1 MB {:>7.1} ms, flush during {:>7.1} ms, touching it {:>7.1} ms), flush last MB {:>7.1} ms, flush all {:>7.1} ms, close {:>6.1} ms",
                    create.as_secs_f64() * 1e3,
                    first_high.as_secs_f64() * 1e3,
                    fill.as_secs_f64() * 1e3,
                    worst.lock().unwrap().as_secs_f64() * 1e3,
                    flushed.lock().unwrap().as_secs_f64() * 1e3,
                    touched.lock().unwrap().as_secs_f64() * 1e3,
                    flush_high.as_secs_f64() * 1e3,
                    flush_all.as_secs_f64() * 1e3,
                    close.as_secs_f64() * 1e3,
                );
                assert!(!path.exists(), "left behind");
            }
        }
    }

    #[test]
    fn small_buffers_stay_on_the_heap() {
        let mut b = PixelBuf::zeroed(1024);
        assert!(!b.is_mapped());
        assert!(b.as_slice().iter().all(|&v| v == 0));
        b.as_mut_slice()[3] = 7;
        assert_eq!(b.as_slice()[3], 7);
        assert_eq!(b.len(), 1024);
    }

    #[test]
    fn large_buffers_are_file_backed_and_cleaned_up() {
        if mapping_disabled() {
            return;
        }
        let dir = std::env::temp_dir().join("pdfrust");
        let mine = format!("pixels-{}-", std::process::id());
        let count = || {
            std::fs::read_dir(&dir)
                .map(|d| d.filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with(&mine)).count())
                .unwrap_or(0)
        };
        let before = count();
        let mut b = PixelBuf::zeroed(MAP_MIN_BYTES);
        assert!(b.is_mapped(), "no temporary file could be created in {}", dir.display());
        assert_eq!(b.len(), MAP_MIN_BYTES);
        // Reads as zeros, keeps what is written, at both ends.
        assert!(b.as_slice()[..4096].iter().all(|&v| v == 0));
        assert_eq!(b.as_slice()[MAP_MIN_BYTES - 1], 0);
        b.as_mut_slice()[0] = 1;
        b.as_mut_slice()[MAP_MIN_BYTES - 1] = 2;
        assert_eq!((b.as_slice()[0], b.as_slice()[MAP_MIN_BYTES - 1]), (1, 2));
        #[cfg(windows)]
        if !sparse_disabled() {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
            let sparse = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with(&mine))
                .any(|e| e.metadata().is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0));
            assert!(sparse, "the buffer's file is not sparse");
        }
        drop(b);
        // Other tests of this process may hold buffers of their own, so only
        // require that this one did not leave a file behind.
        assert!(count() <= before, "temporary file left behind");
    }

    #[test]
    fn disk_space_check() {
        let gb = 1u64 << 30;
        assert!(fits_on_disk(10 * gb, 0, 9 * gb));
        assert!(!fits_on_disk(10 * gb, 0, 9 * gb + 1));
        // Live sparse buffers may still take their space.
        assert!(!fits_on_disk(10 * gb, 2 * gb, 8 * gb));
        assert!(!fits_on_disk(0, 0, 1));
        assert!(!fits_on_disk(gb / 2, 0, 1));
    }

    /// Buffers beyond the hard limit are refused without allocating, and
    /// so are heap buffers beyond what memory can take.
    #[test]
    fn oversized_buffers_are_refused() {
        assert!(PixelBuf::try_zeroed(MAX_BUF_BYTES + 1).is_none());
        assert!(heap_limit() >= 256 << 20 && heap_limit() <= 8 << 30);
        let b = PixelBuf::try_zeroed(1024).expect("a small buffer");
        assert!(!b.is_mapped() && b.len() == 1024);
    }

    /// The free space of the temporary volume is known (not a placeholder).
    #[test]
    fn free_space_is_measured() {
        let dir = temp_root().unwrap();
        let free = free_disk_space(&dir).unwrap();
        assert!(free < 1 << 60, "{free}");
    }

    /// A buffer larger than the disk is refused cleanly (the caller then
    /// falls back to the heap) and leaves nothing behind.
    #[test]
    fn oversized_buffers_fail_cleanly() {
        if mapping_disabled() {
            return;
        }
        let huge = 1usize << 50; // 1 PB
        let err = map_temp(huge).err().expect("a 1 PB temporary file was created");
        assert!(SPARSE_BYTES.load(Ordering::Relaxed) < 1 << 49, "space not given back ({err})");
    }

    /// The buffer's file disappears when the process is killed. The test
    /// runs itself as a child that creates a buffer and waits to be killed.
    #[cfg(windows)]
    #[test]
    fn files_are_removed_when_the_process_is_killed() {
        if mapping_disabled() {
            return;
        }
        if std::env::var_os("PDFRUST_PIXELS_CHILD").is_some() {
            let b = PixelBuf::zeroed(MAP_MIN_BYTES);
            assert!(b.is_mapped());
            println!("child ready");
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .args(["--exact", "pixels::tests::files_are_removed_when_the_process_is_killed", "--nocapture"])
            .env("PDFRUST_PIXELS_CHILD", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let path = std::env::temp_dir().join("pdfrust").join(format!("pixels-{}-0.tmp", child.id()));
        let t = std::time::Instant::now();
        while !path.exists() {
            assert!(t.elapsed().as_secs() < 30, "the child never created {}", path.display());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let t = std::time::Instant::now();
        while path.exists() {
            assert!(t.elapsed().as_secs() < 10, "{} left behind by a killed process", path.display());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
