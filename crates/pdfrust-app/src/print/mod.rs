//! Printing (Windows): File menu "Print…" / Ctrl+P.
//!
//! 1. A dialog of our own (`ui.rs`) with what the system dialog lacks, and
//!    a live preview of the first (or any) sheet side (`preview.rs`): page
//!    scaling (fit, actual size, shrink oversized pages, custom %), turning
//!    pages to the paper's orientation, centring, odd/even/reversed pages or
//!    the current view, n-up sheets, booklets, posters, grayscale and pure
//!    black, resolution.
//! 2. The system print dialog (`PrintDlgExW`, `win.rs`): printer and its
//!    properties, copies, collation, all pages / current page / ranges.
//!    "Print to file" is the "Microsoft Print to PDF" printer. It runs on
//!    the print thread, owned by a window of that thread; meanwhile the
//!    application's window shows a cover with "Show the Print window" and
//!    Cancel, and keeps drawing.
//! 3. The job on the print thread: the pages are imposed on sheet sides
//!    (`impose.rs`), each page is loaded complete through the document
//!    (never a draft), placed (`layout.rs`, `/UserUnit` applied),
//!    rasterized at the printer's resolution (at most 600 dpi, or up to
//!    1200 with "full resolution", ~100/160 Mpx per page) by a Vello renderer
//!    on a GPU device of its own, kept for later jobs (`raster.rs`), in
//!    bands; each band goes to the printer with `StretchDIBits`
//!    (`device.rs`, `win.rs`). Copies are made by the driver where it can
//!    (duplex and stapling stay right), else by the program. One band of
//!    pixels and one page exist at a time.
//! 4. A small panel shows "Printing page 3 of 12…" with Cancel; the
//!    application stays usable. Errors are shown in it. Every GDI failure
//!    and every cancel abandons the spooled job (`AbortDoc`).
//!
//! Closing the window while a job runs: the application asks
//! [`Printing::close_requested`] (which asks the user) and closes when
//! [`Printing::take_close_confirmed`] says so; dropping `Printing` cancels
//! and waits (bounded) for the job to be abandoned properly.
//!
//! Nothing of this runs or allocates until the user prints: the view only
//! asks [`Printing::poll`] (a `None` check while no job exists).
//!
//! `pdfrust FILE.pdf --print-test DIR` runs the whole pipeline offscreen
//! into simulated sheets (`cli.rs`).
//!
//! Pages print in "print mode" (`Document::for_print_with`: annotations
//! with the Print flag, NoView ones included, filtered as the dialog's
//! annotation choice says; layers in their print state; no screen level of
//! detail; never in the reader's night or sepia colours). See
//! `job::print_document`.

pub mod cli;
pub mod color;
pub mod device;
#[cfg(windows)]
pub mod gdi;
pub mod impose;
pub mod job;
pub mod layout;
mod preview;
pub mod range;
pub mod raster;
pub mod text;
mod ui;
pub mod vector;
#[cfg(all(test, windows))]
mod vector_tests;
#[cfg(windows)]
pub mod win;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::Rect;
use pdfrust_render::Gpu;
use pdfrust_scene::Document;

pub use layout::{Options, Paper, Scaling};

#[derive(Debug, Clone, PartialEq)]
pub enum PrintError {
    Cancelled,
    Failed(String),
}

/// Where a print job is.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// The system dialog is open.
    Choosing,
    Preparing,
    /// Sheet `sheet` (0-based) of `sheets` is being printed.
    Page { sheet: usize, sheets: usize },
    Finishing,
    /// `notes`: pages vector output printed (partly) as images, and why.
    Done { sheets: usize, printer: String, notes: Vec<String> },
    Cancelled,
    Failed(String),
    /// The system dialog was cancelled: nothing to show.
    Closed,
}

impl Status {
    fn terminal(&self) -> bool {
        matches!(self, Status::Done { .. } | Status::Cancelled | Status::Failed(_) | Status::Closed)
    }
}

