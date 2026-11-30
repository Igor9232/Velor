//! Background work of the print-production tools: output preview renders
//! (and turning their plates into an image) on one thread, document
//! information on another. Started when first needed.
//!
//! Every job the preview thread takes ends in exactly one [`Done`] (ready,
//! cancelled or failed), so the panel never waits for a result that will
//! not come; a panic inside a render is caught and reported as a failure,
//! and if the thread itself is gone the owner sees [`SepWorker::is_dead`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use pdfrust_scene::Document;
use pdfrust_scene::prepress::{OutputProfile, OutputSettings, PrintInfo, ProofOptions, SepCache, SepRequest, Separations, SoftProof};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A soft proof: the output profile and how it is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct ProofLook {
    pub profile: OutputProfile,
    pub options: ProofOptions,
}

/// How the plates are shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub shown: Vec<bool>,
    pub gray: bool,
    pub tac_limit: Option<f32>,
    /// Simulate printing with this profile (`None`: the plates mixed by
    /// their ink colours).
    pub proof: Option<ProofLook>,
}

impl Look {
    /// The conversion the separations are rendered with (a change needs a
    /// new render, not only a new compose).
    pub fn output(&self) -> OutputSettings {
        self.proof.as_ref().map(|p| p.options.output_settings(&p.profile)).unwrap_or_default()
    }

    /// Shown as a proof (one plate alone in black is not a proof).
    fn proofs(&self) -> bool {
        self.proof.is_some() && !(self.gray && self.shown.iter().filter(|s| **s).count() == 1)
    }
}

/// The soft proof of `look`, made once per profile and options.
fn proof_for(cache: &mut Option<(ProofLook, Arc<SoftProof>)>, look: &ProofLook) -> Result<Arc<SoftProof>, String> {
    if let Some((l, p)) = cache.as_ref().filter(|(l, _)| l == look) {
        let _ = l;
        return Ok(p.clone());
    }
    let p = Arc::new(SoftProof::new(&look.profile, look.options)?);
    *cache = Some((look.clone(), p.clone()));
    Ok(p)
}

/// The preview image of `s` as `look` shows it, and which plates the
/// proof's profile cannot reproduce (spots; empty without a proof).
fn compose(s: &Separations, look: &Look, proof: Option<&SoftProof>) -> (Vec<u8>, Vec<bool>) {
    match proof.filter(|_| look.proofs()) {
        Some(p) => {
            let mut rgba = p.render_rgba(s, &look.shown);
            if let Some(l) = look.tac_limit {
                mark_tac(s, &mut rgba, l);
            }
            let oog = s.plates.iter().map(|pl| pl.process.is_none() && p.spot_out_of_gamut(pl)).collect();
            (rgba, oog)
        }
        None => (s.render_rgba(&look.shown, look.gray, look.tac_limit), Vec::new()),
    }
}

/// Pixels whose ink coverage exceeds `limit` percent, striped as the plain
/// preview marks them (`Separations::render_rgba`).
pub fn mark_tac(s: &Separations, rgba: &mut [u8], limit: f32) {
    let n = s.width as usize * s.height as usize;
    let l = (limit / 100.0 * 255.0).round() as u32;
    for i in 0..n.min(rgba.len() / 4) {
        let sum: u32 = s.planes.iter().map(|p| p.get(i).copied().unwrap_or(0) as u32).sum();
        if sum > l {
            let (x, y) = (i % s.width as usize, i / s.width as usize);
            let px = &mut rgba[i * 4..i * 4 + 4];
            let c = if (x + y) / 4 % 2 == 0 { [255, 0, 255, 255] } else { [px[0] / 4 + 190, px[1] / 4, px[2] / 4 + 190, 255] };
            px.copy_from_slice(&c);
        }
    }
}

enum Job {
    /// Render, then compose with `look`.
    Render { doc_gen: u64, doc: Arc<Document>, req: SepRequest, id: u64, look: Look },
    /// Compose an existing render with another look.
    Compose { seps: Arc<Separations>, id: u64, look: Look },
}

impl Job {
    fn id(&self) -> u64 {
        match self {
            Job::Render { id, .. } | Job::Compose { id, .. } => *id,
        }
    }

