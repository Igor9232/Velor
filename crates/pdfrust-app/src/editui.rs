//! The egui side of editing: the annotation toolbar, the note popup, the
//! field being filled in, "Save changes?" and error messages, and the
//! entries of the toolbar and the main menu. Every user-visible string of
//! these is a literal in this file (or in `edit::text`).

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Id, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, TextEdit, Vec2,
};

use crate::edit::{text, EditAction, Editor, PromptAnswer, Tool, UiState};
use crate::edit::text::T;
use crate::l10n::Text;
use crate::theme::{
    ACCENT, ACCENT_SOFT, CHROME_EDGE, DANGER, HOVER, POPUP_EDGE, PRESSED, RADIUS, SURFACE_BG, TEXT, TEXT_DIM, TEXT_DISABLED, TEXT_STRONG,
};
use crate::ui::UiAction;

/// Where the editor's things are on screen (egui points), worked out by the
/// application from the view.
#[derive(Debug, Clone)]
pub struct Geometry {
    /// The page area.
    pub viewport: Rect,
    /// The selected annotation (visual on-screen bounds, including live drag offset).
    pub selected: Option<Rect>,
    /// Live lifted sticky note icon while dragging (`rect` in egui points + RGB colour).
    pub dragging_note: Option<(Rect, [f32; 3])>,
    /// The field being filled in.
    pub field: Option<Rect>,
    /// Font size for the field, points.
    pub field_font: f32,
    /// File name of the document (for "Save changes to …?").
    pub name: String,
    /// Cursor the pointer should have over the page: 0 normal, 1 a hand
    /// (over a field or an annotation), 2 a cross (placing with a tool),
    /// 3 move, 4 ↘↖, 5 ↗↙, 6 ↔, 7 ↕ (handles), 8 text, 9 turn.
    pub cursor: u8,
    /// The free text being written.
    pub text: Option<Rect>,
    /// Its font size, points.
    pub text_font: f32,
    /// Search results (the redaction tool marks them).
    #[allow(dead_code)]
    pub search_hits: usize,
    /// The form designer: the widgets in view.
    pub design: Vec<crate::forms_ui::DesignBox>,
}

/// Names of the colour presets (tooltips).
const COLOR_NAMES: [T; 5] = [T::Yellow, T::Green, T::Blue, T::Pink, T::Red];

fn color32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

#[derive(Clone, Copy)]
enum Glyph {
    Annotate,
    Tool(Tool),
    Delete,
}

/// Draw `g` into `rect` (a 16 x 16 grid) in `color`; `accent` is the
/// current annotation colour (shown by the highlighter).
fn paint_glyph(p: &egui::Painter, rect: Rect, g: Glyph, color: Color32, accent: Color32) {
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - Vec2::splat(8.0 * s);
    let at = |x: f32, y: f32| Pos2::new(o.x + x * s, o.y + y * s);
    let stroke = Stroke::new(1.4 * s.max(0.75), color);
    let line = |pts: &[(f32, f32)]| p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    let letter = |l: &str| p.text(at(8.0, 7.0), Align2::CENTER_CENTER, l, FontId::proportional(12.0 * s), color);
    let _ = letter;
    match g {
        Glyph::Annotate => {
            // A pen.
            line(&[(3.0, 13.0), (4.0, 10.0), (11.5, 2.5), (13.5, 4.5), (6.0, 12.0), (3.0, 13.0)]);
            line(&[(10.0, 4.0), (12.0, 6.0)]);
        }
        // The tools' icons (`annot_icons.rs`).
        Glyph::Tool(t) => crate::annot_icons::paint_tool(p, rect, t, color, accent),
        Glyph::Delete => {
            line(&[(2.5, 4.0), (13.5, 4.0)]);
            line(&[(6.0, 4.0), (6.5, 2.0), (9.5, 2.0), (10.0, 4.0)]);
            line(&[(4.0, 4.0), (5.0, 14.0), (11.0, 14.0), (12.0, 4.0)]);
        }
    }
}

/// A flat icon button in the style of the ribbon, with smooth hover/toggle animation.
fn glyph_button(ui: &mut egui::Ui, g: Glyph, size: Vec2, selected: bool, tip: &str, accent: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let hover = crate::motion::hover_t(ui, resp.id.with("gh"), hot);
    let sel_t = crate::motion::toggle_t(ui, resp.id.with("gs"), selected && enabled);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hc = crate::theme::is_high_contrast();
        let bg = if !enabled {
            Color32::TRANSPARENT
        } else if resp.is_pointer_button_down_on() {
            *PRESSED
        } else if sel_t > 0.01 {
            crate::motion::mix(HOVER.gamma_multiply(hover), *ACCENT_SOFT, sel_t)
        } else {
            HOVER.gamma_multiply(hover)
        };
        let stroke = if hc && selected {
            Stroke::new(1.0, *ACCENT)
        } else if hc && hot {
            Stroke::new(1.0, *crate::theme::HOVER_EDGE)
        } else {
            Stroke::NONE
        };
        if bg.a() > 0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(RADIUS), bg, stroke, StrokeKind::Inside);
        }
        let color = if !enabled {
            *TEXT_DISABLED
        } else {
            crate::motion::mix(crate::motion::mix(*TEXT, *TEXT_STRONG, hover), *ACCENT, sel_t)
        };
        paint_glyph(p, Rect::from_center_size(rect.center(), Vec2::splat(16.0)), g, color, accent);
    }
    // Named by its tooltip for screen readers; a tool that is on is pressed.
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, tip));
    resp.on_hover_text(tip)
}

