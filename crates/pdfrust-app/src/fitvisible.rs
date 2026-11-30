//! Fit visible (Ctrl+3, as in Acrobat): the content of the pages in view,
//! not their paper, fills the width of the window.
//!
//! The content bounds of a page (`Document::page_visible_bounds`) load the
//! page, so they are asked for on a thread of their own, never on the UI
//! thread, and kept per page (and document view). Until they are there the
//! view fits the width; the application then applies the span once
//! ([`content_span`], `Viewport::fit_visible`) unless the user zoomed
//! meanwhile.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::Rect;
use pdfrust_core::{DocLayout, PageSource, Rotation};
use pdfrust_scene::Document;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Bounds kept at most (all documents together); then the oldest
/// documents' go.
const MAX_CACHED: usize = 20_000;

struct Worker {
    tx: Sender<(Arc<Document>, Vec<usize>)>,
    rx: Receiver<(u64, usize, Option<Rect>)>,
}

/// A fit waiting for bounds: the document view and its pages.
struct Request {
    doc: u64,
    pages: Vec<usize>,
}

#[derive(Default)]
pub struct FitVisible {
    worker: Option<Worker>,
    /// (document view id, page) -> content bounds in page space (`None`:
    /// blank). Errors are kept as blank.
    cache: HashMap<(u64, usize), Option<Rect>>,
    request: Option<Request>,
}

impl FitVisible {
    /// Fit `pages` of `doc`: their bounds now if all are known, else they
    /// are asked for and [`FitVisible::poll`] gives them once they are.
    pub fn request(&mut self, doc: &Arc<Document>, pages: Vec<usize>, wake: Option<Wake>) -> Option<Vec<(usize, Option<Rect>)>> {
        let id = doc.id();
        let missing: Vec<usize> = pages.iter().copied().filter(|&p| !self.cache.contains_key(&(id, p))).collect();
        if missing.is_empty() {
            self.request = None;
            return Some(self.known(id, &pages));
        }
        if self.cache.len() > MAX_CACHED {
            self.cache.clear();
        }
        if self.worker.is_none() {
            self.worker = spawn(wake);
        }
        let Some(w) = &self.worker else { return None };
        if w.tx.send((doc.clone(), missing)).is_err() {
            self.worker = None;
            return None;
        }
        self.request = Some(Request { doc: id, pages });
        None
    }

    /// Drop the waiting fit (the user zoomed, another document is shown).
    pub fn cancel(&mut self) {
        self.request = None;
    }

    pub fn waiting(&self) -> bool {
        self.request.is_some()
    }

    /// Bounds that arrived; the waiting fit's pages once all are known.
    pub fn poll(&mut self) -> Option<Vec<(usize, Option<Rect>)>> {
        if let Some(w) = &self.worker {
            while let Ok((doc, page, b)) = w.rx.try_recv() {
                self.cache.insert((doc, page), b);
            }
        }
        let r = self.request.as_ref()?;
        if r.pages.iter().all(|&p| self.cache.contains_key(&(r.doc, p))) {
            let r = self.request.take()?;
            return Some(self.known(r.doc, &r.pages));
        }
        None
    }

    fn known(&self, doc: u64, pages: &[usize]) -> Vec<(usize, Option<Rect>)> {
        pages.iter().map(|&p| (p, self.cache.get(&(doc, p)).copied().flatten())).collect()
    }
}

fn spawn(wake: Option<Wake>) -> Option<Worker> {
    let (tx, jobs) = mpsc::channel::<(Arc<Document>, Vec<usize>)>();
    let (out, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("pdfrust-fit".into()).spawn(move || {
        while let Ok((doc, pages)) = jobs.recv() {
            let id = doc.id();
            for p in pages {
                // A page that cannot be read (or panics) counts as blank.
                let b = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| doc.page_visible_bounds(p)))
                    .ok()
                    .and_then(|r| r.map_err(|e| log::debug!("fit visible: page {}: {e}", p + 1)).ok())
                    .flatten();
                if out.send((id, p, b)).is_err() {
                    return;
                }
            }
            if let Some(w) = &wake {
                w();
            }
        }
    });
    match spawned {
        Ok(_) => Some(Worker { tx, rx }),
        Err(e) => {
            log::warn!("fit visible: no thread ({e}); fitting the width");
            None
        }
    }
}