    fn look(&self) -> Look {
        match self {
            Job::Render { look, .. } | Job::Compose { look, .. } => look.clone(),
        }
    }
}

/// How a job ended.
pub enum Outcome {
    /// `oog`: per plate, a spot colour the proof's profile cannot
    /// reproduce (empty without a proof).
    Ready { seps: Arc<Separations>, rgba: Vec<u8>, oog: Vec<bool> },
    /// Superseded by a newer job, or stopped.
    Cancelled,
    /// The render failed (an error of the document, or a panic).
    Failed(String),
}

pub struct Done {
    pub id: u64,
    pub look: Look,
    pub outcome: Outcome,
}

pub struct SepWorker {
    tx: Sender<Job>,
    rx: Receiver<Done>,
    /// Render id the thread should still finish (newer requests cancel older
    /// ones that have not finished).
    wanted: Arc<AtomicU64>,
    dead: std::cell::Cell<bool>,
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

impl SepWorker {
    pub fn start(wake: Wake) -> Option<Self> {
        let (tx, jobs) = channel::<Job>();
        let (done_tx, rx) = channel::<Done>();
        let wanted = Arc::new(AtomicU64::new(0));
        let w = wanted.clone();
        std::thread::Builder::new()
            .name("pdfrust-prepress".into())
            .spawn(move || {
                let mut cache: Option<(u64, SepCache)> = None;
                let mut proofs: Option<(ProofLook, Arc<SoftProof>)> = None;
                let send = |d: Done| {
                    let ok = done_tx.send(d).is_ok();
                    wake();
                    ok
                };
                while let Ok(mut job) = jobs.recv() {
                    // Only the newest job of a burst matters; the others end
                    // as cancelled.
                    while let Ok(next) = jobs.try_recv() {
                        let old = std::mem::replace(&mut job, next);
                        if !send(Done { id: old.id(), look: old.look(), outcome: Outcome::Cancelled }) {
                            return;
                        }
                    }
                    let (id, look) = (job.id(), job.look());
                    let outcome = match job {
                        Job::Render { doc_gen, doc, req, id, look } => {
                            if w.load(Ordering::Acquire) != id {
                                Outcome::Cancelled
                            } else {
                                if cache.as_ref().is_none_or(|c| c.0 != doc_gen) {
                                    cache = Some((doc_gen, SepCache::new()));
                                }
                                let c = &mut cache.as_mut().unwrap().1;
                                let cancel = || w.load(Ordering::Acquire) != id;
                                let t = std::time::Instant::now();
                                let r = catch_unwind(AssertUnwindSafe(|| {
                                    // The proof's conversion before the render
                                    // (or the plain one back).
                                    let proof = match &look.proof {
                                        Some(pl) => Some(proof_for(&mut proofs, pl).map_err(pdfrust_core::SourceError::Invalid)?),
                                        None => None,
                                    };
                                    match &proof {
                                        Some(p) => p.configure(c),
                                        None => c.set_output(OutputSettings::default()),
                                    }
                                    doc.separations(&req, c, &cancel).map(|s| {
                                        if s.notes.cancelled {
                                            return None;
                                        }
                                        let (rgba, oog) = compose(&s, &look, proof.as_deref());
                                        Some((s, rgba, oog))
                                    })
                                }));
                                match r {
                                    Ok(Ok(Some((s, rgba, oog)))) => {
                                        log::info!(
                                            "output preview: page {} {}x{} in {:.0} ms",
                                            req.page + 1,
                                            s.width,
                                            s.height,
                                            t.elapsed().as_secs_f64() * 1000.0
                                        );
                                        Outcome::Ready { seps: Arc::new(s), rgba, oog }
                                    }
                                    Ok(Ok(None)) => Outcome::Cancelled,
                                    Ok(Err(e)) => {
                                        log::warn!("output preview failed: {e}");
                                        Outcome::Failed(e.to_string())
                                    }
                                    Err(p) => {
                                        // The cache may be half-updated.
                                        cache = None;
                                        let m = panic_text(&*p);
                                        log::error!("output preview panicked: {m}");
                                        Outcome::Failed(m)
                                    }
                                }
                            }
                        }
                        Job::Compose { seps, look, .. } => {
                            let r = catch_unwind(AssertUnwindSafe(|| {
                                let proof = match &look.proof {
                                    Some(pl) => Some(proof_for(&mut proofs, pl)?),
                                    None => None,
                                };
                                Ok::<_, String>(compose(&seps, &look, proof.as_deref()))
                            }));
                            match r {
                                Ok(Ok((rgba, oog))) => Outcome::Ready { seps, rgba, oog },
                                Ok(Err(e)) => Outcome::Failed(e),
                                Err(p) => Outcome::Failed(panic_text(&*p)),
                            }
                        }
                    };
                    if !send(Done { id, look, outcome }) {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { tx, rx, wanted, dead: std::cell::Cell::new(false) })
    }

    pub fn render(&self, doc_gen: u64, doc: Arc<Document>, req: SepRequest, id: u64, look: Look) {
        self.wanted.store(id, Ordering::Release);
        if self.tx.send(Job::Render { doc_gen, doc, req, id, look }).is_err() {
            self.dead.set(true);
        }
    }

    pub fn compose(&self, seps: Arc<Separations>, id: u64, look: Look) {
        if self.tx.send(Job::Compose { seps, id, look }).is_err() {
            self.dead.set(true);
        }
    }

    /// Stop any render in progress.
    pub fn cancel(&self) {
        self.wanted.store(u64::MAX, Ordering::Release);
    }

    /// Everything that ended since the last call, oldest first.
    pub fn poll(&self) -> Vec<Done> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(d) => out.push(d),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.dead.set(true);
                    break;
                }
            }
        }
        out
    }

