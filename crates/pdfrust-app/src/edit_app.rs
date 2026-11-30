//! Editing wired into the application: input, showing changes, saving.
//! (A child module of `app`, declared there, so it reaches the app's state
//! without the app exposing it; `app.rs` only calls the `edit_*` hooks.)

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pdfrust_core::kurbo::{Point, Rect};
use pdfrust_core::{DocLayout, PageSource};
use pdfrust_annot::{incr, EditSession, FieldKind, Markup, COLORS};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, NamedKey, PhysicalKey};

use super::{file_name, now_secs, turned_rect, App, AppEvent};
use crate::edit::{text, EditAction, FieldFocus, Op, Pending, PromptAnswer, Selected, Tool, ViewSnapshot};
use crate::l10n::Text;
use crate::overlay::Quad;
use crate::viewport::Fit;

/// The annotation tools: pointer, keys, menu, previews (`annot_app.rs`).
#[path = "annot_app.rs"]
mod annot_app;
/// The form features and the form designer (`forms_app.rs`).
#[path = "forms_app.rs"]
mod forms_app;
/// Applying redactions, removing hidden information (`rewrite_app.rs`).
#[path = "rewrite_app.rs"]
mod rewrite_app;

/// Results of the save threads.
pub enum EditEvent {
    /// A file dialog of the annotation tools closed (`annot_app.rs`).
    Picked { what: annot_app::Pick, path: Option<PathBuf> },
    /// A file dialog of the forms closed (`forms_app.rs`).
    FormPicked { what: forms_app::FormPick, path: Option<PathBuf>, tab: u64 },
    /// Redaction and sanitizing workers (`rewrite_app.rs`).
    Rewrite(crate::redact_ui::RewriteEvent),
    /// The "Save as" dialog closed; `tab` is the id of the tab that asked
    /// for it (the result is saved from that document, whichever is shown).
    SaveDialog { path: Option<PathBuf>, tab: u64 },
    /// The file was written to `tmp`; replacing `target` worked (`Ok`) or
    /// needs the document to be let go of first (`Err`, only when `target`
    /// is the shown file). `base_len`: the length of the file as opened
    /// (the update follows it in `tmp`).
    Written { tmp: PathBuf, target: PathBuf, replaced: Result<(), String>, changed: bool, base_len: u64 },
    /// Writing failed (the target is untouched).
    Failed(String),
    /// The second attempt at replacing the shown file, after letting go of it.
    Replaced { target: PathBuf, result: Result<(), String> },
}

/// Hover fill of a form field and the outline of the selected annotation
/// (premultiplied, as `overlay::color` gives them).
const FIELD_HOVER: [f32; 4] = [0.06, 0.10, 0.18, 0.18];
const OUTLINE: [f32; 4] = [0.38, 0.63, 1.0, 1.0];

fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// Most dots the live preview of a stroke is drawn with.
const INK_DOTS: usize = 20_000;

/// Centres of the dots that draw a stroke through `points` (window pixels)
/// with dots `d` across: close enough to look like a line, but never more
/// than `budget` (a long stroke gets them further apart instead of being
/// cut off).
fn ink_dots(points: &[[f64; 2]], d: f64, budget: usize) -> Vec<[f64; 2]> {
    let Some(&first) = points.first() else { return Vec::new() };
    let len: f64 = points.windows(2).map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt()).sum();
    let budget = budget.max(2);
    let step = (d * 0.4).max(len / (budget - 1) as f64).max(1e-3);
    let mut out = vec![first];
    // Distance along the stroke still to go before the next dot.
    let mut carry = step;
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        let seg = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        let mut at = carry;
        // (One dot is kept for the end.)
        while at <= seg && out.len() < budget - 1 {
            let t = at / seg;
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            at += step;
        }
        carry = at - seg;
    }
    if points.len() > 1 {
        out.push(*points.last().unwrap());
    }
    out
}

/// Save by appending the incremental update in `tmp` (the file as opened,
/// `base_len` bytes, then the update) to `target` itself, for when `target`
/// cannot be replaced (it is still mapped, on a volume without POSIX
/// renames). Only if `target` is still the file the update was made for:
/// as long and ending in the same bytes. On a failed write the appended
/// part is cut off again where the system allows it.
fn append_in_place(tmp: &Path, target: &Path, base_len: u64) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let io = |e: std::io::Error| e.to_string();
    let mut t = std::fs::OpenOptions::new().read(true).write(true).open(target).map_err(io)?;
    let mut src = std::fs::File::open(tmp).map_err(io)?;
    if t.metadata().map_err(io)?.len() != base_len || src.metadata().map_err(io)?.len() < base_len {
        return Err(text::T::FileChanged.get().into());
    }
    let tail = base_len.min(64 * 1024);
    let (mut a, mut b) = (vec![0u8; tail as usize], vec![0u8; tail as usize]);
    t.seek(SeekFrom::Start(base_len - tail)).map_err(io)?;
    t.read_exact(&mut a).map_err(io)?;
    src.seek(SeekFrom::Start(base_len - tail)).map_err(io)?;
    src.read_exact(&mut b).map_err(io)?;
    if a != b {
        return Err(text::T::FileChanged.get().into());
    }
    let mut update = Vec::new();
    src.read_to_end(&mut update).map_err(io)?;
    let written = (|| {
        t.seek(SeekFrom::Start(base_len))?;
        t.write_all(&update)?;
        t.sync_all()
    })();
    if let Err(e) = written {
        let _ = t.set_len(base_len);
        return Err(e.to_string());
    }
    Ok(())
}

impl App {
    // ------------------------------------------------------------- documents

    /// A document was opened (or none is shown). Changes kept from a save
    /// that could not replace the file go onto that file once it is shown
    /// again (not before: the carry stays through `None`).
    pub(super) fn edit_document_shown(&mut self, doc: Option<Arc<pdfrust_scene::Document>>, path: Option<PathBuf>, password: Option<crate::password::Secret>) {
        self.edit.set_document(doc, path);
        let Some(doc) = self.edit.doc.clone() else { return };
        self.edit.password = password;
        self.edit.info = crate::docinfo::read(&doc);
        // A form (one catalog lookup), XFA, a report waiting for this file.
        self.forms_document_shown(&doc);
        // Changes of the file by other programs are noticed (`filewatch.rs`).
        if let (Some(p), Some(wake)) = (self.edit.path.clone(), self.wake.clone()) {
            self.edit.watch = Some(crate::filewatch::FileWatch::start(&p, wake));
        }
        if self.edit.carry.is_none() {
            // An encrypted document: whether it was opened with its owner
            // password (and what it allows) is known from a session. A form
            // that asks for its appearances to be made gets them now (not a
            // change: the document stays clean).
            let needs_session = self.edit.info.security.encrypted
                || (self.edit.check_form() && self.edit_form_needs_appearances(&doc));
            if needs_session {
                match self.edit.session().map(|s| s.permissions().owner) {
                    Some(owner) => self.edit.info.security.owner = Some(owner),
                    None => {
                        // (Refused because of the permissions: not the owner.)
                        if self.edit.unavailable.as_deref().is_some_and(|e| e.contains("permissions")) {
                            self.edit.info.security.owner = Some(false);
                        }
                    }
                }
                if self.edit.session.as_ref().is_some_and(|s| s.needs_appearances()) {
                    self.edit_apply();
                }
            }
            return;
        }
        let same = match (&self.edit.carry_path, &self.edit.path) {
            (Some(a), Some(b)) => same_file(a, b),
            _ => false,
        };
        let changes = self.edit.carry.take().expect("carried changes");
        self.edit.carry_path = None;
        if !same {
            // (Not reached: with changes kept, opening another file asks first.)
            log::warn!("edit: kept changes belong to another file; dropped");
            self.edit.history.clear();
            return;
        }
        match EditSession::rebase_with_password(doc, changes, self.edit.password_bytes()) {
            Ok(s) => {
                self.edit.info.security.owner = Some(s.permissions().owner);
                self.edit.session = Some(s);
                self.edit_apply();
            }
            Err(e) => self.edit.message = Some((text::T::SaveFailed.get().into(), e)),
        }
    }

