//! Page boxes and page geometry: set or clear the media, crop, trim, bleed
//! and art boxes (as rectangles, or as margins of the page as it is shown,
//! respecting /Rotate and /UserUnit), crop to the content (bounds given by
//! the caller, e.g. from pdfrust-scene), split two-page spreads, resize
//! pages to a paper size (content, annotations and destinations scaled),
//! n-up imposition onto new sheets, and blank pages.
//!
//! "Shown" coordinates are those of the page as a viewer shows it: points
//! (1/72 inch, /UserUnit applied), origin at the top left, y down; the
//! same space as `pdfrust_scene` page rectangles.

use std::path::Path;

use crate::organize::{normalized, run_x_out};
use crate::writer::extras::{apply_rect, Annots, Body, Extras, Obj, Synthetic};
use crate::writer::{CatalogFrom, OutPage};
use crate::{check_pages, legacy, Doc, EditError, Options, Outcome, Output, ProcessError, Progress};

/// All five boxes of a page as written in it (default user space,
/// normalized; inherited ones resolved): the media box always, the others
/// `None` where the page has none of its own (a reader then uses the crop
/// box, or the media box for the crop box).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageBoxes {
    pub media: [f64; 4],
    pub crop: Option<[f64; 4]>,
    pub trim: Option<[f64; 4]>,
    pub bleed: Option<[f64; 4]>,
    pub art: Option<[f64; 4]>,
}

impl PageBoxes {
    /// The box `which` as a reader uses it (the defaults of ISO 32000
    /// 14.11.2 for the missing ones).
    pub fn effective(&self, which: PageBox) -> [f64; 4] {
        let crop = self.crop.unwrap_or(self.media);
        match which {
            PageBox::Media => self.media,
            PageBox::Crop => crop,
            PageBox::Trim => self.trim.unwrap_or(crop),
            PageBox::Bleed => self.bleed.unwrap_or(crop),
            PageBox::Art => self.art.unwrap_or(crop),
        }
    }
}

/// The boxes of page `page` (0-based) of `doc`.
pub fn page_boxes(doc: &Doc, page: usize) -> Option<PageBoxes> {
    let g = PageGeometry::of(doc, page)?;
    let own = |k: &[u8]| page_box(doc, page, k);
    // The crop box may be inherited: the geometry has it resolved (and
    // clipped to the media box); it counts as set when it differs from the
    // media box or the page names one.
    let crop = own(b"CropBox").map(|_| g.crop).or_else(|| (g.crop != g.media).then_some(g.crop));
    Some(PageBoxes { media: g.media, crop, trim: own(b"TrimBox"), bleed: own(b"BleedBox"), art: own(b"ArtBox") })
}

/// How [`resize_pages_out`] fits the content on the new page size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeFit {
    /// Scaled to fit (keeping its proportions) and centred.
    #[default]
    Scale,
    /// Kept at its size and centred (content beyond the new page is cut
    /// off, a larger page gets a margin).
    Centre,
}

/// A page box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageBox {
    Media,
    Crop,
    Trim,
    Bleed,
    Art,
}

impl PageBox {
    pub(crate) fn key(self) -> &'static str {
        match self {
            PageBox::Media => "MediaBox",
            PageBox::Crop => "CropBox",
            PageBox::Trim => "TrimBox",
            PageBox::Bleed => "BleedBox",
            PageBox::Art => "ArtBox",
        }
    }
}

/// What a box is set to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoxSpec {
    /// This rectangle in the page's default user space (x0 y0 x1 y1).
    Rect([f64; 4]),
    /// Inside the page as shown (its crop box; for the media box, its media
    /// box) by these margins in points: top, right, bottom, left as seen.
    Margins { top: f64, right: f64, bottom: f64, left: f64 },
    /// Removed (the media box cannot be: it is left as it is).
    Clear,
}

/// Paper sizes in points (portrait).
pub mod paper {
    pub const A3: (f64, f64) = (841.89, 1190.55);
    pub const A4: (f64, f64) = (595.28, 841.89);
    pub const A5: (f64, f64) = (419.53, 595.28);
    pub const LETTER: (f64, f64) = (612.0, 792.0);
    pub const LEGAL: (f64, f64) = (612.0, 1008.0);
    pub const TABLOID: (f64, f64) = (792.0, 1224.0);
}

