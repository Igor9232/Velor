//! Flattening: form fields and/or annotations become part of the page
//! content. Each one's normal appearance is drawn as a form XObject with
//! the matrix that maps its `/BBox` (through its `/Matrix`) onto `/Rect`
//! (PDF 32000 12.5.5), turned back for `NoRotate` annotations on a turned
//! page; then the annotation is removed (its popup too), and flattened
//! fields are pruned from `/AcroForm /Fields` (the form goes when nothing
//! is left). What would not print (`Hidden`, no `Print`) is removed without
//! being drawn, or kept on request. Signatures are left alone unless asked.
//! Everything is an ordinary change of the session (an incremental update).

use std::collections::{HashMap, HashSet};

use pdfrust_core::kurbo::{Affine, Point, Rect};

use crate::exchange::name_matches;
use crate::form::FieldKind;
use crate::obj::{Dict, Id, Obj};
use crate::session::EditSession;

/// What to flatten.
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenOptions {
    /// Form field widgets.
    pub fields: bool,
    /// Other annotations (links and popups only when named in `subtypes`).
    pub annotations: bool,
    /// Only these pages.
    pub pages: Option<Vec<usize>>,
    /// Only annotations of these subtypes (`Highlight`, `Ink`, ...).
    pub subtypes: Option<Vec<String>>,
    /// Only these fields (fully qualified names; a parent stands for the
    /// fields below it).
    pub field_names: Option<Vec<String>>,
    /// Only these annotation or widget objects.
    pub ids: Option<Vec<Id>>,
    /// Signature fields too.
    pub signatures: bool,
    /// Keep what would not print (instead of removing it undrawn).
    pub keep_non_printing: bool,
}

impl Default for FlattenOptions {
    fn default() -> Self {
        FlattenOptions {
            fields: true,
            annotations: true,
            pages: None,
            subtypes: None,
            field_names: None,
            ids: None,
            signatures: false,
            keep_non_printing: false,
        }
    }
}

impl FlattenOptions {
    pub fn fields_only() -> Self {
        FlattenOptions { annotations: false, ..Default::default() }
    }

    pub fn annotations_only() -> Self {
        FlattenOptions { fields: false, ..Default::default() }
    }
}

/// What [`EditSession::flatten`] did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlattenReport {
    /// Annotations and widgets drawn into the page content.
    pub flattened: usize,
    /// Removed without being drawn (they would not print).
    pub removed_unprinted: usize,
    /// Left as they are, and why (no appearance, would not print and
    /// `keep_non_printing`).
    pub kept: Vec<(Id, String)>,
    /// Field objects removed from the field tree.
    pub fields_removed: usize,
    /// The form had no fields left and was removed.
    pub form_removed: bool,
    pub pages: Vec<usize>,
}

fn fmt_num(out: &mut String, v: f64) {
    crate::form::num(out, v);
}

impl EditSession {
    /// The page's `/Rotate` (inherited), 0, 90, 180 or 270.
    fn page_rotation(&self, page: usize) -> i64 {
        let mut id = self.pages[page].id;
        for _ in 0..32 {
            let Some(d) = self.get_dict(id) else { break };
            if let Some(r) = self.val_num(&d, "Rotate") {
                return (r as i64).rem_euclid(360) / 90 * 90;
            }
            match d.get("Parent").and_then(Obj::as_ref_id) {
                Some(p) => id = p,
                None => break,
            }
        }
        0
    }

    /// The page's resources as they apply (its own or inherited), as a
    /// dictionary to write into the page.
    fn page_resources(&self, page: usize) -> Dict {
        let mut id = self.pages[page].id;
        for _ in 0..32 {
            let Some(d) = self.get_dict(id) else { break };
            if let Some(Obj::Dict(r)) = self.val(&d, "Resources") {
                return r;
            }
            match d.get("Parent").and_then(Obj::as_ref_id) {
                Some(p) => id = p,
                None => break,
            }
        }
        Dict::new()
    }

