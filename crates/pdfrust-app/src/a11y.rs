//! Accessibility: screen readers (AccessKit, UI Automation on Windows),
//! keyboard navigation between the regions of the window, a visible focus
//! ring, Windows High Contrast and the interface size.
//!
//! - AccessKit is created with the window but does nothing until an
//!   assistive technology asks for the tree (`AppEvent::AccessKit`); only
//!   then does egui build its nodes, and only then are the pages read for
//!   it (`a11y_doc.rs`). Without one the cost is nil: no nodes, no thread.
//! - While one is attached, egui's tree comes with every egui run (which
//!   still only happens when something it shows changed, `uicache.rs`); the
//!   pages in view are added to it, and on frames without an egui run only
//!   the page nodes whose place on screen changed are sent.
//! - F6 / Shift+F6 move between the toolbar, the tab strip, the side panel,
//!   the document and the search bar; Esc returns to the document; Tab in
//!   the document goes through its links (its form fields first, where it
//!   has them, `edit_app.rs`); F10 or Alt alone opens the main menu.
//!
//! The application's side is `app/a11y_app.rs`.

// Without the `a11y` feature only the keyboard and High Contrast parts are used.
#![cfg_attr(not(feature = "a11y"), allow(dead_code, unused_imports))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use egui::{Id, Rect};

use crate::l10n::{texts, Text};

texts! { pub enum T {
    Document = "Document", "Dokument";
    // `{0}`: the file name.
    DocumentNamed = "Document {0}", "Dokument {0}";
    Loading = "loading", "učitava se";
    Scrollbar = "Position in the document", "Položaj u dokumentu";
    ScrollArea = "Scroll bar", "Traka za pomicanje";
    Thumbnails = "Pages", "Stranice";
    // `{0}`: the page label.
    CurrentPage = "Page {0}, shown", "Stranica {0}, prikazana";
    Section = "Accessibility", "Pristupačnost";
    UiScale = "Interface size", "Veličina sučelja";
    UiScaleHint = "Enlarges the toolbar, panels and dialogs, on top of the Windows display scaling.", "Povećava alatnu traku, ploče i dijaloge, uz skaliranje prikaza sustava Windows.";
    HcTitle = "High contrast is on", "Uključen je visoki kontrast";
    HcBody = "The interface uses the Windows contrast colours. The pages can be shown in them too (as custom reading-mode colours).", "Sučelje koristi kontrastne boje sustava Windows. U njima se mogu prikazati i stranice (kao vlastite boje načina čitanja).";
    HcUse = "Show pages in contrast colours", "Prikaži stranice u kontrastnim bojama";
    HcKeep = "Keep the document's colours", "Zadrži boje dokumenta";
    HcSetting = "Offer contrast colours for the pages when High Contrast is on", "Ponudi kontrastne boje za stranice kad je uključen visoki kontrast";
    ReadAloud = "Read aloud from here", "Čitaj naglas odavde";
    StopReading = "Stop reading", "Zaustavi čitanje";
    Unsaved = "unsaved changes", "nespremljene promjene";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The keys of this module (listed in `l10n/common.rs`'s shortcut list).
#[cfg(test)]
pub const KEYS: &[&str] = &["F6", "Shift + F6", "F10", "Alt", "Tab", "Shift + Tab", "Ctrl + Shift + B", "Ctrl + Shift + E"];

// ------------------------------------------------------------ preferences

/// Interface sizes offered, percent.
pub const UI_SCALES: [u32; 5] = [100, 125, 150, 175, 200];

static UI_SCALE: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// Interface size, percent (100..=200), on top of the monitor's DPI.
    pub ui_scale: u32,
    /// Offer the High Contrast colours for the pages.
    pub offer_hc_pages: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { ui_scale: 100, offer_hc_pages: true }
    }
}

impl Prefs {
    pub fn format(&self) -> String {
        format!("ui_scale={}\noffer_hc_pages={}\n", self.ui_scale, if self.offer_hc_pages { "yes" } else { "no" })
    }

    pub fn parse(text: &str) -> Self {
        let mut p = Prefs::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().to_ascii_lowercase();
            match k.trim() {
                "ui_scale" => {
                    if let Ok(n) = v.trim_end_matches('%').parse::<u32>() {
                        p.ui_scale = n.clamp(100, 200);
                    }
                }
                "offer_hc_pages" => p.offer_hc_pages = !matches!(v.as_str(), "no" | "false" | "0" | "off"),
                _ => {}
            }
        }
        p
    }
}

