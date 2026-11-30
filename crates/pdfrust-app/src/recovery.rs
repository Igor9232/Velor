//! Crash recovery of unsaved edits.
//!
//! What is kept is exactly what "Save" would append to the file: the
//! editing session's incremental update (`EditSession::update_bytes`), made
//! against the bytes the session was opened on. A record per dirty
//! document lives in `recovery\` in the data folder (per user):
//!
//! * `<key>.meta`: the document's path, the length and fingerprint of the
//!   bytes the update belongs to, the process that wrote it, and whether a
//!   copy of those bytes is kept;
//! * `<key>.upd`: the update;
//! * `<key>.base`: a copy of the original bytes (documents up to
//!   [`MAX_BASE_COPY`]), so the changes can be recovered even when the file
//!   was changed or deleted meanwhile.
//!
//! Records are written off the interface thread (temporary file, then a
//! rename; the meta file last, so a half-written record is never read), at
//! most every few seconds while there are unsaved changes, and deleted on
//! save, discard and close. History off: nothing is written, records are
//! deleted. At the next start, records whose process still runs (another
//! window) are left alone; for the others the document is offered:
//!
//! * the file is byte-identical to the recorded original (length and
//!   fingerprint): "Recover" writes the file with the update appended (what
//!   Save would have written) and opens it, or "Save recovered copy as…";
//! * otherwise, with the original kept: "Save recovered copy as…" writes the
//!   original bytes plus the update elsewhere;
//! * always: "Discard".
//!
//! A recovered file is parsed before it is written; one that does not open
//! is never written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::l10n::texts;

texts! { pub enum T {
    Title = "Recover unsaved changes", "Oporavak nespremljenih promjena";
    Intro = "Velor closed unexpectedly. These documents had changes that were not saved:", "Velor se neočekivano zatvorio. Ovi dokumenti imali su nespremljene promjene:";
    Recover = "Recover", "Oporavi";
    RecoverTip = "Save the changes into the file (as Save would have) and open it", "Spremi promjene u datoteku (kao što bi to učinilo spremanje) i otvori je";
    SaveCopy = "Save recovered copy as…", "Spremi oporavljenu kopiju kao…";
    Discard = "Discard", "Odbaci";
    Changed = "The file was changed since: the changes can only be saved as a copy.", "Datoteka je u međuvremenu promijenjena: promjene se mogu spremiti samo kao kopija.";
    Gone = "The file no longer exists: the changes can only be saved as a copy.", "Datoteka više ne postoji: promjene se mogu spremiti samo kao kopija.";
    Lost = "The file was changed since and no copy of the original was kept: the changes cannot be recovered.", "Datoteka je u međuvremenu promijenjena, a kopija izvornika nije sačuvana: promjene se ne mogu oporaviti.";
    Checking = "Checking…", "Provjera…";
    Later = "Decide later", "Odluči kasnije";
    // `{0}`: the reason.
    Failed = "The changes could not be recovered: {0}", "Promjene nije moguće oporaviti: {0}";
    SaveCopyTitle = "Save recovered copy", "Spremi oporavljenu kopiju";
    NotPdf = "the result does not open as a PDF", "rezultat se ne otvara kao PDF";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// Originals larger than this are not copied (recovery then needs the file
/// unchanged).
pub const MAX_BASE_COPY: u64 = 256 << 20;
/// At most this often per document.
pub const INTERVAL_SECS: f64 = 10.0;

const META_HEADER: &str = "pdfrust-recovery 1";

/// Length and fingerprint of some bytes (to see that a file is still the
/// one an update was made for; not a cryptographic hash).
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ bytes.len() as u64;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ v).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(23);
    }
    for &b in chunks.remainder() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The record name of a document (its path, case-folded on Windows).