/// A thin gap between groups of the annotation ribbon.
fn bar_gap(ui: &mut egui::Ui) {
    crate::motion::v_divider(ui, 20.0, 5.0);
}

/// The tooltip of a tool: its name (and its key).
fn tool_tip(t: Tool) -> String {
    let name = crate::annot_text::tool_name(t);
    match t {
        Tool::None => format!("{name}  (V)"),
        _ => name.to_owned(),
    }
}

/// A tool's button: click picks it (or puts it down again).
fn tool_button(ui: &mut egui::Ui, ed: &Editor, t: Tool, size: Vec2, act: &mut dyn FnMut(EditAction)) {
    let on = ed.tool == t;
    let accent = color32(ed.props_of(if t == Tool::None { Tool::Highlight } else { t }).color);
    if glyph_button(ui, Glyph::Tool(t), size, on, &tool_tip(t), accent).clicked() {
        act(EditAction::Tool(if on { Tool::None } else { t }));
    }
}

/// The small arrow beside a button that opens its flyout.
fn chevron(ui: &mut egui::Ui, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(14.0, 28.0), Sense::click());
    let hover = crate::motion::hover_t(ui, resp.id.with("ch"), resp.hovered());
    if hover > 0.01 || resp.is_pointer_button_down_on() {
        let fill = if resp.is_pointer_button_down_on() { *PRESSED } else { HOVER.gamma_multiply(hover) };
        ui.painter().rect_filled(rect, CornerRadius::same(crate::theme::RADIUS_SM), fill);
    }
    crate::annot_icons::paint_chevron(ui.painter(), rect.center(), crate::motion::mix(*TEXT_DIM, *TEXT_STRONG, hover));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    resp.on_hover_text(tip)
}

/// A group of tools: the one used last, the others in a flyout.
fn group_button(ui: &mut egui::Ui, ed: &Editor, g: crate::annot_tools::Group, act: &mut dyn FnMut(EditAction)) {
    let tools = crate::annot_tools::group_tools(g);
    let shown = if tools.contains(&ed.tool) { ed.tool } else { ed.group_last.get(&g).copied().unwrap_or(tools[0]) };
    tool_button(ui, ed, shown, Vec2::new(28.0, 28.0), act);
    let r = chevron(ui, crate::annot_text::T::TipMoreTools.get());
    crate::ui::show_menu(egui::Popup::menu(&r), |ui| {
        ui.set_min_width(214.0);
        for &t in tools {
            let accent = color32(ed.props_of(t).color);
            let resp = crate::annot_props::glyph_row(ui, ed.tool == t, crate::annot_text::tool_name(t), |p, r, c| {
                crate::annot_icons::paint_tool(p, r, t, c, accent)
            });
            if resp.clicked() {
                act(EditAction::Tool(t));
                ui.close();
            }
        }
    });
}

/// The stamp tool, its flyout with the stamps.
fn stamp_button(ui: &mut egui::Ui, ed: &Editor, act: &mut dyn FnMut(EditAction)) {
    tool_button(ui, ed, Tool::Stamp, Vec2::new(28.0, 28.0), act);
    let r = chevron(ui, crate::annot_text::T::TipStamps.get());
    crate::ui::show_menu(egui::Popup::menu(&r), |ui| crate::stamps::stamp_menu(ui, &ed.stamp, act));
}

/// Fill & Sign: the signature tool, its flyout with the saved signatures.
fn signature_button(ui: &mut egui::Ui, ed: &mut Editor, act: &mut dyn FnMut(EditAction)) {
    tool_button(ui, ed, Tool::Signature, Vec2::new(28.0, 28.0), act);
    let r = chevron(ui, crate::annot_text::T::TipSignatures.get());
    let current = ed.signature;
    let list = ed.signature_list().clone();
    crate::ui::show_menu(egui::Popup::menu(&r), |ui| crate::stamps::signature_menu(ui, &list, current, act));
}

/// The toolbar button that shows the annotation toolbar (off, with the
/// reason as its tooltip, when the document does not allow comments).
#[allow(dead_code)]
pub fn toolbar_button(ui: &mut egui::Ui, st: UiState, actions: &mut Vec<UiAction>) {
    let accent = color32(pdfrust_annot::COLORS[st.color.min(4)]);
    let denied = st.annotate_denied.filter(|_| !st.strip);
    ui.add_enabled_ui(st.available && denied.is_none(), |ui| {
        let r = glyph_button(ui, Glyph::Annotate, Vec2::new(32.0, 28.0), st.strip, T::TipAnnotate.get(), accent);
        let r = match denied {
            Some(why) => r.on_disabled_hover_text(why),
            None => r,
        };
        if r.clicked() {
            actions.push(UiAction::Edit(EditAction::ToggleStrip));
        }
    });
}