    /// Whether the form of `doc` says `/NeedAppearances true` (a catalog
    /// lookup, without reading the field tree).
    fn edit_form_needs_appearances(&self, doc: &pdfrust_scene::Document) -> bool {
        use hayro::hayro_syntax::object::Dict;
        let xref = doc.raw_pdf().xref();
        xref.get::<Dict<'_>>(xref.root_id())
            .and_then(|c| c.get::<Dict<'_>>(b"AcroForm"))
            .and_then(|af| af.get::<bool>(b"NeedAppearances"))
            .unwrap_or(false)
    }

    /// The file of the shown document changed on disk (polled each frame;
    /// one metadata call a second happens on the watch thread). While the
    /// app saves the file itself, what it sees is its own write.
    pub(super) fn edit_poll_file(&mut self) {
        let Some(w) = &self.edit.watch else { return };
        if self.edit.saving {
            w.rebase();
            return;
        }
        if let Some(c) = w.take_change() {
            log::info!("the shown file changed on disk: {c:?}");
            self.edit.file_change = Some(c);
            self.ui_changed();
        }
    }

    /// The answer to the notice that the file changed.
    pub(super) fn edit_file_notice(&mut self, a: crate::filewatch::NoticeAction) {
        self.edit.file_change = None;
        if a == crate::filewatch::NoticeAction::Reload {
            // With unsaved changes, reloading asks first ("Save changes?").
            self.reload();
        }
        self.ui_changed();
    }

    fn edit_title(&self) {
        let (Some(g), Some(path)) = (&self.gfx, &self.edit.path) else { return };
        let name = file_name(path);
        let title = if self.edit.dirty() { format!("• {name} — Velor") } else { format!("{name} — Velor") };
        g.window.set_title(&title);
    }

    // -------------------------------------------------------------- geometry

    /// A page-space rectangle of `page` in window pixels (not clipped).
    fn edit_rect_px(&self, page: usize, r: Rect) -> Option<[f64; 4]> {
        let layout = self.vp.layout()?;
        if page >= layout.page_count() {
            return None;
        }
        let pr = layout.page_rect(page);
        let t = turned_rect(&[r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], pr, self.rotation);
        let (z, s) = (self.vp.zoom(), self.vp.scroll());
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let x = |v: f32| ox + (pr.x0 + v as f64 - s.x) * z;
        let y = |v: f32| oy + (pr.y0 + v as f64 - s.y) * z;
        Some([x(t[0]), y(t[1]), x(t[2]), y(t[3])])
    }

    fn edit_rect_points(&self, page: usize, r: Rect, ppp: f32) -> Option<egui::Rect> {
        let p = self.edit_rect_px(page, r)?;
        let k = ppp as f64;
        Some(egui::Rect::from_min_max(egui::pos2((p[0] / k) as f32, (p[1] / k) as f32), egui::pos2((p[2] / k) as f32, (p[3] / k) as f32)))
    }

    pub(super) fn edit_geometry(&self, ppp: f32, viewport: egui::Rect) -> crate::editui::Geometry {
        let e = &self.edit;
        let field_font = e.field.as_ref().map_or(12.0, |f| {
            let pt = if f.font_size > 0.0 { f.font_size } else { (f.rect.height() * 0.62).clamp(6.0, 12.0) };
            (pt * self.vp.zoom() / ppp as f64) as f32
        });
        let text_font = e.text.as_ref().map_or(12.0, |t| (t.style.size * self.vp.zoom() / ppp as f64) as f32);
        let mut dragging_note = None;
        let selected = e.selected.as_ref().and_then(|s| {
            let primary = e.sel_annots.first().filter(|a| a.id == s.id);
            let mut r = primary.map_or(s.rect, |a| self.annot_visual_rect(a));
            if let Some(crate::annot_tools::Gesture::Move { page, from, to }) = &e.gesture {
                if *page == s.page && primary.is_none_or(|a| !a.is_locked()) {
                    let d = *to - *from;
                    r = r + d;
                    if d.hypot() * self.vp.zoom() >= 1.5 {
                        if let Some(a) = primary.filter(|a| a.subtype == pdfrust_annot::Subtype::Text) {
                            if let Some(sr) = self.edit_rect_points(s.page, r, ppp) {
                                dragging_note = Some((sr, a.color.unwrap_or(pdfrust_annot::COLORS[0])));
                            }
                        }
                    }
                }
            }
            self.edit_rect_points(s.page, r, ppp)
        });
        crate::editui::Geometry {
            viewport,
            selected,
            dragging_note,
            field: e.field.as_ref().and_then(|f| self.edit_rect_points(f.page, f.rect, ppp)),
            field_font,
            name: e.path.as_deref().map(file_name).unwrap_or_default(),
            cursor: self.edit.cursor,
            text: e.text.as_ref().and_then(|t| self.edit_rect_points(t.page, t.rect, ppp)),
            text_font,
            search_hits: self.search.as_ref().map_or(0, |s| s.hits().len()),
            design: self.forms_design_boxes(ppp),
        }
    }

    /// What egui shows of the editor, as one number (part of `UiKey`).
    pub(super) fn edit_ui_key(&self) -> u64 {
        let e = &self.edit;
        if !e.active() {
            return 0;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (e.strip, e.tool, e.color, e.prompt, e.sign_prompt, e.message.is_some(), e.delete_locked.is_some(), e.saving, e.dirty(), self.edit.cursor).hash(&mut h);
        let quant = |r: Option<[f64; 4]>| r.map(|r| r.map(|v| v.round() as i64));
        if let Some(s) = &e.selected {
            (s.page, s.id, quant(self.edit_rect_px(s.page, s.rect))).hash(&mut h);
        }
        if let Some(f) = &e.field {
            (f.field, f.widget, quant(self.edit_rect_px(f.page, f.rect))).hash(&mut h);
        }
        // The annotation tools: what the strip, the property bar and the
        // overlays show.
        (e.selection_ids(), e.text.as_ref().map(|t| (t.page, t.id, t.tool, quant(self.edit_rect_px(t.page, t.rect)))), e.link_dialog.is_some(), e.pad.is_some())
            .hash(&mut h);
        e.context.as_ref().map(|m| (m.page, m.fresh)).hash(&mut h);
        crate::annot_props::format_props(&e.props_of(e.tool)).hash(&mut h);
        for a in &e.sel_annots {
            crate::annot_props::format_props(&crate::annot_props::Props::from_annotation(a)).hash(&mut h);
            (a.flags, &a.author, &a.subject).hash(&mut h);
        }
        (crate::stamps::choice_label(&e.stamp), e.signature, e.signatures.as_ref().map(Vec::len), e.group_last.len()).hash(&mut h);
        e.group_last.values().for_each(|t| t.hash(&mut h));
        std::mem::discriminant(&e.gesture).hash(&mut h);
        if let Some(crate::annot_tools::Gesture::Move { from, to, .. }) = &e.gesture {
            let d = *to - *from;
            ((d.x * self.vp.zoom()).round() as i64, (d.y * self.vp.zoom()).round() as i64).hash(&mut h);
        }
        self.search.as_ref().map(|s| s.hits().len()).hash(&mut h);
        crate::annot_props::scale().1.hash(&mut h);
        crate::annot_props::scale().0.to_bits().hash(&mut h);
        // The forms, redaction and sanitizing.
        e.forms.gen.hash(&mut h);
        e.field.as_ref().map(|f| f.error.clone()).hash(&mut h);
        e.redact.as_ref().map(|d| d.key()).hash(&mut h);
        e.sanitize.as_ref().map(|d| d.key()).hash(&mut h);
        e.redact_marks.as_ref().map(Vec::len).hash(&mut h);
        if e.forms.design.is_some() {
            // The names follow the view.
            self.forms_design_boxes(1.0).iter().map(|b| [b.rect.min.x as i32, b.rect.min.y as i32, b.order.unwrap_or(0) as i32]).collect::<Vec<_>>().hash(&mut h);
        }
        h.finish() | 1
    }

    /// Whether a window position is on the editor's floating interface.
    pub(super) fn edit_blocks(&self, c: Point) -> bool {
        self.edit.covers.iter().any(|r| c.x >= r[0] && c.y >= r[1] && c.x < r[2] && c.y < r[3])
    }

    /// Quads drawn over the pages: the field under the pointer, the selected
    /// annotation, the stroke being drawn.
    pub(super) fn edit_quads(&self, out: &mut Vec<Quad>) {
        let e = &self.edit;
        // The fields' highlights, the form designer's outlines.
        self.forms_quads(out);
        if e.hover.is_none() && e.selected.is_none() && e.ink.is_none() && e.field.is_none() && e.gesture.is_none() {
            return;
        }
        // The annotation tools' selection and previews.
        self.annot_quads(out);
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let clip = |r: [f64; 4]| -> Option<[f32; 4]> {
            let r = [r[0].max(ox), r[1].max(oy), r[2].min(ox + w), r[3].min(oy + h)];
            (r[2] - r[0] >= 0.5 && r[3] - r[1] >= 0.5).then(|| r.map(|v| v as f32))
        };
        if let Some((page, r)) = e.hover {
            let focused = e.field.as_ref().is_some_and(|f| f.page == page && f.rect == r);
            if !focused {
                if let Some(q) = self.edit_rect_px(page, r).and_then(clip) {
                    out.push(Quad { rect: q, color: FIELD_HOVER, radius: 0.0 });
                }
            }
        }
        let mut outline = |r: [f64; 4]| {
            let t = 1.5 * self.vp.logical(1.0);
            let r = [r[0] - 2.0, r[1] - 2.0, r[2] + 2.0, r[3] + 2.0];
            for side in [[r[0], r[1], r[2], r[1] + t], [r[0], r[3] - t, r[2], r[3]], [r[0], r[1], r[0] + t, r[3]], [r[2] - t, r[1], r[2], r[3]]] {
                if let Some(q) = clip(side) {
                    out.push(Quad { rect: q, color: OUTLINE, radius: 0.0 });
                }
            }
        };
        if let Some(s) = e.selected.as_ref().filter(|_| e.sel_annots.is_empty()) {
            let r = if s.note && !s.comment {
                let k = self.annot_nozoom_factor();
                Rect::new(s.rect.x0, s.rect.y0, s.rect.x0 + s.rect.width() * k, s.rect.y0 + s.rect.height() * k)
            } else {
                s.rect
            };
            if let Some(r) = self.edit_rect_px(s.page, r) {
                outline(r);
            }
        }
        if let Some(f) = &e.field {
            // Buttons have no egui widget over them: show which one has focus.
            if matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) {
                if let Some(r) = self.edit_rect_px(f.page, f.rect) {
                    outline(r);
                }
            }
        }
        if let Some(ink) = &e.ink {
            let props = e.props_of(Tool::Ink);
            let c = props.color;
            let color = [c[0], c[1], c[2], 1.0];
            let d = (props.width.max(0.5) * self.vp.zoom()).max(2.0);
            let px: Vec<[f64; 2]> = ink
                .points
                .iter()
                .map_while(|p| self.edit_rect_px(ink.page, Rect::from_points(*p, *p)).map(|r| [r[0], r[1]]))
                .collect();
            for [x, y] in ink_dots(&px, d, INK_DOTS) {
                if let Some(q) = clip([x - d * 0.5, y - d * 0.5, x + d * 0.5, y + d * 0.5]) {
                    out.push(Quad { rect: q, color, radius: d as f32 * 0.5 });
                }
            }
        }
    }

    // ----------------------------------------------------------------- input

    /// A left press on the page area at window position `c`. Returns whether
    /// the editor took it (no text selection, no panning).
    pub(super) fn edit_press(&mut self, c: Point) -> bool {
        if self.edit.doc.is_none() || self.edit.prompt || self.edit.saving {
            return false;
        }
        let now = now_secs(self.epoch);
        // A click elsewhere closes the page's menu, ends the field being
        // filled in, the note or the free text being written.
        if self.edit.context.take().is_some() {
            self.ui_changed();
        }
        if self.edit.field.is_some() && !self.edit_commit_field(None) {
            // The value was refused: the field keeps the focus.
            return true;
        }
        if self.edit.text.is_some() {
            self.annot_commit_text();
        }
        // The selection before (a Shift click adds to it, a press on it
        // moves it all).
        let (had, had_page) = (self.edit.selection_ids(), self.edit.selected.as_ref().map(|s| s.page));
        if self.edit.selected.as_ref().is_some_and(|s| s.note) {
            self.edit_close_note();
        }
        let Some((page, p)) = self.page_point(c) else { return false };
        let page = page as usize;
        // The form designer takes the pointer while it is on.
        if self.edit.forms.design.is_some() {
            return self.forms_design_press(page, p);
        }
        let double = self.edit.last_press.is_some_and(|(t, q, pg, _)| now - t < 0.45 && (q - c).hypot() < self.vp.logical(5.0) && pg == page);
        self.edit.last_press = Some((now, c, page, p));
        self.annot_press(c, page, p, double, had, had_page)
    }

    /// A right press on the page area: the page's menu. Returns whether
    /// the editor took it.
    pub(super) fn edit_context_press(&mut self, c: Point) -> bool {
        self.annot_context_press(c)
    }

    fn edit_unavailable(&mut self) -> bool {
        if let Some(why) = self.edit.unavailable.clone() {
            self.edit.message = Some((text::T::CannotEdit.get().into(), why));
            self.edit.tool = Tool::None;
            self.ui_changed();
        }
        true
    }

    /// The pointer moved to window position `p`: a stroke being drawn
    /// follows it. Returns whether the editor took the move.
    pub(super) fn edit_drag(&mut self, p: Point) -> bool {
        if self.forms_design_drag(p) {
            return true;
        }
        if self.annot_drag(p) {
            return true;
        }
        if self.edit.ink.is_none() {
            return false;
        }
        if let Some((page, pt)) = self.page_point(p) {
            if let Some(ink) = &mut self.edit.ink {
                if page as usize == ink.page && ink.points.last().is_none_or(|l| (*l - pt).hypot() * self.vp.zoom() >= 1.5) {
                    ink.points.push(pt);
                    self.request_redraw();
                }
            }
        }
        true
    }

    /// The left button went up.
    pub(super) fn edit_release(&mut self) {
        if self.forms_design_release() {
            return;
        }
        if self.annot_release() {
            return;
        }
        if let Some(ink) = self.edit.ink.take() {
            let props = self.edit.props_of(Tool::Ink);
            let (color, width) = (props.color, props.width.max(0.25));
            if ink.points.len() >= 2 {
                if self.edit.session().is_some() {
                    match self.edit.run(Op::Ink { page: ink.page, strokes: vec![ink.points], color, width }, false) {
                        Ok(Some(id)) => {
                            let after = crate::annot_tools::after_create(Tool::Ink, &props);
                            if !after.is_empty() {
                                let op = pdfrust_annot::AnnotOp::Edit { page: ink.page, id, edits: after };
                                let _ = self.edit.run(Op::Annot { op, author: crate::annot_props::author() }, true);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => log::warn!("ink: {e}"),
                    }
                    self.edit_apply();
                } else {
                    self.edit_unavailable();
                }
            }
            self.request_redraw();
            return;
        }
        let tool = self.edit.tool;
        let applies = tool.is_markup() || matches!(tool, Tool::Caret | Tool::Redact);
        let selection = self.textsel.as_ref().is_some_and(|t| t.has_selection() && !t.is_dragging());
        if applies && selection {
            self.edit_markup_selection(tool);
        } else if tool == Tool::Caret && !selection {
            // A click on text with the caret tool: the caret goes there.
            if let Some((t, _, page, p)) = self.edit.last_press {
                if now_secs(self.epoch) - t < 1.0 {
                    let props = self.edit.props_of(Tool::Caret);
                    let spec = crate::annot_tools::caret_spec(p, 12.0, &props, "");
                    self.annot_mark_caret_at(page, spec);
                }
            }
        }
    }

    /// A caret at a point (the caret tool clicked on text).
    fn annot_mark_caret_at(&mut self, page: usize, spec: pdfrust_annot::CaretSpec) {
        if !self.edit_may_change() || self.edit.session().is_none() {
            return;
        }
        let op = pdfrust_annot::AnnotOp::Caret { page, spec };
        match self.edit.run(Op::Annot { op, author: crate::annot_props::author() }, false) {
            Ok(Some(id)) => {
                self.edit_apply();
                self.annot_select(page, vec![id], false);
                if let Some(sel) = &mut self.edit.selected {
                    sel.note = true;
                    sel.comment = true;
                    sel.focus = 4;
                }
            }
            Ok(None) => {}
            Err(e) => log::warn!("caret: {e}"),
        }
    }

    /// Mark the selected text with a text tool (highlight, underline,
    /// strike out, squiggly, caret, replacement, redaction), one annotation
    /// per page of the selection.
    fn edit_markup_selection(&mut self, tool: Tool) {
        let kind = match tool {
            Tool::Highlight => Markup::Highlight,
            Tool::Underline => Markup::Underline,
            _ => Markup::StrikeOut,
        };
        if !self.edit_may_change() {
            return;
        }
        if let Some(why) = self.edit.annotate_denied() {
            self.edit.message = Some((text::T::CannotEdit.get().into(), why.into()));
            return;
        }
        if !matches!(tool, Tool::Highlight | Tool::Underline | Tool::StrikeOut) {
            let Some(t) = &mut self.textsel else { return };
            let Some((from, to)) = t.ordered() else { return };
            let mut pages = Vec::new();
            for page in from.0..=to.0.min(self.vp.page_count().saturating_sub(1) as u32) {
                let rects: Vec<Rect> = t.rects(page).iter().map(|r| Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)).collect();
                if !rects.is_empty() {
                    pages.push((page as usize, rects));
                }
            }
            t.clear();
            self.annot_mark_selection(tool, pages);
            return;
        }
        let Some(t) = &mut self.textsel else { return };
        let Some((from, to)) = t.ordered() else { return };
        let mut pages = Vec::new();
        for page in from.0..=to.0.min(self.vp.page_count().saturating_sub(1) as u32) {
            let rects: Vec<Rect> = t.rects(page).iter().map(|r| Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)).collect();
            if !rects.is_empty() {
                pages.push((page as usize, rects));
            }
        }
        t.clear();
        let props = self.edit.props_of(tool);
        let color = props.color;
        if self.edit.session().is_none() {
            self.edit_unavailable();
            return;
        }
        // One step for Undo, however many pages; the opacity is given at
        // creation (no second change).
        let mut join = false;
        let opacity = crate::annot_tools::creation_opacity(&props);
        for (page, rects) in pages {
            match self.edit.run(Op::Markup { page, kind, rects, color, opacity }, join) {
                Ok(_) => join = true,
                Err(e) => log::warn!("markup: {e}"),
            }
        }
        self.edit_apply();
    }

    /// The pointer moved (not dragging): the field or annotation under it
    /// decides the cursor and the hover highlight.
    pub(super) fn edit_hover(&mut self) {
        if self.edit.doc.is_none() {
            return;
        }
        // Nothing to look at without a form, a tool or annotating.
        let placing = self.edit.tool != Tool::None;
        let annotating = self.edit.strip || !self.edit.sel_annots.is_empty();
        let design = self.edit.forms.design.is_some();
        if !placing && !annotating && !design && !self.edit.check_form() && self.edit.cursor == 0 && self.edit.hover.is_none() {
            return;
        }
        let at = self.cursor.filter(|&c| self.point_in_viewport(c)).and_then(|c| self.page_point(c));
        let mut hover = None;
        let mut cursor = 0u8;
        if let Some((page, p)) = at {
            if design {
                cursor = self.forms_design_cursor(page as usize, p);
            } else if let Some(c) = self.annot_cursor(page as usize, p) {
                cursor = c;
            }
            if !design && cursor == 0 && self.edit.tool == Tool::None && self.edit.check_form() {
                // (Push buttons too: a click presses them.)
                if let Some((f, w)) = self.forms_hit(page as usize, p) {
                    hover = self.edit.session().and_then(|s| s.widget_rect(f, w));
                    cursor = 1;
                }
            }
        }
        if hover != self.edit.hover {
            self.edit.hover = hover;
            self.request_redraw();
        }
        if cursor != self.edit.cursor {
            self.edit.cursor = cursor;
            self.ui_changed();
        }
    }

    /// Keys for the editor. Returns whether it took the key.
    pub(super) fn edit_key(&mut self, ev: &KeyEvent, egui_consumed: bool) -> bool {
        if ev.state != ElementState::Pressed || self.edit.doc.is_none() {
            return false;
        }
        // Ctrl without Alt (AltGr is Ctrl+Alt on Windows: what it types is
        // text, not a shortcut), letters as the layout gives them.
        let mods = super::input::Mods::from_state(self.modifiers);
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let code = match ev.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        if self.edit.prompt || self.edit.sign_prompt || self.edit.message.is_some() || self.edit.delete_locked.is_some() {
            return false;
        }
        let letter = if ctrl { ['s', 'y', 'z'].into_iter().find(|&l| super::input::is_letter(&ev.logical_key, code, l)) } else { None };
        if letter == Some('s') && !ev.repeat {
            self.edit_action(if shift { EditAction::SaveAs } else { EditAction::Save });
            return true;
        }
        // Undo / Redo of the document's changes; in a text field (or the
        // note being written) egui has the key and undoes the typing.
        let typing_here = self.edit.selected.as_ref().is_some_and(|s| s.note) || self.edit.field.as_ref().is_some_and(|f| f.kind == FieldKind::Text);
        if matches!(letter, Some('z' | 'y')) && !egui_consumed && !typing_here {
            let redo = letter == Some('y') || shift;
            self.edit_action(if redo { EditAction::Redo } else { EditAction::Undo });
            return true;
        }
        let named = match &ev.logical_key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        // The form designer: Delete, Escape, arrows.
        if self.forms_design_key(named, egui_consumed) {
            return true;
        }
        if let Some(f) = self.edit.field.clone() {
            match named {
                Some(NamedKey::Tab) => {
                    self.edit_action(EditAction::FieldNext(shift));
                    return true;
                }
                Some(NamedKey::Escape) => {
                    self.edit_action(EditAction::FieldCancel);
                    return true;
                }
                Some(NamedKey::Space | NamedKey::Enter) if matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) => {
                    // Toggled from the keyboard: the focus stays on it.
                    self.edit_focus_field(f.field, f.widget, true, true);
                    return true;
                }
                _ => {}
            }
            if matches!(f.kind, FieldKind::Combo | FieldKind::List) {
                return false;
            }
        }
        // The annotation tools: Escape, Enter (polygons), arrows, Ctrl+C/X/V/D.
        if let Some(taken) = self.annot_key(ev, egui_consumed) {
            return taken;
        }
        if self.edit.selected.is_some() {
            if named == Some(NamedKey::Escape) {
                self.edit_close_note();
                return true;
            }
            if !egui_consumed && matches!(named, Some(NamedKey::Delete | NamedKey::Backspace)) {
                self.edit_action(EditAction::DeleteSelected);
                return true;
            }
        }
        if named == Some(NamedKey::Escape) && (self.edit.tool != Tool::None || self.edit.ink.is_some()) {
            self.edit.tool = Tool::None;
            self.edit.ink = None;
            self.edit.gesture = None;
            self.ui_changed();
            return true;
        }
        if named == Some(NamedKey::Tab) && !egui_consumed && !ctrl && self.edit.field.is_none() && self.edit.check_form() {
            if self.a11y.link_focus.is_some() {
                // In the links after the last field (`a11y_doc_key` moves
                // through them); Shift+Tab from the first goes back to the
                // last field.
                if shift && self.a11y_link_is_first() {
                    self.a11y.link_focus = None;
                    return self.edit_tab_last();
                }
                return false;
            }
            return self.edit_tab_first();
        }
        false
    }

