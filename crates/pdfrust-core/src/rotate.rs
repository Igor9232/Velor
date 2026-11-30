//! Showing a document turned by a quarter, half or three quarters.
//!
//! [`RotatedSource`] wraps any [`PageSource`]: its pages are the inner pages
//! turned clockwise, so the render engine, the layout and the tile caches
//! need to know nothing about rotation. Each page's content is drawn through
//! the inner content with the rotation folded into the transform; regions
//! are mapped back into the inner page space for culling.
//!
//! Turning the view gives the engine a new source (a new id, so no tile of
//! the old orientation is reused). The page contents already interpreted are
//! handed over to it, so a turn does not interpret or decode any page again
//! (see [`RotatedSource::turned`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use vello::kurbo::{Affine, Point, Rect, Size};
use vello::Scene;

use crate::source::{CostGrid, PageContent, PageSource, Preflight, SourceError};

/// Clockwise quarter turns of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Rotation {
    #[default]
    None,
    Cw90,
    Cw180,
    Cw270,
}

impl Rotation {
    pub fn degrees(self) -> u32 {
        match self {
            Rotation::None => 0,
            Rotation::Cw90 => 90,
            Rotation::Cw180 => 180,
            Rotation::Cw270 => 270,
        }
    }

    /// The rotation for `degrees` (any multiple of 90, also negative).
    pub fn from_degrees(degrees: i32) -> Option<Self> {
        if degrees % 90 != 0 {
            return None;
        }
        Some(match degrees.rem_euclid(360) {
            0 => Rotation::None,
            90 => Rotation::Cw90,
            180 => Rotation::Cw180,
            _ => Rotation::Cw270,
        })
    }

    /// A further quarter turn clockwise (`cw`) or counter-clockwise.
    pub fn turned(self, cw: bool) -> Self {
        let d = self.degrees() as i32 + if cw { 90 } else { -90 };
        Self::from_degrees(d).unwrap_or_default()
    }

    /// Whether width and height trade places.
    pub fn swaps(self) -> bool {
        matches!(self, Rotation::Cw90 | Rotation::Cw270)
    }

    /// Size of a page of `inner` size once turned.
    pub fn size(self, inner: Size) -> Size {
        if self.swaps() { Size::new(inner.height, inner.width) } else { inner }
    }

    /// Size of the unturned page whose turned size is `turned`.
    pub fn inner_size(self, turned: Size) -> Size {
        // A quarter turn back is the same exchange.
        self.size(turned)
    }

    /// Maps the inner page space of a page of `inner` size to the turned
    /// page space (both y down, origin top left).
    pub fn transform(self, inner: Size) -> Affine {
        let (w, h) = (inner.width, inner.height);
        match self {
            Rotation::None => Affine::IDENTITY,
            // (x, y) -> (h - y, x)
            Rotation::Cw90 => Affine::new([0.0, 1.0, -1.0, 0.0, h, 0.0]),
            // (x, y) -> (w - x, h - y)
            Rotation::Cw180 => Affine::new([-1.0, 0.0, 0.0, -1.0, w, h]),
            // (x, y) -> (y, w - x)
            Rotation::Cw270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        }
    }

    /// A rectangle of inner page space in turned page space.
    pub fn map_rect(self, inner: Size, r: Rect) -> Rect {
        if self == Rotation::None {
            return r;
        }
        self.transform(inner).transform_rect_bbox(r)
    }

    /// A point of turned page space in inner page space.
    pub fn unmap_point(self, inner: Size, p: Point) -> Point {
        if self == Rotation::None {
            return p;
        }
        self.transform(inner).inverse() * p
    }

    /// A rectangle of turned page space in inner page space.
    pub fn unmap_rect(self, inner: Size, r: Rect) -> Rect {
        if self == Rotation::None {
            return r;
        }
        self.transform(inner).inverse().transform_rect_bbox(r)
    }
}

/// Ids of rotated sources: far above what documents count up from.
static NEXT_ID: AtomicU64 = AtomicU64::new(1 << 62);