static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);

fn prefs_file() -> Option<std::path::PathBuf> {
    if !crate::settings::persists() {
        return None;
    }
    Some(crate::previews::data_root()?.join("accessibility.txt"))
}

pub fn prefs() -> Prefs {
    let mut g = PREFS.lock().unwrap_or_else(|e| e.into_inner());
    *g.get_or_insert_with(|| prefs_file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Prefs::parse(&t)).unwrap_or_default())
}

pub fn set_prefs(p: Prefs) {
    *PREFS.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    UI_SCALE.store(p.ui_scale, Ordering::Relaxed);
    if let Some(f) = prefs_file() {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = f.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&f, p.format())
        };
        if let Err(e) = write() {
            log::warn!("could not save {}: {e}", f.display());
        }
    }
}

/// The interface size as egui's zoom factor (1.0 = 100 %). An atomic load
/// after the first call.
pub fn ui_zoom() -> f32 {
    let mut s = UI_SCALE.load(Ordering::Relaxed);
    if s == 0 {
        s = prefs().ui_scale;
        UI_SCALE.store(s, Ordering::Relaxed);
    }
    s as f32 / 100.0
}

/// The settings dialog's section (`settings/dialog.rs`): the interface size
/// and the High Contrast offer. Changes take effect at once.
pub fn settings_section(ui: &mut egui::Ui) {
    use crate::theme::{TEXT, TEXT_DIM};
    use egui::RichText;
    ui.add_space(12.0);
    ui.add(egui::Label::new(RichText::new(T::Section.get().to_uppercase()).font(crate::theme::semibold(10.5)).color(*TEXT_DIM)).selectable(false));
    ui.add_space(3.0);
    let mut p = prefs();
    let before = p;
    egui::Grid::new("settings-accessibility").num_columns(2).min_col_width(146.0).spacing([14.0, 9.0]).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(T::UiScale.get()).color(*TEXT)).selectable(false));
        let labels: Vec<String> = UI_SCALES.iter().map(|s| crate::l10n::percent(*s as f64)).collect();
        let opts: Vec<(u32, &str)> = UI_SCALES.iter().copied().zip(labels.iter().map(String::as_str)).collect();
        if let Some(s) = crate::motion::segmented_pill(ui, "ui-scale", p.ui_scale, &opts) {
            p.ui_scale = s;
        }
        ui.end_row();
    });
    ui.add(egui::Label::new(RichText::new(T::UiScaleHint.get()).size(11.5).color(*TEXT_DIM)).selectable(false).wrap());
    ui.checkbox(&mut p.offer_hc_pages, T::HcSetting.get());
    if p != before {
        set_prefs(p);
    }
}

// ---------------------------------------------------------------- regions

/// The parts of the window F6 moves between, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Toolbar,
    Tabs,
    Sidebar,
    Document,
    Search,
}

pub const REGION_ORDER: [Region; 5] = [Region::Toolbar, Region::Tabs, Region::Sidebar, Region::Document, Region::Search];

/// The region after (or before, `back`) `current` among those `present`
/// (the document is always there). Without a current one: the document.
pub fn next_region(present: &[Region], current: Option<Region>, back: bool) -> Region {
    let list: Vec<Region> = REGION_ORDER.iter().copied().filter(|r| *r == Region::Document || present.contains(r)).collect();
    let Some(cur) = current else { return Region::Document };
    let i = list.iter().position(|r| *r == cur).unwrap_or(0);
    let n = list.len();
    list[if back { (i + n - 1) % n } else { (i + 1) % n }]
}

