//! The pure logic of text recognition in the reader, unit tested without the
//! OCR engine: which pages a command means, the order they are recognized
//! in (the pages in view first, then outwards from the current page), when
//! a page is left alone, the state of a running job, when the "looks
//! scanned" hint shows, and the size cap of the stored results.

use std::ops::Range;

use pdfrust_ocr::{Heuristic, LanguageChoice, OcrError, PageAnalysis};

/// Which pages a "Recognize text" command means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The current page.
    Page,
    /// The pages in view.
    Visible,
    All,
    /// These pages (0-based), typed into the page range dialog.
    Pages(Vec<usize>),
}

/// The pages of `scope` in a document of `count` pages, ascending, without
/// repeats.
pub fn scope_pages(scope: &Scope, current: usize, visible: Range<usize>, count: usize) -> Vec<usize> {
    let mut v: Vec<usize> = match scope {
        Scope::Page => vec![current],
        Scope::Visible if visible.is_empty() => vec![current],
        Scope::Visible => visible.collect(),
        Scope::All => (0..count).collect(),
        Scope::Pages(p) => p.clone(),
    };
    v.retain(|&p| p < count);
    v.sort_unstable();
    v.dedup();
    v
}

/// The pages of `pages` still to recognize: those already recognized (`done`)
/// are left out unless `again` (another language was chosen, or pages
/// with text are recognized as well).
pub fn still_to_do(pages: &[usize], done: impl Fn(usize) -> bool, again: bool) -> Vec<usize> {
    pages.iter().copied().filter(|&p| again || !done(p)).collect()
}

/// Whether a page recognized in `had` (its language tag) is recognized
/// again for `choice`: only when another installed language was chosen
/// explicitly.
pub fn language_differs(had: &str, choice: &LanguageChoice) -> bool {
    let primary = |t: &str| t.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    match choice {
        LanguageChoice::Tag(t) => primary(t) != primary(had),
        _ => false,
    }
}

/// The index (into `remaining`) of the page to recognize next: the first
/// page in view, else the one nearest to `focus` (after it before before
/// it, at equal distance). `None` when nothing remains.
pub fn next_page(remaining: &[usize], focus: usize, visible: Range<usize>) -> Option<usize> {
    if let Some(i) = remaining.iter().enumerate().filter(|(_, p)| visible.contains(p)).min_by_key(|(_, p)| **p).map(|(i, _)| i) {
        return Some(i);
    }
    remaining
        .iter()
        .enumerate()
        .min_by_key(|(_, &p)| (p.abs_diff(focus), p < focus))
        .map(|(i, _)| i)
}

/// Why a page is not recognized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// It has text of its own.
    HasText,
    /// It has a text layer written by this reader already.
    HasLayer,
}

/// Whether a page with `analysis` is left alone. The user asked for the
/// page, so it need not look like a scan (vector outlines of letters are
/// read as well); only text it has already is not read again, unless
/// `force`.
pub fn skip(analysis: &PageAnalysis, force: bool, h: &Heuristic) -> Option<Skip> {
    if force {
        None
    } else if analysis.has_ocr_layer {
        Some(Skip::HasLayer)
    } else if analysis.text_chars > h.max_text_chars {
        Some(Skip::HasText)
    } else {
        None
    }
}

/// What stops recognition altogether, for the message shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// No OCR on this system: the commands are hidden.
    Unsupported,
    /// No OCR language is installed.
    NoLanguage,
    /// The chosen language has no OCR pack.
    NotInstalled { tag: String, available: String },
    /// Anything else (the engine's message).
    Other(String),
}

impl Problem {
    pub fn of(e: &OcrError) -> Self {
        match e {
            OcrError::Unsupported => Problem::Unsupported,
            OcrError::NoLanguage => Problem::NoLanguage,
            OcrError::LanguageNotInstalled { tag, available } => Problem::NotInstalled { tag: tag.clone(), available: available.clone() },
            e => Problem::Other(e.to_string()),
        }
    }

    /// The problem ends the whole job (else only the page failed).
    pub fn is_fatal(e: &OcrError) -> bool {
        matches!(e, OcrError::Unsupported | OcrError::NoLanguage | OcrError::LanguageNotInstalled { .. } | OcrError::Engine(_))
    }
}

