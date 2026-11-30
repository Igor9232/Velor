//! Preflight in the print-production panel: the document (or a file just
//! written by a fixup) checked against a profile on a thread of its own,
//! with progress and cancel; the findings grouped by severity and check.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pdfrust_scene::Document;
use pdfrust_scene::prepress::{Check, PreflightProfile, PreflightReport, Severity};

use super::T;
use crate::l10n::Text;
use super::worker::Wake;

/// What is checked.
pub enum Subject {
    /// The shown document.
    Shown(Arc<Document>),
    /// A file (the result of a fixup), opened on the thread.
    File { path: PathBuf, password: Option<String> },
}

/// A preflight run.
pub struct PreflightJob {
    pub doc_gen: u64,
    /// The file checked, when not the shown document.
    pub file: Option<PathBuf>,
    pub report: Arc<Mutex<Option<PreflightReport>>>,
    pub error: Arc<Mutex<Option<String>>>,
    pub finished: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl PreflightJob {
    pub fn start(doc_gen: u64, subject: Subject, profile: PreflightProfile, wake: Wake) -> Self {
        let report: Arc<Mutex<Option<PreflightReport>>> = Arc::new(Mutex::new(None));
        let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let file = match &subject {
            Subject::File { path, .. } => Some(path.clone()),
            Subject::Shown(_) => None,
        };
        let (r, e, f, c) = (report.clone(), error.clone(), finished.clone(), cancel.clone());
        let spawned = std::thread::Builder::new().name("pdfrust-preflight".into()).spawn(move || {
            let run = || -> Result<(), String> {
                let doc = match subject {
                    Subject::Shown(d) => d,
                    Subject::File { path, password } => {
                        Document::open_with_password(&path, password.as_deref().unwrap_or("")).map_err(|e| e.to_string())?
                    }
                };
                let progress = |p: &PreflightReport| {
                    if let Ok(mut g) = r.lock() {
                        *g = Some(p.clone());
                    }
                    wake();
                };
                let done = doc.preflight(&profile, &progress, &|| c.load(Ordering::Relaxed));
                if let Ok(mut g) = r.lock() {
                    *g = Some(done);
                }
                Ok(())
            };
            match catch_unwind(AssertUnwindSafe(run)) {
                Ok(Ok(())) => {}
                Ok(Err(why)) => *e.lock().unwrap() = Some(why),
                Err(_) => *e.lock().unwrap() = Some("preflight stopped unexpectedly".into()),
            }
            f.store(true, Ordering::Release);
            wake();
        });
        if spawned.is_err() {
            *error.lock().unwrap() = Some("no thread for preflight".into());
            finished.store(true, Ordering::Release);
        }
        Self { doc_gen, file, report, error, finished, cancel }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Pages checked so far (changes with progress), plus one once finished.
    pub fn progress(&self) -> usize {
        let done = self.report.lock().ok().and_then(|g| g.as_ref().map(|r| r.pages_checked)).unwrap_or(0);
        done + usize::from(self.is_finished())
    }

    pub fn snapshot(&self) -> Option<PreflightReport> {
        self.report.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for PreflightJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The findings of one check at one severity (indices into the report).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub severity: Severity,
    pub check: Check,
    pub findings: Vec<usize>,
}

/// Findings grouped: errors first, then warnings, then notes; within a
/// severity by check in the order the checks are first found.
pub fn groups(r: &PreflightReport) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for sev in [Severity::Error, Severity::Warning, Severity::Info] {
        for (i, f) in r.findings.iter().enumerate().filter(|(_, f)| f.severity == sev) {
            match out.iter_mut().find(|g| g.severity == sev && g.check == f.check) {
                Some(g) => g.findings.push(i),
                None => out.push(Group { severity: sev, check: f.check, findings: vec![i] }),
            }
        }
    }
    out
}

pub fn severity_text(s: Severity) -> &'static str {
    match s {
        Severity::Error => T::SevError.get(),
        Severity::Warning => T::SevWarning.get(),
        Severity::Info => T::SevInfo.get(),
    }
}

pub fn check_text(c: Check) -> &'static str {
    match c {
        Check::ImageResolution => T::CImageResolution.get(),
        Check::ColorSpace => T::CColorSpace.get(),
        Check::IccBased => T::CIccBased.get(),
        Check::SpotCount => T::CSpotCount.get(),
        Check::SpotNames => T::CSpotNames.get(),
        Check::TotalInk => T::CTotalInk.get(),
        Check::WhiteOverprint => T::CWhiteOverprint.get(),
        Check::BlackTextOverprint => T::CBlackTextOverprint.get(),
        Check::RichBlackText => T::CRichBlackText.get(),
        Check::Hairline => T::CHairline.get(),
        Check::FontNotEmbedded => T::CFontNotEmbedded.get(),
        Check::Type3Font => T::CType3Font.get(),
        Check::Transparency => T::CTransparency.get(),
        Check::TrimBox => T::CTrimBox.get(),
        Check::Bleed => T::CBleed.get(),
        Check::TrimOutsideMedia => T::CTrimOutsideMedia.get(),
        Check::OutputIntent => T::COutputIntent.get(),
        Check::Annotations => T::CAnnotations.get(),
        Check::FormFields => T::CFormFields.get(),
        Check::JavaScript => T::CJavaScript.get(),
        Check::EmbeddedFiles => T::CEmbeddedFiles.get(),
        Check::Layers => T::CLayers.get(),
        Check::PageSize => T::CPageSize.get(),
    }
}