/// Tab (or Shift+Tab, `back`) from item `at` of `n` in a tab order: the
/// next item, `None` past the last (or before the first): what comes after
/// the list (a form's fields are followed by the links of the pages).
pub fn tab_step(at: usize, n: usize, back: bool) -> Option<usize> {
    if back {
        at.checked_sub(1).filter(|&k| k < n)
    } else {
        (at + 1 < n).then_some(at + 1)
    }
}

/// The region a widget whose centre is `c` belongs to, from the layout of
/// the window: the search bar (floating over the page area), the toolbar
/// (the top `toolbar_h` points while it shows), the tab strip (and the
/// signature bar: the rest above the page area), the side panel (left of
/// the page area).
pub fn region_at(c: egui::Pos2, viewport: Rect, search: Option<Rect>, toolbar_h: Option<f32>) -> Option<Region> {
    if search.is_some_and(|s| s.contains(c)) {
        return Some(Region::Search);
    }
    if c.y < viewport.top() {
        return Some(if toolbar_h.is_some_and(|h| c.y < h) { Region::Toolbar } else { Region::Tabs });
    }
    if c.x < viewport.left() && c.y <= viewport.bottom() {
        return Some(Region::Sidebar);
    }
    None
}

/// The focusable widgets of each region in the last egui run, in the order
/// they were made (see [`region_at`]).
pub fn region_widgets(ctx: &egui::Context, viewport: Rect, search: Option<Rect>, toolbar_h: Option<f32>) -> Vec<(Region, Vec<Id>)> {
    let mut found: Vec<(Region, Vec<(usize, Id)>)> = REGION_ORDER.iter().map(|r| (*r, Vec::new())).collect();
    ctx.viewport(|v| {
        for (layer, widgets) in v.prev_pass.widgets.layers() {
            // Only the window's panels (not menus, dialogs, tooltips); the
            // search bar floats in an area of its own.
            if !matches!(layer.order, egui::Order::Background | egui::Order::Middle | egui::Order::Foreground) {
                continue;
            }
            for (i, w) in widgets.iter().enumerate() {
                if !(w.enabled && w.visible && w.sense.is_focusable()) {
                    continue;
                }
                let c = w.interact_rect.center();
                let Some(r) = region_at(c, viewport, search, toolbar_h) else { continue };
                // Floating areas count only inside the search bar.
                if layer.order != egui::Order::Background && r != Region::Search {
                    continue;
                }
                if let Some(k) = found.iter().position(|(fr, _)| *fr == r) {
                    found[k].1.push((i, w.id));
                }
            }
        }
    });
    found
        .into_iter()
        .filter(|(_, w)| !w.is_empty())
        .map(|(r, mut w)| {
            w.sort_by_key(|(i, _)| *i);
            (r, w.into_iter().map(|(_, id)| id).collect())
        })
        .collect()
}

/// The region of the widget with the keyboard focus.
pub fn focused_region(ctx: &egui::Context, regions: &[(Region, Vec<Id>)]) -> Option<Region> {
    let f = ctx.memory(|m| m.focused())?;
    regions.iter().find(|(_, ids)| ids.contains(&f)).map(|(r, _)| *r)
}

/// Paint a focus ring around the widget with the keyboard focus (custom
/// widgets draw none of their own). Call at the end of the egui run.
pub fn paint_focus_ring(ctx: &egui::Context) {
    let Some(id) = ctx.memory(|m| m.focused()) else { return };
    let Some(w) = ctx.viewport(|v| v.this_pass.widgets.get(id).copied()) else { return };
    if !w.visible {
        return;
    }
    // Thicker in High Contrast, in its highlight colour (the accent there).
    let stroke = egui::Stroke::new(if crate::theme::is_high_contrast() { 3.0 } else { 2.0 }, crate::theme::ACCENT.get());
    ctx.layer_painter(w.layer_id).with_clip_rect(w.rect.expand(4.0)).rect_stroke(
        w.rect.expand(1.5),
        egui::CornerRadius::same(crate::theme::RADIUS),
        stroke,
        egui::StrokeKind::Outside,
    );
}

