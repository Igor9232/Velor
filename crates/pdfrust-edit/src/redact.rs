//! True redaction: what lies under a redaction area is removed from the
//! file, not covered.
//!
//! The areas come from the document's /Redact annotations (their
//! /QuadPoints, else their /Rect) and from the caller, in default user space
//! of their page. On each page with areas the content is interpreted and
//! rewritten (`content.rs`):
//!
//! * text: every glyph whose box touches an area is removed from its string
//!   (Tj, TJ, ', "; simple, Type 3 and composite fonts, horizontal and
//!   vertical writing, every render mode, invisible OCR text included); the
//!   advance it had is put back as a TJ adjustment, so that the text around
//!   it does not move. Marked content around removed content loses its
//!   /ActualText, /Alt and /E, as do the structure elements holding it;
//! * paths: a path painted entirely inside an area is not painted (a clip it
//!   sets stays); one partly inside is painted under a clip that excludes the
//!   areas;
//! * images (also inline images, soft masks, stencil and explicit masks):
//!   the samples under the areas are overwritten in the image data, which is
//!   written anew (decoded, blanked, Flate-compressed raw samples); an image
//!   used elsewhere too is copied for this use;
//! * form XObjects are rewritten the same way (a copy for this use, the
//!   original stays for other uses); so are soft-mask groups of graphics
//!   states;
//! * shadings painted with `sh` are painted under a clip that excludes the
//!   areas;
//! * annotations touching an area go (with their pop-ups and replies), as do
//!   links; form fields shown there lose their values; the /Redact
//!   annotations themselves go;
//! * the redaction marks (fill colour, overlay text) are drawn as ordinary
//!   page content;
//! * the pages' thumbnails, /PieceInfo and /Metadata, and those of rewritten
//!   XObjects, go.
//!
//! Whatever cannot be rewritten with certainty is removed instead (fail
//! safe), and the page is flagged; with [`Rasterize::WhenUnsafe`] such pages
//! are then replaced by an image of themselves in which the areas are
//! painted over in the pixels ([`Rasterize::Always`]: every redacted page).
//! [`RedactReport::notices`] says what was removed that way.
//!
//! The output is always a complete rewrite (`redact/model.rs`): only
//! objects still reachable are written, so earlier revisions, unreferenced
//! objects and the input's object streams are all gone.

pub(crate) mod model;

use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;

use hayro_font::{CMapResolverFn, Font, FontCache, FontQuery, FontResolverFn, StandardFont};
use hayro_syntax::object::stream::{ImageColorSpace, ImageDecodeParams};
use hayro_syntax::object::{Dict as HDict, FromBytes, Stream};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::content::{self, Op};
use crate::source::Doc;
use crate::{EditError, Options, Outcome, Progress};
use model::{Dict, Model, Obj};

// ------------------------------------------------------------------- API

/// One redaction area.
#[derive(Debug, Clone, PartialEq)]
pub struct Area {
    /// 0-based page.
    pub page: usize,
    /// x0, y0, x1, y1 in default user space of the page (the space of
    /// annotation rectangles: before /Rotate, not scaled by /UserUnit).
    pub rect: [f64; 4],
    /// Colour of the mark drawn over the area (RGB, 0..1); `None`: the
    /// default of [`RedactOptions::fill`]. An area from a /Redact annotation
    /// gets the annotation's /IC.
    pub fill: Option<[f32; 3]>,
    /// Text drawn in the mark; `None`: [`RedactOptions::overlay_text`].
    pub overlay: Option<String>,
}

impl Area {
    pub fn new(page: usize, rect: [f64; 4]) -> Self {
        Self { page, rect, fill: None, overlay: None }
    }
}

/// A /Redact annotation waiting to be applied.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRedaction {
    pub page: usize,
    /// Its areas (one per quadrilateral, else its /Rect).
    pub rects: Vec<[f64; 4]>,
    /// /IC (`None`: no fill: nothing is drawn over the area).
    pub fill: Option<[f32; 3]>,
    pub overlay: Option<String>,
}

/// When pages are replaced by an image of themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rasterize {
    /// Never: what cannot be rewritten with certainty is removed.
    Never,
    /// Pages on which something could not be rewritten with certainty
    /// (see [`RedactReport::notices`]).
    #[default]
    WhenUnsafe,
    /// Every page with a redaction area.
    Always,
}

/// What to redact and how.
#[derive(Debug, Clone)]
pub struct RedactOptions {
    /// Areas given by the caller.
    pub areas: Vec<Area>,
    /// Also apply the document's /Redact annotations (they are removed).
    pub apply_annotations: bool,
    /// Default colour of the marks (RGB 0..1); `None`: no mark.
    pub fill: Option<[f32; 3]>,
    /// Default overlay text of the marks.
    pub overlay_text: Option<String>,
    pub rasterize: Rasterize,
    /// Resolution of rasterized pages.
    pub dpi: f32,
    /// Also sanitize the document (see [`crate::sanitize`]).
    pub sanitize: Option<crate::sanitize::SanitizeOptions>,
}

impl Default for RedactOptions {
    fn default() -> Self {
        Self {
            areas: Vec::new(),
            apply_annotations: true,
            fill: Some([0.0, 0.0, 0.0]),
            overlay_text: None,
            rasterize: Rasterize::WhenUnsafe,
            dpi: 150.0,
            sanitize: None,
        }
    }
}

/// What a redaction did.
#[derive(Debug, Clone, Default)]
pub struct RedactReport {
    /// Pages that had areas (0-based).
    pub pages: Vec<usize>,
    /// Areas applied.
    pub areas: usize,
    /// /Redact annotations applied (and removed).
    pub annotations_applied: usize,
    pub glyphs_removed: usize,
    pub paths_removed: usize,
    pub paths_clipped: usize,
    /// Images whose samples were overwritten (masks counted on their own).
    pub images_redacted: usize,
    /// Images removed because they could not be decoded.
    pub images_removed: usize,
    pub shadings_clipped: usize,
    /// Form XObjects rewritten (copies made for one use).
    pub forms_rewritten: usize,
    /// Annotations removed (pop-ups and replies included, not the /Redact
    /// annotations).
    pub annotations_removed: usize,
    /// Form fields whose value was removed.
    pub fields_cleared: usize,
    /// Structure elements that lost /ActualText, /Alt or /E.
    pub structure_texts_removed: usize,
    /// Pages replaced by an image (0-based).
    pub rasterized: Vec<usize>,
    /// Fail-safe removals and other things the user should know.
    pub notices: Vec<String>,
    pub sanitize: Option<crate::sanitize::SanitizeReport>,
}

/// The result of [`redact`].
#[derive(Debug, Clone)]
pub struct RedactOutcome {
    pub outcome: Outcome,
    pub report: RedactReport,
}

/// The /Redact annotations of `doc`.
pub fn pending(doc: &Doc) -> Vec<PendingRedaction> {
    let m = Model::load(doc);
    let mut out = Vec::new();
    for page in 0..m.pages.len() {
        for (_, d) in page_annots(&m, page) {
            if d.name(b"Subtype") == Some(b"Redact") {
                out.push(pending_of(&m, page, &d));
            }
        }
    }
    out
}

/// Redact `src` into `out` (see the module documentation).
pub fn redact(src: &Path, out: &Path, opts: &RedactOptions, base: &Options, progress: &Progress) -> Result<RedactOutcome, EditError> {
    redact_doc(Doc::open_with(src, base.password())?, out, opts, base, progress)
}

/// [`redact`] of a document opened already (it is closed before `out`
/// replaces a file, so `out` may be the document itself).
pub fn redact_doc(doc: Doc, out: &Path, opts: &RedactOptions, base: &Options, progress: &Progress) -> Result<RedactOutcome, EditError> {
    crate::legacy(redact_doc_out(doc, out, opts, base, &crate::Output::default(), progress), out)
}

/// [`redact_doc`] writing the file as `output` says: [`crate::OutputSecurity::Keep`]
/// encrypts it again as the input is (same handler, passwords and
/// permissions), or with other settings, optimized, linearized. The
/// redaction is done on the decrypted content and the whole file is
/// written anew from it (nothing of the input's revisions is kept), then
/// encrypted.
pub fn redact_doc_out(
    doc: Doc,
    out: &Path,
    opts: &RedactOptions,
    base: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<RedactOutcome, crate::ProcessError> {
    if doc.is_restricted() {
        return Err(EditError::Restricted(doc.path().to_path_buf()).into());
    }
    for a in &opts.areas {
        if a.page >= doc.page_count() {
            return Err(EditError::PageOutOfRange { page: a.page, count: doc.page_count() }.into());
        }
    }
    let enc = crate::encrypt::encryptor(&output.security, &[&doc], base).map_err(crate::ProcessError::Encryption)?;
    let encrypt_again = enc.is_some();
    let in_place = crate::same_file(doc.path(), out);
    let (bytes, report, signed, encrypted, pages) = {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut m = Model::load(&doc);
            let report = apply(&mut m, opts, progress)?;
            Ok::<_, EditError>((m.to_bytes(base.classic), report))
        }));
        let (bytes, report) = match r {
            Ok(r) => r?,
            Err(_) => return Err(EditError::Unreadable(doc.path().to_path_buf()).into()),
        };
        (bytes, report, doc.is_signed(), doc.is_encrypted(), doc.page_count())
    };
    let bytes = finish_out(bytes, output, enc, base.classic, out)?;
    let written = write_file(&bytes, out)?;
    drop(doc);
    crate::commit(&written, out, in_place)?;
    Ok(RedactOutcome {
        outcome: Outcome {
            files: vec![out.to_path_buf()],
            pages,
            bytes: bytes.len() as u64,
            decrypted: encrypted && !encrypt_again,
            signatures_removed: signed,
        },
        report,
    })
}

/// The plain file `bytes` (written anew by a model) processed as `output`
/// says: encrypted with `enc`, optimized, linearized. Unchanged with the
/// default output.
pub(crate) fn finish_out(
    bytes: Vec<u8>,
    output: &crate::Output,
    enc: Option<std::sync::Arc<crate::encrypt::Encryptor>>,
    classic: bool,
    out: &Path,
) -> Result<Vec<u8>, EditError> {
    if enc.is_none() && output.optimize.is_none() && !output.linearize {
        return Ok(bytes);
    }
    crate::optimize::finish(bytes, output, enc, classic)
        .map(|(data, _)| data)
        .map_err(|e| EditError::Write { path: out.to_path_buf(), error: std::io::Error::other(e) })
}

/// Write `bytes` into a new temporary file next to `out`, flushed to disk.
pub(crate) fn write_file(bytes: &[u8], out: &Path) -> Result<std::path::PathBuf, EditError> {
    use std::io::Write;
    let werr = |error: std::io::Error| EditError::Write { path: out.to_path_buf(), error };
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let (tmp, file) = crate::temp_file(out).map_err(werr)?;
    let r = (|| {
        let mut w = BufWriter::with_capacity(1 << 20, file);
        w.write_all(bytes)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(werr(e));
    }
    Ok(tmp)
}

/// Apply redactions (and the sanitizing asked for) to a model.
pub(crate) fn apply(m: &mut Model<'_>, opts: &RedactOptions, progress: &Progress) -> Result<RedactReport, EditError> {
    let mut report = RedactReport::default();
    let n = m.pages.len();
    progress.set_total(n);
    // Areas per page; the /Redact annotations applied.
    let mut areas: Vec<Vec<Area>> = vec![Vec::new(); n];
    for a in &opts.areas {
        areas[a.page].push(a.clone());
    }
    let mut redact_annots: FxHashSet<u32> = FxHashSet::default();
    if opts.apply_annotations {
        for (page, list) in areas.iter_mut().enumerate() {
            for (id, d) in page_annots(m, page) {
                if d.name(b"Subtype") != Some(b"Redact") {
                    continue;
                }
                let p = pending_of(m, page, &d);
                for (i, r) in p.rects.iter().enumerate() {
                    list.push(Area {
                        page,
                        rect: *r,
                        fill: p.fill.or(Some([-1.0, -1.0, -1.0])),
                        overlay: if i == 0 { p.overlay.clone() } else { None },
                    });
                }
                if let Some(id) = id {
                    redact_annots.insert(id);
                }
                report.annotations_applied += 1;
            }
        }
    }
    let fonts = FontCache::new();
    let mut eng = Engine::new(m, &fonts);
    let mut dirty_pages: Vec<(usize, FxHashSet<i64>, bool)> = Vec::new();
    let mut unsafe_pages = Vec::new();
    for page in 0..n {
        if !areas[page].is_empty() {
            let regions: Vec<R> = areas[page].iter().filter_map(|a| R::new(a.rect)).collect();
            report.pages.push(page);
            report.areas += areas[page].len();
            eng.cfg = Cfg { regions, ..Cfg::default() };
            eng.fill = opts.fill.unwrap_or([0.0, 0.0, 0.0]);
            eng.unsafe_here = false;
            let marks = marks(&areas[page], opts);
            let dirty = eng.redact_page(page, &marks, &redact_annots);
            if eng.unsafe_here {
                unsafe_pages.push(page);
            }
            dirty_pages.push((page, dirty, false));
        }
        if !progress.step() {
            return Err(EditError::Cancelled);
        }
    }
    let stats = std::mem::take(&mut eng.stats);
    let mut notices = std::mem::take(&mut eng.notices);
    drop(eng);
    // Redact annotations on pages without areas of their own (empty
    // ones) go too.
    for id in &redact_annots {
        remove_annotation(m, *id, &mut 0);
    }
    report.glyphs_removed = stats.glyphs;
    report.paths_removed = stats.paths_removed;
    report.paths_clipped = stats.paths_clipped;
    report.images_redacted = stats.images;
    report.images_removed = stats.images_removed;
    report.shadings_clipped = stats.shadings;
    report.forms_rewritten = stats.forms;
    report.annotations_removed = stats.annots;
    report.fields_cleared = stats.fields;

    // Rasterize what has to be.
    let raster: Vec<usize> = match opts.rasterize {
        Rasterize::Never => Vec::new(),
        Rasterize::WhenUnsafe => unsafe_pages.clone(),
        Rasterize::Always => report.pages.clone(),
    };
    if !raster.is_empty() {
        let bytes = m.to_bytes(true);
        for &page in &raster {
            let marks = marks(&areas[page], opts);
            match rasterize_page(m, &bytes, page, &marks, opts.dpi) {
                Ok(()) => {
                    report.rasterized.push(page);
                    if let Some(d) = dirty_pages.iter_mut().find(|d| d.0 == page) {
                        d.2 = true;
                    }
                }
                Err(why) => notices.push(format!("Page {}: could not be rasterized ({why}); content that could not be rewritten was removed.", page + 1)),
            }
        }
    } else if !unsafe_pages.is_empty() {
        let list: Vec<String> = unsafe_pages.iter().map(|p| (p + 1).to_string()).collect();
        notices.push(format!("Pages {}: some content could not be rewritten and was removed (rasterizing is off).", list.join(", ")));
    }
    report.structure_texts_removed = strip_structure_texts(m, &dirty_pages);
    cleanup_arrays(m);
    drop_signatures(m);
    report.notices = notices;
    if let Some(s) = &opts.sanitize {
        report.sanitize = Some(crate::sanitize::apply_model(m, s));
    }
    Ok(report)
}

/// A redaction mark: where, colour (`None`: none), text.
#[derive(Debug, Clone)]
pub(crate) struct Mark {
    rect: R,
    fill: Option<[f32; 3]>,
    overlay: Option<String>,
}

fn marks(areas: &[Area], opts: &RedactOptions) -> Vec<Mark> {
    areas
        .iter()
        .filter_map(|a| {
            let rect = R::new(a.rect)?;
            // [-1, -1, -1]: a /Redact annotation without /IC: no fill.
            let fill = match a.fill {
                Some([r, _, _]) if r < 0.0 => None,
                Some(c) => Some(c),
                None => opts.fill,
            };
            Some(Mark { rect, fill, overlay: a.overlay.clone().or_else(|| opts.overlay_text.clone()) })
        })
        .collect()
}

// --------------------------------------------------------------- geometry

pub(crate) type M = [f64; 6];
pub(crate) const IDENTITY: M = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `a` then `b` (PDF's row-vector order: a point is mapped by `a` first).
pub(crate) fn mul(a: &M, b: &M) -> M {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

pub(crate) fn apply_m(m: &M, x: f64, y: f64) -> (f64, f64) {
    (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
}

pub(crate) fn invert(m: &M) -> Option<M> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * d)])
}

