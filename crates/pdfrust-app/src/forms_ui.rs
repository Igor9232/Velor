//! The egui side of the form features: the Form and Redact menus, the
//! notices over the page (scripts not run, required fields, dynamic XFA),
//! the dialogs (import reports, flatten, reset, submit and import actions,
//! XFA before saving), the form designer's strip and properties popover,
//! and the dialogs of redaction and sanitizing (`redact_ui.rs`,
//! `sanitize_ui.rs`).

use egui::{Align2, Button, Color32, CornerRadius, FontId, Id, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};

use crate::edit::{EditAction, Editor, Tool, UiState};
use crate::forms::{DataFormat, DesignTool, FormCmd, FormDialog, PropsEdit, T};
use crate::l10n::Text;
use crate::redact_ui::{RedactCmd, T as RT};
use crate::sanitize_ui::SanitizeCmd;
use crate::theme::{ACCENT, ACCENT_SOFT, DANGER, HOVER, POPUP_EDGE, PRESSED, RADIUS, TEXT, TEXT_DIM, TEXT_DISABLED};
use crate::ui::UiAction;

/// A widget of the form in view, as the designer shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct DesignBox {
    /// egui points.
    pub rect: Rect,
    pub name: String,
    pub selected: bool,
    /// Its place in the tab order being set.
    pub order: Option<usize>,
}

fn item(ui: &mut egui::Ui, label: &str, checked: bool) -> bool {
    crate::ui::menu_item(ui, label, "", checked)
}

/// Body of the Form menu (shared between the Edit Ribbon dropdown and the main menu).
pub fn form_menu_body(ui: &mut egui::Ui, st: UiState, actions: &mut Vec<UiAction>) {
    let mut form = |c: FormCmd| actions.push(UiAction::Edit(EditAction::Form(c)));
    ui.set_min_width(236.0);
    ui.add_enabled_ui(st.has_form, |ui| {
        if item(ui, T::MenuHighlight.get(), st.highlight_fields) {
            form(FormCmd::ToggleHighlight);
        }
        if item(ui, T::MenuRequired.get(), st.highlight_required) {
            form(FormCmd::ToggleRequired);
        }
        ui.separator();
        crate::ui::submenu(ui, T::MenuExport.get(), |ui| {
            for (f, l) in [(DataFormat::Fdf, T::FdfItem), (DataFormat::Xfdf, T::XfdfItem), (DataFormat::Csv, T::CsvItem)] {
                if item(ui, l.get(), false) {
                    form(FormCmd::Export(f));
                }
            }
            crate::ui::submenu(ui, T::CsvSeparator.get(), |ui| {
                ui.set_min_width(240.0);
                for (c, l) in crate::forms::CSV_DELIMITERS.into_iter().zip([T::CsvComma, T::CsvSemicolon, T::CsvTab]) {
                    if item(ui, l.get(), st.csv_delimiter == c) {
                        form(FormCmd::CsvDelimiter(c));
                    }
                }
            });
        });
        if item(ui, T::MenuImport.get(), false) {
            form(FormCmd::Import);
        }
        ui.separator();
        if item(ui, T::MenuCalculate.get(), st.calculate) {
            form(FormCmd::ToggleCalculations);
        }
    });
    ui.separator();
    crate::ui::submenu(ui, T::MenuExportComments.get(), |ui| {
        for (f, l) in [(DataFormat::Fdf, T::FdfItem), (DataFormat::Xfdf, T::XfdfItem)] {
            if item(ui, l.get(), false) {
                form(FormCmd::ExportComments(f));
            }
        }
    });
    ui.add_enabled_ui(st.annotate_denied.is_none(), |ui| {
        if item(ui, T::MenuImportComments.get(), false) {
            form(FormCmd::ImportComments);
        }
    });
    ui.separator();
    if item(ui, T::MenuFlatten.get(), false) {
        form(FormCmd::OpenFlatten);
    }
    ui.add_enabled_ui(st.has_form, |ui| {
        if item(ui, T::MenuReset.get(), false) {
            form(FormCmd::OpenReset);
        }
    });
    ui.separator();
    if item(ui, T::MenuDesign.get(), st.form_design) {
        form(FormCmd::ToggleDesign);
    }
}