    /// The thread is gone: nothing sent to it will end.
    pub fn is_dead(&self) -> bool {
        self.dead.get()
    }
}

/// Document information gathered on its own thread.
pub struct InfoJob {
    pub doc_gen: u64,
    pub state: Arc<Mutex<Option<PrintInfo>>>,
    pub finished: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl InfoJob {
    pub fn start(doc_gen: u64, doc: Arc<Document>, wake: Wake) -> Self {
        let state: Arc<Mutex<Option<PrintInfo>>> = Arc::new(Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (s, f, c) = (state.clone(), finished.clone(), cancel.clone());
        let spawned = std::thread::Builder::new().name("pdfrust-print-info".into()).spawn(move || {
            let progress = |p: &PrintInfo| {
                if let Ok(mut g) = s.lock() {
                    *g = Some(p.clone());
                }
                wake();
            };
            // A panic still ends the job (with what was gathered so far).
            let r = catch_unwind(AssertUnwindSafe(|| doc.print_info(&progress, &|| c.load(Ordering::Relaxed))));
            match r {
                Ok(info) => {
                    if let Ok(mut g) = s.lock() {
                        *g = Some(info);
                    }
                }
                Err(p) => log::error!("print info panicked: {}", panic_text(&*p)),
            }
            if let Ok(mut g) = s.lock() {
                g.get_or_insert_with(PrintInfo::default);
            }
            f.store(true, Ordering::Release);
            wake();
        });
        if spawned.is_err() {
            *state.lock().unwrap() = Some(PrintInfo::default());
            finished.store(true, Ordering::Release);
        }
        Self { doc_gen, state, finished, cancel }
    }

    /// Pages read so far, plus one once finished (changes with progress).
    pub fn progress(&self) -> usize {
        let done = self.state.lock().ok().and_then(|g| g.as_ref().map(|s| s.pages_done)).unwrap_or(0);
        done + usize::from(self.finished.load(Ordering::Acquire))
    }
}

impl Drop for InfoJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Rect;

    fn test_doc() -> Arc<Document> {
        // Any small PDF: one empty page.
        let pdf = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 50 50] >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n";
        Document::from_bytes(Arc::new(pdf.to_vec())).expect("opens")
    }