    /// Shift+Tab back from the links: the last field in the tab order.
    fn edit_tab_last(&mut self) -> bool {
        let Some(s) = self.edit.session() else { return false };
        match s.tab_order().last().copied() {
            Some((f, w)) => {
                self.edit_focus_field(f, w, false, false);
                true
            }
            None => false,
        }
    }

    /// Tab without a field: the first field on (or after) the page in view.
    fn edit_tab_first(&mut self) -> bool {
        let cur = self.vp.current_page().unwrap_or(0);
        let Some(s) = self.edit.session() else { return false };
        let order = s.tab_order();
        let mut first = None;
        for &(f, w) in &order {
            if s.forms().fields[f].widgets[w].page.unwrap_or(0) >= cur {
                first = Some((f, w));
                break;
            }
        }
        match first.or_else(|| order.first().copied()) {
            Some((f, w)) => {
                self.edit_focus_field(f, w, false, false);
                true
            }
            None => false,
        }
    }

    // ---------------------------------------------------------------- fields

    /// Click on (or Tab to) a widget: buttons toggle when `click`, text and
    /// choice fields get the editing overlay. A button toggled with the
    /// keyboard (`keyboard`) keeps the focus.
    fn edit_focus_field(&mut self, field: usize, widget: usize, click: bool, keyboard: bool) {
        if !self.edit_may_change() {
            return;
        }
        let Some(s) = self.edit.session() else {
            self.edit_unavailable();
            return;
        };
        let Some(f) = s.forms().fields.get(field).cloned() else { return };
        let Some((page, rect)) = s.widget_rect(field, widget) else { return };
        if let Some(why) = self.edit.fill_denied() {
            self.edit.message = Some((text::T::CannotEdit.get().into(), why.into()));
            self.edit.field = None;
            self.ui_changed();
            return;
        }
        // A form with scripts that are not run says so, once.
        self.forms_check_scripts();
        if f.kind == FieldKind::PushButton {
            if click {
                self.edit.field = None;
                self.forms_press_button(field, widget);
            }
            return;
        }
        let Some(s) = self.edit.session.as_mut() else { return };
        let constraints = s.field_constraints(field);
        match f.kind {
            FieldKind::CheckBox | FieldKind::Radio if click => {
                // A check box turns over; a radio button turns on, or off
                // when the field allows that (`EditSession::toggle_field`).
                if let Err(e) = self.edit.run(Op::FieldToggle { field, widget }, false) {
                    log::warn!("field {}: {e}", f.name);
                }
                self.edit.field = None;
                self.edit_apply();
                if keyboard {
                    self.edit_focus_field(field, widget, false, false);
                }
            }
            _ => {
                // `/DA` sizes are in user space units; the editor overlay
                // works in page space (points, `/UserUnit` applied).
                let unit = s.page(page).map_or(1.0, |g| g.unit);
                let font_size = f.da.as_deref().map_or(0.0, |d| pdfrust_annot::parse_da(d).size) * unit;
                self.edit.field = Some(FieldFocus {
                    field,
                    widget,
                    page,
                    rect,
                    kind: f.kind,
                    text: f.value.clone(),
                    original: f.value.clone(),
                    multiline: f.multiline(),
                    password: constraints.map_or(f.password(), |c| c.password),
                    max_len: constraints.map_or(f.max_len, |c| c.max_len),
                    options: f.options.clone(),
                    font_size,
                    focus: 4,
                    values: f.values.clone(),
                    multi: f.multi_select(),
                    anchor: None,
                    editable: f.editable_combo(),
                    comb: f.comb(),
                    file_select: constraints.is_some_and(|c| c.file_select),
                    error: None,
                });
                // Bring it into view (Tab may go to another page).
                if let Some(layout) = self.vp.layout() {
                    let pr = layout.page_rect(page);
                    let t = turned_rect(&[rect.x0 as f32, rect.y0 as f32, rect.x1 as f32, rect.y1 as f32], pr, self.rotation);
                    let r = Rect::new(t[0] as f64, t[1] as f64, t[2] as f64, t[3] as f64) + pr.origin().to_vec2();
                    self.vp.reveal(r, now_secs(self.epoch));
                }
                if let Some(t) = &mut self.textsel {
                    t.clear();
                }
                self.ui_changed();
            }
        }
    }

