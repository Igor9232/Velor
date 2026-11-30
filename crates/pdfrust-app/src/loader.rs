//! Opening documents on a background thread.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use pdfrust_core::{DocLayout, PageSource};
use winit::event_loop::EventLoopProxy;

use crate::AppEvent;

pub struct Loaded {
    pub source: Arc<dyn PageSource>,
    /// The same document, for what is not part of `PageSource` (its text).
    pub document: Arc<pdfrust_scene::Document>,
    pub layout: Arc<DocLayout>,
    pub open_ms: f64,
    /// Identity of the file for the preview cache (when it is enabled).
    pub key: Option<crate::previews::DocKey>,
}

pub struct LoadResult {
    /// Matches `App::load_generation` of the request; stale results are dropped.
    pub generation: u64,
    pub path: PathBuf,
    pub result: Result<Loaded, String>,
    /// The document is encrypted and did not open with the password given
    /// (none, or a wrong one: see `with_password`).
    pub locked: bool,
    /// A password was given.
    pub with_password: bool,
    /// The password the document opened with, handed back for the tab to
    /// keep (editing an encrypted document needs it); `None` on failure.
    pub password: Option<crate::password::Secret>,
}

/// Open `path` off the UI thread and deliver the result as an event.
/// With `want_key`, the file's preview cache key is computed as well.
#[allow(dead_code)] // the app opens through `spawn_open_with`
pub fn spawn_open(path: PathBuf, generation: u64, want_key: bool, proxy: EventLoopProxy<AppEvent>) {
    spawn_open_with(path, generation, want_key, None, proxy)
}

/// [`spawn_open`] with the password of an encrypted document. The password
/// comes back in [`LoadResult::password`] if the document opened with it
/// (else the loader thread drops and wipes it); a document opened with one
/// gets no preview cache key, so none of its pages is stored on disk.
pub fn spawn_open_with(
    path: PathBuf,
    generation: u64,
    want_key: bool,
    password: Option<crate::password::Secret>,
    proxy: EventLoopProxy<AppEvent>,
) {
    let with_password = password.is_some();
    // No previews on disk while history is off: they would show what was read.
    let want_key = want_key && !with_password && !crate::startup::history_off();
    let spawned = std::thread::Builder::new().name("pdfrust-open".into()).spawn({
        let path = path.clone();
        let proxy = proxy.clone();
        move || {
            let key = |when: &str| {
                crate::previews::doc_key(&path)
                    .map_err(|e| log::warn!("preview cache: cannot identify {} ({when}): {e}", path.display()))
                    .ok()
            };
            let before = if want_key { key("before parsing") } else { None };
            let (mut result, locked) = match open(&path, password.as_ref().map(|p| p.as_str())) {
                Ok(l) => (Ok(l), false),
                Err((message, locked)) => (Err(message), locked),
            };
            // Kept only for a document it opened.
            let password = if result.is_ok() { password } else { None };
            if let (Ok(loaded), Some(k)) = (&mut result, before) {
                if is_encrypted(loaded.document.raw_pdf().data().as_ref()) {
                    // Encrypted (also without an open password): its pages
                    // are never written to disk unencrypted.
                    log::info!("preview cache: {} is encrypted; not cached", path.display());
                } else {
                    // Only if the file did not change while it was parsed: the
                    // previews stored under the key must show this version.
                    loaded.key = key("after parsing").filter(|k2| *k2 == k);
                    if loaded.key.is_none() {
                        log::info!("preview cache: {} changed while opening; not cached", path.display());
                    }
                }
            }
            let _ = proxy.send_event(AppEvent::Loaded(Box::new(LoadResult { generation, path, result, locked, with_password, password })));
        }
    });
    if let Err(e) = spawned {
        let _ = proxy.send_event(AppEvent::Loaded(Box::new(LoadResult {
            generation,
            path,
            result: Err(crate::l10n::Text::fill(crate::l10n::common::T::ErrThread, &[&e])),
            locked: false,
            with_password,
            password: None,
        })));
    }
}