/// Body of the Redact menu (shared between the Tools Ribbon dropdown and the main menu).
pub fn redact_menu_body(ui: &mut egui::Ui, st: UiState, actions: &mut Vec<UiAction>) {
    ui.set_min_width(250.0);
    // Shown: the marks are counted (once per change).
    if st.redact_marks.is_none() {
        actions.push(UiAction::Edit(EditAction::Redact(RedactCmd::Count)));
    }
    let marks = st.redact_marks.unwrap_or(0);
    ui.add_enabled_ui(st.annotate_denied.is_none(), |ui| {
        if item(ui, RT::MenuMark.get(), st.tool == Tool::Redact) {
            actions.push(UiAction::Edit(EditAction::Tool(if st.tool == Tool::Redact { Tool::None } else { Tool::Redact })));
        }
        if item(ui, RT::MenuMarkSearch.get(), false) {
            actions.push(UiAction::Edit(EditAction::RedactSearch));
        }
    });
    if marks > 0 {
        ui.label(RichText::new(RT::MenuMarks.fill(&[&marks])).size(crate::theme::CAPTION).color(TEXT_DIM));
    }
    ui.separator();
    ui.add_enabled_ui(marks > 0 && !st.rewriting, |ui| {
        let r = ui.add(Button::new(RichText::new(RT::MenuApply.get()).color(*DANGER)));
        if r.on_hover_text(RT::MarkTip.get()).clicked() {
            actions.push(UiAction::Edit(EditAction::Redact(RedactCmd::Open)));
            ui.close();
        }
        if item(ui, RT::MenuRemoveMarks.get(), false) {
            actions.push(UiAction::Edit(EditAction::Redact(RedactCmd::RemoveMarks)));
        }
    });
}

/// The Form and Redact submenus and "Remove hidden information…" of the
/// main menu.
pub fn menus(ui: &mut egui::Ui, st: UiState, has_doc: bool, actions: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc && st.available, |ui| {
        crate::ui::submenu(ui, T::Menu.get(), |ui| form_menu_body(ui, st, actions));
    });
    ui.add_enabled_ui(has_doc && st.available, |ui| {
        crate::ui::submenu(ui, RT::Menu.get(), |ui| redact_menu_body(ui, st, actions));
    });
    ui.add_enabled_ui(has_doc && st.available && !st.rewriting, |ui| {
        if item(ui, RT::MenuSanitize.get(), false) {
            actions.push(UiAction::Edit(EditAction::Sanitize(SanitizeCmd::Open)));
        }
    });
}

/// A notice over the top of the page area (not blocking).
fn banner(ctx: &egui::Context, id: &str, at: Pos2, text: &str, detail: Option<&[String]>, mut dismiss: impl FnMut()) -> Rect {
    let r = egui::Area::new(Id::unique(id)).order(egui::Order::Foreground).pivot(Align2::CENTER_TOP).fixed_pos(at).show(ctx, |ui| {
        crate::editui::popup_frame(ctx).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            ui.set_max_width(560.0);
            ui.horizontal(|ui| {
                let l = ui.add(egui::Label::new(RichText::new(text).color(TEXT)).wrap());
                crate::a11y::notice(&l, text);
                if ui.button(T::Dismiss.get()).clicked() {
                    dismiss();
                }
            });
            if let Some(d) = detail.filter(|d| !d.is_empty()) {
                ui.collapsing(T::Details.get(), |ui| {
                    for l in d.iter().take(20) {
                        ui.label(RichText::new(l).size(crate::theme::CAPTION).color(TEXT_DIM));
                    }
                });
            }
        });
    });
    r.response.rect
}

