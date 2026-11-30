//! The live preview of the print dialog: one sheet side of the job as it
//! will be printed (imposition, scaling, rotation, grayscale), rendered by
//! the same pipeline into a small simulated sheet (`MemoryTarget`) on a
//! thread of its own, with the print renderer (`raster::with_cached`).
//! Without a GPU handed over yet ([`super::Printing::set_gpu`]) the sheet
//! shows where the pages go, with their numbers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use pdfrust_core::kurbo::Rect;
use pdfrust_core::PageSource;
use pdfrust_render::Gpu;

use super::device::MemoryTarget;
use super::job::{self, JobSpec};
use super::layout::{Options, Paper};
use super::raster;

/// Longer side of the preview sheet, pixels.
const SIDE_PX: f64 = 440.0;

/// Whose paper the preview shows.
#[derive(Debug, Clone, PartialEq)]
pub enum PaperOf {
    Printer(String),
    Default,
    A4,
}

/// A finished preview.
pub struct Output {
    gen: u64,
    pub sides: usize,
    pub sheet: usize,
    pub size: (u32, u32),
    pub rgba: Option<Vec<u8>>,
    /// Where pages go: their rectangles as fractions of the sheet, and
    /// their 1-based numbers.
    pub cells: Vec<(Rect, usize)>,
    pub paper_of: PaperOf,
}

struct Request {
    gen: u64,
    spec: JobSpec,
    sheet: usize,
    gpu: Option<Gpu>,
    paper: Option<(Paper, String)>,
}

struct Shared {
    req: Mutex<Option<Request>>,
    out: Mutex<Option<Output>>,
    gen: AtomicU64,
    /// A newer request came: the render in progress stops.
    stale: AtomicBool,
    running: AtomicBool,
    wake: Arc<dyn Fn() + Send + Sync>,
}

type Key = (u64, Options, usize, Option<(usize, [i64; 4])>, bool);

pub struct Preview {
    shared: Arc<Shared>,
    key: Option<Key>,
    pub texture: Option<egui::TextureHandle>,
    pub shown: Option<Output>,
    /// The sheet side asked for (0-based).
    pub sheet: usize,
    /// The GPU device was made again: the texture belongs to the old
    /// renderer and is uploaded again from [`Self::shown`].
    stale_texture: bool,
}

impl Preview {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared {
            req: Mutex::new(None),
            out: Mutex::new(None),
            gen: AtomicU64::new(0),
            stale: AtomicBool::new(false),
            running: AtomicBool::new(false),
            wake,
        });
        Preview { shared, key: None, texture: None, shown: None, sheet: 0, stale_texture: false }
    }

    /// Whether a preview is being made.
    pub fn working(&self) -> bool {
        self.shared.running.load(Ordering::Relaxed) || self.shared.req.lock().map(|r| r.is_some()).unwrap_or(false)
    }

    /// Stop what is being made and forget the request (dialog closed).
    pub fn stop(&mut self) {
        self.shared.stale.store(true, Ordering::Relaxed);
        if let Ok(mut r) = self.shared.req.lock() {
            *r = None;
        }
        self.key = None;
        self.texture = None;
        self.shown = None;
    }

    /// Ask for the preview of `spec`'s sheet [`Self::sheet`] (nothing
    /// happens while it is what was asked last).
    pub fn request(&mut self, spec: &JobSpec, gpu: Option<&Gpu>, paper: Option<(Paper, String)>) {
        let view = spec.view.map(|(p, r)| (p, [r.x0, r.y0, r.x1, r.y1].map(|v| (v * 16.0) as i64)));
        let key = (spec.doc.id(), spec.options, self.sheet, view, gpu.is_some());
        if self.key.as_ref() == Some(&key) {
            return;
        }
        self.key = Some(key);
        let gen = self.shared.gen.fetch_add(1, Ordering::AcqRel) + 1;
        // Stale first: the worker clears it when it takes the request.
        self.shared.stale.store(true, Ordering::Relaxed);
        *self.shared.req.lock().unwrap_or_else(|e| e.into_inner()) = Some(Request { gen, spec: spec.clone(), sheet: self.sheet, gpu: gpu.cloned(), paper });
        if !self.shared.running.swap(true, Ordering::AcqRel) {
            let s = self.shared.clone();
            let r = std::thread::Builder::new().name("pdfrust-print-preview".into()).spawn(move || worker(&s));
            if r.is_err() {
                self.shared.running.store(false, Ordering::Release);
            }
        }
    }

    /// A new GPU device (after a device loss): the preview's texture is
    /// uploaded again on the next [`Self::poll`].
    pub fn gpu_recreated(&mut self) {
        self.stale_texture = self.texture.is_some();
    }

    fn upload(ctx: &egui::Context, out: &Output) -> Option<egui::TextureHandle> {
        out.rgba.as_ref().map(|rgba| {
            let img = egui::ColorImage::from_rgba_unmultiplied([out.size.0 as usize, out.size.1 as usize], rgba);
            ctx.load_texture("pdfrust-print-preview", img, egui::TextureOptions::LINEAR)
        })
    }

    /// Take a finished preview into a texture; true when it changed.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        if std::mem::take(&mut self.stale_texture) {
            // (A new handle: egui sends the whole image to the new renderer.)
            self.texture = self.shown.as_ref().and_then(|o| Self::upload(ctx, o));
        }
        let Some(out) = self.shared.out.lock().ok().and_then(|mut o| o.take()) else { return false };
        if out.gen != self.shared.gen.load(Ordering::Acquire) {
            return false;
        }
        self.texture = Self::upload(ctx, &out);
        self.sheet = out.sheet;
        self.shown = Some(out);
        true
    }
}