/// State shared with the print thread.
struct Shared {
    status: Mutex<Status>,
    gen: AtomicU64,
    cancel: AtomicBool,
    /// The print thread's id while its system dialog is open (0: none).
    dialog_thread: AtomicU32,
    /// The paper of the printer used, for later previews.
    paper: Mutex<Option<(Paper, String)>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn set(&self, s: Status) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = s;
        self.gen.fetch_add(1, Ordering::AcqRel);
        (self.wake)();
    }
}

/// What a document asks of printing (`/ViewerPreferences`): initial values
/// of the dialogs, which the user can change. `/Duplex` starts the system
/// dialog on the default printer when its driver can print both sides.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocDefaults {
    /// `/PrintScaling /None`: actual size.
    pub scaling: Option<Scaling>,
    /// `/NumCopies`.
    pub copies: Option<u32>,
    /// `/PrintPageRange`, 1-based inclusive, for the system dialog.
    pub ranges: Vec<(u32, u32)>,
    /// `/Duplex` as the driver's `dmDuplex` (`DMDUP_*`).
    pub duplex: Option<i16>,
}

/// `/Duplex` as `DEVMODE.dmDuplex`: 1 one side, 2 both sides flipped on
/// the long edge (`DMDUP_VERTICAL`), 3 on the short edge.
pub fn dm_duplex(d: pdfrust_scene::Duplex) -> i16 {
    match d {
        pdfrust_scene::Duplex::Simplex => 1,
        pdfrust_scene::Duplex::DuplexFlipLongEdge => 2,
        pdfrust_scene::Duplex::DuplexFlipShortEdge => 3,
    }
}

/// The print defaults of a document's viewer preferences.
pub fn doc_defaults(p: &pdfrust_scene::ViewerPreferences) -> DocDefaults {
    DocDefaults {
        scaling: (p.print_scaling == Some(pdfrust_scene::PrintScaling::None)).then_some(Scaling::Actual),
        copies: p.num_copies.filter(|n| *n > 1),
        ranges: p.print_page_range.iter().take(64).map(|&(a, b)| (a as u32 + 1, b as u32 + 1)).collect(),
        duplex: p.duplex.map(dm_duplex),
    }
}

/// How long closing the application waits for a cancelled job to be
/// abandoned in the spooler.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

/// Printing as the application sees it.
pub struct Printing {
    doc: Option<Arc<Document>>,
    title: String,
    wake: Arc<dyn Fn() + Send + Sync>,
    options: Options,
    /// Our options dialog is open.
    dialog: bool,
    /// The dialog's "Print…" was chosen: the application calls `start`.
    start: bool,
    job: Option<Arc<Shared>>,
    thread: Option<std::thread::JoinHandle<()>>,
    seen: u64,
    /// What the panel shows (`None`: no panel).
    shown: Option<Status>,
    hide_at: Option<Instant>,
    /// The system dialog of the running job is open.
    choosing: bool,
    /// The GPU (for previews; the job gets it from `start`).
    gpu: Option<Gpu>,
    /// The current view: page and its visible part in page space.
    view: Option<(usize, Rect)>,
    /// The paper and name of the printer last used.
    last_paper: Option<(Paper, String)>,
    preview: preview::Preview,
    preview_only: bool,
    /// "Printing is in progress" is asked before closing.
    confirm_close: bool,
    /// The user chose to cancel and close: close once the job ended.
    close_after: bool,
    close_now: bool,
    /// The document's print defaults (applied when the dialog first opens
    /// for it), and the document they were applied for.
    defaults: DocDefaults,
    defaults_for: Option<(String, usize)>,
}