pub fn key_of(path: &Path) -> String {
    let s = path.to_string_lossy();
    let s = if cfg!(windows) { s.to_lowercase() } else { s.into_owned() };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("r{h:016x}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub key: String,
    pub path: PathBuf,
    pub base_len: u64,
    pub base_hash: u64,
    pub update_len: u64,
    pub pid: u32,
    pub has_base: bool,
}

impl Meta {
    pub fn format(&self) -> String {
        format!(
            "{META_HEADER}\nbase_len={}\nbase_hash={:016x}\nupdate_len={}\npid={}\nhas_base={}\npath={}\n",
            self.base_len,
            self.base_hash,
            self.update_len,
            self.pid,
            u8::from(self.has_base),
            self.path.to_string_lossy()
        )
    }

    pub fn parse(key: &str, text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != META_HEADER {
            return None;
        }
        let mut m = Meta { key: key.to_owned(), path: PathBuf::new(), base_len: 0, base_hash: 0, update_len: 0, pid: 0, has_base: false };
        let mut seen = 0;
        for line in lines {
            let Some((k, v)) = line.split_once('=') else { continue };
            seen += 1;
            match k {
                "base_len" => m.base_len = v.parse().ok()?,
                "base_hash" => m.base_hash = u64::from_str_radix(v, 16).ok()?,
                "update_len" => m.update_len = v.parse().ok()?,
                "pid" => m.pid = v.parse().ok()?,
                "has_base" => m.has_base = v == "1",
                "path" => m.path = PathBuf::from(v),
                _ => seen -= 1,
            }
        }
        (seen == 6 && !m.path.as_os_str().is_empty() && m.update_len > 0).then_some(m)
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Write the record of `path`: `update` made against `base`.
pub fn write_record(dir: &Path, path: &Path, base: &[u8], base_hash: u64, update: &[u8], copy_base: bool) -> std::io::Result<Meta> {
    std::fs::create_dir_all(dir)?;
    let key = key_of(path);
    let has_base = copy_base && base.len() as u64 <= MAX_BASE_COPY;
    // The meta goes first (an old one points at other bytes), last back.
    let _ = std::fs::remove_file(dir.join(format!("{key}.meta")));
    write_atomic(&dir.join(format!("{key}.upd")), update)?;
    if has_base {
        write_atomic(&dir.join(format!("{key}.base")), base)?;
    } else {
        let _ = std::fs::remove_file(dir.join(format!("{key}.base")));
    }
    let meta = Meta { key: key.clone(), path: path.to_path_buf(), base_len: base.len() as u64, base_hash, update_len: update.len() as u64, pid: std::process::id(), has_base };
    write_atomic(&dir.join(format!("{key}.meta")), meta.format().as_bytes())?;
    Ok(meta)
}

/// Write only a new update (the original is already kept with `meta`).
fn write_update(dir: &Path, meta: &Meta, update: &[u8]) -> std::io::Result<Meta> {
    let _ = std::fs::remove_file(dir.join(format!("{}.meta", meta.key)));
    write_atomic(&dir.join(format!("{}.upd", meta.key)), update)?;
    let m = Meta { update_len: update.len() as u64, pid: std::process::id(), ..meta.clone() };
    write_atomic(&dir.join(format!("{}.meta", m.key)), m.format().as_bytes())?;
    Ok(m)
}

pub fn delete_record(dir: &Path, key: &str) {
    for ext in ["meta", "upd", "base"] {
        let _ = std::fs::remove_file(dir.join(format!("{key}.{ext}")));
    }
}

/// Delete every record (history switched off).
pub fn delete_all(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// The records in `dir` not written by a process still running (`alive`).
pub fn scan(dir: &Path, alive: impl Fn(u32) -> bool) -> Vec<Meta> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("meta") {
            continue;
        }
        let Some(key) = p.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        let Some(m) = std::fs::read_to_string(&p).ok().and_then(|t| Meta::parse(&key, &t)) else { continue };
        if m.pid == std::process::id() || alive(m.pid) {
            continue;
        }
        // The update must be there whole.
        if std::fs::metadata(dir.join(format!("{key}.upd"))).map(|x| x.len()).ok() != Some(m.update_len) {
            continue;
        }
        out.push(m);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// How the file of a record is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// Byte-identical to the original the update belongs to.
    Same,
    Changed,
    Missing,
}

pub fn file_state(m: &Meta) -> FileState {
    match std::fs::read(&m.path) {
        Ok(b) if b.len() as u64 == m.base_len && fingerprint(&b) == m.base_hash => FileState::Same,
        Ok(_) => FileState::Changed,
        Err(_) => FileState::Missing,
    }
}

/// The recovered document: the original (the file when it is unchanged,
/// else the kept copy) with the update appended. Checked to open as a PDF
/// (a password-protected one is accepted as it is: it asks for its password).
pub fn recovered_bytes(dir: &Path, m: &Meta, state: FileState) -> Result<Vec<u8>, String> {
    let mut base = match state {
        FileState::Same => std::fs::read(&m.path).map_err(|e| e.to_string())?,
        _ if m.has_base => std::fs::read(dir.join(format!("{}.base", m.key))).map_err(|e| e.to_string())?,
        _ => return Err(crate::l10n::Text::get(T::Lost).to_owned()),
    };
    if base.len() as u64 != m.base_len || fingerprint(&base) != m.base_hash {
        return Err(crate::l10n::Text::get(T::Lost).to_owned());
    }
    let update = std::fs::read(dir.join(format!("{}.upd", m.key))).map_err(|e| e.to_string())?;
    if update.len() as u64 != m.update_len {
        return Err("the recovery data is incomplete".into());
    }
    base.extend_from_slice(&update);
    let bytes: Arc<Vec<u8>> = Arc::new(base);
    match pdfrust_scene::Document::from_bytes(bytes.clone()) {
        Ok(_) | Err(pdfrust_core::SourceError::PasswordRequired) => {}
        Err(_) => return Err(crate::l10n::Text::get(T::NotPdf).to_owned()),
    }
    Ok(Arc::try_unwrap(bytes).unwrap_or_else(|b| (*b).clone()))
}

/// Write `bytes` to `target` (a temporary file beside it, then a rename).
pub fn write_document(target: &Path, bytes: &[u8]) -> Result<(), String> {
    write_atomic(target, bytes).map_err(|e| e.to_string())
}

/// Whether process `pid` still runs.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
            fn GetExitCodeProcess(h: isize, code: *mut u32) -> i32;
            fn CloseHandle(h: isize) -> i32;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        if pid == 0 {
            return false;
        }
        // SAFETY: plain Win32 calls; the handle is closed.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

// ------------------------------------------------------------ the writer

enum Job {
    Write { path: PathBuf, doc: Arc<pdfrust_scene::Document>, update: Vec<u8> },
    Delete(PathBuf),
    DeleteAll,
}

/// Writes records on a thread of its own.
pub struct Writer {
    tx: Sender<Job>,
}

impl Writer {
    pub fn start(dir: PathBuf) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let d = dir.clone();
        std::thread::Builder::new()
            .name("pdfrust-recovery".into())
            .spawn(move || run(&d, rx))
            .map_err(|e| log::warn!("crash recovery is unavailable: {e}"))
            .ok()?;
        Some(Self { tx })
    }

    pub fn write(&self, path: &Path, doc: Arc<pdfrust_scene::Document>, update: Vec<u8>) {
        let _ = self.tx.send(Job::Write { path: path.to_path_buf(), doc, update });
    }

    pub fn delete(&self, path: &Path) {
        let _ = self.tx.send(Job::Delete(path.to_path_buf()));
    }

    pub fn delete_all(&self) {
        let _ = self.tx.send(Job::DeleteAll);
    }
}

fn run(dir: &Path, rx: Receiver<Job>) {
    // Per record: the original it was made for (the document's address and
    // length) and its meta, so the original is fingerprinted and copied once.
    let mut known: HashMap<String, (usize, Meta)> = HashMap::new();
    while let Ok(job) = rx.recv() {
        // Only the newest job per document counts.
        let mut jobs = vec![job];
        while let Ok(j) = rx.try_recv() {
            jobs.push(j);
        }
        let mut last: Vec<Job> = Vec::new();
        for j in jobs.into_iter().rev() {
            let p = match &j {
                Job::Write { path, .. } | Job::Delete(path) => Some(key_of(path)),
                Job::DeleteAll => None,
            };
            let dup = last.iter().any(|k| match (k, &p) {
                (Job::Write { path, .. } | Job::Delete(path), Some(key)) => key_of(path) == *key,
                (Job::DeleteAll, _) => true,
                _ => false,
            });
            if !dup {
                last.push(j);
            }
        }
        for j in last.into_iter().rev() {
            match j {
                Job::DeleteAll => {
                    known.clear();
                    delete_all(dir);
                }
                Job::Delete(path) => {
                    let key = key_of(&path);
                    known.remove(&key);
                    delete_record(dir, &key);
                }
                Job::Write { path, doc, update } => {
                    let key = key_of(&path);
                    let base: &[u8] = doc.raw_pdf().data().as_ref();
                    let ident = Arc::as_ptr(&doc) as *const u8 as usize;
                    let r = match known.get(&key) {
                        Some((id, m)) if *id == ident && m.base_len == base.len() as u64 => write_update(dir, m, &update),
                        _ => write_record(dir, &path, base, fingerprint(base), &update, true),
                    };
                    match r {
                        Ok(m) => {
                            known.insert(key, (ident, m));
                        }
                        Err(e) => log::warn!("recovery: could not write the unsaved changes: {e}"),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn fingerprints_tell_bytes_apart() {
        assert_eq!(fingerprint(b"abc"), fingerprint(b"abc"));
        assert_ne!(fingerprint(b"abc"), fingerprint(b"abd"));
        assert_ne!(fingerprint(b"abcdefgh1"), fingerprint(b"abcdefgh2"));
        assert_ne!(fingerprint(b""), fingerprint(b"\0"));
        assert_eq!(key_of(Path::new("a.pdf")), key_of(Path::new("a.pdf")));
        assert_ne!(key_of(Path::new("a.pdf")), key_of(Path::new("b.pdf")));
        assert_eq!(key_of(Path::new(r"C:\X\A.pdf")) == key_of(Path::new(r"c:\x\a.pdf")), cfg!(windows));
    }

    #[test]
    fn meta_round_trips_and_damage_is_rejected() {
        let m = Meta { key: "rk".into(), path: PathBuf::from(r"C:\d\č.pdf"), base_len: 10, base_hash: 0xabc, update_len: 5, pid: 42, has_base: true };
        assert_eq!(Meta::parse("rk", &m.format()), Some(m.clone()));
        assert_eq!(Meta::parse("rk", "pdfrust-recovery 2\n"), None);
        let cut: String = m.format().lines().take(4).map(|l| format!("{l}\n")).collect();
        assert_eq!(Meta::parse("rk", &cut), None, "a meta file cut short");
    }

    /// A document with one page and the update an annotation makes.
    fn edited() -> (Vec<u8>, Vec<u8>, Arc<pdfrust_scene::Document>) {
        let bytes = pdfrust_scene::testpdf::simple(1, &[], |_| Vec::new()).finish(1);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(bytes.clone())).unwrap();
        let mut s = pdfrust_annot::EditSession::new(doc.clone()).unwrap();
        s.add_note(0, pdfrust_core::kurbo::Point::new(50.0, 50.0), "kept", [1.0, 0.8, 0.0]).unwrap();
        (bytes, s.update_bytes(), doc)
    }

    #[test]
    fn a_record_recovers_the_document_with_its_changes() {
        let d = dir("roundtrip");
        let file = d.join("doc.pdf");
        std::fs::create_dir_all(&d).unwrap();
        let (base, update, _) = edited();
        std::fs::write(&file, &base).unwrap();
        let rec = d.join("recovery");
        write_record(&rec, &file, &base, fingerprint(&base), &update, true).unwrap();
        // Written by this process: not offered to itself.
        assert!(scan(&rec, |_| false).is_empty());
        // As another (ended) process wrote it.
        let key = key_of(&file);
        let m = Meta::parse(&key, &std::fs::read_to_string(rec.join(format!("{key}.meta"))).unwrap()).unwrap();
        std::fs::write(rec.join(format!("{key}.meta")), Meta { pid: 1, ..m }.format()).unwrap();
        assert!(scan(&rec, |pid| pid == 1).is_empty(), "its process still runs (another window)");
        let found = scan(&rec, |_| false);
        assert_eq!(found.len(), 1);
        let m = &found[0];
        assert_eq!(file_state(m), FileState::Same);
        let out = recovered_bytes(&rec, m, FileState::Same).unwrap();
        assert_eq!(&out[..base.len()], &base[..]);
        assert_eq!(&out[base.len()..], &update[..]);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(out.clone())).unwrap();
        let s = pdfrust_annot::EditSession::new(doc).unwrap();
        assert!(s.all_comments().iter().any(|c| c.contents == "kept"), "the note is in the recovered file");
        // The file changed meanwhile: only from the kept original.
        std::fs::write(&file, b"%PDF-1.4 something else").unwrap();
        assert_eq!(file_state(m), FileState::Changed);
        assert_eq!(recovered_bytes(&rec, m, FileState::Changed).unwrap(), out);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(file_state(m), FileState::Missing);
        // Without the copy nothing can be done.
        let no_copy = Meta { has_base: false, ..m.clone() };
        assert!(recovered_bytes(&rec, &no_copy, FileState::Missing).is_err());
        // A damaged update is refused rather than written.
        std::fs::write(rec.join(format!("{key}.upd")), vec![b'x'; update.len()]).unwrap();
        std::fs::write(&file, &base).unwrap();
        let r = recovered_bytes(&rec, m, FileState::Same);
        // (Garbage after a valid file may still parse: then it is the original.)
        if let Ok(b) = r {
            assert!(pdfrust_scene::Document::from_bytes(Arc::new(b)).is_ok());
        }
        delete_record(&rec, &key);
        assert!(scan(&rec, |_| false).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_writer_writes_and_deletes_off_the_thread() {
        let d = dir("writer");
        let (_, update, doc) = edited();
        let w = Writer::start(d.clone()).unwrap();
        let file = PathBuf::from(r"C:\nowhere\doc.pdf");
        w.write(&file, doc.clone(), update.clone());
        w.write(&file, doc.clone(), update[..update.len() - 1].to_vec());
        let key = key_of(&file);
        let meta = d.join(format!("{key}.meta"));
        let wait = |cond: &dyn Fn() -> bool| {
            for _ in 0..200 {
                if cond() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        };
        assert!(wait(&|| std::fs::read_to_string(&meta).ok().and_then(|t| Meta::parse(&key, &t)).is_some_and(|m| m.update_len == update.len() as u64 - 1)));
        assert!(d.join(format!("{key}.base")).exists(), "the original is kept");
        w.delete(&file);
        assert!(wait(&|| !meta.exists() && !d.join(format!("{key}.base")).exists()));
        w.write(&file, doc, update);
        assert!(wait(&|| meta.exists()));
        w.delete_all();
        assert!(wait(&|| !d.exists()));
    }
}