/// Everything of the forms, redaction and sanitizing egui shows. Returns
/// the rectangles it covers over the page area.
pub fn show(ctx: &egui::Context, ed: &mut Editor, g: &crate::editui::Geometry, actions: &mut Vec<UiAction>) -> Vec<Rect> {
    let mut covers = Vec::new();
    let top = egui::pos2(g.viewport.center().x, g.viewport.top() + 10.0);
    // The designer's strip, its properties, its overlays.
    if ed.forms.design.is_some() {
        covers.extend(designer(ctx, ed, g, actions));
    }
    let mut y = top.y + if ed.forms.design.is_some() { 52.0 } else { 0.0 };
    if let Some(n) = ed.forms.scripts_notice.clone() {
        let r = banner(ctx, "pdfrust-form-scripts", egui::pos2(top.x, y), T::ScriptsNotice.get(), Some(&n), || {
            actions.push(UiAction::Edit(EditAction::Form(FormCmd::DismissScripts)))
        });
        y = r.bottom() + 6.0;
        covers.push(r);
    }
    if let Some(n) = ed.forms.notice.clone() {
        let r = banner(ctx, "pdfrust-form-notice", egui::pos2(top.x, y), &n, None, || actions.push(UiAction::Edit(EditAction::Form(FormCmd::DismissNotice))));
        covers.push(r);
    }
    // Modal dialogs (one at a time; not over the editor's own).
    let other = ed.prompt || ed.sign_prompt || ed.message.is_some() || ed.delete_locked.is_some() || ed.link_dialog.is_some() || ed.pad.is_some();
    if other {
    } else if let Some(d) = ed.redact.as_mut() {
        crate::redact_ui::show(ctx, d, actions);
    } else if let Some(d) = ed.sanitize.as_mut() {
        let dirty = ed.session.as_ref().is_some_and(|s| s.is_dirty()) || ed.carry.is_some();
        crate::sanitize_ui::show(ctx, d, dirty, actions);
    } else if let Some(d) = ed.forms.dialog.as_mut() {
        dialog(ctx, d, ed.doc.as_ref().map_or(0, |d| pdfrust_core::PageSource::page_count(&**d)), actions);
    }
    covers
}

fn form(actions: &mut Vec<UiAction>, c: FormCmd) {
    actions.push(UiAction::Edit(EditAction::Form(c)));
}

fn buttons(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), f);
}

fn dim(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(TEXT_DIM)).wrap());
}

fn title(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).size(crate::theme::SUBTITLE).color(TEXT)).wrap());
}

