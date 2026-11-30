//! Annotations: text markup (highlight, underline, strike-out) from a text
//! selection, sticky notes and freehand ink, each with its own appearance
//! stream (`/AP /N`) so that every reader shows it the same way; listing,
//! hit testing, deleting and editing the text of existing ones.

use pdfrust_core::kurbo::{Affine, Point, Rect};

use crate::incr::pdf_date_now;
use crate::obj::{decode_text, Dict, Id, Obj};
use crate::session::EditSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Markup {
    Highlight,
    Underline,
    StrikeOut,
}

impl Markup {
    fn subtype(self) -> &'static str {
        match self {
            Markup::Highlight => "Highlight",
            Markup::Underline => "Underline",
            Markup::StrikeOut => "StrikeOut",
        }
    }
}

/// An annotation of a page as the editor sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotInfo {
    /// Its object (`None` for one written directly into `/Annots`, which
    /// cannot be told apart reliably and is left alone).
    pub id: Option<Id>,
    pub page: usize,
    pub subtype: String,
    /// Bounding box in page space.
    pub rect: Rect,
    /// Text markup quadrilaterals in page space (upper left, upper right,
    /// lower left, lower right).
    pub quads: Vec<[Point; 4]>,
    pub contents: String,
    pub author: String,
    pub color: Option<[f32; 3]>,
}

impl AnnotInfo {
    /// Whether it carries a text the user edits in a popup (a sticky note).
    pub fn is_note(&self) -> bool {
        self.subtype == "Text"
    }

    /// Whether `p` (page space) is on it: inside one of its quadrilaterals
    /// (text markup), else inside its rectangle.
    pub fn hit(&self, p: Point) -> bool {
        if self.quads.is_empty() {
            return self.rect.inflate(1.0, 1.0).contains(p);
        }
        self.quads.iter().any(|q| {
            let mut r = Rect::from_points(q[0], q[1]);
            for &c in &q[2..] {
                r = r.union_pt(c);
            }
            r.contains(p)
        })
    }
}

/// Annotation flags (/F), PDF 32000 12.5.3.
pub mod flags {
    pub const INVISIBLE: i64 = 1;
    pub const HIDDEN: i64 = 2;
    pub const PRINT: i64 = 4;
    pub const NO_ZOOM: i64 = 8;
    pub const NO_ROTATE: i64 = 16;
    pub const NO_VIEW: i64 = 32;
    pub const READ_ONLY: i64 = 64;
    pub const LOCKED: i64 = 128;
}

/// Subtypes that are not annotations a user makes or edits here.
fn is_editable_subtype(s: &str) -> bool {
    !matches!(s, "Widget" | "Link" | "Popup" | "Screen" | "Movie" | "Sound" | "PrinterMark" | "TrapNet" | "Watermark" | "3D" | "RichMedia")
}

fn num(out: &mut String, v: f64) {
    let mut b = Vec::new();
    crate::obj::write_real(&mut b, v);
    out.push_str(std::str::from_utf8(&b).unwrap_or("0"));
}

/// `x y` with a trailing space.
fn pt(out: &mut String, p: Point) {
    num(out, p.x);
    out.push(' ');
    num(out, p.y);
    out.push(' ');
}

fn color_op(out: &mut String, c: [f32; 3], stroke: bool) {
    for v in c {
        num(out, v as f64);
        out.push(' ');
    }
    out.push_str(if stroke { "RG\n" } else { "rg\n" });
}

/// A form XObject for an appearance.
pub(crate) fn form_xobject(bbox: Rect, matrix: Option<Affine>, resources: Dict, content: String) -> Obj {
    let mut d = Dict::new()
        .with("Type", Obj::name("XObject"))
        .with("Subtype", Obj::name("Form"))
        .with("FormType", Obj::Int(1))
        .with("BBox", Obj::nums(&[bbox.x0, bbox.y0, bbox.x1, bbox.y1]))
        .with("Resources", Obj::Dict(resources));
    if let Some(m) = matrix {
        d.set("Matrix", Obj::nums(&m.as_coeffs()));
    }
    Obj::Stream(d, content.into_bytes())
}

fn ext_gstate(opacity: f32, multiply: bool) -> Dict {
    let mut gs = Dict::new().with("Type", Obj::name("ExtGState")).with("CA", Obj::num(opacity as f64)).with("ca", Obj::num(opacity as f64));
    if multiply {
        gs.set("BM", Obj::name("Multiply"));
    }
    Dict::new().with("ExtGState", Obj::Dict(Dict::new().with("GS0", Obj::Dict(gs))))
}