    /// Write the focused field's text into the document (when `only` is the
    /// focused widget, or always without `only`).
    /// Returns false when the value was refused: the field keeps the focus
    /// and shows why (the message of `set_field_value`, as it is).
    fn edit_commit_field(&mut self, only: Option<(usize, usize)>) -> bool {
        let Some(f) = self.edit.field.as_ref() else { return true };
        if only.is_some_and(|o| o != (f.field, f.widget)) {
            return true;
        }
        let mut f = self.edit.field.take().unwrap();
        let mut ok = true;
        if f.text != f.original && matches!(f.kind, FieldKind::Text) && self.edit.session().is_some() {
            match self.edit.run(Op::FieldValue { field: f.field, value: f.text.clone() }, false) {
                // (The calculations ran after it: the pages of the
                // fields that depend on it are drawn again too.)
                Ok(_) => self.edit_apply(),
                Err(e) => {
                    log::info!("field: {e}");
                    f.error = Some(e);
                    f.focus = 4;
                    self.edit.field = Some(f);
                    ok = false;
                }
            }
        }
        self.ui_changed();
        ok
    }

    fn edit_close_note(&mut self) {
        let Some(sel) = self.edit.selected.take() else { return };
        self.edit.also.clear();
        self.edit.sel_annots.clear();
        if sel.note && sel.text != sel.original {
            if !self.edit_may_change() {
                // Kept until "edit anyway?" is answered.
                self.edit.sign_note = Some(sel);
                self.ui_changed();
                return;
            }
            self.edit_note_text(sel);
        }
        self.ui_changed();
    }

