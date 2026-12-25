//! The start screen: recent documents, and making new ones.
use super::{display_name, UiAction};
use crate::{
    create_export::Create,
    icons::{self, Icon},
    l10n::{common::T, Text},
    motion,
    pagetools::Tool,
    recent::Entry,
    theme::{self, semibold, ACCENT, ACCENT_FILL, CANVAS_BG, CHROME_BG, ON_ACCENT_FILL, TEXT, TEXT_DIM, TEXT_STRONG},
};
use egui::{pos2, vec2, Align, Align2, Color32, CursorIcon, FontId, Id, Layout, Painter, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2};

pub(super) enum Local {
    Settings,
    Shortcuts,
}

fn item(ui: &mut Ui, icon: Icon, label: T, tip: T, key: &str) -> bool {
    let w = ui.available_width();
    let (r, res) = ui.allocate_exact_size(vec2(w, 36.), Sense::click());
    let f = motion::feedback(ui, &res, r, false);
    let name = label.get();
    let compact = w < 145.;
    let p = ui.painter();
    let c = if compact { r.center() } else { r.left_center() + vec2(20., 0.) };
    let ink = motion::mix(TEXT_DIM, TEXT, f.warmth);
    icons::paint(p, Rect::from_center_size(c, Vec2::splat(18. * f.scale)), icon, ink);
    if !compact {
        p.text(r.left_center() + vec2(40., 0.), Align2::LEFT_CENTER, name, FontId::proportional(theme::BODY), f.ink);
        if !key.is_empty() {
            let title = p.layout_no_wrap(name.into(), FontId::proportional(theme::BODY), Color32::PLACEHOLDER);
            let extra = if key == "F1" { 24. } else { 51. };
            if 63. + title.size().x + extra < w {
                p.text(r.right_center() - vec2(10., 0.), Align2::RIGHT_CENTER, key, FontId::proportional(theme::CAPTION), *TEXT_DIM);
            }
        }
    }
    res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let hint = if compact { name } else { tip.get() };
    res.on_hover_text(hint).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn group(ui: &mut Ui, label: T) {
    ui.add_space(16.);
    if ui.available_width() > 140. {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::hover());
        ui.painter().text(r.left_center() + vec2(12., 0.), Align2::LEFT_CENTER, label.get(), semibold(theme::LABEL), *TEXT_DIM);
    } else {
        ui.separator();
    }
}

fn desk(ui: &mut Ui, actions: &mut Vec<UiAction>) -> Option<Local> {
    let mut local = None;
    ui.spacing_mut().item_spacing.y = 2.;
    let w = ui.available_width();
    let compact = w < 145.;
    let (head, _) = ui.allocate_exact_size(vec2(w, 54.), Sense::hover());
    let c = if compact { head.center() } else { head.left_center() + vec2(22., 0.) };
    motion::brand_mark(ui, Rect::from_center_size(c, Vec2::splat(28.)));
    if !compact {
        ui.painter().text(c + vec2(23., 0.), Align2::LEFT_CENTER, "Velor", semibold(theme::TITLE), *TEXT_STRONG);
    }
    ui.add_space(6.);
    let r = Rect::from_min_size(ui.next_widget_position(), vec2(w, 36.));
    ui.painter().rect_filled(r, theme::RADIUS, *theme::HOVER);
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
    ui.add_space((ui.available_height() - 80.).max(17.));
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
    let width = if rect.width() < 655. { 60. } else { (rect.width() * 0.21).clamp(204., 252.) };
    let side = Rect::from_min_size(rect.min, vec2(width, rect.height()));
    p.rect_filled(side, 0, *CHROME_BG);
    let room = Rect::from_min_max(pos2(side.right(), rect.top()), rect.max);
    p.rect_filled(room, 0, *CANVAS_BG);
    let rail = side.shrink2(vec2(if width < 100. { 8. } else { 12. }, 8.));
    let local = ui
        .scope_builder(UiBuilder::new().max_rect(rail).layout(Layout::top_down(Align::Min)), |ui| {
            ui.set_clip_rect(rail);
            egui::ScrollArea::vertical().id_salt("new-file-actions").auto_shrink(false).show(ui, |ui| desk(ui, actions)).inner
        })
        .inner;
    if recent.is_empty() {
        invitation(ui, room, actions);
    } else {
        let margin = if room.width() > 620. { 40. } else { 18. };
        let w = (room.width() - 2. * margin).clamp(1., 1180.);
        let area = Rect::from_min_max(pos2(room.center().x - w * 0.5, room.top() + 58.), pos2(room.center().x + w * 0.5, room.bottom()));
        ui.scope_builder(UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Min)), |ui| shelf(ui, recent, actions));
    }
    local
}

/// The colours on a sheet of paper: paper is white in the dark theme too.
fn ink(c: theme::ThemeColor) -> Color32 {
    if theme::is_high_contrast() {
        c.get()
    } else {
        c.of(true)
    }
}

