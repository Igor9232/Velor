//! The annotation tools wired into the application: pointer, keys and the
//! right-click menu on the pages, the operations they end in (through the
//! editor's undo steps), the previews and handles drawn over the pages,
//! and the commands of the property bar, the stamp and signature flyouts
//! and the Comments panel. A child of `edit_app` (declared there), so it
//! reaches the application's state like the rest of editing; the
//! decisions themselves are pure functions in `annot_tools.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use pdfrust_annot::{annot_flags, AnnotEdit, AnnotOp, Annotation, Id, Order, SignatureBlob, StateModel, Subtype};
use pdfrust_core::kurbo::{Point, Rect, Vec2};

use super::super::{now_secs, App, AppEvent};
use super::{ink_dots, EditEvent, OUTLINE};
use crate::annot_props::{self, PropChange, Props};
use crate::annot_text::T as AT;
use crate::annot_tools::{self as tools, Gesture, Grab, Input};
use crate::comments_panel::CommentCmd;
use crate::context_menu::{Cmd, Menu, Target};
use crate::edit::{text, ClipItem, EditAction, Op, Selected, TextEditing, Tool, CLIPBOARD};
use crate::l10n::Text;
use crate::overlay::Quad;
use crate::stamps::StampChoice;

/// What a file dialog of the annotation tools picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    StampImage,
    StampPdf,
    SignatureImage,
}

/// Distance of the turning handle beyond the top handle, logical pixels.
const ROTATE_PX: f64 = 22.0;
/// A press this close (logical pixels) to a handle grabs it.
const HANDLE_PX: f64 = 7.0;
/// Pick tolerance for annotations, logical pixels.
const PICK_PX: f64 = 4.0;
/// A drag shorter than this (logical pixels) is a click.
const CLICK_PX: f64 = 4.0;

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// The marquee's and dashed boxes' outline (premultiplied).
const BOX_EDGE: [f32; 4] = [0.30, 0.50, 0.85, 0.85];

impl App {
    // -------------------------------------------------------------- basics

    /// Page-space length of `px` logical pixels at the current zoom.
    fn annot_tol(&self, px: f64) -> f64 {
        self.vp.logical(px) / self.vp.zoom().max(1e-6)
    }

    /// Scale factor applied by the renderer to `NoZoom` annotations (such as
    /// sticky notes) about their upper-left corner at the current zoom.
    /// Matches `pdfrust_scene::encode::Encoder::nozoom_factor`.
    pub(super) fn annot_nozoom_factor(&self) -> f64 {
        let z = self.vp.zoom();
        if !(z.is_finite() && z > 0.0) {
            return 1.0;
        }
        let reference = self.vp.logical(96.0 / 72.0);
        (reference / z).min(16.0)
    }

    /// The page-space rectangle where `a` actually renders on screen (taking
    /// `NoZoom` scaling about its upper-left corner into account).
    pub(super) fn annot_visual_rect(&self, a: &Annotation) -> Rect {
        let r = a.rect;
        if a.flags & annot_flags::NO_ZOOM as u32 != 0 {
            let k = self.annot_nozoom_factor();
            Rect::new(r.x0, r.y0, r.x0 + r.width() * k, r.y0 + r.height() * k)
        } else {
            r
        }
    }

    /// Hit-test annotations on `page` at `p`, respecting the true on-screen
    /// `NoZoom` visual bounds of sticky notes so the entire icon is clickable
    /// at every zoom level.
    fn annot_hit_at(&mut self, page: usize, p: Point, tol: f64, links: bool) -> Option<(Annotation, pdfrust_annot::HitPart)> {
        let k = self.annot_nozoom_factor();
        let s = self.edit.session()?;
        s.list_annotations(page)
            .into_iter()
            .rev()
            .filter(|a| !a.is_hidden() && !a.is_reply() && (links || a.subtype != Subtype::Link))
            .filter(|a| a.flags & annot_flags::NO_VIEW as u32 == 0)
            .find_map(|a| {
                if a.flags & annot_flags::NO_ZOOM as u32 != 0 {
                    let r = a.rect;
                    let vr = Rect::new(r.x0, r.y0, r.x0 + r.width() * k, r.y0 + r.height() * k);
                    if p.x >= vr.x0 - tol && p.x <= vr.x1 + tol && p.y >= vr.y0 - tol && p.y <= vr.y1 + tol {
                        return Some((a, pdfrust_annot::HitPart::Body));
                    }
                    None
                } else {
                    a.hit(p, tol).map(|h| (a, h))
                }
            })
    }

    /// The point of window position `c` in page `page`'s space (also
    /// outside the page: for drags that leave it).
    fn annot_point_on(&self, c: Point, page: usize) -> Option<Point> {
        let layout = self.vp.layout()?;
        if page >= layout.page_count() {
            return None;
        }
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let d = self.vp.screen_to_doc(Point::new(c.x - ox, c.y - oy));
        let pr = layout.page_rect(page);
        let inner = self.rotation.inner_size(pr.size());
        Some(self.rotation.unmap_point(inner, Point::new(d.x - pr.x0, d.y - pr.y0)))
    }

    /// Window position of a page-space point.
    fn annot_px(&self, page: usize, p: Point) -> Option<[f64; 2]> {
        self.edit_rect_px(page, Rect::from_points(p, p)).map(|r| [r[0], r[1]])
    }

    /// Whether the document may be annotated now (asks "edit anyway?" for a
    /// signed one; says why not otherwise).
    fn annot_ready(&mut self) -> bool {
        if let Some(why) = self.edit.annotate_denied() {
            self.edit.message = Some((text::T::CannotEdit.get().into(), why.into()));
            self.edit.tool = Tool::None;
            self.ui_changed();
            return false;
        }
        if !self.edit_may_change() {
            return false;
        }
        if self.edit.session().is_none() {
            self.edit_unavailable();
            return false;
        }
        true
    }

    fn annot_run(&mut self, op: AnnotOp, join: bool) -> Result<Option<Id>, String> {
        let author = annot_props::author();
        self.edit.run(Op::Annot { op, author }, join)
    }

    /// Show an error of the library in a message.
    fn annot_failed(&mut self, e: String) {
        log::warn!("annotate: {e}");
        self.edit.message = Some((text::T::CannotEdit.get().into(), e));
        self.ui_changed();
    }

    /// Make a new annotation with tool `t` (one undo step with the
    /// properties the operation does not take). Returns its page and id.
    fn annot_create(&mut self, t: Tool, page: usize, op: AnnotOp) -> Option<Id> {
        if !self.annot_ready() {
            return None;
        }
        let props = self.edit.props_of(t);
        let id = match self.annot_run(op, false) {
            Ok(Some(id)) => id,
            Ok(None) => return None,
            Err(e) => {
                self.annot_failed(e);
                return None;
            }
        };
        let after = tools::after_create(t, &props);
        if !after.is_empty() {
            if let Err(e) = self.annot_run(AnnotOp::Edit { page, id, edits: after }, true) {
                log::warn!("annotate: {e}");
            }
        }
        self.edit_apply();
        Some(id)
    }

    /// Select annotations `ids` of `page` (the first is the main one);
    /// `popup`: show its text popup (a note).
    pub(super) fn annot_select(&mut self, page: usize, ids: Vec<Id>, popup: bool) {
        self.edit.deselect();
        let Some(&first) = ids.first() else {
            self.ui_changed();
            return;
        };
        let Some(a) = self.edit.session.as_ref().and_then(|s| s.annotation(page, first)) else {
            self.ui_changed();
            return;
        };
        let popup = popup && a.subtype == Subtype::Text;
        self.edit.selected = Some(Selected {
            page,
            id: first,
            rect: a.rect,
            note: popup,
            comment: false,
            author: a.author.clone(),
            text: a.contents.clone(),
            original: a.contents.clone(),
            focus: if popup { 4 } else { 0 },
        });
        self.edit.also = ids.into_iter().skip(1).filter(|&i| i != first).collect();
        self.annot_refresh();
        if let Some(t) = &mut self.textsel {
            t.clear();
        }
        self.ui_changed();
    }

