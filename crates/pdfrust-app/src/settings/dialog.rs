//! The settings dialog (main menu "Settings…", Ctrl+,).
//!
//! Every change is sent to the application at once (`UiAction::Settings`)
//! and takes effect immediately; the graphics API at the next start.
//! Switching off the recent list or the stored previews asks first, since
//! it deletes them.

use egui::{Align, Button, Id, Layout, RichText, Stroke, Vec2};
use pdfrust_core::wgpu::Backends;

use super::{Change, DefaultZoom, Settings};
use crate::l10n::{texts, Lang, Text};
use crate::theme::{ThemeMode, CHROME_EDGE, DANGER_FILL, ON_ACCENT_FILL, RADIUS, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::ui::{PageMode, UiAction};

texts! { pub enum T {
    Title = "Settings", "Postavke";
    Files = "Files", "Datoteke";
    Advanced = "Advanced", "Napredno";
    Documents = "Documents", "Dokumenti";
    SectionInterface = "Interface", "Sučelje";
    SectionDocuments = "New documents", "Novi dokumenti";
    SectionStorage = "Remembered on this computer", "Pamćenje na ovom računalu";
    SectionGraphics = "Graphics", "Grafika";
    Language = "Language", "Jezik";
    Automatic = "Automatic", "Automatski";
    Theme = "Theme", "Tema";
    ThemeSystem = "System", "Kao sustav";
    ThemeLight = "Light", "Svijetla";
    ThemeDark = "Dark", "Tamna";
    Layout = "Page layout", "Raspored stranica";
    LayoutOne = "One page", "Jedna stranica";
    LayoutTwo = "Two pages", "Dvije stranice";
    LayoutCover = "Two with cover", "Dvije s naslovnicom";
    Zoom = "Zoom", "Zumiranje";
    ZoomWidth = "Fit width", "Prilagodi širini";
    ZoomPage = "Fit page", "Cijela stranica";
    Restore = "Open documents where I left off", "Otvaraj dokumente na stranici na kojoj su zatvoreni";
    Recent = "Remember recent documents", "Pamti nedavne dokumente";
    Previews = "Keep page previews on disk", "Čuvaj preglede stranica na disku";
    PreviewsHint = "Documents opened before show their pages at once.", "Već otvoreni dokumenti odmah prikazuju stranice.";
    ThinLines = "Enhance thin lines", "Pojačaj tanke linije";
    ThinLinesHint = "Draws every line at least one pixel wide, as Acrobat does by default. Off: lines are as thin as they print.", "Svaku liniju crta najmanje jedan piksel široku, kao Acrobat prema zadanim postavkama. Isključeno: linije su tanke kao u tisku.";
    Overprint = "Simulate overprint", "Simuliraj overprint";
    OverprintNever = "Never", "Nikad";
    OverprintPdfX = "PDF/X files", "PDF/X datoteke";
    OverprintAlways = "Always", "Uvijek";
    OverprintHint = "Inks set to overprint mix with what is under them, as on press (a white object set to overprint disappears). The exact picture is Output preview.", "Tinte označene za overprint miješaju se s onim ispod njih, kao u tisku (bijeli objekt s overprintom nestaje). Točan prikaz daje Pregled ispisa.";
    Api = "Graphics API", "Grafičko sučelje";
    ApiHint = "Takes effect the next time Velor starts.", "Primjenjuje se pri sljedećem pokretanju Velora.";
    LanguageAutoHint = "Automatic follows the Windows display language ({0}).", "Automatski prati jezik prikaza sustava Windows ({0}).";
    Reset = "Reset to defaults", "Vrati zadane postavke";
    Close = "Close", "Zatvori";
    Cancel = "Cancel", "Odustani";
    ConfirmRecentTitle = "Forget the recent documents?", "Zaboraviti nedavne dokumente?";
    ConfirmRecentBody = "The list of recent documents and the page each was left on are deleted.", "Popis nedavnih dokumenata i stranice na kojima su zatvoreni bit će izbrisani.";
    ConfirmRecentOk = "Forget them", "Zaboravi";
    ConfirmPreviewsTitle = "Delete the stored page previews?", "Izbrisati spremljene preglede stranica?";
    ConfirmPreviewsBody = "The previews stored on disk are deleted; documents open as quickly as before, their pages appear a little later.", "Pregledi spremljeni na disku bit će izbrisani; dokumenti se otvaraju jednako brzo, a stranice se prikazuju malo kasnije.";
    ConfirmPreviewsOk = "Delete", "Izbriši";
} }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Recent,
    Previews,
}