/// An axis-aligned rectangle (x0 <= x1, y0 <= y1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct R {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl R {
    pub fn new(r: [f64; 4]) -> Option<R> {
        if !r.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(R { x0: r[0].min(r[2]), y0: r[1].min(r[3]), x1: r[0].max(r[2]), y1: r[1].max(r[3]) })
    }

    pub fn empty() -> R {
        R { x0: f64::INFINITY, y0: f64::INFINITY, x1: f64::NEG_INFINITY, y1: f64::NEG_INFINITY }
    }

    pub fn is_empty(&self) -> bool {
        !(self.x0 <= self.x1 && self.y0 <= self.y1)
    }

    pub fn add(&mut self, x: f64, y: f64) {
        self.x0 = self.x0.min(x);
        self.y0 = self.y0.min(y);
        self.x1 = self.x1.max(x);
        self.y1 = self.y1.max(y);
    }

    pub fn union(&self, o: &R) -> R {
        R { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }

    pub fn grow(&self, d: f64) -> R {
        R { x0: self.x0 - d, y0: self.y0 - d, x1: self.x1 + d, y1: self.y1 + d }
    }

    /// Whether the two share area; a box without area (a line or a point)
    /// counts when it touches `o` at all.
    pub fn touches(&self, o: &R) -> bool {
        if self.is_empty() || o.is_empty() {
            return false;
        }
        let flat = self.x0 == self.x1 || self.y0 == self.y1;
        if flat {
            self.x0 <= o.x1 && self.x1 >= o.x0 && self.y0 <= o.y1 && self.y1 >= o.y0
        } else {
            self.x0 < o.x1 && self.x1 > o.x0 && self.y0 < o.y1 && self.y1 > o.y0
        }
    }

    pub fn inside(&self, o: &R) -> bool {
        !self.is_empty() && self.x0 >= o.x0 && self.x1 <= o.x1 && self.y0 >= o.y0 && self.y1 <= o.y1
    }

    /// The bounding box of this rectangle mapped by `m`.
    pub fn map(&self, m: &M) -> R {
        let mut r = R::empty();
        for (x, y) in [(self.x0, self.y0), (self.x1, self.y0), (self.x0, self.y1), (self.x1, self.y1)] {
            let (a, b) = apply_m(m, x, y);
            r.add(a, b);
        }
        r
    }

    pub fn arr(&self) -> [f64; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
}

pub(crate) fn num_arr(m: &Model<'_>, o: Option<&Obj>) -> Option<Vec<f64>> {
    let a = m.resolve_arr(o?)?;
    a.iter().map(|v| m.resolve(v).as_f64()).collect()
}

pub(crate) fn matrix_of(m: &Model<'_>, o: Option<&Obj>) -> M {
    match num_arr(m, o) {
        Some(v) if v.len() == 6 => [v[0], v[1], v[2], v[3], v[4], v[5]],
        _ => IDENTITY,
    }
}

pub(crate) fn rect_of(m: &Model<'_>, o: Option<&Obj>) -> Option<R> {
    match num_arr(m, o) {
        Some(v) if v.len() == 4 => R::new([v[0], v[1], v[2], v[3]]),
        _ => None,
    }
}

// ------------------------------------------------------------ annotations

/// The page's annotations: (object, dictionary).
pub(crate) fn page_annots(m: &Model<'_>, page: usize) -> Vec<(Option<u32>, Dict)> {
    let Some(pd) = m.page_dict(page) else { return Vec::new() };
    let Some(arr) = pd.get(b"Annots").and_then(|a| m.resolve_arr(a)) else { return Vec::new() };
    arr.iter()
        .filter_map(|o| match o {
            Obj::Ref(r) => m.dict(*r).map(|d| (Some(*r), d.clone())),
            Obj::Dict(d) => Some((None, d.clone())),
            _ => None,
        })
        .collect()
}

fn pending_of(m: &Model<'_>, page: usize, d: &Dict) -> PendingRedaction {
    let mut rects = Vec::new();
    if let Some(q) = num_arr(m, d.get(b"QuadPoints")) {
        for c in q.chunks_exact(8) {
            let mut r = R::empty();
            for p in c.chunks_exact(2) {
                r.add(p[0], p[1]);
            }
            if !r.is_empty() {
                rects.push(r.arr());
            }
        }
    }
    if rects.is_empty() {
        if let Some(r) = rect_of(m, d.get(b"Rect")) {
            rects.push(r.arr());
        }
    }
    let fill = num_arr(m, d.get(b"IC")).and_then(|c| color_of(&c));
    let overlay = d.get(b"OverlayText").map(|o| m.resolve(o)).and_then(|o| match o {
        Obj::Str(s) => Some(text_string(s)),
        _ => None,
    });
    PendingRedaction { page, rects, fill, overlay }
}

/// A colour array (gray, RGB or CMYK) as RGB.
fn color_of(c: &[f64]) -> Option<[f32; 3]> {
    let f = |v: f64| v.clamp(0.0, 1.0) as f32;
    match c.len() {
        1 => Some([f(c[0]); 3]),
        3 => Some([f(c[0]), f(c[1]), f(c[2])]),
        4 => {
            let k = c[3];
            Some([f((1.0 - c[0]) * (1.0 - k)), f((1.0 - c[1]) * (1.0 - k)), f((1.0 - c[2]) * (1.0 - k))])
        }
        _ => None,
    }
}

/// A PDF text string (UTF-16BE with a byte-order mark, UTF-8 with one, or
/// PDFDocEncoding read as Latin-1).
pub(crate) fn text_string(s: &[u8]) -> String {
    if s.starts_with(&[0xFE, 0xFF]) {
        let u: Vec<u16> = s[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u);
    }
    if s.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&s[3..]).into_owned();
    }
    s.iter().map(|&b| b as char).collect()
}

/// The annotation's area on the page: its /Rect (and quadrilaterals).
pub(crate) fn annot_rect(m: &Model<'_>, d: &Dict) -> Option<R> {
    let mut r = rect_of(m, d.get(b"Rect"))?;
    if let Some(q) = num_arr(m, d.get(b"QuadPoints")) {
        for p in q.chunks_exact(2) {
            r.add(p[0], p[1]);
        }
    }
    Some(r)
}

/// Delete annotation `id` with its pop-up; `count` counts what went.
pub(crate) fn remove_annotation(m: &mut Model<'_>, id: u32, count: &mut usize) {
    let Some(d) = m.dict(id).cloned() else { return };
    if let Some(p) = d.get(b"Popup").and_then(Obj::as_ref_id) {
        if m.is_live(p) {
            m.delete(p);
            *count += 1;
        }
    }
    m.delete(id);
    *count += 1;
}