    /// Read the selected annotations again (after a change); those gone
    /// are no longer selected.
    pub(super) fn annot_refresh(&mut self) {
        self.edit.comments = None;
        let Some(sel) = self.edit.selected.as_ref() else {
            self.edit.sel_annots.clear();
            self.edit.also.clear();
            return;
        };
        let page = sel.page;
        let ids = self.edit.selection_ids();
        let Some(s) = self.edit.session.as_ref() else { return };
        let annots: Vec<Annotation> = ids.iter().filter_map(|&id| s.annotation(page, id)).collect();
        match annots.first() {
            Some(a) if a.id == ids[0] => {
                if let Some(sel) = &mut self.edit.selected {
                    sel.rect = a.rect;
                }
            }
            _ => {
                self.edit.selected = None;
                self.edit.also.clear();
                self.edit.sel_annots.clear();
                return;
            }
        }
        self.edit.also.retain(|id| annots.iter().any(|a| a.id == *id));
        self.edit.sel_annots = annots;
    }

    // --------------------------------------------------------------- press

    /// A left press at window position `c` on `page` (`p` page space).
    /// Returns whether the editor took it.
    pub(super) fn annot_press(&mut self, c: Point, page: usize, p: Point, double: bool, had: Vec<Id>, had_page: Option<usize>) -> bool {
        let tool = self.edit.tool;
        let on_text = self.textsel.as_ref().is_some_and(|t| t.is_text_at(page as u32, p));
        let shift = self.modifiers.shift_key();
        match tools::input_of(tool) {
            Input::Freehand => {
                if self.edit_may_change() {
                    self.edit.ink = Some(crate::edit::InkDrag { page, points: vec![p] });
                }
                true
            }
            Input::Click => {
                match tool {
                    Tool::Note => self.annot_note_at(page, p),
                    _ => {
                        // Typewriter: write where clicked.
                        if self.annot_ready() {
                            let props = self.edit.props_of(tool);
                            self.annot_open_text(page, tools::typewriter_rect(p, props.text.size), tool, None, None, String::new());
                        }
                    }
                }
                true
            }
            Input::Drag => {
                if self.edit_may_change() {
                    self.edit.gesture = Some(Gesture::Draw { tool, page, from: p, to: p });
                }
                true
            }
            Input::Poly => {
                if !self.edit_may_change() {
                    return true;
                }
                let tol = self.annot_tol(HANDLE_PX);
                match self.edit.gesture.take() {
                    Some(Gesture::Poly { tool: t, page: pg, mut points, to }) if pg == page && t == tool => {
                        if tools::poly_click(tool, &mut points, p, double, tol) {
                            self.annot_finish_poly(tool, page, points);
                        } else {
                            self.edit.gesture = Some(Gesture::Poly { tool, page, points, to });
                        }
                    }
                    _ => self.edit.gesture = Some(Gesture::Poly { tool, page, points: vec![p], to: p }),
                }
                self.request_redraw();
                true
            }
            Input::SelectionOrClick | Input::SelectionOrDrag if on_text => false,
            Input::SelectionOrClick => {
                // A caret where clicked.
                let size = 12.0;
                let props = self.edit.props_of(tool);
                let spec = tools::caret_spec(p, size, &props, "");
                if let Some(id) = self.annot_create(tool, page, AnnotOp::Caret { page, spec }) {
                    self.annot_open_comment(page, id);
                }
                true
            }
            Input::SelectionOrDrag => {
                if self.edit_may_change() {
                    self.edit.gesture = Some(Gesture::Draw { tool, page, from: p, to: p });
                }
                true
            }
            Input::Selection => {
                // A form field is no text to mark.
                if self.edit.check_form() {
                    if let Some((field, widget)) = self.forms_hit(page, p) {
                        self.edit_focus_field(field, widget, true, false);
                        return true;
                    }
                }
                false
            }
            Input::Select => self.annot_press_select(c, page, p, double, shift, on_text, had, had_page),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn annot_press_select(&mut self, _c: Point, page: usize, p: Point, double: bool, shift: bool, on_text: bool, had: Vec<Id>, had_page: Option<usize>) -> bool {
        // A form field.
        if self.edit.check_form() {
            if let Some((field, widget)) = self.forms_hit(page, p) {
                self.edit_focus_field(field, widget, true, false);
                return true;
            }
        }
        let may = self.edit.annotate_denied().is_none();
        // A handle of the selected annotation.
        if may && self.edit.also.is_empty() {
            if let Some(a) = self.edit.sel_annots.first().filter(|a| a.page == page).cloned() {
                if let Some(g) = tools::grab_at(&a, p, self.annot_tol(HANDLE_PX), self.annot_tol(ROTATE_PX)) {
                    if self.edit_may_change() {
                        self.edit.gesture = Some(match g {
                            Grab::Handle(handle) => Gesture::Handle { page, id: a.id, handle, to: p, keep: shift },
                            Grab::Rotate => Gesture::Rotate { page, id: a.id, centre: tools::rotate_centre(&a), from: p, to: p, snap: shift },
                        });
                    }
                    return true;
                }
            }
        }
        // An annotation (only pages that have any, or have new ones).
        let has_annots = self.edit.session.is_some()
            || self.edit.doc.as_ref().is_some_and(|d| d.pdf().pages().get(page).is_some_and(|pg| pg.raw().contains_key(b"Annots")));
        let tol = self.annot_tol(PICK_PX);
        let hit = if has_annots { self.annot_hit_at(page, p, tol, false) } else { None };
        if let Some((a, _)) = hit {
            if shift && had_page == Some(page) && !had.is_empty() {
                let mut ids = had;
                tools::toggle(&mut ids, a.id);
                self.annot_select(page, ids, false);
                return true;
            }
            if double {
                self.annot_open_editor(&a);
                return true;
            }
            let group = had_page == Some(page) && had.len() > 1 && had.contains(&a.id);
            if group {
                // The group stays, the one pressed first.
                let mut ids = vec![a.id];
                ids.extend(had.into_iter().filter(|&i| i != a.id));
                self.annot_select(page, ids, false);
            } else {
                self.annot_select(page, vec![a.id], true);
            }
            if may && !a.is_locked() {
                self.edit.gesture = Some(Gesture::Move { page, from: p, to: p });
            }
            return true;
        }
        if !self.edit.sel_annots.is_empty() {
            self.edit.deselect();
            self.ui_changed();
        }
        // A selection box over an empty spot while annotating.
        let on_link = self.nav.link_at(page as u32, p).is_some();
        if self.edit.strip && !on_text && !on_link && !self.viewer.pans() && has_annots {
            self.edit.gesture = Some(Gesture::Marquee { page, from: p, to: p, add: shift });
            return true;
        }
        false
    }

    /// A double click on annotation `a`: its text (a free text), its note,
    /// or its comment (markups) to edit in place.
    fn annot_open_editor(&mut self, a: &Annotation) {
        match a.subtype {
            Subtype::FreeText => {
                let style = a.text.unwrap_or_default();
                let rect = match &a.shape {
                    pdfrust_annot::Shape::Box { inner } => *inner,
                    _ => a.rect,
                };
                let tool = annot_props::tool_of_annotation(a).unwrap_or(Tool::TextBox);
                self.edit.deselect();
                self.edit.text = Some(TextEditing {
                    page: a.page,
                    rect,
                    text: a.contents.clone(),
                    original: a.contents.clone(),
                    tool,
                    tip: None,
                    id: Some(a.id),
                    style,
                    focus: 4,
                });
                self.ui_changed();
            }
            Subtype::Text => self.annot_select(a.page, vec![a.id], true),
            s if s.is_markup() => self.annot_open_comment(a.page, a.id),
            _ => self.annot_select(a.page, vec![a.id], false),
        }
    }

    /// Select annotation `id` with its comment open in the popup.
    fn annot_open_comment(&mut self, page: usize, id: Id) {
        self.annot_select(page, vec![id], false);
        if let Some(sel) = &mut self.edit.selected {
            sel.note = true;
            sel.comment = true;
            sel.focus = 4;
        }
        self.ui_changed();
    }

    /// A sticky note at `p`, its popup open.
    fn annot_note_at(&mut self, page: usize, p: Point) {
        if !self.annot_ready() {
            return;
        }
        let color = self.edit.props_of(Tool::Note).color;
        // Centre the visual NoZoom icon (20pt nominal, scaled about its top-left) on the click.
        let k = self.annot_nozoom_factor();
        let at = Point::new(p.x - 10.0 * (k - 1.0), p.y - 10.0 * (k - 1.0));
        match self.edit.run(Op::Note { page, at, text: String::new(), color }, false) {
            Ok(Some(id)) => {
                let props = self.edit.props_of(Tool::Note);
                let after = tools::after_create(Tool::Note, &props);
                if !after.is_empty() {
                    let _ = self.annot_run(AnnotOp::Edit { page, id, edits: after }, true);
                }
                // One note per click: back to the normal pointer.
                self.edit.tool = Tool::None;
                self.edit_apply();
                self.annot_select(page, vec![id], true);
            }
            Ok(None) => {}
            Err(e) => self.annot_failed(e),
        }
    }

    /// Start writing free text in `rect`.
    fn annot_open_text(&mut self, page: usize, rect: Rect, tool: Tool, tip: Option<Point>, id: Option<Id>, text: String) {
        let style = self.edit.props_of(tool).text;
        self.edit.deselect();
        self.edit.text = Some(TextEditing { page, rect, original: text.clone(), text, tool, tip, id, style, focus: 4 });
        self.ui_changed();
    }

    /// Put the free text being written into the document.
    pub(super) fn annot_commit_text(&mut self) {
        let Some(t) = self.edit.text.take() else { return };
        self.ui_changed();
        match t.id {
            Some(id) => {
                if t.text != t.original && self.annot_ready() {
                    match self.annot_run(AnnotOp::Edit { page: t.page, id, edits: vec![AnnotEdit::Contents(t.text)] }, false) {
                        Ok(_) => self.edit_apply(),
                        Err(e) => self.annot_failed(e),
                    }
                }
            }
            None => {
                if t.text.trim().is_empty() {
                    return;
                }
                let mut props = self.edit.props_of(t.tool);
                props.text = t.style;
                let spec = tools::free_text_spec(t.tool, t.page, t.rect, t.tip, &t.text, &props);
                if let Some(id) = self.annot_create(t.tool, t.page, AnnotOp::FreeText(spec)) {
                    self.edit.tool = Tool::None;
                    self.annot_select(t.page, vec![id], false);
                }
            }
        }
    }

    // ---------------------------------------------------------------- drag

    /// The pointer moved to window position `c` during a gesture. Returns
    /// whether there is one.
    pub(super) fn annot_drag(&mut self, c: Point) -> bool {
        let Some(page) = self.edit.gesture.as_ref().map(Gesture::page) else { return false };
        let Some(p) = self.annot_point_on(c, page) else { return true };
        let shift = self.modifiers.shift_key();
        let moving = matches!(self.edit.gesture, Some(Gesture::Move { .. }));
        if let Some(g) = &mut self.edit.gesture {
            g.update(p, shift);
        }
        if moving {
            // Keep egui in lockstep during moves so sticky note icons & popups glide smoothly.
            self.ui_changed();
        }
        self.request_redraw();
        // (A polygon being drawn lets the view pan meanwhile: middle button, Space.)
        self.pan.is_none()
    }

    /// The left button went up: a gesture ends (polygons go on). Returns
    /// whether one did.
    pub(super) fn annot_release(&mut self) -> bool {
        let Some(g) = self.edit.gesture.take() else { return false };
        match g {
            Gesture::Poly { .. } => {
                self.edit.gesture = Some(g);
                return true;
            }
            Gesture::Draw { tool, page, from, to } => self.annot_finish_draw(tool, page, from, to),
            Gesture::Marquee { page, from, to, add } => {
                let r = Rect::from_points(from, to);
                if r.width().max(r.height()) >= self.annot_tol(CLICK_PX) {
                    let annots = self.edit.session.as_ref().map(|s| s.list_annotations(page)).unwrap_or_default();
                    let mut ids = if add && self.edit.selected.as_ref().is_some_and(|s| s.page == page) { self.edit.selection_ids() } else { Vec::new() };
                    for id in tools::marquee_pick(&annots, r) {
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                    self.annot_select(page, ids, false);
                }
            }
            g @ (Gesture::Move { .. } | Gesture::Handle { .. } | Gesture::Rotate { .. }) => self.annot_finish_manip(&g),
        }
        self.request_redraw();
        self.ui_changed();
        true
    }

    fn annot_finish_draw(&mut self, tool: Tool, page: usize, from: Point, to: Point) {
        let min = self.annot_tol(CLICK_PX);
        let props = self.edit.props_of(tool);
        match tool {
            Tool::TextBox => {
                if self.annot_ready() {
                    self.annot_open_text(page, tools::text_box_rect(from, to, min), tool, None, None, String::new());
                }
            }
            Tool::Callout => {
                if self.annot_ready() {
                    self.annot_open_text(page, tools::callout_rect(from, to, min), tool, Some(from), None, String::new());
                }
            }
            Tool::Link => {
                if let Some(r) = tools::drag_box(from, to, min) {
                    if self.annot_ready() {
                        let n = self.vp.page_count();
                        self.edit.link_dialog = Some(annot_props::LinkDialog {
                            page,
                            rect: r,
                            to_page: true,
                            page_text: (self.vp.current_page().unwrap_or(0) + 1).to_string(),
                            url: String::new(),
                            page_count: n,
                        });
                    }
                }
            }
            Tool::Stamp => {
                let time = crate::stamps::local_now();
                let op = crate::stamps::stamp_op(&self.edit.stamp, page, from, to, min, &annot_props::author(), props.opacity, &time);
                if let Some(id) = self.annot_create(tool, page, op) {
                    self.edit.tool = Tool::None;
                    self.annot_select(page, vec![id], false);
                }
            }
            Tool::Signature => {
                let blob = self.edit.signature.and_then(|i| self.edit.signature_list().get(i).cloned());
                match blob {
                    Some(signature) => {
                        let rect = tools::image_rect(from, to, min);
                        if let Some(id) = self.annot_create(tool, page, AnnotOp::Signature { page, rect, signature, color: props.color }) {
                            self.edit.tool = Tool::None;
                            self.annot_select(page, vec![id], false);
                        }
                    }
                    None => self.edit.pad = Some(Default::default()),
                }
            }
            Tool::Redact => {
                if let Some(op) = tools::drag_box(from, to, min).and_then(|r| tools::redact_op(page, &[r], &props)) {
                    self.annot_create(tool, page, op);
                }
            }
            _ => {
                let scale = annot_props::measure_scale();
                if let Some(spec) = tools::shape_spec(tool, page, &[from, to], &props, &scale) {
                    self.annot_create(tool, page, AnnotOp::Shape(spec));
                }
            }
        }
    }

    fn annot_finish_poly(&mut self, tool: Tool, page: usize, points: Vec<Point>) {
        let props = self.edit.props_of(tool);
        let scale = annot_props::measure_scale();
        if let Some(spec) = tools::shape_spec(tool, page, &points, &props, &scale) {
            self.annot_create(tool, page, AnnotOp::Shape(spec));
        }
        self.request_redraw();
    }

    /// Finish the polygon being drawn (Enter): with enough vertices it is made.
    fn annot_finish_poly_now(&mut self) -> bool {
        match self.edit.gesture.take() {
            Some(Gesture::Poly { tool, page, points, .. }) => {
                self.annot_finish_poly(tool, page, points);
                self.ui_changed();
                true
            }
            other => {
                self.edit.gesture = other;
                false
            }
        }
    }

    fn annot_finish_manip(&mut self, g: &Gesture) {
        let page = g.page();
        // Less than a few pixels from the press: a click, not a drag.
        let pressed = self.edit.last_press.map(|l| l.3);
        let moved = match g {
            Gesture::Move { from, to, .. } | Gesture::Rotate { from, to, .. } => (*to - *from).hypot(),
            Gesture::Handle { to, .. } => pressed.map_or(f64::INFINITY, |p| (*to - p).hypot()),
            _ => 0.0,
        };
        if moved < self.annot_tol(CLICK_PX) * 0.75 {
            return;
        }
        let targets: Vec<Annotation> = match g {
            Gesture::Move { .. } => self.edit.sel_annots.iter().filter(|a| !a.is_locked()).cloned().collect(),
            Gesture::Handle { id, .. } | Gesture::Rotate { id, .. } => self.edit.sel_annots.iter().filter(|a| a.id == *id).cloned().collect(),
            _ => Vec::new(),
        };
        let edits: Vec<(Id, AnnotEdit)> = targets.iter().filter_map(|a| tools::gesture_edit(a, g).map(|e| (a.id, e))).collect();
        // A click (nothing moved) changes nothing, and asks nothing.
        if edits.is_empty() || !self.annot_ready() {
            return;
        }
        let mut join = false;
        for (id, e) in edits {
            match self.annot_run(AnnotOp::Edit { page, id, edits: vec![e] }, join) {
                Ok(_) => join = true,
                Err(e) => log::warn!("annotate: {e}"),
            }
        }
        if join {
            self.edit_apply();
            self.annot_refresh();
        }
    }

    // ----------------------------------------------------------- selection

    /// Delete the selection (one undo step). Locked annotations are never
    /// deleted unasked: the others go, and for the locked ones "Delete
    /// anyway?" is asked (deleting them is `delete_annotation_checked` with
    /// `force`, `Op::DeleteLocked`) rather than keeping them in silence.
    pub(super) fn annot_delete_selection(&mut self) {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return };
        if !self.annot_ready() {
            return;
        }
        let ids: Vec<Id> = self.edit.sel_annots.iter().filter(|a| !a.is_locked()).map(|a| a.id).collect();
        let locked: Vec<Id> = self.edit.sel_annots.iter().filter(|a| a.is_locked()).map(|a| a.id).collect();
        if ids.is_empty() && !locked.is_empty() {
            self.edit.delete_locked = Some((page, locked));
            self.ui_changed();
            return;
        }
        // (A note just placed is not read yet: its id is enough.)
        let ids = if ids.is_empty() { self.edit.selection_ids() } else { ids };
        let mut join = false;
        for id in ids {
            match self.edit.run(Op::Delete { page, id }, join) {
                Ok(_) => join = true,
                Err(e) => log::warn!("delete: {e}"),
            }
        }
        self.edit.deselect();
        self.edit_apply();
        // A selection of locked and other annotations: the others went;
        // the locked ones are asked about.
        if !locked.is_empty() {
            self.edit.delete_locked = Some((page, locked));
            self.ui_changed();
        }
    }

    /// Delete locked annotations of `page` after "Delete anyway?" (one undo step).
    pub(super) fn annot_delete_locked(&mut self, page: usize, ids: Vec<Id>) {
        if !self.annot_ready() {
            return;
        }
        let mut join = false;
        for id in ids {
            match self.edit.run(Op::DeleteLocked { page, id }, join) {
                Ok(_) => join = true,
                Err(e) => log::warn!("delete: {e}"),
            }
        }
        self.edit.deselect();
        self.edit_apply();
    }

    /// Copy the selection to the annotation clipboard.
    fn annot_copy(&mut self) -> bool {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return false };
        let Some(s) = self.edit.session.as_ref() else { return false };
        let mut items = Vec::new();
        for a in &self.edit.sel_annots {
            match s.copy_annotation(page, a.id) {
                Ok(blob) => items.push(ClipItem { blob: Arc::new(blob), page, centre: a.geometry_bounds().center() }),
                Err(e) => log::warn!("copy: {e}"),
            }
        }
        if items.is_empty() {
            return false;
        }
        *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = items;
        true
    }

    /// Paste the annotation clipboard: centred at `at` on `page`, else a
    /// little off where it was copied (on the page in view).
    fn annot_paste(&mut self, at: Option<(usize, Point)>) {
        let items = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if items.is_empty() || !self.annot_ready() {
            return;
        }
        let n = self.vp.page_count();
        // At the pointer, else on the page it was copied from (when this
        // document has it), else on the page in view.
        let page = at.map(|a| a.0).or(items.first().map(|i| i.page).filter(|&p| p < n)).or(self.vp.current_page()).unwrap_or(0);
        if page >= n {
            return;
        }
        let centre = items.iter().fold(Vec2::ZERO, |s, i| s + i.centre.to_vec2()) / items.len() as f64;
        let offset = match at {
            Some((_, p)) => p - centre.to_point(),
            None => Vec2::new(12.0, 12.0),
        };
        let mut ids = Vec::new();
        for it in items {
            let op = AnnotOp::Paste { page, blob: it.blob.clone(), at: Some(it.centre + offset) };
            match self.annot_run(op, !ids.is_empty()) {
                Ok(Some(id)) => ids.push(id),
                Ok(None) => {}
                Err(e) => {
                    self.annot_failed(e);
                    break;
                }
            }
        }
        if !ids.is_empty() {
            self.edit_apply();
            self.annot_select(page, ids, false);
        }
    }

    fn annot_duplicate(&mut self) {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return };
        if !self.annot_ready() {
            return;
        }
        let mut ids = Vec::new();
        for id in self.edit.selection_ids() {
            match self.annot_run(AnnotOp::Duplicate { page, id, offset: Vec2::new(12.0, 12.0) }, !ids.is_empty()) {
                Ok(Some(n)) => ids.push(n),
                Ok(None) => {}
                Err(e) => log::warn!("duplicate: {e}"),
            }
        }
        if !ids.is_empty() {
            self.edit_apply();
            self.annot_select(page, ids, false);
        }
    }