/// Page contents shared by all orientations of one document.
#[derive(Default)]
struct Shared {
    /// Inner contents handed out, while somebody still holds them.
    live: Mutex<HashMap<usize, Weak<dyn PageContent>>>,
    /// Inner contents held for the next orientation until it loads them (or
    /// [`RotatedSource::release_handover`]).
    handover: Mutex<HashMap<usize, Arc<dyn PageContent>>>,
}

/// A [`PageSource`] whose pages are those of another, turned by `rotation`.
pub struct RotatedSource {
    inner: Arc<dyn PageSource>,
    rotation: Rotation,
    id: u64,
    shared: Arc<Shared>,
}

impl RotatedSource {
    pub fn new(inner: Arc<dyn PageSource>, rotation: Rotation) -> Arc<Self> {
        Arc::new(Self { inner, rotation, id: NEXT_ID.fetch_add(1, Ordering::Relaxed), shared: Arc::default() })
    }

    pub fn rotation(&self) -> Rotation {
        self.rotation
    }

    pub fn inner(&self) -> &Arc<dyn PageSource> {
        &self.inner
    }

    /// The same document turned by `rotation`. Page contents interpreted for
    /// this orientation that are still alive (held by the engine's cache)
    /// are kept for the new one, which takes them instead of interpreting
    /// the pages again; call [`RotatedSource::release_handover`] once the new
    /// orientation is shown, so the ones it never asked for are freed.
    pub fn turned(&self, rotation: Rotation) -> Arc<Self> {
        let alive: Vec<(usize, Arc<dyn PageContent>)> = {
            let mut live = self.shared.live.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|_, w| w.strong_count() > 0);
            live.iter().filter_map(|(&i, w)| Some((i, w.upgrade()?))).collect()
        };
        self.shared.handover.lock().unwrap_or_else(|e| e.into_inner()).extend(alive);
        Arc::new(Self { inner: self.inner.clone(), rotation, id: NEXT_ID.fetch_add(1, Ordering::Relaxed), shared: self.shared.clone() })
    }

    /// This orientation of `inner`, the same document with different content
    /// on `changed` pages (an edit; same page count and sizes). The page
    /// contents of other pages noted so far stay valid for later turns.
    pub fn replaced(&self, inner: Arc<dyn PageSource>, changed: &[usize]) -> Arc<Self> {
        {
            let mut live = self.shared.live.lock().unwrap_or_else(|e| e.into_inner());
            let mut handover = self.shared.handover.lock().unwrap_or_else(|e| e.into_inner());
            for p in changed {
                live.remove(p);
                handover.remove(p);
            }
        }
        Arc::new(Self { inner, rotation: self.rotation, id: NEXT_ID.fetch_add(1, Ordering::Relaxed), shared: self.shared.clone() })
    }

    /// Free the handed-over page contents the new orientation did not take.
    pub fn release_handover(&self) {
        let left = std::mem::take(&mut *self.shared.handover.lock().unwrap_or_else(|e| e.into_inner()));
        drop(left);
    }

    /// Page contents handed over and not taken yet.
    pub fn handover_len(&self) -> usize {
        self.shared.handover.lock().map_or(0, |h| h.len())
    }

    /// Memory held by the page contents handed over and not taken yet:
    /// (heap bytes, file-backed mapped bytes), as the engine's page cache
    /// budgets them (`PageContent::byte_size` minus / and `mapped_bytes`).
    pub fn handover_bytes(&self) -> (usize, usize) {
        self.shared.handover.lock().map_or((0, 0), |h| {
            h.values().fold((0, 0), |(ram, mapped), c| {
                let m = c.mapped_bytes();
                (ram + c.byte_size().saturating_sub(m), mapped + m)
            })
        })
    }

    /// The inner content as this orientation shows it. Also unturned pages
    /// are wrapped: their refined versions have to be noted for a later turn.
    fn wrap(&self, inner: Arc<dyn PageContent>, index: usize) -> Arc<dyn PageContent> {
        let size = self.inner.page_size(index);
        let to_turned = (self.rotation != Rotation::None).then(|| self.rotation.transform(size));
        Arc::new(RotatedContent { inner, to_turned, index, shared: self.shared.clone() })
    }
}