/// A sheet of paper lying on the desk, `lift` points above it.
fn sheet(p: &Painter, r: Rect, lift: f32) {
    if theme::is_high_contrast() {
        p.rect(r, 2, *theme::CARD_BG, Stroke::new(1., *TEXT), StrokeKind::Inside);
        return;
    }
    for (dy, blur, k) in [(1., 3., 0.7), (4. + lift, 16. + 2. * lift, 0.8)] {
        let shade = theme::SHADOW.gamma_multiply(k);
        p.add(egui::epaint::Shadow { offset: [0, dy as i8], blur: blur as u8, spread: 0, color: shade }.as_shape(r, 2));
    }
    p.rect_filled(r, 2, Color32::WHITE);
}

/// Nothing opened yet: a blank sheet, trimmed and ready, with the invitation
/// printed on it. The whole sheet opens the file dialog.
fn invitation(ui: &mut Ui, room: Rect, actions: &mut Vec<UiAction>) {
    const RATIO: f32 = std::f32::consts::SQRT_2;
    let h = (room.height() - 150.).clamp(190., 520.).min((room.width() - 90.).max(150.) * RATIO);
    let size = vec2((h / RATIO).max((room.width() - 60.).min(250.)), h);
    let id = ui.scope_id().with("open-from-library");
    let enter = motion::entrance(ui, id, 0.5);
    let rest = Rect::from_center_size(room.center() + vec2(0., 12. * (1. - enter)), size);
    let res = ui.interact(rest, id, Sense::click());
    let hover = motion::hover_t(ui, res.id, res.hovered() || res.has_focus());
    let lift = 5. * hover * (1. - motion::press(ui, &res));
    let r = rest.translate(vec2(0., -lift));
    let mut p = ui.painter_at(room);
    p.multiply_opacity(enter);

    // Crop marks draw outwards from the corners of the trimmed sheet.
    let mark = Stroke::new(1., motion::mix(CANVAS_BG, TEXT_DIM, 0.75));
    for (corner, dx, dy) in [(rest.left_top(), -1., -1.), (rest.right_top(), 1., -1.), (rest.left_bottom(), -1., 1.), (rest.right_bottom(), 1., 1.)] {
        for axis in [vec2(dx, 0.), vec2(0., dy)] {
            p.line_segment([corner + axis * 9., corner + axis * (9. + 17. * enter)], mark);
        }
    }
    sheet(&p, r, lift);

    let pad = (size.x * 0.11).clamp(20., 40.);
    let inner = r.shrink(pad);
    let big = if size.x < 290. { theme::TITLE } else { 30. };
    let title = p.layout(T::WelcomeTitle.get().into(), semibold(big), ink(TEXT_STRONG), inner.width());
    let hint = p.layout(T::WelcomeHint.get().into(), FontId::proportional(theme::BODY), ink(TEXT_DIM), inner.width());
    let y = inner.top() + title.size().y + 10.;
    p.galley(inner.left_top(), title, ink(TEXT_STRONG));
    p.galley(pos2(inner.left(), y), hint, ink(TEXT_DIM));

    let label = p.layout_no_wrap(T::WelcomeOpen.get().into(), semibold(theme::BODY), ink(ON_ACCENT_FILL));
    let keys = p.layout_no_wrap("Ctrl+O".into(), FontId::proportional(theme::LABEL), ink(TEXT_DIM));
    let b = Rect::from_min_size(inner.left_bottom() - vec2(0., 40.), vec2(label.size().x + 36., 40.));
    p.rect_filled(b, theme::RADIUS, motion::mix(ink(ACCENT_FILL), Color32::BLACK, 0.14 * hover));
    p.galley(b.center() - label.size() * 0.5, label, ink(ON_ACCENT_FILL));
    if b.right() + 14. + keys.size().x <= inner.right() {
        p.galley(pos2(b.right() + 14., b.center().y - keys.size().y * 0.5), keys, ink(TEXT_DIM));
    }
    if res.has_focus() {
        p.rect_stroke(b.expand(3.), theme::RADIUS + 3, Stroke::new(2., ink(ACCENT)), StrokeKind::Outside);
    }
    opens(res, actions);
}

/// `res` is the button that opens the file dialog.
fn opens(res: egui::Response, actions: &mut Vec<UiAction>) {
    res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipOpen.get()));
    if res.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        actions.push(UiAction::OpenDialog);
    }
}

fn open_button(ui: &mut Ui, actions: &mut Vec<UiAction>) {
    let label = ui.painter().layout_no_wrap(T::WelcomeOpen.get().into(), semibold(theme::BODY), *ON_ACCENT_FILL);
    let (r, res) = ui.allocate_exact_size(vec2(label.size().x + 32., 36.), Sense::click());
    let hover = motion::hover_t(ui, res.id, res.hovered() || res.has_focus());
    let r = r.shrink(motion::press(ui, &res));
    ui.painter().rect_filled(r, theme::RADIUS, motion::mix(ACCENT_FILL, Color32::BLACK, 0.14 * hover));
    if res.has_focus() {
        ui.painter().rect_stroke(r.expand(2.), theme::RADIUS + 2, Stroke::new(1.5, *ACCENT), StrokeKind::Outside);
    }
    ui.painter().galley(r.center() - label.size() * 0.5, label, *ON_ACCENT_FILL);
    opens(res, actions);
}