/// The default printer's sheet, asked once (opening a printer can take a
/// while; this runs on the preview thread).
fn default_paper() -> Option<Paper> {
    static P: OnceLock<Option<Paper>> = OnceLock::new();
    *P.get_or_init(|| {
        #[cfg(windows)]
        {
            super::win::default_paper()
        }
        #[cfg(not(windows))]
        {
            None
        }
    })
}

fn worker(s: &Shared) {
    loop {
        let Some(req) = s.req.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            s.running.store(false, Ordering::Release);
            // A request that came in between is not left waiting.
            if s.req.lock().map(|r| r.is_some()).unwrap_or(false) && !s.running.swap(true, Ordering::AcqRel) {
                continue;
            }
            return;
        };
        s.stale.store(false, Ordering::Relaxed);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(s, &req)));
        match out {
            Ok(Some(o)) => {
                *s.out.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                (s.wake)();
            }
            Ok(None) => {}
            Err(_) => log::warn!("print preview: panicked"),
        }
    }
}

fn render(s: &Shared, req: &Request) -> Option<Output> {
    let (base, paper_of) = match &req.paper {
        Some((p, name)) => (*p, PaperOf::Printer(name.clone())),
        None => match default_paper() {
            Some(p) => (p, PaperOf::Default),
            None => (Paper::simulated(210.0, 297.0, 300.0, 4.0), PaperOf::A4),
        },
    };
    let w_in = base.size.0.max(1) as f64 / base.dpi.0.max(1.0);
    let h_in = base.size.1.max(1) as f64 / base.dpi.1.max(1.0);
    let paper = base.at_dpi((SIDE_PX / w_in.max(h_in)).clamp(8.0, 200.0));
    let mut spec = req.spec.clone();
    spec.doc = job::print_document(&spec.doc, spec.options.annots);
    spec.copies = 1;
    spec.duplex = false;
    spec.banding = None;
    let (pages, sides, seq) = spec.plan(&paper);
    if seq.is_empty() {
        return Some(Output { gen: req.gen, sides: 0, sheet: 0, size: (paper.size.0 as u32, paper.size.1 as u32), rgba: None, cells: Vec::new(), paper_of });
    }
    let sheet = req.sheet.min(seq.len() - 1);
    let (sw, sh) = (paper.size.0.max(1) as f64, paper.size.1.max(1) as f64);
    let cells = match seq[sheet] {
        Some(k) => job::placements(&spec, &paper, &pages, &sides[k])
            .into_iter()
            .filter_map(|(page, p, _)| {
                let p = p?;
                let (ox, oy) = (paper.offset.0 as f64, paper.offset.1 as f64);
                Some((Rect::new((p.dest.x0 as f64 + ox) / sw, (p.dest.y0 as f64 + oy) / sh, (p.dest.x1 as f64 + ox) / sw, (p.dest.y1 as f64 + oy) / sh), page + 1))
            })
            .collect(),
        None => Vec::new(),
    };
    let mut target = MemoryTarget::new(paper);
    target.keep = true;
    let rgba = req.gpu.as_ref().and_then(|gpu| {
        let r = raster::with_cached(gpu, |r| job::run_some(&spec, &mut target, r, &s.stale, Some(sheet), &mut |_, _| {}, &mut |_| {}));
        match r {
            Ok(_) => target.sheets.pop(),
            Err(super::PrintError::Cancelled) => None,
            Err(super::PrintError::Failed(m)) => {
                log::warn!("print preview: {m}");
                None
            }
        }
    });
    if s.stale.load(Ordering::Relaxed) {
        return None;
    }
    Some(Output { gen: req.gen, sides: seq.len(), sheet, size: target.size(), rgba, cells, paper_of })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_is_uploaded_again_for_a_new_gpu_device() {
        let ctx = egui::Context::default();
        let mut p = Preview::new(Arc::new(|| {}));
        p.gpu_recreated();
        assert!(!p.stale_texture, "nothing shown: nothing to upload");
        let out = Output { gen: 0, sides: 1, sheet: 0, size: (2, 1), rgba: Some(vec![255; 8]), cells: Vec::new(), paper_of: PaperOf::A4 };
        p.texture = Preview::upload(&ctx, &out);
        p.shown = Some(out);
        let before = p.texture.as_ref().map(|t| t.id());
        p.gpu_recreated();
        p.poll(&ctx);
        let after = p.texture.as_ref().map(|t| t.id());
        assert!(after.is_some() && after != before, "a new texture, sent whole to the new renderer");
    }
}