impl PageSource for RotatedSource {
    fn id(&self) -> u64 {
        self.id
    }

    fn page_count(&self) -> usize {
        self.inner.page_count()
    }

    fn page_size(&self, index: usize) -> Size {
        self.rotation.size(self.inner.page_size(index))
    }

    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError> {
        let handed = self.shared.handover.lock().ok().and_then(|mut h| h.remove(&index));
        let content = match handed {
            Some(c) => c,
            None => {
                let c = self.inner.load_page(index)?;
                if let Ok(mut live) = self.shared.live.lock() {
                    live.insert(index, Arc::downgrade(&c));
                }
                c
            }
        };
        Ok(self.wrap(content, index))
    }
}

/// The content of an inner page drawn turned.
struct RotatedContent {
    inner: Arc<dyn PageContent>,
    /// Inner page space -> turned page space; `None` when not turned (the
    /// inner content gets exactly the caller's region and transform).
    to_turned: Option<Affine>,
    index: usize,
    shared: Arc<Shared>,
}

impl RotatedContent {
    /// Region and transform for the inner content.
    fn inner_args(&self, region: Rect, transform: Affine) -> (Rect, Affine) {
        match self.to_turned {
            None => (region, transform),
            Some(t) => (t.inverse().transform_rect_bbox(region), transform * t),
        }
    }
}

impl PageContent for RotatedContent {
    fn encode_region(&self, scene: &mut Scene, region: Rect, transform: Affine) {
        let (r, t) = self.inner_args(region, transform);
        self.inner.encode_region(scene, r, t);
    }

    fn fits_single_render(&self, region: Rect, transform: Affine) -> bool {
        let (r, t) = self.inner_args(region, transform);
        self.inner.fits_single_render(r, t)
    }

    fn preflight(&self, region: Rect, transform: Affine) -> Preflight {
        let (r, t) = self.inner_args(region, transform);
        self.inner.preflight(r, t)
    }

    fn cost_grid(&self, region: Rect, transform: Affine, cols: u32, rows: u32) -> Option<CostGrid> {
        // The grid covers the device box of the region, which is the same
        // for the turned region under `transform` and the inner region under
        // `transform * to_turned`.
        let (r, t) = self.inner_args(region, transform);
        self.inner.cost_grid(r, t, cols, rows)
    }

    fn mapped_bytes(&self) -> usize {
        self.inner.mapped_bytes()
    }

    fn is_draft(&self) -> bool {
        self.inner.is_draft()
    }

    fn refine(&self) -> Option<Arc<dyn PageContent>> {
        let inner = self.inner.refine()?;
        // A later turn hands over the most complete version.
        if let Ok(mut live) = self.shared.live.lock() {
            live.insert(self.index, Arc::downgrade(&inner));
        }
        Some(Arc::new(RotatedContent { inner, to_turned: self.to_turned, index: self.index, shared: self.shared.clone() }))
    }

    fn byte_size(&self) -> usize {
        self.inner.byte_size()
    }