/// The profiles offered: the built-in ones, then those loaded from files.
pub fn profiles(loaded: &[PreflightProfile]) -> Vec<PreflightProfile> {
    let mut v = PreflightProfile::builtin();
    v.extend(loaded.iter().cloned());
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::prepress::Finding;

    fn f(check: Check, severity: Severity, page: Option<usize>) -> Finding {
        Finding { check, severity, message: "m".into(), page, bbox: None, object: None }
    }

    #[test]
    fn findings_are_grouped_by_severity_then_check() {
        let r = PreflightReport {
            findings: vec![
                f(Check::FontNotEmbedded, Severity::Warning, None),
                f(Check::ImageResolution, Severity::Error, Some(0)),
                f(Check::FontNotEmbedded, Severity::Warning, None),
                f(Check::ImageResolution, Severity::Error, Some(2)),
                f(Check::Bleed, Severity::Error, Some(1)),
                f(Check::Layers, Severity::Info, None),
            ],
            ..Default::default()
        };
        let g = groups(&r);
        let shape: Vec<(Severity, Check, usize)> = g.iter().map(|g| (g.severity, g.check, g.findings.len())).collect();
        assert_eq!(
            shape,
            vec![
                (Severity::Error, Check::ImageResolution, 2),
                (Severity::Error, Check::Bleed, 1),
                (Severity::Warning, Check::FontNotEmbedded, 2),
                (Severity::Info, Check::Layers, 1),
            ]
        );
        assert_eq!(g[0].findings, vec![1, 3]);
        // Every check has a name in both languages (the table test checks
        // the texts themselves).
        assert_eq!(check_text(Check::Bleed), "Bleed");
    }

    /// A real run on a small document: progress ends, a profile from text
    /// round-trips, and a file can be checked.
    #[test]
    fn runs_on_a_document_and_a_file() {
        let bytes = crate::print::raster::one_page_pdf_with("0 1 0 rg 10 10 50 50 re f", 100, 100, "");
        let doc = Document::from_bytes(Arc::new(bytes.clone())).unwrap();
        let p = PreflightProfile::from_text(&PreflightProfile::pdfx_1a().to_text()).unwrap();
        let job = PreflightJob::start(1, Subject::Shown(doc), p.clone(), Arc::new(|| {}));
        let t = std::time::Instant::now();
        while !job.is_finished() {
            assert!(t.elapsed().as_secs() < 60);
            std::thread::yield_now();
        }
        let r = job.snapshot().expect("a report");
        assert_eq!(r.pages_checked, 1);
        assert!(r.findings.iter().any(|f| f.check == Check::ColorSpace), "RGB in a PDF/X-1a check: {:?}", r.findings);
        assert!(!groups(&r).is_empty());
        let dir = std::env::temp_dir().join(format!("pdfrust-preflight-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.pdf");
        std::fs::write(&path, &bytes).unwrap();
        let job = PreflightJob::start(1, Subject::File { path: path.clone(), password: None }, p, Arc::new(|| {}));
        while !job.is_finished() {
            assert!(t.elapsed().as_secs() < 60);
            std::thread::yield_now();
        }
        assert!(job.error.lock().unwrap().is_none());
        assert_eq!(job.snapshot().unwrap().pages_checked, 1);
        assert_eq!(job.file.as_deref(), Some(path.as_path()));
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
