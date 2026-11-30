//! The threads of text recognition: one recognition thread that owns the
//! OCR engine (made on first use; one per process, its calls serialized)
//! and runs one job at a time, and short analysis threads that look at a
//! newly shown document (its key, stored results, whether it looks
//! scanned, whether it has a text layer of ours). Nothing here runs unless
//! a document is shown (analysis, bounded to a few pages) or the user asked
//! for recognition.
//!
//! The engine-dependent part is [`run_job`]'s call of `ocr_page`; the rest
//! of the logic is in `ocr_job.rs`.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pdfrust_core::PageSource;
use pdfrust_ocr::{analyze_page, ocr_page, CancelToken, DocKey, Engine, Heuristic, LanguageChoice, LanguageInfo, OcrError, PageOptions};
use pdfrust_scene::Document;

use crate::ocr_job::{self, JobEvent, Problem};
use crate::ocr_text::overlay;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Where the view is, for the order of a running job (updated each frame).
#[derive(Debug, Default)]
pub struct Focus {
    page: AtomicUsize,
    visible: Mutex<Range<usize>>,
}

impl Focus {
    pub fn set(&self, page: usize, visible: Range<usize>) {
        self.page.store(page, Ordering::Relaxed);
        *self.visible.lock().unwrap_or_else(|e| e.into_inner()) = visible;
    }