    /// The normal appearance stream of an annotation (by `/AS` when there
    /// are several).
    fn normal_appearance(&self, d: &Dict) -> Option<Id> {
        let Some(Obj::Dict(ap)) = self.val(d, "AP") else { return None };
        match ap.get("N")? {
            Obj::Ref(n, g) => {
                let id = (*n, *g);
                match self.get(id) {
                    Some(Obj::Dict(states)) => {
                        let st = self.val_name(d, "AS")?;
                        states.get(std::str::from_utf8(&st).ok()?)?.as_ref_id()
                    }
                    _ => Some(id),
                }
            }
            Obj::Dict(states) => {
                let st = self.val_name(d, "AS")?;
                states.get(std::str::from_utf8(&st).ok()?)?.as_ref_id()
            }
            _ => None,
        }
    }

    /// The matrix that draws appearance `ap` of an annotation at `rect`.
    fn appearance_matrix(&self, ap: Id, rect: Rect, no_rotate: bool, rotation: i64) -> Option<Affine> {
        let sd = self.fm_stream_dict(ap)?;
        let bb: Vec<f64> = match self.val(&sd, "BBox") {
            Some(Obj::Array(a)) => a.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect(),
            _ => return None,
        };
        if bb.len() != 4 {
            return None;
        }
        let m: Vec<f64> = match self.val(&sd, "Matrix") {
            Some(Obj::Array(a)) => a.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect(),
            _ => Vec::new(),
        };
        let matrix = if m.len() == 6 { Affine::new([m[0], m[1], m[2], m[3], m[4], m[5]]) } else { Affine::IDENTITY };
        let tb = matrix.transform_rect_bbox(Rect::new(bb[0], bb[1], bb[2], bb[3]));
        if tb.width().abs() < 1e-9 || tb.height().abs() < 1e-9 {
            return None;
        }
        let (sx, sy) = (rect.width() / tb.width(), rect.height() / tb.height());
        // Algorithm 8.1: the transformed box is mapped onto /Rect.
        let a = Affine::new([sx, 0.0, 0.0, sy, rect.x0 - tb.x0 * sx, rect.y0 - tb.y0 * sy]);
        if no_rotate && rotation != 0 {
            // Kept upright on a turned page: turned back about its upper
            // left corner.
            let (c, s) = match rotation {
                90 => (0.0, 1.0),
                180 => (-1.0, 0.0),
                270 => (0.0, -1.0),
                _ => (1.0, 0.0),
            };
            let p = Point::new(rect.x0, rect.y1);
            let turn = Affine::translate(p.to_vec2()) * Affine::new([c, s, -s, c, 0.0, 0.0]) * Affine::translate(-p.to_vec2());
            return Some(turn * a);
        }
        Some(a)
    }