fn rect_obj(r: Rect) -> Obj {
    Obj::nums(&[r.x0, r.y0, r.x1, r.y1])
}

fn color_obj(c: [f32; 3]) -> Obj {
    Obj::Array(c.iter().map(|&v| Obj::num((v as f64 * 1000.0).round() / 1000.0)).collect())
}

/// The four corners (in user space) of a page-space rectangle, in the
/// order of `/QuadPoints`: upper left, upper right, lower left, lower right
/// of the text as the page shows it.
fn quad_of(to_user: Affine, r: Rect) -> [Point; 4] {
    [
        to_user * Point::new(r.x0, r.y0),
        to_user * Point::new(r.x1, r.y0),
        to_user * Point::new(r.x0, r.y1),
        to_user * Point::new(r.x1, r.y1),
    ]
}

fn bbox(points: impl IntoIterator<Item = Point>) -> Option<Rect> {
    let mut it = points.into_iter();
    let first = it.next()?;
    Some(it.fold(Rect::from_points(first, first), |r, p| r.union_pt(p)))
}

impl EditSession {
    /// The entries every annotation made here has.
    pub(crate) fn annot_base(&mut self, page: usize, subtype: &str, rect: Rect, color: [f32; 3]) -> Dict {
        self.seq += 1;
        let now = pdf_date_now();
        let page_id = self.pages[page].id;
        Dict::new()
            .with("Type", Obj::name("Annot"))
            .with("Subtype", Obj::name(subtype))
            .with("Rect", rect_obj(rect))
            .with("P", Obj::reference(page_id))
            .with("NM", Obj::text(&format!("pdfrust-{}-{}", now.trim_start_matches("D:"), self.seq)))
            .with("T", Obj::text(&self.author.clone()))
            .with("M", Obj::text(&now))
            .with("CreationDate", Obj::text(&now))
            .with("C", color_obj(color))
            // No border of its own (types that have one write /BS).
            .with("Border", Obj::nums(&[0.0, 0.0, 0.0]))
            // Printed, as the page is.
            .with("F", Obj::Int(flags::PRINT))
    }

    /// Add `annot` (with its appearance `ap`) to `page`.
    pub(crate) fn insert_annot(&mut self, page: usize, mut annot: Dict, ap: Obj) -> Id {
        let ap_id = self.add(ap);
        annot.set("AP", Obj::Dict(Dict::new().with("N", Obj::reference(ap_id))));
        let id = self.add(Obj::Dict(annot));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        id
    }

    /// Highlight, underline or strike out the text covered by `rects`
    /// (page space: the rectangles of a text selection, one per line).
    pub fn add_markup(&mut self, page: usize, kind: Markup, rects: &[Rect], color: [f32; 3]) -> Result<Id, String> {
        self.add_markup_with_opacity(page, kind, rects, color, 1.0)
    }

    /// [`EditSession::add_markup`] with an opacity (`/CA`, 0..1) given at
    /// creation; the appearance is drawn with it.
    pub fn add_markup_with_opacity(&mut self, page: usize, kind: Markup, rects: &[Rect], color: [f32; 3], opacity: f32) -> Result<Id, String> {
        let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        let rects: Vec<Rect> = rects.iter().copied().filter(|r| r.width() > 0.0 && r.height() > 0.0).collect();
        if rects.is_empty() {
            return Err("nothing selected".into());
        }
        let to_user = geo.to_page.inverse();
        let quads: Vec<[Point; 4]> = rects.iter().map(|&r| quad_of(to_user, r)).collect();
        let mut content = String::new();
        let multiply = kind == Markup::Highlight;
        let mut grow = 0.0f64;
        content.push_str("/GS0 gs\n");
        match kind {
            Markup::Highlight => {
                color_op(&mut content, color, false);
                for q in &quads {
                    let [ul, ur, ll, lr] = *q;
                    pt(&mut content, ll);
                    content.push_str("m ");
                    pt(&mut content, lr);
                    content.push_str("l ");
                    pt(&mut content, ur);
                    content.push_str("l ");
                    pt(&mut content, ul);
                    content.push_str("l h\n");
                }
                content.push_str("f\n");
            }
            Markup::Underline | Markup::StrikeOut => {
                color_op(&mut content, color, true);
                for q in &quads {
                    let [ul, ur, ll, lr] = *q;
                    let h = (ul - ll).hypot();
                    let w = (h / 14.0).max(0.6);
                    grow = grow.max(w);
                    // From the bottom of the box (the descent) up.
                    let f = if kind == Markup::Underline { 0.06 + w / h.max(1e-6) * 0.5 } else { 0.5 };
                    let a = ll + (ul - ll) * f;
                    let b = lr + (ur - lr) * f;
                    num(&mut content, w);
                    content.push_str(" w ");
                    pt(&mut content, a);
                    content.push_str("m ");
                    pt(&mut content, b);
                    content.push_str("l S\n");
                }
            }
        }
        let rect = bbox(quads.iter().flatten().copied()).unwrap_or_default().inflate(grow + 0.5, grow + 0.5);
        let opacity = (opacity as f64 * 1000.0).round() / 1000.0;
        let ap = form_xobject(rect, None, ext_gstate(opacity as f32, multiply), content);
        let mut annot = self.annot_base(page, kind.subtype(), rect, color);
        annot.set("QuadPoints", Obj::nums(&quads.iter().flatten().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>()));
        if opacity < 1.0 {
            annot.set("CA", Obj::num(opacity));
        } else if multiply {
            annot.set("CA", Obj::Int(1));
        }
        Ok(self.insert_annot(page, annot, ap))
    }