/// Annotations (on any page) that reply to one of `ids`, transitively.
pub(crate) fn replies(m: &Model<'_>, ids: &FxHashSet<u32>) -> Vec<u32> {
    let mut all: Vec<(u32, u32)> = Vec::new();
    for page in 0..m.pages.len() {
        for (id, d) in page_annots(m, page) {
            if let (Some(id), Some(irt)) = (id, d.get(b"IRT").and_then(Obj::as_ref_id)) {
                all.push((id, irt));
            }
        }
    }
    let mut gone: FxHashSet<u32> = ids.clone();
    let mut out = Vec::new();
    loop {
        let mut more = false;
        for &(id, irt) in &all {
            if gone.contains(&irt) && gone.insert(id) {
                out.push(id);
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    out
}

/// After objects were deleted: references to them leave the arrays that
/// list annotations, form fields and structure kids.
pub(crate) fn cleanup_arrays(m: &mut Model<'_>) {
    fn clean(m: &Model<'_>, a: &[Obj]) -> Option<Vec<Obj>> {
        let keep: Vec<Obj> = a.iter().filter(|o| !matches!(o, Obj::Ref(r) if !m.is_live(*r))).cloned().collect();
        (keep.len() != a.len()).then_some(keep)
    }
    let ids: Vec<u32> = (1..m.items.len() as u32).filter(|&i| m.is_live(i)).collect();
    for id in ids {
        let Some(d) = m.dict(id) else { continue };
        let mut changes: Vec<(&'static [u8], Obj)> = Vec::new();
        for key in [&b"Annots"[..], b"Kids", b"Fields", b"CO"] {
            match d.get(key) {
                Some(Obj::Arr(a)) => {
                    if let Some(k) = clean(m, a) {
                        changes.push((key, Obj::Arr(k)));
                    }
                }
                Some(Obj::Ref(r)) if !m.is_live(*r) => changes.push((key, Obj::Arr(Vec::new()))),
                _ => {}
            }
        }
        // Structure kids: object references to deleted annotations.
        if let Some(Obj::Arr(k)) = d.get(b"K") {
            let keep: Vec<Obj> = k
                .iter()
                .filter(|o| match o {
                    Obj::Ref(r) => m.is_live(*r),
                    Obj::Dict(od) => !matches!(od.get(b"Obj"), Some(Obj::Ref(r)) if !m.is_live(*r)),
                    _ => true,
                })
                .cloned()
                .collect();
            if keep.len() != k.len() {
                changes.push((b"K", Obj::Arr(keep)));
            }
        }
        if changes.is_empty() {
            continue;
        }
        let d = m.dict_mut(id).unwrap();
        for (k, v) in changes {
            d.set(k, v);
        }
    }
    // Arrays that are objects of their own (an /Annots array, /Fields).
    let ids: Vec<u32> = (1..m.items.len() as u32).filter(|&i| matches!(m.get(i), Some(Obj::Arr(_)))).collect();
    for id in ids {
        if let Some(Obj::Arr(a)) = m.get(id) {
            if a.iter().any(|o| matches!(o, Obj::Ref(r) if !m.is_live(*r))) {
                if let Some(k) = clean(m, a) {
                    *m.get_mut(id).unwrap() = Obj::Arr(k);
                }
            }
        }
    }
}

/// A rewrite breaks every signature: the signature values (with the
/// signer's name, reason, location and date) and the permissions that
/// rely on them go.
pub(crate) fn drop_signatures(m: &mut Model<'_>) {
    m.catalog_mut().remove(b"Perms");
    let ids: Vec<u32> = (1..m.items.len() as u32).collect();
    for id in ids {
        let Some(d) = m.dict(id) else { continue };
        let is_sig_field = d.name(b"FT") == Some(b"Sig");
        if is_sig_field && d.contains(b"V") {
            if let Some(v) = d.get(b"V").and_then(Obj::as_ref_id) {
                m.delete(v);
            }
            m.dict_mut(id).unwrap().remove(b"V");
        }
    }
    let form = m.catalog().get(b"AcroForm").cloned();
    match form {
        Some(Obj::Ref(r)) => {
            if let Some(f) = m.dict_mut(r) {
                f.remove(b"SigFlags");
            }
        }
        Some(Obj::Dict(mut f)) => {
            f.remove(b"SigFlags");
            m.catalog_mut().set(b"AcroForm", Obj::Dict(f));
        }
        _ => {}
    }
}

// ------------------------------------------------------------ structure

/// Remove /ActualText, /Alt and /E of the structure elements that hold
/// marked content that was changed (and of the elements above them). Each
/// entry: page, its changed MCIDs, whether all of its content changed.
fn strip_structure_texts(m: &mut Model<'_>, pages: &[(usize, FxHashSet<i64>, bool)]) -> usize {
    let mut by_page: FxHashMap<u32, (&FxHashSet<i64>, bool)> = FxHashMap::default();
    for (p, set, all) in pages {
        if !set.is_empty() || *all {
            by_page.insert(m.pages[*p], (set, *all));
        }
    }
    if by_page.is_empty() {
        return 0;
    }
    let Some(root) = m.catalog().get(b"StructTreeRoot").cloned() else { return 0 };
    let mut hit: FxHashSet<u32> = FxHashSet::default();
    let mut visiting: FxHashSet<u32> = FxHashSet::default();
    fn walk(
        m: &Model<'_>,
        o: &Obj,
        pg: Option<u32>,
        by_page: &FxHashMap<u32, (&FxHashSet<i64>, bool)>,
        path: &mut Vec<u32>,
        hit: &mut FxHashSet<u32>,
        visiting: &mut FxHashSet<u32>,
        depth: u32,
    ) {
        if depth > 256 {
            return;
        }
        let matches = |pg: Option<u32>, mcid: i64| {
            pg.and_then(|p| by_page.get(&p)).is_some_and(|(set, all)| *all || set.contains(&mcid))
        };
        match o {
            Obj::Int(mcid) => {
                if matches(pg, *mcid) {
                    hit.extend(path.iter().copied());
                }
            }
            Obj::Arr(a) => {
                for k in a {
                    walk(m, k, pg, by_page, path, hit, visiting, depth + 1);
                }
            }
            Obj::Dict(d) => {
                let pg = d.get(b"Pg").and_then(Obj::as_ref_id).or(pg);
                if let Some(mcid) = d.get(b"MCID").and_then(Obj::as_f64) {
                    if matches(pg, mcid as i64) {
                        hit.extend(path.iter().copied());
                    }
                } else if let Some(k) = d.get(b"K") {
                    walk(m, k, pg, by_page, path, hit, visiting, depth + 1);
                }
            }
            Obj::Ref(r) => {
                if !visiting.insert(*r) {
                    return;
                }
                let Some(d) = m.dict(*r) else { return };
                // An annotation (OBJR target) or other non-element.
                let elem = d.contains(b"S") || d.name(b"Type") == Some(b"StructElem") || d.name(b"Type") == Some(b"StructTreeRoot");
                if !elem {
                    return;
                }
                let pg = d.get(b"Pg").and_then(Obj::as_ref_id).or(pg);
                path.push(*r);
                if let Some(k) = d.get(b"K") {
                    walk(m, k, pg, by_page, path, hit, visiting, depth + 1);
                }
                path.pop();
            }
            _ => {}
        }
    }
    walk(m, &root, None, &by_page, &mut Vec::new(), &mut hit, &mut visiting, 0);
    let mut n = 0;
    for id in hit {
        if let Some(d) = m.dict_mut(id) {
            let mut any = false;
            for k in [&b"ActualText"[..], b"Alt", b"E"] {
                any |= d.remove(k).is_some();
            }
            n += usize::from(any);
        }
    }
    n
}

// ----------------------------------------------------------------- engine

/// What the content rewriter removes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cfg {
    /// Areas in default user space of the page: everything touching them
    /// goes.
    pub regions: Vec<R>,
    /// Glyphs drawn in render mode 3 (invisible) go.
    pub invisible_text: bool,
    /// Optional content groups and membership dictionaries (model objects)
    /// that are hidden: content marked with them goes.
    pub hidden_oc: FxHashSet<u32>,
    /// Remove the optional-content markers themselves (`/OC .. BDC`, EMC).
    pub strip_oc: bool,
    /// Only what is drawn inside this rectangle (the crop box) stays: text,
    /// paths, forms and shadings entirely outside it go; images reaching
    /// outside it are blanked there (`regions` then hold the outside).
    pub crop: Option<R>,
    /// Change nothing; record what is drawn ([`Engine::probes`]).
    pub probe: bool,
}

impl Cfg {
    fn global(&self) -> bool {
        self.invisible_text || !self.hidden_oc.is_empty() || self.strip_oc || self.crop.is_some() || self.probe
    }

    fn any(&self) -> bool {
        !self.regions.is_empty() || self.global()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Stats {
    pub glyphs: usize,
    pub invisible_glyphs: usize,
    pub hidden_items: usize,
    pub paths_removed: usize,
    pub paths_clipped: usize,
    pub images: usize,
    pub images_removed: usize,
    pub shadings: usize,
    pub forms: usize,
    pub annots: usize,
    pub fields: usize,
}

#[derive(Clone)]
struct FontInfo<'a> {
    font: Option<Font<'a>>,
    /// Vertical extent of glyphs in glyph space (1000 units).
    desc: f64,
    asc: f64,
}

/// The graphics state the rewriter follows.
#[derive(Clone)]
struct G {
    ctm: M,
    lw: f64,
    /// Fill / stroke colour is a tiling pattern with this resource name.
    fill_pattern: Option<Vec<u8>>,
    stroke_pattern: Option<Vec<u8>>,
    fill_cs_pattern: bool,
    stroke_cs_pattern: bool,
    /// Fill opacity (soft masks count as translucent).
    fill_alpha: f64,
    font: Option<(Option<Vec<u8>>, Option<u32>)>,
    fs: f64,
    tc: f64,
    tw: f64,
    th: f64,
    tl: f64,
    tr: i64,
    rise: f64,
}

impl G {
    fn new(ctm: M) -> Self {
        Self {
            ctm,
            lw: 1.0,
            fill_pattern: None,
            stroke_pattern: None,
            fill_cs_pattern: false,
            stroke_cs_pattern: false,
            fill_alpha: 1.0,
            font: None,
            fs: 0.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            tr: 0,
            rise: 0.0,
        }
    }
}

struct Mc {
    /// Index of its BDC in the output (when it carries text to drop).
    out: Option<usize>,
    has_text: bool,
    dirty: bool,
    hidden: bool,
    strip: bool,
    mcid: Option<i64>,
}

/// The result of rewriting one content stream.
pub(crate) struct Rewritten {
    pub ops: Vec<Op>,
    pub res: Dict,
    pub changed: bool,
    /// MCIDs of marked content that changed.
    pub dirty_mcids: FxHashSet<i64>,
    /// Content after this offset could not be read and was dropped.
    pub truncated: bool,
}

pub(crate) struct Engine<'m, 'a> {
    pub m: &'m mut Model<'a>,
    fonts: &'m FontCache<'a>,
    font_resolver: FontResolverFn,
    cmap_resolver: CMapResolverFn,
    font_info: FxHashMap<u32, FontInfo<'a>>,
    pub cfg: Cfg,
    /// Colour blanked image samples get (where the colour space allows).
    pub fill: [f32; 3],
    pub stats: Stats,
    pub notices: Vec<String>,
    /// Something on the current page could not be rewritten with certainty.
    pub unsafe_here: bool,
    page_no: usize,
    form_stack: Vec<u32>,
    form_cache: FxHashMap<u32, Option<u32>>,
    /// With [`Cfg::probe`]: what was drawn, in order.
    pub probes: Vec<Probe>,
}

/// Something drawn on a page (see [`Cfg::probe`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Probe {
    pub kind: ProbeKind,
    pub rect: R,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    Glyph,
    Image,
    /// An opaque filled rectangle.
    Fill,
}

/// What becomes of an XObject use.
enum Use {
    Keep,
    Replace(u32),
    /// Could not be rewritten: removed (fail safe).
    Drop,
    /// Removed on purpose (hidden, outside the crop box).
    Gone,
}

impl<'m, 'a> Engine<'m, 'a> {
    pub fn new(m: &'m mut Model<'a>, fonts: &'m FontCache<'a>) -> Self {
        let font_resolver: FontResolverFn = Arc::new(|q: &FontQuery| match q {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) => Some(f.pick_standard_font().get_font_data()),
        });
        let cmap_resolver: CMapResolverFn = Arc::new(hayro_font::hayro_cmap::load_embedded);
        Self {
            m,
            fonts,
            font_resolver,
            cmap_resolver,
            font_info: FxHashMap::default(),
            cfg: Cfg::default(),
            fill: [0.0, 0.0, 0.0],
            stats: Stats::default(),
            notices: Vec::new(),
            unsafe_here: false,
            page_no: 0,
            form_stack: Vec::new(),
            form_cache: FxHashMap::default(),
            probes: Vec::new(),
        }
    }

    fn notice(&mut self, what: &str) {
        let n = format!("Page {}: {what}", self.page_no + 1);
        if !self.notices.contains(&n) {
            self.notices.push(n);
        }
    }

    fn fail_safe(&mut self, what: &str) {
        self.unsafe_here = true;
        self.notice(what);
    }

    /// Redact page `page` with the current [`Cfg::regions`], draw `marks`,
    /// remove what touches them. Returns the MCIDs whose content changed.
    fn redact_page(&mut self, page: usize, marks: &[Mark], redact_annots: &FxHashSet<u32>) -> FxHashSet<i64> {
        self.page_no = page;
        let dirty = self.rewrite_page(page, marks);
        let pid = self.m.pages[page];
        // Annotations touching the areas go.
        let mut gone: FxHashSet<u32> = FxHashSet::default();
        let mut direct_gone = 0usize;
        let regions = self.cfg.regions.clone();
        for (id, d) in page_annots(self.m, page) {
            let Some(id) = id else {
                if annot_rect(self.m, &d).is_some_and(|r| regions.iter().any(|g| r.touches(g))) {
                    direct_gone += 1;
                }
                continue;
            };
            if redact_annots.contains(&id) {
                continue;
            }
            if d.name(b"Subtype") == Some(b"Popup") {
                continue;
            }
            if annot_rect(self.m, &d).is_some_and(|r| regions.iter().any(|g| r.touches(g))) {
                gone.insert(id);
            }
        }
        // Form fields shown there lose their values.
        for &id in &gone {
            self.clear_field_of(id);
        }
        let mut count = 0;
        for id in replies(self.m, &gone) {
            remove_annotation(self.m, id, &mut count);
        }
        for &id in &gone {
            remove_annotation(self.m, id, &mut count);
        }
        if direct_gone > 0 {
            let regions = regions.clone();
            let m = &*self.m;
            let keep: Option<Vec<Obj>> = m.page_dict(page).and_then(|pd| pd.get(b"Annots")).and_then(|a| m.resolve_arr(a)).map(|a| {
                a.iter()
                    .filter(|o| match o {
                        Obj::Dict(d) => !annot_rect(m, d).is_some_and(|r| regions.iter().any(|g| r.touches(g))),
                        _ => true,
                    })
                    .cloned()
                    .collect()
            });
            if let Some(k) = keep {
                self.m.dict_mut(pid).unwrap().set(b"Annots", Obj::Arr(k));
            }
            count += direct_gone;
        }
        self.stats.annots += count;
        dirty
    }

    /// The widget `id` goes: its field's value goes, and the field's other
    /// widgets lose their appearances (they would still show the value).
    fn clear_field_of(&mut self, id: u32) {
        let Some(d) = self.m.dict(id).cloned() else { return };
        if d.name(b"Subtype") != Some(b"Widget") {
            return;
        }
        // The terminal field: the widget itself (merged) or its parent.
        let field = if d.contains(b"T") || d.contains(b"FT") && !d.contains(b"Parent") {
            id
        } else {
            match d.get(b"Parent").and_then(Obj::as_ref_id) {
                Some(p) => p,
                None => id,
            }
        };
        let mut cleared = false;
        if let Some(f) = self.m.dict_mut(field) {
            for k in [&b"V"[..], b"DV", b"RV"] {
                cleared |= f.remove(k).is_some();
            }
        }
        if cleared {
            self.stats.fields += 1;
        }
        let kids: Vec<u32> = self
            .m
            .dict(field)
            .and_then(|f| f.get(b"Kids"))
            .and_then(|k| self.m.resolve_arr(k))
            .map(|a| a.iter().filter_map(Obj::as_ref_id).collect())
            .unwrap_or_default();
        for k in kids {
            if k != id {
                if let Some(kd) = self.m.dict_mut(k) {
                    kd.remove(b"AP");
                    kd.remove(b"V");
                }
            }
        }
    }

    /// Rewrite the page's content with the current configuration; draw
    /// `marks` over it. Returns the changed MCIDs.
    pub(crate) fn rewrite_page(&mut self, page: usize, marks: &[Mark]) -> FxHashSet<i64> {
        self.page_no = page;
        let pid = self.m.pages[page];
        let content = match self.m.page_content(page) {
            Some(c) => c,
            None => {
                self.fail_safe("the page content could not be decoded and was removed.");
                Vec::new()
            }
        };
        let res = self.page_resources(page);
        let r = self.rewrite(&content, res, IDENTITY);
        if r.truncated {
            self.fail_safe("part of the page content could not be read and was removed.");
        }
        if !r.changed && marks.is_empty() {
            return r.dirty_mcids;
        }
        let mut res = r.res;
        let mut data = b"q\n".to_vec();
        content::write(&r.ops, &mut data);
        data.extend_from_slice(b"Q\n");
        if marks.iter().any(|mk| mk.fill.is_some() || mk.overlay.is_some()) {
            let font = if marks.iter().any(|mk| mk.overlay.is_some()) { Some(self.overlay_font(&mut res)) } else { None };
            draw_marks(&mut data, marks, font.as_deref());
        }
        let cid = self.m.add_flate_stream(Dict::new(), &data);
        let pd = self.m.dict_mut(pid).unwrap();
        pd.set(b"Contents", Obj::Ref(cid));
        pd.set(b"Resources", Obj::Dict(res));
        for k in [&b"Thumb"[..], b"PieceInfo", b"Metadata", b"LastModified"] {
            pd.remove(k);
        }
        r.dirty_mcids
    }

    fn page_resources(&self, page: usize) -> Dict {
        self.m
            .page_dict(page)
            .and_then(|pd| pd.get(b"Resources"))
            .and_then(|r| self.m.resolve_dict(r))
            .cloned()
            .unwrap_or_default()
    }

    /// A Helvetica font in `res` for overlay text; its resource name.
    fn overlay_font(&mut self, res: &mut Dict) -> Vec<u8> {
        let font = Dict::new()
            .with(b"Type", Obj::name(b"Font"))
            .with(b"Subtype", Obj::name(b"Type1"))
            .with(b"BaseFont", Obj::name(b"Helvetica"))
            .with(b"Encoding", Obj::name(b"WinAnsiEncoding"));
        let id = self.m.add(Obj::Dict(font));
        self.add_resource(res, b"Font", b"RdF", Obj::Ref(id))
    }

    /// Put `value` into category `cat` of `res` under a new name.
    fn add_resource(&mut self, res: &mut Dict, cat: &[u8], prefix: &[u8], value: Obj) -> Vec<u8> {
        let mut sub = res.get(cat).and_then(|o| self.m.resolve_dict(o)).cloned().unwrap_or_default();
        let mut i = sub.0.len() + 1;
        let name = loop {
            let mut n = prefix.to_vec();
            n.extend_from_slice(i.to_string().as_bytes());
            if !sub.contains(&n) {
                break n;
            }
            i += 1;
        };
        sub.set(&name, value);
        res.set(cat, Obj::Dict(sub));
        name
    }

    fn lookup(&self, res: &Dict, cat: &[u8], name: &[u8]) -> Option<Obj> {
        let sub = self.m.resolve_dict(res.get(cat)?)?;
        sub.get(name).cloned()
    }

    // ------------------------------------------------------------ fonts

    fn font_info(&mut self, id: Option<u32>) -> FontInfo<'a> {
        let unknown = FontInfo { font: None, desc: -250.0, asc: 850.0 };
        let Some(id) = id else { return unknown };
        if let Some(fi) = self.font_info.get(&id) {
            return fi.clone();
        }
        let doc: &'a Doc = self.m.doc;
        let font = match self.m.src.get(&id) {
            Some(src) => doc.pdf().xref().get::<HDict<'a>>(*src).and_then(|hd| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.fonts.font(&hd, &self.font_resolver, &self.cmap_resolver)
                }))
                .ok()
                .flatten()
            }),
            None => self.m.dict(id).and_then(|d| standard_font(d.name(b"BaseFont")?)).and_then(|s| self.fonts.standard_font(s, &self.font_resolver)),
        };
        let (mut desc, mut asc) = (-250.0, 850.0);
        if let Some(d) = self.m.dict(id) {
            let fd = d
                .get(b"FontDescriptor")
                .and_then(|o| self.m.resolve_dict(o))
                .or_else(|| {
                    let df = self.m.resolve_arr(d.get(b"DescendantFonts")?)?.first()?;
                    self.m.resolve_dict(self.m.resolve_dict(df)?.get(b"FontDescriptor")?)
                });
            if let Some(fd) = fd {
                if let Some(v) = fd.get(b"Descent").map(|o| self.m.resolve(o)).and_then(Obj::as_f64) {
                    desc = v;
                }
                if let Some(v) = fd.get(b"Ascent").map(|o| self.m.resolve(o)).and_then(Obj::as_f64) {
                    asc = v;
                }
            }
            if d.name(b"Subtype") == Some(b"Type3") {
                let fm = matrix_of(self.m, d.get(b"FontMatrix"));
                if let Some(bb) = rect_of(self.m, d.get(b"FontBBox")) {
                    let b = bb.map(&fm);
                    if !b.is_empty() && b.y1 > b.y0 {
                        desc = b.y0 * 1000.0;
                        asc = b.y1 * 1000.0;
                    }
                }
            }
        }
        // Boxes at least as tall as a usual line of text: descenders and
        // accents of fonts that understate them are inside too.
        let fi = FontInfo { font, desc: desc.min(-200.0), asc: asc.max(750.0) };
        self.font_info.insert(id, fi.clone());
        fi
    }

    // ----------------------------------------------------------- rewrite

    /// Rewrite content `data` drawn with resources `res` under `ctm`.
    pub(crate) fn rewrite(&mut self, data: &[u8], res: Dict, ctm: M) -> Rewritten {
        let parsed = content::parse(data);
        let mut f = Frame::new(res, ctm);
        if !self.cfg.any() {
            return Rewritten { ops: parsed.ops, res: f.res, changed: false, dirty_mcids: FxHashSet::default(), truncated: false };
        }
        let truncated = parsed.error.is_some();
        if truncated {
            f.changed = true;
        }
        for op in parsed.ops {
            self.op(&mut f, op);
        }
        // Close what the content left open (the page content is wrapped in
        // q .. Q; the marks are drawn after it).
        if f.in_text {
            f.out.push(Op::new(b"ET", Vec::new()));
        }
        for _ in 0..f.stack.len() {
            f.out.push(Op::new(b"Q", Vec::new()));
        }
        // Marked content that lost something loses its replacement texts.
        let mut dirty = FxHashSet::default();
        for (idx, mcid) in std::mem::take(&mut f.closed_dirty) {
            if let Some(i) = idx {
                self.strip_props(&mut f, i);
            }
            if let Some(id) = mcid {
                dirty.insert(id);
            }
        }
        for mc in std::mem::take(&mut f.mcs) {
            if mc.dirty {
                if let (Some(i), true) = (mc.out, mc.has_text) {
                    self.strip_props(&mut f, i);
                }
                if let Some(id) = mc.mcid {
                    dirty.insert(id);
                }
            }
        }
        if f.changed {
            let replaced = std::mem::take(&mut f.replaced);
            self.prune_resources(&f.out, &mut f.res, &replaced);
        }
        Rewritten { ops: f.out, res: f.res, changed: f.changed, dirty_mcids: dirty, truncated }
    }

    /// Drop resource entries the rewritten content no longer names: an
    /// image, form or soft mask replaced by a redacted copy must not stay
    /// reachable through the old name. (Nothing is dropped when a form
    /// drawn here uses these resources itself, having none of its own.)
    fn prune_resources(&self, ops: &[Op], res: &mut Dict, replaced: &[(&'static [u8], Vec<u8>)]) {
        fn names(o: &Obj, out: &mut FxHashSet<Vec<u8>>) {
            match o {
                Obj::Name(n) => {
                    out.insert(n.clone());
                }
                Obj::Arr(a) => a.iter().for_each(|x| names(x, out)),
                Obj::Dict(d) => d.0.iter().for_each(|(_, v)| names(v, out)),
                _ => {}
            }
        }
        let mut used: FxHashSet<Vec<u8>> = FxHashSet::default();
        for op in ops {
            op.operands.iter().for_each(|o| names(o, &mut used));
            if let Some(img) = &op.inline {
                img.dict.0.iter().for_each(|(_, v)| names(v, &mut used));
            }
        }
        for op in ops.iter().filter(|o| o.is(b"Do")) {
            let Some(n) = op.last_name() else { continue };
            let Some(id) = self.lookup(res, b"XObject", n).and_then(|o| o.as_ref_id()) else { continue };
            if self.m.dict(id).is_some_and(|d| d.name(b"Subtype") == Some(b"Form") && !d.contains(b"Resources")) {
                // Only the originals of what was replaced or removed go.
                for (cat, name) in replaced {
                    if let Some(mut sub) = res.get(cat).and_then(|o| self.m.resolve_dict(o)).cloned() {
                        sub.remove(name);
                        res.set(cat, Obj::Dict(sub));
                    }
                }
                return;
            }
        }
        for cat in [&b"XObject"[..], b"ExtGState", b"Pattern", b"Shading", b"Properties", b"Font", b"ColorSpace"] {
            let Some(sub) = res.get(cat).and_then(|o| self.m.resolve_dict(o)) else { continue };
            let kept: Vec<(Vec<u8>, Obj)> =
                sub.0.iter().filter(|(k, _)| used.contains(k) || (cat == b"ColorSpace" && k.starts_with(b"Default"))).cloned().collect();
            if kept.len() != sub.0.len() {
                res.set(cat, Obj::Dict(Dict(kept)));
            }
        }
    }

    /// Replace the properties of the BDC at output index `i` by a copy
    /// without /ActualText, /Alt and /E.
    fn strip_props(&mut self, f: &mut Frame, i: usize) {
        let Some(op) = f.out.get(i) else { return };
        let props = match op.operands.get(1) {
            Some(Obj::Dict(d)) => Some(d.clone()),
            Some(Obj::Name(n)) => self.lookup(&f.res, b"Properties", n).and_then(|o| self.m.resolve_dict(&o).cloned()),
            _ => None,
        };
        if let Some(mut d) = props {
            for k in [&b"ActualText"[..], b"Alt", b"E"] {
                d.remove(k);
            }
            f.out[i].operands[1] = Obj::Dict(d);
        }
    }

    fn mark_dirty(&mut self, f: &mut Frame) {
        f.changed = true;
        for mc in &mut f.mcs {
            mc.dirty = true;
        }
    }

    fn in_hidden(&self, f: &Frame) -> bool {
        f.mcs.iter().any(|m| m.hidden)
    }

    fn touches(&self, r: &R) -> bool {
        self.cfg.regions.iter().any(|g| r.touches(g))
    }

    /// Whether something drawn in `r` (page space) goes: it touches an
    /// area, or (crop mode) lies entirely outside the crop box.
    fn hit(&self, r: &R) -> bool {
        match &self.cfg.crop {
            Some(c) => !r.is_empty() && !r.touches(c),
            None => self.touches(r),
        }
    }

    fn probe(&mut self, kind: ProbeKind, rect: R) {
        if self.cfg.probe && !rect.is_empty() {
            self.probes.push(Probe { kind, rect });
        }
    }

    fn op(&mut self, f: &mut Frame, op: Op) {
        let name = op.op.clone();
        match name.as_slice() {
            b"q" => {
                f.stack.push(f.g.clone());
                f.out.push(op);
            }
            b"Q" => {
                // A Q without its q would undo the page's wrapping.
                if let Some(g) = f.stack.pop() {
                    f.g = g;
                    f.out.push(op);
                } else {
                    f.changed = true;
                }
            }
            b"cm" if op.operands.len() == 6 => {
                let m = [op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)];
                f.g.ctm = mul(&m, &f.g.ctm);
                f.out.push(op);
            }
            b"w" => {
                f.g.lw = op.num(0);
                f.out.push(op);
            }
            b"gs" => self.ext_gstate(f, op),
            b"cs" | b"CS" => {
                let pat = match op.last_name() {
                    Some(b"Pattern") => true,
                    Some(n) => self.lookup(&f.res, b"ColorSpace", n).is_some_and(|cs| {
                        let cs = self.m.resolve(&cs);
                        matches!(cs, Obj::Arr(a) if a.first().and_then(Obj::as_name) == Some(b"Pattern"))
                    }),
                    None => false,
                };
                if name == b"cs" {
                    f.g.fill_cs_pattern = pat;
                    f.g.fill_pattern = None;
                } else {
                    f.g.stroke_cs_pattern = pat;
                    f.g.stroke_pattern = None;
                }
                f.out.push(op);
            }
            b"scn" | b"SCN" => {
                let n = op.last_name().map(<[u8]>::to_vec);
                if name == b"scn" {
                    f.g.fill_pattern = if f.g.fill_cs_pattern { n } else { None };
                } else {
                    f.g.stroke_pattern = if f.g.stroke_cs_pattern { n } else { None };
                }
                f.out.push(op);
            }
            b"g" | b"rg" | b"k" | b"sc" => {
                f.g.fill_pattern = None;
                f.g.fill_cs_pattern = false;
                f.out.push(op);
            }
            b"G" | b"RG" | b"K" | b"SC" => {
                f.g.stroke_pattern = None;
                f.g.stroke_cs_pattern = false;
                f.out.push(op);
            }
            // Paths.
            b"m" | b"l" | b"c" | b"v" | b"y" | b"re" | b"h" => {
                let ctm = f.g.ctm;
                let pts: Vec<(f64, f64)> = match name.as_slice() {
                    b"re" => {
                        let (x, y, w, h) = (op.num(0), op.num(1), op.num(2), op.num(3));
                        vec![(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
                    }
                    b"h" => Vec::new(),
                    _ => op.operands.chunks_exact(2).map(|c| (c[0].as_f64().unwrap_or(0.0), c[1].as_f64().unwrap_or(0.0))).collect(),
                };
                for (x, y) in pts {
                    let (a, b) = apply_m(&ctm, x, y);
                    f.path_box.add(a, b);
                }
                f.path.push(op);
            }
            b"W" | b"W*" => {
                f.clip = Some(op);
            }
            b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => self.paint(f, op),
            // Text.
            b"BT" => {
                f.in_text = true;
                f.tm = IDENTITY;
                f.tlm = IDENTITY;
                f.x_unknown = false;
                f.out.push(op);
            }
            b"ET" => {
                f.in_text = false;
                f.out.push(op);
            }
            b"Tc" => {
                f.g.tc = op.num(0);
                f.out.push(op);
            }
            b"Tw" => {
                f.g.tw = op.num(0);
                f.out.push(op);
            }
            b"Tz" => {
                f.g.th = op.num(0) / 100.0;
                f.out.push(op);
            }
            b"TL" => {
                f.g.tl = op.num(0);
                f.out.push(op);
            }
            b"Tr" => {
                f.g.tr = op.num(0) as i64;
                f.out.push(op);
            }
            b"Ts" => {
                f.g.rise = op.num(0);
                f.out.push(op);
            }
            b"Tf" => {
                let n = op.operands.first().and_then(Obj::as_name).map(<[u8]>::to_vec);
                let id = n.as_ref().and_then(|n| self.lookup(&f.res, b"Font", n)).and_then(|o| o.as_ref_id());
                f.g.font = Some((n, id));
                f.g.fs = op.num(1);
                f.out.push(op);
            }
            b"Td" | b"TD" => {
                let (tx, ty) = (op.num(0), op.num(1));
                if name == b"TD" {
                    f.g.tl = -ty;
                }
                f.tlm = mul(&[1.0, 0.0, 0.0, 1.0, tx, ty], &f.tlm);
                f.tm = f.tlm;
                f.x_unknown = false;
                f.out.push(op);
            }
            b"Tm" if op.operands.len() == 6 => {
                f.tlm = [op.num(0), op.num(1), op.num(2), op.num(3), op.num(4), op.num(5)];
                f.tm = f.tlm;
                f.x_unknown = false;
                f.out.push(op);
            }
            b"T*" => {
                self.next_line(f);
                f.out.push(op);
            }
            b"Tj" | b"TJ" | b"'" | b"\"" => self.show(f, op),
            // XObjects, images, shadings.
            b"Do" => self.x_object(f, op),
            b"BI" => self.inline_image(f, op),
            b"sh" => self.shading(f, op),
            // Marked content.
            b"BMC" | b"BDC" => self.begin_marked(f, op),
            b"EMC" => {
                match f.mcs.pop() {
                    Some(mc) => {
                        if !mc.strip {
                            f.out.push(op);
                        } else {
                            f.changed = true;
                        }
                        if mc.dirty {
                            if let Some(parent) = f.mcs.last_mut() {
                                parent.dirty = true;
                            }
                            f.closed_dirty.push((if mc.has_text { mc.out } else { None }, mc.mcid));
                        }
                    }
                    None => f.out.push(op),
                }
            }
            _ => f.out.push(op),
        }
    }

    fn next_line(&mut self, f: &mut Frame) {
        f.tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -f.g.tl], &f.tlm);
        f.tm = f.tlm;
        f.x_unknown = false;
    }

    fn begin_marked(&mut self, f: &mut Frame, op: Op) {
        let tag = op.operands.first().and_then(Obj::as_name).unwrap_or_default().to_vec();
        let props: Option<Dict> = match op.operands.get(1) {
            Some(Obj::Dict(d)) => Some(d.clone()),
            Some(Obj::Name(n)) => self.lookup(&f.res, b"Properties", n).and_then(|o| self.m.resolve_dict(&o).cloned()),
            _ => None,
        };
        let mut mc = Mc { out: None, has_text: false, dirty: false, hidden: false, strip: false, mcid: None };
        if let Some(p) = &props {
            mc.has_text = p.contains(b"ActualText") || p.contains(b"Alt") || p.contains(b"E");
            mc.mcid = p.get(b"MCID").and_then(Obj::as_f64).map(|v| v as i64);
        }
        if tag == b"OC" && op.op == b"BDC" {
            let ocg = match op.operands.get(1) {
                Some(Obj::Name(n)) => self.lookup(&f.res, b"Properties", n).and_then(|o| o.as_ref_id()),
                _ => None,
            };
            mc.hidden = ocg.is_some_and(|id| self.cfg.hidden_oc.contains(&id));
            mc.strip = self.cfg.strip_oc || mc.hidden;
        }
        if mc.strip {
            f.changed = true;
        } else {
            mc.out = Some(f.out.len());
            f.out.push(op);
        }
        f.mcs.push(mc);
    }

    // ------------------------------------------------------------- paths

    fn paint(&mut self, f: &mut Frame, op: Op) {
        let path = std::mem::take(&mut f.path);
        let clip = f.clip.take();
        let bbox = std::mem::replace(&mut f.path_box, R::empty());
        let paints = !op.is(b"n");
        let strokes = matches!(op.op.as_slice(), b"S" | b"s" | b"B" | b"B*" | b"b" | b"b*");
        let fills = paints && !matches!(op.op.as_slice(), b"S" | b"s");
        let emit = |f: &mut Frame, paint: Option<Op>| {
            // A path neither painted nor clipping is not written at all.
            if clip.is_some() || paint.is_some() {
                f.out.extend(path.iter().cloned());
            }
            match (&clip, paint) {
                (Some(c), Some(p)) => {
                    f.out.push(c.clone());
                    f.out.push(p);
                }
                (Some(c), None) => {
                    f.out.push(c.clone());
                    f.out.push(Op::new(b"n", Vec::new()));
                }
                (None, Some(p)) => f.out.push(p),
                (None, None) => {}
            }
        };
        if !paints {
            emit(f, Some(op));
            return;
        }
        let hidden = self.in_hidden(f);
        if hidden {
            self.stats.hidden_items += 1;
            self.mark_dirty(f);
            emit(f, None);
            return;
        }
        let bbox = if strokes { bbox.grow(stroke_extent(&f.g)) } else { bbox };
        if self.cfg.probe {
            let one_rect = path.len() == 1 && path[0].is(b"re");
            if fills && one_rect && f.g.fill_alpha >= 1.0 && f.g.fill_pattern.is_none() {
                self.probe(ProbeKind::Fill, bbox);
            }
            emit(f, Some(op));
            return;
        }
        if self.cfg.crop.is_some() {
            if self.hit(&bbox) {
                self.mark_dirty(f);
                self.stats.paths_removed += 1;
                emit(f, None);
            } else {
                emit(f, Some(op));
            }
            return;
        }
        if self.cfg.regions.is_empty() || bbox.is_empty() || !self.touches(&bbox) {
            emit(f, Some(op));
            return;
        }
        self.mark_dirty(f);
        if self.cfg.regions.iter().any(|g| bbox.inside(g)) {
            self.stats.paths_removed += 1;
            emit(f, None);
            return;
        }
        // A tiling pattern with text or images in its cell: its content
        // under the areas cannot be told apart from the rest.
        let pat = [fills.then(|| f.g.fill_pattern.clone()).flatten(), strokes.then(|| f.g.stroke_pattern.clone()).flatten()];
        for p in pat.into_iter().flatten() {
            if self.pattern_is_rich(&f.res, &p) {
                self.stats.paths_removed += 1;
                self.fail_safe("a pattern fill with text or images under a redaction area was removed.");
                emit(f, None);
                return;
            }
        }
        let Some(clip_ops) = self.exclusion_clip(&f.g.ctm, &bbox) else {
            self.stats.paths_removed += 1;
            emit(f, None);
            return;
        };
        self.stats.paths_clipped += 1;
        f.out.push(Op::new(b"q", Vec::new()));
        f.out.extend(clip_ops);
        f.out.extend(path.iter().cloned());
        f.out.push(op);
        f.out.push(Op::new(b"Q", Vec::new()));
        if let Some(c) = &clip {
            f.out.extend(path.iter().cloned());
            f.out.push(c.clone());
            f.out.push(Op::new(b"n", Vec::new()));
        }
    }

    /// Clip operations (in the space of `ctm`) that leave out every area:
    /// one even-odd clip per area (a frame around it), so that overlapping
    /// areas stay out too. `None` if `ctm` cannot be inverted.
    fn exclusion_clip(&self, ctm: &M, around: &R) -> Option<Vec<Op>> {
        let inv = invert(ctm)?;
        let mut outer = around.grow(10.0);
        for g in &self.cfg.regions {
            outer = outer.union(&g.grow(10.0));
        }
        let quad = |r: &R, ops: &mut Vec<Op>| {
            let pts = [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)];
            for (i, (x, y)) in pts.iter().enumerate() {
                let (a, b) = apply_m(&inv, *x, *y);
                ops.push(Op::new(if i == 0 { b"m" } else { b"l" }, vec![Obj::Real(a), Obj::Real(b)]));
            }
            ops.push(Op::new(b"h", Vec::new()));
        };
        let mut ops = Vec::new();
        for g in &self.cfg.regions {
            quad(&outer, &mut ops);
            quad(g, &mut ops);
            ops.push(Op::new(b"W*", Vec::new()));
            ops.push(Op::new(b"n", Vec::new()));
        }
        Some(ops)
    }

    fn pattern_is_rich(&self, res: &Dict, name: &[u8]) -> bool {
        let Some(p) = self.lookup(res, b"Pattern", name) else { return false };
        let Some(id) = p.as_ref_id() else { return false };
        let Some(d) = self.m.dict(id) else { return false };
        if d.get(b"PatternType").and_then(Obj::as_f64) != Some(1.0) {
            return false;
        }
        let Some(data) = self.m.decoded(id) else { return true };
        let parsed = content::parse(&data);
        parsed.error.is_some()
            || parsed.ops.iter().any(|o| matches!(o.op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\"" | b"Do" | b"BI" | b"sh"))
    }

    // -------------------------------------------------------------- text

    fn show(&mut self, f: &mut Frame, op: Op) {
        // ' and " move to the next line first (" sets the spacings too).
        let mut prefix: Vec<Op> = Vec::new();
        let items: Vec<Obj> = match op.op.as_slice() {
            b"TJ" => match op.operands.first() {
                Some(Obj::Arr(a)) => a.clone(),
                _ => Vec::new(),
            },
            b"\"" => {
                f.g.tw = op.num(0);
                f.g.tc = op.num(1);
                prefix.push(Op::new(b"Tw", vec![op.operands.first().cloned().unwrap_or(Obj::Int(0))]));
                prefix.push(Op::new(b"Tc", vec![op.operands.get(1).cloned().unwrap_or(Obj::Int(0))]));
                prefix.push(Op::new(b"T*", Vec::new()));
                self.next_line(f);
                op.operands.get(2).cloned().into_iter().collect()
            }
            b"'" => {
                prefix.push(Op::new(b"T*", Vec::new()));
                self.next_line(f);
                op.operands.first().cloned().into_iter().collect()
            }
            _ => op.operands.first().cloned().into_iter().collect(),
        };
        let (font_name, font_id) = f.g.font.clone().unwrap_or((None, None));
        let fi = self.font_info(font_id);
        let hidden = self.in_hidden(f);
        let g = f.g.clone();
        let horizontal = fi.font.as_ref().is_none_or(|ft| ft.is_horizontal());
        let invisible = self.cfg.invisible_text && g.tr == 3;
        let mut out: Vec<Obj> = Vec::new();
        let mut removed = 0usize;
        let push_num = |out: &mut Vec<Obj>, n: f64| {
            if n == 0.0 {
                return;
            }
            if let Some(Obj::Real(last)) = out.last_mut() {
                *last += n;
            } else {
                out.push(Obj::Real(n));
            }
        };
        let fs = g.fs;
        let full = |tm: &M| mul(&[g.fs * g.th, 0.0, 0.0, g.fs, 0.0, g.rise], &mul(tm, &g.ctm));
        let unknown_font = fi.font.is_none();
        if unknown_font && !hidden && !invisible && !self.cfg.regions.is_empty() && self.cfg.crop.is_none() {
            // Without the font the glyph positions are unknown: the whole
            // string goes if its line touches an area anywhere after the
            // current position (anywhere, when that is unknown too).
            let x0 = if f.x_unknown { -1e7 } else { 0.0 };
            let band = R { x0, y0: fi.desc, x1: 1e7, y1: fi.asc };
            let m = mul(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0], &full(&f.tm));
            let hit = self.touches(&band.map(&m));
            f.x_unknown = true;
            if hit {
                let n = items.iter().filter_map(|i| if let Obj::Str(s) = i { Some(s.len()) } else { None }).sum::<usize>();
                self.stats.glyphs += n;
                self.mark_dirty(f);
                self.fail_safe("text in a font that could not be read was removed where its line meets a redaction area.");
                f.out.extend(prefix);
                return;
            }
            f.out.extend(prefix);
            f.out.push(op);
            return;
        }
        let mut tm = f.tm;
        for item in &items {
            match item {
                Obj::Str(bytes) => {
                    let mut i = 0;
                    while i < bytes.len() {
                        let (code, len) = match &fi.font {
                            Some(ft) => ft.read_code(bytes, i),
                            None => (u32::from(bytes[i]), 1),
                        };
                        let len = len.clamp(1, bytes.len() - i);
                        let (adv, disp) = match &fi.font {
                            Some(ft) => (ft.code_advance(code), ft.origin_displacement(code)),
                            None => (Default::default(), Default::default()),
                        };
                        let ws = if code == 32 && len == 1 { g.tw } else { 0.0 };
                        let a = if horizontal { adv.x } else { adv.y };
                        let base = a / 1000.0 * fs + g.tc + ws;
                        let (tx, ty) = if horizontal { (base * g.th, 0.0) } else { (0.0, base) };
                        // The glyph's box in glyph space (1000 units).
                        let width = if horizontal { adv.x } else { (-2.0 * disp.x).max(1000.0) };
                        let mut gb = R::new([disp.x, fi.desc + disp.y, width.max(0.0) + disp.x, fi.asc + disp.y]).unwrap_or(R::empty());
                        if f.x_unknown {
                            gb.x0 = -1e7;
                            gb.x1 = 1e7;
                        }
                        let m = mul(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0], &full(&tm));
                        let pb = gb.map(&m);
                        let remove = hidden || invisible || self.hit(&pb);
                        if !remove {
                            self.probe(ProbeKind::Glyph, pb);
                        }
                        if remove {
                            removed += 1;
                            if invisible {
                                self.stats.invisible_glyphs += 1;
                            } else if hidden {
                                self.stats.hidden_items += 1;
                            } else {
                                self.stats.glyphs += 1;
                            }
                            if fs != 0.0 {
                                push_num(&mut out, -base * 1000.0 / fs);
                            } else if g.tc + ws != 0.0 && g.th != 0.0 {
                                self.notice("text after a removed glyph of size 0 may have moved.");
                            }
                        } else {
                            match out.last_mut() {
                                Some(Obj::Str(s)) => s.extend_from_slice(&bytes[i..i + len]),
                                _ => out.push(Obj::Str(bytes[i..i + len].to_vec())),
                            }
                        }
                        tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, ty], &tm);
                        i += len;
                    }
                }
                o => {
                    let n = o.as_f64().unwrap_or(0.0);
                    let d = -n / 1000.0 * fs;
                    let (tx, ty) = if horizontal { (d * g.th, 0.0) } else { (0.0, d) };
                    tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, ty], &tm);
                    push_num(&mut out, n);
                }
            }
        }
        f.tm = tm;
        let _ = font_name;
        if removed == 0 {
            f.out.extend(prefix);
            if !matches!(op.op.as_slice(), b"'" | b"\"") {
                f.out.push(op);
            } else {
                // Same as written, after the line move done above.
                f.out.push(Op::new(b"TJ", vec![Obj::Arr(items)]));
            }
            return;
        }
        self.mark_dirty(f);
        f.out.extend(prefix);
        // Numbers only: the advance of what went.
        f.out.push(Op::new(b"TJ", vec![Obj::Arr(out)]));
    }

    // -------------------------------------------------------- graphics state

    fn ext_gstate(&mut self, f: &mut Frame, op: Op) {
        let Some(name) = op.last_name().map(<[u8]>::to_vec) else {
            f.out.push(op);
            return;
        };
        let Some(gso) = self.lookup(&f.res, b"ExtGState", &name) else {
            f.out.push(op);
            return;
        };
        let Some(gs) = self.m.resolve_dict(&gso).cloned() else {
            f.out.push(op);
            return;
        };
        if let Some(lw) = gs.get(b"LW").and_then(Obj::as_f64) {
            f.g.lw = lw;
        }
        if let Some(ca) = gs.get(b"ca").and_then(Obj::as_f64) {
            f.g.fill_alpha = ca;
        }
        match gs.get(b"SMask") {
            Some(Obj::Name(n)) if n == b"None" => {}
            Some(_) => f.g.fill_alpha = f.g.fill_alpha.min(0.99),
            None => {}
        }
        if let Some(Obj::Arr(a)) = gs.get(b"Font").map(|o| self.m.resolve(o)).cloned() {
            if let (Some(id), Some(size)) = (a.first().and_then(Obj::as_ref_id), a.get(1).and_then(Obj::as_f64)) {
                f.g.font = Some((None, Some(id)));
                f.g.fs = size;
            }
        }
        // A soft mask's group is content too.
        let smask = gs.get(b"SMask").and_then(|o| self.m.resolve_dict(o)).cloned();
        if let Some(sm) = smask {
            if let Some(gid) = sm.get(b"G").and_then(Obj::as_ref_id) {
                let ctm = f.g.ctm;
                let res = f.res.clone();
                match self.form(gid, &ctm, &res) {
                    Use::Keep => {}
                    u => {
                        let mut sm2 = sm.clone();
                        match u {
                            Use::Replace(new) => sm2.set(b"G", Obj::Ref(new)),
                            _ => {
                                // Could not be rewritten: no soft mask
                                // (its content would stay in the file).
                                self.fail_safe("a soft mask that could not be rewritten was removed.");
                                sm2 = Dict::new();
                            }
                        }
                        let mut gs2 = gs.clone();
                        if sm2.0.is_empty() {
                            gs2.set(b"SMask", Obj::name(b"None"));
                        } else {
                            gs2.set(b"SMask", Obj::Dict(sm2));
                        }
                        let id = self.m.add(Obj::Dict(gs2));
                        let mut res = std::mem::take(&mut f.res);
                        let new_name = self.add_resource(&mut res, b"ExtGState", b"RdGS", Obj::Ref(id));
                        f.replaced.push((b"ExtGState", name.clone()));
                        f.res = res;
                        self.mark_dirty(f);
                        f.out.push(Op::new(b"gs", vec![Obj::Name(new_name)]));
                        return;
                    }
                }
            }
        }
        f.out.push(op);
    }

    // ---------------------------------------------------------- XObjects

    fn x_object(&mut self, f: &mut Frame, op: Op) {
        let Some(name) = op.last_name().map(<[u8]>::to_vec) else {
            f.out.push(op);
            return;
        };
        let Some(id) = self.lookup(&f.res, b"XObject", &name).and_then(|o| o.as_ref_id()) else {
            f.out.push(op);
            return;
        };
        let Some(d) = self.m.dict(id).cloned() else {
            f.out.push(op);
            return;
        };
        let oc_hidden = d.get(b"OC").and_then(Obj::as_ref_id).is_some_and(|o| self.cfg.hidden_oc.contains(&o));
        if self.in_hidden(f) || oc_hidden {
            self.stats.hidden_items += 1;
            self.mark_dirty(f);
            return;
        }
        let ctm = f.g.ctm;
        let result = match d.name(b"Subtype") {
            Some(b"Image") => self.image_use(id, &ctm, &f.res),
            Some(b"Form") => {
                let bbox = rect_of(self.m, d.get(b"BBox")).map(|b| b.map(&mul(&matrix_of(self.m, d.get(b"Matrix")), &ctm)));
                if self.cfg.crop.is_some() && bbox.is_some_and(|b| self.hit(&b)) {
                    Use::Gone
                } else {
                    let res = f.res.clone();
                    let u = self.form(id, &ctm, &res);
                    if let Use::Drop = u {
                        self.fail_safe("a form XObject that could not be rewritten was removed.");
                    }
                    u
                }
            }
            Some(b"PS") if !self.cfg.regions.is_empty() => {
                self.fail_safe("a PostScript XObject was removed.");
                Use::Drop
            }
            _ => Use::Keep,
        };
        if !matches!(result, Use::Keep) {
            f.replaced.push((b"XObject", name.clone()));
        }
        match result {
            Use::Keep => f.out.push(op),
            Use::Drop | Use::Gone => self.mark_dirty(f),
            Use::Replace(new) => {
                let mut res = std::mem::take(&mut f.res);
                let n = self.add_resource(&mut res, b"XObject", b"RdX", Obj::Ref(new));
                f.res = res;
                self.mark_dirty(f);
                f.out.push(Op::new(b"Do", vec![Obj::Name(n)]));
            }
        }
    }

    /// A form XObject drawn under `ctm`: rewritten (a copy for this use)
    /// when it meets an area or the configuration applies everywhere.
    fn form(&mut self, id: u32, ctm: &M, parent_res: &Dict) -> Use {
        let Some(d) = self.m.dict(id).cloned() else { return Use::Keep };
        let fm = matrix_of(self.m, d.get(b"Matrix"));
        let fctm = mul(&fm, ctm);
        let meets = match rect_of(self.m, d.get(b"BBox")) {
            Some(bb) => self.touches(&bb.map(&fctm)),
            None => !self.cfg.regions.is_empty(),
        };
        if !meets && !self.cfg.global() {
            return Use::Keep;
        }
        // The same everywhere when only the global rules apply.
        let cacheable = self.cfg.regions.is_empty() && !self.cfg.probe && self.cfg.crop.is_none();
        if cacheable {
            if let Some(r) = self.form_cache.get(&id) {
                return match r {
                    Some(n) => Use::Replace(*n),
                    None => Use::Keep,
                };
            }
        }
        if self.form_stack.contains(&id) || self.form_stack.len() > 32 {
            return if meets { Use::Drop } else { Use::Keep };
        }
        let Some(data) = self.m.decoded(id) else {
            return if meets { Use::Drop } else { Use::Keep };
        };
        let res = match d.get(b"Resources").and_then(|r| self.m.resolve_dict(r)) {
            Some(r) => r.clone(),
            None => parent_res.clone(),
        };
        self.form_stack.push(id);
        let r = self.rewrite(&data, res, fctm);
        self.form_stack.pop();
        if !r.changed {
            if cacheable {
                self.form_cache.insert(id, None);
            }
            return Use::Keep;
        }
        let mut nd = Dict::new();
        for (k, v) in &d.0 {
            if matches!(
                k.as_slice(),
                b"Length" | b"Filter" | b"DecodeParms" | b"F" | b"FFilter" | b"FDecodeParms" | b"DL" | b"Resources" | b"Metadata" | b"PieceInfo" | b"LastModified"
            ) {
                continue;
            }
            nd.0.push((k.clone(), v.clone()));
        }
        nd.set(b"Resources", Obj::Dict(r.res));
        let mut data = Vec::new();
        content::write(&r.ops, &mut data);
        let n = self.m.add_flate_stream(nd, &data);
        self.stats.forms += 1;
        if cacheable {
            self.form_cache.insert(id, Some(n));
        }
        Use::Replace(n)
    }

    fn shading(&mut self, f: &mut Frame, op: Op) {
        if self.in_hidden(f) {
            self.stats.hidden_items += 1;
            self.mark_dirty(f);
            return;
        }
        if self.cfg.regions.is_empty() {
            f.out.push(op);
            return;
        }
        // Its extent: the shading's /BBox, else everywhere.
        let bbox = op
            .last_name()
            .and_then(|n| self.lookup(&f.res, b"Shading", n))
            .and_then(|o| self.m.resolve_dict(&o).and_then(|d| rect_of(self.m, d.get(b"BBox"))))
            .map(|b| b.map(&f.g.ctm));
        if self.cfg.crop.is_some() {
            if bbox.is_some_and(|b| self.hit(&b)) {
                self.mark_dirty(f);
                self.stats.paths_removed += 1;
            } else {
                f.out.push(op);
            }
            return;
        }
        if bbox.is_some_and(|b| !self.touches(&b)) {
            f.out.push(op);
            return;
        }
        self.mark_dirty(f);
        let around = bbox.unwrap_or(R { x0: -14400.0, y0: -14400.0, x1: 14400.0, y1: 14400.0 });
        match self.exclusion_clip(&f.g.ctm, &around) {
            Some(clip) => {
                self.stats.shadings += 1;
                f.out.push(Op::new(b"q", Vec::new()));
                f.out.extend(clip);
                f.out.push(op);
                f.out.push(Op::new(b"Q", Vec::new()));
            }
            None => self.stats.paths_removed += 1,
        }
    }

    // ------------------------------------------------------------- images

    /// An image XObject drawn under `ctm`.
    fn image_use(&mut self, id: u32, ctm: &M, res: &Dict) -> Use {
        let unit = R { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
        self.probe(ProbeKind::Image, unit.map(ctm));
        if self.cfg.regions.is_empty() {
            return Use::Keep;
        }
        if self.cfg.crop.is_some() && self.hit(&unit.map(ctm)) {
            self.stats.images_removed += 1;
            return Use::Gone;
        }
        if !self.touches(&unit.map(ctm)) {
            return Use::Keep;
        }
        let Some(d) = self.m.dict(id).cloned() else { return Use::Keep };
        match self.redacted_image(id, &d, ctm, res) {
            Some(n) => Use::Replace(n),
            None => {
                self.stats.images_removed += 1;
                self.fail_safe("an image that could not be decoded was removed.");
                Use::Drop
            }
        }
    }

    /// A copy of image `id` (dictionary `d`) with the samples under the
    /// areas overwritten.
    fn redacted_image(&mut self, id: u32, d: &Dict, ctm: &M, res: &Dict) -> Option<u32> {
        let mask = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
        let cs = d.get(b"ColorSpace").map(|o| self.m.resolve(o).clone());
        let info = cs.as_ref().and_then(|c| self.cs_info(c, res));
        let params = ImageDecodeParams {
            is_indexed: info.is_some_and(|i| i.indexed),
            bpc: d.get(b"BitsPerComponent").and_then(Obj::as_f64).map(|v| v as u8),
            num_components: info.map(|i| i.n as u8),
            target_dimension: None,
            width: d.get(b"Width").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
            height: d.get(b"Height").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
        };
        let decoded = match self.m.source_stream(id) {
            Some(s) => {
                let s: Stream<'_> = s;
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.decoded_image(&params).ok())).ok().flatten()?;
                let idata = r.image_data.map(|i| (i.width, i.height, i.bits_per_component, i.color_space, i.alpha));
                (r.data.into_owned(), idata)
            }
            None => (self.m.decoded(id)?, None),
        };
        let (data, idata) = decoded;
        let mut img = Img::from_dict(d, mask, info.map(|i| i.n), data)?;
        let mut new_cs: Option<Obj> = None;
        let mut alpha: Option<Vec<u8>> = None;
        if let Some((w, h, bpc, ics, a)) = idata {
            img.w = w as usize;
            img.h = h as usize;
            img.bpc = bpc;
            if let Some(c) = ics {
                let n = match c {
                    ImageColorSpace::Gray => 1,
                    ImageColorSpace::Rgb => 3,
                    ImageColorSpace::Cmyk => 4,
                    ImageColorSpace::Unknown(n) => n as usize,
                };
                if !mask {
                    if cs.is_none() || info.is_none_or(|i| i.n != n) {
                        img.n = n;
                        new_cs = Some(Obj::name(match n {
                            1 => b"DeviceGray",
                            4 => b"DeviceCMYK",
                            _ => b"DeviceRGB",
                        }));
                    }
                }
            }
            alpha = a;
        }
        if mask && img.bpc == 8 {
            img.to_one_bit();
        }
        if !img.valid() {
            return None;
        }
        let blank = if mask {
            let inverted = num_arr(self.m, d.get(b"Decode")).is_some_and(|v| v.first() == Some(&1.0));
            vec![if inverted { 0 } else { 1 }]
        } else {
            fill_samples(self.fill, cs.as_ref(), img.n, img.bpc)
        };
        img.blank(ctm, &self.cfg.regions, &blank)?;
        self.stats.images += 1;
        // The new dictionary.
        let mut nd = Dict::new();
        for (k, v) in &d.0 {
            if matches!(
                k.as_slice(),
                b"Length"
                    | b"Filter"
                    | b"DecodeParms"
                    | b"F"
                    | b"FFilter"
                    | b"FDecodeParms"
                    | b"DL"
                    | b"Metadata"
                    | b"Alternates"
                    | b"OPI"
                    | b"PieceInfo"
                    | b"SMaskInData"
                    | b"SMask"
                    | b"Mask"
                    | b"Width"
                    | b"Height"
                    | b"BitsPerComponent"
                    | b"Name"
            ) {
                continue;
            }
            nd.0.push((k.clone(), v.clone()));
        }
        nd.set(b"Width", Obj::Int(img.w as i64));
        nd.set(b"Height", Obj::Int(img.h as i64));
        if !mask {
            nd.set(b"BitsPerComponent", Obj::Int(i64::from(img.bpc)));
        }
        if let Some(c) = new_cs {
            nd.set(b"ColorSpace", c);
        }
        // Masks: blanked the same way (they are drawn over the same unit
        // square).
        if let Some(sm) = d.get(b"SMask").and_then(Obj::as_ref_id) {
            let smd = self.m.dict(sm).cloned();
            if let Some(smd) = smd {
                match self.redacted_mask(sm, &smd, ctm, false) {
                    Some(n) => nd.set(b"SMask", Obj::Ref(n)),
                    None => self.notice("a soft mask that could not be decoded was removed."),
                }
            }
        } else if let Some(a) = alpha.filter(|a| a.len() >= img.w * img.h) {
            let mut am = Img { w: img.w, h: img.h, bpc: 8, n: 1, data: a };
            if am.blank(ctm, &self.cfg.regions, &[0]).is_some() {
                let smd = Dict::new()
                    .with(b"Type", Obj::name(b"XObject"))
                    .with(b"Subtype", Obj::name(b"Image"))
                    .with(b"Width", Obj::Int(img.w as i64))
                    .with(b"Height", Obj::Int(img.h as i64))
                    .with(b"ColorSpace", Obj::name(b"DeviceGray"))
                    .with(b"BitsPerComponent", Obj::Int(8));
                let n = self.m.add_flate_stream(smd, &am.data);
                nd.set(b"SMask", Obj::Ref(n));
            }
        }
        match d.get(b"Mask") {
            Some(Obj::Ref(mk)) => {
                let mkd = self.m.dict(*mk).cloned();
                if let Some(mkd) = mkd.filter(|x| x.name(b"Subtype") == Some(b"Image")) {
                    match self.redacted_mask(*mk, &mkd, ctm, true) {
                        Some(n) => nd.set(b"Mask", Obj::Ref(n)),
                        None => self.notice("an image mask that could not be decoded was removed."),
                    }
                }
            }
            Some(o) => nd.set(b"Mask", o.clone()),
            None => {}
        }
        Some(self.m.add_flate_stream(nd, &img.data))
    }

    /// A soft mask (`stencil`: an explicit /Mask image) blanked under the
    /// areas: transparent there (a stencil: masked out).
    fn redacted_mask(&mut self, id: u32, d: &Dict, ctm: &M, stencil: bool) -> Option<u32> {
        let params = ImageDecodeParams {
            is_indexed: false,
            bpc: d.get(b"BitsPerComponent").and_then(Obj::as_f64).map(|v| v as u8),
            num_components: Some(1),
            target_dimension: None,
            width: d.get(b"Width").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
            height: d.get(b"Height").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
        };
        let (data, idata) = match self.m.source_stream(id) {
            Some(s) => {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.decoded_image(&params).ok())).ok().flatten()?;
                let i = r.image_data.map(|i| (i.width, i.height, i.bits_per_component));
                (r.data.into_owned(), i)
            }
            None => (self.m.decoded(id)?, None),
        };
        let mut img = Img::from_dict(d, stencil, Some(1), data)?;
        if let Some((w, h, bpc)) = idata {
            img.w = w as usize;
            img.h = h as usize;
            img.bpc = bpc;
        }
        if stencil && img.bpc == 8 {
            img.to_one_bit();
        }
        if !img.valid() {
            return None;
        }
        let blank = if stencil {
            // An explicit mask: sample 1 masks out (unless /Decode [1 0]).
            let inverted = num_arr(self.m, d.get(b"Decode")).is_some_and(|v| v.first() == Some(&1.0));
            vec![if inverted { 0 } else { 1 }]
        } else {
            vec![0]
        };
        img.blank(ctm, &self.cfg.regions, &blank)?;
        let mut nd = Dict::new();
        for (k, v) in &d.0 {
            if matches!(
                k.as_slice(),
                b"Length" | b"Filter" | b"DecodeParms" | b"F" | b"FFilter" | b"FDecodeParms" | b"DL" | b"Metadata" | b"Width" | b"Height" | b"BitsPerComponent"
            ) {
                continue;
            }
            nd.0.push((k.clone(), v.clone()));
        }
        nd.set(b"Width", Obj::Int(img.w as i64));
        nd.set(b"Height", Obj::Int(img.h as i64));
        if !(stencil && nd.contains(b"ImageMask")) {
            nd.set(b"BitsPerComponent", Obj::Int(i64::from(img.bpc)));
        }
        self.stats.images += 1;
        Some(self.m.add_flate_stream(nd, &img.data))
    }

    /// An inline image: one that meets an area becomes an image XObject
    /// with the samples there overwritten.
    fn inline_image(&mut self, f: &mut Frame, op: Op) {
        if self.in_hidden(f) {
            self.stats.hidden_items += 1;
            self.mark_dirty(f);
            return;
        }
        let unit = R { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
        self.probe(ProbeKind::Image, unit.map(&f.g.ctm));
        if self.cfg.crop.is_some() && self.hit(&unit.map(&f.g.ctm)) {
            self.stats.images_removed += 1;
            self.mark_dirty(f);
            return;
        }
        if self.cfg.regions.is_empty() || !self.touches(&unit.map(&f.g.ctm)) {
            f.out.push(op);
            return;
        }
        self.mark_dirty(f);
        let Some(img) = op.inline.as_deref() else { return };
        // The image as an XObject dictionary (full names).
        let mut d = Dict::new().with(b"Type", Obj::name(b"XObject")).with(b"Subtype", Obj::name(b"Image"));
        for (k, v) in &img.dict.0 {
            let key: &[u8] = match k.as_slice() {
                b"W" => b"Width",
                b"H" => b"Height",
                b"BPC" => b"BitsPerComponent",
                b"CS" => b"ColorSpace",
                b"D" => b"Decode",
                b"DP" => b"DecodeParms",
                b"F" => b"Filter",
                b"IM" => b"ImageMask",
                b"I" => b"Interpolate",
                b"L" => b"Length",
                k => k,
            };
            let v = match (key, v) {
                (b"Filter", Obj::Name(n)) => Obj::Name(full_filter(n)),
                (b"Filter", Obj::Arr(a)) => Obj::Arr(a.iter().map(|x| x.as_name().map_or(x.clone(), |n| Obj::Name(full_filter(n)))).collect()),
                (b"ColorSpace", o) => self.inline_cs(o, &f.res),
                _ => v.clone(),
            };
            d.set(key, v);
        }
        d.remove(b"Length");
        let decoded = decode_inline(&d, &img.data);
        let mask = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
        let cs = d.get(b"ColorSpace").cloned();
        let info = cs.as_ref().and_then(|c| self.cs_info(c, &f.res));
        let result = decoded.and_then(|(data, idata)| {
            let mut im = Img::from_dict(&d, mask, info.map(|i| i.n), data)?;
            if let Some((w, h, bpc)) = idata {
                im.w = w as usize;
                im.h = h as usize;
                im.bpc = bpc;
            }
            if mask && im.bpc == 8 {
                im.to_one_bit();
            }
            if !im.valid() {
                return None;
            }
            let blank = if mask {
                let inverted = num_arr(self.m, d.get(b"Decode")).is_some_and(|v| v.first() == Some(&1.0));
                vec![if inverted { 0 } else { 1 }]
            } else {
                fill_samples(self.fill, cs.as_ref(), im.n, im.bpc)
            };
            im.blank(&f.g.ctm, &self.cfg.regions, &blank)?;
            Some(im)
        });
        let Some(im) = result else {
            self.stats.images_removed += 1;
            self.fail_safe("an inline image that could not be decoded was removed.");
            return;
        };
        for k in [&b"Filter"[..], b"DecodeParms"] {
            d.remove(k);
        }
        d.set(b"Width", Obj::Int(im.w as i64));
        d.set(b"Height", Obj::Int(im.h as i64));
        if !mask {
            d.set(b"BitsPerComponent", Obj::Int(i64::from(im.bpc)));
        }
        self.stats.images += 1;
        let id = self.m.add_flate_stream(d, &im.data);
        let mut res = std::mem::take(&mut f.res);
        let n = self.add_resource(&mut res, b"XObject", b"RdIm", Obj::Ref(id));
        f.res = res;
        f.out.push(Op::new(b"Do", vec![Obj::Name(n)]));
    }

    /// An inline image's colour space as an XObject's (abbreviations
    /// written out, resource names resolved).
    fn inline_cs(&self, o: &Obj, res: &Dict) -> Obj {
        match o {
            Obj::Name(n) => match n.as_slice() {
                b"G" => Obj::name(b"DeviceGray"),
                b"RGB" => Obj::name(b"DeviceRGB"),
                b"CMYK" => Obj::name(b"DeviceCMYK"),
                b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" => o.clone(),
                n => self.lookup(res, b"ColorSpace", n).unwrap_or(Obj::name(b"DeviceGray")),
            },
            Obj::Arr(a) => Obj::Arr(
                a.iter()
                    .map(|x| match x.as_name() {
                        Some(b"I") => Obj::name(b"Indexed"),
                        Some(b"G") => Obj::name(b"DeviceGray"),
                        Some(b"RGB") => Obj::name(b"DeviceRGB"),
                        Some(b"CMYK") => Obj::name(b"DeviceCMYK"),
                        _ => x.clone(),
                    })
                    .collect(),
            ),
            o => o.clone(),
        }
    }

    /// Components of a colour space (and whether it is indexed).
    fn cs_info(&self, cs: &Obj, res: &Dict) -> Option<CsInfo> {
        self.cs_info_depth(cs, res, 0)
    }

    fn cs_info_depth(&self, cs: &Obj, res: &Dict, depth: u32) -> Option<CsInfo> {
        if depth > 8 {
            return None;
        }
        let plain = |n| Some(CsInfo { n, indexed: false });
        match self.m.resolve(cs) {
            Obj::Name(n) => match n.as_slice() {
                b"DeviceGray" | b"G" | b"CalGray" => plain(1),
                b"DeviceRGB" | b"RGB" | b"CalRGB" | b"Lab" => plain(3),
                b"DeviceCMYK" | b"CMYK" => plain(4),
                other => {
                    let o = self.lookup(res, b"ColorSpace", other)?;
                    self.cs_info_depth(&o, res, depth + 1)
                }
            },
            Obj::Arr(a) => {
                let fam = a.first().and_then(Obj::as_name)?;
                match fam {
                    b"Indexed" | b"I" => Some(CsInfo { n: 1, indexed: true }),
                    b"ICCBased" => {
                        let n = a.get(1).and_then(|s| self.m.resolve_dict(s)).and_then(|d| d.get(b"N")).and_then(Obj::as_f64)?;
                        plain(n as usize)
                    }
                    b"Separation" => plain(1),
                    b"DeviceN" => plain(self.m.resolve_arr(a.get(1)?)?.len()),
                    b"CalGray" => plain(1),
                    b"CalRGB" | b"Lab" => plain(3),
                    b"DeviceGray" | b"G" => plain(1),
                    b"DeviceRGB" | b"RGB" => plain(3),
                    b"DeviceCMYK" | b"CMYK" => plain(4),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CsInfo {
    n: usize,
    indexed: bool,
}

/// The rewriter's state for one content stream.
struct Frame {
    out: Vec<Op>,
    res: Dict,
    g: G,
    stack: Vec<G>,
    tm: M,
    tlm: M,
    in_text: bool,
    /// The horizontal position in the current line is unknown (after text
    /// in a font that could not be read).
    x_unknown: bool,
    path: Vec<Op>,
    path_box: R,
    clip: Option<Op>,
    mcs: Vec<Mc>,
    /// Marked content that changed and is closed: its BDC (when it carries
    /// replacement text) and MCID.
    closed_dirty: Vec<(Option<usize>, Option<i64>)>,
    /// Resources (category, name) whose use here was replaced or removed.
    replaced: Vec<(&'static [u8], Vec<u8>)>,
    changed: bool,
}

impl Frame {
    fn new(res: Dict, ctm: M) -> Self {
        Self {
            out: Vec::new(),
            res,
            g: G::new(ctm),
            stack: Vec::new(),
            tm: IDENTITY,
            tlm: IDENTITY,
            in_text: false,
            x_unknown: false,
            path: Vec::new(),
            path_box: R::empty(),
            clip: None,
            mcs: Vec::new(),
            closed_dirty: Vec::new(),
            replaced: Vec::new(),
            changed: false,
        }
    }
}

/// How far a stroke reaches beyond its path, in page space (generous: miter
/// joins included).
fn stroke_extent(g: &G) -> f64 {
    let s = (g.ctm[0].hypot(g.ctm[1])).max(g.ctm[2].hypot(g.ctm[3]));
    (g.lw.abs() * s).max(1.0) * 2.0
}

fn standard_font(base: &[u8]) -> Option<StandardFont> {
    Some(match base {
        b"Helvetica" | b"Arial" => StandardFont::Helvetica,
        b"Helvetica-Bold" => StandardFont::HelveticaBold,
        b"Helvetica-Oblique" => StandardFont::HelveticaOblique,
        b"Helvetica-BoldOblique" => StandardFont::HelveticaBoldOblique,
        b"Courier" => StandardFont::Courier,
        b"Courier-Bold" => StandardFont::CourierBold,
        b"Courier-Oblique" => StandardFont::CourierOblique,
        b"Courier-BoldOblique" => StandardFont::CourierBoldOblique,
        b"Times-Roman" => StandardFont::TimesRoman,
        b"Times-Bold" => StandardFont::TimesBold,
        b"Times-Italic" => StandardFont::TimesItalic,
        b"Times-BoldItalic" => StandardFont::TimesBoldItalic,
        b"Symbol" => StandardFont::Symbol,
        b"ZapfDingbats" => StandardFont::ZapfDingBats,
        _ => return None,
    })
}

fn full_filter(n: &[u8]) -> Vec<u8> {
    match n {
        b"AHx" => b"ASCIIHexDecode".to_vec(),
        b"A85" => b"ASCII85Decode".to_vec(),
        b"LZW" => b"LZWDecode".to_vec(),
        b"Fl" => b"FlateDecode".to_vec(),
        b"RL" => b"RunLengthDecode".to_vec(),
        b"CCF" => b"CCITTFaxDecode".to_vec(),
        b"DCT" => b"DCTDecode".to_vec(),
        n => n.to_vec(),
    }
}

/// Decode inline image data (its dictionary with full names) through
/// hayro: a stream object is made of it.
fn decode_inline(d: &Dict, data: &[u8]) -> Option<(Vec<u8>, Option<(u32, u32, u8)>)> {
    if !d.contains(b"Filter") {
        return Some((data.to_vec(), None));
    }
    let mut sd = Dict::new();
    for k in [&b"Filter"[..], b"DecodeParms", b"Width", b"Height", b"BitsPerComponent"] {
        if let Some(v) = d.get(k) {
            sd.set(k, v.clone());
        }
    }
    let mut bytes = Vec::new();
    model::write_obj(&mut bytes, &Obj::Dict(sd.with(b"Length", Obj::Int(data.len() as i64))), &|_| None);
    bytes.extend_from_slice(b"\nstream\n");
    bytes.extend_from_slice(data);
    bytes.extend_from_slice(b"\nendstream");
    let s = Stream::from_bytes(&bytes)?;
    let params = ImageDecodeParams {
        is_indexed: false,
        bpc: d.get(b"BitsPerComponent").and_then(Obj::as_f64).map(|v| v as u8),
        num_components: None,
        target_dimension: None,
        width: d.get(b"Width").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
        height: d.get(b"Height").and_then(Obj::as_f64).unwrap_or(0.0) as u32,
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.decoded_image(&params).ok())).ok().flatten()?;
    let i = r.image_data.as_ref().map(|i| (i.width, i.height, i.bits_per_component));
    Some((r.data.into_owned(), i))
}

/// Sample values of the blanking colour: the fill colour in device colour
/// spaces of 8 bits, else zero.
fn fill_samples(fill: [f32; 3], cs: Option<&Obj>, n: usize, bpc: u8) -> Vec<u16> {
    let max = if bpc >= 16 { 65535.0 } else { f64::from((1u32 << bpc.min(16)) - 1) };
    let v = |x: f32| (f64::from(x.clamp(0.0, 1.0)) * max).round() as u16;
    let name = cs.and_then(Obj::as_name);
    match (name, n) {
        (Some(b"DeviceRGB"), 3) => vec![v(fill[0]), v(fill[1]), v(fill[2])],
        (Some(b"DeviceGray"), 1) => vec![v(0.299 * fill[0] + 0.587 * fill[1] + 0.114 * fill[2])],
        (Some(b"DeviceCMYK"), 4) => {
            let k = 1.0 - fill[0].max(fill[1]).max(fill[2]);
            let c = |x: f32| if k >= 1.0 { 0.0 } else { (1.0 - x - k) / (1.0 - k) };
            vec![v(c(fill[0])), v(c(fill[1])), v(c(fill[2])), v(k)]
        }
        _ => vec![0; n.max(1)],
    }
}

/// Decoded image samples.
struct Img {
    w: usize,
    h: usize,
    bpc: u8,
    n: usize,
    data: Vec<u8>,
}

impl Img {
    fn from_dict(d: &Dict, mask: bool, n: Option<usize>, data: Vec<u8>) -> Option<Img> {
        let w = d.get(b"Width").and_then(Obj::as_f64)? as usize;
        let h = d.get(b"Height").and_then(Obj::as_f64)? as usize;
        let bpc = if mask { 1 } else { d.get(b"BitsPerComponent").and_then(Obj::as_f64).unwrap_or(8.0) as u8 };
        let n = if mask { 1 } else { n.unwrap_or(1) };
        Some(Img { w, h, bpc, n, data })
    }

    fn row_bytes(&self) -> usize {
        (self.w * self.n * self.bpc as usize).div_ceil(8)
    }

    fn valid(&mut self) -> bool {
        if self.w == 0 || self.h == 0 || !matches!(self.bpc, 1 | 2 | 4 | 8 | 16) || self.n == 0 || self.n > 32 {
            return false;
        }
        let need = self.row_bytes().checked_mul(self.h);
        match need {
            Some(need) if self.data.len() >= need => {
                self.data.truncate(need);
                true
            }
            _ => false,
        }
    }

    /// 8-bit samples (one component) packed to 1 bit (>= 128 is 1).
    fn to_one_bit(&mut self) {
        let row = self.w.div_ceil(8);
        let mut out = vec![0u8; row * self.h];
        for y in 0..self.h {
            for x in 0..self.w {
                if self.data.get(y * self.w + x).is_some_and(|&v| v >= 128) {
                    out[y * row + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        self.data = out;
        self.bpc = 1;
        self.n = 1;
    }

    fn set(&mut self, x: usize, y: usize, values: &[u16]) {
        let row = self.row_bytes();
        let bpc = self.bpc as usize;
        for c in 0..self.n {
            let v = values.get(c).copied().unwrap_or(0);
            let bit = (x * self.n + c) * bpc;
            let base = y * row;
            match bpc {
                8 => self.data[base + bit / 8] = v as u8,
                16 => {
                    self.data[base + bit / 8] = (v >> 8) as u8;
                    self.data[base + bit / 8 + 1] = v as u8;
                }
                _ => {
                    let byte = base + bit / 8;
                    let shift = 8 - bpc - (bit % 8);
                    let mask = (((1u16 << bpc) - 1) as u8) << shift;
                    self.data[byte] = (self.data[byte] & !mask) | (((v as u8) << shift) & mask);
                }
            }
        }
    }

    /// Overwrite every sample whose pixel meets an area (the image is drawn
    /// into the unit square under `ctm`). `None` if `ctm` cannot be
    /// inverted (the image then cannot be placed: it goes).
    fn blank(&mut self, ctm: &M, regions: &[R], values: &[u16]) -> Option<()> {
        let inv = invert(ctm)?;
        for g in regions {
            // The area in the image's unit square (its bounding box there).
            let u = g.map(&inv);
            if u.x1 <= 0.0 || u.x0 >= 1.0 || u.y1 <= 0.0 || u.y0 >= 1.0 {
                continue;
            }
            let (w, h) = (self.w as f64, self.h as f64);
            let c0 = (u.x0 * w).floor().max(0.0) as usize;
            let c1 = ((u.x1 * w).ceil().min(w) as usize).max(c0);
            // Row 0 is the top of the image (v = 1).
            let r0 = ((1.0 - u.y1) * h).floor().max(0.0) as usize;
            let r1 = (((1.0 - u.y0) * h).ceil().min(h) as usize).max(r0);
            for y in r0..r1.min(self.h) {
                for x in c0..c1.min(self.w) {
                    self.set(x, y, values);
                }
            }
        }
        Some(())
    }
}

// ------------------------------------------------------------------ marks

/// Draw the redaction marks (wrapped in q .. Q, after the page content).
fn draw_marks(out: &mut Vec<u8>, marks: &[Mark], font: Option<&[u8]>) {
    use std::io::Write;
    let num = |out: &mut Vec<u8>, v: f64| {
        model::real(out, v);
        out.push(b' ');
    };
    for mk in marks {
        let r = mk.rect;
        out.extend_from_slice(b"q\n");
        if let Some(c) = mk.fill {
            for v in c {
                num(out, f64::from(v));
            }
            out.extend_from_slice(b"rg\n");
            for v in [r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0] {
                num(out, v);
            }
            out.extend_from_slice(b"re f\n");
        }
        if let (Some(text), Some(font)) = (&mk.overlay, font) {
            let bytes: Vec<u8> = text.chars().map(|c| if (c as u32) < 256 && c != '\r' && c != '\n' { c as u8 } else { b'?' }).collect();
            let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
            if !bytes.is_empty() && w > 0.0 && h > 0.0 {
                // Helvetica: about half an em per character.
                let size = (h * 0.75).min(12.0).min(w / (bytes.len() as f64 * 0.56)).max(1.0);
                let dark = mk.fill.is_none_or(|c| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2] < 0.5);
                let tc = if dark && mk.fill.is_some() { 1.0 } else { 0.0 };
                let tw = bytes.len() as f64 * 0.56 * size;
                let x = r.x0 + ((w - tw) / 2.0).max(0.0);
                let y = r.y0 + (h - size * 0.72) / 2.0;
                for v in [r.x0, r.y0, w, h] {
                    num(out, v);
                }
                out.extend_from_slice(b"re W n\n");
                for _ in 0..3 {
                    num(out, tc);
                }
                out.extend_from_slice(b"rg BT /");
                out.extend_from_slice(font);
                out.push(b' ');
                num(out, size);
                out.extend_from_slice(b"Tf 1 0 0 1 ");
                num(out, x);
                num(out, y);
                out.extend_from_slice(b"Tm ");
                crate::writer::string(out, &bytes);
                let _ = write!(out, " Tj ET\n");
            }
        }
        out.extend_from_slice(b"Q\n");
    }
}

// --------------------------------------------------------------- raster

/// Replace page `page` by an image of itself (rendered from `bytes`, the
/// model as written now), with the areas painted over in the pixels, and
/// the marks drawn again on top.
fn rasterize_page(m: &mut Model<'_>, bytes: &[u8], page: usize, marks: &[Mark], dpi: f32) -> Result<(), String> {
    use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let pdf = hayro_syntax::Pdf::new(Arc::new(bytes.to_vec())).map_err(|_| "the rewritten page could not be read".to_string())?;
    let pages = pdf.pages();
    let p = pages.get(page).ok_or("no such page")?;
    let (w, h) = p.render_dimensions();
    let mut scale = (dpi / 72.0).max(0.1);
    let longest = w.max(h).max(1.0);
    if longest * scale > 12000.0 {
        scale = 12000.0 / longest;
    }
    let cache = RenderCache::new();
    let settings = InterpreterSettings { render_content: RenderContent::PAGE, ..Default::default() };
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hayro::render(p, &cache, &settings, &RenderSettings::default(), &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE })
    }))
    .map_err(|_| "the renderer failed".to_string())?;
    let (pw, ph) = (pix.width() as usize, pix.height() as usize);
    if pw == 0 || ph == 0 {
        return Err("the page has no area".into());
    }
    let rgba = pix.data_as_u8_slice();
    let mut rgb = Vec::with_capacity(pw * ph * 3);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    // User space to pixels.
    let t = p.initial_transform(true).as_coeffs();
    let s = f64::from(scale);
    let to_px = mul(&t, &[s, 0.0, 0.0, s, 0.0, 0.0]);
    for mk in marks {
        let c = mk.fill.unwrap_or([0.0, 0.0, 0.0]);
        let col = [(c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8];
        let r = mk.rect.map(&to_px);
        let x0 = r.x0.floor().max(0.0) as usize;
        let y0 = r.y0.floor().max(0.0) as usize;
        let x1 = (r.x1.ceil().max(0.0) as usize).min(pw);
        let y1 = (r.y1.ceil().max(0.0) as usize).min(ph);
        for y in y0..y1 {
            for x in x0..x1 {
                rgb[(y * pw + x) * 3..(y * pw + x) * 3 + 3].copy_from_slice(&col);
            }
        }
    }
    let img = Dict::new()
        .with(b"Type", Obj::name(b"XObject"))
        .with(b"Subtype", Obj::name(b"Image"))
        .with(b"Width", Obj::Int(pw as i64))
        .with(b"Height", Obj::Int(ph as i64))
        .with(b"ColorSpace", Obj::name(b"DeviceRGB"))
        .with(b"BitsPerComponent", Obj::Int(8));
    let img = m.add_flate_stream(img, &rgb);
    // The image's unit square to pixels, then back to user space.
    let inv = invert(&to_px).ok_or("the page cannot be placed")?;
    let place = mul(&[pw as f64, 0.0, 0.0, -(ph as f64), 0.0, ph as f64], &inv);
    let mut data = b"q ".to_vec();
    for v in place {
        model::real(&mut data, v);
        data.push(b' ');
    }
    data.extend_from_slice(b"cm /RdPage Do Q\n");
    let mut res = Dict::new().with(b"XObject", Obj::Dict(Dict::new().with(b"RdPage", Obj::Ref(img))));
    if marks.iter().any(|mk| mk.overlay.is_some()) {
        let font = Dict::new()
            .with(b"Type", Obj::name(b"Font"))
            .with(b"Subtype", Obj::name(b"Type1"))
            .with(b"BaseFont", Obj::name(b"Helvetica"))
            .with(b"Encoding", Obj::name(b"WinAnsiEncoding"));
        let fid = m.add(Obj::Dict(font));
        res.set(b"Font", Obj::Dict(Dict::new().with(b"RdF1", Obj::Ref(fid))));
        draw_marks(&mut data, marks, Some(b"RdF1"));
    } else {
        draw_marks(&mut data, marks, None);
    }
    let cid = m.add_flate_stream(Dict::new(), &data);
    let pid = m.pages[page];
    let pd = m.dict_mut(pid).ok_or("no page")?;
    pd.set(b"Contents", Obj::Ref(cid));
    pd.set(b"Resources", Obj::Dict(res));
    for k in [&b"Thumb"[..], b"PieceInfo", b"Metadata", b"Group"] {
        pd.remove(k);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrices_compose_in_pdf_order() {
        let scale = [2.0, 0.0, 0.0, 2.0, 0.0, 0.0];
        let shift = [1.0, 0.0, 0.0, 1.0, 10.0, 0.0];
        // Scale first, then shift.
        assert_eq!(apply_m(&mul(&scale, &shift), 1.0, 1.0), (12.0, 2.0));
        let m = [0.0, 2.0, -3.0, 0.0, 5.0, 7.0];
        let i = invert(&m).unwrap();
        let (x, y) = apply_m(&mul(&m, &i), 3.0, 4.0);
        assert!((x - 3.0).abs() < 1e-9 && (y - 4.0).abs() < 1e-9);
        assert!(invert(&[1.0, 2.0, 2.0, 4.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn boxes_touch_only_with_area_unless_flat() {
        let a = R::new([0.0, 0.0, 10.0, 10.0]).unwrap();
        let b = R::new([10.0, 0.0, 20.0, 10.0]).unwrap();
        assert!(!a.touches(&b));
        let line = R::new([10.0, 2.0, 10.0, 3.0]).unwrap();
        assert!(line.touches(&a));
        assert!(R::new([2.0, 2.0, 3.0, 3.0]).unwrap().inside(&a));
    }

    #[test]
    fn samples_are_set_at_any_depth() {
        let mut img = Img { w: 3, h: 1, bpc: 1, n: 1, data: vec![0b0000_0000] };
        img.set(1, 0, &[1]);
        assert_eq!(img.data, vec![0b0100_0000]);
        let mut img = Img { w: 2, h: 1, bpc: 4, n: 2, data: vec![0x00, 0x00] };
        img.set(1, 0, &[0xA, 0x5]);
        assert_eq!(img.data, vec![0x00, 0xA5]);
        let mut img = Img { w: 2, h: 2, bpc: 8, n: 1, data: vec![9; 4] };
        // The right half of the image, drawn at (0,0)-(100,100).
        img.blank(&[100.0, 0.0, 0.0, 100.0, 0.0, 0.0], &[R::new([60.0, 0.0, 100.0, 100.0]).unwrap()], &[0]).unwrap();
        assert_eq!(img.data, vec![9, 0, 9, 0]);
    }
}
