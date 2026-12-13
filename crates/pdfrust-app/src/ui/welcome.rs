//! The library and creation desk. No document surfaces are constructed here.
mod folio;
use super::{display_name, UiAction};
use crate::{
    create_export::Create,
    icons::{self, Icon},
    l10n::{common::T, Text},
    motion,
    pagetools::Tool,
    recent::Entry,
    theme::{self, semibold, ACCENT, ACCENT_FILL, CHROME_BG, CHROME_EDGE, HOVER, ON_ACCENT_FILL, SURFACE_BG, TEXT, TEXT_DIM, TEXT_STRONG},
};
use egui::{pos2, vec2, Align, Align2, Color32, CursorIcon, FontId, Id, Layout, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2};

pub(super) enum Local {
    Settings,
    Shortcuts,
}

fn item(ui: &mut Ui, icon: Icon, label: T, tip: T, key: &str) -> bool {
    let w = ui.available_width();
    let (r, res) = ui.allocate_exact_size(vec2(w, 42.), Sense::click());
    let f = motion::feedback(ui, &res, r, false);
    let name = label.get();
    let compact = w < 145.;
    let p = ui.painter();
    let c = if compact { r.center() } else { r.left_center() + vec2(21., 0.) };
    let ink = motion::mix(TEXT_DIM, ACCENT, f.warmth);
    icons::paint(p, Rect::from_center_size(c, Vec2::splat(20. * f.scale)), icon, ink);
    if !compact {
        p.text(r.left_center() + vec2(43. + f.warmth * 2., 0.), Align2::LEFT_CENTER, name, FontId::proportional(14.5), f.ink);
        if !key.is_empty() {
            let title = p.layout_no_wrap(name.into(), FontId::proportional(14.5), Color32::PLACEHOLDER);
            let extra = if key == "F1" { 24. } else { 51. };
            if 63. + title.size().x + extra < w {
                motion::paint_kbd(p, r.right() - 10., c.y, key);
            }
        }
    }
    res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let hint = if compact { name } else { tip.get() };
    res.on_hover_text(hint).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn group(ui: &mut Ui, label: T) {
    ui.add_space(19.);
    if ui.available_width() > 140. {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::hover());
        ui.painter().text(r.left_center() + vec2(12., 0.), Align2::LEFT_CENTER, label.get(), semibold(12.5), *TEXT_DIM);
    } else {
        ui.separator();
    }
}

fn desk(ui: &mut Ui, actions: &mut Vec<UiAction>) -> Option<Local> {
    let mut local = None;
    ui.spacing_mut().item_spacing.y = 2.;
    let w = ui.available_width();
    let compact = w < 145.;
    let (head, _) = ui.allocate_exact_size(vec2(w, 69.), Sense::hover());
    let c = if compact { head.center() } else { head.left_center() + vec2(22., 0.) };
    motion::brand_mark(ui, Rect::from_center_size(c, Vec2::splat(37.)));
    if !compact {
        ui.painter().text(c + vec2(28., -1.), Align2::LEFT_CENTER, "Velor", semibold(24.), *TEXT_STRONG);
    }
    ui.add_space(11.);
    let r = Rect::from_min_size(ui.next_widget_position(), vec2(w, 42.));
    ui.painter().rect(r, 10, *CHROME_BG, Stroke::new(1., *CHROME_EDGE), StrokeKind::Inside);
    if item(ui, Icon::Search, T::PaletteChip, T::TipPalette, "Ctrl+K") {
        actions.push(UiAction::OpenPalette);
    }
    group(ui, T::CreateGroup);
    for (icon, label, tip, create) in [
        (Icon::BlankPage, T::ToolBlankTitle, T::ToolBlankDesc, Create::Blank),
        (Icon::AddImage, T::ToolImagesTitle, T::ToolImagesDesc, Create::Images),
        (Icon::AddText, T::ToolTextTitle, T::ToolTextDesc, Create::Text),
        (Icon::Clipboard, T::ToolClipTitle, T::ToolClipDesc, Create::Clipboard),
    ] {
        if item(ui, icon, label, tip, "") {
            actions.push(UiAction::PageTool(Tool::Create(create)));
        }
    }
    group(ui, T::OrganizeGroup);
    if item(ui, Icon::Merge, T::ToolMergeTitle, T::ToolMergeDesc, "") {
        actions.push(UiAction::PageTool(Tool::Merge));
    }
    if item(ui, Icon::Compare, T::ToolCompareTitle, T::ToolCompareDesc, "") {
        crate::app::compare_ui::request_open();
    }
    ui.add_space((ui.available_height() - 103.).max(17.));
    if item(ui, Icon::Keyboard, T::MenuShortcuts, T::MenuShortcuts, "F1") {
        local = Some(Local::Shortcuts)
    }
    if item(ui, Icon::Settings, T::LocalSettings, T::MenuSettings, "") {
        local = Some(Local::Settings)
    }
    local
}