/// Docked Annotate Ribbon contents: all markup, drawing, text, stamp, signature,
/// redaction, link, measurement tools, quick color swatches, and delete.
pub fn annotate_ribbon(ui: &mut egui::Ui, ed: &mut Editor, actions: &mut Vec<UiAction>) {
    let mut act = |a: EditAction| actions.push(UiAction::Edit(a));
    let current = match ed.sel_annots.first() {
        Some(a) => crate::annot_props::Props::from_annotation(a).color,
        None => ed.props_of(ed.tool).color,
    };
    ui.spacing_mut().item_spacing.x = 2.0;
    let size = Vec2::new(30.0, 28.0);
    tool_button(ui, ed, Tool::None, size, &mut act);
    bar_gap(ui);
    tool_button(ui, ed, Tool::Highlight, size, &mut act);
    group_button(ui, ed, crate::annot_tools::Group::Markup, &mut act);
    tool_button(ui, ed, Tool::Note, size, &mut act);
    group_button(ui, ed, crate::annot_tools::Group::Text, &mut act);
    tool_button(ui, ed, Tool::Ink, size, &mut act);
    group_button(ui, ed, crate::annot_tools::Group::Shapes, &mut act);
    bar_gap(ui);
    stamp_button(ui, ed, &mut act);
    signature_button(ui, ed, &mut act);
    tool_button(ui, ed, Tool::Redact, size, &mut act);
    tool_button(ui, ed, Tool::Link, size, &mut act);
    group_button(ui, ed, crate::annot_tools::Group::Measure, &mut act);
    bar_gap(ui);
    for (i, c) in pdfrust_annot::COLORS.iter().enumerate() {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(24.0, 28.0), Sense::click());
        let selected = current == *c;
        let hover = crate::motion::hover_t(ui, resp.id.with("sw"), resp.hovered());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, COLOR_NAMES[i].get()));
        let centre = rect.center();
        if hover > 0.01 {
            ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), HOVER.gamma_multiply(hover));
        }
        let dot_r = 6.8 + 0.7 * hover;
        ui.painter().circle_filled(centre, dot_r, color32(*c));
        ui.painter().circle_stroke(centre, dot_r, Stroke::new(0.8, Color32::from_black_alpha(70)));
        if selected {
            ui.painter().circle_stroke(centre, 9.8, Stroke::new(1.6, *TEXT_STRONG));
        }
        if resp.on_hover_text(COLOR_NAMES[i].get()).clicked() {
            act(EditAction::Color(i));
        }
    }
    bar_gap(ui);
    let accent = color32(current);
    ui.add_enabled_ui(ed.selected.is_some(), |ui| {
        if glyph_button(ui, Glyph::Delete, size, false, T::TipDelete.get(), accent).clicked() {
            act(EditAction::DeleteSelected);
        }
    });
}

/// Whether the contextual property sub-ribbon should be shown right now.
pub fn has_props_bar(ed: &Editor) -> bool {
    if ed.doc.is_none() {
        return false;
    }
    let has_sel = ed.sel_annots.first().is_some_and(|_| !ed.selected.as_ref().is_some_and(|s| s.note));
    has_sel || ed.tool != Tool::None
}

/// Docked contextual property sub-ribbon (line width, opacity, fill, font,
/// endings, measuring scale, stamp name, author/defaults).
pub fn props_sub_ribbon(ui: &mut egui::Ui, ed: &Editor, search_hits: usize, actions: &mut Vec<UiAction>) {
    let mut act = |a: EditAction| actions.push(UiAction::Edit(a));
    let sel = ed.sel_annots.first().filter(|_| !ed.selected.as_ref().is_some_and(|s| s.note));
    let stamp_label = (ed.tool == Tool::Stamp).then(|| crate::stamps::choice_label(&ed.stamp));
    let inp = match sel {
        Some(a) => {
            let t = crate::annot_props::tool_of_annotation(a);
            Some(crate::annot_props::BarInput {
                caps: crate::annot_props::caps_for_annotation(a),
                props: crate::annot_props::Props::from_annotation(a),
                author_subject: a.subtype.is_markup().then(|| (a.author.clone(), a.subject.clone())),
                tool: t.unwrap_or(Tool::None),
                default_tool: t,
                search_hits: 0,
                stamp_label: None,
            })
        }
        None if ed.tool != Tool::None => Some(crate::annot_props::BarInput {
            caps: crate::annot_props::caps_for_tool(ed.tool),
            props: ed.props_of(ed.tool),
            author_subject: None,
            tool: ed.tool,
            default_tool: Some(ed.tool),
            search_hits,
            stamp_label: stamp_label.as_deref(),
        }),
        None => None,
    };
    if let Some(inp) = inp {
        ui.horizontal(|ui| crate::annot_props::bar(ui, &inp, &mut act));
    }
}

/// Undo and Redo in the main menu.
pub fn undo_items(ui: &mut egui::Ui, st: UiState, has_doc: bool, actions: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc && st.can_undo, |ui| {
        if item(ui, T::MenuUndo.get(), "Ctrl+Z", false) {
            actions.push(UiAction::Edit(EditAction::Undo));
        }
    });
    ui.add_enabled_ui(has_doc && st.can_redo, |ui| {
        if item(ui, T::MenuRedo.get(), "Ctrl+Y", false) {
            actions.push(UiAction::Edit(EditAction::Redo));
        }
    });
}

fn item(ui: &mut egui::Ui, label: &str, shortcut: &str, checked: bool) -> bool {
    crate::ui::menu_item(ui, label, shortcut, checked)
}

/// The toolbar's save button: saves the changes, or a copy when there are
/// none.
pub fn save_button(ui: &mut egui::Ui, st: UiState, has_doc: bool, actions: &mut Vec<UiAction>, button: impl FnOnce(&mut egui::Ui, &str) -> egui::Response) {
    ui.add_enabled_ui(has_doc && !st.saving, |ui| {
        let tip = if st.dirty { crate::l10n::common::T::TipSave.get() } else { crate::l10n::common::T::TipSaveCopy.get() };
        if button(ui, tip).clicked() {
            actions.push(UiAction::Edit(if st.dirty { EditAction::Save } else { EditAction::SaveAs }));
        }
    });
}