    /// Edit every selected annotation (one undo step); `join_first`: the
    /// first edit joins the last step (changes of a property in a row).
    fn annot_edit_selection(&mut self, f: impl Fn(&Annotation) -> Vec<AnnotEdit>, join_first: bool) -> bool {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return false };
        if !self.annot_ready() {
            return false;
        }
        let annots = self.edit.sel_annots.clone();
        let mut join = join_first;
        let mut any = false;
        for a in &annots {
            let edits = f(a);
            if edits.is_empty() {
                continue;
            }
            match self.annot_run(AnnotOp::Edit { page, id: a.id, edits }, join) {
                Ok(_) => {
                    join = true;
                    any = true;
                }
                Err(e) => log::warn!("annotate: {e}"),
            }
        }
        if any {
            self.edit_apply();
            self.annot_refresh();
        }
        any
    }

    fn annot_reorder(&mut self, order: Order) {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return };
        if !self.annot_ready() {
            return;
        }
        let mut join = false;
        for a in self.edit.sel_annots.clone() {
            if a.is_locked() {
                continue;
            }
            if self.annot_run(AnnotOp::Reorder { page, id: a.id, order }, join).is_ok() {
                join = true;
            }
        }
        if join {
            self.edit_apply();
            self.annot_refresh();
        }
    }

    /// Nudge the selection by `d` window pixels' direction, `step` points.
    fn annot_nudge(&mut self, dx: f64, dy: f64, step: f64) {
        let Some(page) = self.edit.selected.as_ref().map(|s| s.page) else { return };
        // The arrow's direction on screen, in page space (the view may be turned).
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let c = Point::new(ox + self.viewport_size.0 as f64 * 0.5, oy + self.viewport_size.1 as f64 * 0.5);
        let px = self.vp.zoom() * step;
        let (Some(a), Some(b)) = (self.annot_point_on(c, page), self.annot_point_on(c + Vec2::new(dx * px, dy * px), page)) else { return };
        let v = b - a;
        // Arrow presses in a row are one undo step.
        let now = now_secs(self.epoch);
        let ids = self.edit.selection_ids();
        let join = self.edit.last_prop.as_ref().is_some_and(|(f, i, t)| *f == 100 && *i == ids && now - t < 1.0);
        if self.annot_edit_selection(|a| if a.is_locked() { Vec::new() } else { vec![a.moved(v)] }, join) {
            self.edit.last_prop = Some((100, ids, now));
        }
    }

    // ----------------------------------------------------------- text tools

    /// A text tool applied to the selected text: one annotation per page
    /// of the selection (a caret or a replacement after its end).
    pub(super) fn annot_mark_selection(&mut self, tool: Tool, pages: Vec<(usize, Vec<Rect>)>) {
        if !self.annot_ready() {
            return;
        }
        let props = self.edit.props_of(tool);
        let mut join = false;
        let last = pages.last().cloned();
        match tool {
            Tool::Caret | Tool::Replace => {
                let Some((page, rects)) = last else { return };
                let Some(line) = tools::last_line(&rects) else { return };
                let (at, size) = tools::caret_after(line);
                let caret = tools::caret_spec(at, size, &props, "");
                // A replacement over several pages strikes out the others.
                if tool == Tool::Replace {
                    for (p, r) in pages.iter().take(pages.len() - 1) {
                        if self.edit.run(Op::Markup { page: *p, kind: pdfrust_annot::Markup::StrikeOut, rects: r.clone(), color: props.color, opacity: 1.0 }, join).is_ok() {
                            join = true;
                        }
                    }
                }
                let op = if tool == Tool::Replace { AnnotOp::Replace { page, strike: rects, caret } } else { AnnotOp::Caret { page, spec: caret } };
                match self.annot_run(op, join) {
                    Ok(Some(id)) => {
                        self.edit_apply();
                        self.annot_open_comment(page, id);
                    }
                    Ok(None) => self.edit_apply(),
                    Err(e) => self.annot_failed(e),
                }
            }
            _ => {
                for (page, rects) in pages {
                    let r = match tool {
                        // With its opacity in one change.
                        Tool::Squiggly => {
                            let op = Op::Squiggly { page, rects, color: props.color, opacity: tools::creation_opacity(&props), author: annot_props::author() };
                            self.edit.run(op, join)
                        }
                        Tool::Redact => match tools::redact_op(page, &rects, &props) {
                            Some(op) => self.annot_run(op, join),
                            None => continue,
                        },
                        _ => continue,
                    };
                    match r {
                        Ok(Some(id)) => {
                            join = true;
                            let after = tools::after_create(tool, &props);
                            if !after.is_empty() {
                                let _ = self.annot_run(AnnotOp::Edit { page, id, edits: after }, true);
                            }
                        }
                        Ok(None) => join = true,
                        Err(e) => log::warn!("markup: {e}"),
                    }
                }
                self.edit_apply();
            }
        }
    }

    /// Every search result marked for redaction (one undo step).
    fn annot_redact_search(&mut self) {
        let hits: Vec<(usize, Vec<Rect>)> = match &self.search {
            Some(s) => {
                let mut by: std::collections::BTreeMap<usize, Vec<Rect>> = Default::default();
                for h in s.hits() {
                    by.entry(h.page as usize)
                        .or_default()
                        .extend(h.rects.iter().map(|r| Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)));
                }
                by.into_iter().collect()
            }
            None => Vec::new(),
        };
        if hits.is_empty() {
            return;
        }
        self.annot_mark_selection(Tool::Redact, hits);
    }

    // ---------------------------------------------------------------- keys

    /// Keys of the annotation tools. `None`: not theirs.
    pub(super) fn annot_key(&mut self, ev: &winit::event::KeyEvent, egui_consumed: bool) -> Option<bool> {
        use winit::keyboard::{Key, NamedKey, PhysicalKey};
        let mods = super::super::input::Mods::from_state(self.modifiers);
        let named = match &ev.logical_key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        let code = match ev.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        let letter = |l: char| super::super::input::is_letter(&ev.logical_key, code, l);
        if self.edit.text.is_some() || self.edit.link_dialog.is_some() || self.edit.pad.is_some() {
            // Their own widgets take the keys.
            return None;
        }
        if named == Some(NamedKey::Escape) {
            if self.edit.context.take().is_some() || self.edit.gesture.take().is_some() {
                self.ui_changed();
                self.request_redraw();
                return Some(true);
            }
            if !self.edit.sel_annots.is_empty() && !self.edit.selected.as_ref().is_some_and(|s| s.note) {
                self.edit.deselect();
                self.ui_changed();
                return Some(true);
            }
            return None;
        }
        if matches!(self.edit.gesture, Some(Gesture::Poly { .. })) {
            match named {
                Some(NamedKey::Enter) => return Some(self.annot_finish_poly_now()),
                Some(NamedKey::Backspace) => {
                    if let Some(Gesture::Poly { points, .. }) = &mut self.edit.gesture {
                        points.pop();
                        if points.is_empty() {
                            self.edit.gesture = None;
                        }
                    }
                    self.request_redraw();
                    return Some(true);
                }
                _ => {}
            }
        }
        if egui_consumed || self.edit.selected.as_ref().is_some_and(|s| s.note) || self.edit.field.is_some() {
            return None;
        }
        let selection = !self.edit.sel_annots.is_empty();
        if mods.ctrl && !ev.repeat && letter('v') && !CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            let at = self.cursor.filter(|&c| self.point_in_viewport(c)).and_then(|c| self.page_point(c)).map(|(pg, p)| (pg as usize, p));
            self.annot_paste(at);
            return Some(true);
        }
        if !selection {
            return None;
        }
        if mods.ctrl && !ev.repeat {
            if letter('c') {
                return Some(self.annot_copy());
            }
            if letter('x') {
                if self.annot_copy() {
                    self.annot_delete_selection();
                }
                return Some(true);
            }
            if letter('d') {
                self.annot_duplicate();
                return Some(true);
            }
        }
        let step = tools::nudge_step(mods.shift);
        let dir = match named {
            Some(NamedKey::ArrowLeft) => Some((-1.0, 0.0)),
            Some(NamedKey::ArrowRight) => Some((1.0, 0.0)),
            Some(NamedKey::ArrowUp) => Some((0.0, -1.0)),
            Some(NamedKey::ArrowDown) => Some((0.0, 1.0)),
            _ => None,
        };
        if let (Some((dx, dy)), false) = (dir, mods.ctrl || mods.alt) {
            self.annot_nudge(dx, dy, step);
            return Some(true);
        }
        None
    }

    // ------------------------------------------------------- context menu

    /// A right press at window position `c`: the page's menu. Returns
    /// whether it opened.
    pub(super) fn annot_context_press(&mut self, c: Point) -> bool {
        if self.edit.doc.is_none() || self.edit.prompt || self.edit.saving || self.edit.message.is_some() {
            return false;
        }
        let Some((page, p)) = self.page_point(c) else { return false };
        let page = page as usize;
        self.edit_finish_typing();
        if self.edit.text.is_some() {
            self.annot_commit_text();
        }
        self.edit.gesture = None;
        let can_annotate = self.edit.annotate_denied().is_none() && self.edit.unavailable.is_none();
        // On the selected text?
        let on_selection = self.textsel.as_mut().is_some_and(|t| {
            t.has_selection() && t.rects(page as u32).iter().any(|r| p.x >= r[0] as f64 - 2.0 && p.x <= r[2] as f64 + 2.0 && p.y >= r[1] as f64 - 2.0 && p.y <= r[3] as f64 + 2.0)
        });
        let target = if on_selection {
            Target::Text
        } else {
            let has_annots = self.edit.session.is_some()
                || self.edit.doc.as_ref().is_some_and(|d| d.pdf().pages().get(page).is_some_and(|pg| pg.raw().contains_key(b"Annots")));
            let tol = self.annot_tol(PICK_PX);
            let hit = if has_annots { self.edit.session().and_then(|s| s.hit_annotation(page, p, tol, false)) } else { None };
            if let Some((a, _)) = hit {
                if !self.edit.selection_ids().contains(&a.id) {
                    self.annot_select(page, vec![a.id], false);
                }
                Target::Annot { page, id: a.id, locked: a.is_locked(), markup: a.subtype.is_markup() }
            } else if let Some(link) = self.nav.link_at(page as u32, p) {
                Target::Link { uri: match link.target { pdfrust_scene::Target::Uri(u) => Some(u), _ => None } }
            } else {
                Target::Page
            }
        };
        let ppp = self.egui_ctx.pixels_per_point() as f64;
        self.edit.context = Some(Menu {
            pos: egui::pos2((c.x / ppp) as f32, (c.y / ppp) as f32),
            target,
            page,
            at: p,
            can_paste: !CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            can_annotate,
            hand: self.viewer.hand,
            can_ocr: crate::ocr_ui::offered(),
            fresh: 1,
        });
        self.ui_changed();
        true
    }

    fn annot_context_cmd(&mut self, cmd: Cmd) {
        let Some(m) = self.edit.context.take() else { return };
        match cmd {
            Cmd::CopyText => self.copy_selection(),
            Cmd::Mark(t) => {
                // (`edit_markup_selection` takes every text tool.)
                self.edit_markup_selection(t);
            }
            Cmd::NoteOnSelection => {
                let at = self.textsel.as_mut().and_then(|t| {
                    let (_, to) = t.ordered()?;
                    let rects: Vec<Rect> = t.rects(to.0).iter().map(|r| Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)).collect();
                    let line = tools::last_line(&rects)?;
                    Some((to.0 as usize, Point::new(line.x1 + 2.0, line.y0 - 4.0)))
                });
                if let Some((page, p)) = at {
                    if let Some(t) = &mut self.textsel {
                        t.clear();
                    }
                    self.annot_note_at(page, p);
                }
            }
            Cmd::Properties => {
                self.edit.strip = true;
            }
            Cmd::Reply => {
                if let Target::Annot { id, .. } = m.target {
                    self.edit.comments_reply = Some(id);
                    self.edit.comments = None;
                    self.ui.set_side_tab(crate::nav::SideTab::Comments);
                    if !self.ui.sidebar_open() {
                        self.ui.toggle_sidebar();
                    }
                }
            }
            Cmd::State(s) => {
                if let Target::Annot { page, id, .. } = m.target {
                    self.annot_comment_cmd(CommentCmd::State { page, id, state: s });
                }
            }
            Cmd::Copy => {
                self.annot_copy();
            }
            Cmd::Cut => {
                if self.annot_copy() {
                    self.annot_delete_selection();
                }
            }
            Cmd::Duplicate => self.annot_duplicate(),
            Cmd::Front => self.annot_reorder(Order::Front),
            Cmd::Back => self.annot_reorder(Order::Back),
            Cmd::Lock(on) => {
                self.annot_edit_selection(|_| vec![AnnotEdit::Flag { flag: annot_flags::LOCKED as u32, on }], false);
            }
            Cmd::Delete => self.annot_delete_selection(),
            Cmd::OpenLink => {
                let ppp = self.egui_ctx.pixels_per_point() as f64;
                let c = Point::new(m.pos.x as f64 * ppp, m.pos.y as f64 * ppp);
                let before = self.cursor;
                self.cursor = Some(c);
                if self.link_press() {
                    self.link_release();
                }
                self.cursor = before;
            }
            Cmd::CopyLink => {
                if let Target::Link { uri: Some(u) } = m.target {
                    match std::env::var_os("PDFRUST_CLIPBOARD_FILE").filter(|v| !v.is_empty()) {
                        Some(path) => {
                            let _ = std::fs::write(path, &u);
                        }
                        None => {
                            if let Some(g) = &mut self.gfx {
                                g.egui_state.set_clipboard_text(u);
                            }
                        }
                    }
                }
            }
            Cmd::Paste => self.annot_paste(Some((m.page, m.at))),
            Cmd::NoteHere => self.annot_note_at(m.page, m.at),
            Cmd::SelectTool => self.set_hand(false),
            Cmd::HandTool => self.set_hand(true),
            Cmd::RotateView => self.rotate_view(true),
            Cmd::Print => self.request_print(),
            Cmd::RecognizePage => self.ocr_action(crate::ocr_ui::Action::Recognize(crate::ocr_job::Scope::Pages(vec![m.page]))),
            Cmd::CopyReadingOrder => {
                self.extras.copy_reading_order(m.page);
                self.extras.touch();
            }
        }
        self.ui_changed();
    }

    // ------------------------------------------------------------ comments

    fn annot_comment_cmd(&mut self, c: CommentCmd) {
        match c {
            CommentCmd::Jump { page, id } => {
                let rect = self.edit.session.as_ref().and_then(|s| s.annotation(page, id)).map(|a| a.rect);
                let doc_rect = rect.and_then(|r| {
                    let layout = self.vp.layout()?;
                    if page >= layout.page_count() {
                        return None;
                    }
                    let pr = layout.page_rect(page);
                    let t = super::super::turned_rect(&[r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], pr, self.rotation);
                    Some(Rect::new(t[0] as f64, t[1] as f64, t[2] as f64, t[3] as f64) + pr.origin().to_vec2())
                });
                if let Some(d) = doc_rect {
                    self.vp.reveal(d, now_secs(self.epoch));
                    self.annot_select(page, vec![id], false);
                } else if page < self.vp.page_count() {
                    self.vp.go_to_page(page);
                }
            }
            CommentCmd::Reply { page, id, text } => {
                if self.annot_ready() {
                    match self.annot_run(AnnotOp::Reply { page, parent: id, text }, false) {
                        Ok(_) => self.edit_apply(),
                        Err(e) => self.annot_failed(e),
                    }
                }
            }
            CommentCmd::State { page, id, state } => {
                if self.annot_ready() {
                    match self.annot_run(AnnotOp::State { page, parent: id, model: StateModel::Review, state: state.to_owned() }, false) {
                        Ok(_) => self.edit_apply(),
                        Err(e) => self.annot_failed(e),
                    }
                }
            }
            CommentCmd::SetText { page, id, text, reply } => {
                if self.annot_ready() {
                    let r = if reply { self.edit.run(Op::NoteText { id, text }, false) } else { self.annot_run(AnnotOp::Comment { page, id, text }, false) };
                    match r {
                        Ok(_) => self.edit_apply(),
                        Err(e) => self.annot_failed(e),
                    }
                }
            }
            CommentCmd::Delete { page, id } => {
                if self.annot_ready() {
                    // A locked one: "Delete anyway?", as for the selection
                    // (the plain delete would refuse it with "nothing selected").
                    let locked = self.edit.session.as_ref().and_then(|s| s.annotation(page, id)).is_some_and(|a| a.is_locked());
                    if locked {
                        self.edit.delete_locked = Some((page, vec![id]));
                    } else {
                        if self.edit.selection_ids().contains(&id) {
                            self.edit.deselect();
                        }
                        match self.edit.run(Op::Delete { page, id }, false) {
                            Ok(_) => self.edit_apply(),
                            Err(e) => self.annot_failed(e),
                        }
                    }
                }
            }
            CommentCmd::ReplyShown => {
                self.edit.comments_reply = None;
                self.edit.comments = None;
            }
        }
        self.ui_changed();
    }

    // ----------------------------------------------------------- the bar

    /// A change of the property bar.
    fn annot_props_change(&mut self, c: PropChange) {
        if !self.edit.sel_annots.is_empty() {
            let now = now_secs(self.epoch);
            let ids = self.edit.selection_ids();
            let field = c.field();
            let join = self.edit.last_prop.as_ref().is_some_and(|(f, i, t)| *f == field && *i == ids && now - t < 2.0);
            if self.annot_edit_selection(|a| annot_props::edits_for_change(a, &c), join) {
                self.edit.last_prop = Some((field, ids, now));
            }
            return;
        }
        let t = self.edit.tool;
        if t == Tool::None {
            return;
        }
        let mut p = self.edit.props_of(t);
        c.apply(&mut p);
        self.edit.props.insert(t, p);
        // The palette colour of the old tools follows.
        if let PropChange::Color(col) = c {
            if let Some(i) = pdfrust_annot::COLORS.iter().position(|x| *x == col) {
                self.edit.color = i;
            }
        }
    }

    // ------------------------------------------------------------ dialogs

    fn annot_pick_file(&mut self, what: Pick) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let proxy = self.proxy.clone();
        let (title, filter, exts): (&str, &str, &[&str]) = match what {
            Pick::StampImage => (AT::PickImageTitle.get(), AT::ImageFiles.get(), &["png", "jpg", "jpeg"]),
            Pick::SignatureImage => (AT::PickSignatureTitle.get(), AT::ImageFiles.get(), &["png", "jpg", "jpeg"]),
            Pick::StampPdf => (AT::PickPdfTitle.get(), text::T::PdfDocuments.get(), &["pdf"]),
        };
        let mut d = rfd::FileDialog::new().set_title(title).add_filter(filter, exts);
        if let Some(g) = &self.gfx {
            d = d.set_parent(&*g.window);
        }
        let r = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
            let path = d.pick_file();
            let _ = proxy.send_event(AppEvent::Edit(Box::new(EditEvent::Picked { what, path })));
        });
        if r.is_err() {
            self.dialog_open = false;
        }
    }

    pub(super) fn annot_picked(&mut self, what: Pick, path: Option<PathBuf>) {
        self.dialog_open = false;
        let Some(path) = path else { return };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.edit.message = Some((AT::FileUnreadable.get().into(), e.to_string()));
                self.ui_changed();
                return;
            }
        };
        match what {
            Pick::StampImage => match SignatureBlob::image(bytes) {
                Ok(SignatureBlob::Image(b)) => {
                    self.edit.stamp = StampChoice::Image(b);
                    self.edit_action(EditAction::Tool(Tool::Stamp));
                }
                Ok(_) => {}
                Err(e) => self.edit.message = Some((AT::ImageUnreadable.get().into(), e)),
            },
            Pick::StampPdf => {
                if bytes.starts_with(b"%PDF") || bytes.windows(5).take(1024).any(|w| w == b"%PDF-") {
                    self.edit.stamp = StampChoice::Pdf(Arc::new(bytes));
                    self.edit_action(EditAction::Tool(Tool::Stamp));
                } else {
                    self.edit.message = Some((AT::FileUnreadable.get().into(), AT::NotAPdf.get().into()));
                }
            }
            Pick::SignatureImage => match SignatureBlob::image(bytes) {
                Ok(s) => self.annot_add_signature(s),
                Err(e) => self.edit.message = Some((AT::ImageUnreadable.get().into(), e)),
            },
        }
        self.ui_changed();
    }

    fn annot_add_signature(&mut self, s: SignatureBlob) {
        let list = self.edit.signature_list();
        list.push(s);
        let i = list.len() - 1;
        let copy = list.clone();
        crate::stamps::store(&copy);
        self.edit.signature = Some(i);
        self.edit.pad = None;
        self.edit_action(EditAction::Tool(Tool::Signature));
    }

    /// Commands of the annotation tools (`EditAction`s added for them).
    /// Returns `false` for actions that are not theirs.
    pub(super) fn annot_action(&mut self, a: &EditAction) -> bool {
        match a {
            EditAction::Props(c) => self.annot_props_change(c.clone()),
            EditAction::MakeDefault => {
                if let Some(a) = self.edit.sel_annots.first() {
                    if let Some(t) = annot_props::tool_of_annotation(a) {
                        let p = Props::from_annotation(a);
                        annot_props::save_default(t, &p);
                        self.edit.props.insert(t, p);
                    }
                } else if self.edit.tool != Tool::None {
                    let t = self.edit.tool;
                    annot_props::save_default(t, &self.edit.props_of(t));
                }
            }
            EditAction::ResetDefault => {
                let t = self.edit.tool;
                annot_props::forget_default(t);
                self.edit.props.remove(&t);
            }
            EditAction::Scale(r, u) => annot_props::set_scale(*r, u),
            EditAction::RedactSearch => self.annot_redact_search(),
            EditAction::LinkAnswer(target) => {
                let d = self.edit.link_dialog.take();
                if let (Some(d), Some(target)) = (d, target.clone()) {
                    let style = tools::link_style(&self.edit.props_of(Tool::Link));
                    if let Some(id) = self.annot_create(Tool::Link, d.page, AnnotOp::Link { page: d.page, rect: d.rect, target, style }) {
                        self.edit.tool = Tool::None;
                        self.annot_select(d.page, vec![id], false);
                    }
                }
            }
            EditAction::Stamp(c) => {
                self.edit.stamp = c.clone();
                self.edit_action(EditAction::Tool(Tool::Stamp));
            }
            EditAction::StampImage => self.annot_pick_file(Pick::StampImage),
            EditAction::StampPdf => self.annot_pick_file(Pick::StampPdf),
            EditAction::SignatureImage => self.annot_pick_file(Pick::SignatureImage),
            EditAction::SignaturePad => self.edit.pad = Some(Default::default()),
            EditAction::SignaturePadClose => self.edit.pad = None,
            EditAction::SignatureSave(strokes) => {
                let pts = crate::stamps::pad_points(strokes);
                match SignatureBlob::from_strokes(&pts, 2.2) {
                    Some(s) => self.annot_add_signature(s),
                    None => self.edit.pad = None,
                }
            }
            EditAction::SignaturePick(i) => {
                if *i < self.edit.signature_list().len() {
                    self.edit.signature = Some(*i);
                    self.edit_action(EditAction::Tool(Tool::Signature));
                }
            }
            EditAction::SignatureForget(i) => {
                let list = self.edit.signature_list();
                if *i < list.len() {
                    list.remove(*i);
                    let copy = list.clone();
                    crate::stamps::store(&copy);
                    self.edit.signature = match self.edit.signature {
                        Some(s) if s == *i => None,
                        Some(s) if s > *i => Some(s - 1),
                        s => s,
                    };
                }
            }
            EditAction::TextCommit => self.annot_commit_text(),
            EditAction::TextCancel => self.edit.text = None,
            EditAction::Context(c) => self.annot_context_cmd(c.clone()),
            EditAction::CloseContext => self.edit.context = None,
            EditAction::Comment(c) => self.annot_comment_cmd(c.clone()),
            EditAction::Author(name) => {
                annot_props::set_author(name);
                let author = annot_props::author();
                if let Some(s) = &mut self.edit.session {
                    s.set_author(&author);
                }
                self.edit.comments = None;
            }
            _ => return false,
        }
        self.ui_changed();
        true
    }

    // --------------------------------------------------------------- paint

    /// Quads over the pages: the selection (outlines, handles), what is
    /// being drawn, moved, resized or turned.
    pub(super) fn annot_quads(&self, out: &mut Vec<Quad>) {
        let e = &self.edit;
        if e.sel_annots.is_empty() && e.gesture.is_none() {
            return;
        }
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let clip = |r: [f64; 4]| -> Option<[f32; 4]> {
            let r = [r[0].max(ox), r[1].max(oy), r[2].min(ox + w), r[3].min(oy + h)];
            (r[2] - r[0] >= 0.5 && r[3] - r[1] >= 0.5).then(|| r.map(|v| v as f32))
        };
        let lw = self.vp.logical(1.25);
        // A polyline: straight runs along the axes as one thin quad each,
        // other segments as dots (at most `budget` per segment).
        let path = |out: &mut Vec<Quad>, page: usize, pts: &[Point], color: [f32; 4], d: f64| {
            let px: Vec<[f64; 2]> = pts.iter().filter_map(|p| self.annot_px(page, *p)).collect();
            let h = d * 0.5;
            if px.len() == 1 {
                if let Some(q) = clip([px[0][0] - h, px[0][1] - h, px[0][0] + h, px[0][1] + h]) {
                    out.push(Quad { rect: q, color, radius: h as f32 });
                }
            }
            for w in px.windows(2) {
                let (a, b) = (w[0], w[1]);
                if (a[0] - b[0]).abs() < 0.5 || (a[1] - b[1]).abs() < 0.5 {
                    if let Some(q) = clip([a[0].min(b[0]) - h, a[1].min(b[1]) - h, a[0].max(b[0]) + h, a[1].max(b[1]) + h]) {
                        out.push(Quad { rect: q, color, radius: 0.0 });
                    }
                    continue;
                }
                for [x, y] in ink_dots(&[a, b], d, 1500) {
                    if let Some(q) = clip([x - h, y - h, x + h, y + h]) {
                        out.push(Quad { rect: q, color, radius: h as f32 });
                    }
                }
            }
        };
        let frame = |out: &mut Vec<Quad>, page: usize, r: Rect, color: [f32; 4]| {
            let Some(r) = self.edit_rect_px(page, r) else { return };
            for side in [[r[0], r[1], r[2], r[1] + lw], [r[0], r[3] - lw, r[2], r[3]], [r[0], r[1], r[0] + lw, r[3]], [r[2] - lw, r[1], r[2], r[3]]] {
                if let Some(q) = clip(side) {
                    out.push(Quad { rect: q, color, radius: 0.0 });
                }
            }
        };
        // The gesture that moves or changes the selection: its preview
        // instead of the selection's outline.
        let manip = matches!(e.gesture, Some(Gesture::Move { .. } | Gesture::Handle { .. } | Gesture::Rotate { .. }));
        for (i, a) in e.sel_annots.iter().enumerate() {
            let preview = match &e.gesture {
                Some(g) if manip => tools::gesture_edit(a, g).filter(|_| match g {
                    Gesture::Handle { id, .. } | Gesture::Rotate { id, .. } => *id == a.id,
                    _ => !a.is_locked(),
                }),
                _ => None,
            };
            let paths = if a.flags & annot_flags::NO_ZOOM as u32 != 0 {
                let mut vr = self.annot_visual_rect(a);
                if let Some(Gesture::Move { from, to, .. }) = &e.gesture {
                    if !a.is_locked() {
                        let d = *to - *from;
                        vr = vr + d;
                    }
                }
                let pad = self.annot_tol(2.0);
                vec![tools::rect_path(vr.inflate(pad, pad))]
            } else {
                match &preview {
                    Some(ed) => tools::outline_after(a, ed),
                    None => tools::outline(a),
                }
            };
            for p in &paths {
                path(out, a.page, p, OUTLINE, lw);
            }
            if a.is_locked() {
                // A locked one: its bounds, no handles.
                frame(out, a.page, a.geometry_bounds().inflate(2.0, 2.0), BOX_EDGE);
            }
            if i == 0 && e.sel_annots.len() == 1 && preview.is_none() {
                let s = self.vp.logical(4.0);
                for (_, p) in tools::visible_handles(a) {
                    if let Some([x, y]) = self.annot_px(a.page, p) {
                        if let Some(q) = clip([x - s - lw, y - s - lw, x + s + lw, y + s + lw]) {
                            out.push(Quad { rect: q, color: OUTLINE, radius: 1.5 });
                        }
                        if let Some(q) = clip([x - s + lw * 0.5, y - s + lw * 0.5, x + s - lw * 0.5, y + s - lw * 0.5]) {
                            out.push(Quad { rect: q, color: WHITE, radius: 1.0 });
                        }
                    }
                }
                if let Some(r) = tools::rotate_handle(a, self.annot_tol(ROTATE_PX)) {
                    if let (Some([x, y]), Some(top)) = (self.annot_px(a.page, r), a.handles().iter().find(|(h, _)| *h == pdfrust_annot::Handle::Top).map(|x| x.1)) {
                        path(out, a.page, &[top, r], OUTLINE, lw);
                        let s = self.vp.logical(5.0);
                        if let Some(q) = clip([x - s, y - s, x + s, y + s]) {
                            out.push(Quad { rect: q, color: OUTLINE, radius: s as f32 });
                        }
                        let s2 = s - lw * 1.2;
                        if let Some(q) = clip([x - s2, y - s2, x + s2, y + s2]) {
                            out.push(Quad { rect: q, color: WHITE, radius: s2 as f32 });
                        }
                    }
                }
            }
        }
        // Drawing.
        if let Some(g) = &e.gesture {
            if !manip {
                let page = g.page();
                let tool = match g {
                    Gesture::Draw { tool, .. } | Gesture::Poly { tool, .. } => *tool,
                    _ => Tool::None,
                };
                let props = e.props_of(tool);
                let c = props.color;
                let color = [c[0] * props.opacity, c[1] * props.opacity, c[2] * props.opacity, props.opacity.max(0.35)];
                let d = (props.width.max(0.75) * self.vp.zoom()).clamp(lw, self.vp.logical(24.0));
                let pv = tools::preview(g, &props, self.annot_tol(CLICK_PX));
                for p in &pv.paths {
                    path(out, page, p, color, d);
                }
                for r in &pv.boxes {
                    frame(out, page, *r, BOX_EDGE);
                }
                if let Gesture::Poly { points, .. } = g {
                    let s = self.vp.logical(3.0);
                    for p in points {
                        if let Some([x, y]) = self.annot_px(page, *p) {
                            if let Some(q) = clip([x - s, y - s, x + s, y + s]) {
                                out.push(Quad { rect: q, color: OUTLINE, radius: s as f32 });
                            }
                        }
                    }
                }
            }
        }
    }

    /// The cursor over the page for the annotation tools (`None`: not
    /// theirs to say).
    pub(super) fn annot_cursor(&mut self, page: usize, p: Point) -> Option<u8> {
        let tool = self.edit.tool;
        let on_text = || self.textsel.as_ref().is_some_and(|t| t.is_text_at(page as u32, p));
        match tools::input_of(tool) {
            Input::Select => {}
            Input::Selection => return None,
            Input::SelectionOrClick | Input::SelectionOrDrag => return Some(if on_text() { 0 } else { 2 }),
            Input::Click if tool == Tool::Typewriter => return Some(8),
            _ => return Some(2),
        }
        if let Some(a) = self.edit.sel_annots.first().filter(|a| a.page == page && self.edit.also.is_empty()) {
            if let Some(g) = tools::grab_at(a, p, self.annot_tol(HANDLE_PX), self.annot_tol(ROTATE_PX)) {
                return Some(match g {
                    Grab::Handle(h) => tools::handle_cursor(h, self.rotation.swaps()),
                    Grab::Rotate => 9,
                });
            }
        }
        if !self.edit.strip && self.edit.sel_annots.is_empty() {
            return None;
        }
        let has_annots = self.edit.session.is_some()
            || self.edit.doc.as_ref().is_some_and(|d| d.pdf().pages().get(page).is_some_and(|pg| pg.raw().contains_key(b"Annots")));
        if !has_annots {
            return None;
        }
        let tol = self.annot_tol(PICK_PX);
        let hit = self.annot_hit_at(page, p, tol, false)?;
        let selected = self.edit.selection_ids().contains(&hit.0.id);
        Some(if selected && !hit.0.is_locked() { 3 } else { 1 })
    }

}