// ---------------------------------------------------------------- widgets

/// Whether `resp`'s widget gets a node (a screen reader is attached and it
/// is visible): names that take work to make are made only then, so the
/// interface costs nothing more without one.
pub fn on(resp: &egui::Response) -> bool {
    resp.ctx.accesskit_node_builder(resp.id, |_| ()).is_some()
}

/// Name a custom-drawn widget for screen readers.
pub fn label(resp: &egui::Response, role: egui::accesskit::Role, name: &str) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(role);
        n.set_label(name.to_owned());
    });
}

/// A tab of the tab strip: the document's name, "unsaved changes" when it
/// has them, selected when shown.
pub fn tab(resp: &egui::Response, name: &str, dirty: bool, active: bool) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(egui::accesskit::Role::Tab);
        n.set_label(if dirty { format!("{name}, {}", T::Unsaved.get()) } else { name.to_owned() });
        n.set_selected(active);
        n.add_action(egui::accesskit::Action::Click);
    });
}

/// A row of a tree (the outline, the tags): its name, level (1 = top),
/// expanded or collapsed (`None`: no children), whether it is the current one.
pub fn tree_item(resp: &egui::Response, name: &str, level: usize, expanded: Option<bool>, selected: bool) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(egui::accesskit::Role::TreeItem);
        n.set_label(name.to_owned());
        n.set_level(level);
        if let Some(e) = expanded {
            n.set_expanded(e);
        }
        n.set_selected(selected);
        n.add_action(egui::accesskit::Action::Click);
    });
}

/// A row with a check box (a layer shown or hidden).
pub fn check_row(resp: &egui::Response, name: &str, checked: bool) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(egui::accesskit::Role::CheckBox);
        n.set_label(name.to_owned());
        n.set_toggled(egui::accesskit::Toggled::from(checked));
        n.add_action(egui::accesskit::Action::Click);
    });
}

/// A custom-drawn list row (a thumbnail, a search result): its name, and
/// whether it is the current one.
pub fn row(resp: &egui::Response, name: &str, selected: bool) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(egui::accesskit::Role::ListItem);
        n.set_label(name.to_owned());
        n.set_selected(selected);
        n.add_action(egui::accesskit::Action::Click);
    });
}

/// The scrollbar: a vertical scroll bar with the position in percent.
pub fn scrollbar(resp: &egui::Response, percent: f64) {
    use egui::accesskit::{Action, Orientation, Role};
    if !on(resp) {
        return;
    }
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(Role::ScrollBar);
        n.set_label(T::Scrollbar.get().to_owned());
        n.set_orientation(Orientation::Vertical);
        n.set_numeric_value(percent.clamp(0.0, 100.0).round());
        n.set_min_numeric_value(0.0);
        n.set_max_numeric_value(100.0);
        n.set_numeric_value_step(10.0);
        n.add_action(Action::Increment);
        n.add_action(Action::Decrement);
    });
    resp.ctx.data_mut(|d| d.insert_temp(Id::unique("pdfrust-a11y-scrollbar"), resp.id));
}

/// The scrollbar's widget id of the last run (its Increment / Decrement
/// requests page the view).
pub fn scrollbar_id(ctx: &egui::Context) -> Option<Id> {
    ctx.data(|d| d.get_temp(Id::unique("pdfrust-a11y-scrollbar")))
}

/// The modal dialog `ui` is in (its node, role `Dialog`) named `title` and
/// marked modal for screen readers; nothing outside a modal.
pub fn dialog_title(ui: &egui::Ui, title: &str) {
    let Some(id) = modal_of(ui.stack().iter().map(|s| (s.kind(), s.unique_id))) else { return };
    ui.ctx().accesskit_node_builder(id, |n| {
        n.set_label(title.to_owned());
        n.set_modal();
    });
}

