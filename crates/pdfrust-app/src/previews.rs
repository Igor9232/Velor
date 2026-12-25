//! Persistent preview cache: whole-page previews of opened documents stored
//! on disk, so that reopening a document shows real page previews at once
//! instead of blank paper while its pages load.
//!
//! Privacy: this stores rendered thumbnails (512 px PNG images) of the pages
//! of every document opened, in `%LOCALAPPDATA%\Velor\previews` on Windows
//! and `$XDG_CACHE_HOME/velor/previews` (default `~/.cache/velor/previews`)
//! elsewhere. File names are hashes; the document path is not stored in
//! clear. Turn it off with `--no-preview-cache` or
//! `PDFRUST_NO_PREVIEW_CACHE=1`; `PDFRUST_CACHE_DIR=<dir>` moves it to
//! `<dir>/previews`. Deleting the directory is always safe.
//!
//! Key: canonical path + file size + modification time + a hash of the
//! first and last 64 KB, so a changed file never shows an old preview; plus
//! page index and preview size in the file name. All disk I/O happens on
//! one background thread; the UI thread only exchanges messages with it.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Default bound of the cache directory.
pub const DEFAULT_CAP_BYTES: u64 = 256 << 20;
/// Bytes hashed at each end of the file.
const EDGE_BYTES: u64 = 64 << 10;

/// Identity of a document file (hex string, safe as a file name prefix).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DocKey(pub String);

/// 64-bit FNV-1a, stable across Rust versions and platforms.
struct Fnv(u64);

impl Fnv {
    fn new(seed: u64) -> Self {
        Fnv(0xcbf2_9ce4_8422_2325 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// Key of the parts that identify a file version.
pub fn key_of(canonical: &Path, size: u64, mtime_ns: u128, head: &[u8], tail: &[u8]) -> DocKey {
    let mut out = String::new();
    for seed in [1u64, 2] {
        let mut h = Fnv::new(seed);
        h.write(canonical.as_os_str().as_encoded_bytes());
        h.write(&[0xff]);
        h.write(&size.to_le_bytes());
        h.write(&mtime_ns.to_le_bytes());
        h.write(&(head.len() as u64).to_le_bytes());
        h.write(head);
        h.write(&(tail.len() as u64).to_le_bytes());
        h.write(tail);
        out.push_str(&format!("{:016x}", h.0));
    }
    DocKey(out)
}

/// The key of the file at `path` as it is now (reads at most 128 KB).
pub fn doc_key(path: &Path) -> std::io::Result<DocKey> {
    let canonical = fs::canonicalize(path)?;
    let mut f = fs::File::open(&canonical)?;
    let meta = f.metadata()?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let mut head = vec![0u8; size.min(EDGE_BYTES) as usize];
    f.read_exact(&mut head)?;
    let tail_len = size.saturating_sub(EDGE_BYTES).min(EDGE_BYTES);
    let mut tail = vec![0u8; tail_len as usize];
    if tail_len > 0 {
        f.seek(SeekFrom::Start(size - tail_len))?;
        f.read_exact(&mut tail)?;
    }
    Ok(key_of(&canonical, size, mtime_ns, &head, &tail))
}

/// Where previews are stored, or `None` when the cache is disabled.
pub fn cache_dir(disabled_by_flag: bool) -> Option<PathBuf> {
    if disabled_by_flag || std::env::var_os("PDFRUST_NO_PREVIEW_CACHE").is_some_and(|v| !v.is_empty() && v != "0") {
        return None;
    }
    let root = match std::env::var_os("PDFRUST_CACHE_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => default_root()?,
    };
    Some(root.join("previews"))
}

/// The name of the default data folder (`%LOCALAPPDATA%\Velor`; on other
/// systems the cache folder's `velor`). The installer's "remove the data"
/// (`install/mod.rs`) deletes a folder of this name whole.
pub const DATA_FOLDER: &str = "Velor";

/// The program's data folder (previews, recent list, settings, log), also
/// when the preview cache is switched off: `PDFRUST_CACHE_DIR` or the
/// default (`%LOCALAPPDATA%\Velor`).
pub fn data_root() -> Option<PathBuf> {
    match std::env::var_os("PDFRUST_CACHE_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => default_root(),
    }
}

fn default_root() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join(DATA_FOLDER));
    }
    let name = DATA_FOLDER.to_ascii_lowercase();
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(x).join(name));
    }
    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| PathBuf::from(h).join(".cache").join(name))
}