/// Entries of the main menu: saving.
pub fn menu_items(ui: &mut egui::Ui, st: UiState, has_doc: bool, actions: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc && st.dirty && !st.saving, |ui| {
        if item(ui, T::MenuSave.get(), "Ctrl+S", false) {
            actions.push(UiAction::Edit(EditAction::Save));
        }
    });
    ui.add_enabled_ui(has_doc && !st.saving, |ui| {
        let label = if st.dirty { T::MenuSaveAs.get() } else { T::MenuSaveCopy.get() };
        if item(ui, label, "Ctrl+Shift+S", false) {
            actions.push(UiAction::Edit(EditAction::SaveAs));
        }
    });
}

/// Sections of the main menu's "Annotate" submenu: every tool of
/// `annot_tools::TOOLS`, each once (a section of one tool is a plain entry,
/// the others a submenu).
pub const MENU_SECTIONS: [(MenuSection, &[Tool]); 7] = [
    (
        MenuSection::Markup,
        &[Tool::Highlight, Tool::Underline, Tool::StrikeOut, Tool::Squiggly, Tool::Caret, Tool::Replace, Tool::Note],
    ),
    (
        MenuSection::Drawing,
        &[Tool::Ink, Tool::Line, Tool::Arrow, Tool::Rect, Tool::Ellipse, Tool::Polygon, Tool::Polyline, Tool::Cloud],
    ),
    (MenuSection::Text, &[Tool::TextBox, Tool::Typewriter, Tool::Callout]),
    (MenuSection::Stamps, &[Tool::Stamp, Tool::Signature]),
    (MenuSection::Measure, &[Tool::Distance, Tool::Perimeter, Tool::Area]),
    (MenuSection::Redact, &[Tool::Redact]),
    (MenuSection::Link, &[Tool::Link]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuSection {
    Markup,
    Drawing,
    Text,
    Stamps,
    Measure,
    Redact,
    Link,
}

impl MenuSection {
    fn label(self) -> &'static str {
        use crate::annot_text::T as A;
        match self {
            MenuSection::Markup => A::SecMarkup.get(),
            MenuSection::Drawing => A::SecDrawing.get(),
            MenuSection::Text => A::SecText.get(),
            MenuSection::Stamps => A::SecStamps.get(),
            MenuSection::Measure => A::SecMeasure.get(),
            MenuSection::Redact => crate::annot_text::tool_name(Tool::Redact),
            MenuSection::Link => crate::annot_text::tool_name(Tool::Link),
        }
    }
}

/// The key that picks a tool, if it has one (shown beside it in the menu).
pub fn tool_shortcut(t: Tool) -> &'static str {
    match t {
        Tool::None => "V",
        _ => "",
    }
}

/// One tool of the "Annotate" submenu: picks it, or puts it down again.
fn tool_item(ui: &mut egui::Ui, st: &UiState, tool: Tool, actions: &mut Vec<UiAction>) {
    if item(ui, crate::annot_text::tool_name(tool), tool_shortcut(tool), st.tool == tool) {
        actions.push(UiAction::Edit(EditAction::Tool(if st.tool == tool { Tool::None } else { tool })));
    }
}

/// The main menu's "Annotate" submenu.
pub fn annotate_menu(ui: &mut egui::Ui, st: UiState, has_doc: bool, actions: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc && st.available && st.annotate_denied.is_none(), |ui| {
        let r = crate::ui::submenu(ui, T::MenuAnnotate.get(), |ui| {
            ui.set_min_width(220.0);
            for (section, tools) in MENU_SECTIONS {
                match tools {
                    [only] => tool_item(ui, &st, *only, actions),
                    _ => {
                        crate::ui::submenu(ui, section.label(), |ui| {
                            ui.set_min_width(210.0);
                            for &t in tools {
                                tool_item(ui, &st, t, actions);
                            }
                        });
                    }
                }
            }
            ui.separator();
            ui.add_enabled_ui(st.selected, |ui| {
                if item(ui, T::MenuDelete.get(), "Delete", false) {
                    actions.push(UiAction::Edit(EditAction::DeleteSelected));
                }
            });
            if item(ui, T::MenuToolbar.get(), "", st.strip) {
                actions.push(UiAction::Edit(EditAction::ToggleStrip));
            }
        });
        if let Some(why) = st.annotate_denied {
            r.response.on_disabled_hover_text(why);
        }
    });
}

pub(crate) fn popup_frame(ctx: &egui::Context) -> Frame {
    crate::toolkit::floating_frame(ctx).inner_margin(Margin::symmetric(10, 8))
}