fn dialog(ctx: &egui::Context, d: &mut FormDialog, pages: usize, actions: &mut Vec<UiAction>) {
    let mut out: Option<FormCmd> = None;
    let r = crate::redact_ui::modal(ctx, "pdfrust-form-dialog", 420.0, |ui| match d {
        FormDialog::Report { title: t, lines } => {
            title(ui, t);
            crate::redact_ui::report_box(ui, lines);
            buttons(ui, |ui| {
                if ui.button(T::Close.get()).clicked() {
                    out = Some(FormCmd::CloseDialog);
                }
            });
        }
        FormDialog::Flatten(f) => {
            title(ui, T::FlattenTitle.get());
            dim(ui, T::FlattenBody.get());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for (v, l) in [(0u8, T::FlattenFields), (1, T::FlattenAnnots), (2, T::FlattenBoth)] {
                    ui.radio_value(&mut f.what, v, l.get());
                }
            });
            ui.horizontal(|ui| {
                ui.radio_value(&mut f.all_pages, true, T::AllPages.get());
                ui.radio_value(&mut f.all_pages, false, T::PagesRange.get());
                ui.add_enabled(!f.all_pages, egui::TextEdit::singleline(&mut f.range).hint_text("1-3, 5").desired_width(120.0));
            });
            if f.what != 0 {
                ui.checkbox(&mut f.all_types, T::AllTypes.get());
                if !f.all_types {
                    ui.horizontal_wrapped(|ui| {
                        for (name, on) in f.types.iter_mut() {
                            ui.checkbox(on, *name);
                        }
                    });
                }
            }
            if let Some(e) = &f.error {
                ui.label(RichText::new(e).color(*DANGER));
            }
            ui.add_space(6.0);
            buttons(ui, |ui| {
                if crate::redact_ui::primary(ui, T::FlattenButton.get(), true, false) {
                    match f.options(pages) {
                        Ok(_) => out = Some(FormCmd::Flatten),
                        Err(e) => f.error = Some(e),
                    }
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::CloseDialog);
                }
            });
        }
        FormDialog::Reset { .. } => {
            title(ui, T::ResetTitle.get());
            dim(ui, T::ResetBody.get());
            buttons(ui, |ui| {
                if crate::redact_ui::primary(ui, T::ResetButton.get(), true, false) {
                    out = Some(FormCmd::Reset(true));
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::Reset(false));
                }
            });
        }
        FormDialog::Submit(req) => {
            title(ui, T::SubmitTitle.get());
            dim(ui, T::SubmitBody.get());
            egui::Grid::new("pdfrust-submit").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(T::SubmitTo.get());
                // The full address, never a link.
                ui.add(egui::Label::new(RichText::new(if req.url.is_empty() { "—" } else { req.url.as_str() }).monospace().color(TEXT)).wrap());
                ui.end_row();
                ui.label(T::SubmitAs.get());
                ui.label(crate::forms::submit_format(req.format));
                ui.end_row();
            });
            buttons(ui, |ui| {
                if crate::redact_ui::primary(ui, T::SubmitSave.get(), true, false) {
                    out = Some(FormCmd::SubmitSave);
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::CloseDialog);
                }
            });
        }
        FormDialog::ImportData { file } => {
            title(ui, T::ImportDataTitle.get());
            dim(ui, &T::ImportDataBody.fill(&[&if file.is_empty() { "—" } else { file.as_str() }]));
            buttons(ui, |ui| {
                if ui.button(T::ImportDataChoose.get()).clicked() {
                    out = Some(FormCmd::ImportDataChoose);
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::CloseDialog);
                }
            });
        }
        FormDialog::Xfa => {
            title(ui, T::XfaTitle.get());
            dim(ui, T::XfaBody.get());
            buttons(ui, |ui| {
                if crate::redact_ui::primary(ui, T::XfaUpdate.get(), true, false) {
                    out = Some(FormCmd::Xfa(Some(pdfrust_annot::XfaSaveMode::UpdateDatasets)));
                }
                if ui.button(T::XfaRemove.get()).clicked() {
                    out = Some(FormCmd::Xfa(Some(pdfrust_annot::XfaSaveMode::Remove)));
                }
                if ui.button(T::XfaKeep.get()).clicked() {
                    out = Some(FormCmd::Xfa(Some(pdfrust_annot::XfaSaveMode::Keep)));
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::Xfa(None));
                }
            });
        }
        FormDialog::CsvRow { rows, row, .. } => {
            title(ui, T::CsvRowTitle.get());
            ui.horizontal(|ui| {
                dim(ui, &T::CsvRowBody.fill(&[&*rows]));
                let mut shown = *row + 1;
                ui.add(egui::DragValue::new(&mut shown).range(1..=(*rows).max(1)));
                *row = shown.saturating_sub(1);
            });
            buttons(ui, |ui| {
                if crate::redact_ui::primary(ui, T::Import.get(), true, false) {
                    out = Some(FormCmd::CsvRow(*row));
                }
                if ui.button(T::Cancel.get()).clicked() {
                    out = Some(FormCmd::CloseDialog);
                }
            });
        }
    });
    if out.is_none() && r.should_close() {
        out = Some(match d {
            FormDialog::Reset { .. } => FormCmd::Reset(false),
            FormDialog::Xfa => FormCmd::Xfa(None),
            _ => FormCmd::CloseDialog,
        });
    }
    if let Some(c) = out {
        form(actions, c);
    }
}

// ------------------------------------------------------------- designer