/// What the recognition thread reports about a job.
#[derive(Debug, Clone, PartialEq)]
pub enum JobEvent {
    /// Working on `page`; `fraction` of it is done.
    Page { page: usize, fraction: f32 },
    /// Recognized, with this many words.
    Recognized { page: usize, words: usize },
    Skipped { page: usize, why: Skip },
    /// This page failed (the job goes on).
    PageFailed { page: usize, message: String },
    /// Every page is done.
    Finished,
    Cancelled,
    /// The job stopped (see [`Problem`]).
    Failed(Problem),
}

/// Where a job is.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Running,
    /// Cancel was pressed; the page being read stops.
    Cancelling,
    Finished,
    Cancelled,
    Failed(Problem),
}

/// A recognition job as the interface shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: u64,
    pub total: usize,
    /// Pages done (recognized, skipped or failed).
    pub done: usize,
    pub recognized: usize,
    /// Recognized pages without a single word.
    pub empty: usize,
    pub skipped_text: usize,
    pub failed: Vec<(usize, String)>,
    /// The page being read and how much of it.
    pub current: Option<(usize, f32)>,
    pub phase: Phase,
}

impl Job {
    pub fn new(id: u64, total: usize) -> Self {
        Self { id, total, done: 0, recognized: 0, empty: 0, skipped_text: 0, failed: Vec::new(), current: None, phase: Phase::Running }
    }

    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Cancelling)
    }

    /// The whole job's progress, 0..1.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        let part = self.current.map_or(0.0, |(_, f)| f.clamp(0.0, 1.0));
        ((self.done as f32 + part) / self.total as f32).clamp(0.0, 1.0)
    }

    /// The user pressed Cancel.
    pub fn cancel(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Cancelling;
        }
    }

    /// Take an event of the thread. Returns whether a page's text became
    /// available (search and selection are updated then). Events after the
    /// job ended change nothing.
    pub fn on(&mut self, ev: &JobEvent) -> Option<usize> {
        if !self.is_active() {
            return None;
        }
        let page_done = |job: &mut Job| {
            job.done = (job.done + 1).min(job.total);
            job.current = None;
        };
        match ev {
            JobEvent::Page { page, fraction } => self.current = Some((*page, *fraction)),
            JobEvent::Recognized { page, words } => {
                page_done(self);
                self.recognized += 1;
                if *words == 0 {
                    self.empty += 1;
                }
                return Some(*page);
            }
            JobEvent::Skipped { why, .. } => {
                page_done(self);
                if *why == Skip::HasText || *why == Skip::HasLayer {
                    self.skipped_text += 1;
                }
            }
            JobEvent::PageFailed { page, message } => {
                page_done(self);
                self.failed.push((*page, message.clone()));
            }
            JobEvent::Finished => {
                self.current = None;
                self.phase = Phase::Finished;
            }
            JobEvent::Cancelled => {
                self.current = None;
                self.phase = Phase::Cancelled;
            }
            JobEvent::Failed(p) => {
                self.current = None;
                self.phase = Phase::Failed(p.clone());
            }
        }
        None
    }
}

/// Pages analysed for the "looks scanned" hint.
pub const HINT_PAGES: usize = 4;

/// The pages analysed for the hint: the first of those in view (the first
/// pages when the view is not known yet).
pub fn hint_pages(visible: Range<usize>, count: usize) -> Vec<usize> {
    let start = if visible.is_empty() { 0 } else { visible.start };
    (start..count).take(HINT_PAGES).collect()
}

/// Whether the analysed pages make the document look scanned: one of them
/// needs OCR and no page has a text layer of ours.
pub fn looks_scanned(analyses: &[PageAnalysis], has_layer: bool, h: &Heuristic) -> bool {
    !has_layer && analyses.iter().any(|a| a.needs_ocr(h))
}

/// Whether the hint is offered: the user did not turn it off, this
/// document did not have it dismissed, nothing of it is recognized yet and
/// no job runs; never in the automation modes.
pub fn hint_shows(suggest: bool, dismissed: bool, scanned: bool, recognized: usize, running: bool, automated: bool) -> bool {
    suggest && !dismissed && scanned && recognized == 0 && !running && !automated
}