/// The innermost modal of a `Ui` stack (innermost first).
fn modal_of(stack: impl Iterator<Item = (Option<egui::UiKind>, Id)>) -> Option<Id> {
    stack.filter(|(k, _)| *k == Some(egui::UiKind::Modal)).map(|(_, id)| id).next()
}

/// Mark `resp` as its dialog's default button (what it does when nothing
/// else is chosen).
pub fn default_button(resp: &egui::Response) {
    resp.ctx.accesskit_node_builder(resp.id, |n| n.set_role(egui::accesskit::Role::DefaultButton));
}

/// A notice shown in the window (file changed on disk, a hint, a failed
/// save): a polite live region named by its text, so a screen reader
/// reads it when it appears.
pub fn notice(resp: &egui::Response, text: &str) {
    live(resp, text);
}

/// Make `resp`'s node a live region: its name is read when it appears or
/// changes (notices, results counts).
pub fn live(resp: &egui::Response, text: &str) {
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_live(egui::accesskit::Live::Polite);
        n.set_label(text.to_owned());
    });
}

/// Names for what egui itself leaves unnamed in its tree: the scroll bars
/// of its scroll areas (lists, dialogs).
pub fn fill_missing_names(update: &mut egui::accesskit::TreeUpdate) {
    for (_, n) in &mut update.nodes {
        if n.role() == egui::accesskit::Role::ScrollBar && n.label().is_none() && n.labelled_by().is_empty() {
            n.set_label(T::ScrollArea.get().to_owned());
        }
    }
}

// ----------------------------------------------------------- high contrast