/// Draw the designer tool's icon into `rect` (a 16 x 16 grid).
fn paint_design(p: &egui::Painter, rect: Rect, t: DesignTool, color: Color32) {
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - Vec2::splat(8.0 * s);
    let at = |x: f32, y: f32| Pos2::new(o.x + x * s, o.y + y * s);
    let stroke = Stroke::new(1.3 * s.max(0.75), color);
    let line = |pts: &[(f32, f32)]| p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    let rr = |x0: f32, y0: f32, x1: f32, y1: f32| p.rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), 1.5 * s, stroke, StrokeKind::Inside);
    match t {
        DesignTool::Select => {
            line(&[(4.0, 2.5), (4.0, 13.0), (7.0, 10.0), (9.5, 14.5), (11.0, 13.8), (8.6, 9.3), (12.5, 9.3), (4.0, 2.5)]);
        }
        DesignTool::Text => {
            rr(1.5, 4.0, 14.5, 12.0);
            line(&[(4.0, 6.0), (8.0, 6.0)]);
            line(&[(6.0, 6.0), (6.0, 10.0)]);
        }
        DesignTool::Multiline => {
            rr(1.5, 2.5, 14.5, 13.5);
            for y in [5.5, 8.0, 10.5] {
                line(&[(4.0, y), (12.0, y)]);
            }
        }
        DesignTool::CheckBox => {
            rr(2.5, 2.5, 13.5, 13.5);
            line(&[(5.0, 8.0), (7.2, 10.5), (11.0, 5.5)]);
        }
        DesignTool::Radio => {
            p.circle_stroke(at(8.0, 8.0), 5.5 * s, stroke);
            p.circle_filled(at(8.0, 8.0), 2.3 * s, color);
        }
        DesignTool::Combo => {
            rr(1.5, 4.0, 14.5, 12.0);
            line(&[(9.5, 4.0), (9.5, 12.0)]);
            line(&[(10.8, 7.2), (12.0, 8.6), (13.2, 7.2)]);
        }
        DesignTool::List => {
            rr(1.5, 2.5, 14.5, 13.5);
            p.rect_filled(Rect::from_min_max(at(3.0, 6.3), at(13.0, 9.0)), 0.0, color.gamma_multiply(0.35));
            for y in [4.8, 7.6, 10.6] {
                line(&[(4.0, y), (10.0, y)]);
            }
        }
        DesignTool::Button => {
            p.rect_stroke(Rect::from_min_max(at(1.5, 4.5), at(14.5, 11.5)), 3.0 * s, stroke, StrokeKind::Inside);
            line(&[(5.5, 8.0), (10.5, 8.0)]);
        }
        DesignTool::Signature => {
            line(&[(2.0, 12.5), (14.0, 12.5)]);
            line(&[(3.0, 10.5), (5.0, 6.0), (6.5, 10.0), (8.5, 5.5), (10.0, 9.5), (12.5, 7.0)]);
        }
        DesignTool::TabOrder => {
            p.text(at(4.5, 8.0), Align2::CENTER_CENTER, "1", FontId::proportional(8.5 * s), color);
            line(&[(7.5, 8.0), (13.0, 8.0)]);
            line(&[(10.8, 5.8), (13.0, 8.0), (10.8, 10.2)]);
        }
    }
}

fn icon_button(ui: &mut egui::Ui, selected: bool, tip: &str, paint: impl FnOnce(&egui::Painter, Rect, Color32)) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(30.0, 28.0), Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let hover = crate::motion::hover_t(ui, resp.id.with("fdh"), hot);
    let sel_t = crate::motion::toggle_t(ui, resp.id.with("fds"), selected && enabled);
    if ui.is_rect_visible(rect) {
        let bg = if !enabled {
            Color32::TRANSPARENT
        } else if resp.is_pointer_button_down_on() {
            *PRESSED
        } else if sel_t > 0.01 {
            crate::motion::mix(HOVER.gamma_multiply(hover), *ACCENT_SOFT, sel_t)
        } else {
            HOVER.gamma_multiply(hover)
        };
        if bg.a() > 0 {
            ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), bg);
        }
        let color = if !enabled {
            *TEXT_DISABLED
        } else {
            crate::motion::mix(crate::motion::mix(*TEXT, *crate::theme::TEXT_STRONG, hover), *ACCENT, sel_t)
        };
        paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(16.0)), color);
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, tip));
    resp.on_hover_text(tip)
}