    fn edit_note_text(&mut self, sel: Selected) {
        if self.edit.session().is_some() {
            // A markup's comment (with its popup), or a sticky note's text.
            let op = if sel.comment {
                Op::Annot { op: pdfrust_annot::AnnotOp::Comment { page: sel.page, id: sel.id, text: sel.text }, author: crate::annot_props::author() }
            } else {
                Op::NoteText { id: sel.id, text: sel.text }
            };
            if let Err(e) = self.edit.run(op, false) {
                log::warn!("note: {e}");
            }
            self.edit_apply();
        }
    }

    /// Whether the document may be changed now: a signed (or certified)
    /// document asks once first ("edit anyway?"); then this returns false
    /// and the action is not made.
    fn edit_may_change(&mut self) -> bool {
        if self.edit.sign_ok || self.edit.doc.is_none() {
            return true;
        }
        // What the session reads of the signatures (signed fields,
        // `SigFlags`, a certification), once; and what the background check
        // of the signatures found.
        if self.edit.sigs.is_none() {
            self.edit.sigs = self.edit.session().map(|s| s.signatures());
        }
        let signed = self.signatures.any() || self.edit.sigs.is_some_and(|s| s.is_signed());
        if !signed {
            return true;
        }
        self.edit.sign_prompt = true;
        self.edit.ink = None;
        self.ui_changed();
        false
    }

    /// The page tools work on the saved file: with unsaved changes they are
    /// not opened (a message says to save first). Returns whether they may.
    pub(super) fn edit_page_tools_allowed(&mut self) -> bool {
        self.edit_finish_typing();
        if !self.edit.dirty() {
            return true;
        }
        self.edit.message = Some((text::T::PageToolsTitle.get().into(), text::T::PageToolsBody.get().into()));
        self.ui_changed();
        false
    }

    // --------------------------------------------------------------- actions

    pub(super) fn edit_action(&mut self, a: EditAction) {
        // The annotation tools' own commands.
        if self.annot_action(&a) {
            return;
        }
        match a {
            EditAction::Save => {
                if self.edit.dirty() {
                    self.edit_save(None);
                }
            }
            EditAction::SaveAs => self.edit_save_dialog(),
            EditAction::ToggleStrip => {
                // (The annotation strip and the form designer's take turns.)
                self.edit.forms.design = None;
                self.edit.strip = !self.edit.strip;
                if !self.edit.strip {
                    self.edit.tool = Tool::None;
                    self.edit.gesture = None;
                }
            }
            EditAction::Tool(t) if t != Tool::None && self.edit.annotate_denied().is_some() => {
                let why = self.edit.annotate_denied().unwrap_or_default();
                self.edit.message = Some((text::T::CannotEdit.get().into(), why.into()));
                self.edit.tool = Tool::None;
            }
            EditAction::Tool(t) => {
                self.edit.forms.design = None;
                self.edit.strip = true;
                self.edit.gesture = None;
                self.edit.context = None;
                if let Some(g) = crate::annot_tools::group_of(t) {
                    self.edit.group_last.insert(g, t);
                }
                let has_sel = self.textsel.as_ref().is_some_and(|s| s.has_selection());
                if (t.is_markup() || matches!(t, Tool::Caret | Tool::Redact)) && has_sel {
                    // Applies to the selection at once.
                    self.edit_markup_selection(t);
                    self.edit.tool = Tool::None;
                } else {
                    self.edit.tool = t;
                    if t != Tool::None {
                        // Drawing, not selecting.
                        self.edit.deselect();
                    }
                }
                // A signature to place: none saved yet, one is drawn first.
                if t == Tool::Signature && (self.edit.signature.is_none() || self.edit.signature_list().is_empty()) {
                    if self.edit.signature_list().is_empty() {
                        self.edit.pad = Some(Default::default());
                    } else {
                        self.edit.signature = Some(0);
                    }
                }
                if self.edit.session().is_none() && t != Tool::None {
                    self.edit_unavailable();
                }
            }
            EditAction::Color(i) => {
                self.edit.color = i.min(COLORS.len() - 1);
                let c = COLORS[self.edit.color];
                self.annot_action(&EditAction::Props(crate::annot_props::PropChange::Color(c)));
            }
            EditAction::DeleteSelected => {
                if self.edit.selected.is_some() && self.edit_may_change() {
                    self.annot_delete_selection();
                }
            }
            EditAction::CloseNote => self.edit_close_note(),
            EditAction::FieldCommit(field, widget) => {
                self.edit_commit_field(Some((field, widget)));
            }
            EditAction::FieldCancel => self.edit.field = None,
            EditAction::FieldNext(back) => {
                let Some(cur) = self.edit.field.as_ref().map(|f| (f.field, f.widget)) else { return };
                if !self.edit_commit_field(None) {
                    // Refused: the field keeps the focus.
                    self.ui_changed();
                    return;
                }
                if let Some(s) = self.edit.session() {
                    let order = s.tab_order();
                    if let Some(i) = order.iter().position(|&x| x == cur) {
                        let n = order.len();
                        match crate::a11y::tab_step(i, n, back) {
                            Some(k) => {
                                let next = order[k];
                                self.edit_focus_field(next.0, next.1, false, false);
                            }
                            None => {
                                // Past the last field: the links of the pages
                                // in view (when there are any), else around.
                                self.a11y.link_focus = None;
                                let into_links = !back && {
                                    self.edit.field = None;
                                    self.a11y.doc_focus = true;
                                    self.a11y_next_link(false)
                                };
                                if !into_links {
                                    let next = order[if back { n - 1 } else { 0 }];
                                    self.edit_focus_field(next.0, next.1, false, false);
                                }
                            }
                        }
                    }
                }
            }
            EditAction::FieldChoose(v) => {
                if let Some(f) = self.edit.field.take() {
                    if v != f.original {
                        if self.edit.session().is_some() {
                            if let Err(e) = self.edit.run(Op::FieldValue { field: f.field, value: v }, false) {
                                log::warn!("field: {e}");
                            }
                        }
                        self.edit_apply();
                    }
                }
            }
            EditAction::FieldChooseMany(values, keep_open) => {
                if let Some(f) = self.edit.field.take() {
                    if values != f.values && self.edit.session().is_some() {
                        if let Err(e) = self.edit.run(Op::FieldValues { field: f.field, values }, false) {
                            log::warn!("field: {e}");
                        }
                        self.edit_apply();
                    }
                    if keep_open {
                        // The list stays, showing the new selection.
                        self.edit_focus_field(f.field, f.widget, false, false);
                        if let Some(nf) = &mut self.edit.field {
                            nf.anchor = f.anchor;
                            nf.focus = 0;
                        }
                    }
                }
            }
            EditAction::Prompt(answer) => {
                self.edit.prompt = false;
                match answer {
                    PromptAnswer::Cancel => self.edit.pending = None,
                    PromptAnswer::Discard => {
                        self.edit_discard();
                        self.edit_run_pending();
                    }
                    PromptAnswer::Save => {
                        self.edit_save(None);
                        // (A save waiting for the XFA answer keeps what waits for it.)
                        if !self.edit.saving && self.edit.forms.xfa_save.is_none() {
                            // Nothing could be saved: nothing waits for it.
                            self.edit.pending = None;
                        }
                    }
                }
            }
            EditAction::DismissMessage => self.edit.message = None,
            EditAction::DeleteLockedAnswer(yes) => {
                if let (Some((page, ids)), true) = (self.edit.delete_locked.take(), yes) {
                    self.annot_delete_locked(page, ids);
                }
            }
            EditAction::Undo => self.edit_undo(),
            EditAction::Redo => self.edit_redo(),
            EditAction::SignedAnswer(yes) => {
                self.edit.sign_prompt = false;
                if yes {
                    self.edit.sign_ok = true;
                    if let Some(sel) = self.edit.sign_note.take() {
                        self.edit_note_text(sel);
                    }
                } else {
                    self.edit.sign_note = None;
                    self.edit.tool = Tool::None;
                    self.edit.ink = None;
                    self.edit.field = None;
                    self.edit.gesture = None;
                    self.edit.text = None;
                    self.edit.link_dialog = None;
                }
            }
            EditAction::Form(c) => self.forms_action(c),
            EditAction::Redact(c) => self.redact_action(c),
            EditAction::Sanitize(c) => self.sanitize_action(c),
            // (Taken by `annot_action` above.)
            _ => {}
        }
        self.ui_changed();
    }

    /// "Don't save": every change and every typed text goes.
    fn edit_discard(&mut self) {
        self.edit.session = None;
        self.edit.carry = None;
        self.edit.carry_path = None;
        self.edit.field = None;
        self.edit.deselect();
        self.edit.text = None;
        self.edit.gesture = None;
        self.edit.sign_note = None;
        self.edit.history.clear();
    }