fn file_name(key: &DocKey, page: u32, preview_size: u32) -> String {
    format!("{}-p{page}-s{preview_size}.png", key.0)
}

/// The stored preview file of a page of the document at `path`, as it is on
/// disk now (reads the ends of the file: not for the UI thread).
pub fn stored_page(dir: &Path, path: &Path, page: u32, preview_size: u32) -> Option<Vec<u8>> {
    fs::read(dir.join(file_name(&doc_key(path).ok()?, page, preview_size))).ok()
}

/// A preview read from disk.
pub struct Stored {
    pub generation: u64,
    pub page: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

enum Cmd {
    /// Read these pages (with their expected pixel size) of document `key`.
    Load { generation: u64, key: DocKey, pages: Vec<(u32, (u32, u32))> },
    Store { key: DocKey, page: u32, width: u32, height: u32, rgba: Vec<u8> },
    /// Answer once everything sent before has been handled (tests).
    #[allow(dead_code)]
    Flush(Sender<()>),
}

/// Pages known to be on disk for the current document (read by the
/// engine's capture filter on the raster thread).
pub type KnownPages = Arc<Mutex<(Option<DocKey>, HashSet<u32>)>>;

/// Handle of the cache thread. Dropping it lets the thread finish what was
/// sent and exit.
pub struct PreviewCache {
    tx: Option<Sender<Cmd>>,
    /// Signalled when the thread has finished (see `Drop`).
    finished: Receiver<()>,
    rx: Receiver<Stored>,
    preview_size: u32,
    known: KnownPages,
    /// Current document and the generation of its requests.
    doc: Option<DocKey>,
    generation: u64,
    requested: HashSet<u32>,
    /// Centre page of the last request (see `needs_requests_around`).
    last_center: Option<Option<usize>>,
}

impl PreviewCache {
    /// Start the cache thread on `dir`. `notify` is called when previews
    /// have been read (to get a frame that seeds them).
    pub fn start(dir: PathBuf, cap_bytes: u64, preview_size: u32, notify: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, cmd_rx) = mpsc::channel();
        let (out_tx, rx) = mpsc::channel();
        let known: KnownPages = Arc::new(Mutex::new((None, HashSet::new())));
        let k = known.clone();
        let (fin_tx, finished) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-previews".into())
            .spawn(move || {
                Worker::new(dir, cap_bytes, preview_size, k).run(cmd_rx, out_tx, notify);
                let _ = fin_tx.send(());
            })
            .map_err(|e| log::warn!("preview cache disabled: {e}"))
            .ok()?;
        Some(Self {
            tx: Some(tx),
            finished,
            rx,
            preview_size,
            known,
            doc: None,
            generation: 0,
            requested: HashSet::new(),
            last_center: None,
        })
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// A new document is shown (or none). Previews of the old one still in
    /// flight are dropped.
    pub fn set_document(&mut self, key: Option<DocKey>) {
        self.generation += 1;
        self.requested.clear();
        self.last_center = None;
        if let Ok(mut k) = self.known.lock() {
            *k = (key.clone(), HashSet::new());
        }
        self.doc = key;
    }

    pub fn has_document(&self) -> bool {
        self.doc.is_some()
    }

    /// Whether pages around `center` may not have been requested yet (false
    /// while the centre page stays the same, so idle frames do nothing).
    pub fn needs_requests_around(&mut self, center: Option<usize>) -> bool {
        let changed = self.last_center != Some(center);
        self.last_center = Some(center);
        changed
    }

    /// Filter for `Engine::set_preview_capture`: pages not known to be stored.
    pub fn capture_filter(&self) -> Arc<dyn Fn(u32) -> bool + Send + Sync> {
        let known = self.known.clone();
        let doc = self.doc.clone();
        Arc::new(move |page| match known.lock() {
            Ok(k) => k.0 == doc && !k.1.contains(&page),
            Err(_) => false,
        })
    }

    /// Ask for the stored previews of `pages` (each page once per document),
    /// `size_of` giving the expected pixel size.
    pub fn request(&mut self, pages: impl IntoIterator<Item = u32>, size_of: impl Fn(u32) -> Option<(u32, u32)>) {
        let Some(key) = &self.doc else { return };
        let mut list = Vec::new();
        for p in pages {
            if self.requested.insert(p) {
                if let Some(sz) = size_of(p) {
                    list.push((p, sz));
                }
            }
        }
        if !list.is_empty() {
            self.send(Cmd::Load { generation: self.generation, key: key.clone(), pages: list });
        }
    }