/// Where a page is: its boxes (user space), rotation and user unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageGeometry {
    pub media: [f64; 4],
    /// The crop box (within the media box): what is shown.
    pub crop: [f64; 4],
    pub rotate: i32,
    pub user_unit: f64,
}

impl PageGeometry {
    pub fn of(doc: &Doc, page: usize) -> Option<Self> {
        let pages = doc.pdf().pages();
        let p = pages.get(page)?;
        let r = |b: hayro_syntax::object::Rect| [b.x0, b.y0, b.x1, b.y1];
        Some(Self {
            media: normalized(r(p.media_box())),
            crop: normalized(r(p.intersected_crop_box())),
            rotate: crate::source::rotation_degrees(p.rotation()),
            user_unit: f64::from(p.user_unit()),
        })
    }

    /// Width and height as shown, points.
    pub fn size(&self) -> (f64, f64) {
        let (w, h) = ((self.crop[2] - self.crop[0]) * self.user_unit, (self.crop[3] - self.crop[1]) * self.user_unit);
        if self.rotate % 180 == 0 { (w, h) } else { (h, w) }
    }

    /// User space to shown space with y up (points, origin bottom left).
    pub(crate) fn to_shown_up(&self) -> [f64; 6] {
        let u = self.user_unit;
        let [x0, y0, x1, y1] = self.crop;
        match self.rotate.rem_euclid(360) {
            90 => [0.0, -u, u, 0.0, -y0 * u, x1 * u],
            180 => [-u, 0.0, 0.0, -u, x1 * u, y1 * u],
            270 => [0.0, u, -u, 0.0, y1 * u, -x0 * u],
            _ => [u, 0.0, 0.0, u, -x0 * u, -y0 * u],
        }
    }

    /// Shown space (y up) to user space.
    pub(crate) fn from_shown_up(&self) -> [f64; 6] {
        invert(&self.to_shown_up())
    }

    /// A rectangle in shown coordinates (points, y down) in user space.
    pub fn shown_to_user(&self, r: [f64; 4]) -> [f64; 4] {
        let h = self.size().1;
        apply_rect(&self.from_shown_up(), [r[0], h - r[3], r[2], h - r[1]])
    }

    /// A user space rectangle in shown coordinates (points, y down).
    pub fn user_to_shown(&self, r: [f64; 4]) -> [f64; 4] {
        let h = self.size().1;
        let s = apply_rect(&self.to_shown_up(), r);
        [s[0], h - s[3], s[2], h - s[1]]
    }
}

pub(crate) fn multiply(a: &[f64; 6], b: &[f64; 6]) -> [f64; 6] {
    // a then b.
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

pub(crate) fn invert(m: &[f64; 6]) -> [f64; 6] {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    [a, b, c, d, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * d)]
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    if r[0] < r[2] && r[1] < r[3] { r } else { b }
}

fn page_box(doc: &Doc, page: usize, key: &[u8]) -> Option<[f64; 4]> {
    use hayro_syntax::object::{Array, Object};
    let pages = doc.pdf().pages();
    let a = pages.get(page)?.raw().get::<Array<'_>>(key)?;
    let v: Vec<f64> = a.iter::<Object<'_>>().filter_map(|o| o.into_number()).map(|n| n.as_f64()).collect();
    (v.len() == 4).then(|| normalized([v[0], v[1], v[2], v[3]]))
}

fn whole(doc: &Doc) -> Vec<OutPage> {
    (0..doc.page_count()).map(|page| OutPage { doc: 0, page, rotate: None }).collect()
}

fn check(doc: &Doc, pages: &[usize]) -> Result<(), EditError> {
    check_pages(doc, pages)
}

/// The rectangle `spec` gives box `which` of a page (`None`: clear).
pub fn resolve_box(g: &PageGeometry, which: PageBox, spec: BoxSpec) -> Option<[f64; 4]> {
    match spec {
        BoxSpec::Rect(r) => Some(normalized(r)),
        BoxSpec::Clear => None,
        BoxSpec::Margins { top, right, bottom, left } => {
            let inside = if which == PageBox::Media { PageGeometry { crop: g.media, ..*g } } else { *g };
            let (w, h) = inside.size();
            let shown = [left.min(w), top.min(h), (w - right).max(left.min(w)), (h - bottom).max(top.min(h))];
            Some(inside.shown_to_user(shown))
        }
    }
}