/// Show the editor's overlays (note popup, inline free-text editor, page context
/// menu, form field overlays, prompts & dialogs). The annotation toolbar and
/// property bar now live cleanly docked in the top ribbon (`annotate_ribbon` /
/// `props_sub_ribbon`), so they never cover page content.
pub fn show(ctx: &egui::Context, ed: &mut Editor, g: &Geometry, actions: &mut Vec<UiAction>) -> Vec<Rect> {
    let mut covers = Vec::new();
    let mut act = |a: EditAction| actions.push(UiAction::Edit(a));

    // Live lifted sticky note preview while dragging across the page (zero teleport on release).
    if let Some((nr, col)) = g.dragging_note {
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("pdfrust-note-drag-icon")));
        let fill = color32(col);
        let x0 = nr.left();
        let y0 = nr.top();
        let sx = nr.width() / 20.0;
        let sy = nr.height() / 20.0;
        let pt = |x: f32, y: f32| Pos2::new(x0 + x * sx, y0 + (20.0 - y) * sy);
        let body = Rect::from_min_max(pt(1.5, 18.5), pt(18.5, 6.0));
        let sh = body.translate(Vec2::new(0.0, 2.5)).expand(1.0);
        p.rect_filled(sh, CornerRadius::same(3), Color32::from_black_alpha(65));
        p.rect_filled(body, CornerRadius::ZERO, fill);
        p.add(egui::Shape::convex_polygon(vec![pt(9.0, 6.0), pt(4.5, 1.5), pt(4.5, 6.0)], fill, Stroke::NONE));
        let outline = vec![
            pt(1.5, 18.5),
            pt(18.5, 18.5),
            pt(18.5, 6.0),
            pt(9.0, 6.0),
            pt(4.5, 1.5),
            pt(4.5, 6.0),
            pt(1.5, 6.0),
            pt(1.5, 18.5),
        ];
        let w_line = (1.0 * sx.min(sy)).max(0.85);
        p.line(outline, Stroke::new(w_line, Color32::from_gray(64)));
        let ink = Stroke::new((1.15 * sx.min(sy)).max(0.95), Color32::from_gray(50));
        p.line_segment([pt(4.5, 14.5), pt(15.5, 14.5)], ink);
        p.line_segment([pt(4.5, 11.5), pt(15.5, 11.5)], ink);
        p.line_segment([pt(4.5, 8.8), pt(11.5, 8.8)], ink);
    }

    // The note popup (modern card with draggable header bar, smooth follow, generous padding, styled footer).
    if let (Some(sel), Some(at)) = (ed.selected.as_mut(), g.selected) {
        if sel.note {
            let w = 286.0;
            let mut base = egui::pos2(at.right() + 10.0, at.top());
            if base.x + w > g.viewport.right() - 10.0 {
                base.x = (at.left() - 10.0 - w).max(g.viewport.left() + 10.0);
            }
            base.y = base.y.clamp(g.viewport.top() + 10.0, (g.viewport.bottom() - 200.0).max(g.viewport.top() + 10.0));

            let off_key = Id::unique(("pdfrust-note-popup-offset", sel.page, sel.id));
            let mut manual_off = if g.dragging_note.is_some() {
                ctx.data_mut(|d| d.remove::<Vec2>(off_key));
                Vec2::ZERO
            } else {
                ctx.data(|d| d.get_temp::<Vec2>(off_key)).unwrap_or(Vec2::ZERO)
            };
            let min_x = g.viewport.left() + 8.0;
            let max_x = (g.viewport.right() - w - 8.0).max(min_x);
            let min_y = g.viewport.top() + 8.0;
            let max_y = (g.viewport.bottom() - 180.0).max(min_y);
            let target = Pos2::new((base.x + manual_off.x).clamp(min_x, max_x), (base.y + manual_off.y).clamp(min_y, max_y));

            let px_id = Id::unique(("pdfrust-note-pos-x", sel.page, sel.id));
            let py_id = Id::unique(("pdfrust-note-pos-y", sel.page, sel.id));
            let popup_dragging = ctx.data(|d| d.get_temp::<bool>(Id::unique("pdfrust-note-header-drag"))).unwrap_or(false);
            let pos = if g.dragging_note.is_some() || popup_dragging {
                // 1:1 instant cursor tracking while dragging (zero lag, zero teleport).
                ctx.animate_value_with_time(px_id, target.x, 0.0);
                ctx.animate_value_with_time(py_id, target.y, 0.0);
                target
            } else {
                // Smoothly glide when the popup repositions (e.g. viewport resize or nudge).
                let ax = ctx.animate_value_with_time(px_id, target.x, if crate::motion::enabled() { 0.12 } else { 0.0 });
                let ay = ctx.animate_value_with_time(py_id, target.y, if crate::motion::enabled() { 0.12 } else { 0.0 });
                // Snap cleanly on first appearance of a newly opened note.
                let seen_id = Id::unique(("pdfrust-note-seen", sel.page, sel.id));
                let pass = ctx.cumulative_pass_nr();
                let seen = ctx.data_mut(|d| {
                    let prev = d.get_temp::<u64>(seen_id);
                    d.insert_temp(seen_id, pass);
                    prev.is_some_and(|p| p.saturating_add(1) >= pass)
                });
                if seen {
                    Pos2::new(ax, ay)
                } else {
                    ctx.animate_value_with_time(px_id, target.x, 0.0);
                    ctx.animate_value_with_time(py_id, target.y, 0.0);
                    target
                }
            };

            let id = Id::unique("pdfrust-note-text");
            let r = egui::Area::new(Id::unique("pdfrust-note-popup")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
                let fade = crate::motion::fade_in(ui, Id::unique("pdfrust-note-fade"));
                let drag_alpha = if g.dragging_note.is_some() { 0.90 } else { 1.0 };
                let alpha = fade * drag_alpha;
                if alpha < 1.0 {
                    ui.multiply_opacity(alpha);
                }
                crate::toolkit::floating_frame(ctx).inner_margin(Margin::same(14)).show(ui, |ui| {
                    let inner_w = w - 28.0;
                    ui.set_width(inner_w);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    // Draggable header row: author + close icon.
                    let header_r = ui
                        .horizontal(|ui| {
                            let drag_w = (inner_w - 28.0).max(40.0);
                            let (hr, hresp) = ui.allocate_exact_size(Vec2::new(drag_w, 22.0), Sense::drag());
                            ui.painter().text(
                                Pos2::new(hr.left(), hr.center().y),
                                Align2::LEFT_CENTER,
                                sel.author.as_str(),
                                crate::theme::semibold(12.5),
                                *TEXT_STRONG,
                            );
                            if hresp.dragged() {
                                manual_off += hresp.drag_delta();
                                manual_off.x = (base.x + manual_off.x).clamp(min_x, max_x) - base.x;
                                manual_off.y = (base.y + manual_off.y).clamp(min_y, max_y) - base.y;
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(off_key, manual_off);
                                    d.insert_temp(Id::unique("pdfrust-note-header-drag"), true);
                                });
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                            } else {
                                if popup_dragging {
                                    ui.ctx().data_mut(|d| d.insert_temp(Id::unique("pdfrust-note-header-drag"), false));
                                }
                                if hresp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                                }
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if crate::motion::icon_btn(ui, crate::icons::Icon::Close, Vec2::splat(22.0), false, T::NoteDone.get()).clicked() {
                                    act(EditAction::CloseNote);
                                }
                            });
                        })
                        .response;
                    let _ = header_r;
                    let sep = ui.allocate_exact_size(Vec2::new(inner_w, 1.0), Sense::hover()).0;
                    ui.painter().rect_filled(sep, CornerRadius::ZERO, *CHROME_EDGE);

                    if sel.focus > 0 {
                        ui.ctx().memory_mut(|m| m.request_focus(id));
                    }
                    let r = ui.add(
                        TextEdit::multiline(&mut sel.text)
                            .id(id)
                            .desired_rows(4)
                            .desired_width(inner_w)
                            .margin(Margin::symmetric(8, 6))
                            .hint_text(T::NoteHint.get()),
                    );
                    if sel.focus > 0 {
                        if r.has_focus() {
                            sel.focus = 0;
                        } else {
                            sel.focus -= 1;
                            ui.ctx().request_repaint();
                        }
                    }
                    ui.horizontal(|ui| {
                        if !sel.comment
                            && ui
                                .add(
                                    Button::new(RichText::new(T::NoteDelete.get()).color(DANGER))
                                        .fill(*SURFACE_BG)
                                        .stroke(Stroke::new(1.0, *POPUP_EDGE))
                                        .corner_radius(CornerRadius::same(RADIUS))
                                        .min_size(Vec2::new(68.0, 30.0)),
                                )
                                .clicked()
                        {
                            act(EditAction::DeleteSelected);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::toolkit::primary(ui, T::NoteDone.get()).clicked() {
                                act(EditAction::CloseNote);
                            }
                        });
                    });
                });
            });
            covers.push(r.response.rect);
        }
    }

    // The free text being written, over its place on the page (clipped to
    // the page area, like the field below).
    if let (Some(t), Some(rect)) = (ed.text.as_mut(), g.text) {
        let id = Id::unique("pdfrust-free-text-edit");
        let clip = g.viewport;
        let r = egui::Area::new(Id::unique("pdfrust-free-text")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            ui.set_clip_rect(clip);
            // (Over an existing text the overlay hides what it replaces.)
            let fill = t.tool != Tool::Typewriter || t.id.is_some();
            let frame = Frame::new()
                .fill(if fill { Color32::from_white_alpha(235) } else { Color32::from_white_alpha(120) })
                .stroke(Stroke::new(1.5, ACCENT))
                .inner_margin(Margin::symmetric(3, 2));
            frame.show(ui, |ui| {
                let size = rect.size() - Vec2::new(6.0, 4.0);
                ui.set_min_size(size.max(Vec2::new(40.0, 16.0)));
                let font = match t.style.family {
                    pdfrust_annot::FontFamily::Courier => FontId::monospace(g.text_font.max(6.0)),
                    _ => FontId::proportional(g.text_font.max(6.0)),
                };
                let align = match t.style.align {
                    pdfrust_annot::Align::Center => egui::Align::Center,
                    pdfrust_annot::Align::Right => egui::Align::Max,
                    pdfrust_annot::Align::Left => egui::Align::Min,
                };
                if t.focus > 0 {
                    ui.ctx().memory_mut(|m| m.request_focus(id));
                }
                let te = TextEdit::multiline(&mut t.text)
                    .id(id)
                    .font(font)
                    .text_color(color32(t.style.color))
                    .frame(Frame::NONE)
                    .desired_width(size.x.max(40.0))
                    .desired_rows(1)
                    .align(Align2([align, egui::Align::Min]))
                    .hint_text(crate::annot_text::T::TextHint.get());
                let r = ui.add(te);
                let (esc, commit) = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter) && i.modifiers.command));
                if t.focus > 0 {
                    if r.has_focus() {
                        t.focus = 0;
                    } else {
                        t.focus -= 1;
                        ui.ctx().request_repaint();
                    }
                } else if esc {
                    act(EditAction::TextCancel);
                } else if commit || r.lost_focus() {
                    act(EditAction::TextCommit);
                }
            });
        });
        let c = r.response.rect.intersect(clip);
        if c.is_positive() {
            covers.push(c);
        }
    }

    // The page's right-click menu.
    if let Some(m) = ed.context.as_mut() {
        covers.push(crate::context_menu::show(ctx, m, popup_frame(ctx), g.viewport, &mut act));
    }

    // The field being filled in, over its place on the page: clipped to the
    // page area (scrolled partly out of view it does not cover the toolbar;
    // scrolled out entirely it keeps the keyboard focus, unseen).
    let clip = g.viewport;
    let mut cover = |r: Rect| {
        let r = r.intersect(clip);
        if r.is_positive() {
            covers.push(r);
        }
    };
    if let (Some(f), Some(rect)) = (ed.field.as_mut(), g.field) {
        let id = Id::unique(("pdfrust-field-edit", f.field, f.widget));
        match f.kind {
            pdfrust_annot::FieldKind::Combo | pdfrust_annot::FieldKind::List => {
                let r = egui::Area::new(Id::unique("pdfrust-field-choice"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(rect.left(), rect.bottom() + 2.0))
                    .show(ctx, |ui| {
                        ui.set_clip_rect(clip);
                        popup_frame(ctx).show(ui, |ui| {
                            ui.set_min_width(rect.width().max(120.0));
                            if f.editable {
                                // An editable combo box: a value of one's own (Enter takes it).
                                let tid = Id::unique(("pdfrust-combo-edit", f.field, f.widget));
                                if f.focus > 0 {
                                    ui.ctx().memory_mut(|m| m.request_focus(tid));
                                }
                                let r = ui.add(TextEdit::singleline(&mut f.text).id(tid).hint_text(T::ComboHint.get()).desired_width(rect.width().max(120.0)));
                                if f.focus > 0 {
                                    if r.has_focus() {
                                        f.focus = 0;
                                    } else {
                                        f.focus -= 1;
                                        ui.ctx().request_repaint();
                                    }
                                }
                                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    act(EditAction::FieldChoose(f.text.clone()));
                                }
                                ui.add_space(4.0);
                            }
                            if f.multi {
                                ui.add(egui::Label::new(RichText::new(T::ListHint.get()).size(11.0).color(TEXT_DIM)).wrap());
                                ui.add_space(2.0);
                            }
                            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                for (i, (export, shown)) in f.options.iter().enumerate() {
                                    let on = if f.multi { f.values.contains(export) } else { *export == f.text };
                                    if !ui.add(Button::selectable(on, shown.as_str())).clicked() {
                                        continue;
                                    }
                                    if !f.multi {
                                        act(EditAction::FieldChoose(export.clone()));
                                        continue;
                                    }
                                    // A list box with several choices: Ctrl+click adds or
                                    // removes one, Shift+click a range, a click one alone.
                                    let m = ui.input(|inp| inp.modifiers);
                                    if m.command || m.ctrl {
                                        let mut v = f.values.clone();
                                        match v.iter().position(|x| x == export) {
                                            Some(k) => {
                                                v.remove(k);
                                            }
                                            None => v.push(export.clone()),
                                        }
                                        f.anchor = Some(i);
                                        act(EditAction::FieldChooseMany(v, true));
                                    } else if let (true, Some(a)) = (m.shift, f.anchor) {
                                        let (lo, hi) = (a.min(i), a.max(i));
                                        let v = f.options[lo..=hi.min(f.options.len() - 1)].iter().map(|o| o.0.clone()).collect();
                                        act(EditAction::FieldChooseMany(v, true));
                                    } else {
                                        f.anchor = Some(i);
                                        act(EditAction::FieldChooseMany(vec![export.clone()], false));
                                    }
                                }
                            });
                        });
                    });
                ctx.layer_painter(r.response.layer_id).with_clip_rect(clip).rect_stroke(
                    rect,
                    CornerRadius::ZERO,
                    Stroke::new(1.5, ACCENT),
                    StrokeKind::Outside,
                );
                cover(r.response.rect);
                cover(rect);
            }
            _ => {
                let r = egui::Area::new(Id::unique("pdfrust-field-area")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
                    ui.set_clip_rect(clip);
                    let frame = Frame::new()
                        .fill(Color32::WHITE)
                        .stroke(Stroke::new(1.5, ACCENT))
                        .inner_margin(Margin::symmetric(2, 0));
                    frame.show(ui, |ui| {
                        ui.set_min_size(rect.size() - Vec2::new(4.0, 0.0));
                        ui.set_max_size(rect.size() - Vec2::new(4.0, 0.0));
                        // A comb field (one character per cell): characters of
                        // equal width, at most `max_len` of them.
                        let font = if f.comb { FontId::monospace(g.field_font.max(6.0)) } else { FontId::proportional(g.field_font.max(6.0)) };
                        let mut te = if f.multiline { TextEdit::multiline(&mut f.text) } else { TextEdit::singleline(&mut f.text) };
                        te = te
                            .id(id)
                            .font(font)
                            .text_color(Color32::from_rgb(10, 10, 10))
                            .frame(Frame::NONE)
                            .lock_focus(true)
                            .desired_width(rect.width() - 6.0)
                            .password(f.password);
                        if !f.multiline {
                            let align = if f.comb { Align2::CENTER_CENTER } else { Align2::LEFT_CENTER };
                            te = te.align(align).min_size(Vec2::new(rect.width() - 6.0, rect.height()));
                        }
                        if let Some(n) = f.max_len {
                            te = te.char_limit(n);
                        }
                        if f.focus > 0 {
                            ui.ctx().memory_mut(|m| m.request_focus(id));
                        }
                        let r = ui.add(te);
                        if r.changed() {
                            // A refused value's message goes once it is typed over.
                            f.error = None;
                        }
                        if f.focus > 0 {
                            if r.has_focus() {
                                f.focus = 0;
                            } else {
                                f.focus -= 1;
                                ui.ctx().request_repaint();
                            }
                        } else if r.lost_focus() {
                            // Enter in a one-line field, or a click elsewhere.
                            act(EditAction::FieldCommit(f.field, f.widget));
                        }
                    });
                });
                cover(r.response.rect);
            }
        }
    }

    // "Save changes to …?"
    if ed.prompt {
        let w = crate::toolkit::dialog_width(ctx, 400.0);
        let r = egui::Modal::new(Id::unique("pdfrust-save-prompt")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 6.0;
            let title = T::PromptTitle.fill(&[&g.name]);
            crate::toolkit::heading(ui, &title, T::PromptBody.get());
            let mut answer = None;
            crate::toolkit::button_row(ui, |ui| {
                if crate::toolkit::primary(ui, T::PromptSave.get()).clicked() {
                    answer = Some(PromptAnswer::Save);
                }
                if ui.button(T::PromptDiscard.get()).clicked() {
                    answer = Some(PromptAnswer::Discard);
                }
                if ui.button(T::PromptCancel.get()).clicked() {
                    answer = Some(PromptAnswer::Cancel);
                }
            });
            answer
        });
        let answer = r.inner.or(r.should_close().then_some(PromptAnswer::Cancel));
        if let Some(a) = answer {
            act(EditAction::Prompt(a));
        }
    } else if ed.sign_prompt {
        // "This document is signed": once per document, before its first change.
        let w = crate::toolkit::dialog_width(ctx, 400.0);
        let r = egui::Modal::new(Id::unique("pdfrust-signed-prompt")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 6.0;
            let body = if ed.sigs.and_then(|s| s.doc_mdp) == Some(1) { T::SignedCertifiedBody.get() } else { T::SignedBody.get() };
            crate::toolkit::heading(ui, T::SignedTitle.get(), body);
            let mut answer = None;
            crate::toolkit::button_row(ui, |ui| {
                if crate::toolkit::primary(ui, T::SignedEdit.get()).clicked() {
                    answer = Some(true);
                }
                if ui.button(T::PromptCancel.get()).clicked() {
                    answer = Some(false);
                }
            });
            answer
        });
        if let Some(a) = r.inner.or(r.should_close().then_some(false)) {
            act(EditAction::SignedAnswer(a));
        }
    } else if ed.delete_locked.is_some() {
        // "Delete the locked annotation anyway?": Cancel is the default.
        let w = crate::toolkit::dialog_width(ctx, 400.0);
        let r = egui::Modal::new(Id::unique("pdfrust-locked-delete")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 6.0;
            crate::toolkit::heading(ui, T::LockedDeleteTitle.get(), T::LockedDeleteBody.get());
            let mut answer = None;
            crate::toolkit::button_row(ui, |ui| {
                if crate::toolkit::primary(ui, T::PromptCancel.get()).clicked() {
                    answer = Some(false);
                }
                if ui.button(T::LockedDelete.get()).clicked() {
                    answer = Some(true);
                }
            });
            answer
        });
        if let Some(a) = r.inner.or(r.should_close().then_some(false)) {
            act(EditAction::DeleteLockedAnswer(a));
        }
    } else if let Some((title, body)) = &ed.message {
        let w = crate::toolkit::dialog_width(ctx, 400.0);
        let r = egui::Modal::new(Id::unique("pdfrust-annot-message")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 6.0;
            crate::toolkit::heading(ui, title.as_str(), "");
            let message = text::annot_message(body);
            let r = ui.add(egui::Label::new(RichText::new(message.as_str()).color(TEXT_DIM)).wrap());
            // A failed save, a refused change: read when it appears.
            crate::a11y::notice(&r, &format!("{title}. {message}"));
            crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, T::Ok.get()).clicked())
        });
        if r.inner || r.should_close() {
            act(EditAction::DismissMessage);
        }
    } else if let Some(d) = ed.link_dialog.as_mut() {
        crate::annot_props::link_dialog(ctx, d, dialog_frame(ctx), &mut act);
    } else if let Some(p) = ed.pad.as_mut() {
        crate::stamps::pad(ctx, p, dialog_frame(ctx), &mut act);
    }

    // The forms, redaction and sanitizing (`forms_ui.rs`), and what goes
    // with the field being filled in (a refused value, Browse…).
    if let (Some(f), Some(rect)) = (ed.field.as_ref(), g.field) {
        covers.extend(crate::forms_ui::field_extras(ctx, f, rect, g.viewport, actions));
    }
    covers.extend(crate::forms_ui::show(ctx, ed, g, actions));

    let icon = match g.cursor {
        1 => Some(egui::CursorIcon::PointingHand),
        2 => Some(egui::CursorIcon::Crosshair),
        3 => Some(egui::CursorIcon::Move),
        4 => Some(egui::CursorIcon::ResizeNwSe),
        5 => Some(egui::CursorIcon::ResizeNeSw),
        6 => Some(egui::CursorIcon::ResizeHorizontal),
        7 => Some(egui::CursorIcon::ResizeVertical),
        8 => Some(egui::CursorIcon::Text),
        9 => Some(egui::CursorIcon::Grab),
        _ => None,
    };
    // (Not over the editor's own floating interface.)
    let over_ui = ctx.pointer_hover_pos().is_some_and(|p| covers.iter().any(|r| r.contains(p)));
    if let (Some(icon), false) = (icon, over_ui) {
        ctx.set_cursor_icon(icon);
    }
    covers
}

pub(crate) fn dialog_frame(ctx: &egui::Context) -> Frame {
    crate::toolkit::dialog_frame(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_annotate_menu_lists_every_tool_once() {
        let listed: Vec<Tool> = MENU_SECTIONS.iter().flat_map(|(_, ts)| ts.iter().copied()).collect();
        for t in crate::annot_tools::TOOLS {
            assert_eq!(listed.iter().filter(|&&x| x == t).count(), 1, "{t:?}");
        }
        assert_eq!(listed.len(), crate::annot_tools::TOOLS.len());
        // Every grouped tool of the toolbar sits in one section with its group.
        for (_, group) in crate::annot_tools::GROUPS {
            assert!(MENU_SECTIONS.iter().any(|(_, ts)| group.iter().all(|t| ts.contains(t))));
        }
        for (s, _) in MENU_SECTIONS {
            assert!(!s.label().is_empty());
        }
        assert_eq!(tool_shortcut(Tool::None), "V");
    }
}