pub(super) fn show(ui: &mut Ui, rect: Rect, recent: &[Entry], actions: &mut Vec<UiAction>) -> Option<Local> {
    let p = ui.painter_at(rect);
    let width = if rect.width() < 655. { 70. } else { (rect.width() * 0.227).clamp(216., 268.) };
    let side = Rect::from_min_size(rect.min, vec2(width, rect.height()));
    p.rect_filled(rect, 0, *CHROME_BG);
    p.rect_filled(side, 0, *SURFACE_BG);
    p.vline(side.right(), side.y_range(), Stroke::new(1., *CHROME_EDGE));
    let rail = side.shrink2(vec2(if width < 100. { 10. } else { 16. }, 9.));
    let local = ui
        .scope_builder(UiBuilder::new().max_rect(rail).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_clip_rect(rail);
            egui::ScrollArea::vertical().id_salt("new-file-actions").auto_shrink(false).show(ui, |ui| desk(ui, actions)).inner
        })
        .inner;
    let room = Rect::from_min_max(pos2(side.right(), rect.top()), rect.max);
    let w = (room.width() - if room.width() > 530. { 92. } else { 30. }).clamp(1., 880.);
    let x = room.center().x;
    let empty = recent.is_empty();
    let full = empty || room.width() < 580.;
    let height = if empty {
        (room.height() - 90.).clamp(160., 418.)
    } else if full {
        156.
    } else {
        192.
    };
    let y = if empty { room.center().y } else { room.top() + height * 0.5 + 43. };
    let slot = Rect::from_center_size(pos2(x, y), vec2(w, height));
    let action = if full { Rect::from_center_size(slot.center(), vec2(w.min(380.), height)) } else { slot };
    let res = ui.interact(action, ui.scope_id().with("open-from-library"), Sense::click());
    let h = motion::hover_t(ui, res.id, res.hovered() || res.has_focus());
    let down = motion::press(ui, &res);
    let enter = motion::entrance(ui, res.id, 0.54);
    let image = if empty {
        ((height - 145.) / 225.).clamp(0., 1.16).min(w / 326.)
    } else if full {
        0.
    } else {
        0.77
    };
    let base = if empty {
        y + image * 105. - 62.
    } else if full {
        y - 43.
    } else {
        y - 48.
    };
    let anchor = if full { Align2::CENTER_CENTER } else { Align2::LEFT_CENTER };
    let left = if full { x } else { slot.left() };
    if image > 0.18 {
        let mid = if full { pos2(x, base - 127. * image) } else { pos2(slot.right() - 128., slot.center().y) };
        let lean = ui.input(|i| i.pointer.hover_pos()).map_or(0., |pt| ((pt.x - mid.x) / 200.).clamp(-1., 1.));
        let lean = motion::anim_f32(ui, res.id.with("lean"), if motion::enabled() { lean * h } else { 0. }, 0.21);
        if theme::is_high_contrast() {
            icons::paint(&p, Rect::from_center_size(mid, Vec2::splat(98. * image)), Icon::Open, *TEXT);
        } else {
            folio::paint(&p, mid, image, enter, h - down * 0.6, lean);
        }
    }
    let narrow = w < 345.;
    let title = if height < 196. || narrow { 25. } else { 34. };
    let draw_title = height >= 183. || empty;
    if draw_title {
        p.text(pos2(left, base + 6. * (1. - enter)), anchor, T::WelcomeTitle.get(), semibold(title), *TEXT_STRONG);
    }
    if height > 215. || !full {
        p.text(pos2(left, base + 37.), anchor, T::WelcomeHint.get(), FontId::proportional(if narrow { 13. } else { 15. }), *TEXT_DIM);
    }
    let label = p.layout_no_wrap(T::WelcomeOpen.get().into(), semibold(15.), *ON_ACCENT_FILL);
    let keys = w > 280.;
    let bw = (label.size().x + if keys { 132. } else { 69. }).min(w);
    let by = if !draw_title {
        y + 7.
    } else if height < 216. && full {
        base + 57.
    } else {
        base + 98.
    };
    let center = pos2(if full { x } else { left + bw * 0.5 }, by - h * 2. + down * 3.);
    let b = Rect::from_center_size(center, vec2(bw, 48.)).shrink(down * 1.35);
    if !theme::is_high_contrast() {
        p.add(egui::epaint::Shadow { offset: [0, 5], blur: 15, spread: 0, color: ACCENT_FILL.gamma_multiply(0.18 + 0.12 * h) }.as_shape(b, 13));
    }
    p.rect_filled(b, 13, motion::mix(ACCENT_FILL, Color32::BLACK, 0.09 * h + 0.14 * down));
    if res.has_focus() {
        p.rect_stroke(b.expand(3.), 15, Stroke::new(2., *ACCENT), StrokeKind::Outside);
    }
    icons::paint(&p, Rect::from_center_size(center - vec2(bw * 0.5 - 26., 0.), Vec2::splat(21.)), Icon::Open, *ON_ACCENT_FILL);
    p.galley(pos2(center.x - bw * 0.5 + 46., center.y - label.size().y * 0.5), label, *ON_ACCENT_FILL);
    if keys {
        let k = Rect::from_center_size(center + vec2(bw * 0.5 - 39., 0.), vec2(49., 23.));
        p.rect_filled(k, 6, ON_ACCENT_FILL.gamma_multiply(0.14));
        p.text(k.center(), Align2::CENTER_CENTER, "Ctrl+O", FontId::proportional(11.5), *ON_ACCENT_FILL);
    }
    res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipOpen.get()));
    if res.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        actions.push(UiAction::OpenDialog);
    }
    if !empty {
        let list = Rect::from_min_max(pos2(slot.left(), slot.bottom() + 9.), pos2(slot.right(), room.bottom()));
        ui.scope_builder(UiBuilder::new().max_rect(list).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_clip_rect(list);
            egui::ScrollArea::vertical().id_salt("library").auto_shrink(false).show(ui, |ui| library(ui, recent, actions));
        });
    }
    local
}