/// `doc` with boxes of pages `pages` changed (each change in order).
pub fn set_boxes(
    doc: Doc,
    pages: &[usize],
    changes: &[(PageBox, BoxSpec)],
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(set_boxes_out(doc, pages, changes, out, opts, &Output::default(), progress), out)
}

/// [`set_boxes`] writing the file as `output` says.
pub fn set_boxes_out(
    doc: Doc,
    pages: &[usize],
    changes: &[(PageBox, BoxSpec)],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check(&doc, pages)?;
    let mut extras = Extras::default();
    for &p in pages {
        let Some(g) = PageGeometry::of(&doc, p) else { continue };
        let e = extras.page(p);
        for &(which, spec) in changes {
            let key = which.key().as_bytes().to_vec();
            e.set.retain(|s| s.0 != key);
            e.remove.retain(|s| *s != key);
            match resolve_box(&g, which, spec) {
                Some(r) => e.set.push((key, Obj::nums(&r))),
                None if which != PageBox::Media => e.remove.push(key),
                None => {}
            }
        }
    }
    let plan = whole(&doc);
    run_x_out(vec![doc], plan, CatalogFrom::Full(0), extras, out, opts, output, progress)
}

/// Crop pages `pages` to their content: `bounds(page)` gives the content's
/// rectangle in shown coordinates (points, y down: e.g.
/// `pdfrust_scene` content bounds), `None` leaves the page; `margin` points
/// are kept around it.
pub fn auto_crop(
    doc: Doc,
    pages: &[usize],
    bounds: impl Fn(usize) -> Option<[f64; 4]>,
    margin: f64,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(auto_crop_out(doc, pages, bounds, margin, out, opts, &Output::default(), progress), out)
}

/// [`auto_crop`] writing the file as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn auto_crop_out(
    doc: Doc,
    pages: &[usize],
    bounds: impl Fn(usize) -> Option<[f64; 4]>,
    margin: f64,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check(&doc, pages)?;
    let mut extras = Extras::default();
    for &p in pages {
        let (Some(g), Some(b)) = (PageGeometry::of(&doc, p), bounds(p)) else { continue };
        let b = [b[0] - margin, b[1] - margin, b[2] + margin, b[3] + margin];
        let r = intersect(g.shown_to_user(b), g.crop);
        extras.page(p).set.push((b"CropBox".to_vec(), Obj::nums(&r)));
    }
    let plan = whole(&doc);
    run_x_out(vec![doc], plan, CatalogFrom::Full(0), extras, out, opts, output, progress)
}

/// How a spread is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpreadCut {
    /// Into a left and a right page.
    Vertical,
    /// Into a top and a bottom page.
    Horizontal,
}

/// `doc` with pages `pages` (two-page spreads) each made two pages: the
/// halves as shown, without `gutter` points in the middle. Annotations go
/// with the half they are on.
pub fn split_spreads(doc: Doc, pages: &[usize], cut: SpreadCut, gutter: f64, out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(split_spreads_out(doc, pages, cut, gutter, out, opts, &Output::default(), progress), out)
}

/// [`split_spreads`] writing the file as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn split_spreads_out(
    doc: Doc,
    pages: &[usize],
    cut: SpreadCut,
    gutter: f64,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check(&doc, pages)?;
    let mut extras = Extras::default();
    let mut plan = Vec::new();
    for page in 0..doc.page_count() {
        let Some(g) = PageGeometry::of(&doc, page).filter(|_| pages.contains(&page)) else {
            plan.push(OutPage { doc: 0, page, rotate: None });
            continue;
        };
        let (w, h) = g.size();
        let half = gutter.max(0.0) / 2.0;
        let shown = match cut {
            SpreadCut::Vertical => [[0.0, 0.0, w / 2.0 - half, h], [w / 2.0 + half, 0.0, w, h]],
            SpreadCut::Horizontal => [[0.0, 0.0, w, h / 2.0 - half], [0.0, h / 2.0 + half, w, h]],
        };
        for s in shown {
            let r = g.shown_to_user(s);
            let i = plan.len();
            plan.push(OutPage { doc: 0, page, rotate: None });
            let e = extras.page(i);
            e.set.push((b"CropBox".to_vec(), Obj::nums(&r)));
            for k in [&b"TrimBox"[..], b"BleedBox", b"ArtBox"] {
                if let Some(b) = page_box(&doc, page, k) {
                    e.set.push((k.to_vec(), Obj::nums(&intersect(b, r))));
                }
            }
            e.annots = Annots::Within(r);
        }
    }
    run_x_out(vec![doc], plan, CatalogFrom::Base(0), extras, out, opts, output, progress)
}