fn gap(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(9.0, 22.0), Sense::hover());
    ui.painter().line_segment([r.center_top(), r.center_bottom()], Stroke::new(1.0, POPUP_EDGE));
}

fn designer(ctx: &egui::Context, ed: &mut Editor, g: &crate::editui::Geometry, actions: &mut Vec<UiAction>) -> Vec<Rect> {
    let mut covers = Vec::new();
    let Some(d) = ed.forms.design.as_mut() else { return covers };
    let mut cmd: Vec<FormCmd> = Vec::new();
    // The widgets in view: outlines are quads (`forms_app.rs`); names and
    // tab order numbers here.
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, Id::unique("pdfrust-design-labels"))).with_clip_rect(g.viewport);
    for b in &g.design {
        if let Some(n) = b.order {
            let c = egui::pos2(b.rect.left() + 9.0, b.rect.top() + 9.0);
            painter.circle_filled(c, 8.0, *ACCENT);
            painter.text(c, Align2::CENTER_CENTER, (n + 1).to_string(), FontId::proportional(crate::theme::CAPTION), Color32::WHITE);
        } else if b.rect.height() >= 10.0 && b.rect.width() >= 24.0 {
            let font = FontId::proportional((b.rect.height() * 0.45).clamp(8.0, 11.0));
            let galley = painter.layout(b.name.clone(), font, if b.selected { *ACCENT } else { Color32::from_rgb(40, 70, 140) }, b.rect.width() - 4.0);
            let at = egui::pos2(b.rect.left() + 2.0, b.rect.top() + 1.0);
            painter.rect_filled(Rect::from_min_size(at, galley.size()).expand(1.0), 2.0, Color32::from_white_alpha(200));
            painter.galley(at, galley, Color32::BLACK);
        }
    }
    let r = egui::Area::new(Id::unique("pdfrust-design-bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(g.viewport.left() + 12.0, g.viewport.top() + 10.0))
        .show(ctx, |ui| {
            crate::editui::popup_frame(ctx).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.label(RichText::new(T::DesignBar.get()).color(TEXT_DIM).size(crate::theme::LABEL));
                    gap(ui);
                    for t in DesignTool::ALL {
                        if t == DesignTool::TabOrder {
                            gap(ui);
                        }
                        if icon_button(ui, d.tool == t, t.name(), |p, r, c| paint_design(p, r, t, c)).clicked() {
                            cmd.push(FormCmd::DesignTool(t));
                        }
                    }
                    gap(ui);
                    ui.add_enabled_ui(d.selected.is_some(), |ui| {
                        if icon_button(ui, false, T::DDelete.get(), |p, r, c| {
                            let s = r.width() / 16.0;
                            let at = |x: f32, y: f32| egui::pos2(r.left() + x * s, r.top() + y * s);
                            let st = Stroke::new(1.3, c);
                            p.line(vec![at(2.5, 4.0), at(13.5, 4.0)], st);
                            p.line(vec![at(6.0, 4.0), at(6.5, 2.0), at(9.5, 2.0), at(10.0, 4.0)], st);
                            p.line(vec![at(4.0, 4.0), at(5.0, 14.0), at(11.0, 14.0), at(12.0, 4.0)], st);
                        })
                        .clicked()
                        {
                            cmd.push(FormCmd::DesignDelete);
                        }
                        if icon_button(ui, false, T::DDuplicate.get(), |p, r, c| {
                            let s = r.width() / 16.0;
                            let at = |x: f32, y: f32| egui::pos2(r.left() + x * s, r.top() + y * s);
                            let st = Stroke::new(1.3, c);
                            p.rect_stroke(Rect::from_min_max(at(2.0, 2.0), at(10.5, 10.5)), 1.5, st, StrokeKind::Inside);
                            p.rect_stroke(Rect::from_min_max(at(5.5, 5.5), at(14.0, 14.0)), 1.5, st, StrokeKind::Inside);
                        })
                        .clicked()
                        {
                            cmd.push(FormCmd::DesignDuplicate);
                        }
                    });
                    // Several selected (Shift+click, a rubber band): line them up.
                    if d.several() {
                        gap(ui);
                        let n = d.selection().len();
                        ui.menu_button(T::DAlign.get(), |ui| {
                            ui.set_min_width(200.0);
                            ui.label(RichText::new(T::DSelectedCount.fill(&[&n])).size(crate::theme::CAPTION).color(TEXT_DIM));
                            for (i, a) in crate::forms::Align::ALL.into_iter().enumerate() {
                                if i == 3 || i == 6 {
                                    ui.separator();
                                }
                                if ui.add_enabled(n >= a.needs(), Button::new(a.name())).clicked() {
                                    cmd.push(FormCmd::DesignAlign(a));
                                    ui.close();
                                }
                            }
                        })
                        .response
                        .on_hover_text(T::DAlignMenu.get());
                    }
                    gap(ui);
                    if icon_button(ui, false, T::DClose.get(), |p, r, c| {
                        let st = Stroke::new(1.4, c);
                        p.line_segment([r.left_top() + Vec2::splat(4.0), r.right_bottom() - Vec2::splat(4.0)], st);
                        p.line_segment([r.right_top() + Vec2::new(-4.0, 4.0), r.left_bottom() + Vec2::new(4.0, -4.0)], st);
                    })
                    .clicked()
                    {
                        cmd.push(FormCmd::ToggleDesign);
                    }
                });
                if d.tool == DesignTool::TabOrder {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(T::DTabCount.fill(&[&d.tab.len()])).color(TEXT_DIM));
                        if ui.add_enabled(!d.tab.is_empty(), Button::new(T::DTabDone.get())).clicked() {
                            cmd.push(FormCmd::DesignTabDone);
                        }
                        if ui.add_enabled(!d.tab.is_empty(), Button::new(T::DTabClear.get())).clicked() {
                            cmd.push(FormCmd::DesignTabClear);
                        }
                        if ui.button(T::DByRows.get()).clicked() {
                            cmd.push(FormCmd::DesignOrder { rows: true });
                        }
                        if ui.button(T::DByColumns.get()).clicked() {
                            cmd.push(FormCmd::DesignOrder { rows: false });
                        }
                    });
                }
            });
        });
    let strip = r.response.rect;
    covers.push(strip);
    if let Some(p) = d.props.as_mut() {
        let r = egui::Area::new(Id::unique("pdfrust-design-props"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(strip.left(), strip.bottom() + 6.0))
            .show(ctx, |ui| {
                crate::editui::popup_frame(ctx).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_max_width(300.0);
                    props(ui, p, &mut cmd);
                });
            });
        covers.push(r.response.rect);
    }
    for c in cmd {
        form(actions, c);
    }
    covers
}