    /// Previews read since the last call, for the current document.
    pub fn take_loaded(&mut self) -> Vec<Stored> {
        let mut out = Vec::new();
        while let Ok(s) = self.rx.try_recv() {
            if s.generation == self.generation {
                out.push(s);
            }
        }
        out
    }

    /// Store a preview of the current document (written in the background,
    /// skipped if already on disk).
    pub fn store(&mut self, page: u32, width: u32, height: u32, rgba: Vec<u8>) {
        let Some(key) = &self.doc else { return };
        self.send(Cmd::Store { key: key.clone(), page, width, height, rgba });
    }

    #[allow(dead_code)]
    pub fn preview_size(&self) -> u32 {
        self.preview_size
    }

    /// Block until the thread has handled everything sent so far (tests).
    #[allow(dead_code)]
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Flush(tx));
        let _ = rx.recv_timeout(Duration::from_secs(10));
    }
}

impl Drop for PreviewCache {
    /// Let the thread write what it was given (bounded: at exit a slow disk
    /// must not hold the application open), then return. Reads still queued
    /// are skipped by nobody listening; a write cut off by process exit
    /// leaves at most a temporary file, which is cleaned up later.
    fn drop(&mut self) {
        drop(self.tx.take());
        let _ = self.finished.recv_timeout(Duration::from_secs(2));
    }
}

struct Worker {
    dir: PathBuf,
    cap: u64,
    preview_size: u32,
    known: KnownPages,
    /// Bytes of preview files in `dir`, as of the last scan plus writes.
    total: Option<u64>,
    tmp_seq: u64,
}

impl Worker {
    fn new(dir: PathBuf, cap: u64, preview_size: u32, known: KnownPages) -> Self {
        Self { dir, cap, preview_size, known, total: None, tmp_seq: 0 }
    }

    fn run(mut self, rx: Receiver<Cmd>, out: Sender<Stored>, notify: Arc<dyn Fn() + Send + Sync>) {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                Cmd::Load { generation, key, pages } => {
                    let mut any = false;
                    for (page, size) in pages {
                        if let Some((width, height, rgba)) = self.load(&key, page, size) {
                            self.mark_known(&key, page);
                            any |= out.send(Stored { generation, page, width, height, rgba }).is_ok();
                        }
                    }
                    if any {
                        notify();
                    }
                }
                Cmd::Store { key, page, width, height, rgba } => {
                    if let Err(e) = self.store(&key, page, width, height, &rgba) {
                        log::warn!("preview cache: cannot write a preview: {e}");
                    } else {
                        self.mark_known(&key, page);
                    }
                }
                Cmd::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    }

    fn mark_known(&self, key: &DocKey, page: u32) {
        if let Ok(mut k) = self.known.lock() {
            if k.0.as_ref() == Some(key) {
                k.1.insert(page);
            }
        }
    }

    /// Read and check one stored preview; a corrupt file is deleted.
    fn load(&self, key: &DocKey, page: u32, want: (u32, u32)) -> Option<(u32, u32, Vec<u8>)> {
        let path = self.dir.join(file_name(key, page, self.preview_size));
        let bytes = fs::read(&path).ok()?;
        match decode(&bytes, want) {
            Some(rgba) => {
                // Recently used files are evicted last.
                if let Ok(f) = fs::File::options().write(true).open(&path) {
                    let _ = f.set_modified(SystemTime::now());
                }
                Some((want.0, want.1, rgba))
            }
            None => {
                log::warn!("preview cache: ignoring unreadable {}", path.display());
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    fn store(&mut self, key: &DocKey, page: u32, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
        let name = file_name(key, page, self.preview_size);
        let path = self.dir.join(&name);
        if path.exists() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        if self.total.is_none() {
            self.total = Some(self.scan_and_evict(0));
        }
        let png = encode(width, height, rgba)?;
        self.tmp_seq += 1;
        let tmp = self.dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), self.tmp_seq));
        fs::write(&tmp, &png)?;
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            // Another instance may have written it meanwhile.
            return if path.exists() { Ok(()) } else { Err(e) };
        }
        let total = self.total.unwrap_or(0) + png.len() as u64;
        self.total = Some(if total > self.cap { self.scan_and_evict(0) } else { total });
        Ok(())
    }

    /// Sum the cache, deleting the oldest files (by modification time) while
    /// it exceeds the cap, and old temporary files. Returns the new total.
    fn scan_and_evict(&self, extra: u64) -> u64 {
        evict(&self.dir, self.cap, extra)
    }
}