fn library(ui: &mut Ui, recent: &[Entry], actions: &mut Vec<UiAction>) {
    let id = Id::unique("library-filter");
    let mut query = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(T::Recent.get()).font(semibold(19.)).color(TEXT_STRONG));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button(T::Clear.get()).clicked() {
                actions.push(UiAction::ClearRecent);
                query.clear();
            }
            if ui.available_width() > 215. {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text(T::LibrarySearch.get())
                        .desired_width(186.)
                        .margin(egui::Margin::symmetric(10, 6)),
                );
                crate::a11y::label(&r, egui::accesskit::Role::SearchInput, T::LibrarySearch.get());
            } else {
                query.clear();
            }
        });
    });
    let needle = query.to_lowercase();
    ui.data_mut(|d| d.insert_temp(id, query));
    ui.add_space(8.);
    let mut any = false;
    for entry in recent {
        let path = entry.path.display().to_string();
        if !needle.is_empty() && !path.to_lowercase().contains(&needle) {
            continue;
        }
        any = true;
        let (r, res) = ui.allocate_exact_size(vec2(ui.available_width(), 61.), Sense::click());
        let name = display_name(&entry.path);
        let page = T::RecentPage.fill(&[&entry.page.saturating_add(1)]);
        res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name}, {page}")));
        if ui.is_rect_visible(r) {
            let h = motion::hover_t(ui, res.id, res.hovered() || res.has_focus());
            let p = ui.painter_at(r);
            p.hline(r.x_range(), r.top(), Stroke::new(1., *CHROME_EDGE));
            p.rect_filled(r.shrink(1.), 9, HOVER.gamma_multiply(h));
            if res.has_focus() {
                p.rect_stroke(r.shrink(1.), 9, Stroke::new(1., *ACCENT), StrokeKind::Inside);
            }
            icons::paint(&p, Rect::from_center_size(r.left_center() + vec2(24., 0.), Vec2::splat(25. + 2. * h)), Icon::FileDoc, *ACCENT);
            let edge = p.text(r.right_center() - vec2(12., 0.), Align2::RIGHT_CENTER, page, FontId::proportional(13.), *TEXT_DIM);
            let dir = entry.path.parent().map(|d| d.display().to_string()).unwrap_or_default();
            for (s, y, font, col) in [(name, -10., semibold(14.5), *TEXT_STRONG), (dir, 11., FontId::proportional(12.5), *TEXT_DIM)] {
                let mut job = egui::text::LayoutJob::simple_singleline(s, font, col);
                job.wrap = egui::text::TextWrapping::truncate_at_width((edge.left() - r.left() - 66.).max(1.));
                let g = p.layout_job(job);
                p.galley(r.left_center() + vec2(48. + 2. * h, y - g.size().y / 2.), g, col);
            }
        }
        if res.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            actions.push(UiAction::OpenPath(entry.path.clone()));
        }
    }
    if !any {
        ui.label(T::LibraryEmpty.get());
    }
    ui.add_space(20.);
}