/// `doc` with pages `pages` resized to `size` (points, width and height as
/// shown): the content scaled to fit (keeping its proportions) and
/// centred, with its annotations and the destinations into it.
pub fn resize_pages(doc: Doc, pages: &[usize], size: (f64, f64), out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(resize_pages_out(doc, pages, size, ResizeFit::Scale, out, opts, &Output::default(), progress), out)
}

/// [`resize_pages`] with the content fitted as `fit` says, writing the file
/// as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn resize_pages_out(
    doc: Doc,
    pages: &[usize],
    size: (f64, f64),
    fit: ResizeFit,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    check(&doc, pages)?;
    let mut extras = Extras::default();
    for page in 0..doc.page_count() {
        // Every page goes through the editing writer, so that links into
        // resized pages are transformed wherever they are.
        let e = extras.page(page);
        let Some(g) = PageGeometry::of(&doc, page).filter(|_| pages.contains(&page)) else { continue };
        let u = g.user_unit;
        let (w, h) = g.size();
        let s = match fit {
            ResizeFit::Scale => (size.0 / w).min(size.1 / h),
            ResizeFit::Centre => 1.0,
        };
        let (bw, bh) = if g.rotate % 180 == 0 { (size.0 / u, size.1 / u) } else { (size.1 / u, size.0 / u) };
        let [x0, y0, x1, y1] = g.crop;
        let tx = (bw - s * (x1 - x0)) / 2.0 - s * x0;
        let ty = (bh - s * (y1 - y0)) / 2.0 - s * y0;
        let m = [s, 0.0, 0.0, s, tx, ty];
        let media = [0.0, 0.0, bw, bh];
        e.set.push((b"MediaBox".to_vec(), Obj::nums(&media)));
        e.remove.push(b"CropBox".to_vec());
        for k in [&b"TrimBox"[..], b"BleedBox", b"ArtBox"] {
            if let Some(b) = page_box(&doc, page, k) {
                e.set.push((k.to_vec(), Obj::nums(&intersect(apply_rect(&m, b), media))));
            }
        }
        e.transform = Some(m);
    }
    let plan = whole(&doc);
    run_x_out(vec![doc], plan, CatalogFrom::Full(0), extras, out, opts, output, progress)
}

/// The order of pages on an n-up sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NUpOrder {
    /// Left to right, then down.
    #[default]
    Across,
    /// Top to bottom, then right.
    Down,
    /// Right to left, then down (right-to-left documents).
    AcrossRtl,
}

/// An n-up layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NUp {
    pub cols: usize,
    pub rows: usize,
    /// Sheet size in points (width, height).
    pub sheet: (f64, f64),
    /// Around the cells, and between them, points.
    pub margin: f64,
    pub gutter: f64,
    pub order: NUpOrder,
    /// A thin frame around each page.
    pub frame: bool,
}

impl NUp {
    /// 2, 4, 6, 9 (or 16) pages per sheet of `paper` (portrait size): 2-up
    /// on landscape sheets, the others on portrait sheets.
    pub fn preset(n: usize, paper: (f64, f64)) -> Self {
        let (w, h) = (paper.0.min(paper.1), paper.0.max(paper.1));
        let (cols, rows, sheet) = match n {
            0..=2 => (2, 1, (h, w)),
            3 | 4 => (2, 2, (w, h)),
            5 | 6 => (2, 3, (w, h)),
            7..=9 => (3, 3, (w, h)),
            _ => (4, 4, (w, h)),
        };
        Self { cols, rows, sheet, margin: 18.0, gutter: 9.0, order: NUpOrder::Across, frame: false }
    }
}