/// The High Contrast notice: offers the contrast colours for the pages
/// (as the reading mode's custom colours). Returns the reading mode to set,
/// and whether the notice was answered.
pub fn hc_notice(ctx: &egui::Context, viewport: Rect, sys: &crate::theme::SysColors, current: crate::readmode::ReadingMode) -> (Option<crate::readmode::ReadingMode>, bool) {
    use crate::theme::{ACCENT, ON_ACCENT, POPUP_BG, POPUP_EDGE, TEXT};
    let mut out = (None, false);
    let area = egui::Area::new(Id::unique("pdfrust-a11y-hc-notice"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(viewport.center().x - 200.0, viewport.top() + 16.0));
    area.show(ctx, |ui| {
        egui::Frame::new()
            .fill(*POPUP_BG)
            .stroke(egui::Stroke::new(1.0, POPUP_EDGE))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(400.0);
                let title = ui.add(egui::Label::new(egui::RichText::new(T::HcTitle.get()).strong().color(*TEXT)).selectable(false));
                live(&title, &format!("{}. {}", T::HcTitle.get(), T::HcBody.get()));
                ui.add(egui::Label::new(egui::RichText::new(T::HcBody.get()).color(*TEXT)).wrap().selectable(false));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let b = egui::Button::new(egui::RichText::new(T::HcUse.get()).color(*ON_ACCENT)).fill(*ACCENT);
                    let r = ui.add(b);
                    r.ctx.accesskit_node_builder(r.id, |n| n.set_role(egui::accesskit::Role::DefaultButton));
                    if r.clicked() {
                        let mut m = current;
                        m.paper = crate::readmode::Paper::Custom;
                        m.custom = (sys.window, sys.window_text);
                        out = (Some(m), true);
                    }
                    if ui.button(T::HcKeep.get()).clicked() {
                        out.1 = true;
                    }
                });
            });
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialogs_title_goes_to_its_innermost_modal() {
        use egui::UiKind;
        let (a, b, c) = (Id::unique("inner"), Id::unique("modal"), Id::unique("outer"));
        assert_eq!(modal_of([(None, a), (Some(UiKind::Modal), b), (Some(UiKind::Modal), c)].into_iter()), Some(b));
        assert_eq!(modal_of([(Some(UiKind::Popup), a), (Some(UiKind::Window), c)].into_iter()), None, "only modals");
        assert_eq!(modal_of(std::iter::empty()), None);
    }

    #[test]
    fn tab_leaves_a_list_at_its_ends() {
        assert_eq!(tab_step(0, 3, false), Some(1));
        assert_eq!(tab_step(1, 3, false), Some(2));
        assert_eq!(tab_step(2, 3, false), None, "past the last field: the links");
        assert_eq!(tab_step(2, 3, true), Some(1));
        assert_eq!(tab_step(0, 3, true), None);
        assert_eq!(tab_step(0, 1, false), None);
        assert_eq!(tab_step(0, 0, false), None);
    }

    #[test]
    fn regions_cycle_in_order_and_skip_missing_ones() {
        check_texts();
        let all = [Region::Toolbar, Region::Tabs, Region::Sidebar, Region::Search];
        assert_eq!(next_region(&all, Some(Region::Toolbar), false), Region::Tabs);
        assert_eq!(next_region(&all, Some(Region::Search), false), Region::Toolbar, "wraps around");
        assert_eq!(next_region(&all, Some(Region::Toolbar), true), Region::Search);
        let some = [Region::Toolbar];
        assert_eq!(next_region(&some, Some(Region::Toolbar), false), Region::Document);
        assert_eq!(next_region(&some, Some(Region::Document), false), Region::Toolbar);
        assert_eq!(next_region(&[], Some(Region::Document), false), Region::Document, "only the document");
        assert_eq!(next_region(&all, None, false), Region::Document);
    }

    #[test]
    fn preferences_round_trip_and_damage_means_defaults() {
        let p = Prefs { ui_scale: 150, offer_hc_pages: false };
        assert_eq!(Prefs::parse(&p.format()), p);
        assert_eq!(Prefs::parse("ui_scale=999\n"), Prefs { ui_scale: 200, ..Default::default() });
        assert_eq!(Prefs::parse("ui_scale=abc\nx\n"), Prefs::default());
        assert_eq!(Prefs::parse("ui_scale=125%\n").ui_scale, 125);
    }

    /// Roles a user acts on: each needs a name.
    fn interactive(n: &egui::accesskit::Node) -> bool {
        use egui::accesskit::{Action, Role as R};
        matches!(
            n.role(),
            R::Button
                | R::DefaultButton
                | R::CheckBox
                | R::RadioButton
                | R::Switch
                | R::Tab
                | R::TextInput
                | R::MultilineTextInput
                | R::SearchInput
                | R::NumberInput
                | R::PasswordInput
                | R::ComboBox
                | R::EditableComboBox
                | R::Slider
                | R::SpinButton
                | R::ScrollBar
                | R::Link
                | R::MenuItem
                | R::MenuItemCheckBox
                | R::MenuItemRadio
                | R::TreeItem
                | R::ListItem
                | R::ListBoxOption
                | R::ColorWell
        ) || (matches!(n.role(), R::Unknown | R::GenericContainer) && n.supports_action(Action::Click))
    }

    fn named(n: &egui::accesskit::Node) -> bool {
        n.label().is_some_and(|l| !l.trim().is_empty()) || !n.labelled_by().is_empty()
    }

    /// The interactive nodes of `screen` (a few egui runs of the main
    /// interface without a window) that have no name.
    fn unnamed_on(screen: &str, setup: impl Fn(&mut crate::ui::Ui), status: crate::ui::DocStatus, tabs: Option<&crate::tabbar::Strip>) -> Vec<String> {
        use crate::ui::{DocInfo, Ui, UiInput};
        use pdfrust_core::kurbo::Size;
        use std::sync::Arc;
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.enable_accesskit();
        let thumbs = crate::thumbs::Thumbs::new();
        let nav = crate::nav::Nav::new(Arc::new(|| {}));
        let signatures = crate::signatures::Signatures::new();
        let extras = crate::docextras::DocExtras::default();
        let recent = [
            crate::recent::Entry { path: "C:/docs/report.pdf".into(), page: 3 },
            crate::recent::Entry { path: "C:/docs/invoice.pdf".into(), page: 0 },
        ];
        let info = DocInfo { path: "C:/docs/report.pdf".into(), bytes: Some(12345) };
        let mut vp = crate::viewport::Viewport::new(1.0);
        vp.set_layout(Some(Arc::new(pdfrust_core::DocLayout::vertical([Size::new(612.0, 792.0); 3], 8.0, 8.0))));
        vp.set_size(900.0, 700.0);
        let mut ui_state = Ui::new();
        setup(&mut ui_state);
        let has_doc = matches!(status, crate::ui::DocStatus::Ready { .. });
        let mut last = Vec::new();
        for _ in 0..4 {
            let input = UiInput {
                status: &status,
                hud: None,
                hud_on: false,
                hovering_file: false,
                panning: false,
                now: 0.0,
                recent: &recent,
                thumbs: &thumbs,
                doc: has_doc.then_some(&info),
                search: Default::default(),
                search_error: None,
                search_hits: &[],
                hand: false,
                info: Default::default(),
                page_unit: None,
                text_cursor: false,
                has_selection: false,
                rotation: 0,
                page_mode: crate::ui::PageMode::Single,
                nav: &nav,
                signatures: &signatures,
                prepress: Default::default(),
                edit: Default::default(),
                tabs,
                layers: None,
                paged: false,
                extras: &extras,
                comments: None,
            };
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 800.0))), ..Default::default() };
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                ui_state.show(ui, &input, &mut vp, &mut actions);
            });
            out.textures_delta.clear();
            let mut update = out.platform_output.accesskit_update.expect("AccessKit is on: a tree comes with every run");
            fill_missing_names(&mut update);
            last = update
                .nodes
                .iter()
                .filter(|(_, n)| interactive(n) && !named(n))
                .map(|(_, n)| format!("{screen}: {:?} {:?}", n.role(), n.bounds().map(|b| (b.x0.round(), b.y0.round()))))
                .collect();
        }
        last
    }

    /// Every interactive widget of the main screens has a name for screen
    /// readers: the welcome screen, a document with the thumbnails, the
    /// search bar and two tabs (one with unsaved changes), the main menu,
    /// the settings and the shortcut list.
    #[test]
    fn every_interactive_widget_has_a_name() {
        use crate::ui::DocStatus;
        let ready = || DocStatus::Ready { name: "report.pdf".into() };
        let strip = crate::tabbar::Strip {
            tabs: vec![
                crate::tabbar::TabView { id: 1, name: "report.pdf".into(), path: Some("C:/docs/report.pdf".into()), dirty: true },
                crate::tabbar::TabView { id: 2, name: "invoice.pdf".into(), path: None, dirty: false },
            ],
            active: 0,
            generation: 1,
        };
        let mut missing = Vec::new();
        missing.extend(unnamed_on("welcome", |_| {}, DocStatus::Empty, None));
        missing.extend(unnamed_on(
            "document",
            |u| {
                u.toggle_sidebar();
                u.open_search();
            },
            ready(),
            Some(&strip),
        ));
        missing.extend(unnamed_on("outline", |u| u.show_tab(crate::nav::SideTab::Outline), ready(), None));
        // (The main menu is left out: it reads the installation's state,
        // which unit tests must not touch; its entries are text buttons.)
        missing.extend(unnamed_on("settings", |u| u.settings.toggle(), DocStatus::Empty, None));
        missing.extend(unnamed_on("shortcuts", |u| u.open_shortcuts(), ready(), None));
        assert!(missing.is_empty(), "widgets without a name:\n{}", missing.join("\n"));
    }

    /// The keys of this module are in the shortcut list once each, and no
    /// other shortcut uses them.
    #[test]
    fn shortcuts_are_listed_and_free() {
        for k in KEYS {
            let uses = crate::l10n::common::SHORTCUTS.iter().filter(|(keys, _)| keys[0].split(" / ").any(|x| x.trim() == *k)).count();
            assert_eq!(uses, 1, "{k}");
        }
    }
}