/// The recent documents by their first page.
fn shelf(ui: &mut Ui, recent: &[Entry], actions: &mut Vec<UiAction>) {
    let id = Id::unique("library-filter");
    let mut query = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(T::Recent.get()).font(semibold(theme::DISPLAY)).color(TEXT_STRONG)).selectable(false));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| open_button(ui, actions));
    });
    ui.add_space(12.);
    ui.horizontal(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut query)
                .hint_text(T::LibrarySearch.get())
                .desired_width((ui.available_width() - 130.).clamp(90., 260.))
                .margin(egui::Margin::symmetric(10, 7)),
        );
        crate::a11y::label(&r, egui::accesskit::Role::SearchInput, T::LibrarySearch.get());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if motion::ribbon_btn(ui, Icon::Close, T::Clear.get(), false, false, "").clicked() {
                actions.push(UiAction::ClearRecent);
                super::covers::release(ui.ctx());
                query.clear();
            }
        });
    });
    let needle = query.to_lowercase();
    ui.data_mut(|d| d.insert_temp(id, query));
    ui.add_space(10.);
    let shown: Vec<&Entry> =
        recent.iter().filter(|e| needle.is_empty() || e.path.display().to_string().to_lowercase().contains(&needle)).collect();
    if shown.is_empty() {
        ui.label(egui::RichText::new(T::LibraryEmpty.get()).color(TEXT_DIM));
        return;
    }
    const GAP: f32 = 22.;
    let w = ui.available_width() - 6.;
    let columns = ((w + GAP) / (138. + GAP)).floor().max(1.);
    let cell = vec2(((w - GAP * (columns - 1.)) / columns).min(212.), 0.);
    let paper = vec2(cell.x, (cell.x * 1.3).min(ui.available_height().max(150.) - 60.));
    egui::ScrollArea::vertical().id_salt("library").auto_shrink(false).show(ui, |ui| {
        ui.add_space(6.);
        ui.spacing_mut().item_spacing = vec2(GAP, 18.);
        let columns = columns as usize;
        for (row, entries) in shown.chunks(columns).enumerate() {
            ui.horizontal(|ui| {
                for (column, entry) in entries.iter().enumerate() {
                    book(ui, entry, paper, row * columns + column, actions);
                }
            });
        }
        ui.add_space(24.);
    });
}

fn book(ui: &mut Ui, entry: &Entry, paper: Vec2, nth: usize, actions: &mut Vec<UiAction>) {
    let (r, res) = ui.allocate_exact_size(paper + vec2(0., 54.), Sense::click());
    let name = display_name(&entry.path);
    let page = T::RecentPage.fill(&[&entry.page.saturating_add(1)]);
    res.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name}, {page}")));
    let cover = super::covers::get(ui.ctx(), &entry.path, entry.page);
    let enter = motion::entrance_nth(ui, Id::unique(("book", &entry.path)), nth);
    let hover = motion::hover_t(ui, res.id, res.hovered() || res.has_focus());
    let lift = 5. * hover * (1. - motion::press(ui, &res));
    if ui.is_rect_visible(r) {
        let mut p = ui.painter().clone();
        p.multiply_opacity(enter);
        // Sheets of any shape stand on one line, like books on a shelf.
        let size = cover.as_ref().map_or(vec2(paper.y / std::f32::consts::SQRT_2, paper.y), |t| t.size_vec2());
        let size = size * (paper.x / size.x).min(paper.y / size.y);
        let foot = pos2(r.left() + size.x * 0.5, r.top() + paper.y + 14. * (1. - enter) - lift);
        let page_r = Rect::from_min_max(foot - vec2(size.x * 0.5, size.y), foot + vec2(size.x * 0.5, 0.));
        sheet(&p, page_r, lift);
        let seen = motion::toggle_t(ui, res.id.with("cover"), cover.is_some());
        if let Some(t) = &cover {
            let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
            p.image(t.id(), page_r, uv, Color32::WHITE.gamma_multiply(seen));
        } else {
            icons::paint(&p, Rect::from_center_size(page_r.center(), Vec2::splat(30.)), Icon::FileDoc, ink(theme::TEXT_DISABLED));
        }
        if res.has_focus() {
            p.rect_stroke(page_r.expand(3.), 4, Stroke::new(2., *ACCENT), StrokeKind::Outside);
        }
        let dir = entry.path.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let place = if dir.is_empty() { page } else { format!("{page} · {dir}") };
        let title = motion::mix(TEXT, TEXT_STRONG, hover);
        for (text, y, font, color) in
            [(name, 11., semibold(theme::BODY), title), (place, 30., FontId::proportional(theme::LABEL), *TEXT_DIM)]
        {
            let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(paper.x);
            p.galley(pos2(r.left(), r.top() + paper.y + y), p.layout_job(job), color);
        }
    }
    let path = entry.path.display().to_string();
    if res.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        actions.push(UiAction::OpenPath(entry.path.clone()));
    }
}