/// A Form XObject of page `page` of document `doc_index` (`doc`): its
/// content, resources and group, its crop box as bounding box.
pub(crate) fn page_form(extras: &mut Extras, doc: &Doc, doc_index: usize, page: usize) -> Option<usize> {
    let g = PageGeometry::of(doc, page)?;
    let pages = doc.pdf().pages();
    let data = pages.get(page)?.page_stream().map(<[u8]>::to_vec).unwrap_or_default();
    let attr = |k: &str| Obj::PageAttr { doc: doc_index, page, key: k.as_bytes().to_vec() };
    let dict = vec![
        (b"Type".to_vec(), Obj::name("XObject")),
        (b"Subtype".to_vec(), Obj::name("Form")),
        (b"BBox".to_vec(), Obj::nums(&g.crop)),
        (b"Resources".to_vec(), attr("Resources")),
        (b"Group".to_vec(), attr("Group")),
    ];
    Some(extras.add(Body::flate(dict, &data)))
}

/// `pages` of `doc` placed `layout.cols` x `layout.rows` on new sheets
/// (each page scaled to fit its cell, as shown). Bookmarks lead to the
/// sheets; annotations are not carried over.
pub fn n_up(doc: Doc, pages: &[usize], layout: &NUp, out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    legacy(n_up_out(doc, pages, layout, out, opts, &Output::default(), progress), out)
}

/// [`n_up`] writing the file as `output` says.
pub fn n_up_out(doc: Doc, pages: &[usize], layout: &NUp, out: &Path, opts: &Options, output: &Output, progress: &Progress) -> Result<Outcome, ProcessError> {
    check(&doc, pages)?;
    let per = (layout.cols * layout.rows).max(1);
    let (sw, sh) = layout.sheet;
    let cw = ((sw - 2.0 * layout.margin - (layout.cols as f64 - 1.0) * layout.gutter) / layout.cols as f64).max(1.0);
    let ch = ((sh - 2.0 * layout.margin - (layout.rows as f64 - 1.0) * layout.gutter) / layout.rows as f64).max(1.0);
    let mut extras = Extras::default();
    let mut plan = Vec::new();
    for (k, chunk) in pages.chunks(per).enumerate() {
        let mut content = Vec::new();
        let mut xobjects = Vec::new();
        for (slot, &p) in chunk.iter().enumerate() {
            let Some(g) = PageGeometry::of(&doc, p) else { continue };
            let Some(form) = page_form(&mut extras, &doc, 0, p) else { continue };
            let (col, row) = match layout.order {
                NUpOrder::Across => (slot % layout.cols, slot / layout.cols),
                NUpOrder::AcrossRtl => (layout.cols - 1 - slot % layout.cols, slot / layout.cols),
                NUpOrder::Down => (slot / layout.rows, slot % layout.rows),
            };
            let cx = layout.margin + col as f64 * (cw + layout.gutter);
            let cy = sh - layout.margin - (row as f64 + 1.0) * ch - row as f64 * layout.gutter;
            let (w, h) = g.size();
            let s = (cw / w).min(ch / h);
            let ox = cx + (cw - s * w) / 2.0;
            let oy = cy + (ch - s * h) / 2.0;
            let m = multiply(&g.to_shown_up(), &[s, 0.0, 0.0, s, ox, oy]);
            let name = format!("P{slot}");
            let mut line = b"q ".to_vec();
            for v in m {
                crate::writer::extras::num(&mut line, v);
                line.push(b' ');
            }
            line.extend_from_slice(format!("cm /{name} Do Q\n").as_bytes());
            if layout.frame {
                line.extend_from_slice(format!("q 0.5 w 0.6 G {ox:.3} {oy:.3} {:.3} {:.3} re S Q\n", s * w, s * h).as_bytes());
            }
            content.extend_from_slice(&line);
            xobjects.push((name.into_bytes(), Obj::Ref(form)));
        }
        let c = extras.add(Body::flate(Vec::new(), &content));
        let dict = vec![
            (b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, sw, sh])),
            (b"Resources".to_vec(), Obj::Dict(vec![(b"XObject".to_vec(), Obj::Dict(xobjects))])),
            (b"Contents".to_vec(), Obj::Ref(c)),
        ];
        let i = plan.len();
        plan.push(OutPage { doc: 0, page: chunk[0], rotate: None });
        let _ = k;
        extras.page(i).synthetic = Some(Synthetic { dict, stands_for: chunk.iter().map(|&p| (0, p)).collect() });
    }
    run_x_out(vec![doc], plan, CatalogFrom::Base(0), extras, out, opts, output, progress)
}