/// The horizontal span of document space (`layout`, pages turned by
/// `rotation`) that the content of `bounds` (page space, per page) covers;
/// `None` when every page is blank.
pub fn content_span(layout: &DocLayout, rotation: Rotation, bounds: &[(usize, Option<Rect>)]) -> Option<(f64, f64)> {
    let mut span: Option<(f64, f64)> = None;
    for &(page, b) in bounds {
        let Some(b) = b.filter(|_| page < layout.page_count()) else { continue };
        let page_rect = layout.page_rect(page);
        let inner = rotation.inner_size(page_rect.size());
        let r = rotation.map_rect(inner, b) + page_rect.origin().to_vec2();
        // Never beyond the page itself.
        let (x0, x1) = (r.x0.max(page_rect.x0), r.x1.min(page_rect.x1));
        if x1 <= x0 {
            continue;
        }
        span = Some(span.map_or((x0, x1), |(a, b)| (a.min(x0), b.max(x1))));
    }
    span
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Size;

    #[test]
    fn the_span_covers_the_content_of_the_pages_in_document_space() {
        let layout = DocLayout::spreads([Size::new(600.0, 800.0), Size::new(600.0, 800.0)], 12.0, 12.0, false);
        let (a, b) = (layout.page_rect(0), layout.page_rect(1));
        // Left page: content 100..500 of its 600; right page: 50..300.
        let bounds = [(0, Some(Rect::new(100.0, 10.0, 500.0, 700.0))), (1, Some(Rect::new(50.0, 0.0, 300.0, 20.0)))];
        let (x0, x1) = content_span(&layout, Rotation::None, &bounds).unwrap();
        assert!((x0 - (a.x0 + 100.0)).abs() < 1e-9 && (x1 - (b.x0 + 300.0)).abs() < 1e-9);
        // Blank pages (and unknown ones) count for nothing.
        assert_eq!(content_span(&layout, Rotation::None, &[(0, None), (7, Some(Rect::new(0.0, 0.0, 1.0, 1.0)))]), None);
        // Turned a quarter clockwise: the page's top edge (y 0..20) is on
        // the right of the turned page.
        let turned = DocLayout::vertical([Size::new(800.0, 600.0)], 12.0, 12.0);
        let r = turned.page_rect(0);
        let (x0, x1) = content_span(&turned, Rotation::Cw90, &[(0, Some(Rect::new(0.0, 0.0, 600.0, 20.0)))]).unwrap();
        assert!((x1 - r.x1).abs() < 1e-6 && (x0 - (r.x1 - 20.0)).abs() < 1e-6, "{x0} {x1} {r:?}");
    }

    #[test]
    fn bounds_come_from_the_worker_and_are_kept() {
        let bytes = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new()).finish(1);
        let doc = Document::from_bytes(Arc::new(bytes)).expect("parse");
        let mut f = FitVisible::default();
        let first = f.request(&doc, vec![0, 1], None);
        let got = first.or_else(|| {
            let t0 = std::time::Instant::now();
            loop {
                if let Some(b) = f.poll() {
                    break Some(b);
                }
                if t0.elapsed().as_secs() > 20 {
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        let got = got.expect("bounds arrive");
        assert_eq!(got.iter().map(|b| b.0).collect::<Vec<_>>(), [0, 1]);
        assert!(!f.waiting());
        // Known now: answered at once.
        assert!(f.request(&doc, vec![1], None).is_some());
    }
}