    /// Undo or redo a page tool's write over the open file (content
    /// editing, organizer, crop, stamps, ...: `file_undo.rs`): only when
    /// the editor has no step of its own and nothing unsaved. Returns
    /// whether it was this kind of step.
    fn edit_file_step(&mut self, back: bool) -> bool {
        let Some(path) = self.doc.as_ref().map(|d| d.path.clone()) else { return false };
        let editor_has = if back { self.edit.history.can_undo() && self.edit.session.is_some() } else { self.edit.history.can_redo() };
        if editor_has || self.edit.dirty() || self.edit.saving {
            return false;
        }
        let possible = if back { crate::file_undo::can_undo(&path) } else { crate::file_undo::can_redo(&path) };
        if !possible {
            // Steps kept for a file that has changed since: say so once
            // (they are dropped) rather than doing nothing.
            if crate::file_undo::stale(&path, back) {
                self.edit.message = Some((text::T::UndoFailed.get().into(), text::T::UndoChanged.get().into()));
                self.ui_changed();
                return true;
            }
            return false;
        }
        // The view comes back as it is now (`reload`), and the file is
        // free to be replaced.
        let view = self.edit_snapshot();
        self.edit_release_document();
        let r = if back { crate::file_undo::undo(&path) } else { crate::file_undo::redo(&path) };
        match r {
            Ok(()) => log::info!("{} a tool's write over {}", if back { "undid" } else { "redid" }, path.display()),
            Err(crate::file_undo::Error::Changed) => self.edit.message = Some((text::T::UndoFailed.get().into(), text::T::UndoChanged.get().into())),
            Err(crate::file_undo::Error::Io(e)) => self.edit.message = Some((text::T::UndoFailed.get().into(), e.to_string())),
            Err(crate::file_undo::Error::Nothing) => {}
        }
        // Shown again (the version put back, or as it was after a failure).
        self.edit.message_for_reopen = self.edit.message.is_some();
        self.edit.reopen_view = Some(view);
        self.open_path(path);
        true
    }

    fn edit_undo(&mut self) {
        self.edit_finish_typing();
        if self.edit_file_step(true) {
            return;
        }
        let Some(doc) = self.edit.doc.clone() else { return };
        if !self.edit.history.can_undo() || self.edit.session.is_none() {
            return;
        }
        let before: Vec<usize> = self.edit.session.as_ref().map(|s| s.changed_pages().collect()).unwrap_or_default();
        let pw = self.edit.password.as_ref().map(|p| p.duplicate());
        match self.edit.history.undo(doc, pw.as_ref().map_or(b"", |p| p.as_str().as_bytes())) {
            Ok(s) => {
                self.edit.session = Some(s);
                self.edit.deselect();
                self.edit.gesture = None;
                self.edit.field = None;
                // Pages changed before and not now are drawn from the file again.
                self.edit_apply_pages(&before);
            }
            Err(e) => log::warn!("undo: {e}"),
        }
    }

    fn edit_redo(&mut self) {
        self.edit_finish_typing();
        if self.edit_file_step(false) {
            return;
        }
        let Some(doc) = self.edit.doc.clone() else { return };
        if !self.edit.history.can_redo() {
            return;
        }
        if self.edit.session().is_none() {
            return;
        }
        let before: Vec<usize> = self.edit.session.as_ref().map(|s| s.changed_pages().collect()).unwrap_or_default();
        let s = self.edit.session.as_mut().expect("a session");
        if let Err(e) = self.edit.history.redo(s) {
            log::warn!("redo: {e}");
            // Part of the step may be in the session: make it again from the steps.
            match self.edit.history.rebuild_all(doc, self.edit.password_bytes()) {
                Ok(s) => self.edit.session = Some(s),
                Err(e) => log::warn!("redo: {e}"),
            }
        }
        self.edit.deselect();
        self.edit.gesture = None;
        self.edit.field = None;
        self.edit_apply_pages(&before);
    }

    /// Show the changes made since the last call: the engine draws the
    /// changed pages again from the edited document; nothing else is redone.
    fn edit_apply(&mut self) {
        // (The Comments panel reads the changed session again.)
        self.edit.comments = None;
        self.edit_apply_pages(&[]);
    }

    /// [`Self::edit_apply`], drawing `also` again too (pages an undo took
    /// the changes of back). Printing and prepress get the edited document.
    pub(super) fn edit_apply_pages(&mut self, also: &[usize]) {
        // What the form overlays, the designer and the Redact menu read.
        self.forms_changed();
        let Some(s) = self.edit.session.as_mut() else { return };
        match s.apply() {
            Ok(applied) => {
                let mut changed = applied.pages.clone();
                changed.extend_from_slice(also);
                changed.sort_unstable();
                changed.dedup();
                if !changed.is_empty() {
                    if let Some(src) = self.source.clone() {
                        let turned = src.replaced(applied.source.clone() as Arc<dyn PageSource>, &changed);
                        self.source = Some(turned.clone());
                        let pages: Vec<u32> = changed.iter().map(|&p| p as u32).collect();
                        if let Some(g) = &mut self.gfx {
                            for (p, old) in g.engine.replace_pages(turned, &pages) {
                                applied.source.keep_until_loaded(p as usize, old);
                            }
                        }
                        for &p in &pages {
                            self.thumbs.forget(p);
                        }
                    }
                    log::info!("edit: pages {changed:?} drawn again");
                    // What is printed (and checked for print) is what is shown.
                    let edited = applied.source.edited().clone();
                    self.edit.edited = Some(edited.clone());
                    self.printing.set_document(Some(edited.clone()), self.edit.path.as_deref());
                    // (In the document's own colours, not a reading mode's.)
                    self.prepress.set_edited_document(crate::docview::without_recolor(&edited));
                }
                if !self.edit.cache_off && self.edit.dirty() {
                    // Previews of edited pages must not be stored as the file's.
                    self.edit.cache_off = true;
                    self.preview_key = None;
                    self.install_capture();
                }
            }
            Err(e) => {
                log::warn!("edit: {e}");
                self.edit.message = Some((text::T::CannotEdit.get().into(), e));
            }
        }
        self.edit_title();
        self.ui_changed();
    }

    // ---------------------------------------------------------------- saving

    fn edit_snapshot(&self) -> ViewSnapshot {
        let (w, h) = self.vp.size();
        ViewSnapshot {
            rotation: self.rotation,
            fit: self.vp.fit(),
            fit_height: self.vp.fits_height(),
            zoom_relative: self.vp.zoom_relative(),
            centre: self.vp.screen_to_doc(Point::new(w * 0.5, h * 0.5)),
            page: self.vp.current_page(),
        }
    }