/// See [`Worker::scan_and_evict`]; free function for tests.
pub fn evict(dir: &Path, cap: u64, extra: u64) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let now = SystemTime::now();
    for e in rd.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if name.ends_with(".tmp") {
            // Left over by a crash (a live writer renames within moments).
            if now.duration_since(mtime).unwrap_or_default() > Duration::from_secs(3600) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if name.ends_with(".png") {
            files.push((mtime, meta.len(), path));
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum::<u64>() + extra;
    if total > cap {
        files.sort_by_key(|f| f.0);
        for (_, len, path) in files {
            if total <= cap {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
    total
}

pub fn encode(width: u32, height: u32, rgba: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(std::io::Error::other)?;
        w.write_image_data(rgba).map_err(std::io::Error::other)?;
        w.finish().map_err(std::io::Error::other)?;
    }
    Ok(out)
}

/// Decode a stored preview; `None` unless it is a complete 8-bit RGBA image
/// of exactly `want` pixels.
pub fn decode(bytes: &[u8], want: (u32, u32)) -> Option<Vec<u8>> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_limits(png::Limits { bytes: 64 << 20 });
    let mut reader = dec.read_info().ok()?;
    let info = reader.info();
    if (info.width, info.height) != want
        || info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
    {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    buf.truncate(frame.buffer_size());
    (buf.len() == want.0 as usize * want.1 as usize * 4).then_some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-previews-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn key_changes_with_size_mtime_and_content() {
        let p = Path::new("/docs/a.pdf");
        let base = key_of(p, 1000, 5, b"head", b"tail");
        assert_eq!(base, key_of(p, 1000, 5, b"head", b"tail"));
        assert_eq!(base.0.len(), 32);
        assert_ne!(base, key_of(Path::new("/docs/b.pdf"), 1000, 5, b"head", b"tail"));
        assert_ne!(base, key_of(p, 1001, 5, b"head", b"tail"));
        assert_ne!(base, key_of(p, 1000, 6, b"head", b"tail"));
        assert_ne!(base, key_of(p, 1000, 5, b"heaD", b"tail"));
        assert_ne!(base, key_of(p, 1000, 5, b"head", b"tai1"));
        // Head and tail are not interchangeable.
        assert_ne!(key_of(p, 1000, 5, b"ab", b""), key_of(p, 1000, 5, b"", b"ab"));
    }

    #[test]
    fn doc_key_follows_the_file() {
        let d = tmpdir("key");
        let f = d.join("doc.pdf");
        let mut data = vec![7u8; 200_000];
        fs::write(&f, &data).unwrap();
        let k1 = doc_key(&f).unwrap();
        assert_eq!(k1, doc_key(&f).unwrap());
        // Same size and (restored) mtime, one byte changed near the end.
        let mtime = fs::metadata(&f).unwrap().modified().unwrap();
        data[199_000] = 8;
        fs::write(&f, &data).unwrap();
        fs::File::options().write(true).open(&f).unwrap().set_modified(mtime).unwrap();
        assert_ne!(k1, doc_key(&f).unwrap(), "content change in the tail not detected");
        // Only the mtime changes.
        data[199_000] = 7;
        fs::write(&f, &data).unwrap();
        fs::File::options().write(true).open(&f).unwrap().set_modified(mtime + Duration::from_secs(2)).unwrap();
        let k3 = doc_key(&f).unwrap();
        assert_ne!(k1, k3);
        // Size change.
        data.push(0);
        fs::write(&f, &data).unwrap();
        assert_ne!(k3, doc_key(&f).unwrap());
        fs::remove_dir_all(&d).unwrap();
    }

    fn image(w: u32, h: u32, seed: u8) -> Vec<u8> {
        (0..w * h).flat_map(|i| [(i % 251) as u8, seed, (i / 7 % 256) as u8, 255]).collect()
    }

    fn start(dir: &Path, cap: u64) -> PreviewCache {
        PreviewCache::start(dir.to_path_buf(), cap, 512, Arc::new(|| {})).unwrap()
    }

    #[test]
    fn round_trip_and_corrupt_files_are_ignored() {
        let d = tmpdir("roundtrip");
        let key = key_of(Path::new("x"), 1, 1, b"", b"");
        let mut c = start(&d, DEFAULT_CAP_BYTES);
        c.set_document(Some(key.clone()));
        let filter = c.capture_filter();
        assert!(filter(0) && filter(1));
        let (w, h) = (40, 30);
        c.store(0, w, h, image(w, h, 1));
        c.store(1, w, h, image(w, h, 2));
        c.flush();
        assert!(!filter(0) && !filter(1), "stored pages still captured");
        // Reopen: a new cache instance reads them back.
        drop(c);
        let mut c = start(&d, DEFAULT_CAP_BYTES);
        c.set_document(Some(key.clone()));
        // Page 1 truncated, page 2 garbage, page 3 absent.
        let p1 = d.join(file_name(&key, 1, 512));
        let bytes = fs::read(&p1).unwrap();
        fs::write(&p1, &bytes[..bytes.len() / 2]).unwrap();
        fs::write(d.join(file_name(&key, 2, 512)), b"not a png").unwrap();
        c.request([0, 1, 2, 3], |_| Some((w, h)));
        c.flush();
        let got = c.take_loaded();
        assert_eq!(got.len(), 1, "only the intact preview is returned");
        assert_eq!((got[0].page, got[0].width, got[0].height), (0, w, h));
        assert_eq!(got[0].rgba, image(w, h, 1));
        assert!(!p1.exists() && !d.join(file_name(&key, 2, 512)).exists(), "corrupt files not removed");
        // Requests are answered once per page and document.
        c.request([0], |_| Some((w, h)));
        c.flush();
        assert!(c.take_loaded().is_empty());
        // A size mismatch (e.g. other preview size) is not shown.
        c.set_document(Some(key.clone()));
        c.request([0], |_| Some((w + 1, h)));
        c.flush();
        assert!(c.take_loaded().is_empty());
        drop(c);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn eviction_removes_the_oldest_files_first() {
        let d = tmpdir("evict");
        let t0 = SystemTime::now() - Duration::from_secs(1000);
        for i in 0..5u64 {
            let p = d.join(format!("k{i}-p0-s512.png"));
            fs::write(&p, vec![0u8; 1000]).unwrap();
            fs::File::options().write(true).open(&p).unwrap().set_modified(t0 + Duration::from_secs(i * 10)).unwrap();
        }
        // An old leftover temp file goes, an unrelated file stays.
        let tmp = d.join(".x.png.1.1.tmp");
        fs::write(&tmp, b"x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        fs::File::options().write(true).open(&tmp).unwrap().set_modified(old).unwrap();
        // A fresh one (a live writer) stays.
        let fresh = d.join(".y.png.1.2.tmp");
        fs::write(&fresh, b"y").unwrap();
        fs::write(d.join("notes.txt"), b"keep").unwrap();
        let total = evict(&d, 2500, 0);
        assert_eq!(total, 2000);
        let left: Vec<bool> = (0..5).map(|i| d.join(format!("k{i}-p0-s512.png")).exists()).collect();
        assert_eq!(left, [false, false, false, true, true]);
        assert!(!tmp.exists() && fresh.exists() && d.join("notes.txt").exists());

        // Through the cache thread: writing past the cap evicts.
        let key = key_of(Path::new("y"), 1, 1, b"", b"");
        let (w, h) = (64, 64);
        let one = encode(w, h, &image(w, h, 0)).unwrap().len() as u64;
        let cap = one * 5 / 2;
        let mut c = start(&d, cap);
        c.set_document(Some(key.clone()));
        for p in 0..6 {
            c.store(p, w, h, image(w, h, p as u8));
            c.flush();
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(c);
        let size: u64 = fs::read_dir(&d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".png"))
            .map(|e| e.metadata().unwrap().len())
            .sum();
        assert!(size <= cap, "cache over its cap: {size} > {cap}");
        assert!(d.join(file_name(&key, 5, 512)).exists(), "the newest preview was evicted");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn cache_dir_honours_the_switches() {
        // Read-only checks of the resolution order (no environment changes:
        // tests run in parallel).
        assert_eq!(cache_dir(true), None);
        if std::env::var_os("PDFRUST_NO_PREVIEW_CACHE").is_none() {
            if let Some(d) = std::env::var_os("PDFRUST_CACHE_DIR") {
                assert_eq!(cache_dir(false), Some(PathBuf::from(d).join("previews")));
            }
        }
    }
}