/// Whether the file `data` is encrypted: an `/Encrypt` entry in the trailer
/// the last `startxref` points at, or anywhere in the last 64 KB (the last
/// trailer of an incremental update). A false "yes" only costs the preview
/// cache, so the check errs that way.
pub fn is_encrypted(data: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"/Encrypt";
    const WINDOW: usize = 64 << 10;
    let find = |hay: &[u8], n: &[u8]| hay.windows(n.len()).position(|w| w == n);
    let tail = &data[data.len().saturating_sub(WINDOW)..];
    if find(tail, NEEDLE).is_some() {
        return true;
    }
    let Some(pos) = tail.windows(9).rposition(|w| w == b"startxref") else {
        // No trailer found where it belongs: look everywhere.
        return find(data, NEEDLE).is_some();
    };
    let digits: Vec<u8> = tail[pos + 9..].iter().copied().skip_while(|b| b.is_ascii_whitespace()).take_while(|b| b.is_ascii_digit()).collect();
    match std::str::from_utf8(&digits).ok().and_then(|s| s.parse::<usize>().ok()) {
        Some(offset) if offset < data.len() => find(&data[offset..(offset + WINDOW).min(data.len())], NEEDLE).is_some(),
        _ => find(data, NEEDLE).is_some(),
    }
}

/// Errors: the message, and whether the document wants a (different) password.
fn open(path: &std::path::Path, password: Option<&str>) -> Result<Loaded, (String, bool)> {
    let t0 = Instant::now();
    // A panic inside the parser must not take the application down.
    let r = std::panic::catch_unwind(|| -> Result<Loaded, (String, bool)> {
        let opened = match password {
            Some(pw) => pdfrust_scene::Document::open_with_password(path, pw),
            None => pdfrust_scene::Document::open(path),
        };
        let doc = opened.map_err(|e| {
            let locked = matches!(e, pdfrust_core::SourceError::PasswordRequired);
            (crate::l10n::common::source_error(&e), locked)
        })?;
        let n = doc.page_count();
        if n == 0 {
            return Err((crate::l10n::t(crate::l10n::common::T::ErrNoPages).to_owned(), false));
        }
        let sizes: Vec<_> = (0..n).map(|i| doc.page_size(i)).collect();
        if let Some(i) = sizes.iter().position(|s| !(s.width > 0.0 && s.height > 0.0 && s.is_finite())) {
            return Err((crate::l10n::Text::fill(crate::l10n::common::T::ErrBadPageSize, &[&(i + 1)]), false));
        }
        let layout = DocLayout::vertical(sizes, DocLayout::DEFAULT_GAP, DocLayout::DEFAULT_MARGIN);
        let source: Arc<dyn PageSource> = doc.clone();
        Ok(Loaded { source, document: doc, layout: Arc::new(layout), open_ms: 0.0, key: None })
    });
    let mut loaded = match r {
        Ok(r) => r?,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            return Err((crate::l10n::Text::fill(crate::l10n::common::T::ErrCrashed, &[&msg]), false));
        }
    };
    loaded.open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_locked_document_asks_for_its_password() {
        let mut b = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new());
        b.encrypt("test", "owner", -3904);
        let path = std::env::temp_dir().join(format!("pdfrust-locked-{}.pdf", std::process::id()));
        std::fs::write(&path, b.finish(1)).unwrap();
        let locked = |pw: Option<&str>| match super::open(&path, pw) {
            Ok(_) => None,
            Err((_, locked)) => Some(locked),
        };
        assert_eq!(locked(None), Some(true), "no password");
        assert_eq!(locked(Some("wrong")), Some(true), "wrong password");
        assert_eq!(locked(Some("test")), None, "user password");
        assert_eq!(locked(Some("owner")), None, "owner password");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encrypted_documents_are_recognised_also_without_an_open_password() {
        let plain = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new()).finish(1);
        assert!(!super::is_encrypted(&plain));
        // Only an owner password: opens without asking, but is encrypted.
        let mut b = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new());
        b.encrypt("", "owner", -3904);
        let restricted = b.finish(1);
        assert!(super::is_encrypted(&restricted));
        let doc = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(restricted)).expect("opens without a password");
        assert!(super::is_encrypted(doc.raw_pdf().data().as_ref()));
        // A big encrypted file: the trailer far from its end.
        let mut big = vec![b' '; 200_000];
        big.extend_from_slice(b"trailer << /Encrypt 5 0 R >>\n");
        big.extend(std::iter::repeat_n(b'%', 100_000));
        big.extend_from_slice(b"\nstartxref\n200000\n%%EOF\n");
        assert!(super::is_encrypted(&big));
        assert!(!super::is_encrypted(b"%PDF-1.7 no trailer"));
    }
}