    thread_local! {
        /// Results a `wait` polled for another job (one `poll` can bring
        /// several, e.g. a cancelled job and its successor).
        static PENDING: std::cell::RefCell<Vec<Done>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn wait(w: &SepWorker, id: u64) -> Done {
        let t = std::time::Instant::now();
        loop {
            let found = PENDING.with(|p| {
                let mut p = p.borrow_mut();
                p.extend(w.poll());
                p.iter().position(|d| d.id == id).map(|i| p.remove(i))
            });
            if let Some(d) = found {
                return d;
            }
            assert!(t.elapsed().as_secs() < 30, "no result for job {id}");
            std::thread::yield_now();
        }
    }

    /// Superseded and failing renders end too (the panel must not wait for
    /// them forever), and the thread keeps working afterwards.
    #[test]
    fn every_job_ends() {
        let w = SepWorker::start(Arc::new(|| {})).unwrap();
        let doc = test_doc();
        let look = Look { shown: vec![], gray: false, tac_limit: None, proof: None };
        // An empty region is an error of the request.
        let bad = SepRequest { page: 0, region: Rect::new(10.0, 10.0, 10.0, 10.0), scale: 1.0, max_pixels: 1 << 16 };
        w.render(1, doc.clone(), bad, 1, look.clone());
        assert!(matches!(wait(&w, 1).outcome, Outcome::Failed(_)));
        // A page that does not exist.
        let missing = SepRequest { page: 7, region: Rect::new(0.0, 0.0, 10.0, 10.0), scale: 1.0, max_pixels: 1 << 16 };
        w.render(1, doc.clone(), missing, 2, look.clone());
        assert!(matches!(wait(&w, 2).outcome, Outcome::Failed(_) | Outcome::Cancelled));
        // Two quickly: the older one is cancelled or done, the newer done.
        let ok = SepRequest { page: 0, region: Rect::new(0.0, 0.0, 50.0, 50.0), scale: 1.0, max_pixels: 1 << 16 };
        w.render(1, doc.clone(), ok, 3, look.clone());
        w.render(1, doc.clone(), ok, 4, look.clone());
        assert!(matches!(wait(&w, 3).outcome, Outcome::Cancelled | Outcome::Ready { .. }));
        assert!(matches!(wait(&w, 4).outcome, Outcome::Ready { .. }));
        assert!(!w.is_dead());
    }

    /// A proof renders the same size as the plain preview, marks the ink
    /// limit like it, and going back to no proof renders plainly again
    /// (Windows' RSWOP profile; skipped where it is missing).
    #[test]
    fn soft_proof_renders_and_switches_back() {
        let Ok(profile) = OutputProfile::from_file(r"C:\Windows\System32\spool\drivers\color\RSWOP.icm") else { return };
        let pdf = crate::print::raster::one_page_pdf_with("1 1 1 1 k 0 0 25 50 re f 0 1 0 rg 25 0 25 50 re f", 50, 50, "");
        let doc = Document::from_bytes(Arc::new(pdf)).unwrap();
        let w = SepWorker::start(Arc::new(|| {})).unwrap();
        let req = SepRequest { page: 0, region: pdfrust_core::kurbo::Rect::new(0.0, 0.0, 50.0, 50.0), scale: 1.0, max_pixels: 1 << 16 };
        let options = ProofOptions { gamut_warning: Some([0, 255, 0]), ..Default::default() };
        let look = Look { shown: vec![], gray: false, tac_limit: Some(300.0), proof: Some(ProofLook { profile, options }) };
        assert_ne!(look.output(), OutputSettings::default());
        w.render(1, doc.clone(), req, 1, look.clone());
        let Outcome::Ready { seps, rgba, oog } = wait(&w, 1).outcome else { panic!("not ready") };
        assert_eq!(rgba.len(), seps.width as usize * seps.height as usize * 4);
        assert_eq!(oog.len(), seps.plates.len());
        let px = |rgba: &[u8], x: f64| {
            let (i, j) = seps.pixel_at(pdfrust_core::kurbo::Point::new(x, 25.0)).unwrap();
            let k = (j * seps.width + i) as usize * 4;
            [rgba[k], rgba[k + 1], rgba[k + 2]]
        };
        // 400 % ink is above the limit: striped (magenta or its tint).
        let tac = px(&rgba, 5.0);
        assert!(tac[1] < 80 && tac[0] > 180, "{tac:?}");
        // Saturated green is out of the press gamut: marked green.
        assert_eq!(px(&rgba, 40.0), [0, 255, 0]);
        let plain = Look { proof: None, tac_limit: None, ..look };
        w.render(1, doc, req, 2, plain);
        let Outcome::Ready { rgba, oog, .. } = wait(&w, 2).outcome else { panic!("not ready") };
        assert!(oog.is_empty());
        assert_ne!(px(&rgba, 40.0), [0, 255, 0]);
    }
}