fn props(ui: &mut egui::Ui, p: &mut PropsEdit, cmd: &mut Vec<FormCmd>) {
    use pdfrust_annot::FieldKind as K;
    egui::Grid::new("pdfrust-design-props-grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label(T::PName.get());
        ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(180.0));
        ui.end_row();
        ui.label(T::PTooltip.get());
        ui.add(egui::TextEdit::singleline(&mut p.tooltip).desired_width(180.0));
        ui.end_row();
        if matches!(p.kind, K::Text | K::Combo | K::List) {
            ui.label(T::PDefault.get());
            ui.add(egui::TextEdit::singleline(&mut p.default).desired_width(180.0));
            ui.end_row();
            ui.label(T::PFontSize.get());
            ui.add(egui::DragValue::new(&mut p.font_size).range(0.0..=96.0).speed(0.25));
            ui.end_row();
            ui.label(T::PAlign.get());
            ui.horizontal(|ui| {
                for (v, l) in [(0u8, T::PLeft), (1, T::PCentre), (2, T::PRight)] {
                    ui.radio_value(&mut p.align, v, l.get());
                }
            });
            ui.end_row();
        }
        if p.kind == K::PushButton {
            ui.label(T::PCaption.get());
            ui.add(egui::TextEdit::singleline(&mut p.caption).desired_width(180.0));
            ui.end_row();
        }
        ui.label(T::PBorder.get());
        ui.horizontal(|ui| {
            ui.checkbox(&mut p.border, "");
            ui.add_enabled_ui(p.border, |ui| ui.color_edit_button_rgb(&mut p.border_color));
        });
        ui.end_row();
        ui.label(T::PBackground.get());
        ui.horizontal(|ui| {
            ui.checkbox(&mut p.background, "");
            ui.add_enabled_ui(p.background, |ui| ui.color_edit_button_rgb(&mut p.background_color));
        });
        ui.end_row();
    });
    if matches!(p.kind, K::Combo | K::List) {
        ui.label(RichText::new(T::POptions.get()).color(TEXT_DIM).size(crate::theme::LABEL));
        ui.add(egui::TextEdit::multiline(&mut p.options).desired_rows(3).desired_width(280.0));
    }
    ui.horizontal_wrapped(|ui| {
        if p.kind != K::PushButton {
            ui.checkbox(&mut p.required, T::PRequired.get());
        }
        ui.checkbox(&mut p.read_only, T::PReadOnly.get());
        if p.kind == K::Text {
            ui.checkbox(&mut p.multiline, T::PMultiline.get());
            ui.checkbox(&mut p.password, T::PPassword.get());
        }
    });
    if let Some(e) = &p.error {
        ui.label(RichText::new(crate::edit::text::annot_message(e)).color(*DANGER));
    }
    ui.horizontal(|ui| {
        if ui.button(T::PApply.get()).clicked() {
            cmd.push(FormCmd::DesignApply);
        }
    });
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(T::PCopyPages.get());
        ui.add(egui::TextEdit::singleline(&mut p.pages).hint_text("2-5").desired_width(80.0));
        if ui.add_enabled(!p.pages.trim().is_empty(), Button::new(T::PCopy.get())).clicked() {
            cmd.push(FormCmd::DesignCopyToPages);
        }
    });
}