impl Printing {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Printing {
            doc: None,
            title: String::new(),
            preview: preview::Preview::new(wake.clone()),
            preview_only: false,
            wake,
            options: Options::default(),
            dialog: false,
            start: false,
            job: None,
            thread: None,
            seen: 0,
            shown: None,
            hide_at: None,
            choosing: false,
            gpu: None,
            view: None,
            last_paper: None,
            confirm_close: false,
            close_after: false,
            close_now: false,
            defaults: DocDefaults::default(),
            defaults_for: None,
        }
    }

    /// The options of the dialog.
    #[allow(dead_code)]
    pub fn options(&self) -> Options {
        self.options
    }

    /// Set the options of the dialog (initial values the user can change).
    pub fn set_options(&mut self, options: Options) {
        self.options = options;
    }

    /// The document's own print defaults (`/ViewerPreferences`) as the
    /// dialogs' initial values: scaling here, copies and page range in the
    /// system dialog. Applied once per document, when the setting "Honour
    /// the document's initial view" is on; the user changes them freely.
    fn apply_doc_defaults(&mut self) {
        use pdfrust_core::PageSource;
        let Some(doc) = &self.doc else { return };
        // (Keyed by the file, not the document object: an edited version
        // of the same file keeps the user's choices.)
        let key = (self.title.clone(), doc.page_count());
        if self.defaults_for.as_ref() == Some(&key) {
            return;
        }
        self.defaults_for = Some(key);
        self.defaults = if crate::settings::get().honour_open_view { doc_defaults(&doc.open_settings().preferences) } else { DocDefaults::default() };
        if let Some(s) = self.defaults.scaling {
            let o = Options { scaling: s, ..self.options };
            self.set_options(o);
        }
    }

    /// The document new jobs print (a running job keeps its own). For an
    /// edited document, pass the edited version (with its unsaved form
    /// entries) so that what is printed is what is shown.
    pub fn set_document(&mut self, doc: Option<Arc<Document>>, path: Option<&Path>) {
        self.doc = doc;
        self.title = path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Velor".into());
        if self.doc.is_none() {
            // An open dialog stays (its "Print…" waits for the document).
            self.start = false;
        }
    }

    // Hooks for the application (`app.rs`): `set_gpu`, `set_view`,
    // `is_printing`, `close_requested`, `take_close_confirmed`.
    /// The GPU, for the dialog's preview (without it the preview shows
    /// where pages go, but not their content, until the first print).
    #[allow(dead_code)]
    pub fn set_gpu(&mut self, gpu: &Gpu) {
        // A device made again (after a loss): the preview's texture was
        // the old renderer's.
        if self.gpu.is_some() {
            self.preview.gpu_recreated();
        }
        self.gpu = Some(gpu.clone());
    }

    /// The current view (page, visible part in page space) for "Current
    /// view only"; `None` hides that choice.
    #[allow(dead_code)]
    pub fn set_view(&mut self, view: Option<(usize, Rect)>) {
        self.view = view;
    }

    /// "Print…" / Ctrl+P: open the options dialog (not while a job runs).
    pub fn open_dialog(&mut self) {
        if self.job.is_none() {
            self.apply_doc_defaults();
            self.dialog = true;
            self.preview_only = false;
            self.preview.sheet = 0;
        }
    }

    /// Our options dialog, or the cover over the window while the system
    /// dialog is open, or the close question: the view takes no input.
    pub fn dialog_open(&self) -> bool {
        self.dialog || self.choosing || self.confirm_close
    }

    /// A job is running (from the system dialog to the end of spooling).
    #[allow(dead_code)]
    pub fn is_printing(&self) -> bool {
        self.job.is_some()
    }

    /// The window is to close. False: close now. True: a job is running;
    /// the user is asked, and [`Printing::take_close_confirmed`] tells
    /// when to close (after the job was cancelled and abandoned).
    #[allow(dead_code)]
    pub fn close_requested(&mut self) -> bool {
        if self.job.is_none() {
            return false;
        }
        self.confirm_close = true;
        (self.wake)();
        true
    }

    /// The user chose to cancel printing and close, and the job has ended:
    /// close now (once).
    #[allow(dead_code)]
    pub fn take_close_confirmed(&mut self) -> bool {
        std::mem::take(&mut self.close_now)
    }

    /// Whether the options dialog asked for the job to start (once).
    pub fn take_start(&mut self) -> bool {
        std::mem::take(&mut self.start)
    }

    /// Show a job in progress without one, for `--dialog print-progress`
    /// screenshots.
    pub fn demo_progress(&mut self) {
        self.shown = Some(Status::Page { sheet: 2, sheets: 12 });
    }

    /// Ask the user for a printer (system dialog) and print, on a thread of
    /// its own. `current`: the page in view (0-based).
    pub fn start(&mut self, gpu: &Gpu, window: &winit::window::Window, current: usize) {
        let Some(doc) = self.doc.clone() else { return };
        if self.job.is_some() {
            return;
        }
        self.gpu = Some(gpu.clone());
        self.preview.stop();
        let near = window_handle(window);
        let shared = Arc::new(Shared {
            status: Mutex::new(Status::Choosing),
            gen: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            dialog_thread: AtomicU32::new(0),
            paper: Mutex::new(None),
            wake: self.wake.clone(),
        });
        let view = self.view.filter(|_| self.options.current_view);
        let (s, gpu, title, options) = (shared.clone(), gpu.clone(), self.title.clone(), self.options);
        let initial = self.defaults.clone();
        let thread = std::thread::Builder::new()
            .name("pdfrust-print".into())
            .spawn(move || {
                let job = std::panic::AssertUnwindSafe(|| interactive_job(&s, doc, &title, &gpu, near, current, options, view, &initial));
                if std::panic::catch_unwind(job).is_err() {
                    // The panic is in the log; the panel must not wait forever.
                    s.set(Status::Failed(crate::l10n::Text::get(text::T::ErrInternal).to_owned()));
                }
            });
        match thread {
            Ok(t) => {
                self.thread = Some(t);
                self.job = Some(shared);
                self.seen = 0;
                self.shown = None;
                self.choosing = true;
            }
            Err(e) => {
                self.shown = Some(Status::Failed(e.to_string()));
                self.hide_at = None;
            }
        }
    }

    /// Ask the running job to stop (closing its system dialog if open).
    pub fn cancel(&mut self) {
        if let Some(s) = &self.job {
            s.cancel.store(true, Ordering::Relaxed);
            #[cfg(windows)]
            win::close_thread_windows(s.dialog_thread.load(Ordering::Relaxed));
        }
    }

    /// Bring the system print dialog to the front.
    fn raise_dialog(&self) {
        #[cfg(windows)]
        if let Some(s) = &self.job {
            win::raise_thread_windows(s.dialog_thread.load(Ordering::Relaxed));
        }
    }

    /// Cancel and wait up to `wait` for the job to end (the spooled job is
    /// abandoned, `AbortDoc`, not cut off by the process ending).
    pub fn shutdown(&mut self, wait: Duration) {
        self.preview.stop();
        if self.thread.is_none() {
            return;
        }
        self.cancel();
        let t0 = Instant::now();
        while self.thread.as_ref().is_some_and(|t| !t.is_finished()) && t0.elapsed() < wait {
            #[cfg(windows)]
            if let Some(s) = &self.job {
                // A dialog that opened meanwhile is closed too.
                win::close_thread_windows(s.dialog_thread.load(Ordering::Relaxed));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        match self.thread.take() {
            Some(t) if t.is_finished() => {
                let _ = t.join();
            }
            Some(_) => log::warn!("print: the job did not end within {:.0} s of closing", wait.as_secs_f64()),
            None => {}
        }
        self.job = None;
    }

    /// Take the job's news; true when what the panel shows changed. Called
    /// every frame: without a job it is one `None` check.
    pub fn poll(&mut self) -> bool {
        let Some(s) = &self.job else { return false };
        let gen = s.gen.load(Ordering::Acquire);
        if gen == self.seen {
            return false;
        }
        self.seen = gen;
        let status = s.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let terminal = status.terminal();
        self.choosing = status == Status::Choosing;
        // A job with notes (pages printed as images) stays until closed.
        let quiet = match &status {
            Status::Done { notes, .. } => notes.is_empty(),
            s => *s == Status::Cancelled,
        };
        self.hide_at = quiet.then(|| Instant::now() + ui::HIDE_AFTER);
        self.shown = match status {
            Status::Choosing | Status::Closed => None,
            s => Some(s),
        };
        if terminal {
            if let Some(p) = s.paper.lock().ok().and_then(|p| p.clone()) {
                self.last_paper = Some(p);
            }
            self.job = None;
            self.choosing = false;
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            if self.close_after {
                self.close_after = false;
                self.close_now = true;
            }
            self.confirm_close = false;
        }
        true
    }

    fn cancelling(&self) -> bool {
        self.job.as_ref().is_some_and(|s| s.cancel.load(Ordering::Relaxed))
    }

    /// The job the dialog would start now (for the preview).
    fn preview_spec(&self) -> Option<job::JobSpec> {
        use pdfrust_core::PageSource;
        let doc = self.doc.clone()?;
        let n = doc.page_count();
        let mut spec = job::JobSpec::new(doc, (0..n).collect(), self.options);
        spec.view = self.view;
        Some(spec)
    }
}

impl Drop for Printing {
    fn drop(&mut self) {
        // Closing the window ends the job: it is cancelled and abandoned
        // in the spooler (`AbortDoc`) before the process ends.
        self.shutdown(SHUTDOWN_WAIT);
    }
}

/// The window's HWND (0 when unavailable).
fn window_handle(window: &winit::window::Window) -> isize {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

/// The pages vector output printed (partly) as images, for the panel: one
/// line per page (copies and repeats once), at most [`Notes::MAX`].
#[derive(Default)]
pub struct Notes {
    pub lines: Vec<String>,
    seen: std::collections::BTreeSet<usize>,
}

impl Notes {
    const MAX: usize = 4;

    pub fn add(&mut self, r: &job::SheetReport) {
        let line = match r.output {
            job::CellOutput::Fallback(reason) => reason.whole_page_note(r.page),
            job::CellOutput::Vector { overlays, .. } if overlays > 0 => vector::Reason::parts_note(r.page),
            _ => return,
        };
        if self.seen.insert(r.page) && self.lines.len() < Self::MAX {
            self.lines.push(line);
        }
    }
}

/// The print thread: system dialog, then the job.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn interactive_job(
    s: &Shared,
    doc: Arc<Document>,
    title: &str,
    gpu: &Gpu,
    near: isize,
    current: usize,
    options: Options,
    view: Option<(usize, Rect)>,
    initial: &DocDefaults,
) {
    use pdfrust_core::PageSource;

    let _com = win::Com::init();
    let count = doc.page_count();
    s.dialog_thread.store(win::current_thread_id(), Ordering::Relaxed);
    let choice = win::print_dialog_with(near, count, current, initial.copies.unwrap_or(1), &initial.ranges, initial.duplex);
    s.dialog_thread.store(0, Ordering::Relaxed);
    let choice = match choice {
        Ok(Some(c)) => c,
        Ok(None) | Err(PrintError::Cancelled) => return s.set(Status::Closed),
        Err(PrintError::Failed(m)) => return s.set(Status::Failed(m)),
    };
    if s.cancel.load(Ordering::Relaxed) {
        // Closed from the application while the user chose.
        return s.set(Status::Closed);
    }
    s.set(Status::Preparing);
    let pages = match choice.pages.pages(count) {
        Ok(p) => p,
        Err(m) => return s.set(Status::Failed(m)),
    };
    let mut printer = choice.printer;
    let name = printer.name.clone();
    if options.grayscale {
        printer.monochrome();
    }
    let collate = choice.collate || impose::forces_collation(&options.layout);
    let copies = if printer.driver_copies(choice.copies, collate) { 1 } else { choice.copies };
    let mut spec = job::JobSpec::new(job::print_document(&doc, options.annots), pages, options);
    spec.copies = copies;
    spec.collate = collate;
    spec.duplex = printer.duplex();
    spec.view = view;
    let t0 = Instant::now();
    let paper = device::Target::paper(&printer);
    *s.paper.lock().unwrap_or_else(|e| e.into_inner()) = Some((paper, name.clone()));
    log::info!(
        "print: {} side(s) to {name}, {:.0}x{:.0} dpi, sheet {}x{} px, printable {}x{} at {},{}; {} copies by the program, duplex {}",
        spec.plan(&paper).2.len(),
        paper.dpi.0,
        paper.dpi.1,
        paper.size.0,
        paper.size.1,
        paper.printable.0,
        paper.printable.1,
        paper.offset.0,
        paper.offset.1,
        spec.copies,
        spec.duplex
    );
    let mut notes = Notes::default();
    let result = raster::with_cached(gpu, |raster| {
        printer.start_doc(title, None)?;
        let sheets = job::run(
            &spec,
            &mut printer,
            raster,
            &s.cancel,
            &mut |sheet, sheets| s.set(Status::Page { sheet, sheets }),
            &mut |r| {
                notes.add(r);
                log::info!(
                    "print: page {} raster {:?} in {} bands, {} renders, {:?}, load {:.0} ms, {:.0} ms",
                    r.page + 1,
                    r.placement.map(|p| p.raster),
                    r.raster.bands,
                    r.raster.renders,
                    r.output,
                    r.load.as_secs_f64() * 1e3,
                    r.total.as_secs_f64() * 1e3
                )
            },
        )?;
        s.set(Status::Finishing);
        printer.end_doc()?;
        Ok(sheets)
    });
    if result.is_err() {
        // Nothing half-printed stays in the spooler.
        printer.abort();
    }
    // Frees the DC.
    drop(printer);
    log::info!("print: {:?} after {:.1} s", result, t0.elapsed().as_secs_f64());
    s.set(match result {
        Ok(sheets) => Status::Done { sheets, printer: name, notes: notes.lines },
        Err(PrintError::Cancelled) => Status::Cancelled,
        Err(PrintError::Failed(m)) => Status::Failed(m),
    });
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn interactive_job(
    s: &Shared,
    _doc: Arc<Document>,
    _title: &str,
    _gpu: &Gpu,
    _near: isize,
    _current: usize,
    _options: Options,
    _view: Option<(usize, Rect)>,
    _initial: &DocDefaults,
) {
    s.set(Status::Failed(crate::l10n::Text::get(text::T::ErrUnsupported).to_owned()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_documents_print_defaults_are_initial_values() {
        let p = pdfrust_scene::ViewerPreferences {
            print_scaling: Some(pdfrust_scene::PrintScaling::None),
            num_copies: Some(3),
            print_page_range: vec![(0, 1), (3, 4)],
            ..Default::default()
        };
        let d = doc_defaults(&p);
        assert_eq!(d, DocDefaults { scaling: Some(Scaling::Actual), copies: Some(3), ranges: vec![(1, 2), (4, 5)], duplex: None });
        let both = pdfrust_scene::ViewerPreferences { duplex: Some(pdfrust_scene::Duplex::DuplexFlipLongEdge), ..Default::default() };
        assert_eq!(doc_defaults(&both).duplex, Some(2));
        assert_eq!(dm_duplex(pdfrust_scene::Duplex::DuplexFlipShortEdge), 3);
        assert_eq!(dm_duplex(pdfrust_scene::Duplex::Simplex), 1);
        // Nothing asked: nothing changed.
        assert_eq!(doc_defaults(&pdfrust_scene::ViewerPreferences::default()), DocDefaults::default());
        let app = pdfrust_scene::ViewerPreferences { print_scaling: Some(pdfrust_scene::PrintScaling::AppDefault), num_copies: Some(1), ..Default::default() };
        assert_eq!(doc_defaults(&app), DocDefaults::default());
        let mut pr = Printing::new(Arc::new(|| {}));
        pr.set_options(Options { scaling: Scaling::Shrink, ..Options::default() });
        assert_eq!(pr.options().scaling, Scaling::Shrink);
    }
}