    /// Flatten form fields and/or annotations (see [`FlattenOptions`]).
    pub fn flatten(&mut self, opts: &FlattenOptions) -> Result<FlattenReport, String> {
        let p = self.permissions();
        if !(p.modify || p.owner) {
            return Err("the document's permissions do not allow changing its pages".into());
        }
        let mut rep = FlattenReport::default();
        if opts.fields {
            // Fields without appearances get them first.
            self.generate_appearances();
        }
        let fields = self.forms().fields.clone();
        let mut widget_field: HashMap<u32, usize> = HashMap::new();
        for (i, f) in fields.iter().enumerate() {
            for w in &f.widgets {
                widget_field.insert(w.id.0, i);
            }
        }
        let mut removed_widgets: Vec<Id> = Vec::new();
        for page in 0..self.pages.len() {
            if opts.pages.as_ref().is_some_and(|ps| !ps.contains(&page)) {
                continue;
            }
            let rotation = self.page_rotation(page);
            let annots = self.page_annots(page);
            let mut drop_ids: HashSet<u32> = HashSet::new();
            let mut drawings: Vec<(Id, Affine)> = Vec::new();
            for e in &annots {
                let Some(id) = e.as_ref_id() else { continue };
                let Some(d) = self.get_dict(id) else { continue };
                let subtype = d.name("Subtype").map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default();
                if opts.ids.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                    continue;
                }
                let is_widget = subtype == "Widget";
                if is_widget {
                    if !opts.fields {
                        continue;
                    }
                    let Some(&fi) = widget_field.get(&id.0) else { continue };
                    let f = &fields[fi];
                    if f.kind == FieldKind::Signature && !opts.signatures {
                        continue;
                    }
                    if opts.field_names.as_ref().is_some_and(|ns| !ns.iter().any(|n| name_matches(&f.name, n))) {
                        continue;
                    }
                } else {
                    if !opts.annotations {
                        continue;
                    }
                    let named = opts.subtypes.as_ref().is_some_and(|s| s.iter().any(|x| *x == subtype));
                    if opts.subtypes.is_some() && !named {
                        continue;
                    }
                    if matches!(subtype.as_str(), "Popup" | "Link") && !named {
                        continue;
                    }
                }
                let flags = self.val_num(&d, "F").unwrap_or(0.0) as i64;
                let prints = flags & 4 != 0 && flags & 2 == 0 && flags & 1 == 0;
                if !prints {
                    if opts.keep_non_printing {
                        rep.kept.push((id, "it would not print".into()));
                        continue;
                    }
                    rep.removed_unprinted += 1;
                } else {
                    let rect: Vec<f64> = match self.val(&d, "Rect") {
                        Some(Obj::Array(a)) => a.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect(),
                        _ => Vec::new(),
                    };
                    if rect.len() != 4 {
                        rep.kept.push((id, "it has no rectangle".into()));
                        continue;
                    }
                    let r = Rect::new(rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3]));
                    match self.normal_appearance(&d) {
                        Some(ap) => match self.appearance_matrix(ap, r, flags & 16 != 0, rotation) {
                            Some(m) => {
                                drawings.push((ap, m));
                                rep.flattened += 1;
                            }
                            // An empty box: nothing to draw.
                            None => rep.flattened += 1,
                        },
                        // An "Off" state with no stream, say: nothing shows.
                        None if self.val(&d, "AP").is_some() => rep.flattened += 1,
                        None => {
                            rep.kept.push((id, "it has no appearance".into()));
                            continue;
                        }
                    }
                }
                drop_ids.insert(id.0);
                if let Some(pop) = d.get("Popup").and_then(Obj::as_ref_id) {
                    drop_ids.insert(pop.0);
                }
                if is_widget {
                    removed_widgets.push(id);
                }
            }
            if drop_ids.is_empty() {
                continue;
            }
            // Popups of removed annotations go with them.
            let kept: Vec<Obj> = annots
                .iter()
                .filter(|e| {
                    let Some(id) = e.as_ref_id() else { return true };
                    if drop_ids.contains(&id.0) {
                        return false;
                    }
                    let parent = self.get_dict(id).and_then(|d| (d.name("Subtype") == Some(b"Popup")).then(|| d.get("Parent").and_then(Obj::as_ref_id)).flatten());
                    !parent.is_some_and(|p| drop_ids.contains(&p.0))
                })
                .cloned()
                .collect();
            if !drawings.is_empty() {
                self.draw_into_page(page, &drawings);
            }
            self.set_page_annots(page, kept);
            rep.pages.push(page);
        }
        if !removed_widgets.is_empty() {
            let (n, gone) = self.prune_fields(&removed_widgets);
            rep.fields_removed = n;
            rep.form_removed = gone;
        }
        self.reload_forms();
        Ok(rep)
    }

    /// Append `drawings` (appearance, matrix) to the page's content, the
    /// existing content wrapped in `q ... Q` so that its state cannot leak.
    fn draw_into_page(&mut self, page: usize, drawings: &[(Id, Affine)]) {
        let geo = self.pages[page];
        let Some(mut pd) = self.get_dict(geo.id) else { return };
        let mut res = self.page_resources(page);
        let mut xobjects = match self.val(&res, "XObject") {
            Some(Obj::Dict(x)) => x,
            _ => Dict::new(),
        };
        let mut c = String::new();
        let mut k = 0;
        for (ap, m) in drawings {
            let name = loop {
                k += 1;
                let n = format!("FxF{k}");
                if xobjects.get(&n).is_none() {
                    break n;
                }
            };
            xobjects.set(&name, Obj::reference(*ap));
            c.push_str("q ");
            for v in m.as_coeffs() {
                fmt_num(&mut c, v);
                c.push(' ');
            }
            c.push_str("cm /");
            c.push_str(&name);
            c.push_str(" Do Q\n");
        }
        res.set("XObject", Obj::Dict(xobjects));
        let after = self.add(Obj::Stream(Dict::new(), format!("Q\n{c}").into_bytes()));
        let contents = match pd.get("Contents").cloned() {
            Some(Obj::Ref(n, g)) => match self.get((n, g)) {
                Some(Obj::Array(a)) => a,
                _ => vec![Obj::Ref(n, g)],
            },
            Some(Obj::Array(a)) => a,
            _ => Vec::new(),
        };
        let mut all = Vec::with_capacity(contents.len() + 2);
        if contents.is_empty() {
            self.put(after, Obj::Stream(Dict::new(), c.into_bytes()));
        } else {
            let before = self.add(Obj::Stream(Dict::new(), b"q\n".to_vec()));
            all.push(Obj::reference(before));
            all.extend(contents);
        }
        all.push(Obj::reference(after));
        pd.set("Contents", Obj::Array(all));
        pd.set("Resources", Obj::Dict(res));
        self.put(geo.id, Obj::Dict(pd));
        self.touch(page);
    }

    /// Remove widgets from the field tree: a field with no widgets left
    /// goes, and so does a parent with no kids left; `/CO` loses the
    /// removed fields; the form goes when `/Fields` is empty. Returns (field
    /// objects removed, form removed).
    pub(crate) fn prune_fields(&mut self, widgets: &[Id]) -> (usize, bool) {
        let Some((af_id, indirect, mut af)) = self.acro_form() else { return (0, false) };
        let mut roots: Vec<Obj> = match self.val(&af, "Fields") {
            Some(Obj::Array(a)) => a,
            _ => Vec::new(),
        };
        let mut removed: HashSet<u32> = HashSet::new();
        let mut count = 0;
        for &w in widgets {
            let mut node = w;
            for _ in 0..64 {
                let Some(d) = self.get_dict(node) else { break };
                removed.insert(node.0);
                if node != w || d.get("T").is_some() || d.get("FT").is_some() {
                    count += 1;
                }
                let parent = d.get("Parent").and_then(Obj::as_ref_id);
                let Some(pid) = parent else {
                    roots.retain(|r| r.as_ref_id() != Some(node));
                    break;
                };
                let Some(mut pdict) = self.get_dict(pid) else { break };
                let kids: Vec<Obj> = match self.val(&pdict, "Kids") {
                    Some(Obj::Array(a)) => a.into_iter().filter(|k| k.as_ref_id() != Some(node)).collect(),
                    _ => Vec::new(),
                };
                if kids.is_empty() {
                    node = pid;
                    continue;
                }
                pdict.set("Kids", Obj::Array(kids));
                self.put(pid, Obj::Dict(pdict));
                break;
            }
        }
        if let Some(Obj::Array(co)) = self.val(&af, "CO") {
            let co: Vec<Obj> = co.into_iter().filter(|r| !r.as_ref_id().is_some_and(|id| removed.contains(&id.0))).collect();
            if co.is_empty() {
                af.remove("CO");
            } else {
                af.set("CO", Obj::Array(co));
            }
        }
        let gone = roots.is_empty();
        let catalog_id = self.trailer.root;
        if gone {
            if let Some(mut cat) = self.get_dict(catalog_id) {
                cat.remove("AcroForm");
                cat.remove("NeedsRendering");
                self.put(catalog_id, Obj::Dict(cat));
            }
        } else {
            af.set("Fields", Obj::Array(roots));
            if indirect {
                self.put(af_id, Obj::Dict(af));
            } else if let Some(mut cat) = self.get_dict(catalog_id) {
                cat.set("AcroForm", Obj::Dict(af));
                self.put(catalog_id, Obj::Dict(cat));
            }
        }
        (count, gone)
    }
}
