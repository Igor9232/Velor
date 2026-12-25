//! The print options dialog with its preview, the cover shown while the
//! system print dialog is open, the close question, and the progress panel
//! (egui).

use std::time::{Duration, Instant};

use egui::{Align2, Button, Color32, Id, Rect, RichText, Sense, Stroke, Vec2};

use super::layout::{AnnotMode, Layout, Order, Output, PageSet, Quality, Sides, NUP_CHOICES};
use super::{text, Printing, Scaling, Status};
use crate::l10n::{Plural, Text};
use crate::theme::{ACCENT, DANGER, POPUP_EDGE, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::toolkit::dialog_frame;

/// A finished or cancelled job's message stays this long.
pub const HIDE_AFTER: Duration = Duration::from_secs(4);

/// Whether the annotation choices are offered (`job::print_document`
/// prints them through `Document::for_print_with`).
const ANNOT_MODES: bool = true;

fn heading(ui: &mut egui::Ui, t: text::T) {
    ui.add_space(4.0);
    ui.add(egui::Label::new(RichText::new(t.get()).color(TEXT_DIM)).selectable(false));
}

impl Printing {
    /// Draw the dialog and the panel. `area`: the page area; `above`: the
    /// search bar, if shown (the panel goes below it). Returns the panel's
    /// rectangle, which belongs to the interface like the search bar.
    pub fn show(&mut self, ctx: &egui::Context, area: Rect, above: Option<Rect>) -> Option<Rect> {
        if self.dialog {
            self.options_dialog(ctx);
        }
        if self.choosing {
            self.choosing_cover(ctx);
        }
        if self.confirm_close {
            self.close_question(ctx);
        }
        self.panel(ctx, area, above)
    }

    fn options_dialog(&mut self, ctx: &egui::Context) {
        let can_print = self.doc.is_some();
        let mut go = false;
        let mut close = false;
        // Preview: ask for the current options, take what arrived.
        if let Some(spec) = self.preview_spec() {
            self.preview.request(&spec, self.gpu.as_ref(), self.last_paper.clone());
        }
        self.preview.poll(ctx);
        if self.preview.working() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let r = egui::Modal::new(Id::unique("pdfrust-print-dialog")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(crate::toolkit::dialog_width(ctx, 664.0));
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add(egui::Label::new(RichText::new(text::T::DialogTitle.get()).font(crate::theme::semibold(crate::theme::TITLE)).color(TEXT_STRONG)).selectable(false));
            crate::a11y::dialog_title(ui, text::T::DialogTitle.get());
            ui.add(egui::Label::new(RichText::new(text::T::Note.get()).size(crate::theme::LABEL).color(TEXT_DIM)).wrap().selectable(false));
            ui.add_space(6.0);
            self.preview_only = crate::toolkit::preview_form(ui, "print", 380.0, 560.0, self.preview_only, |ui, pane| match pane {
                crate::toolkit::PreviewPane::Options => self.option_controls(ui),
                crate::toolkit::PreviewPane::Preview(size) => self.preview_pane(ui, size),
            });
            crate::toolkit::button_row(ui, |ui| {
                if ui.add_enabled_ui(can_print, |ui| crate::toolkit::primary(ui, text::T::Continue.get())).inner.clicked() {
                    go = true;
                }
                if ui.button(text::T::Cancel.get()).clicked() {
                    close = true;
                }
            });
        });
        if go {
            self.dialog = false;
            self.start = true;
            self.preview.stop();
            ctx.request_repaint();
        } else if close || r.should_close() {
            self.dialog = false;
            self.preview.stop();
            ctx.request_repaint();
        }
    }

    fn option_controls(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.options;
        // Pages.
        heading(ui, text::T::Pages);
        if self.view.is_some() {
            ui.checkbox(&mut o.current_view, text::T::CurrentView.get());
        } else {
            o.current_view = false;
        }
        ui.add_enabled_ui(!o.current_view, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut o.page_set, PageSet::All, text::T::SetAll.get());
                ui.radio_value(&mut o.page_set, PageSet::Odd, text::T::SetOdd.get());
                ui.radio_value(&mut o.page_set, PageSet::Even, text::T::SetEven.get());
            });
            ui.checkbox(&mut o.reverse, text::T::Reverse.get());
        });

        // Layout.
        heading(ui, text::T::Layout);
        let kind = match o.layout {
            Layout::Single => 0,
            Layout::NUp { .. } => 1,
            Layout::Booklet { .. } => 2,
            Layout::Poster { .. } => 3,
        };
        let mut k = kind;
        ui.radio_value(&mut k, 0, text::T::LayoutSingle.get());
        ui.radio_value(&mut k, 1, text::T::LayoutNUp.get());
        ui.radio_value(&mut k, 2, text::T::LayoutBooklet.get());
        ui.radio_value(&mut k, 3, text::T::LayoutPoster.get());
        if k != kind {
            o.layout = match k {
                1 => Layout::NUp { per_sheet: 2, order: Order::Horizontal, borders: false },
                2 => Layout::Booklet { sides: Sides::Both },
                3 => Layout::Poster { scale: 200, overlap_mm: 10.0, marks: false },
                _ => Layout::Single,
            };
        }
        ui.indent("pdfrust-print-layout", |ui| match &mut o.layout {
            Layout::Single => {
                let s = &mut o.scaling;
                ui.radio_value(s, Scaling::Fit, text::T::ScaleFit.get());
                ui.radio_value(s, Scaling::Actual, text::T::ScaleActual.get());
                ui.radio_value(s, Scaling::Shrink, text::T::ScaleShrink.get());
                ui.horizontal(|ui| {
                    let custom = matches!(s, Scaling::Custom(_));
                    if ui.radio(custom, text::T::ScaleCustom.get()).clicked() && !custom {
                        *s = Scaling::Custom(100);
                    }
                    if let Scaling::Custom(p) = s {
                        ui.add(egui::DragValue::new(p).range(1..=1000).suffix(format!(" {}", text::T::Percent.get())));
                    }
                });
                ui.checkbox(&mut o.auto_rotate, text::T::AutoRotate.get());
                ui.checkbox(&mut o.centre, text::T::Centre.get());
            }
            Layout::NUp { per_sheet, order, borders } => {
                ui.horizontal(|ui| {
                    ui.label(text::T::PerSheet.get());
                    for n in NUP_CHOICES {
                        ui.selectable_value(per_sheet, n, n.to_string());
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(text::T::Order.get());
                    egui::ComboBox::from_id_salt("pdfrust-print-order")
                        .selected_text(order_name(*order))
                        .show_ui(ui, |ui| {
                            for v in [Order::Horizontal, Order::HorizontalReversed, Order::Vertical, Order::VerticalReversed] {
                                ui.selectable_value(order, v, order_name(v));
                            }
                        });
                });
                ui.checkbox(borders, text::T::Borders.get());
                ui.checkbox(&mut o.auto_rotate, text::T::AutoRotate.get());
            }
            Layout::Booklet { sides } => {
                ui.radio_value(sides, Sides::Both, text::T::SidesBoth.get());
                ui.radio_value(sides, Sides::Front, text::T::SidesFront.get());
                ui.radio_value(sides, Sides::Back, text::T::SidesBack.get());
            }
            Layout::Poster { scale, overlap_mm, .. } => {
                ui.horizontal(|ui| {
                    ui.label(text::T::PosterScale.get());
                    ui.add(egui::DragValue::new(scale).range(10..=2000).suffix(format!(" {}", text::T::Percent.get())));
                });
                ui.horizontal(|ui| {
                    ui.label(text::T::Overlap.get());
                    ui.add(egui::DragValue::new(overlap_mm).range(0.0..=50.0).speed(0.5).suffix(format!(" {}", text::T::Mm.get())));
                });
                ui.checkbox(&mut o.auto_rotate, text::T::AutoRotate.get());
            }
        });

        // Colour and quality.
        heading(ui, text::T::Colour);
        ui.checkbox(&mut o.grayscale, text::T::Grayscale.get());
        ui.checkbox(&mut o.pure_black, text::T::PureBlack.get());
        let mut high = o.quality == Quality::High;
        if ui.checkbox(&mut high, text::T::HighQuality.get()).changed() {
            o.quality = if high { Quality::High } else { Quality::Standard };
        }
        // What is sent: vector drawing where exact, or images.
        heading(ui, text::T::Output);
        ui.radio_value(&mut o.output, Output::Automatic, text::T::OutputAutomatic.get());
        ui.radio_value(&mut o.output, Output::Image, text::T::OutputImage.get());
        let note = match o.output {
            Output::Automatic => text::T::OutputAutomaticNote.get().to_owned(),
            Output::Image => {
                // What one full page's bands weigh on the last printer's
                // paper (A4 at the highest resolution used otherwise),
                // shown where it gets large.
                let paper = self.last_paper.as_ref().map(|p| p.0).unwrap_or_else(|| super::layout::Paper::simulated(210.0, 297.0, o.quality.limits().0, 4.0));
                let mb = super::vector::image_spool_mb(&paper, o.quality);
                if mb >= 50.0 {
                    text::T::SpoolEstimate.fill(&[&format!("{mb:.0}")])
                } else {
                    String::new()
                }
            }
        };
        if !note.is_empty() {
            ui.add(egui::Label::new(RichText::new(note).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap().selectable(false));
        }

        if ANNOT_MODES {
            heading(ui, text::T::Annots);
            ui.radio_value(&mut o.annots, AnnotMode::Document, text::T::AnnotDoc.get());
            ui.radio_value(&mut o.annots, AnnotMode::DocumentAndMarkups, text::T::AnnotMarkups.get());
            ui.radio_value(&mut o.annots, AnnotMode::FormFieldsOnly, text::T::AnnotForms.get());
        }
    }

    fn preview_pane(&mut self, ui: &mut egui::Ui, size: Vec2) {
        let paper = Vec2::new(size.x, (size.y - 100.0).clamp(60.0, 300.0));
        heading(ui, text::T::Preview);
        let (rect, _) = ui.allocate_exact_size(paper, Sense::hover());
        let painter = ui.painter_at(rect);
        let shown = self.preview.shown.as_ref();
        let (w, h) = shown.map_or((210.0, 297.0), |o| (o.size.0.max(1) as f32, o.size.1.max(1) as f32));
        let k = (paper.x / w).min(paper.y / h);
        let sheet = Rect::from_center_size(rect.center(), Vec2::new(w * k, h * k));
        painter.rect_filled(sheet.translate(Vec2::new(2.0, 3.0)), 2.0, Color32::from_black_alpha(40));
        painter.rect_filled(sheet, 0.0, Color32::WHITE);
        painter.rect_stroke(sheet, 0.0, Stroke::new(1.0, POPUP_EDGE), egui::StrokeKind::Outside);
        if let Some(t) = &self.preview.texture {
            painter.image(t.id(), sheet, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        } else if let Some(o) = shown {
            // Where the pages go.
            for (r, page) in &o.cells {
                let c = Rect::from_min_max(
                    sheet.min + Vec2::new(r.x0 as f32 * sheet.width(), r.y0 as f32 * sheet.height()),
                    sheet.min + Vec2::new(r.x1 as f32 * sheet.width(), r.y1 as f32 * sheet.height()),
                );
                painter.rect_filled(c, 0.0, Color32::from_gray(236));
                painter.rect_stroke(c, 0.0, Stroke::new(1.0, Color32::from_gray(150)), egui::StrokeKind::Inside);
                painter.text(c.center(), Align2::CENTER_CENTER, page.to_string(), egui::FontId::proportional(crate::theme::BODY), Color32::from_gray(90));
            }
        }
        if self.preview.working() {
            painter.text(sheet.center_bottom() - Vec2::new(0.0, 14.0), Align2::CENTER_CENTER, text::T::PreviewWorking.get(), egui::FontId::proportional(crate::theme::LABEL), Color32::from_gray(110));
        }
        let sides = shown.map_or(0, |o| o.sides);
        ui.horizontal(|ui| {
            let at = self.preview.sheet;
            if ui.add_enabled_ui(at > 0, |ui| crate::motion::icon_btn(ui, crate::icons::Icon::Left, Vec2::splat(26.0), false, text::T::Previous.get())).inner.clicked() {
                self.preview.sheet = at - 1;
            }
            ui.add(egui::Label::new(RichText::new(text::T::SheetOf.fill(&[&(at + 1).min(sides.max(1)), &sides.max(1)])).color(TEXT_DIM)).selectable(false));
            if ui.add_enabled_ui(at + 1 < sides, |ui| crate::motion::icon_btn(ui, crate::icons::Icon::Right, Vec2::splat(26.0), false, text::T::Next.get())).inner.clicked() {
                self.preview.sheet = at + 1;
            }
        });
        if let Some(o) = shown {
            let note = match &o.paper_of {
                super::preview::PaperOf::Printer(n) => text::T::PreviewPaper.fill(&[n]),
                super::preview::PaperOf::Default => text::T::PreviewDefault.get().to_owned(),
                super::preview::PaperOf::A4 => text::T::PreviewA4.get().to_owned(),
            };
            ui.add(egui::Label::new(RichText::new(note).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap().selectable(false));
        }
    }

    /// While the system dialog is open: the view is covered (it takes no
    /// input) and keeps drawing.
    fn choosing_cover(&mut self, ctx: &egui::Context) {
        let mut raise = false;
        let mut cancel = false;
        let width = crate::toolkit::dialog_width(ctx, 420.0);
        egui::Modal::new(Id::unique("pdfrust-print-choosing")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            crate::toolkit::heading(ui, text::T::ChooseTitle.get(), text::T::ChooseBody.get());
            crate::toolkit::button_row(ui, |ui| {
                if crate::toolkit::primary(ui, text::T::ShowWindow.get()).clicked() {
                    raise = true;
                }
                if ui.button(text::T::Cancel.get()).clicked() {
                    cancel = true;
                }
            });
        });
        if raise {
            self.raise_dialog();
        }
        if cancel {
            self.cancel();
        }
    }

    fn close_question(&mut self, ctx: &egui::Context) {
        let mut keep = false;
        let mut stop = false;
        let width = crate::toolkit::dialog_width(ctx, 420.0);
        let r = egui::Modal::new(Id::unique("pdfrust-print-close")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            crate::toolkit::heading(ui, text::T::CloseTitle.get(), text::T::CloseBody.get());
            crate::toolkit::button_row(ui, |ui| {
                if crate::redact_ui::primary(ui, text::T::CancelAndClose.get(), true, true) {
                    stop = true;
                }
                if ui.button(text::T::KeepPrinting.get()).clicked() {
                    keep = true;
                }
            });
        });
        if stop {
            self.confirm_close = false;
            if self.job.is_some() {
                self.close_after = true;
                self.cancel();
            } else {
                self.close_now = true;
            }
            ctx.request_repaint();
        } else if keep || r.should_close() {
            self.confirm_close = false;
            ctx.request_repaint();
        }
    }

    fn panel(&mut self, ctx: &egui::Context, area: Rect, above: Option<Rect>) -> Option<Rect> {
        if let Some(t) = self.hide_at {
            let now = Instant::now();
            if now >= t {
                self.hide_at = None;
                self.shown = None;
            } else {
                ctx.request_repaint_after(t - now);
            }
        }
        let status = self.shown.clone()?;
        let cancelling = self.cancelling();
        let frame = crate::toolkit::floating_frame(ctx);
        let top = above.map_or(area.top() + 10.0, |r| r.bottom() + 8.0);
        let mut cancel = false;
        let mut dismiss = false;
        let r = egui::Area::new(Id::unique("pdfrust-print-panel"))
            .order(egui::Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(egui::pos2(area.right() - 12.0, top))
            .show(ctx, |ui| {
                frame.show(ui, |ui| {
                    ui.set_max_width(320.0);
                    ui.horizontal(|ui| {
                        let (line, color, fraction) = match &status {
                            Status::Choosing | Status::Preparing => (text::T::Preparing.get().to_owned(), TEXT, None),
                            Status::Page { sheet, sheets } => (
                                text::T::PrintingPage.fill(&[&(sheet + 1), sheets]),
                                TEXT,
                                Some(*sheet as f32 / (*sheets).max(1) as f32),
                            ),
                            Status::Finishing => (text::T::Finishing.get().to_owned(), TEXT, Some(1.0)),
                            Status::Done { sheets, printer, .. } => {
                                (text::N::Done.count(*sheets as u64, &[printer]), TEXT, None)
                            }
                            Status::Cancelled | Status::Closed => (text::T::Cancelled.get().to_owned(), TEXT_DIM, None),
                            Status::Failed(_) => (text::T::Failed.get().to_owned(), DANGER, None),
                        };
                        let running = matches!(status, Status::Choosing | Status::Preparing | Status::Page { .. } | Status::Finishing);
                        ui.vertical(|ui| {
                            let line = if running && cancelling { text::T::Cancelling.get().to_owned() } else { line };
                            ui.add(egui::Label::new(RichText::new(line).color(color)).selectable(false));
                            if let Status::Failed(m) = &status {
                                ui.add(egui::Label::new(RichText::new(m).size(crate::theme::LABEL).color(TEXT_DIM)).wrap());
                            }
                            if let Status::Done { notes, .. } = &status {
                                for n in notes {
                                    ui.add(egui::Label::new(RichText::new(n).size(crate::theme::LABEL).color(TEXT_DIM)).wrap());
                                }
                            }
                            if let Some(f) = fraction {
                                ui.add(egui::ProgressBar::new(f).desired_width(200.0).desired_height(4.0).fill(*ACCENT));
                            }
                        });
                        if running {
                            if ui.add_enabled(!cancelling, Button::new(text::T::Cancel.get())).clicked() {
                                cancel = true;
                            }
                        } else if ui.button(text::T::Close.get()).clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
        if cancel {
            self.cancel();
            ctx.request_repaint();
        }
        if dismiss {
            self.shown = None;
            self.hide_at = None;
            ctx.request_repaint();
        }
        Some(r.response.rect)
    }
}

fn order_name(o: Order) -> &'static str {
    match o {
        Order::Horizontal => text::T::OrderHorizontal.get(),
        Order::HorizontalReversed => text::T::OrderHorizontalReversed.get(),
        Order::Vertical => text::T::OrderVertical.get(),
        Order::VerticalReversed => text::T::OrderVerticalReversed.get(),
    }
}

#[test]
fn print_dialog_fits_after_resize() {
    let ctx = egui::Context::default();
    crate::ui::setup_style(&ctx);
    crate::l10n::set_lang(crate::l10n::Lang::Hr);
    let mut printing = Printing::new(std::sync::Arc::new(|| {}));
    printing.open_dialog();
    for (width, height, preview) in [(1200., 800., false), (560., 360., false), (560., 360., true), (800., 540., false)] {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(width, height));
        printing.preview_only = preview;
        for _ in 0..8 {
            let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| printing.options_dialog(ui.ctx()));
            out.textures_delta.clear();
        }
        let rect = ctx.memory(|m| m.area_rect(Id::unique("pdfrust-print-dialog"))).unwrap();
        assert!(screen.contains_rect(rect), "{rect:?} outside {screen:?}");
    }
}