/// A stored result file: its name, size and when it was last used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub name: String,
    pub size: u64,
    /// Last use (seconds; any monotonic measure).
    pub used: u64,
}

/// The files to delete so that the rest fits into `cap` bytes: the least
/// recently used first; `keep` (the one just written) stays.
pub fn evict(mut files: Vec<Stored>, cap: u64, keep: Option<&str>) -> Vec<String> {
    let mut total: u64 = files.iter().map(|f| f.size).sum();
    files.sort_by(|a, b| a.used.cmp(&b.used).then_with(|| a.name.cmp(&b.name)));
    let mut out = Vec::new();
    for f in files {
        if total <= cap {
            break;
        }
        if Some(f.name.as_str()) == keep {
            continue;
        }
        total -= f.size;
        out.push(f.name);
    }
    out
}

/// Whether recognized text may be stored on disk: settings are kept in
/// this run (not an automation mode) and history is on.
pub fn may_store(settings_persist: bool, history_off: bool) -> bool {
    settings_persist && !history_off
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(text_chars: usize, image_coverage: f32, has_ocr_layer: bool) -> PageAnalysis {
        PageAnalysis { text_chars, image_coverage, has_ocr_layer }
    }

    #[test]
    fn scopes_name_pages_of_the_document() {
        assert_eq!(scope_pages(&Scope::Page, 4, 3..6, 10), vec![4]);
        assert_eq!(scope_pages(&Scope::Visible, 4, 3..6, 10), vec![3, 4, 5]);
        assert_eq!(scope_pages(&Scope::Visible, 4, 0..0, 10), vec![4]);
        assert_eq!(scope_pages(&Scope::All, 0, 0..1, 3), vec![0, 1, 2]);
        assert_eq!(scope_pages(&Scope::Pages(vec![7, 2, 2, 30]), 0, 0..1, 10), vec![2, 7]);
        assert!(scope_pages(&Scope::Page, 4, 0..0, 0).is_empty());
    }

    #[test]
    fn recognized_pages_are_not_read_again_unless_asked() {
        let done = |p: usize| p % 2 == 0;
        assert_eq!(still_to_do(&[0, 1, 2, 3], done, false), vec![1, 3]);
        assert_eq!(still_to_do(&[0, 1, 2, 3], done, true), vec![0, 1, 2, 3]);
        assert!(language_differs("hr-HR", &LanguageChoice::Tag("en-US".into())));
        assert!(!language_differs("hr-HR", &LanguageChoice::Tag("hr".into())));
        assert!(!language_differs("hr-HR", &LanguageChoice::Auto));
        assert!(!language_differs("hr-HR", &LanguageChoice::UserProfile));
    }

    #[test]
    fn pages_in_view_first_then_outwards_from_the_current_one() {
        let mut remaining: Vec<usize> = (0..10).collect();
        let mut order = Vec::new();
        while let Some(i) = next_page(&remaining, 5, 5..7) {
            order.push(remaining.remove(i));
        }
        assert_eq!(order, vec![5, 6, 4, 7, 3, 8, 2, 9, 1, 0]);
        // The view moved meanwhile: the new view first.
        let remaining = vec![0, 1, 2, 8, 9];
        assert_eq!(next_page(&remaining, 9, 8..10).map(|i| remaining[i]), Some(8));
        assert_eq!(next_page(&remaining, 1, 0..0).map(|i| remaining[i]), Some(1));
        assert_eq!(next_page(&[], 1, 0..3), None);
    }

    #[test]
    fn pages_with_text_are_left_alone_unless_forced() {
        let h = Heuristic::default();
        assert_eq!(skip(&a(0, 0.9, false), false, &h), None);
        // Not an image: still read when asked for (outlined letters).
        assert_eq!(skip(&a(0, 0.0, false), false, &h), None);
        assert_eq!(skip(&a(5000, 0.9, false), false, &h), Some(Skip::HasText));
        assert_eq!(skip(&a(0, 0.9, true), false, &h), Some(Skip::HasLayer));
        assert_eq!(skip(&a(5000, 0.9, true), true, &h), None);
    }

    #[test]
    fn a_job_counts_pages_and_ends_once() {
        let mut j = Job::new(1, 3);
        assert!(j.is_active() && j.fraction() == 0.0);
        assert_eq!(j.on(&JobEvent::Page { page: 4, fraction: 0.5 }), None);
        assert!((j.fraction() - 0.5 / 3.0).abs() < 1e-6);
        assert_eq!(j.on(&JobEvent::Recognized { page: 4, words: 12 }), Some(4));
        assert_eq!((j.done, j.recognized, j.current), (1, 1, None));
        j.on(&JobEvent::Skipped { page: 5, why: Skip::HasText });
        j.on(&JobEvent::PageFailed { page: 6, message: "x".into() });
        assert_eq!((j.done, j.skipped_text, j.failed.len()), (3, 1, 1));
        assert!((j.fraction() - 1.0).abs() < 1e-6);
        j.on(&JobEvent::Finished);
        assert_eq!(j.phase, Phase::Finished);
        // After the end nothing changes.
        assert_eq!(j.on(&JobEvent::Recognized { page: 7, words: 1 }), None);
        assert_eq!(j.recognized, 1);

        let mut j = Job::new(2, 10);
        j.cancel();
        assert_eq!(j.phase, Phase::Cancelling);
        assert!(j.is_active());
        j.on(&JobEvent::Cancelled);
        assert_eq!(j.phase, Phase::Cancelled);
        j.cancel();
        assert_eq!(j.phase, Phase::Cancelled);

        let mut j = Job::new(3, 1);
        j.on(&JobEvent::Failed(Problem::NoLanguage));
        assert_eq!(j.phase, Phase::Failed(Problem::NoLanguage));
        assert!(!j.is_active());
        assert_eq!(Job::new(4, 0).fraction(), 1.0);
    }

    #[test]
    fn engine_errors_become_problems() {
        assert_eq!(Problem::of(&OcrError::Unsupported), Problem::Unsupported);
        let e = OcrError::LanguageNotInstalled { tag: "de".into(), available: "en-US".into() };
        assert_eq!(Problem::of(&e), Problem::NotInstalled { tag: "de".into(), available: "en-US".into() });
        assert!(Problem::is_fatal(&e) && Problem::is_fatal(&OcrError::NoLanguage));
        assert!(!Problem::is_fatal(&OcrError::Page { page: 1, reason: "x".into() }));
        assert!(matches!(Problem::of(&OcrError::Pdf("y".into())), Problem::Other(_)));
    }

    #[test]
    fn the_hint_is_offered_for_scans_only_and_can_be_turned_off() {
        let h = Heuristic::default();
        let scan = a(0, 0.95, false);
        let text = a(3000, 0.0, false);
        assert!(looks_scanned(&[text.clone(), scan.clone()], false, &h));
        assert!(!looks_scanned(&[text.clone()], false, &h));
        assert!(!looks_scanned(&[scan.clone()], true, &h), "a text layer of ours: done before");
        assert!(!looks_scanned(&[], false, &h));
        assert_eq!(hint_pages(0..0, 10), vec![0, 1, 2, 3]);
        assert_eq!(hint_pages(8..10, 10), vec![8, 9]);
        assert!(hint_shows(true, false, true, 0, false, false));
        assert!(!hint_shows(false, false, true, 0, false, false), "don't suggest again");
        assert!(!hint_shows(true, true, true, 0, false, false), "dismissed");
        assert!(!hint_shows(true, false, true, 3, false, false), "recognized already");
        assert!(!hint_shows(true, false, true, 0, true, false), "running");
        assert!(!hint_shows(true, false, true, 0, false, true), "automation");
    }

    #[test]
    fn stored_results_are_evicted_least_recently_used_first() {
        let f = |name: &str, size: u64, used: u64| Stored { name: name.into(), size, used };
        let files = vec![f("a", 40, 3), f("b", 40, 1), f("c", 40, 2), f("new", 40, 0)];
        assert_eq!(evict(files.clone(), 200, None), Vec::<String>::new());
        assert_eq!(evict(files.clone(), 100, Some("new")), vec!["b".to_string(), "c".to_string()]);
        assert_eq!(evict(files, 0, Some("new")), vec!["b", "c", "a"]);
        assert!(may_store(true, false));
        assert!(!may_store(true, true) && !may_store(false, false));
    }
}