    fn item_count(&self) -> usize {
        self.inner.item_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn rotations_map_corners_and_compose() {
        let s = Size::new(200.0, 100.0);
        let corners = |r: Rotation| {
            let t = r.transform(s);
            [Point::new(0.0, 0.0), Point::new(200.0, 0.0), Point::new(200.0, 100.0), Point::new(0.0, 100.0)].map(|p| t * p)
        };
        // Clockwise: the top left corner goes to the top right, and so on.
        assert_eq!(corners(Rotation::Cw90), [(100.0, 0.0), (100.0, 200.0), (0.0, 200.0), (0.0, 0.0)].map(Point::from));
        assert_eq!(corners(Rotation::Cw180), [(200.0, 100.0), (0.0, 100.0), (0.0, 0.0), (200.0, 0.0)].map(Point::from));
        assert_eq!(corners(Rotation::Cw270), [(0.0, 200.0), (0.0, 0.0), (100.0, 0.0), (100.0, 200.0)].map(Point::from));
        assert_eq!(Rotation::Cw90.size(s), Size::new(100.0, 200.0));
        assert_eq!(Rotation::Cw180.size(s), s);
        // Two quarter turns are a half turn.
        let twice = Rotation::Cw90.transform(Rotation::Cw90.size(s)) * Rotation::Cw90.transform(s);
        assert_eq!(twice, Rotation::Cw180.transform(s));
        // Mapping and unmapping.
        let r = Rect::new(10.0, 20.0, 30.0, 25.0);
        for rot in [Rotation::None, Rotation::Cw90, Rotation::Cw180, Rotation::Cw270] {
            let m = rot.map_rect(s, r);
            let back = rot.unmap_rect(s, m);
            assert!((back.x0 - r.x0).abs() < 1e-9 && (back.y1 - r.y1).abs() < 1e-9, "{rot:?}");
            let p = rot.unmap_point(s, rot.transform(s) * Point::new(12.0, 34.0));
            assert!((p.x - 12.0).abs() < 1e-9 && (p.y - 34.0).abs() < 1e-9);
            assert!(rot.map_rect(s, Rect::new(0.0, 0.0, 200.0, 100.0)) == Rect::from_origin_size(Point::ZERO, rot.size(s)));
        }
        // Turning and degrees.
        assert_eq!(Rotation::None.turned(true), Rotation::Cw90);
        assert_eq!(Rotation::None.turned(false), Rotation::Cw270);
        assert_eq!(Rotation::Cw270.turned(true), Rotation::None);
        assert_eq!(Rotation::from_degrees(-90), Some(Rotation::Cw270));
        assert_eq!(Rotation::from_degrees(450), Some(Rotation::Cw90));
        assert_eq!(Rotation::from_degrees(45), None);
    }

    /// A page that records what it was asked to draw.
    struct Probe {
        calls: Mutex<Vec<(Rect, Affine)>>,
    }

    impl PageContent for Probe {
        fn encode_region(&self, _: &mut Scene, region: Rect, transform: Affine) {
            self.calls.lock().unwrap().push((region, transform));
        }
        fn byte_size(&self) -> usize {
            1
        }
        fn item_count(&self) -> usize {
            1
        }
    }

    struct Doc {
        loads: AtomicUsize,
        /// Weak: the pages live as long as their users hold them.
        pages: Mutex<Vec<Weak<Probe>>>,
    }

    impl PageSource for Doc {
        fn id(&self) -> u64 {
            1
        }
        fn page_count(&self) -> usize {
            3
        }
        fn page_size(&self, _: usize) -> Size {
            Size::new(200.0, 100.0)
        }
        fn load_page(&self, _: usize) -> Result<Arc<dyn PageContent>, SourceError> {
            self.loads.fetch_add(1, Ordering::Relaxed);
            let p = Arc::new(Probe { calls: Mutex::new(Vec::new()) });
            self.pages.lock().unwrap().push(Arc::downgrade(&p));
            Ok(p)
        }
    }

    #[test]
    fn rotated_pages_draw_through_the_inner_content() {
        let doc = Arc::new(Doc { loads: AtomicUsize::new(0), pages: Mutex::new(Vec::new()) });
        let src = RotatedSource::new(doc.clone(), Rotation::Cw90);
        assert_eq!(src.page_size(0), Size::new(100.0, 200.0));
        assert_ne!(src.id(), doc.id());
        let page = src.load_page(0).unwrap();
        // The top half of the turned page is the right half of the inner one.
        let t = Affine::scale(2.0);
        page.encode_region(&mut Scene::new(), Rect::new(0.0, 0.0, 100.0, 100.0), t);
        let probe = doc.pages.lock().unwrap()[0].upgrade().unwrap();
        let (region, transform) = probe.calls.lock().unwrap()[0];
        assert_eq!(region, Rect::new(0.0, 0.0, 100.0, 100.0));
        // The inner top right corner is the turned bottom right one.
        assert_eq!(transform * Point::new(200.0, 0.0), Point::new(200.0, 400.0));
        assert_eq!(transform * Point::new(0.0, 0.0), Point::new(200.0, 0.0));
        // Half the page from the other side.
        page.encode_region(&mut Scene::new(), Rect::new(0.0, 100.0, 100.0, 200.0), t);
        let (region, _) = probe.calls.lock().unwrap()[1];
        assert_eq!(region, Rect::new(100.0, 0.0, 200.0, 100.0));
    }

    /// A draft whose refinement is counted.
    struct Draft {
        refines: Arc<AtomicUsize>,
        complete: bool,
    }

    impl PageContent for Draft {
        fn encode_region(&self, _: &mut Scene, _: Rect, _: Affine) {}
        fn is_draft(&self) -> bool {
            !self.complete
        }
        fn refine(&self) -> Option<Arc<dyn PageContent>> {
            self.refines.fetch_add(1, Ordering::Relaxed);
            Some(Arc::new(Draft { refines: self.refines.clone(), complete: true }))
        }
        fn byte_size(&self) -> usize {
            1
        }
        fn item_count(&self) -> usize {
            1
        }
    }

    struct DraftDoc(Arc<AtomicUsize>);

    impl PageSource for DraftDoc {
        fn id(&self) -> u64 {
            2
        }
        fn page_count(&self) -> usize {
            1
        }
        fn page_size(&self, _: usize) -> Size {
            Size::new(100.0, 50.0)
        }
        fn load_page(&self, _: usize) -> Result<Arc<dyn PageContent>, SourceError> {
            Ok(Arc::new(Draft { refines: self.0.clone(), complete: false }))
        }
    }

    #[test]
    fn a_turn_hands_over_the_refined_page_not_its_draft() {
        let refines = Arc::new(AtomicUsize::new(0));
        let a = RotatedSource::new(Arc::new(DraftDoc(refines.clone())), Rotation::None);
        let draft = a.load_page(0).unwrap();
        assert!(draft.is_draft());
        let full = draft.refine().unwrap();
        assert!(!full.is_draft());
        drop(draft); // the engine replaces the draft with the refined page
        let b = a.turned(Rotation::Cw90);
        let turned = b.load_page(0).unwrap();
        assert!(!turned.is_draft(), "the refined page was handed over");
        assert_eq!(refines.load(Ordering::Relaxed), 1);
        drop(full);
    }

    #[test]
    fn turning_hands_loaded_pages_over() {
        let doc = Arc::new(Doc { loads: AtomicUsize::new(0), pages: Mutex::new(Vec::new()) });
        let a = RotatedSource::new(doc.clone(), Rotation::None);
        let p0 = a.load_page(0).unwrap();
        let p1 = a.load_page(1).unwrap();
        drop(p1); // no longer cached by anybody
        assert_eq!(doc.loads.load(Ordering::Relaxed), 2);
        let b = a.turned(Rotation::Cw90);
        assert_ne!(a.id(), b.id());
        drop(p0); // the old engine lets go after the switch
        assert_eq!(b.handover_len(), 1);
        let q0 = b.load_page(0).unwrap();
        assert_eq!(doc.loads.load(Ordering::Relaxed), 2, "page 0 was handed over");
        assert_eq!(q0.item_count(), 1);
        b.load_page(1).unwrap();
        assert_eq!(doc.loads.load(Ordering::Relaxed), 3, "page 1 had been freed");
        // Handed over but never asked for: freed on release.
        let c = b.turned(Rotation::Cw180);
        assert_eq!(c.handover_len(), 1);
        c.release_handover();
        assert_eq!(c.handover_len(), 0);
        drop(q0);
    }

    #[test]
    fn the_same_orientation_keeps_pages_for_a_later_return() {
        // How a document tab that is left keeps its pages (`turned` with
        // the rotation it has).
        let doc = Arc::new(Doc { loads: AtomicUsize::new(0), pages: Mutex::new(Vec::new()) });
        let a = RotatedSource::new(doc.clone(), Rotation::Cw90);
        let p0 = a.load_page(0).unwrap();
        let parked = a.turned(Rotation::Cw90);
        drop(p0); // the engine shows another document
        assert_eq!((parked.handover_len(), parked.handover_bytes()), (1, (1, 0)));
        parked.load_page(0).unwrap();
        assert_eq!(doc.loads.load(Ordering::Relaxed), 1, "shown again without loading the page again");
        assert_eq!(parked.handover_bytes(), (0, 0));
    }
}