    fn edit_save_dialog(&mut self) {
        if self.dialog_open || self.edit.doc.is_none() {
            return;
        }
        self.edit_finish_typing();
        self.dialog_open = true;
        let proxy = self.proxy.clone();
        let name = self.edit.path.as_deref().map(file_name).unwrap_or_default();
        let dir = self.edit.path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let title = if self.edit.dirty() { text::T::SaveAsTitle.get() } else { text::T::SaveCopyTitle.get() };
        let mut d = rfd::FileDialog::new().set_title(title).add_filter(text::T::PdfDocuments.get(), &["pdf"]).set_file_name(name);
        if let Some(dir) = dir {
            d = d.set_directory(dir);
        }
        // Modal to the window (which takes no input meanwhile), and bound to
        // the tab that asked: switching tabs waits for it (`app/tabs.rs`).
        if let Some(g) = &self.gfx {
            d = d.set_parent(&*g.window);
        }
        let tab = self.tabs_shown_id();
        self.tabs_save_dialog(Some(tab));
        let r = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
            let path = d.save_file();
            let _ = proxy.send_event(AppEvent::Edit(Box::new(EditEvent::SaveDialog { path, tab })));
        });
        if r.is_err() {
            self.dialog_open = false;
            self.tabs_save_dialog(None);
        }
    }

    /// Commit what is being typed (a field, a note): before saving, closing,
    /// printing, another tab.
    pub(super) fn edit_finish_typing(&mut self) {
        if self.edit.field.is_some() {
            self.edit_commit_field(None);
        }
        if self.edit.selected.as_ref().is_some_and(|s| s.note) {
            self.edit_close_note();
        }
        if self.edit.text.is_some() {
            self.annot_commit_text();
        }
    }

    /// Save to `target` (the shown file when `None`). The file is written
    /// next to the target on a background thread and then replaces it.
    fn edit_save(&mut self, target: Option<PathBuf>) {
        if self.edit.saving {
            return;
        }
        self.edit_finish_typing();
        if self.edit.sign_prompt {
            // A note's text waits for "edit anyway?".
            return;
        }
        // Required fields left empty: a notice (the save goes on); a static
        // XFA form: what to do with its XFA data, asked once.
        self.forms_required_notice();
        if self.forms_before_save(&target) {
            return;
        }
        if self.edit.session.is_none() && self.edit.carry.is_some() {
            // Changes kept from a failed save, and the file did not open again.
            self.edit.message = Some((text::T::SaveFailed.get().into(), text::T::ReopenFailed.get().into()));
            return;
        }
        let Some(path) = self.edit.path.clone() else { return };
        let Some(doc) = self.edit.doc.clone() else { return };
        let target = target.unwrap_or_else(|| path.clone());
        let same = same_file(&target, &path);
        let (base, update) = match &self.edit.session {
            Some(s) if s.is_dirty() => (s.base().clone(), s.update_bytes()),
            _ if same => return,
            _ => (doc, Vec::new()),
        };
        self.edit.saving = true;
        self.edit.reopen_view = Some(self.edit_snapshot());
        let proxy = self.proxy.clone();
        let changed = !update.is_empty();
        let base_len = base.pdf().data().as_ref().len() as u64;
        let spawned = std::thread::Builder::new().name("pdfrust-save".into()).spawn(move || {
            let ev = match incr::write_temp(&target, base.pdf().data().as_ref(), &update) {
                Err(e) => EditEvent::Failed(e.to_string()),
                Ok(tmp) => {
                    drop(base);
                    let replaced = incr::replace(&tmp, &target, if same { Duration::ZERO } else { Duration::from_secs(5) })
                        .map_err(|e| e.to_string());
                    if replaced.is_err() && !same {
                        let _ = std::fs::remove_file(&tmp);
                    }
                    EditEvent::Written { tmp, target, replaced, changed, base_len }
                }
            };
            let _ = proxy.send_event(AppEvent::Edit(Box::new(ev)));
        });
        if spawned.is_err() {
            self.edit.saving = false;
        }
        self.ui_changed();
    }

    pub(super) fn edit_event(&mut self, e: EditEvent) {
        match e {
            EditEvent::Picked { what, path } => self.annot_picked(what, path),
            EditEvent::FormPicked { what, path, tab } => self.forms_picked(what, path, tab),
            EditEvent::Rewrite(e) => self.rewrite_event(e),
            EditEvent::SaveDialog { path, tab } => {
                self.dialog_open = false;
                self.tabs_save_dialog(None);
                if let Some(p) = path {
                    let p = if p.extension().is_none() { p.with_extension("pdf") } else { p };
                    // Saved from the document that asked: its tab is shown
                    // first if another one is (or it was closed: nothing).
                    if self.tabs_show_id(tab) {
                        self.edit_save(Some(p));
                    } else {
                        log::warn!("save as: the tab that asked is gone; nothing saved");
                    }
                }
            }
            EditEvent::Failed(msg) => {
                self.edit.saving = false;
                self.edit.reopen_view = None;
                self.edit.pending = None;
                self.edit.message = Some((text::T::SaveFailed.get().into(), msg));
            }
            EditEvent::Written { tmp, target, replaced, changed, base_len } => match replaced {
                Ok(()) => self.edit_saved(target, changed),
                Err(msg) if same_file(&target, self.edit.path.as_deref().unwrap_or(Path::new(""))) => {
                    // The file could not be replaced while it is open (no
                    // POSIX rename on this volume): let go of it, try again;
                    // if something still holds it, append the update to it.
                    log::info!("save: replacing the open file failed ({msg}); closing it first");
                    self.edit.carry = self.edit.session.take().map(EditSession::into_changes);
                    self.edit.carry_path = self.edit.carry.as_ref().and(self.edit.path.clone());
                    self.edit_release_document();
                    let proxy = self.proxy.clone();
                    let target2 = target.clone();
                    let spawned = std::thread::Builder::new().name("pdfrust-save".into()).spawn(move || {
                        let mut result = incr::replace(&tmp, &target2, Duration::from_secs(5)).map_err(|e| e.to_string());
                        if let Err(e) = &result {
                            log::info!("save: replacing still failed ({e}); appending the changes to the file");
                            result = append_in_place(&tmp, &target2, base_len)
                                .map_err(|a| format!("{e}\n{}: {a}", text::T::AppendFailed.get()));
                        }
                        let _ = std::fs::remove_file(&tmp);
                        let _ = proxy.send_event(AppEvent::Edit(Box::new(EditEvent::Replaced { target: target2, result })));
                    });
                    if spawned.is_err() {
                        self.edit.saving = false;
                        self.edit.pending = None;
                        self.open_path(target);
                        self.edit.message = Some((text::T::SaveFailed.get().into(), text::T::SavedCopyKept.get().into()));
                    }
                }
                Err(msg) => {
                    self.edit.saving = false;
                    self.edit.reopen_view = None;
                    self.edit.pending = None;
                    self.edit.message = Some((text::T::SaveFailed.get().into(), msg));
                }
            },
            EditEvent::Replaced { target, result } => match result {
                Ok(()) => {
                    self.edit.carry = None;
                    self.edit.carry_path = None;
                    self.edit_saved(target, true);
                }
                Err(msg) => {
                    // The original is unchanged: open it again, the changes
                    // (kept in `carry`, with the message) go onto it once
                    // it is shown (`edit_document_shown`).
                    self.edit.saving = false;
                    self.edit.pending = None;
                    self.edit.message = Some((text::T::SaveFailed.get().into(), format!("{msg}\n{}", text::T::SavedCopyKept.get())));
                    self.open_path(target);
                }
            },
        }
        // Documents asked for while saving open now.
        if !self.edit.saving {
            self.tabs_open_queued();
        }
        self.ui_changed();
    }

    /// Let go of the shown document everywhere (to replace its file): every
    /// part of the reader handed an `Arc<Document>` of it (`on_loaded`) or of
    /// its edited form (`edit_apply`). A print job that runs keeps its own;
    /// then the update is appended to the file instead.
    pub(super) fn edit_release_document(&mut self) {
        if let Some(g) = &mut self.gfx {
            g.engine.set_document(None);
        }
        if let Some(s) = &mut self.search {
            s.set_document(None);
        }
        if let Some(t) = &mut self.textsel {
            t.set_document(None);
        }
        self.nav.set_document(None);
        self.prepress.set_document(None);
        self.printing.set_document(None, None);
        // (A running check lets go of its copy when it ends.)
        self.signatures.clear();
        self.thumbs.clear();
        if let Some(p) = &mut self.previews {
            p.set_document(None);
        }
        self.source = None;
        self.edit.doc = None;
        self.edit.edited = None;
    }

    /// The file was saved as `target`: show it (opened anew, as the view
    /// was), then do what waited for the save.
    fn edit_saved(&mut self, target: PathBuf, changed: bool) {
        self.edit.saving = false;
        let switch = changed || !same_file(&target, self.edit.path.as_deref().unwrap_or(Path::new("")));
        log::info!("saved {}", target.display());
        if changed {
            // Saved: nothing is unsaved any more.
            self.edit.session = None;
            self.edit.deselect();
            self.edit.gesture = None;
            self.edit.field = None;
        }
        if self.edit.pending.is_some() {
            self.edit.reopen_view = None;
            self.edit_run_pending();
            return;
        }
        if switch && changed {
            self.open_path(target);
        } else {
            // A copy: the shown document stays.
            self.edit.reopen_view = None;
            self.edit_title();
        }
    }

    fn edit_run_pending(&mut self) {
        match self.edit.pending.take() {
            // With other tabs of unsaved changes, those are asked about next.
            Some(Pending::Close) => self.edit.exit = !self.tabs_close_window_next(),
            Some(Pending::CloseTab) => self.tabs_close_shown(),
            Some(Pending::Open(p)) => {
                self.edit.session = None;
                self.open_path(p);
            }
            None => {}
        }
    }

    // ---------------------------------------------------------------- guards

    /// Opening `path` instead of a document with unsaved changes: ask first.
    pub(super) fn edit_guard_open(&mut self, path: &Path) -> bool {
        if !self.edit.dirty() || self.edit.saving {
            return self.edit.saving;
        }
        // The file of changes kept from a failed save, opened again to take them.
        if self.edit.session.is_none() && self.edit.carry_path.as_deref().is_some_and(|p| same_file(p, path)) {
            return false;
        }
        self.edit.pending = Some(Pending::Open(path.to_path_buf()));
        self.edit.prompt = true;
        self.ui_changed();
        true
    }

    /// The window is being closed: with unsaved changes, ask first.
    pub(super) fn edit_close_requested(&mut self) -> bool {
        if self.edit.saving {
            self.edit.pending = Some(Pending::Close);
            return true;
        }
        if !self.edit.dirty() {
            return false;
        }
        self.edit.pending = Some(Pending::Close);
        self.edit.prompt = true;
        self.ui_changed();
        true
    }

    pub(super) fn edit_wants_exit(&mut self) -> bool {
        std::mem::take(&mut self.edit.exit)
    }

    /// First frame of a document opened again after a save: the view as it
    /// was. Returns whether it applied one.
    pub(super) fn edit_restore_view(&mut self, now: f64) -> bool {
        let Some(v) = self.edit.reopen_view.take() else { return false };
        let Some(layout): Option<Arc<DocLayout>> = self.vp.layout().cloned() else { return false };
        match v.fit {
            Some(Fit::Page) => {
                self.vp.go_to_page(v.page.unwrap_or(0));
                self.vp.fit_page(now);
            }
            Some(Fit::Width) => self.vp.relayout(layout, Some(v.centre), now),
            None if v.fit_height => {
                self.vp.go_to_page(v.page.unwrap_or(0));
                self.vp.fit_height(now);
            }
            None => {
                self.vp.set_zoom_relative(v.zoom_relative, false, now);
                self.vp.relayout(layout, Some(v.centre), now);
            }
        }
        true
    }

    // ------------------------------------------------------------------ demo

    /// `--edit-demo`: annotate and fill in the shown page once it is shown
    /// (for screenshots of the edited view and the editing interface).
    pub(super) fn edit_demo_step(&mut self) {
        if !self.edit.demo || self.pending_view.is_some() || self.edit.doc.is_none() {
            return;
        }
        self.edit.demo = false;
        let page = self.vp.current_page().unwrap_or(0);
        let doc = self.edit.doc.clone().unwrap();
        let text = doc.page_text(page).ok();
        let size = doc.page_size(page);
        let Some(s) = self.edit.session() else {
            self.edit_unavailable();
            return;
        };
        if let Some(t) = &text {
            let n = t.len().min(60);
            let rects = t.range_rects(0..n);
            let _ = s.add_markup(page, Markup::Highlight, &rects, COLORS[0]);
            if t.len() > 80 {
                let _ = s.add_markup(page, Markup::Underline, &t.range_rects(60..t.len().min(110)), COLORS[4]);
            }
        }
        let note = s.add_note(page, Point::new(size.width - 50.0, 50.0), "Reviewed with Velor", COLORS[0]).ok();
        let wave: Vec<Point> =
            (0..60).map(|i| Point::new(60.0 + i as f64 * 3.0, size.height - 80.0 + (i as f64 * 0.25).sin() * 14.0)).collect();
        let _ = s.add_ink(page, &[wave], COLORS[2], 2.0);
        let fields: Vec<(usize, FieldKind)> = if pdfrust_annot::has_form(&doc) {
            s.forms().fields.iter().enumerate().filter(|(_, f)| f.editable()).map(|(i, f)| (i, f.kind)).collect()
        } else {
            Vec::new()
        };
        if let Some(&(f, _)) = fields.iter().find(|(_, k)| *k == FieldKind::Text) {
            let _ = s.set_field_value(f, "Velor");
        }
        if let Some(&(f, _)) = fields.iter().find(|(_, k)| *k == FieldKind::CheckBox) {
            let _ = s.set_field_checked(f, 0, true);
        }
        let selected = note.and_then(|id| {
            let a = s.annotations(page).into_iter().find(|a| a.id == Some(id))?;
            Some(Selected { page, id, rect: a.rect, note: true, comment: false, author: a.author, text: a.contents.clone(), original: a.contents, focus: 0 })
        });
        self.edit.strip = true;
        self.edit.selected = selected;
        self.annot_refresh();
        // These changes are not undo steps.
        self.edit.history.off = true;
        self.edit_apply();
        if self.args.edit_prompt {
            self.edit.prompt = true;
            self.edit.pending = Some(Pending::Close);
        }
    }

    // ---------------------------------------------------------------- script

    /// `--edit-script`: run the next step once the view is settled and the
    /// text of the pages in view is at hand (selections need it). Steps go
    /// through the same input handlers as the mouse.
    pub(super) fn edit_script_step(&mut self) {
        if self.edit.script.is_empty() || self.pending_view.is_some() || !self.has_doc() || self.edit.saving || self.edit.doc.is_none() {
            return;
        }
        if self.edit.script_wait > 0 {
            self.edit.script_wait -= 1;
            return;
        }
        if let (Some(t), Some(layout)) = (&self.textsel, self.vp.layout()) {
            let view = self.vp.view_state(self.viewport_origin, now_secs(self.epoch));
            if super::visible_pages(layout, &view).any(|p| t.text(p as u32).is_none()) {
                return;
            }
        }
        let Some(step) = self.edit.script.pop_front() else { return };
        println!("edit-script: {step}");
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let at = |x: &str, y: &str| -> Option<Point> { Some(Point::new(ox + x.parse::<f64>().ok()? * w, oy + y.parse::<f64>().ok()? * h)) };
        let parts: Vec<&str> = step.split_whitespace().collect();
        let rest = step.split_once(' ').map_or("", |r| r.1).to_owned();
        use winit::event::MouseButton;
        match parts.as_slice() {
            ["tool", name] => {
                let t = match *name {
                    "highlight" => Tool::Highlight,
                    "underline" => Tool::Underline,
                    "strike" | "strikeout" => Tool::StrikeOut,
                    "note" => Tool::Note,
                    "ink" | "draw" => Tool::Ink,
                    // Every other tool by its settings name (`annot_tools::code`).
                    other => crate::annot_tools::from_code(other).unwrap_or(Tool::None),
                };
                self.edit_action(EditAction::Tool(t));
            }
            ["click", x, y] => {
                if let Some(p) = at(x, y) {
                    println!("edit-script:   at {:?}", self.page_point(p));
                    self.on_cursor_moved(p);
                    self.on_mouse_button(MouseButton::Left, ElementState::Pressed);
                    self.on_mouse_button(MouseButton::Left, ElementState::Released);
                }
            }
            ["drag", x1, y1, x2, y2] => {
                if let (Some(a), Some(b)) = (at(x1, y1), at(x2, y2)) {
                    println!("edit-script:   from {:?} to {:?}", self.page_point(a), self.page_point(b));
                    let wave = if self.edit.tool == Tool::Ink { 10.0 } else { 0.0 };
                    self.on_cursor_moved(a);
                    self.on_mouse_button(MouseButton::Left, ElementState::Pressed);
                    for i in 1..=12 {
                        let t = i as f64 / 12.0;
                        let p = a + (b - a) * t;
                        // A little wave, so that a drawn stroke is not straight.
                        self.on_cursor_moved(Point::new(p.x, p.y + (t * std::f64::consts::TAU).sin() * wave));
                    }
                    self.on_mouse_button(MouseButton::Left, ElementState::Released);
                }
            }
            ["type", ..] => {
                if let Some(f) = &mut self.edit.field {
                    f.text = rest;
                } else if let Some(sel) = &mut self.edit.selected {
                    sel.text = rest;
                }
            }
            ["tab"] => {
                if self.edit.field.is_some() {
                    self.edit_action(EditAction::FieldNext(false));
                } else if self.edit.check_form() {
                    self.edit_tab_first();
                }
            }
            ["enter"] => {
                if let Some((f, w)) = self.edit.field.as_ref().map(|f| (f.field, f.widget)) {
                    self.edit_action(EditAction::FieldCommit(f, w));
                } else {
                    self.edit_action(EditAction::CloseNote);
                }
            }
            ["escape"] => {
                if self.edit.field.is_some() {
                    self.edit_action(EditAction::FieldCancel);
                } else if self.edit.selected.is_some() {
                    self.edit_close_note();
                } else {
                    self.edit_action(EditAction::Tool(Tool::None));
                }
            }
            ["delete"] => self.edit_action(EditAction::DeleteSelected),
            ["undo"] => self.edit_action(EditAction::Undo),
            ["redo"] => self.edit_action(EditAction::Redo),
            ["wait"] => self.edit.script_wait = 40,
            ["save"] => self.edit_action(EditAction::Save),
            ["save", path] => self.edit_save(Some(PathBuf::from(path))),
            ["choose", value] => self.edit_action(EditAction::FieldChoose(value.to_string())),
            _ => println!("edit-script: unknown step {step:?}"),
        }
        let s = self.edit.session.as_ref();
        println!(
            "edit-script:   dirty {}  objects {}  selected {}  field {}",
            self.edit.dirty(),
            s.map_or(0, |s| s.object_count()),
            self.edit.selected.as_ref().map_or("-".into(), |s| format!("{:?}", s.id)),
            self.edit.field.as_ref().map_or("-".into(), |f| format!("{} {:?}", f.field, f.text)),
        );
        self.edit.script_wait = 3;
        self.ui_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_stroke_is_drawn_to_its_end() {
        // A stroke far longer than the dots of the old 6,000 limit covered.
        let pts: Vec<[f64; 2]> = (0..2000).map(|i| [i as f64 * 20.0, (i % 2) as f64 * 5.0]).collect();
        let dots = ink_dots(&pts, 2.0, INK_DOTS);
        assert!(dots.len() <= INK_DOTS);
        assert_eq!(dots.first(), Some(&pts[0]));
        assert_eq!(dots.last(), Some(pts.last().unwrap()), "the end of the stroke is drawn");
        // A short stroke: dots close enough to read as a line.
        let dots = ink_dots(&[[0.0, 0.0], [10.0, 0.0]], 2.0, INK_DOTS);
        assert!(dots.windows(2).all(|w| (w[1][0] - w[0][0]).abs() <= 0.8 + 1e-9), "{dots:?}");
        assert_eq!(dots.last(), Some(&[10.0, 0.0]));
        assert!(ink_dots(&[], 2.0, INK_DOTS).is_empty());
        assert_eq!(ink_dots(&[[3.0, 4.0]], 2.0, INK_DOTS), vec![[3.0, 4.0]]);
    }

    #[test]
    fn appending_in_place_needs_the_file_as_it_was_opened() {
        let dir = std::env::temp_dir().join(format!("pdfrust-append-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (target, tmp) = (dir.join("a.pdf"), dir.join("a.pdf.pdfrust-saving"));
        let base = crate::edit::tests::one_page_pdf();
        std::fs::write(&target, &base).unwrap();
        std::fs::write(&tmp, [base.as_slice(), b"% update\n"].concat()).unwrap();
        // Still open (memory-mapped) while the update is appended, as when a
        // print job holds the document.
        let doc = pdfrust_scene::Document::open(&target).unwrap();
        append_in_place(&tmp, &target, base.len() as u64).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), std::fs::read(&tmp).unwrap());
        assert_eq!(doc.pdf().data().as_ref(), base.as_slice(), "the open document sees the file as opened");
        drop(doc);
        // Changed meanwhile (longer, or other bytes): not touched.
        assert!(append_in_place(&tmp, &target, base.len() as u64).is_err());
        let mut other = base.clone();
        other[3] = b'X';
        std::fs::write(&target, &other).unwrap();
        assert!(append_in_place(&tmp, &target, base.len() as u64).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), other);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