/// The message under a field whose value was refused, and the Browse…
/// button of a file-select field (`editui.rs` shows the field itself).
pub fn field_extras(ctx: &egui::Context, f: &crate::edit::FieldFocus, rect: Rect, clip: Rect, actions: &mut Vec<UiAction>) -> Vec<Rect> {
    let mut covers = Vec::new();
    if f.file_select {
        let r = egui::Area::new(Id::unique("pdfrust-field-browse"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(rect.right() + 4.0, rect.top()))
            .show(ctx, |ui| {
                ui.set_clip_rect(clip);
                if ui.button(T::Browse.get()).on_hover_text(T::BrowseTip.get()).clicked() {
                    form(actions, FormCmd::BrowseFile(f.field));
                }
            });
        covers.push(r.response.rect.intersect(clip));
    }
    if let Some(e) = &f.error {
        let r = egui::Area::new(Id::unique("pdfrust-field-error"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(rect.left(), rect.bottom() + 3.0))
            .show(ctx, |ui| {
                ui.set_clip_rect(clip);
                egui::Frame::new()
                    .fill(Color32::from_rgb(255, 244, 240))
                    .stroke(Stroke::new(1.0, *DANGER))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.set_max_width(rect.width().max(220.0));
                        ui.add(egui::Label::new(RichText::new(crate::edit::text::annot_message(e)).size(crate::theme::LABEL).color(Color32::from_rgb(150, 30, 20))).wrap());
                    });
            });
        covers.push(r.response.rect.intersect(clip));
    }
    covers.retain(|r| r.is_positive());
    covers
}