    fn get(&self) -> (usize, Range<usize>) {
        (self.page.load(Ordering::Relaxed), self.visible.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

/// A recognition job.
pub struct JobSpec {
    pub id: u64,
    pub doc: Arc<Document>,
    pub key: DocKey,
    pub pages: Vec<usize>,
    pub language: LanguageChoice,
    pub force: bool,
    pub cancel: CancelToken,
    pub focus: Arc<Focus>,
    /// Store the results here when done (`None`: not stored).
    pub store: Option<PathBuf>,
}

/// The installed languages, the user's, and the language "your Windows
/// language" resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Languages {
    pub installed: Vec<LanguageInfo>,
    pub profile_tag: Option<String>,
}

enum Cmd {
    Languages,
    Job(JobSpec),
}

pub enum Event {
    Languages(Result<Languages, Problem>),
    Job { id: u64, ev: JobEvent },
    Analysis(Analysis),
}

/// The recognition thread.
pub struct Worker {
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    out: Sender<Event>,
    wake: Wake,
}

impl Worker {
    pub fn start(wake: Wake) -> Option<Self> {
        let (tx, cmd_rx) = mpsc::channel();
        let (out, rx) = mpsc::channel();
        let (o, w) = (out.clone(), wake.clone());
        std::thread::Builder::new()
            .name("pdfrust-ocr".into())
            .spawn(move || run(cmd_rx, o, w))
            .map_err(|e| log::warn!("text recognition is unavailable: {e}"))
            .ok()?;
        Some(Self { tx, rx, out, wake })
    }

    pub fn languages(&self) {
        let _ = self.tx.send(Cmd::Languages);
    }

    pub fn recognize(&self, job: JobSpec) {
        let _ = self.tx.send(Cmd::Job(job));
    }

    /// Analyse `doc` (see [`analyze`]) on a thread of its own; `stop` ends
    /// it early (another document is shown).
    pub fn analyze(&self, doc: Arc<Document>, pages: Vec<usize>, store: Option<PathBuf>, stop: Arc<AtomicBool>) {
        let (out, wake) = (self.out.clone(), self.wake.clone());
        let _ = std::thread::Builder::new().name("pdfrust-ocr-scan".into()).spawn(move || {
            if let Some(a) = analyze(&doc, &pages, store.as_deref(), &stop) {
                if out.send(Event::Analysis(a)).is_ok() {
                    wake();
                }
            }
        });
    }

    pub fn poll(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}

/// What the analysis of a shown document found.
#[derive(Debug, Clone)]
pub struct Analysis {
    /// `PageSource::id` of the document analysed.
    pub doc_id: u64,
    pub key: DocKey,
    /// The analysed pages look scanned (`ocr_job::looks_scanned`).
    pub scanned: bool,
    /// Some page has a text layer of ours.
    pub has_layer: bool,
    /// Pages of stored results taken in.
    pub imported: usize,
}

/// At most this many pages are checked for a text layer of ours.
const LAYER_CHECK_PAGES: usize = 5000;

/// The key of `doc`, its stored results (from `store`), whether `pages`
/// look scanned, whether it has a text layer of ours. `None` when `stop`
/// was set meanwhile.
pub fn analyze(doc: &Arc<Document>, pages: &[usize], store: Option<&std::path::Path>, stop: &AtomicBool) -> Option<Analysis> {
    let key = overlay().key_of(doc);
    let mut imported = 0;
    if let Some(dir) = store {
        if overlay().count(key) == 0 {
            if let Some(blob) = crate::ocr_store::load(dir, key) {
                match overlay().import(&blob) {
                    Ok((k, n)) if k == key => imported = n,
                    Ok(_) => overlay().remove_document(key),
                    Err(e) => {
                        log::warn!("stored recognized text unreadable: {e}");
                        crate::ocr_store::remove(dir, key);
                    }
                }
            }
        }
    }
    let n = doc.page_count();
    let mut has_layer = false;
    for p in 0..n.min(LAYER_CHECK_PAGES) {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if pdfrust_ocr::has_text_layer(doc, p) {
            has_layer = true;
            break;
        }
    }
    let h = Heuristic::default();
    let mut analyses = Vec::new();
    for &p in pages {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if let Ok(a) = analyze_page(doc, p, &h) {
            analyses.push(a);
        }
    }
    let scanned = ocr_job::looks_scanned(&analyses, has_layer, &h);
    Some(Analysis { doc_id: doc.id(), key, scanned, has_layer, imported })
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>, wake: Wake) {
    let mut engine: Option<Result<Engine, Problem>> = None;
    fn get_engine(engine: &mut Option<Result<Engine, Problem>>) -> Result<(), Problem> {
        if engine.is_none() {
            *engine = Some(Engine::new().map_err(|e| {
                log::warn!("OCR engine: {e}");
                Problem::of(&e)
            }));
        }
        match engine.as_ref().expect("made above") {
            Ok(_) => Ok(()),
            Err(p) => Err(p.clone()),
        }
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Languages => {
                let r = get_engine(&mut engine).and_then(|()| {
                    let e = engine.as_ref().and_then(|e| e.as_ref().ok()).expect("an engine");
                    let installed = e.languages().map_err(|e| Problem::of(&e))?;
                    let profile_tag = e.resolve(&LanguageChoice::UserProfile).ok().and_then(|v| v.into_iter().next());
                    Ok(Languages { installed, profile_tag })
                });
                if tx.send(Event::Languages(r)).is_err() {
                    return;
                }
                wake();
            }
            Cmd::Job(spec) => {
                let id = spec.id;
                let send = |ev: JobEvent| {
                    let ok = tx.send(Event::Job { id, ev }).is_ok();
                    wake();
                    ok
                };
                match get_engine(&mut engine) {
                    Err(p) => {
                        send(JobEvent::Failed(p));
                    }
                    Ok(()) => {
                        let e = engine.as_ref().and_then(|e| e.as_ref().ok()).expect("an engine");
                        run_job(e, spec, &send);
                    }
                }
            }
        }
    }
}

/// Progress reports at most this often (and at each page's start and end).
const PROGRESS_EVERY: Duration = Duration::from_millis(120);

/// Recognize the pages of `spec`, nearest to the view first, reporting
/// through `send`; each recognized page goes into the overlay at once.
fn run_job(engine: &Engine, spec: JobSpec, send: &dyn Fn(JobEvent) -> bool) {
    let JobSpec { doc, key, pages, language, force, cancel, focus, store, .. } = spec;
    let h = Heuristic::default();
    let mut opts = PageOptions { language: language.clone(), heuristic: h, ..PageOptions::default() };
    let mut remaining = pages;
    let mut any = false;
    let outcome = loop {
        if cancel.is_cancelled() {
            break JobEvent::Cancelled;
        }
        let (page_in_view, visible) = focus.get();
        let Some(i) = ocr_job::next_page(&remaining, page_in_view, visible) else { break JobEvent::Finished };
        let page = remaining.swap_remove(i);
        if !send(JobEvent::Page { page, fraction: 0.0 }) {
            return;
        }
        match analyze_page(&doc, page, &h) {
            Ok(a) => {
                if let Some(why) = ocr_job::skip(&a, force, &h) {
                    send(JobEvent::Skipped { page, why });
                    continue;
                }
            }
            Err(e) => {
                send(JobEvent::PageFailed { page, message: e.to_string() });
                continue;
            }
        }
        let mut last = Instant::now();
        let result = ocr_page(engine, &doc, page, &opts, &cancel, &mut |f| {
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                send(JobEvent::Page { page, fraction: f });
            }
        });
        match result {
            Ok(p) => {
                let words = p.word_count();
                // Automatic language: the first page with words decides.
                if opts.language == LanguageChoice::Auto && words > 0 {
                    opts.language = LanguageChoice::Tag(p.language.clone());
                }
                overlay().insert(key, p);
                any = true;
                if !send(JobEvent::Recognized { page, words }) {
                    return;
                }
            }
            Err(OcrError::Cancelled) => break JobEvent::Cancelled,
            Err(e) if Problem::is_fatal(&e) => break JobEvent::Failed(Problem::of(&e)),
            Err(e) => {
                send(JobEvent::PageFailed { page, message: e.to_string() });
            }
        }
    };
    // What was recognized is kept, also of a cancelled job.
    if let (true, Some(dir)) = (any, store) {
        if let Err(e) = crate::ocr_store::save(&dir, key, &overlay().export(key), crate::ocr_store::CAP_BYTES) {
            log::warn!("could not store the recognized text: {e}");
        }
    }
    drop(doc);
    send(outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shown_scan_is_recognized_as_one() {
        let doc = crate::ocr_text::tests::scan_document(21);
        let stop = AtomicBool::new(false);
        let a = analyze(&doc, &[0, 1], None, &stop).unwrap();
        assert!(a.scanned && !a.has_layer && a.imported == 0);
        assert_eq!(a.key, DocKey::of_document(&doc));
        let a = analyze(&doc, &[1], None, &stop).unwrap();
        assert!(!a.scanned, "the page with text alone");
        stop.store(true, Ordering::Relaxed);
        assert!(analyze(&doc, &[0, 1], None, &stop).is_none());
    }

    #[test]
    fn stored_results_are_taken_in_when_the_document_is_shown() {
        let doc = crate::ocr_text::tests::scan_document(22);
        let key = DocKey::of_document(&doc);
        let dir = std::env::temp_dir().join(format!("pdfrust-ocr-worker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = pdfrust_ocr::OcrCache::new();
        cache.insert(key, crate::ocr_text::tests::ocr(0, &[&[("Skenirano", [1.0, 1.0, 20.0, 5.0])]]));
        crate::ocr_store::save(&dir, key, &cache.export(key), 1 << 20).unwrap();
        let a = analyze(&doc, &[0], Some(&dir), &AtomicBool::new(false)).unwrap();
        assert_eq!(a.imported, 1);
        assert!(crate::ocr_text::page_text(&doc, 0).unwrap().text().contains("Skenirano"));
        overlay().remove_document(key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_focus_is_shared() {
        let f = Focus::default();
        f.set(7, 6..9);
        assert_eq!(f.get(), (7, 6..9));
    }
}