/// The size of inserted blank pages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlankSize {
    /// As the page before (the first page for pages inserted at the start).
    LikeNeighbour,
    /// Width and height, points.
    Custom(f64, f64),
}

/// A blank page made by a tool (backed by plan page `page` of `doc`).
pub(crate) fn blank_page(extras: &mut Extras, at: usize, size: (f64, f64)) {
    extras.page(at).synthetic = Some(Synthetic {
        dict: vec![(b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, size.0, size.1])), (b"Resources".to_vec(), Obj::Dict(Vec::new()))],
        stands_for: Vec::new(),
    });
}

/// `doc` with `count` blank pages inserted before each page of `before`
/// (0-based; the page count appends).
pub fn insert_blank_pages(
    doc: Doc,
    before: &[usize],
    count: usize,
    size: BlankSize,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, EditError> {
    legacy(insert_blank_pages_out(doc, before, count, size, out, opts, &Output::default(), progress), out)
}

/// [`insert_blank_pages`] writing the file as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn insert_blank_pages_out(
    doc: Doc,
    before: &[usize],
    count: usize,
    size: BlankSize,
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<Outcome, ProcessError> {
    let n = doc.page_count();
    if let Some(&b) = before.iter().find(|&&b| b > n) {
        return Err(EditError::PageOutOfRange { page: b, count: n }.into());
    }
    if before.is_empty() || count == 0 {
        return Err(EditError::NoPages.into());
    }
    let mut extras = Extras::default();
    let mut plan = Vec::new();
    for page in 0..=n {
        for _ in 0..before.iter().filter(|&&b| b == page).count() * count {
            let neighbour = page.saturating_sub(1).min(n - 1);
            let sz = match size {
                BlankSize::Custom(w, h) => (w, h),
                BlankSize::LikeNeighbour => PageGeometry::of(&doc, neighbour).map_or(crate::boxes::paper::A4, |g| g.size()),
            };
            blank_page(&mut extras, plan.len(), sz);
            plan.push(OutPage { doc: 0, page: neighbour, rotate: None });
        }
        if page < n {
            plan.push(OutPage { doc: 0, page, rotate: None });
        }
    }
    run_x_out(vec![doc], plan, CatalogFrom::Base(0), extras, out, opts, output, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_space_follows_the_rotation() {
        let g = |rotate| PageGeometry { media: [0.0, 0.0, 200.0, 100.0], crop: [0.0, 0.0, 200.0, 100.0], rotate, user_unit: 1.0 };
        // The user-space top left corner (0, 100) as shown.
        let top_left = [0.0, 90.0, 10.0, 100.0];
        assert_eq!(g(0).user_to_shown(top_left), [0.0, 0.0, 10.0, 10.0]);
        // Turned clockwise: the top left corner is at the top right.
        assert_eq!(g(90).user_to_shown(top_left), [90.0, 0.0, 100.0, 10.0]);
        assert_eq!(g(180).user_to_shown(top_left), [190.0, 90.0, 200.0, 100.0]);
        assert_eq!(g(270).user_to_shown(top_left), [0.0, 190.0, 10.0, 200.0]);
        for r in [0, 90, 180, 270] {
            let back = g(r).shown_to_user(g(r).user_to_shown([20.0, 30.0, 50.0, 70.0]));
            assert!(back.iter().zip([20.0, 30.0, 50.0, 70.0]).all(|(a, b)| (a - b).abs() < 1e-9), "{r}: {back:?}");
        }
        let m = [2.0, 0.0, 0.0, 3.0, 5.0, 7.0];
        let i = multiply(&m, &invert(&m));
        assert!((i[0] - 1.0).abs() < 1e-12 && i[4].abs() < 1e-12);
        // Margins as shown on a turned page: the top margin is at the
        // user-space left (x0) edge.
        let u = resolve_box(&g(90), PageBox::Crop, BoxSpec::Margins { top: 10.0, right: 0.0, bottom: 0.0, left: 0.0 }).unwrap();
        assert_eq!(u, [10.0, 0.0, 200.0, 100.0]);
    }
}
