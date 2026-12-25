//! "Named destination…" (main menu): the document's named destinations in
//! a small searchable list; choosing one goes there with its zoom or fit.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Id, RichText, Sense, TextEdit, Vec2};
use pdfrust_scene::NamedDest;

use crate::docextras::{Action, DocExtras, Lazy, T};
use crate::l10n::Text;
use crate::theme::{ACCENT_SOFT, HOVER, RADIUS, TEXT, TEXT_DIM, TEXT_DISABLED};

const ROW_H: f32 = 26.0;

/// The destinations whose name contains `query` (ignoring case), in order.
pub fn filter(dests: &[NamedDest], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    dests.iter().enumerate().filter(|(_, d)| q.is_empty() || d.name.to_lowercase().contains(&q)).map(|(i, _)| i).collect()
}

/// The dialog's body; returns an action when a destination was chosen.
pub fn body(ui: &mut egui::Ui, x: &DocExtras, label: &dyn Fn(usize) -> String, actions: &mut Vec<Action>) {
    ui.set_width(crate::toolkit::dialog_width(ui.ctx(), 520.0));
    let dests = match &x.dests {
        Lazy::Ready(d) => d,
        Lazy::Failed => {
            ui.add(egui::Label::new(RichText::new(T::DestsNone.get()).color(TEXT_DIM)));
            return;
        }
        state => {
            if state.not_asked() {
                x.want_dests();
                ui.ctx().request_repaint();
            }
            ui.add(egui::Label::new(RichText::new(T::Reading.get()).color(TEXT_DIM)));
            return;
        }
    };
    if dests.is_empty() {
        ui.add(egui::Label::new(RichText::new(T::DestsNone.get()).color(TEXT_DIM)).wrap());
        return;
    }
    let id = Id::unique("pdfrust-dest-filter");
    let mut query: String = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
    let field = ui.add(TextEdit::singleline(&mut query).margin(egui::Margin::symmetric(8, 5)).hint_text(T::DestsFilter.get()).desired_width(f32::INFINITY));
    if !field.has_focus() && ui.ctx().memory(|m| m.focused().is_none()) {
        field.request_focus();
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, query.clone()));
    let shown = filter(dests, &query);
    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if enter {
        if let Some(&i) = shown.first() {
            actions.push(Action::GoToNamed(dests[i].name.clone()));
        }
    }
    ui.add_space(4.0);
    ui.add(egui::Label::new(RichText::new(T::DestsCount.fill(&[&shown.len(), &dests.len()])).size(crate::theme::CAPTION).color(TEXT_DIM)));
    ui.spacing_mut().item_spacing.y = 0.0;
    let max_h = (ui.ctx().content_rect().height() - 260.0).clamp(120.0, 360.0);
    egui::ScrollArea::vertical().id_salt("dest-list").max_height(max_h).min_scrolled_height(max_h).auto_shrink([false, true]).show_rows(
        ui,
        ROW_H,
        shown.len(),
        |ui, range| {
            for &i in &shown[range] {
                let d = &dests[i];
                let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, d.view.is_some(), &d.name));
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let p = ui.painter();
                if resp.hovered() && d.view.is_some() {
                    p.rect_filled(cell.shrink2(Vec2::new(2.0, 1.0)), egui::CornerRadius::same(RADIUS), *HOVER);
                }
                if resp.has_focus() {
                    p.rect_filled(cell.shrink2(Vec2::new(2.0, 1.0)), egui::CornerRadius::same(RADIUS), *ACCENT_SOFT);
                }
                let (page, color) = match &d.view {
                    Some(v) => (T::SourcePage.fill(&[&label(v.dest.page)]), *TEXT),
                    None => (T::TipMissing.get().to_owned(), *TEXT_DISABLED),
                };
                let page_g = p.layout_no_wrap(page, egui::FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                let pw = page_g.size().x;
                p.galley(egui::pos2(cell.right() - 8.0 - pw, cell.center().y - page_g.size().y * 0.5), page_g, *TEXT_DIM);
                let name_rect = egui::Rect::from_min_max(egui::pos2(cell.left() + 8.0, cell.top()), egui::pos2(cell.right() - 16.0 - pw, cell.bottom()));
                // One line, cut short with an ellipsis; the whole name as
                // a tooltip when it was cut.
                let mut job = LayoutJob::single_section(d.name.clone(), TextFormat::simple(egui::FontId::proportional(crate::theme::LABEL), color));
                job.wrap = TextWrapping::truncate_at_width(name_rect.width().max(1.0));
                let name_g = p.layout_job(job);
                let cut = name_g.elided;
                p.galley(egui::pos2(name_rect.left(), name_rect.center().y - name_g.size().y * 0.5), name_g, color);
                let resp = if cut { resp.on_hover_text(d.name.as_str()) } else { resp };
                if resp.clicked() && d.view.is_some() {
                    actions.push(Action::GoToNamed(d.name.clone()));
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_filters_by_name() {
        let d = |n: &str| NamedDest { name: n.into(), view: None };
        let list = [d("Chapter1"), d("chapter2"), d("Annex")];
        assert_eq!(filter(&list, ""), vec![0, 1, 2]);
        assert_eq!(filter(&list, " CHAP "), vec![0, 1]);
        assert_eq!(filter(&list, "x"), vec![2]);
        assert!(filter(&list, "zzz").is_empty());
    }
}