/// The settings dialog's state.
#[derive(Debug, Default)]
pub struct SettingsDialog {
    pub open: bool,
    /// The graphics API of the next start, read when the dialog opens.
    api: Option<Option<Backends>>,
    confirm: Option<Confirm>,
    page: usize,
}

impl SettingsDialog {
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open = true;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.api = None;
        self.confirm = None;
    }

    pub fn show(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        if !self.open {
            return;
        }
        let api = *self.api.get_or_insert_with(crate::startup::saved_api);
        let s = super::get();
        let width = crate::toolkit::dialog_width(ctx, 580.0);
        let body_max_h = (ctx.content_rect().height() - 237.0).clamp(83.0, 404.0);
        let mut changes: Vec<Change> = Vec::new();
        let mut close = false;
        let r = egui::Modal::new(Id::unique("pdfrust-settings"))
            .frame(crate::toolkit::dialog_frame(ctx))
            .backdrop_color(egui::Color32::from_black_alpha(110))
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 6.0;
                // Sticky header with title and close button.
                crate::a11y::dialog_title(ui, T::Title.get());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(T::Title.get()).font(crate::theme::semibold(crate::theme::DISPLAY)).color(TEXT_STRONG)).selectable(false),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::motion::icon_btn(ui, crate::icons::Icon::Close, Vec2::splat(28.0), false, T::Close.get()).clicked() {
                            close = true;
                        }
                    });
                });
                let sep = ui.allocate_exact_size(Vec2::new(width, 1.0), egui::Sense::hover()).0;
                ui.painter().rect_filled(sep, egui::CornerRadius::ZERO, *CHROME_EDGE);
                ui.add_space(4.0);

                if let Some(c) = self.confirm {
                    self.confirm_panel(ui, c, &mut changes);
                    return;
                }

                let tabs = [(0, T::SectionInterface.get()), (1, T::Documents.get()), (2, T::Files.get()), (3, T::Advanced.get())];
                if let Some(page) = crate::motion::segmented_pill(ui, "categories", self.page, &tabs) {
                    self.page = page;
                }
                ui.add_space(3.);
                ui.allocate_ui_with_layout(Vec2::new(width, body_max_h), Layout::top_down(Align::Min), |ui| {
                    let fade = crate::motion::fade_in(ui, Id::unique(("settings-category", self.page)));
                    ui.multiply_opacity(fade);
                    crate::toolkit::scroll(ui, ("preferences", self.page), body_max_h, |ui| {
                        ui.set_width((width - 12.).max(240.));
                        self.body(ui, &s, api, &mut changes);
                        ui.add_space(6.);
                    });
                });
                ui.add_space(6.0);
                let sep2 = ui.allocate_exact_size(Vec2::new(width, 1.0), egui::Sense::hover()).0;
                ui.painter().rect_filled(sep2, egui::CornerRadius::ZERO, *CHROME_EDGE);
                ui.add_space(8.0);

                // Sticky footer.
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
                    if crate::toolkit::primary(ui, T::Close.get()).clicked() {
                        close = true;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let differs = !s.is_default() || api.is_some();
                        if ui.add_enabled(differs, Button::new(T::Reset.get()).min_size(Vec2::new(0.0, 30.0))).clicked() {
                            changes.push(Change::Reset);
                        }
                    });
                });
            });
        if r.should_close() {
            if self.confirm.is_some() {
                self.confirm = None;
            } else {
                close = true;
            }
        }
        for c in changes {
            match c {
                Change::GraphicsApi(a) => self.api = Some(a),
                Change::Reset => self.api = Some(None),
                _ => {}
            }
            actions.push(UiAction::Settings(c));
        }
        if close {
            self.close();
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, s: &Settings, api: Option<Backends>, changes: &mut Vec<Change>) {
        match self.page {
            0 => {
                section(ui, T::SectionInterface.get());
                grid(ui, "settings-interface", |ui| {
                    label(ui, T::Language.get());
                    let opts = [(None, T::Automatic.get()), (Some(Lang::En), Lang::En.native_name()), (Some(Lang::Hr), Lang::Hr.native_name())];
                    if let Some(v) = segmented(ui, s.language, &opts) {
                        changes.push(Change::Language(v));
                    }
                    ui.end_row();
                    label(ui, T::Theme.get());
                    let opts = [
                        (ThemeMode::System, T::ThemeSystem.get()),
                        (ThemeMode::Light, T::ThemeLight.get()),
                        (ThemeMode::Dark, T::ThemeDark.get()),
                    ];
                    if let Some(v) = segmented(ui, s.theme, &opts) {
                        changes.push(Change::Theme(v));
                    }
                    ui.end_row();
                });
                if s.language.is_none() {
                    hint(ui, &T::LanguageAutoHint.fill(&[&crate::l10n::system_lang().native_name()]));
                }
                // Interface size, High Contrast pages (`a11y.rs`).
                crate::a11y::settings_section(ui);
            }
            1 => {
                section(ui, T::SectionDocuments.get());
                grid(ui, "settings-documents", |ui| {
                    label(ui, T::Layout.get());
                    let opts = [
                        (PageMode::Single, T::LayoutOne.get()),
                        (PageMode::Two, T::LayoutTwo.get()),
                        (PageMode::TwoCover, T::LayoutCover.get()),
                    ];
                    if let Some(v) = segmented(ui, s.layout, &opts) {
                        changes.push(Change::Layout(v));
                    }
                    ui.end_row();
                    label(ui, T::Zoom.get());
                    let hundred = crate::l10n::percent(100.0);
                    let opts = [
                        (DefaultZoom::FitWidth, T::ZoomWidth.get()),
                        (DefaultZoom::FitPage, T::ZoomPage.get()),
                        (DefaultZoom::Actual, hundred.as_str()),
                    ];
                    if let Some(v) = segmented(ui, s.zoom, &opts) {
                        changes.push(Change::Zoom(v));
                    }
                    ui.end_row();
                });
                ui.add_space(2.0);
                ui.add_enabled_ui(s.remember_recent, |ui| {
                    let mut restore = s.restore_position && s.remember_recent;
                    if crate::motion::switch(ui, &mut restore, T::Restore.get()).changed() {
                        changes.push(Change::RestorePosition(restore));
                    }
                });
                // On startup: open nothing / reopen the last session (`session.rs`).
                crate::session::settings_section(ui);
                let mut honour = s.honour_open_view;
                let r = crate::motion::switch(ui, &mut honour, crate::docextras::T::HonourView.get())
                    .on_hover_text(crate::docextras::T::HonourViewHint.get());
                if r.changed() {
                    changes.push(Change::HonourOpenView(honour));
                }
                // The annotation tools: the author name (`annot_props.rs`).
                crate::annot_props::settings_section(ui);
            }
            2 => {
                section(ui, T::SectionStorage.get());
                let mut recent = s.remember_recent;
                if crate::motion::switch(ui, &mut recent, T::Recent.get()).changed() {
                    if recent {
                        changes.push(Change::RememberRecent(true));
                    } else {
                        self.confirm = Some(Confirm::Recent);
                    }
                }
                let mut previews = s.keep_previews;
                if crate::motion::switch(ui, &mut previews, T::Previews.get()).changed() {
                    if previews {
                        changes.push(Change::KeepPreviews(true));
                    } else {
                        self.confirm = Some(Confirm::Previews);
                    }
                }
                hint(ui, T::PreviewsHint.get());
                // Update checks (`updater_ui.rs`; off by default).
                crate::updater_ui::settings_section(ui);
            }
            _ => {
                section(ui, T::SectionGraphics.get());
                let mut thin = s.enhance_thin_lines;
                if crate::motion::switch(ui, &mut thin, T::ThinLines.get()).changed() {
                    changes.push(Change::EnhanceThinLines(thin));
                }
                hint(ui, T::ThinLinesHint.get());
                grid(ui, "settings-overprint", |ui| {
                    use pdfrust_scene::OverprintPreview as O;
                    label(ui, T::Overprint.get());
                    let opts = [(O::Never, T::OverprintNever.get()), (O::PdfX, T::OverprintPdfX.get()), (O::Always, T::OverprintAlways.get())];
                    if let Some(v) = segmented(ui, s.overprint, &opts) {
                        changes.push(Change::Overprint(v));
                    }
                    ui.end_row();
                });
                hint(ui, T::OverprintHint.get());
                grid(ui, "settings-graphics", |ui| {
                    label(ui, T::Api.get());
                    let opts = [
                        (None, T::Automatic.get()),
                        (Some(Backends::DX12), crate::startup::pretty(Backends::DX12)),
                        (Some(Backends::VULKAN), crate::startup::pretty(Backends::VULKAN)),
                    ];
                    if let Some(v) = segmented(ui, api, &opts) {
                        changes.push(Change::GraphicsApi(v));
                    }
                    ui.end_row();
                });
                hint(ui, T::ApiHint.get());
                // Digital signatures: revocation, online checks, trust sources, the
                // time-stamping authority (a dialog of its own, `trust_settings.rs`).
                section(ui, crate::trust_settings::T::Title.get());
                if ui.button(crate::trust_settings::T::Open.get()).clicked() {
                    crate::sign_dialog::request(crate::sign_dialog::Request::Trust);
                    self.close();
                }
            }
        }
    }

    fn confirm_panel(&mut self, ui: &mut egui::Ui, c: Confirm, changes: &mut Vec<Change>) {
        let (title, body, ok, change) = match c {
            Confirm::Recent => (T::ConfirmRecentTitle, T::ConfirmRecentBody, T::ConfirmRecentOk, Change::RememberRecent(false)),
            Confirm::Previews => (T::ConfirmPreviewsTitle, T::ConfirmPreviewsBody, T::ConfirmPreviewsOk, Change::KeepPreviews(false)),
        };
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(title.get()).size(crate::theme::BODY).color(TEXT)).selectable(false));
        ui.add(egui::Label::new(RichText::new(body.get()).color(TEXT_DIM)).selectable(false).wrap());
        ui.add_space(14.0);
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
            let b = Button::new(RichText::new(ok.get()).font(crate::theme::semibold(crate::theme::BODY)).color(ON_ACCENT_FILL))
                .fill(*DANGER_FILL)
                .stroke(Stroke::NONE)
                .corner_radius(egui::CornerRadius::same(RADIUS))
                .min_size(Vec2::new(72.0, 30.0));
            if ui.add(b).clicked() {
                changes.push(change);
                self.confirm = None;
            }
            if ui.add(Button::new(T::Cancel.get()).min_size(Vec2::new(0.0, 30.0))).clicked() {
                self.confirm = None;
            }
        });
    }
}

pub(crate) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.add(egui::Label::new(RichText::new(title).font(crate::theme::semibold(crate::theme::SUBTITLE)).color(TEXT_STRONG)).selectable(false));
    ui.add_space(3.0);
}

fn grid(ui: &mut egui::Ui, id: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).min_col_width(146.0).spacing([14.0, 9.0]).show(ui, body);
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(TEXT)).selectable(false));
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false).wrap());
}

/// A segmented pill selector; returns the option clicked if it changed.
fn segmented<V: PartialEq + Copy>(ui: &mut egui::Ui, current: V, options: &[(V, &str)]) -> Option<V> {
    let salt = options.first().map_or("seg", |o| o.1);
    crate::motion::segmented_pill(ui, salt, current, options)
}

/// What the dialog needs to show the settings in both languages (tests).
#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_and_closing() {
        let mut d = SettingsDialog::default();
        d.toggle();
        assert!(d.open);
        d.confirm = Some(Confirm::Recent);
        d.toggle();
        assert!(!d.open && d.confirm.is_none(), "closing forgets a pending question");
    }
}