    /// A sticky note centred on `at` (page space), upright as the page is
    /// shown, with `text`, and its popup.
    ///
    /// The note has `NoRotate` (and `NoZoom`), as notes have: a reader keeps
    /// the upper left corner of `/Rect` where it is and draws the
    /// appearance upright however the page is turned. So the appearance is
    /// not turned here, and `/Rect` is the unturned square whose upper left
    /// corner (in user space) is the note's upper left corner as the page
    /// is shown.
    pub fn add_note(&mut self, page: usize, at: Point, text: &str, color: [f32; 3]) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        const S: f64 = 20.0;
        let (px, py) = (
            (at.x - S * 0.5).clamp(0.0, (geo.size.0 - S).max(0.0)),
            (at.y - S * 0.5).clamp(0.0, (geo.size.1 - S).max(0.0)),
        );
        let corner = geo.to_user(Point::new(px, py));
        // S points as shown: S / `/UserUnit` user space units (the
        // appearance's S x S box is fitted to /Rect).
        let su = geo.to_user_len(S);
        let rect = Rect::new(corner.x, corner.y - su, corner.x + su, corner.y);
        let mut c = String::new();
        // A speech bubble in the colour, outlined, with three lines of "text".
        color_op(&mut c, color, false);
        c.push_str("0.25 0.25 0.25 RG 0.8 w 1 j\n");
        c.push_str("1.5 18.5 m 18.5 18.5 l 18.5 6 l 9 6 l 4.5 1.5 l 4.5 6 l 1.5 6 l h B\n");
        c.push_str("0.2 0.2 0.2 RG 1.1 w 1 J\n4.5 14.5 m 15.5 14.5 l S\n4.5 11.5 m 15.5 11.5 l S\n4.5 8.8 m 11.5 8.8 l S\n");
        let ap = form_xobject(Rect::new(0.0, 0.0, S, S), None, Dict::new(), c);
        let mut annot = self.annot_base(page, "Text", rect, color);
        annot.set("Contents", Obj::text(&crate::font::nfc(text)));
        annot.set("Name", Obj::name("Comment"));
        annot.set("Open", Obj::Bool(false));
        annot.set("F", Obj::Int(flags::PRINT | flags::NO_ZOOM | flags::NO_ROTATE));
        let id = self.insert_annot(page, annot, ap);
        self.add_popup(page, id, Point::new(px + S + 4.0, py))?;
        Ok(id)
    }

    /// A popup for annotation `parent` with its upper left corner at `at`
    /// (page space), closed; added after it to the page's `/Annots`.
    pub(crate) fn add_popup(&mut self, page: usize, parent: Id, at: Point) -> Result<Id, String> {
        let geo = *self.page_count_check(page)?;
        let (w, h) = (200.0f64.min(geo.size.0), 120.0f64.min(geo.size.1));
        let at = Point::new(at.x.min(geo.size.0 - w).max(0.0), at.y.min(geo.size.1 - h).max(0.0));
        let corner = geo.to_user(at);
        let (w, h) = (geo.to_user_len(w), geo.to_user_len(h));
        let popup = Dict::new()
            .with("Type", Obj::name("Annot"))
            .with("Subtype", Obj::name("Popup"))
            .with("Rect", rect_obj(Rect::new(corner.x, corner.y - h, corner.x + w, corner.y)))
            .with("P", Obj::reference(geo.id))
            .with("Parent", Obj::reference(parent))
            .with("Open", Obj::Bool(false))
            .with("F", Obj::Int(flags::NO_ZOOM | flags::NO_ROTATE));
        let pid = self.add(Obj::Dict(popup));
        let mut d = self.get_dict(parent).ok_or("the annotation is missing")?;
        d.set("Popup", Obj::reference(pid));
        self.put(parent, Obj::Dict(d));
        let mut annots = self.page_annots(page);
        let at = annots.iter().position(|a| a.as_ref_id() == Some(parent)).map_or(annots.len(), |i| i + 1);
        annots.insert(at, Obj::reference(pid));
        self.set_page_annots(page, annots);
        Ok(pid)
    }

    /// Freehand ink: `strokes` are polylines in page space, `width` in points.
    pub fn add_ink(&mut self, page: usize, strokes: &[Vec<Point>], color: [f32; 3], width: f64) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        let to_user = geo.to_page.inverse();
        let strokes: Vec<Vec<Point>> =
            strokes.iter().filter(|s| !s.is_empty()).map(|s| s.iter().map(|&p| to_user * p).collect()).collect();
        let Some(rect) = bbox(strokes.iter().flatten().copied()) else { return Err("nothing drawn".into()) };
        // `width` is in points as shown; the appearance and /BS are in
        // user space units.
        let width = geo.to_user_len(width);
        let rect = rect.inflate(width, width);
        let mut c = String::new();
        color_op(&mut c, color, true);
        num(&mut c, width);
        c.push_str(" w 1 J 1 j\n");
        for s in &strokes {
            pt(&mut c, s[0]);
            c.push_str("m\n");
            if s.len() == 1 {
                pt(&mut c, s[0]);
                c.push_str("l\n");
            }
            for &p in &s[1..] {
                pt(&mut c, p);
                c.push_str("l\n");
            }
            c.push_str("S\n");
        }
        let ap = form_xobject(rect, None, Dict::new(), c);
        let mut annot = self.annot_base(page, "Ink", rect, color);
        annot.set(
            "InkList",
            Obj::Array(strokes.iter().map(|s| Obj::nums(&s.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>())).collect()),
        );
        annot.set("BS", Obj::Dict(Dict::new().with("W", Obj::num(width))));
        Ok(self.insert_annot(page, annot, ap))
    }

    /// The annotations of `page` a user can select (not form fields, links
    /// or popups; not hidden ones), in drawing order.
    pub fn annotations(&self, page: usize) -> Vec<AnnotInfo> {
        let Some(geo) = self.pages.get(page).copied() else { return Vec::new() };
        let mut out = Vec::new();
        for entry in self.page_annots(page) {
            let id = entry.as_ref_id();
            let Some(Obj::Dict(d)) = self.resolve(&entry) else { continue };
            let subtype = d.name("Subtype").map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default();
            if !is_editable_subtype(&subtype) {
                continue;
            }
            let f = d.get("F").and_then(|f| self.resolve(f)).and_then(|f| f.as_f64()).unwrap_or(0.0) as i64;
            if f & flags::HIDDEN != 0 {
                continue;
            }
            let Some(Obj::Array(r)) = d.get("Rect").and_then(|r| self.resolve(r)) else { continue };
            let v: Vec<f64> = r.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect();
            if v.len() != 4 {
                continue;
            }
            let (x0, y0, x1, y1) = (v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3]));
            let rect = if f & flags::NO_ROTATE != 0 {
                // Drawn upright with the upper left corner of /Rect fixed,
                // its size scaled by `/UserUnit` as the page is.
                let c = geo.to_page * Point::new(x0, y1);
                Rect::new(c.x, c.y, c.x + (x1 - x0) * geo.unit, c.y + (y1 - y0) * geo.unit)
            } else {
                geo.user_rect_to_page([x0, y0, x1, y1])
            };
            let quads = match d.get("QuadPoints").and_then(|q| self.resolve(q)) {
                Some(Obj::Array(q)) => {
                    let v: Vec<f64> = q.iter().filter_map(Obj::as_f64).collect();
                    v.chunks_exact(8)
                        .map(|c| {
                            let p = |i: usize| geo.to_page * Point::new(c[i], c[i + 1]);
                            [p(0), p(2), p(4), p(6)]
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            let text = |k: &str| match d.get(k).and_then(|o| self.resolve(o)) {
                Some(Obj::Str(s)) => decode_text(&s),
                _ => String::new(),
            };
            let color = match d.get("C").and_then(|c| self.resolve(c)) {
                Some(Obj::Array(c)) if c.len() == 3 => {
                    let v: Vec<f32> = c.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                    (v.len() == 3).then(|| [v[0], v[1], v[2]])
                }
                _ => None,
            };
            out.push(AnnotInfo { id, page, subtype, rect, quads, contents: text("Contents"), author: text("T"), color });
        }
        out
    }

    /// The topmost selectable annotation under `p` (page space).
    pub fn annotation_at(&self, page: usize, p: Point) -> Option<AnnotInfo> {
        self.annotations(page).into_iter().rev().find(|a| a.id.is_some() && a.hit(p))
    }

    /// Remove annotation `id` (and its popup) from `page`.
    /// Remove annotation `id` (and its popup) from `page`. One this session
    /// made is forgotten (with its appearance and popup): it is not
    /// written by a save. False when the document's permissions do not
    /// allow it.
    ///
    /// A locked annotation (`/F` Locked) is not deleted (false); see
    /// [`EditSession::delete_annotation_checked`] to delete it anyway.
    pub fn delete_annotation(&mut self, page: usize, id: Id) -> bool {
        self.delete_annotation_checked(page, id, false).is_ok()
    }

    /// [`EditSession::delete_annotation`] that says why not: the
    /// permissions, a locked annotation (unless `force`), or no such
    /// annotation on the page. Its replies go with it, locked or not.
    pub fn delete_annotation_checked(&mut self, page: usize, id: Id, force: bool) -> Result<(), String> {
        self.check_annotate()?;
        if !force && self.is_locked_annotation(id) {
            return Err("the annotation is locked".into());
        }
        if self.remove_annotation(page, id) {
            Ok(())
        } else {
            Err("the annotation is not on the page".into())
        }
    }

    /// Whether annotation `id` has the Locked flag.
    pub(crate) fn is_locked_annotation(&self, id: Id) -> bool {
        self.get_dict(id).is_some_and(|d| {
            let f = d.get("F").and_then(|f| self.resolve(f)).and_then(|f| f.as_f64()).unwrap_or(0.0) as i64;
            f & flags::LOCKED != 0
        })
    }

    fn remove_annotation(&mut self, page: usize, id: Id) -> bool {
        let annots = self.page_annots(page);
        let popup = self.get_dict(id).and_then(|d| d.get("Popup").and_then(Obj::as_ref_id));
        let kept: Vec<Obj> =
            annots.iter().filter(|a| a.as_ref_id() != Some(id) && (popup.is_none() || a.as_ref_id() != popup)).cloned().collect();
        if kept.len() == annots.len() {
            return false;
        }
        self.set_page_annots(page, kept);
        self.drop_new_tree(id, None);
        // Its replies and states (not grouped annotations, which stand on
        // their own) go with it.
        let replies: Vec<Id> = self
            .page_annots(page)
            .iter()
            .filter_map(Obj::as_ref_id)
            .filter(|&r| {
                self.get_dict(r).is_some_and(|d| d.get("IRT").and_then(Obj::as_ref_id) == Some(id) && d.name("RT") != Some(b"Group"))
            })
            .collect();
        for r in replies {
            self.remove_annotation(page, r);
        }
        true
    }

    /// Set the text (`/Contents`) of annotation `id` (NFC-normalized). A
    /// rich-text version (`/RC`), which readers would show instead, is
    /// removed. False when nothing changed or the document's permissions do
    /// not allow it.
    pub fn set_annotation_text(&mut self, id: Id, text: &str) -> bool {
        if self.check_annotate().is_err() {
            return false;
        }
        let Some(mut d) = self.get_dict(id) else { return false };
        // Annotations that show their text (free text, captions, measured
        // values) are drawn again with it.
        let shows_text = d.name("Subtype") == Some(b"FreeText") || d.get("Cap") == Some(&Obj::Bool(true));
        if shows_text {
            if let Some(page) = self.page_of_annotation(id) {
                return self.edit_annotation(page, id, &crate::model::AnnotEdit::Contents(text.into())).is_ok();
            }
        }
        let text = crate::font::nfc(text);
        let old = match d.get("Contents").and_then(|o| self.resolve(o)) {
            Some(Obj::Str(s)) => decode_text(&s),
            _ => String::new(),
        };
        if old == text && d.get("RC").is_none() {
            return false;
        }
        d.set("Contents", Obj::text(&text));
        d.remove("RC");
        d.set("M", Obj::text(&pdf_date_now()));
        self.put(id, Obj::Dict(d));
        true
    }
}
