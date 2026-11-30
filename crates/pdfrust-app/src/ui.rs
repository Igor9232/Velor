//! egui user interface: unified modern header, contextual
//! ribbon tabs, collapsible icon rail & navigation sidebar, bottom status bar
//! with zoom slider, welcome dashboard, search bar, menus, dialogs, and HUD.

use std::fmt::Write as _;
use std::path::PathBuf;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Popup, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, TextEdit, UiBuilder, Vec2,
};
use pdfrust_render::FrameStats;

use crate::icons::{self, Icon};
use crate::l10n::common::{N, SHORTCUTS, T};
use crate::l10n::{Plural, Text};
use crate::motion;
use crate::recent::Entry;
use crate::theme::{
    ACCENT, ACCENT_SOFT, CARD_BG, CARD_EDGE, CHROME_BG, CHROME_EDGE, DANGER, DROP_FILL, HOVER, HOVER_EDGE, PAGE_EDGE,
    PLACEHOLDER, POPUP_BG, POPUP_EDGE, PRESSED, RADIUS, RADIUS_LG, RADIUS_SM, RAIL_W, RIBBON_H, SIDEBAR_W, STATUSBAR_H,
    SUB_RIBBON_H, SURFACE_BG, TEXT, TEXT_DIM, TEXT_DISABLED, TEXT_STRONG, THUMB_DRAGGED, THUMB_HOVERED, THUMB_IDLE,
    TOOLBAR_H,
};
use crate::thumbs::Thumbs;
use crate::viewport::{Fit, Viewport};

pub use crate::theme::{CANVAS_BG as SCROLLBAR_BG, SCROLLBAR_W};

/// How pages are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageMode {
    /// One page per row.
    #[default]
    Single,
    /// Two pages side by side: 1-2, 3-4, ...
    Two,
    /// Two pages side by side after a cover page alone: 1, 2-3, 4-5, ...
    TwoCover,
}

impl PageMode {
    pub fn name(self) -> &'static str {
        match self {
            PageMode::Single => "single",
            PageMode::Two => "two",
            PageMode::TwoCover => "cover",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "single" | "one" => Some(PageMode::Single),
            "two" => Some(PageMode::Two),
            "cover" => Some(PageMode::TwoCover),
            _ => None,
        }
    }
}

/// Top-level logical workspace mode tabs (ribbon organization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RibbonTab {
    #[default]
    Home,
    Annotate,
    Edit,
    Page,
    Tools,
}

impl RibbonTab {
    const ALL: [RibbonTab; 5] = [RibbonTab::Home, RibbonTab::Annotate, RibbonTab::Edit, RibbonTab::Page, RibbonTab::Tools];

    fn label(self) -> &'static str {
        match self {
            RibbonTab::Home => T::TabHome.get(),
            RibbonTab::Annotate => T::TabAnnotate.get(),
            RibbonTab::Edit => T::TabEdit.get(),
            RibbonTab::Page => T::TabPage.get(),
            RibbonTab::Tools => T::TabTools.get(),
        }
    }
}

/// What the document area currently shows.
#[derive(Debug, Clone)]
pub enum DocStatus {
    Empty,
    Loading { name: String },
    Ready { name: String },
    Error { name: String, message: String },
}

pub struct HudInfo<'a> {
    pub cpu_avg_ms: f32,
    pub cpu_max_ms: f32,
    pub interval_avg_ms: f32,
    pub interval_max_ms: f32,
    pub samples: usize,
    pub stats: FrameStats,
    pub adapter: &'a str,
    pub present_mode: &'a str,
    pub frames_drawn: u64,
    pub viewport_px: (u32, u32),
}

/// The shown document's file, for the properties dialog.
#[derive(Debug, Clone)]
pub struct DocInfo {
    pub path: PathBuf,
    pub bytes: Option<u64>,
}

/// Everything the interface shows that it does not own.
pub struct UiInput<'a> {
    pub status: &'a DocStatus,
    pub hud: Option<&'a HudInfo<'a>>,
    pub hud_on: bool,
    pub hovering_file: bool,
    pub panning: bool,
    pub now: f64,
    pub recent: &'a [Entry],
    pub thumbs: &'a Thumbs,
    pub doc: Option<&'a DocInfo>,
    pub search: crate::search::Status,
    /// Why the search text cannot be searched for (an invalid expression).
    pub search_error: Option<&'a str>,
    /// The results, in document order (for the list of results).
    pub search_hits: &'a [crate::search::Hit],
    /// The hand tool is on (else the selection tool).
    pub hand: bool,
    /// Version, encryption, permissions ... of the shown document.
    pub info: crate::docinfo::DocProps,
    /// `/UserUnit` of the page in view.
    pub page_unit: Option<f64>,
    /// The pointer is over text of a page.
    pub text_cursor: bool,
    pub has_selection: bool,
    /// View rotation, degrees clockwise.
    pub rotation: u32,
    pub page_mode: PageMode,
    /// Outline, links and their dialogs (`nav.rs`).
    pub nav: &'a crate::nav::Nav,
    /// The shown document's digital signatures.
    pub signatures: &'a crate::signatures::Signatures,
    /// Which print production tools are on (the menu's check marks).
    pub prepress: crate::prepress::MenuState,
    /// Editing (annotations, forms, saving).
    pub edit: crate::edit::UiState,
    /// The tab strip (`tabbar.rs`), only while two or more documents are open.
    pub tabs: Option<&'a crate::tabbar::Strip>,
    /// The layers tab (`layers_panel.rs`); `None`: the document has none.
    pub layers: Option<&'a crate::layers_panel::Panel>,
    /// Page by page (the layout menu's check mark).
    pub paged: bool,
    /// Attachments, properties, labels, destinations, tags (`docextras.rs`).
    pub extras: &'a crate::docextras::DocExtras,
    /// The Comments tab (`comments_panel.rs`), made only while it shows.
    pub comments: Option<std::sync::Arc<crate::comments_panel::CommentsData>>,
}

/// Things the interface asks the application to do.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    OpenDialog,
    OpenPath(PathBuf),
    /// The tab strip (`tabbar.rs`).
    Tab(crate::tabbar::TabAction),
    ClearRecent,
    ToggleFullscreen,
    ToggleHud,
    /// Read aloud from the page in view (`true`) or stop reading.
    ReadAloud(bool),
    /// The search text changed (empty: nothing to look for).
    Search(String),
    SearchNext,
    SearchPrev,
    /// The search bar was closed.
    SearchClosed,
    /// Copy the selected text.
    Copy,
    SelectAll,
    /// Turn the view a quarter clockwise (`true`) or counter-clockwise.
    Rotate(bool),
    SetPageMode(PageMode),
    /// Open the dialog of a page tool (`pagetools.rs`).
    PageTool(crate::pagetools::Tool),
    /// Outline, links, history and the password dialog (`nav.rs`).
    Nav(crate::nav::NavAction),
    /// A print production tool (see `prepress.rs`).
    Prepress(crate::prepress::Action),
    /// Open the print dialog.
    Print,
    /// Annotating, filling in, saving (see `edit_app.rs`).
    Edit(crate::edit::EditAction),
    /// A change in the settings dialog (`settings/`).
    Settings(crate::settings::Change),
    /// Open the shown file again from disk (F5).
    Reload,
    /// The hand tool (`true`) or the selection tool.
    SetHand(bool),
    /// A search result chosen in the list (index in document order).
    SearchSelect(usize),
    /// The answer to "this file was changed by another program".
    FileNotice(crate::filewatch::NoticeAction),
    /// A change in the layers tab (`layers_panel.rs`, `app/views.rs`).
    Layers(crate::layers_panel::Action),
    /// Fit the content of the pages in view to the width (Ctrl+3).
    FitVisible,
    /// Page by page (`true`) or continuous (Ctrl+7).
    SetPaged(bool),
    /// Attachments, destinations, tags, document prompts (`docextras.rs`).
    Extras(crate::docextras::Action),
    /// Text recognition (`ocr_ui.rs`, `app/ocr.rs`).
    Ocr(crate::ocr_ui::Action),
    /// Presentation, view tools, search scopes, tabs (`workflow.rs`).
    Workflow(crate::workflow::Action),
    /// Open or close the command palette (`command_palette.rs`, Ctrl+K).
    OpenPalette,
}

/// Scrollbar geometry, for the app to paint it (see `overlay.rs`) or to
/// notice when egui's painted thumb moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollbarOut {
    /// Whole scrollbar panel (background), points.
    pub panel: Rect,
    /// Track the thumb moves in, points.
    pub track: Rect,
    /// Thumb colour (idle / hovered / dragged).
    pub thumb_color: Color32,
}

#[derive(Debug, Clone, Copy)]
pub struct UiOutput {
    /// Area left for the pages, in egui points.
    pub viewport_rect: Rect,
    /// Present while a document is shown.
    pub scrollbar: Option<ScrollbarOut>,
    /// The search bar, which floats over the page area (points).
    pub search_bar: Option<Rect>,
    /// Bottom Y coordinate of the top toolbar + ribbon + sub-ribbon region,
    /// used by `a11y::region_widgets` to separate Toolbar from Tabs.
    pub toolbar_bottom: f32,
}

impl Default for UiOutput {
    fn default() -> Self {
        Self { viewport_rect: Rect::NOTHING, scrollbar: None, search_bar: None, toolbar_bottom: 0.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Shortcuts,
    Properties,
}

pub struct Ui {
    /// `--menu`: a menu to open on the next run ("main", "main-view": the
    /// main menu with View open, "zoom").
    pub open_menu: Option<&'static str>,
    page_text: String,
    /// Value `page_text` shows (`None` inside: no document); `None` when
    /// the text may hold the user's edits.
    page_text_for: Option<Option<usize>>,
    zoom_text: String,
    /// `zoom_relative().to_bits()` that `zoom_text` shows.
    zoom_text_for: Option<u64>,
    count_text: String,
    count_text_for: Option<Option<usize>>,
    hud_text: String,
    /// Grab offset (points from the thumb top) while dragging the scrollbar.
    scrollbar_grab: Option<f32>,
    /// egui paints the scrollbar background and thumb (fallback without
    /// immediates, and `--egui-every-frame`); otherwise the app does.
    paint_scrollbar: bool,

    sidebar: bool,
    /// Tab of the side panel: thumbnails, outline, comments, ...
    side_tab: crate::nav::SideTab,
    toolbar: bool,
    /// Active ribbon mode tab (Home / Annotate / Edit / Page / Tools).
    ribbon_tab: RibbonTab,
    /// Whether the contextual ribbon strip is expanded.
    ribbon_open: bool,
    /// Last seen `inp.edit.strip` so toggling Annotate switches to the Annotate tab.
    last_edit_strip: bool,
    dialog: Option<Dialog>,
    /// Give the page field the keyboard focus on the next run.
    focus_page: bool,
    /// Thumbnail rows in view on the last run (start, end).
    thumb_rows: (usize, usize),
    /// Current page the thumbnail list last reacted to.
    thumb_follow: Option<usize>,
    /// Height of the thumbnail box for the shown document (its layout's
    /// address, the height).
    thumb_box_h: Option<(usize, f32)>,

    search_open: bool,
    search_text: String,
    /// Match case, whole word, ignore diacritics, regular expression.
    search_opts: pdfrust_scene::SearchOptions,
    /// Runs left in which the search field asks for the keyboard focus.
    focus_search: u8,
    /// Install, default app and About dialogs (`install/dialogs.rs`).
    install: crate::install::dialogs::Dialogs,
    /// Signature bar and details dialog.
    pub signatures: crate::signatures::SigUi,
    /// The settings dialog.
    pub settings: crate::settings::dialog::SettingsDialog,
    /// `theme::generation` the cached texts were made for.
    appearance: u64,
}

/// Size and travel of the scrollbar thumb, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThumbLayout {
    pub thumb_h: f64,
    /// Track length the thumb top can travel.
    pub free: f64,
    pub y_min: f64,
    pub y_max: f64,
}

/// Thumb corner radius, points.
pub const THUMB_RADIUS: f32 = 4.0;

impl ThumbLayout {
    /// `None` when there is nothing to scroll or the track is too short.
    pub fn new(track_h: f64, (y_min, y_max): (f64, f64), view_h: f64) -> Option<Self> {
        let total = (y_max - y_min) + view_h;
        if y_max <= y_min || total <= 0.0 || track_h < 8.0 {
            return None;
        }
        let thumb_h = (track_h * view_h / total).clamp(24.0_f64.min(track_h), track_h);
        Some(Self { thumb_h, free: track_h - thumb_h, y_min, y_max })
    }

    pub fn for_viewport(track: Rect, vp: &Viewport) -> Option<Self> {
        let (_, range) = vp.scroll_range(vp.zoom());
        Self::new(track.height() as f64, range, vp.size().1 / vp.zoom())
    }

    /// Thumb rectangle for scroll position `scroll_y`.
    pub fn thumb(&self, track: Rect, scroll_y: f64) -> Rect {
        let frac = ((scroll_y - self.y_min) / (self.y_max - self.y_min)).clamp(0.0, 1.0);
        Rect::from_min_size(
            egui::pos2(track.left() + 2.0, (track.top() as f64 + self.free * frac) as f32),
            Vec2::new(track.width() - 4.0, self.thumb_h as f32),
        )
    }
}

pub fn setup_style(ctx: &egui::Context) {
    crate::theme::setup(ctx);
}

/// Zoom levels offered in the zoom menu, percent.
const ZOOM_PRESETS: [u32; 8] = [50, 75, 100, 125, 150, 200, 300, 400];

/// Thumbnail cell: the largest box a page image is fitted into inside our
/// spacious 244 pt sidebar.
const THUMB_BOX: Vec2 = Vec2::new(152.0, 196.0);
const THUMB_ROW_EXTRA: f32 = 40.0;

/// Height of the thumbnail box for pages of the given sizes.
fn thumb_box_height(pages: impl Iterator<Item = (f64, f64)>) -> f32 {
    let tallest = pages.map(|(w, h)| h / w.max(1e-6)).fold(0.0_f64, f64::max);
    ((THUMB_BOX.x as f64 * tallest) as f32).clamp(40.0, THUMB_BOX.y)
}

impl Ui {
    pub fn new() -> Self {
        Self {
            open_menu: None,
            page_text: String::new(),
            page_text_for: None,
            zoom_text: String::new(),
            zoom_text_for: None,
            count_text: String::new(),
            count_text_for: None,
            hud_text: String::new(),
            scrollbar_grab: None,
            paint_scrollbar: true,
            sidebar: false,
            side_tab: crate::nav::SideTab::Pages,
            toolbar: true,
            ribbon_tab: RibbonTab::Home,
            ribbon_open: true,
            last_edit_strip: false,
            dialog: None,
            focus_page: false,
            thumb_rows: (0, 0),
            thumb_follow: None,
            thumb_box_h: None,
            search_open: false,
            search_text: String::new(),
            // "c" finds "č" and "ć" (as a Croatian reader expects).
            search_opts: pdfrust_scene::SearchOptions { ignore_diacritics: true, ..Default::default() },
            focus_search: 0,
            install: crate::install::dialogs::Dialogs::new(),
            signatures: Default::default(),
            settings: Default::default(),
            appearance: crate::theme::generation(),
        }
    }

    /// Key for `UiCache` capturing chrome state changes (ribbon tab / collapse / side tab).
    pub fn chrome_key(&self) -> u64 {
        let mut k = (self.ribbon_tab as u64) << 40;
        k |= (u64::from(self.ribbon_open)) << 44;
        k |= (self.side_tab as u64) << 46;
        k
    }

    pub fn open_install_dialog(&mut self, which: crate::install::dialogs::Which) {
        self.install.open(which);
    }

    pub fn set_paint_scrollbar(&mut self, on: bool) {
        self.paint_scrollbar = on;
    }

    pub fn paints_scrollbar(&self) -> bool {
        self.paint_scrollbar
    }

    pub fn sidebar_open(&self) -> bool {
        self.sidebar
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar = !self.sidebar;
        self.thumb_follow = None;
    }

    pub fn set_side_tab(&mut self, tab: crate::nav::SideTab) {
        self.side_tab = tab;
    }

    pub fn side_tab(&self) -> crate::nav::SideTab {
        self.side_tab
    }

    /// Another document tab is shown (`app/tabs.rs`).
    pub fn show_tab(&mut self, side_tab: crate::nav::SideTab) {
        self.side_tab = side_tab;
        self.thumb_follow = None;
    }

    pub fn toolbar_visible(&self) -> bool {
        self.toolbar
    }

    pub fn toggle_toolbar(&mut self) {
        self.toolbar = !self.toolbar;
    }

    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some() || self.install.is_open() || self.signatures.open || self.settings.open
    }

    pub fn open_shortcuts(&mut self) {
        self.dialog = if self.dialog == Some(Dialog::Shortcuts) { None } else { Some(Dialog::Shortcuts) };
    }

    pub fn open_properties(&mut self) {
        self.dialog = if self.dialog == Some(Dialog::Properties) { None } else { Some(Dialog::Properties) };
    }

    pub fn search_open(&self) -> bool {
        self.search_open
    }

    pub fn search_text(&self) -> &str {
        &self.search_text
    }

    pub fn set_search_text(&mut self, text: &str) {
        self.search_text = text.to_owned();
    }

    pub fn search_options(&self) -> pdfrust_scene::SearchOptions {
        self.search_opts
    }

    pub fn open_search(&mut self) {
        self.search_open = true;
        self.focus_search = 4;
    }

    pub fn close_search(&mut self) {
        self.search_open = false;
        self.focus_search = 0;
    }

    /// Put the keyboard focus into the page field (showing the chrome).
    pub fn focus_page_field(&mut self) {
        self.toolbar = true;
        self.focus_page = true;
    }

    /// Show the UI without an editor reference (used by headless tests).
    #[cfg(test)]
    pub fn show(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) -> UiOutput {
        self.show_with_editor(ui, inp, vp, None, inp.search_hits.len(), actions)
    }

    /// Show the complete workspace UI with docked Annotation & Property ribbons.
    pub fn show_with_editor(
        &mut self,
        ui: &mut egui::Ui,
        inp: &UiInput,
        vp: &mut Viewport,
        mut editor: Option<&mut crate::edit::Editor>,
        search_hits: usize,
        actions: &mut Vec<UiAction>,
    ) -> UiOutput {
        let mut out = UiOutput::default();
        let has_doc = matches!(inp.status, DocStatus::Ready { .. });
        if self.appearance != crate::theme::generation() {
            self.appearance = crate::theme::generation();
            (self.page_text_for, self.zoom_text_for, self.count_text_for) = (None, None, None);
        }

        // Sync active mode tab when Annotate (`--edit-demo`, palette, or tool pick)
        // turns on externally so the user always sees the active tools.
        if has_doc {
            if (inp.edit.strip && !self.last_edit_strip) || inp.edit.tool != crate::edit::Tool::None {
                self.ribbon_tab = RibbonTab::Annotate;
                self.ribbon_open = true;
            }
            if inp.edit.form_design && self.ribbon_tab == RibbonTab::Home {
                self.ribbon_tab = RibbonTab::Edit;
                self.ribbon_open = true;
            }
            self.last_edit_strip = inp.edit.strip;
        } else {
            self.last_edit_strip = false;
        }

        let bare = has_doc && crate::present::chrome_hidden();

        // ── Zone 1: Top Unified Header Bar (42 pt) ──────────────────────────
        let mut top_bottom = 0.0_f32;
        if (self.toolbar && !bare) || !has_doc {
            let r = egui::Panel::top("toolbar")
                .exact_size(TOOLBAR_H)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(*CHROME_BG).inner_margin(Margin::symmetric(10, 0)))
                .show(ui, |ui| self.header_bar(ui, inp, has_doc, actions));
            let b = r.response.rect;
            top_bottom = b.bottom();
            ui.painter().line_segment([b.left_bottom(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
        }

        // ── Zone 2: Contextual Mode Ribbon Strip (40 pt, collapsible) ───────
        if has_doc && self.toolbar && !bare {
            let (_, rib_t) = motion::panel_t(ui, Id::unique("pdfrust-ribbon-open"), self.ribbon_open);
            let rib_h = (RIBBON_H * rib_t).round();
            if rib_h >= 1.0 {
                let r = egui::Panel::top("ribbon")
                    .exact_size(rib_h)
                    .resizable(false)
                    .show_separator_line(false)
                    .frame(Frame::new().fill(*SURFACE_BG).inner_margin(Margin::symmetric(10, 0)))
                    .show(ui, |ui| {
                        if rib_t < 0.99 {
                            ui.multiply_opacity(rib_t);
                        }
                        self.ribbon_bar(ui, inp, vp, editor.as_deref_mut(), actions);
                    });
                let b = r.response.rect;
                top_bottom = b.bottom();
                ui.painter().line_segment([b.left_bottom(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
            }

            // ── Zone 3: Contextual Property Sub-Ribbon (34 pt) ──────────────
            let show_props = editor.as_deref().is_some_and(crate::editui::has_props_bar);
            let (_, props_t) = motion::panel_t(ui, Id::unique("pdfrust-props-open"), show_props);
            let props_h = (SUB_RIBBON_H * props_t).round();
            if props_h >= 1.0 {
                if let Some(ed) = editor.as_deref() {
                    let r = egui::Panel::top("props-sub-ribbon")
                        .exact_size(props_h)
                        .resizable(false)
                        .show_separator_line(false)
                        .frame(Frame::new().fill(*CHROME_BG).inner_margin(Margin::symmetric(12, 0)))
                        .show(ui, |ui| {
                            if props_t < 0.99 {
                                ui.multiply_opacity(props_t);
                            }
                            egui::ScrollArea::horizontal()
                                .id_salt("props-sub-ribbon-scroll")
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                .show(ui, |ui| {
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        crate::editui::props_sub_ribbon(ui, ed, search_hits, actions);
                                    });
                                });
                        });
                    let b = r.response.rect;
                    top_bottom = b.bottom();
                    ui.painter().line_segment([b.left_bottom(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
                }
            }
        }
        out.toolbar_bottom = top_bottom;

        // ── Zone 4: Document Tab Strip + Signatures Banner ──────────────────
        if let Some(t) = inp.tabs.filter(|_| !bare) {
            crate::tabbar::show(ui, t, actions);
        }
        if has_doc && self.toolbar && !bare {
            crate::signatures::bar(ui, inp.signatures, &mut self.signatures);
        }

        // After signing, the new file's signatures are shown in the side panel.
        if has_doc && crate::sig_panel::take_show_request(inp.doc.map(|d| d.path.as_path()), inp.signatures) {
            self.sidebar = true;
            self.side_tab = crate::nav::SideTab::Signatures;
        }

        // ── Zone 5: Bottom Status Bar (34 pt) ───────────────────────────────
        if has_doc && self.toolbar && !bare {
            let r = egui::Panel::bottom("status-bar")
                .exact_size(STATUSBAR_H)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(*CHROME_BG).inner_margin(Margin::symmetric(10, 0)))
                .show(ui, |ui| self.status_bar(ui, inp, vp, actions));
            let b = r.response.rect;
            ui.painter().line_segment([b.left_top(), b.right_top()], Stroke::new(1.0, *CHROME_EDGE));
        }

        // ── Zone 6: Left Icon Rail (42 pt) + Animated Navigation Panel (244 pt) ─
        if has_doc && !bare {
            let no_outline = matches!(&inp.nav.outline, crate::nav::OutlineState::Ready { rows, .. } if rows.is_empty());
            let results = self.search_open && inp.search.active;
            if !results && self.side_tab == crate::nav::SideTab::Results {
                self.side_tab = crate::nav::SideTab::Pages;
            }
            let extra = crate::docextras_ui::side_tabs(inp.extras);
            if (!extra.0 && self.side_tab == crate::nav::SideTab::Attachments) || (!extra.1 && self.side_tab == crate::nav::SideTab::Tags) {
                self.side_tab = crate::nav::SideTab::Pages;
            }
            let layers = inp.layers.is_some();
            if !layers && self.side_tab == crate::nav::SideTab::Layers {
                self.side_tab = crate::nav::SideTab::Pages;
            }
            let signatures = crate::sig_panel::wanted(inp.signatures);
            if !signatures && self.side_tab == crate::nav::SideTab::Signatures {
                self.side_tab = crate::nav::SideTab::Pages;
            }
            crate::sig_panel::set_tab_shown(signatures);

            if self.toolbar {
                let r = egui::Panel::left("nav-rail")
                    .exact_size(RAIL_W)
                    .resizable(false)
                    .show_separator_line(false)
                    .frame(Frame::new().fill(*CHROME_BG).inner_margin(Margin::symmetric(4, 8)))
                    .show(ui, |ui| self.nav_rail(ui, no_outline, results, extra, layers, signatures));
                let b = r.response.rect;
                ui.painter().line_segment([b.right_top(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
            }

            let (_, side_t) = motion::panel_t(ui, Id::unique("pdfrust-sidebar-w"), self.sidebar);
            let side_w = (SIDEBAR_W * side_t).round();
            if side_w >= 2.0 {
                let r = egui::Panel::left("thumbnails")
                    .exact_size(side_w)
                    .resizable(false)
                    .show_separator_line(false)
                    .frame(Frame::new().fill(*SURFACE_BG))
                    .show(ui, |ui| {
                        if side_t < 0.99 {
                            ui.multiply_opacity(side_t);
                        }
                        // Lay out at full SIDEBAR_W clipped to the sliding panel so text never wraps mid-slide.
                        let full = Rect::from_min_size(ui.min_rect().min, Vec2::new(SIDEBAR_W, ui.available_height()));
                        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
                            self.side_panel(ui, inp, vp, actions);
                        });
                    });
                let b = r.response.rect;
                ui.painter().line_segment([b.right_top(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
            }
        }

        // ── Zone 7: Right Scrollbar ─────────────────────────────────────────
        if has_doc && !bare {
            let fill = if self.paint_scrollbar { *SCROLLBAR_BG } else { Color32::TRANSPARENT };
            let r = egui::Panel::right("scrollbar")
                .exact_size(SCROLLBAR_W)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(fill))
                .show(ui, |ui| self.scrollbar(ui, vp, inp.now));
            let (track, thumb_color) = r.inner;
            out.scrollbar = Some(ScrollbarOut { panel: r.response.rect, track, thumb_color });
        }

        // ── Zone 8: Document Canvas / Welcome / Loading / Error ─────────────
        let rect = ui.available_rect_before_wrap();
        out.viewport_rect = rect;
        let centre = rect.center();
        match inp.status {
            DocStatus::Empty => self.welcome(ui, rect, inp, actions),
            DocStatus::Loading { name } => {
                ui.painter_at(rect).text(
                    centre,
                    Align2::CENTER_CENTER,
                    T::Opening.fill(&[name]),
                    FontId::proportional(14.0),
                    *TEXT_DIM,
                );
            }
            DocStatus::Error { name, message } => error_card(ui, rect, name, message),
            DocStatus::Ready { .. } => {}
        }

        if inp.hovering_file {
            let painter = ui.painter_at(rect);
            painter.rect(
                rect.shrink(10.0),
                CornerRadius::same(12),
                *DROP_FILL,
                Stroke::new(2.0, *ACCENT),
                StrokeKind::Inside,
            );
            painter.text(centre, Align2::CENTER_CENTER, T::DropToOpen.get(), crate::theme::semibold(18.0), *TEXT_STRONG);
        }

        // ── Zone 9: Overlays & Dialogs ──────────────────────────────────────
        if has_doc {
            out.search_bar = self.search_bar(ui.ctx(), rect, inp, actions);
        }
        self.dialogs(ui.ctx(), inp, vp);
        self.install.show(ui.ctx());
        crate::updater_ui::show(ui.ctx());
        self.settings.show(ui.ctx(), actions);
        let mut nav_actions = Vec::new();
        crate::nav::prompt_dialog(ui.ctx(), inp.nav, &mut nav_actions);
        crate::nav::tooltip(ui.ctx(), inp.nav);
        actions.extend(nav_actions.into_iter().map(UiAction::Nav));
        crate::docextras_ui::link_tooltip(ui.ctx(), inp);
        crate::docextras_ui::show(ui.ctx(), inp, actions);
        crate::signatures::dialog(ui.ctx(), inp.signatures, &mut self.signatures);
        if let Some(h) = inp.hud {
            hud_overlay(ui.ctx(), rect, h, vp, &mut self.hud_text);
        }
        if inp.panning {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if inp.nav.hover.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        } else if inp.text_cursor {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        out
    }

    // -------------------------------------------------------------- header bar

    fn header_bar(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        let rect = ui.max_rect();
        ui.spacing_mut().item_spacing.x = 3.0;

        // Left cluster: brand + File menu + quick access utilities (fixed slots -> zero jump).
        let left = ui
            .scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                if let Some(tex) = motion::brand_logo(ui.ctx(), false) {
                    let (lr, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    ui.painter().image(tex.id(), lr, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    ui.add_space(4.0);
                }
                if !has_doc {
                    ui.add(egui::Label::new(RichText::new("Velor").font(crate::theme::semibold(14.5)).color(TEXT_STRONG)).selectable(false));
                    ui.add_space(4.0);
                    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
                    let g = ui.painter().layout_no_wrap(ver, FontId::proportional(10.5), *TEXT_DIM);
                    let (vr, _) = ui.allocate_exact_size(Vec2::new(g.size().x + 12.0, 19.0), Sense::hover());
                    ui.painter().rect(vr, CornerRadius::same(9), *SURFACE_BG, Stroke::new(1.0, *CHROME_EDGE), StrokeKind::Inside);
                    ui.painter().galley(Pos2::new(vr.left() + 6.0, vr.center().y - g.size().y * 0.5), g, *TEXT_DIM);
                    return;
                }

                // File dropdown button (clean text + chevron right beside the Ember brand logo).
                let file_btn = {
                    let g = ui.painter().layout_no_wrap(T::MenuFile.get().to_owned(), crate::theme::semibold(13.0), Color32::PLACEHOLDER);
                    let w = 10.0 + g.size().x + 16.0 + 6.0;
                    let (fr, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
                    let hov = motion::hover_t(ui, resp.id.with("fh"), resp.hovered() || resp.has_focus());
                    if ui.is_rect_visible(fr) {
                        let p = ui.painter();
                        let fill = if resp.is_pointer_button_down_on() { *PRESSED } else { HOVER.gamma_multiply(hov) };
                        if fill.a() > 0 {
                            p.rect_filled(fr, CornerRadius::same(RADIUS), fill);
                        }
                        let fg = motion::mix(*TEXT, *TEXT_STRONG, hov);
                        p.galley(Pos2::new(fr.left() + 10.0, fr.center().y - g.size().y * 0.5), g, fg);
                        let cx = fr.right() - 10.0;
                        let cy = fr.center().y + 0.5;
                        p.line(
                            vec![Pos2::new(cx - 2.6, cy - 1.3), Pos2::new(cx, cy + 1.5), Pos2::new(cx + 2.6, cy - 1.3)],
                            Stroke::new(1.25, motion::mix(*TEXT_DIM, fg, hov)),
                        );
                    }
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::MenuFile.get()));
                    resp
                };
                let file_popup_id = Id::unique("velor-file-menu-popup");
                show_menu(Popup::menu(&file_btn).id(file_popup_id).align(egui::RectAlign::BOTTOM_START), |ui| {
                    self.file_menu(ui, inp, has_doc, actions);
                });
                if take_keep_menu_open(ui.ctx()) {
                    Popup::open_id(ui.ctx(), file_popup_id);
                }

                motion::v_divider(ui, 18.0, 4.0);

                // Quick-access icons: ALWAYS in fixed slots (never disappear -> ZERO jump!).
                if motion::icon_btn(ui, Icon::Open, Vec2::new(30.0, 28.0), false, T::TipOpen.get()).clicked() {
                    actions.push(UiAction::OpenDialog);
                }
                crate::editui::save_button(ui, inp.edit, has_doc, actions, |ui, tip| {
                    motion::icon_btn_badge(ui, Icon::Save, Vec2::new(30.0, 28.0), false, inp.edit.dirty, tip)
                });
                ui.add_enabled_ui(inp.edit.can_undo, |ui| {
                    if motion::icon_btn(ui, Icon::Undo, Vec2::new(30.0, 28.0), false, crate::edit::text::T::TipUndo.get()).clicked() {
                        actions.push(UiAction::Edit(crate::edit::EditAction::Undo));
                    }
                });
                ui.add_enabled_ui(inp.edit.can_redo, |ui| {
                    if motion::icon_btn(ui, Icon::Redo, Vec2::new(30.0, 28.0), false, crate::edit::text::T::TipRedo.get()).clicked() {
                        actions.push(UiAction::Edit(crate::edit::EditAction::Redo));
                    }
                });
                if motion::icon_btn(ui, Icon::Print, Vec2::new(30.0, 28.0), false, T::TipPrint.get()).clicked() {
                    actions.push(UiAction::Print);
                }
            })
            .response
            .rect;

        // Right cluster: collapse ribbon, main menu, settings, theme toggle, find, command palette.
        let right = ui
            .scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                if has_doc {
                    let (ic, tip) = if self.ribbon_open {
                        (Icon::ChevronUp, T::TipCollapseRibbon.get())
                    } else {
                        (Icon::ChevronDown, T::TipExpandRibbon.get())
                    };
                    if motion::icon_btn(ui, ic, Vec2::new(28.0, 28.0), false, tip).clicked() {
                        self.ribbon_open = !self.ribbon_open;
                    }
                }

                // Overflow / full application menu (`--menu main`, `--menu main-view`, F10, Alt).
                let menu_r = motion::icon_btn(ui, Icon::More, Vec2::new(30.0, 28.0), false, T::TipMenu.get());
                let menu_popup_id = Id::unique("velor-main-menu-popup");
                if !matches!(inp.status, DocStatus::Loading { .. }) {
                    if let Some(which @ ("main" | "main-view")) = self.open_menu {
                        self.open_menu = None;
                        Popup::open_id(ui.ctx(), menu_popup_id);
                        if which == "main-view" {
                            request_menu_section(ui.ctx(), T::MenuView.get());
                        }
                    }
                }
                show_menu(Popup::menu(&menu_r).id(menu_popup_id).align(egui::RectAlign::BOTTOM_END), |ui| {
                    let max_h = (ui.ctx().content_rect().height() - 64.0).max(160.0);
                    egui::ScrollArea::vertical()
                        .id_salt("main-menu")
                        .max_height(max_h)
                        .min_scrolled_height(max_h)
                        .show(ui, |ui| self.main_menu(ui, inp, has_doc, actions));
                });
                if take_keep_menu_open(ui.ctx()) {
                    Popup::open_id(ui.ctx(), menu_popup_id);
                }

                if motion::icon_btn(ui, Icon::Settings, Vec2::new(30.0, 28.0), self.settings.open, T::MenuSettings.get()).clicked() {
                    self.dialog = None;
                    self.settings.toggle();
                }

                // 1-click Light / Dark quick toggle.
                let is_light = crate::theme::is_light();
                let (theme_icon, theme_tip) = if is_light {
                    (Icon::Moon, T::TipSwitchDark.get())
                } else {
                    (Icon::Sun, T::TipSwitchLight.get())
                };
                if motion::icon_btn(ui, theme_icon, Vec2::new(30.0, 28.0), false, theme_tip).clicked() {
                    let next = if is_light { crate::theme::ThemeMode::Dark } else { crate::theme::ThemeMode::Light };
                    actions.push(UiAction::Settings(crate::settings::Change::Theme(next)));
                }

                if has_doc {
                    if motion::icon_btn(ui, Icon::Search, Vec2::new(30.0, 28.0), self.search_open, T::TipFind.get()).clicked() {
                        if self.search_open {
                            self.close_search();
                            actions.push(UiAction::SearchClosed);
                        } else {
                            self.open_search();
                            actions.push(UiAction::Search(self.search_text.clone()));
                        }
                    }
                }

                // Command palette chip (full pill on roomy windows, compact icon when narrow).
                let show_pill = !has_doc || rect.width() >= 1140.0;
                if show_pill {
                    if motion::header_pill(ui, Icon::Command, T::PaletteChip.get(), "Ctrl+K", T::TipPalette.get()).clicked() {
                        actions.push(UiAction::OpenPalette);
                    }
                } else if motion::icon_btn(ui, Icon::Command, Vec2::new(30.0, 28.0), false, T::TipPalette.get()).clicked() {
                    actions.push(UiAction::OpenPalette);
                }
            })
            .response
            .rect;

        if !has_doc {
            return;
        }

        // Center cluster: Mode Tabs (`Home | Annotate | Edit | Page | Tools`).
        // Pre-measure every tab in THIS frame so centering is exact on frame 0 (ZERO jump!).
        let pad_x = 14.0_f32;
        let gap = 4.0_f32;
        let tab_widths: [f32; 5] = RibbonTab::ALL.map(|tab| {
            let g = ui.painter().layout_no_wrap(tab.label().to_owned(), crate::theme::semibold(13.0), Color32::PLACEHOLDER);
            g.size().x + pad_x * 2.0
        });
        let total_w: f32 = tab_widths.iter().sum::<f32>() + gap * 4.0;
        let lo = left.right() + 12.0;
        let hi = (right.left() - 12.0 - total_w).max(lo);
        let start_x = (rect.center().x - total_w * 0.5).clamp(lo, hi);
        let avail_center_w = (right.left() - 8.0 - start_x).max(0.0);
        if avail_center_w < 80.0 {
            return;
        }

        let slot = Rect::from_min_size(Pos2::new(start_x, rect.top()), Vec2::new(total_w.min(avail_center_w), rect.height()));
        let mut active_bounds = (start_x, tab_widths[0]);
        ui.scope_builder(UiBuilder::new().max_rect(slot).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.set_clip_rect(slot.intersect(ui.clip_rect()));
            ui.spacing_mut().item_spacing.x = gap;
            for (tab, w) in RibbonTab::ALL.into_iter().zip(tab_widths) {
                let selected = self.ribbon_tab == tab;
                let (tr, resp) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::click());
                if selected {
                    active_bounds = (tr.left(), tr.width());
                }
                let hot = resp.hovered() || resp.has_focus();
                let hover = motion::hover_t(ui, resp.id.with("mth"), hot);
                let sel_t = motion::toggle_t(ui, resp.id.with("mts"), selected);
                if ui.is_rect_visible(tr) {
                    let p = ui.painter();
                    let hc = crate::theme::is_high_contrast();
                    let bg = if resp.is_pointer_button_down_on() {
                        *PRESSED
                    } else if sel_t > 0.01 {
                        motion::mix(HOVER.gamma_multiply(hover), *ACCENT_SOFT, sel_t * 0.85)
                    } else {
                        HOVER.gamma_multiply(hover)
                    };
                    let stroke = if hc && selected {
                        Stroke::new(1.0, *ACCENT)
                    } else if hc && hot {
                        Stroke::new(1.0, *HOVER_EDGE)
                    } else {
                        Stroke::NONE
                    };
                    if bg.a() > 0 || stroke != Stroke::NONE {
                        p.rect(tr, CornerRadius::same(RADIUS), bg, stroke, StrokeKind::Inside);
                    }
                    let fg = motion::mix(motion::mix(*TEXT_DIM, *TEXT_STRONG, hover), *ACCENT, sel_t);
                    let font = if selected { crate::theme::semibold(13.0) } else { FontId::proportional(13.0) };
                    p.text(tr.center(), Align2::CENTER_CENTER, tab.label(), font, fg);
                }
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, tab.label()));
                if resp.clicked() {
                    if self.ribbon_tab == tab && self.ribbon_open {
                        // Clicking the active tab again collapses/expands? Keep open for predictability,
                        // unless it's Annotate which ensures the strip is on.
                    } else {
                        self.ribbon_tab = tab;
                        self.ribbon_open = true;
                        if tab == RibbonTab::Annotate && !inp.edit.strip && inp.edit.available && inp.edit.annotate_denied.is_none() {
                            actions.push(UiAction::Edit(crate::edit::EditAction::ToggleStrip));
                        }
                    }
                }
            }
        });

        // Smooth sliding bottom accent indicator under the active mode tab!
        let ind_x = motion::anim_f32(ui, Id::unique("mode-tab-ind-x"), active_bounds.0 + 10.0, motion::SLIDE_S);
        let ind_w = motion::anim_f32(ui, Id::unique("mode-tab-ind-w"), (active_bounds.1 - 20.0).max(12.0), motion::SLIDE_S);
        let ind = Rect::from_min_max(
            Pos2::new(ind_x, rect.bottom() - 2.5),
            Pos2::new(ind_x + ind_w, rect.bottom()),
        );
        ui.painter().with_clip_rect(slot.intersect(ui.clip_rect())).rect_filled(ind, CornerRadius::same(1), *ACCENT);
    }

    // -------------------------------------------------------------- ribbon bar

    fn ribbon_bar(
        &mut self,
        ui: &mut egui::Ui,
        inp: &UiInput,
        vp: &mut Viewport,
        editor: Option<&mut crate::edit::Editor>,
        actions: &mut Vec<UiAction>,
    ) {
        egui::ScrollArea::horizontal()
            .id_salt(("ribbon-scroll", self.ribbon_tab as u8))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    match self.ribbon_tab {
                        RibbonTab::Home => self.ribbon_home(ui, inp, vp, actions),
                        RibbonTab::Annotate => self.ribbon_annotate(ui, inp, editor, actions),
                        RibbonTab::Edit => self.ribbon_edit(ui, inp, actions),
                        RibbonTab::Page => self.ribbon_page(ui, actions),
                        RibbonTab::Tools => self.ribbon_tools(ui, inp, actions),
                    }
                });
            });
    }

    fn ribbon_home(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) {
        // Select / Hand tool segmented pill.
        let sel_btn = motion::ribbon_btn(ui, Icon::SelectCursor, T::RibbonSelect.get(), !inp.hand, false, T::MenuSelectTool.get());
        if sel_btn.clicked() && inp.hand {
            actions.push(UiAction::SetHand(false));
        }
        let hand_btn = motion::ribbon_btn(ui, Icon::Hand, T::RibbonHand.get(), inp.hand, false, T::MenuHandTool.get());
        if hand_btn.clicked() && !inp.hand {
            actions.push(UiAction::SetHand(true));
        }

        motion::v_divider(ui, 20.0, 5.0);

        // Fit controls.
        if motion::ribbon_btn(ui, Icon::FitWidth, T::RibbonFitWidth.get(), vp.fit() == Some(Fit::Width), false, T::TipFitWidth.get()).clicked() {
            vp.fit_width(inp.now);
        }
        if motion::ribbon_btn(ui, Icon::FitPage, T::RibbonFitPage.get(), vp.fit() == Some(Fit::Page), false, T::TipFitPage.get()).clicked() {
            vp.fit_page(inp.now);
        }
        if motion::ribbon_btn(ui, Icon::FitVisible, T::RibbonFitVisible.get(), vp.fits_visible(), false, T::FitVisible.get()).clicked() {
            actions.push(UiAction::FitVisible);
        }

        motion::v_divider(ui, 20.0, 5.0);

        // Rotate controls.
        if motion::ribbon_btn(ui, Icon::RotateCcw, T::RibbonRotateL.get(), false, false, T::MenuRotateCcw.get()).clicked() {
            actions.push(UiAction::Rotate(false));
        }
        if motion::ribbon_btn(ui, Icon::Rotate, T::RibbonRotateR.get(), false, false, T::TipRotate.get()).clicked() {
            actions.push(UiAction::Rotate(true));
        }

        motion::v_divider(ui, 20.0, 5.0);

        // Reading mode dropdown (Day / Night / Sepia / Custom + Reflow).
        let reading = crate::settings::get().reading;
        let read_active = reading.paper != crate::readmode::Paper::Day;
        let read_r = motion::ribbon_btn(ui, Icon::BookOpen, T::RibbonReadMode.get(), read_active, true, crate::readmode::T::Menu.get());
        show_menu(Popup::menu(&read_r), |ui| {
            crate::readmode::menu_body(ui, reading, actions);
            ui.separator();
            crate::app::reflow_ui::menu_item(ui, true);
        });

        // Export dropdown (Word / Markdown / HTML / Text / CSV / Images / SVG / Bookmarks).
        let exp_r = motion::ribbon_btn(ui, Icon::Export, T::RibbonExport.get(), false, true, crate::create_export::text::T::MenuExport.get());
        show_menu(Popup::menu(&exp_r), |ui| {
            use crate::create_export::{text::T as ET, Export};
            use crate::pagetools::Tool;
            ui.set_min_width(250.0);
            let groups: [&[(Export, ET)]; 3] = [
                &[
                    (Export::Docx, ET::ExportDocx),
                    (Export::Text, ET::ExportText),
                    (Export::Markdown, ET::ExportMarkdown),
                    (Export::Html, ET::ExportHtml),
                    (Export::Csv, ET::ExportCsv),
                ],
                &[(Export::Pages, ET::ExportPages), (Export::Svg, ET::ExportSvg), (Export::Images, ET::ExportImages)],
                &[(Export::Outline, ET::ExportOutline)],
            ];
            for (g, items) in groups.iter().enumerate() {
                if g > 0 {
                    ui.separator();
                }
                for &(k, l) in *items {
                    if menu_item(ui, l.get(), "", false) {
                        actions.push(UiAction::PageTool(Tool::Export(k)));
                    }
                }
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Present + View tools dropdown.
        if motion::ribbon_btn(ui, Icon::Eye, T::RibbonPresent.get(), false, false, crate::present::T::MenuPresent.get()).clicked() {
            actions.push(UiAction::Workflow(crate::workflow::Action::Present));
        }
        let more_r = motion::ribbon_btn(ui, Icon::Loupe, T::RibbonViewTools.get(), false, true, T::MenuView.get());
        show_menu(Popup::menu(&more_r), |ui| {
            ui.set_min_width(240.0);
            crate::workflow::view_menu_items(ui, true, 0, actions);
            ui.separator();
            if menu_item(ui, crate::a11y::T::ReadAloud.get(), "Ctrl+Shift+B", false) {
                actions.push(UiAction::ReadAloud(true));
            }
            if menu_item(ui, crate::a11y::T::StopReading.get(), "Ctrl+Shift+E", false) {
                actions.push(UiAction::ReadAloud(false));
            }
            ui.separator();
            if menu_item(ui, T::MenuFullScreen.get(), "F11", false) {
                actions.push(UiAction::ToggleFullscreen);
            }
            if menu_item(ui, T::MenuHud.get(), "F12", inp.hud_on) {
                actions.push(UiAction::ToggleHud);
            }
        });
    }

    fn ribbon_annotate(
        &mut self,
        ui: &mut egui::Ui,
        inp: &UiInput,
        editor: Option<&mut crate::edit::Editor>,
        actions: &mut Vec<UiAction>,
    ) {
        if let Some(why) = inp.edit.annotate_denied {
            ui.add(egui::Label::new(RichText::new(why).size(12.5).color(TEXT_DIM)).selectable(false));
            return;
        }
        if let Some(ed) = editor {
            if ed.doc.is_some() {
                crate::editui::annotate_ribbon(ui, ed, actions);
                return;
            }
        }
        ui.add(egui::Label::new(RichText::new(crate::edit::text::T::MenuAnnotate.get()).size(12.5).color(TEXT_DIM)).selectable(false));
    }

    fn ribbon_edit(&mut self, ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
        // Edit page content (text & images).
        let cst = crate::content_tool::menu_state();
        ui.add_enabled_ui(!cst.denied, |ui| {
            let r = motion::ribbon_btn(
                ui,
                Icon::EditText,
                T::RibbonEditContent.get(),
                cst.open,
                false,
                crate::content_tool_ui::T::Menu.get(),
            );
            let r = if cst.denied {
                r.on_disabled_hover_text(crate::content_tool_ui::T::MenuDenied.get())
            } else {
                r
            };
            if r.clicked() {
                crate::content_tool::request_open();
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Form designer & Form data dropdown.
        ui.add_enabled_ui(inp.edit.available, |ui| {
            if motion::ribbon_btn(
                ui,
                Icon::Form,
                T::RibbonFormDesign.get(),
                inp.edit.form_design,
                false,
                crate::forms::T::MenuDesign.get(),
            )
            .clicked()
            {
                actions.push(UiAction::Edit(crate::edit::EditAction::Form(crate::forms::FormCmd::ToggleDesign)));
            }
            let fd_r = motion::ribbon_btn(ui, Icon::List, T::RibbonFormData.get(), false, true, crate::forms::T::Menu.get());
            show_menu(Popup::menu(&fd_r), |ui| {
                crate::forms_ui::form_menu_body(ui, inp.edit, actions);
            });
            if take_keep_menu_open(ui.ctx()) {
                Popup::open_id(ui.ctx(), Popup::default_response_id(&fd_r));
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Bookmarks & Named destinations.
        if motion::ribbon_btn(ui, Icon::Bookmark, T::RibbonBookmarks.get(), false, false, crate::bookmark_editor::text::T::Menu.get()).clicked() {
            actions.push(UiAction::PageTool(crate::pagetools::Tool::Bookmarks));
        }
        if motion::ribbon_btn(ui, Icon::Link, T::RibbonDestinations.get(), false, false, crate::docextras::T::MenuDestinations.get()).clicked() {
            actions.push(UiAction::Extras(crate::docextras::Action::OpenDestinations));
        }
    }

    fn ribbon_page(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        use crate::page_boxes::Kind;
        use crate::pagetools::{text::T as PT, Tool};

        if motion::ribbon_btn(ui, Icon::Organize, T::RibbonOrganize.get(), false, false, crate::organizer_view::text::T::MenuDots.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Organize));
        }
        motion::v_divider(ui, 20.0, 5.0);

        // Insert dropdown (from file / blank pages).
        let ins_r = motion::ribbon_btn(ui, Icon::BlankPage, T::RibbonInsert.get(), false, true, PT::Insert.get());
        show_menu(Popup::menu(&ins_r), |ui| {
            ui.set_min_width(210.0);
            if menu_item(ui, PT::Insert.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Insert));
            }
            if menu_item(ui, Kind::Blank.menu(), "", false) {
                actions.push(UiAction::PageTool(Tool::Boxes(Kind::Blank)));
            }
        });

        if motion::ribbon_btn(ui, Icon::Export, T::RibbonExtract.get(), false, false, PT::Extract.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Extract));
        }
        if motion::ribbon_btn(ui, Icon::Split, T::RibbonSplit.get(), false, false, PT::Split.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Split));
        }
        if motion::ribbon_btn(ui, Icon::Merge, T::RibbonMerge.get(), false, false, PT::Merge.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Merge));
        }

        motion::v_divider(ui, 20.0, 5.0);

        if motion::ribbon_btn(ui, Icon::Rotate, T::RibbonRotatePages.get(), false, false, PT::Rotate.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Rotate));
        }
        if motion::ribbon_btn(ui, Icon::Trash, T::RibbonDeletePages.get(), false, false, PT::Delete.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Delete));
        }

        motion::v_divider(ui, 20.0, 5.0);

        // Crop & Page Boxes dropdown.
        let crop_r = motion::ribbon_btn(ui, Icon::Crop, T::RibbonCropBoxes.get(), false, true, crate::page_boxes::text::T::MenuCrop.get());
        show_menu(Popup::menu(&crop_r), |ui| {
            ui.set_min_width(220.0);
            if menu_item(ui, crate::page_boxes::text::T::MenuCrop.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Crop));
            }
            ui.separator();
            for k in [Kind::Resize, Kind::Spreads, Kind::NUp] {
                if menu_item(ui, k.menu(), "", false) {
                    actions.push(UiAction::PageTool(Tool::Boxes(k)));
                }
            }
        });

        if motion::ribbon_btn(ui, Icon::Watermark, T::RibbonStampWatermark.get(), false, false, crate::stamp_dialog::text::T::Menu.get()).clicked() {
            actions.push(UiAction::PageTool(Tool::Stamp));
        }
    }

    fn ribbon_tools(&mut self, ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
        use crate::optimize_dialog::{text::T as OT, Kind as OKind};
        use crate::pagetools::Tool;
        use crate::pdfa_dialog::{text::T as AT, Mode as AMode};
        use crate::protect_dialog::{text::T as ST, Mode as PMode};

        // OCR dropdown (Windows OCR).
        if cfg!(windows) {
            let ocr_r = motion::ribbon_btn(ui, Icon::Ocr, T::RibbonOcr.get(), false, true, crate::ocr_ui::text::T::Menu.get());
            show_menu(Popup::menu(&ocr_r), |ui| {
                ui.set_min_width(250.0);
                crate::ocr_ui::menu(ui, true, actions);
            });
            if take_keep_menu_open(ui.ctx()) {
                Popup::open_id(ui.ctx(), Popup::default_response_id(&ocr_r));
            }
        }

        // Digital Signatures dropdown.
        let sign_r = motion::ribbon_btn(ui, Icon::Signature, T::RibbonSign.get(), false, true, crate::sign_dialog::T::Menu.get());
        show_menu(Popup::menu(&sign_r), |ui| {
            use crate::sign_dialog::{Request, T as SignT};
            ui.set_min_width(240.0);
            let signed = inp.signatures.any();
            for (label, enabled, req) in [
                (SignT::MenuSign.get(), true, Request::Sign { field: None }),
                (SignT::MenuTimestamp.get(), signed, Request::Timestamp),
                (SignT::MenuLtv.get(), signed, Request::Ltv),
            ] {
                ui.add_enabled_ui(enabled, |ui| {
                    if menu_item(ui, label, "", false) {
                        crate::sign_dialog::request(req);
                    }
                });
            }
            ui.add_enabled_ui(crate::sig_panel::wanted(inp.signatures), |ui| {
                if menu_item(ui, SignT::MenuPanel.get(), "", false) {
                    crate::sig_panel::request_show_now();
                }
            });
            ui.separator();
            if menu_item(ui, SignT::MenuTrust.get(), "", false) {
                crate::sign_dialog::request(Request::Trust);
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Redact & Sanitize.
        ui.add_enabled_ui(inp.edit.available, |ui| {
            let red_r = motion::ribbon_btn(
                ui,
                Icon::Redact,
                T::RibbonRedact.get(),
                inp.edit.tool == crate::edit::Tool::Redact,
                true,
                crate::redact_ui::T::Menu.get(),
            );
            show_menu(Popup::menu(&red_r), |ui| {
                crate::forms_ui::redact_menu_body(ui, inp.edit, actions);
            });
        });
        ui.add_enabled_ui(inp.edit.available && !inp.edit.rewriting, |ui| {
            if motion::ribbon_btn(ui, Icon::Shield, T::RibbonSanitize.get(), false, false, crate::redact_ui::T::MenuSanitize.get()).clicked() {
                actions.push(UiAction::Edit(crate::edit::EditAction::Sanitize(crate::sanitize_ui::SanitizeCmd::Open)));
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Protect dropdown.
        let prot_r = motion::ribbon_btn(ui, Icon::Shield, T::RibbonProtect.get(), false, true, ST::MenuProtect.get());
        show_menu(Popup::menu(&prot_r), |ui| {
            ui.set_min_width(220.0);
            if menu_item(ui, ST::MenuProtect.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Protect(PMode::Protect)));
            }
            if menu_item(ui, ST::MenuRemove.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Protect(PMode::Remove)));
            }
        });

        // Optimize & PDF Standards dropdown.
        let opt_r = motion::ribbon_btn(ui, Icon::Compress, T::RibbonOptimize.get(), false, true, OT::MenuReduce.get());
        show_menu(Popup::menu(&opt_r), |ui| {
            ui.set_min_width(230.0);
            if menu_item(ui, OT::MenuReduce.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Optimize(OKind::Reduce)));
            }
            if menu_item(ui, OT::MenuWebView.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Optimize(OKind::WebView)));
            }
            ui.separator();
            if menu_item(ui, AT::MenuCheck.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Standards(AMode::Check)));
            }
            if menu_item(ui, AT::MenuConvert.get(), "", false) {
                actions.push(UiAction::PageTool(Tool::Standards(AMode::Convert)));
            }
        });

        motion::v_divider(ui, 20.0, 5.0);

        // Compare & Print Production.
        if motion::ribbon_btn(ui, Icon::Compare, T::RibbonCompare.get(), false, false, crate::app::compare_ui::text::T::Menu.get()).clicked() {
            crate::app::compare_ui::request_open();
        }
        let p = &inp.prepress;
        let pp_active = p.boxes || p.measure || p.preview || p.inspect || p.rulers || p.preflight;
        let pp_r = motion::ribbon_btn(ui, Icon::CropMarks, T::RibbonPrepress.get(), pp_active, true, T::TipPrepress.get());
        show_menu(Popup::menu(&pp_r), |ui| {
            crate::prepress::menu(ui, p, actions);
        });
    }

    // -------------------------------------------------------------- status bar

    fn status_bar(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) {
        let rect = ui.max_rect();
        let center_w = if inp.extras.labels().is_some() { 246.0_f32 } else { 226.0_f32 };

        // 1. Right zone: Layout icons + Zoom slider + Zoom % presets + Fit buttons (deterministic widths).
        let right = ui
            .scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                // Visual left-to-right: [Single Two Cover Paged] | [−] [slider] [+] [100% ▾] | [FitW FitP]
                if motion::icon_btn(ui, Icon::FitPage, Vec2::new(26.0, 24.0), vp.fit() == Some(Fit::Page), T::TipFitPage.get()).clicked() {
                    vp.fit_page(inp.now);
                }
                if motion::icon_btn(ui, Icon::FitWidth, Vec2::new(26.0, 24.0), vp.fit() == Some(Fit::Width), T::TipFitWidth.get()).clicked() {
                    vp.fit_width(inp.now);
                }

                motion::v_divider(ui, 16.0, 4.0);

                // Fixed-width zoom percentage dropdown pill (66 pt -> NEVER shifts!).
                let zoom = vp.zoom_relative();
                if self.zoom_text_for != Some(zoom.to_bits()) {
                    self.zoom_text.clear();
                    crate::l10n::write_percent(&mut self.zoom_text, zoom * 100.0);
                    self.zoom_text_for = Some(zoom.to_bits());
                }
                let (zr, zresp) = ui.allocate_exact_size(Vec2::new(66.0, 24.0), Sense::click());
                let zh = motion::hover_t(ui, zresp.id.with("zh"), zresp.hovered() || zresp.has_focus());
                if ui.is_rect_visible(zr) {
                    let p = ui.painter();
                    let bg = if zresp.is_pointer_button_down_on() {
                        *PRESSED
                    } else if zh > 0.01 {
                        HOVER.gamma_multiply(zh)
                    } else {
                        Color32::TRANSPARENT
                    };
                    if bg.a() > 0 {
                        p.rect_filled(zr, CornerRadius::same(RADIUS_SM), bg);
                    }
                    let fg = motion::mix(*TEXT, *TEXT_STRONG, zh);
                    p.text(Pos2::new(zr.center().x - 5.0, zr.center().y), Align2::CENTER_CENTER, self.zoom_text.as_str(), FontId::proportional(12.0), fg);
                    icons::paint(p, Rect::from_center_size(Pos2::new(zr.right() - 9.0, zr.center().y), Vec2::splat(10.0)), Icon::Caret, *TEXT_DIM);
                }
                zresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipZoomLevels.get()));
                let zresp = zresp.on_hover_text(T::TipZoomLevels.get());
                let zoom_popup_id = Id::unique("velor-zoom-menu-popup");
                if self.open_menu == Some("zoom") {
                    self.open_menu = None;
                    Popup::open_id(ui.ctx(), zoom_popup_id);
                }
                show_menu(Popup::menu(&zresp).id(zoom_popup_id).align(egui::RectAlign::TOP_END), |ui| {
                    ui.set_min_width(196.0);
                    if menu_item(ui, T::FitWidth.get(), "Ctrl+2", vp.fit() == Some(Fit::Width)) {
                        vp.fit_width(inp.now);
                    }
                    if menu_item(ui, T::FitPage.get(), "Ctrl+0", vp.fit() == Some(Fit::Page)) {
                        vp.fit_page(inp.now);
                    }
                    if menu_item(ui, T::FitVisible.get(), "Ctrl+3", vp.fits_visible()) {
                        actions.push(UiAction::FitVisible);
                    }
                    if menu_item(ui, T::FitHeight.get(), "", vp.fits_height()) {
                        vp.fit_height(inp.now);
                    }
                    if menu_item(ui, T::ActualSize.get(), "Ctrl+1", false) {
                        vp.set_zoom_relative(1.0, true, inp.now);
                    }
                    crate::workflow::zoom_menu_item(ui, actions);
                    ui.separator();
                    for p in ZOOM_PRESETS {
                        if menu_item(ui, &crate::l10n::percent(p as f64), "", false) {
                            vp.set_zoom_relative(p as f64 / 100.0, true, inp.now);
                        }
                    }
                });

                if motion::icon_btn(ui, Icon::Plus, Vec2::new(24.0, 24.0), false, T::TipZoomIn.get()).clicked() {
                    vp.zoom_by_centre(1.25, inp.now);
                }
                if let Some(new_z) = motion::zoom_slider(ui, zoom, 84.0, T::TipZoomSlider.get()) {
                    vp.set_zoom_relative(new_z, false, inp.now);
                }
                if motion::icon_btn(ui, Icon::Minus, Vec2::new(24.0, 24.0), false, T::TipZoomOut.get()).clicked() {
                    vp.zoom_by_centre(1.0 / 1.25, inp.now);
                }

                motion::v_divider(ui, 16.0, 4.0);

                // Page layout quick icon toggles (in reverse visual order for right_to_left).
                if motion::icon_btn(ui, Icon::Paged, Vec2::new(26.0, 24.0), vp.paged(), T::TipPaged.get()).clicked() {
                    actions.push(UiAction::SetPaged(!vp.paged()));
                }
                if motion::icon_btn(ui, Icon::TwoCover, Vec2::new(26.0, 24.0), inp.page_mode == PageMode::TwoCover, T::TipTwoCover.get()).clicked() {
                    actions.push(UiAction::SetPageMode(PageMode::TwoCover));
                }
                if motion::icon_btn(ui, Icon::TwoPages, Vec2::new(26.0, 24.0), inp.page_mode == PageMode::Two, T::TipTwoPages.get()).clicked() {
                    actions.push(UiAction::SetPageMode(PageMode::Two));
                }
                if motion::icon_btn(ui, Icon::SinglePage, Vec2::new(26.0, 24.0), inp.page_mode == PageMode::Single, T::TipOnePage.get()).clicked() {
                    actions.push(UiAction::SetPageMode(PageMode::Single));
                }
            })
            .response
            .rect;

        // 2. Center zone: Page navigation (`|< < [page] / total > >|`), pixel-centered with fixed width.
        let center_x = (rect.center().x - center_w * 0.5).min(right.left() - 10.0 - center_w).max(rect.left() + 140.0);
        let center_slot = Rect::from_min_size(Pos2::new(center_x, rect.top()), Vec2::new(center_w, rect.height()));
        ui.scope_builder(UiBuilder::new().max_rect(center_slot).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let n = vp.page_count();
            let cur = vp.current_page().map_or(0, |p| p + 1);
            ui.add_enabled_ui(cur > 1, |ui| {
                if motion::icon_btn(ui, Icon::FirstPage, Vec2::new(24.0, 24.0), false, T::TipFirstPage.get()).clicked() {
                    vp.go_to_page(0);
                }
                if motion::icon_btn(ui, Icon::Left, Vec2::new(24.0, 24.0), false, T::TipPrevPage.get()).clicked() {
                    vp.prev_page();
                }
            });
            ui.add_space(4.0);

            let id = Id::unique("page_field");
            let shown = Some(cur);
            if std::mem::take(&mut self.focus_page) {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
            if ui.ctx().memory(|m| m.has_focus(id)) {
                self.page_text_for = None;
            } else {
                let want = shown.filter(|&c| c >= 1).map(|c| inp.extras.page_label(c - 1));
                if self.page_text_for != Some(shown) || want.as_deref().unwrap_or("") != self.page_text {
                    self.page_text.clear();
                    if let Some(w) = want {
                        self.page_text.push_str(&w);
                    }
                    self.page_text_for = Some(shown);
                }
            }
            let field_w = if inp.extras.labels().is_some() { 54.0 } else { 44.0 };
            let r = ui
                .add(TextEdit::singleline(&mut self.page_text).id(id).desired_width(field_w).margin(Margin::symmetric(4, 3)).align(Align2::CENTER_CENTER))
                .on_hover_text(T::TipPage.get());
            crate::a11y::label(&r, egui::accesskit::Role::TextInput, T::TipPage.get());
            select_all_on_focus(ui, &r, id, &self.page_text);
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let typed = self.page_text.trim();
                let page = inp
                    .extras
                    .find_page(typed, n)
                    .or_else(|| typed.parse::<usize>().ok().filter(|&p| p >= 1).map(|p| p.min(n.max(1)) - 1));
                if let Some(p) = page {
                    vp.go_to_page(p);
                }
                self.page_text_for = None;
            }
            let count = Some(n);
            let labelled = cur >= 1 && inp.extras.labels().is_some_and(|l| l.differs_from_number(cur - 1));
            let mut want = String::new();
            if labelled {
                let _ = write!(want, "({cur} / {n})");
            } else {
                let _ = write!(want, "/ {n}");
            }
            if self.count_text_for != Some(count) || self.count_text != want {
                self.count_text = want;
                self.count_text_for = Some(count);
            }
            ui.add_space(4.0);
            let count_w = if labelled { 64.0 } else { 46.0 };
            let (cr, _) = ui.allocate_exact_size(Vec2::new(count_w, 24.0), Sense::hover());
            ui.painter().text(cr.left_center(), Align2::LEFT_CENTER, self.count_text.as_str(), FontId::proportional(12.0), *TEXT_DIM);

            ui.add_enabled_ui(cur < n, |ui| {
                if motion::icon_btn(ui, Icon::Right, Vec2::new(24.0, 24.0), false, T::TipNextPage.get()).clicked() {
                    vp.next_page();
                }
                if motion::icon_btn(ui, Icon::LastPage, Vec2::new(24.0, 24.0), false, T::TipLastPage.get()).clicked() {
                    vp.go_to_page(n.saturating_sub(1));
                }
            });
        });

        // 3. Left zone: Document filename pill + Reading Mode quick cycle chip (bounded left of center).
        let left_avail = (center_slot.left() - rect.left() - 12.0).max(0.0);
        if left_avail >= 60.0 {
            let left_slot = Rect::from_min_size(rect.min, Vec2::new(left_avail, rect.height()));
            ui.scope_builder(UiBuilder::new().max_rect(left_slot).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(left_slot.intersect(ui.clip_rect()));
                ui.spacing_mut().item_spacing.x = 6.0;

                // Reading mode quick pill (click cycles Day -> Night -> Sepia).
                let rm = crate::settings::get().reading;
                let rm_label = crate::readmode::ReadingMode::label(rm.paper);
                let rm_icon = match rm.paper {
                    crate::readmode::Paper::Day => Icon::Sun,
                    crate::readmode::Paper::Night => Icon::Moon,
                    _ => Icon::BookOpen,
                };
                let rm_g = ui.painter().layout_no_wrap(rm_label.to_owned(), FontId::proportional(11.5), Color32::PLACEHOLDER);
                let rm_w = 8.0 + 13.0 + 5.0 + rm_g.size().x + 8.0;
                let (rm_r, rm_resp) = ui.allocate_exact_size(Vec2::new(rm_w, 24.0), Sense::click());
                let rm_h = motion::hover_t(ui, rm_resp.id.with("rmh"), rm_resp.hovered() || rm_resp.has_focus());
                let rm_active = rm.paper != crate::readmode::Paper::Day;
                if ui.is_rect_visible(rm_r) {
                    let p = ui.painter();
                    let bg = if rm_active {
                        motion::mix(*ACCENT_SOFT, *HOVER, rm_h * 0.3)
                    } else {
                        HOVER.gamma_multiply(rm_h)
                    };
                    if bg.a() > 0 {
                        p.rect_filled(rm_r, CornerRadius::same(RADIUS_SM), bg);
                    }
                    let fg = if rm_active { *ACCENT } else { motion::mix(*TEXT_DIM, *TEXT_STRONG, rm_h) };
                    icons::paint(p, Rect::from_center_size(Pos2::new(rm_r.left() + 14.0, rm_r.center().y), Vec2::splat(13.0)), rm_icon, fg);
                    p.galley(Pos2::new(rm_r.left() + 26.0, rm_r.center().y - rm_g.size().y * 0.5), rm_g, fg);
                }
                rm_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipCycleReading.get()));
                if rm_resp.on_hover_text(T::TipCycleReading.get()).clicked() {
                    actions.push(UiAction::Settings(crate::settings::Change::Reading(rm.cycled())));
                }

                // Document filename pill (opens Properties).
                let name = match inp.status {
                    DocStatus::Ready { name } => name.as_str(),
                    _ => "",
                };
                let rem = (left_slot.right() - ui.cursor().left() - 6.0).max(0.0);
                if !name.is_empty() && rem >= 48.0 {
                    let mut job = egui::text::LayoutJob::simple_singleline(name.to_owned(), FontId::proportional(11.5), *TEXT_DIM);
                    job.wrap = egui::text::TextWrapping::truncate_at_width((rem - 20.0).max(20.0));
                    let g = ui.painter().layout_job(job);
                    let w = (g.size().x + 14.0).min(rem);
                    let (fr, fresp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
                    let fh = motion::hover_t(ui, fresp.id.with("fh"), fresp.hovered());
                    if ui.is_rect_visible(fr) {
                        if fh > 0.01 {
                            ui.painter().rect_filled(fr, CornerRadius::same(RADIUS_SM), HOVER.gamma_multiply(fh));
                        }
                        ui.painter().galley(
                            Pos2::new(fr.left() + 7.0, fr.center().y - g.size().y * 0.5),
                            g,
                            motion::mix(*TEXT_DIM, *TEXT_STRONG, fh),
                        );
                    }
                    fresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipDocProps.get()));
                    let tip = inp
                        .doc
                        .map(|d| format!("{}\n{}", d.path.display(), T::TipDocProps.get()))
                        .unwrap_or_else(|| T::TipDocProps.get().to_owned());
                    if fresp.on_hover_text(tip).clicked() {
                        self.open_properties();
                    }
                }
            });
        }
    }

    // --------------------------------------------------------- file & main menus

    fn file_menu(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        ui.set_min_width(MAIN_MENU_W);
        if menu_item(ui, T::MenuOpen.get(), "Ctrl+O", false) {
            actions.push(UiAction::OpenDialog);
        }
        ui.add_enabled_ui(!inp.recent.is_empty(), |ui| {
            crate::ui::submenu(ui, T::MenuOpenRecent.get(), |ui| {
                ui.set_min_width(250.0);
                ui.set_max_width(400.0);
                for e in inp.recent {
                    let r = ui.add(Button::new(display_name(&e.path)).truncate());
                    if r.on_hover_text(e.path.display().to_string()).clicked() {
                        actions.push(UiAction::OpenPath(e.path.clone()));
                        ui.close();
                    }
                }
                ui.separator();
                if menu_item(ui, T::MenuClearRecent.get(), "", false) {
                    actions.push(UiAction::ClearRecent);
                }
            });
        });
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, T::MenuReload.get(), "F5", false) {
                actions.push(UiAction::Reload);
            }
        });
        ui.separator();
        crate::editui::menu_items(ui, inp.edit, has_doc, actions);
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, crate::print::text::T::MenuPrint.get(), crate::print::text::SHORTCUT, false) {
                actions.push(UiAction::Print);
            }
        });
        ui.separator();
        crate::pagetools::file_menu(ui, has_doc, actions);
        crate::app::compare_ui::menu_item(ui, has_doc);
        ui.separator();
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, T::MenuProperties.get(), "Ctrl+D", false) {
                self.dialog = Some(Dialog::Properties);
            }
        });
        crate::tabbar::menu_items(ui, !matches!(inp.status, DocStatus::Empty) || inp.tabs.is_some(), actions);
    }

    fn main_menu(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        ui.set_min_width(MAIN_MENU_W);
        if menu_item(ui, T::MenuOpen.get(), "Ctrl+O", false) {
            actions.push(UiAction::OpenDialog);
        }
        ui.add_enabled_ui(!inp.recent.is_empty(), |ui| {
            crate::ui::submenu(ui, T::MenuOpenRecent.get(), |ui| {
                ui.set_min_width(260.0);
                ui.set_max_width(420.0);
                for e in inp.recent {
                    let r = ui.add(Button::new(display_name(&e.path)).truncate());
                    if r.on_hover_text(e.path.display().to_string()).clicked() {
                        actions.push(UiAction::OpenPath(e.path.clone()));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button(T::MenuClearRecent.get()).clicked() {
                    actions.push(UiAction::ClearRecent);
                    ui.close();
                }
            });
        });
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, T::MenuReload.get(), "F5", false) {
                actions.push(UiAction::Reload);
            }
        });
        crate::editui::menu_items(ui, inp.edit, has_doc, actions);
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, crate::print::text::T::MenuPrint.get(), crate::print::text::SHORTCUT, false) {
                actions.push(UiAction::Print);
            }
        });
        crate::pagetools::file_menu(ui, has_doc, actions);
        crate::app::compare_ui::menu_item(ui, has_doc);
        crate::tabbar::menu_items(ui, !matches!(inp.status, DocStatus::Empty) || inp.tabs.is_some(), actions);
        ui.separator();
        crate::editui::undo_items(ui, inp.edit, has_doc, actions);
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, T::MenuFind.get(), "Ctrl+F", false) {
                self.open_search();
                actions.push(UiAction::Search(self.search_text.clone()));
            }
            ui.add_enabled_ui(inp.has_selection, |ui| {
                if menu_item(ui, T::MenuCopy.get(), "Ctrl+C", false) {
                    actions.push(UiAction::Copy);
                }
            });
            if menu_item(ui, T::MenuSelectAll.get(), "Ctrl+A", false) {
                actions.push(UiAction::SelectAll);
            }
        });
        crate::docextras_ui::menu_items(ui, inp, has_doc, actions);
        crate::content_tool_ui::menu_item(ui, has_doc);
        ui.separator();
        crate::editui::annotate_menu(ui, inp.edit, has_doc, actions);
        crate::forms_ui::menus(ui, inp.edit, has_doc, actions);
        crate::pagetools::menu(ui, has_doc, actions);
        crate::pagetools::document_menu(ui, has_doc, actions);
        crate::ocr_ui::menu(ui, has_doc, actions);
        ui.add_enabled_ui(has_doc, |ui| {
            crate::ui::submenu(ui, crate::prepress::T::Menu.get(), |ui| crate::prepress::menu(ui, &inp.prepress, actions));
        });
        crate::ui::submenu(ui, T::MenuView.get(), |ui| {
            ui.set_min_width(250.0);
            ui.add_enabled_ui(has_doc, |ui| {
                layout_items(ui, inp.page_mode, inp.paged, actions);
                ui.separator();
                crate::readmode::menu(ui, crate::settings::get().reading, actions);
                crate::app::reflow_ui::menu_item(ui, has_doc);
                ui.separator();
                if menu_item(ui, T::MenuRotateCw.get(), "Ctrl+R", false) {
                    actions.push(UiAction::Rotate(true));
                }
                if menu_item(ui, T::MenuRotateCcw.get(), "Ctrl+Shift+R", false) {
                    actions.push(UiAction::Rotate(false));
                }
                ui.separator();
                if menu_item(ui, T::MenuSelectTool.get(), "V", !inp.hand) {
                    actions.push(UiAction::SetHand(false));
                }
                if menu_item(ui, T::MenuHandTool.get(), "H", inp.hand) {
                    actions.push(UiAction::SetHand(true));
                }
                ui.separator();
                if menu_item(ui, T::MenuThumbnails.get(), "F4", self.sidebar) {
                    self.toggle_sidebar();
                }
                if menu_item(ui, T::MenuHideToolbar.get(), "F8", false) {
                    self.toolbar = false;
                }
                ui.separator();
                crate::pagetools::view_menu_item(ui, has_doc, actions);
                ui.separator();
                crate::workflow::view_menu_items(ui, has_doc, 0, actions);
                ui.separator();
                if menu_item(ui, crate::a11y::T::ReadAloud.get(), "Ctrl+Shift+B", false) {
                    actions.push(UiAction::ReadAloud(true));
                }
                if menu_item(ui, crate::a11y::T::StopReading.get(), "Ctrl+Shift+E", false) {
                    actions.push(UiAction::ReadAloud(false));
                }
            });
            if menu_item(ui, T::MenuFullScreen.get(), "F11", false) {
                actions.push(UiAction::ToggleFullscreen);
            }
            if menu_item(ui, T::MenuHud.get(), "F12", inp.hud_on) {
                actions.push(UiAction::ToggleHud);
            }
        });
        ui.separator();
        ui.add_enabled_ui(has_doc, |ui| {
            if menu_item(ui, T::MenuProperties.get(), "Ctrl+D", false) {
                self.dialog = Some(Dialog::Properties);
            }
            ui.add_enabled_ui(inp.signatures.any(), |ui| {
                if menu_item(ui, crate::signatures::menu_label(), "", false) {
                    self.dialog = None;
                    self.signatures.open = true;
                }
            });
        });
        crate::sign_dialog::menu(ui, has_doc, inp.signatures);
        if menu_item(ui, T::MenuSettings.get(), "Ctrl+,", false) {
            self.dialog = None;
            self.settings.open = true;
        }
        if menu_item(ui, T::MenuShortcuts.get(), "F1", false) {
            self.dialog = Some(Dialog::Shortcuts);
        }
        if menu_item(ui, T::MenuPalette.get(), "Ctrl+K", false) {
            actions.push(UiAction::OpenPalette);
        }
        ui.separator();
        self.install.menu(ui);
        crate::updater_ui::menu(ui);
    }

    // --------------------------------------------------- icon rail & sidebar

    fn nav_rail(&mut self, ui: &mut egui::Ui, outline_empty: bool, results: bool, extra: (bool, bool), layers: bool, signatures: bool) {
        use crate::nav::{tab_icon, tab_tip, tab_title, SideTab};
        let mut tabs = vec![SideTab::Pages, SideTab::Outline, SideTab::Comments];
        if results {
            tabs.push(SideTab::Results);
        }
        if extra.0 {
            tabs.push(SideTab::Attachments);
        }
        if layers {
            tabs.push(SideTab::Layers);
        }
        if signatures {
            tabs.push(SideTab::Signatures);
        }
        if extra.1 {
            tabs.push(SideTab::Tags);
        }

        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            for t in tabs {
                let active = self.sidebar && self.side_tab == t;
                let dim = t == SideTab::Outline && outline_empty;
                let title = tab_title(t);
                let tip = match tab_tip(t) {
                    Some(desc) => format!("{title} — {desc}"),
                    None => title.to_owned(),
                };
                if motion::rail_btn(ui, tab_icon(t), active, dim, &tip).clicked() {
                    if active {
                        self.sidebar = false;
                    } else {
                        self.sidebar = true;
                        self.side_tab = t;
                        self.thumb_follow = None;
                    }
                }
            }
        });

        // Bottom utility icons anchored at the bottom of the rail.
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if motion::rail_btn(ui, Icon::Settings, self.settings.open, false, T::MenuSettings.get()).clicked() {
                self.dialog = None;
                self.settings.toggle();
            }
            if motion::rail_btn(ui, Icon::Info, self.dialog == Some(Dialog::Properties), false, T::TipDocProps.get()).clicked() {
                self.open_properties();
            }
        });
    }

    /// The collapsible 244 pt side panel with a crisp titled header + close icon.
    fn side_panel(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) {
        // Panel header bar (38 pt).
        let header_r = ui
            .allocate_ui_with_layout(Vec2::new(ui.available_width(), 38.0), Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(12.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(crate::nav::tab_title(self.side_tab))
                            .font(crate::theme::semibold(13.0))
                            .color(TEXT_STRONG),
                    )
                    .selectable(false),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    if motion::icon_btn(ui, Icon::Close, Vec2::splat(24.0), false, T::TipClosePanel.get()).clicked() {
                        self.sidebar = false;
                    }
                    if self.side_tab == crate::nav::SideTab::Outline {
                        if motion::icon_btn(
                            ui,
                            Icon::EditText,
                            Vec2::splat(24.0),
                            false,
                            crate::bookmark_editor::text::T::Menu.get(),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::PageTool(crate::pagetools::Tool::Bookmarks));
                        }
                    }
                });
            })
            .response
            .rect;
        ui.painter().line_segment([header_r.left_bottom(), header_r.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));

        match self.side_tab {
            crate::nav::SideTab::Pages => self.thumbnails(ui, inp, vp),
            crate::nav::SideTab::Results => results_panel(ui, inp, actions),
            crate::nav::SideTab::Outline => {
                let mut nav_actions = Vec::new();
                crate::nav::outline_panel(ui, inp.nav, vp.current_page(), &mut nav_actions);
                actions.extend(nav_actions.into_iter().map(UiAction::Nav));
            }
            crate::nav::SideTab::Signatures => crate::sig_panel::panel(ui, inp.signatures, &mut self.signatures, vp),
            crate::nav::SideTab::Comments => crate::comments_panel::show_with(
                ui,
                inp.comments.as_ref(),
                &|p| inp.extras.page_label(p),
                &|p| crate::docextras_ui::page_name(inp, p),
                actions,
            ),
            crate::nav::SideTab::Layers => {
                if let Some(panel) = inp.layers {
                    let mut l_actions = Vec::new();
                    crate::layers_panel::show(ui, panel, &mut l_actions);
                    actions.extend(l_actions.into_iter().map(UiAction::Layers));
                }
            }
            crate::nav::SideTab::Attachments | crate::nav::SideTab::Tags => {
                let mut x_actions = Vec::new();
                let label = |p: usize| inp.extras.page_label(p);
                if self.side_tab == crate::nav::SideTab::Tags {
                    crate::tags_panel::panel(ui, inp.extras, vp.current_page(), &label, &mut x_actions);
                } else {
                    crate::attachments_panel::panel(ui, inp.extras, &label, &mut x_actions);
                }
                actions.extend(x_actions.into_iter().map(UiAction::Extras));
            }
        }
    }

    fn thumbnails(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport) {
        let n = vp.page_count();
        let Some(layout) = vp.layout().cloned() else { return };
        if n == 0 {
            return;
        }
        let cur = vp.current_page();
        let view_h = ui.available_height();
        let key = std::sync::Arc::as_ptr(&layout) as usize;
        let box_h = match self.thumb_box_h {
            Some((k, h)) if k == key => h,
            _ => {
                let h = thumb_box_height(layout.page_rects().iter().map(|r| (r.width(), r.height())));
                self.thumb_box_h = Some((key, h));
                h
            }
        };
        let thumb_box = Vec2::new(THUMB_BOX.x, box_h);
        let row_h = box_h + THUMB_ROW_EXTRA;
        let mut area = egui::ScrollArea::vertical().id_salt("thumbnail-list").auto_shrink(false);
        if cur != self.thumb_follow {
            self.thumb_follow = cur;
            if let Some(c) = cur {
                let (start, end) = self.thumb_rows;
                let inside = end > start && c > start && c + 1 < end;
                if !inside {
                    let y = (c as f32 * row_h - (view_h - row_h) * 0.5).max(0.0);
                    area = area.vertical_scroll_offset(y);
                }
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().scroll.fade.strength = 0.0;
        let mut go = None;
        let mut rows = (0, 0);
        area.show_rows(ui, row_h, n, |ui, range| {
            rows = (range.start, range.end);
            for i in range {
                let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                if crate::a11y::on(&resp) {
                    crate::a11y::row(&resp, &crate::docextras_ui::page_name(inp, i), Some(i) == cur);
                }
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let page = layout.page_rect(i);
                let aspect = (page.width() / page.height().max(1e-6)) as f32;
                let size = if aspect > thumb_box.x / thumb_box.y {
                    Vec2::new(thumb_box.x, thumb_box.x / aspect)
                } else {
                    Vec2::new(thumb_box.y * aspect, thumb_box.y)
                };
                let img = Rect::from_center_size(egui::pos2(cell.center().x, cell.top() + 12.0 + thumb_box.y * 0.5), size);
                let is_cur = Some(i) == cur;
                let hover = motion::hover_t(ui, resp.id.with("th"), resp.hovered());
                let p = ui.painter();

                // Soft elevated card container around thumbnail when active or hovered.
                let card = Rect::from_min_max(
                    Pos2::new(cell.left() + 10.0, cell.top() + 4.0),
                    Pos2::new(cell.right() - 10.0, cell.bottom() - 4.0),
                );
                if is_cur {
                    p.rect_filled(card, CornerRadius::same(RADIUS_LG), *ACCENT_SOFT);
                } else if hover > 0.01 {
                    p.rect_filled(card, CornerRadius::same(RADIUS_LG), HOVER.gamma_multiply(hover));
                }

                // Subtle drop shadow under the page sheet.
                if !crate::theme::is_high_contrast() {
                    let sh = img.translate(Vec2::new(0.0, 2.0)).expand(1.0);
                    let sh_alpha = if crate::theme::is_light() { 20 } else { 70 };
                    p.rect_filled(sh, CornerRadius::same(3), Color32::from_black_alpha(sh_alpha));
                }

                inp.thumbs.want(i as u32);
                match inp.thumbs.get(i as u32) {
                    Some(t) => {
                        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                        p.image(t.id(), img, uv, Color32::WHITE);
                    }
                    None => {
                        p.rect_filled(img, CornerRadius::same(2), *PLACEHOLDER);
                    }
                }
                let edge = if is_cur {
                    Stroke::new(2.0, *ACCENT)
                } else if hover > 0.2 {
                    Stroke::new(1.0, motion::mix(*PAGE_EDGE, *HOVER_EDGE, hover))
                } else {
                    Stroke::new(1.0, *PAGE_EDGE)
                };
                p.rect_stroke(img, CornerRadius::same(2), edge, StrokeKind::Outside);

                // Crisp page label pill below the thumbnail.
                let label_text = crate::docextras_ui::page_label(inp, i);
                let label_y = cell.top() + 12.0 + thumb_box.y + 13.0;
                if is_cur {
                    let g = p.layout_no_wrap(label_text, crate::theme::semibold(11.0), *crate::theme::ON_ACCENT_FILL);
                    let pill = Rect::from_center_size(Pos2::new(cell.center().x, label_y), Vec2::new((g.size().x + 14.0).max(26.0), 18.0));
                    p.rect_filled(pill, CornerRadius::same(9), *crate::theme::ACCENT_FILL);
                    p.galley(Pos2::new(pill.center().x - g.size().x * 0.5, pill.center().y - g.size().y * 0.5), g, *crate::theme::ON_ACCENT_FILL);
                } else {
                    p.text(
                        Pos2::new(cell.center().x, label_y),
                        Align2::CENTER_CENTER,
                        label_text,
                        FontId::proportional(11.5),
                        motion::mix(*TEXT_DIM, *TEXT, hover),
                    );
                }
                if resp.clicked() {
                    go = Some(i);
                }
            }
        });
        self.thumb_rows = rows;
        if let Some(i) = go {
            vp.go_to_page(i);
            self.thumb_follow = vp.current_page();
        }
    }

    // -------------------------------------------------------------- welcome

    fn welcome(&mut self, ui: &mut egui::Ui, rect: Rect, inp: &UiInput, actions: &mut Vec<UiAction>) {
        use crate::create_export::Create;
        use crate::pagetools::Tool;

        let max_w = 820.0_f32.min(rect.width() - 48.0).max(280.0);
        let pad_x = ((rect.width() - max_w) * 0.5).max(16.0);
        let content_rect = Rect::from_min_max(Pos2::new(rect.left() + pad_x, rect.top()), Pos2::new(rect.right() - pad_x, rect.bottom()));

        ui.scope_builder(UiBuilder::new().max_rect(content_rect), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("welcome-dashboard-scroll")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.set_width(max_w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let top_pad = if rect.height() > 680.0 { 36.0 } else { 20.0 };
                    ui.add_space(top_pad);

                    // ── Hero Open / Drop Card ──────────────────────────────
                    Frame::new()
                        .fill(*CARD_BG)
                        .stroke(Stroke::new(1.0, *CARD_EDGE))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::symmetric(28, 24))
                        .show(ui, |ui| {
                            ui.set_width((max_w - 56.0).max(200.0));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 18.0;
                                if let Some(tex) = motion::brand_logo(ui.ctx(), true) {
                                    let (lr, _) = ui.allocate_exact_size(Vec2::splat(54.0), Sense::hover());
                                    ui.painter().image(
                                        tex.id(),
                                        lr,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                }
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Velor")
                                                .font(crate::theme::semibold(22.0))
                                                .color(TEXT_STRONG),
                                        )
                                        .selectable(false),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(T::WelcomeSubtitle.get())
                                                .size(13.0)
                                                .color(TEXT_DIM),
                                        )
                                        .selectable(false),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(T::WelcomeHint.get())
                                                .size(12.0)
                                                .color(TEXT_DISABLED),
                                        )
                                        .selectable(false),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let open = motion::primary_btn(ui, T::WelcomeOpen.get(), Vec2::new(148.0, 38.0));
                                    if open.on_hover_text("Ctrl+O").clicked() {
                                        actions.push(UiAction::OpenDialog);
                                    }
                                });
                            });
                        });

                    ui.add_space(26.0);

                    // ── Quick Tools 3×2 Card Grid ─────
                    ui.add(
                        egui::Label::new(
                            RichText::new(T::QuickTools.get())
                                .font(crate::theme::semibold(11.0))
                                .color(TEXT_DIM),
                        )
                        .selectable(false),
                    );
                    ui.add_space(10.0);

                    let cols: usize = if max_w >= 640.0 { 3 } else if max_w >= 420.0 { 2 } else { 1 };
                    let gap = 12.0_f32;
                    let card_w = ((max_w - gap * (cols as f32 - 1.0)) / cols as f32).floor();
                    let card_h = 74.0_f32;
                    let tools: [(Icon, T, T, fn(&mut Vec<UiAction>)); 6] = [
                        (Icon::Merge, T::ToolMergeTitle, T::ToolMergeDesc, |a| a.push(UiAction::PageTool(Tool::Merge))),
                        (Icon::AddImage, T::ToolImagesTitle, T::ToolImagesDesc, |a| {
                            a.push(UiAction::PageTool(Tool::Create(Create::Images)))
                        }),
                        (Icon::BlankPage, T::ToolBlankTitle, T::ToolBlankDesc, |a| {
                            a.push(UiAction::PageTool(Tool::Create(Create::Blank)))
                        }),
                        (Icon::FileDoc, T::ToolTextTitle, T::ToolTextDesc, |a| {
                            a.push(UiAction::PageTool(Tool::Create(Create::Text)))
                        }),
                        (Icon::Snapshot, T::ToolClipTitle, T::ToolClipDesc, |a| {
                            a.push(UiAction::PageTool(Tool::Create(Create::Clipboard)))
                        }),
                        (Icon::Compare, T::ToolCompareTitle, T::ToolCompareDesc, |_| crate::app::compare_ui::request_open()),
                    ];
                    for row in tools.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &(icon, title, desc, trigger) in row {
                                if welcome_tool_card(ui, Vec2::new(card_w, card_h), icon, title.get(), desc.get()) {
                                    trigger(actions);
                                }
                            }
                        });
                        ui.add_space(gap);
                    }

                    ui.add_space(18.0);

                    // ── Recent Documents Section ───────────────────────────
                    let recent = &inp.recent[..inp.recent.len().min(8)];
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(T::Recent.get())
                                    .font(crate::theme::semibold(11.0))
                                    .color(TEXT_DIM),
                            )
                            .selectable(false),
                        );
                        if !recent.is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let clear = ui.add(
                                    Button::new(RichText::new(T::Clear.get()).size(11.5).color(TEXT_DIM))
                                        .frame(false)
                                        .min_size(Vec2::new(0.0, 22.0)),
                                );
                                if clear.clicked() {
                                    actions.push(UiAction::ClearRecent);
                                }
                            });
                        }
                    });
                    ui.add_space(8.0);

                    Frame::new()
                        .fill(*CARD_BG)
                        .stroke(Stroke::new(1.0, *CARD_EDGE))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width((max_w - 16.0).max(200.0));
                            ui.spacing_mut().item_spacing.y = 2.0;
                            if recent.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.add(egui::Label::new(RichText::new(T::NoRecentHint.get()).color(TEXT_DISABLED)).selectable(false));
                                });
                                ui.add_space(18.0);
                            } else {
                                for (idx, e) in recent.iter().enumerate() {
                                    if idx > 0 {
                                        let sep = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover()).0;
                                        ui.painter().rect_filled(sep.shrink2(Vec2::new(10.0, 0.0)), CornerRadius::ZERO, *CHROME_EDGE);
                                    }
                                    if recent_row(ui, e) {
                                        actions.push(UiAction::OpenPath(e.path.clone()));
                                    }
                                }
                            }
                        });
                    ui.add_space(28.0);
                });
        });
    }

    // --------------------------------------------------------------- search

    /// The sleek floating search bar in the top-right corner of the page area.
    fn search_bar(&mut self, ctx: &egui::Context, rect: Rect, inp: &UiInput, actions: &mut Vec<UiAction>) -> Option<Rect> {
        if !self.search_open {
            return None;
        }
        let id = Id::unique("search_field");
        let st = inp.search;
        let frame = crate::toolkit::floating_frame(ctx).inner_margin(Margin::symmetric(10, 8));
        let mut close = false;
        let area = egui::Area::new(Id::unique("search-bar"))
            .order(egui::Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(egui::pos2(rect.right() - 14.0, rect.top() + 12.0))
            .show(ctx, |ui| {
                let fade = motion::fade_in(ui, Id::unique("search-bar-fade"));
                if fade < 1.0 {
                    ui.multiply_opacity(fade);
                }
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        if self.focus_search > 0 {
                            ui.ctx().memory_mut(|m| m.request_focus(id));
                        }
                        let (ic_r, _) = ui.allocate_exact_size(Vec2::new(20.0, 28.0), Sense::hover());
                        icons::paint(ui.painter(), Rect::from_center_size(ic_r.center(), Vec2::splat(14.5)), Icon::Search, *TEXT_DIM);

                        let r = ui.add(
                            TextEdit::singleline(&mut self.search_text)
                                .id(id)
                                .desired_width(194.0)
                                .margin(Margin::symmetric(7, 5))
                                .hint_text(T::SearchHint.get()),
                        );
                        crate::a11y::label(&r, egui::accesskit::Role::SearchInput, T::SearchHint.get());
                        if self.focus_search > 0 {
                            if r.has_focus() {
                                self.focus_search = 0;
                            } else {
                                self.focus_search -= 1;
                                ui.ctx().request_repaint();
                            }
                        }
                        select_all_on_focus(ui, &r, id, &self.search_text);
                        if r.changed() {
                            actions.push(UiAction::Search(self.search_text.clone()));
                        }

                        // Comparison option toggles (aligned 28pt height).
                        let o = &mut self.search_opts;
                        let mut changed = false;
                        for (on, label, tip) in [
                            (&mut o.case_sensitive, "Aa", T::SearchCase.get()),
                            (&mut o.whole_word, "ab", T::SearchWord.get()),
                            (&mut o.ignore_diacritics, "č=c", T::SearchDiacritics.get()),
                            (&mut o.regex, ".*", T::SearchRegex.get()),
                        ] {
                            if text_toggle(ui, label, *on, label == "ab", tip).clicked() {
                                *on = !*on;
                                changed = true;
                            }
                        }
                        if changed {
                            actions.push(UiAction::Search(self.search_text.clone()));
                        }
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            let back = ui.input(|i| i.modifiers.shift);
                            actions.push(if back { UiAction::SearchPrev } else { UiAction::SearchNext });
                            ui.ctx().memory_mut(|m| m.request_focus(id));
                        }

                        let (label, color) = search_label(&st, self.search_text.trim().is_empty());
                        let (lr, _) = ui.allocate_exact_size(Vec2::new(88.0, 28.0), Sense::hover());
                        ui.painter().text(lr.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.0), color);

                        motion::v_divider(ui, 18.0, 2.0);

                        ui.add_enabled_ui(st.count > 0, |ui| {
                            if motion::icon_btn(ui, Icon::Up, Vec2::splat(28.0), false, T::SearchPrev.get()).clicked() {
                                actions.push(UiAction::SearchPrev);
                            }
                            if motion::icon_btn(ui, Icon::Down, Vec2::splat(28.0), false, T::SearchNext.get()).clicked() {
                                actions.push(UiAction::SearchNext);
                            }
                        });
                        let listing = self.sidebar && self.side_tab == crate::nav::SideTab::Results;
                        if motion::icon_btn(ui, Icon::List, Vec2::splat(28.0), listing, T::SearchList.get()).clicked() {
                            if listing {
                                self.sidebar = false;
                            } else {
                                self.sidebar = true;
                                self.side_tab = crate::nav::SideTab::Results;
                            }
                        }
                        if motion::icon_btn(ui, Icon::Close, Vec2::splat(28.0), false, T::CloseEsc.get()).clicked() {
                            close = true;
                        }
                    });
                    if let Some(e) = inp.search_error.filter(|_| self.search_opts.regex) {
                        let first = e.lines().rev().find(|l| l.trim_start().starts_with("error:")).unwrap_or(e).trim();
                        let first = first.strip_prefix("error:").unwrap_or(first).trim();
                        ui.add(egui::Label::new(RichText::new(T::SearchBadRegex.fill(&[&first])).size(11.5).color(*DANGER)).wrap());
                    }
                    crate::ocr_ui::search_offer(ui, &st, actions);
                    crate::search_scope::bar_row(ui, &self.search_text, self.search_opts, actions);
                });
            });
        if close {
            self.close_search();
            actions.push(UiAction::SearchClosed);
            return None;
        }
        Some(area.response.rect)
    }

    // -------------------------------------------------------------- dialogs

    fn dialogs(&mut self, ctx: &egui::Context, inp: &UiInput, vp: &Viewport) {
        let Some(dialog) = self.dialog else { return };
        let want_w = match dialog {
            Dialog::Shortcuts => 520.0,
            Dialog::Properties => 560.0,
        };
        let width = crate::toolkit::dialog_width(ctx, want_w);
        let r = egui::Modal::new(Id::unique("pdfrust-dialog"))
            .frame(crate::toolkit::dialog_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(110))
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 6.0;
                let title = match dialog {
                    Dialog::Shortcuts => T::MenuShortcuts.get(),
                    Dialog::Properties => T::MenuProperties.get(),
                };
                let mut close_x = false;
                crate::a11y::dialog_title(ui, title);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(title).font(crate::theme::semibold(17.0)).color(TEXT_STRONG))
                            .selectable(false),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if motion::icon_btn(ui, Icon::Close, Vec2::splat(28.0), false, T::Close.get()).clicked() {
                            close_x = true;
                        }
                    });
                });
                let sep = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover()).0;
                ui.painter().rect_filled(sep, CornerRadius::ZERO, *CHROME_EDGE);
                ui.add_space(6.0);

                match dialog {
                    Dialog::Shortcuts => {
                        let max_h = (ui.ctx().content_rect().height() - 210.0).clamp(180.0, 520.0);
                        crate::toolkit::scroll(ui, "pdfrust-shortcuts-scroll", max_h, |ui| {
                            egui::Grid::new("shortcut-grid").num_columns(2).spacing([20.0, 8.0]).show(ui, |ui| {
                                let l = crate::l10n::lang() as usize;
                                for (keys, what) in SHORTCUTS {
                                    let (keys, what) = (keys[l], what[l]);
                                    egui::Frame::new()
                                        .fill(*CHROME_BG)
                                        .stroke(Stroke::new(1.0, *CHROME_EDGE))
                                        .corner_radius(CornerRadius::same(RADIUS_SM))
                                        .inner_margin(Margin::symmetric(7, 3))
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(keys).font(crate::theme::semibold(11.5)).color(TEXT_STRONG),
                                                )
                                                .selectable(false),
                                            );
                                        });
                                    ui.add(egui::Label::new(RichText::new(what).color(TEXT)).selectable(false).wrap());
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    Dialog::Properties => crate::properties::show(ui, inp, vp),
                }
                ui.add_space(6.0);
                let sep2 = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover()).0;
                ui.painter().rect_filled(sep2, CornerRadius::ZERO, *CHROME_EDGE);
                ui.add_space(4.0);
                let close_btn = crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, T::Close.get()).clicked());
                close_x || close_btn
            });
        if r.inner || r.should_close() {
            self.dialog = None;
        }
    }

    // ------------------------------------------------------------ scrollbar

    fn scrollbar(&mut self, ui: &mut egui::Ui, vp: &mut Viewport, now: f64) -> (Rect, Color32) {
        let track = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(track, Sense::click_and_drag());
        crate::a11y::scrollbar(&resp, 0.0);
        let painter = ui.painter_at(track);
        let Some(layout) = ThumbLayout::for_viewport(track, vp) else {
            self.scrollbar_grab = None;
            return (track, *THUMB_IDLE);
        };
        let ThumbLayout { free, y_min, y_max, .. } = layout;
        let thumb = layout.thumb(track, vp.scroll().y);
        crate::a11y::scrollbar(&resp, if y_max > y_min { (vp.scroll().y - y_min) / (y_max - y_min) * 100.0 } else { 0.0 });

        if let Some(pos) = resp.interact_pointer_pos() {
            if resp.drag_started() || (resp.is_pointer_button_down_on() && self.scrollbar_grab.is_none()) {
                self.scrollbar_grab = Some(if thumb.contains(pos) { pos.y - thumb.top() } else { thumb.height() * 0.5 });
            }
            if let Some(grab) = self.scrollbar_grab {
                let top = (pos.y - grab) as f64 - track.top() as f64;
                let f = if free > 0.0 { (top / free).clamp(0.0, 1.0) } else { 0.0 };
                vp.set_scroll_y(y_min + f * (y_max - y_min), now);
            }
        }
        if !resp.is_pointer_button_down_on() {
            self.scrollbar_grab = None;
        }

        let color = if self.scrollbar_grab.is_some() {
            *THUMB_DRAGGED
        } else if resp.hovered() {
            *THUMB_HOVERED
        } else {
            *THUMB_IDLE
        };
        let thumb = layout.thumb(track, vp.scroll().y);
        if self.paint_scrollbar {
            painter.rect_filled(thumb, CornerRadius::same(THUMB_RADIUS as u8), color);
        }
        if self.scrollbar_grab.is_some() {
            if let Some(p) = vp.current_page() {
                page_pill(ui.ctx(), track, thumb, p + 1, vp.page_count());
            }
        }
        (track, color)
    }
}

// ------------------------------------------------------------------- widgets

/// A small toggle of the search bar showing `label` (a few characters).
fn text_toggle(ui: &mut egui::Ui, label: &str, on: bool, bounded: bool, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::click());
    let hover = motion::hover_t(ui, resp.id.with("tth"), resp.hovered() || resp.has_focus());
    let sel_t = motion::toggle_t(ui, resp.id.with("tts"), on);
    if ui.is_rect_visible(rect) {
        let bg = if resp.is_pointer_button_down_on() {
            *PRESSED
        } else if sel_t > 0.01 {
            motion::mix(HOVER.gamma_multiply(hover), *ACCENT_SOFT, sel_t)
        } else {
            HOVER.gamma_multiply(hover)
        };
        if bg.a() > 0 {
            ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), bg);
        }
        let color = motion::mix(motion::mix(*TEXT_DIM, *TEXT_STRONG, hover), *ACCENT, sel_t);
        let c = rect.center() - Vec2::new(0.0, if bounded { 1.5 } else { 0.0 });
        ui.painter().text(c, Align2::CENTER_CENTER, label, FontId::proportional(12.0), color);
        if bounded {
            let (y, x0, x1) = (rect.center().y + 6.5, rect.center().x - 7.0, rect.center().x + 7.0);
            let s = Stroke::new(1.0, color);
            ui.painter().line(vec![egui::pos2(x0, y - 2.5), egui::pos2(x0, y), egui::pos2(x1, y), egui::pos2(x1, y - 2.5)], s);
        }
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, tip));
    resp.on_hover_text(tip)
}

/// A field that gets the focus has its whole text selected, so that typing
/// replaces the value instead of adding to it.
fn select_all_on_focus(ui: &egui::Ui, r: &egui::Response, id: Id, text: &str) {
    if r.gained_focus() {
        let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(text)));
        state.store(ui.ctx(), id);
        ui.ctx().request_repaint();
    }
}

/// Interactive Quick Tool card on the Welcome Dashboard.
fn welcome_tool_card(ui: &mut egui::Ui, size: Vec2, icon: Icon, title: &str, desc: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = motion::hover_t(ui, resp.id.with("wtc"), resp.hovered() || resp.has_focus());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        motion::paint_card(p, rect, RADIUS_LG, hover, resp.is_pointer_button_down_on());
        // Accent-tinted rounded icon badge on the left.
        let badge = Rect::from_center_size(Pos2::new(rect.left() + 30.0, rect.center().y), Vec2::splat(36.0));
        let badge_fill = motion::mix(*ACCENT_SOFT, *ACCENT, hover * 0.14);
        p.rect_filled(badge, CornerRadius::same(RADIUS), badge_fill);
        icons::paint(p, Rect::from_center_size(badge.center(), Vec2::splat(17.0)), icon, *ACCENT);

        let text_x = badge.right() + 14.0;
        let max_w = (rect.right() - 14.0 - text_x).max(40.0);
        let mut tj = egui::text::LayoutJob::simple_singleline(title.to_owned(), crate::theme::semibold(13.0), motion::mix(*TEXT, *TEXT_STRONG, hover));
        tj.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        let tg = p.layout_job(tj);
        let mut dj = egui::text::LayoutJob::simple_singleline(desc.to_owned(), FontId::proportional(11.5), *TEXT_DIM);
        dj.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        let dg = p.layout_job(dj);

        let total_h = tg.size().y + 3.0 + dg.size().y;
        let top_y = rect.center().y - total_h * 0.5;
        let th = tg.size().y;
        p.galley(Pos2::new(text_x, top_y), tg, *TEXT_STRONG);
        p.galley(Pos2::new(text_x, top_y + th + 3.0), dg, *TEXT_DIM);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    resp.clicked()
}

/// The page layouts as menu lines, then page by page on or off.
fn layout_items(ui: &mut egui::Ui, mode: PageMode, paged: bool, actions: &mut Vec<UiAction>) {
    for (m, label, keys) in [
        (PageMode::Single, T::MenuOnePage.get(), "Ctrl+4"),
        (PageMode::Two, T::MenuTwoPages.get(), "Ctrl+5"),
        (PageMode::TwoCover, T::MenuTwoCover.get(), "Ctrl+6"),
    ] {
        if menu_item(ui, label, keys, mode == m) {
            actions.push(UiAction::SetPageMode(m));
        }
    }
    ui.separator();
    if menu_item(ui, T::MenuPaged.get(), "Ctrl+7", paged) {
        actions.push(UiAction::SetPaged(!paged));
    }
}

// ------------------------------------------------------------------ menus

/// Height of a menu row.
pub(crate) const MENU_ROW_H: f32 = 30.0;
const MENU_PAD_L: f32 = 12.0;
const MENU_PAD_R: f32 = 10.0;
const MENU_KEYS_GAP: f32 = 20.0;
const MENU_ROW_RADIUS: u8 = 6;
const MAIN_MENU_W: f32 = 276.0;
const SECTION_S: f32 = 0.18;
const HOVER_S: f32 = 0.08;
const FADE_S: f32 = 0.11;
const SECTION_GAP_ABOVE: f32 = 4.0;
const SECTION_GAP_BELOW: f32 = 6.0;
const TRAY_RADIUS: u8 = 7;
const TRAY_MARGIN: Margin = Margin { left: 10, right: 6, top: 4, bottom: 4 };

const KEEP_MENU_OPEN: &str = "pdfrust-keep-main-menu-open";
const OPEN_SECTION: &str = "pdfrust-menu-open-section";

#[cfg(not(test))]
static MENU_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
#[cfg(test)]
thread_local! {
    static MENU_MOTION: std::sync::atomic::AtomicBool = const { std::sync::atomic::AtomicBool::new(true) };
}

fn motion_cell<R>(f: impl FnOnce(&std::sync::atomic::AtomicBool) -> R) -> R {
    #[cfg(test)]
    return MENU_MOTION.with(f);
    #[cfg(not(test))]
    f(&MENU_MOTION)
}

/// Whether menus and chrome animate. Off for screenshots and when Windows'
/// animation effects are disabled.
pub fn set_menu_motion(on: bool) {
    motion_cell(|m| m.store(on, std::sync::atomic::Ordering::Relaxed));
    crate::motion::set_enabled(on);
}

fn menu_motion() -> bool {
    motion_cell(|m| m.load(std::sync::atomic::Ordering::Relaxed))
}

fn ease_out_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

fn section_ease(raw: f32, opening: bool) -> f32 {
    if opening { ease_out_cubic(raw) } else { 1.0 - ease_out_cubic(1.0 - raw) }
}

fn chevron_points(c: egui::Pos2, t: f32) -> [egui::Pos2; 3] {
    let (s, co) = (t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2).sin_cos();
    let at = |x: f32, y: f32| c + Vec2::new(x * co - y * s, x * s + y * co);
    [at(-1.75, -3.5), at(1.75, 0.0), at(-1.75, 3.5)]
}

fn paint_chevron(p: &egui::Painter, c: egui::Pos2, t: f32, color: Color32) {
    p.line(chevron_points(c, t).to_vec(), Stroke::new(1.45, color));
}

fn mix(a: impl Into<Color32>, b: impl Into<Color32>, t: f32) -> Color32 {
    a.into().lerp_to_gamma(b.into(), t.clamp(0.0, 1.0))
}

fn selected_keys_color() -> Color32 {
    mix(TEXT_DIM, TEXT, 0.45)
}

fn open_row_fill(hover: f32) -> Color32 {
    mix(HOVER, ACCENT_SOFT, 0.35 + 0.15 * hover)
}

fn separator_color() -> Color32 {
    if crate::theme::is_high_contrast() { *POPUP_EDGE } else { mix(POPUP_EDGE, POPUP_BG, 0.35) }
}

pub(crate) fn menu_style(s: &mut egui::Style) {
    let hc = crate::theme::is_high_contrast();
    s.spacing.button_padding = Vec2::new(MENU_PAD_L, 6.0);
    s.spacing.item_spacing = Vec2::new(6.0, 2.0);
    s.spacing.interact_size.y = MENU_ROW_H;
    s.spacing.menu_margin = Margin::same(8);
    let edge = |c: crate::theme::ThemeColor| if hc { Stroke::new(1.0, c) } else { Stroke::NONE };
    let w = &mut s.visuals.widgets;
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    w.inactive.bg_stroke = Stroke::NONE;
    w.hovered.bg_stroke = edge(HOVER_EDGE);
    w.active.bg_stroke = edge(ACCENT);
    w.open.bg_stroke = Stroke::NONE;
    w.inactive.bg_fill = mix(POPUP_BG, TEXT_DIM, 0.5);
    w.hovered.bg_fill = mix(POPUP_BG, TEXT_DIM, 0.62);
    w.active.bg_fill = mix(POPUP_BG, TEXT_DIM, 0.7);
    for v in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        v.corner_radius = CornerRadius::same(MENU_ROW_RADIUS);
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, separator_color());
    s.visuals.selection.bg_fill = *ACCENT_SOFT;
    s.visuals.selection.stroke = Stroke::new(1.0, *TEXT_STRONG);
}

pub(crate) fn show_menu<R>(popup: Popup<'_>, add: impl FnOnce(&mut egui::Ui) -> R) -> Option<egui::InnerResponse<R>> {
    popup.style(menu_style).frame(Frame::NONE).show(|ui| {
        let fade = menu_fade(ui);
        if fade < 1.0 {
            ui.multiply_opacity(fade);
        }
        Frame::popup(ui.style()).show(ui, add).inner
    })
}

fn menu_fade(ui: &egui::Ui) -> f32 {
    let id = ui.scope_id().with("pdfrust-menu-fade");
    let pass = ui.ctx().cumulative_pass_nr();
    let (now, half_frame) = ui.input(|i| (i.time, i.predicted_dt * 0.5));
    let since = ui.data_mut(|d| {
        let since = match d.get_temp::<(u64, f64)>(id) {
            Some((last, since)) if last.saturating_add(1) >= pass => since,
            _ => now,
        };
        d.insert_temp(id, (pass, since));
        since
    });
    if !menu_motion() {
        return 1.0;
    }
    let x = (((now - since) as f32 + half_frame) / FADE_S).clamp(0.0, 1.0);
    if x < 1.0 {
        ui.ctx().request_repaint();
    }
    ease_out_cubic(x)
}

fn menu_anim(ui: &egui::Ui, id: Id, on: bool, secs: f32) -> f32 {
    let pass = ui.ctx().cumulative_pass_nr();
    let seen = id.with("pdfrust-seen");
    let shown_before = ui.data_mut(|d| {
        let last = d.get_temp::<u64>(seen);
        d.insert_temp(seen, pass);
        last.is_some_and(|l| l.saturating_add(1) >= pass)
    });
    let secs = if shown_before && menu_motion() { secs } else { 0.0 };
    ui.ctx().animate_bool_with_time(id, on, secs)
}

fn paint_row(p: &egui::Painter, rect: Rect, hover: f32, pressed: bool, checked: bool) {
    let hc = crate::theme::is_high_contrast();
    let fill = match (checked, pressed) {
        (true, true) => mix(ACCENT_SOFT, ACCENT, 0.16),
        (true, false) => mix(ACCENT_SOFT, ACCENT, 0.08 * hover),
        (false, true) => *PRESSED,
        (false, false) => HOVER.gamma_multiply(hover),
    };
    let stroke = match (hc, checked) {
        (true, true) => Stroke::new(1.0, *ACCENT),
        (true, false) if hover > 0.5 || pressed => Stroke::new(1.0, *HOVER_EDGE),
        _ => Stroke::NONE,
    };
    if fill.a() > 0 || stroke != Stroke::NONE {
        p.rect(rect, CornerRadius::same(MENU_ROW_RADIUS), fill, stroke, StrokeKind::Inside);
    }
    if checked {
        let bar = Rect::from_center_size(egui::pos2(rect.left() + 4.25, rect.center().y), Vec2::new(2.5, 14.0));
        p.rect_filled(bar, CornerRadius::same(1), *ACCENT);
    }
}

fn menu_row(ui: &mut egui::Ui, label: &str, shortcut: &str, checked: bool) -> egui::Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(label.to_owned(), font.clone(), Color32::PLACEHOLDER);
    let keys = (!shortcut.is_empty()).then(|| ui.painter().layout_no_wrap(shortcut.to_owned(), font, Color32::PLACEHOLDER));
    let keys_w = keys.as_ref().map_or(0.0, |k| MENU_KEYS_GAP + k.size().x);
    let (rect, resp) = ui.allocate_at_least(Vec2::new(MENU_PAD_L + text.size().x + keys_w + MENU_PAD_R, MENU_ROW_H), Sense::click());
    let enabled = ui.is_enabled();
    let hover = menu_anim(ui, resp.id.with("pdfrust-hover"), enabled && (resp.hovered() || resp.has_focus()), HOVER_S);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        paint_row(p, rect, hover, enabled && resp.is_pointer_button_down_on(), checked);
        let label_color = if checked { *TEXT_STRONG } else { mix(TEXT, TEXT_STRONG, hover) };
        let y = rect.center().y;
        p.galley(egui::pos2(rect.left() + MENU_PAD_L, y - text.size().y * 0.5), text, label_color);
        if let Some(k) = keys {
            let color = if checked { selected_keys_color() } else { *TEXT_DIM };
            p.galley(egui::pos2(rect.right() - MENU_PAD_R - k.size().x, y - k.size().y * 0.5), k, color);
        }
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, checked, label));
    if !shortcut.is_empty() {
        resp.ctx.accesskit_node_builder(resp.id, |n| n.set_keyboard_shortcut(shortcut));
    }
    resp
}

pub(crate) fn submenu<R>(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<Option<R>> {
    let label: egui::WidgetText = label.into();
    let text = label.text();
    let level = ui.scope_id().with("pdfrust-menu-section");
    let me = egui::Id::unique(("pdfrust-menu-section", text));
    let key = level.with(text);
    let requested = ui.data(|d| d.get_temp::<String>(egui::Id::unique(OPEN_SECTION))).is_some_and(|s| s == text);
    if requested {
        ui.data_mut(|d| d.insert_temp(level, me));
    }
    let open = ui.data(|d| d.get_temp::<egui::Id>(level)) == Some(me);
    let raw = menu_anim(ui, key.with("pdfrust-open"), open, if requested { 0.0 } else { SECTION_S });
    let t = section_ease(raw, open);
    let row = section_row(ui, text, open, t);
    if requested && ui.is_visible() && !ui.is_sizing_pass() {
        row.scroll_to_me_animation(Some(Align::Min), egui::style::ScrollAnimation::none());
        ui.data_mut(|d| d.remove::<String>(egui::Id::unique(OPEN_SECTION)));
    }
    if row.clicked() {
        ui.data_mut(|d| {
            if open {
                d.remove::<egui::Id>(level);
            } else {
                d.insert_temp(level, me);
            }
            d.insert_temp(egui::Id::unique(KEEP_MENU_OPEN), true);
        });
        ui.ctx().request_repaint();
    }
    let inner = (open || raw > 0.001).then(|| section_body(ui, key, t, !(open && raw >= 0.999), add));
    egui::InnerResponse::new(inner, row)
}

fn section_row(ui: &mut egui::Ui, text: &str, open: bool, t: f32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), egui::TextStyle::Button.resolve(ui.style()), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_at_least(Vec2::new(MENU_PAD_L + galley.size().x + MENU_KEYS_GAP + 8.0 + MENU_PAD_R, MENU_ROW_H), Sense::click());
    let enabled = ui.is_enabled();
    let hover = menu_anim(ui, resp.id.with("pdfrust-hover"), enabled && (resp.hovered() || resp.has_focus()), HOVER_S);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hc = crate::theme::is_high_contrast();
        let fill = if enabled && resp.is_pointer_button_down_on() { *PRESSED } else { mix(HOVER.gamma_multiply(hover), open_row_fill(hover), t) };
        let stroke = if hc && hover > 0.5 { Stroke::new(1.0, *HOVER_EDGE) } else { Stroke::NONE };
        if fill.a() > 0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(MENU_ROW_RADIUS), fill, stroke, StrokeKind::Inside);
        }
        let y = rect.center().y;
        p.galley(egui::pos2(rect.left() + MENU_PAD_L, y - galley.size().y * 0.5), galley, mix(TEXT, TEXT_STRONG, hover.max(t)));
        paint_chevron(p, egui::pos2(rect.right() - 14.0, y), t, mix(mix(TEXT_DIM, TEXT, hover), ACCENT, t));
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, text));
    resp.ctx.accesskit_node_builder(resp.id, |n| n.set_expanded(open));
    resp
}

fn section_body<R>(ui: &mut egui::Ui, key: Id, t: f32, animating: bool, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let h_id = key.with("pdfrust-h");
    let spacing = ui.spacing().item_spacing.y;
    let origin = ui.cursor().min;
    let width = ui.available_width();
    let mut body = ui.new_child(
        UiBuilder::new().id_salt(key.with("pdfrust-body")).max_rect(Rect::from_min_size(origin, Vec2::new(width, f32::INFINITY))).layout(*ui.layout()),
    );
    if animating {
        let shown = ui.data(|d| d.get_temp::<f32>(h_id)).unwrap_or(0.0) * t;
        let clip = ui.clip_rect();
        body.set_clip_rect(clip.intersect(Rect::from_x_y_ranges(clip.x_range(), origin.y..=origin.y + shown)));
        body.multiply_opacity(t.powf(0.6));
    }
    body.add_space((SECTION_GAP_ABOVE - spacing).max(0.0));
    let bg = body.painter().add(egui::Shape::Noop);
    let framed = Frame::NONE.inner_margin(TRAY_MARGIN).show(&mut body, add);
    let tray = framed.response.rect;
    let hc = crate::theme::is_high_contrast();
    let recess = if hc {
        Color32::TRANSPARENT
    } else if crate::theme::is_light() {
        Color32::from_black_alpha(10)
    } else {
        Color32::from_black_alpha(26)
    };
    let rail_top = tray.top() + 6.0;
    let rail = Rect::from_min_max(egui::pos2(tray.left() + 3.0, rail_top), egui::pos2(tray.left() + 5.0, rail_top + ((tray.height() - 12.0) * t).max(0.0)));
    let rail_color = if hc { *ACCENT } else { ACCENT.gamma_multiply(0.45) };
    body.painter().set(
        bg,
        egui::Shape::Vec(vec![
            egui::Shape::rect_filled(tray, CornerRadius::same(TRAY_RADIUS), recess),
            egui::Shape::rect_filled(rail, CornerRadius::same(1), rail_color),
        ]),
    );
    let full = tray.bottom() + (SECTION_GAP_BELOW - spacing).max(0.0) - origin.y;
    ui.data_mut(|d| d.insert_temp(h_id, full));
    let grown = if animating { (full + spacing) * t } else { full + spacing };
    ui.expand_to_include_rect(Rect::from_min_size(origin, Vec2::new(body.min_rect().width(), (grown - spacing).max(0.0))));
    ui.add_space(grown);
    framed.inner
}

pub(crate) fn request_menu_section(ctx: &egui::Context, label: &str) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(OPEN_SECTION), label.to_owned()));
}

fn take_keep_menu_open(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(KEEP_MENU_OPEN))).unwrap_or(false)
}

pub(crate) fn menu_item(ui: &mut egui::Ui, label: &str, shortcut: &str, checked: bool) -> bool {
    let clicked = menu_row(ui, label, shortcut, checked).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

pub(crate) fn disclosure_button(ui: &mut egui::Ui, open: bool, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(22.0, 20.0), Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let hover = menu_anim(ui, resp.id.with("pdfrust-hover"), hot, HOVER_S);
    let t = section_ease(menu_anim(ui, resp.id.with("pdfrust-open"), open, SECTION_S), open);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let stroke = if crate::theme::is_high_contrast() && hot { Stroke::new(1.0, *HOVER_EDGE) } else { Stroke::NONE };
        if hover > 0.0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(4), HOVER.gamma_multiply(hover), stroke, StrokeKind::Inside);
        }
        paint_chevron(p, rect.center(), t, mix(TEXT_DIM, TEXT, hover.max(t)));
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    resp.ctx.accesskit_node_builder(resp.id, |n| n.set_expanded(open));
    resp.on_hover_text(tip)
}

fn search_label(st: &crate::search::Status, empty: bool) -> (String, Color32) {
    if empty || !st.active {
        return (String::new(), *TEXT_DIM);
    }
    let more = if st.truncated { "+" } else { "" };
    match (st.count, st.current) {
        (0, _) if st.running => (T::Searching.get().to_owned(), *TEXT_DIM),
        (0, _) => (T::NoResults.get().to_owned(), *DANGER),
        (n, Some(c)) => (format!("{} / {n}{more}", c + 1), *TEXT_DIM),
        (n, None) => (if st.truncated { N::ResultsMore } else { N::Results }.count(n as u64, &[]), *TEXT_DIM),
    }
}

fn display_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A recent document row inside the Welcome Dashboard's Recent card.
fn recent_row(ui: &mut egui::Ui, e: &Entry) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::click());
    let name_str = display_name(&e.path);
    let page_str = T::RecentPage.fill(&[&(e.page + 1)]);
    if crate::a11y::on(&resp) {
        crate::a11y::label(&resp, egui::accesskit::Role::Button, &format!("{name_str}, {page_str}"));
    }
    let hover = motion::hover_t(ui, resp.id.with("rrh"), resp.hovered() || resp.has_focus());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.is_pointer_button_down_on() {
            p.rect_filled(rect, CornerRadius::same(RADIUS), *PRESSED);
        } else if hover > 0.01 {
            p.rect_filled(rect, CornerRadius::same(RADIUS), HOVER.gamma_multiply(hover));
        }
        // Subtle document icon badge on the left.
        let ic_box = Rect::from_center_size(Pos2::new(rect.left() + 22.0, rect.center().y), Vec2::splat(28.0));
        p.rect_filled(ic_box, CornerRadius::same(RADIUS_SM), motion::mix(*SURFACE_BG, *ACCENT_SOFT, hover));
        icons::paint(
            p,
            Rect::from_center_size(ic_box.center(), Vec2::splat(15.0)),
            Icon::FileDoc,
            motion::mix(*TEXT_DIM, *ACCENT, hover),
        );

        // Page pill badge on the right.
        let pg_g = p.layout_no_wrap(page_str, FontId::proportional(11.0), *TEXT_DIM);
        let pg_w = pg_g.size().x + 14.0;
        let pg_r = Rect::from_min_size(Pos2::new(rect.right() - 12.0 - pg_w, rect.center().y - 9.5), Vec2::new(pg_w, 19.0));
        p.rect(pg_r, CornerRadius::same(9), *SURFACE_BG, Stroke::new(1.0, *CHROME_EDGE), StrokeKind::Inside);
        p.galley(Pos2::new(pg_r.left() + 7.0, pg_r.center().y - pg_g.size().y * 0.5), pg_g, *TEXT_DIM);

        // Filename + muted parent directory in the middle.
        let text_l = ic_box.right() + 12.0;
        let max_w = (pg_r.left() - 14.0 - text_l).max(40.0);
        let mut nj = egui::text::LayoutJob::simple_singleline(name_str, crate::theme::semibold(13.0), motion::mix(*TEXT, *TEXT_STRONG, hover));
        nj.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        let ng = p.layout_job(nj);
        let parent = e.path.parent().map(|d| d.display().to_string()).unwrap_or_default();
        if parent.is_empty() {
            p.galley(Pos2::new(text_l, rect.center().y - ng.size().y * 0.5), ng, *TEXT_STRONG);
        } else {
            let mut pj = egui::text::LayoutJob::simple_singleline(parent, FontId::proportional(11.0), *TEXT_DIM);
            pj.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
            let pg = p.layout_job(pj);
            let total_h = ng.size().y + 2.0 + pg.size().y;
            let top = rect.center().y - total_h * 0.5;
            let nh = ng.size().y;
            p.galley(Pos2::new(text_l, top), ng, *TEXT_STRONG);
            p.galley(Pos2::new(text_l, top + nh + 2.0), pg, *TEXT_DIM);
        }
    }
    resp.on_hover_text(e.path.display().to_string()).clicked()
}

fn error_card(ui: &mut egui::Ui, rect: Rect, name: &str, message: &str) {
    let painter = ui.painter_at(rect);
    let w = (rect.width() - 48.0).clamp(120.0, 520.0);
    let body = painter.layout(message.to_owned(), FontId::proportional(13.0), *TEXT_DIM, w - 44.0);
    let title = painter.layout(T::CouldNotOpen.fill(&[&name]), crate::theme::semibold(16.0), *DANGER, w - 44.0);
    let h = title.size().y + 10.0 + body.size().y + 44.0;
    let card = Rect::from_center_size(rect.center(), Vec2::new(w, h));
    painter.rect(card, CornerRadius::same(12), *CARD_BG, Stroke::new(1.0, *CARD_EDGE), StrokeKind::Inside);
    let mut p = card.min + Vec2::new(22.0, 22.0);
    let th = title.size().y;
    painter.galley(p, title, *DANGER);
    p.y += th + 10.0;
    painter.galley(p, body, *TEXT_DIM);
    painter.text(
        card.center_bottom() + Vec2::new(0.0, 22.0),
        Align2::CENTER_CENTER,
        T::ErrorHint.get(),
        FontId::proportional(12.5),
        *TEXT_DIM,
    );
}

fn results_panel(ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
    const ROW_H: f32 = 58.0;
    let hits = inp.search_hits;
    if hits.is_empty() {
        let (msg, color) = search_label(&inp.search, false);
        let r = ui.available_rect_before_wrap();
        ui.painter().text(egui::pos2(r.center().x, r.top() + 28.0), Align2::CENTER_CENTER, msg, FontId::proportional(12.5), color);
        return;
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().scroll.fade.strength = 0.0;
    let mut chosen = None;
    egui::ScrollArea::vertical().id_salt("search-results").auto_shrink(false).show_rows(ui, ROW_H, hits.len(), |ui, range| {
        for i in range {
            let hit = &hits[i];
            let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
            if crate::a11y::on(&resp) {
                let spoken = match &hit.snippet {
                    Some(s) => format!("{}: {}", crate::docextras_ui::page_name(inp, hit.page as usize), s.text),
                    None => crate::docextras_ui::page_name(inp, hit.page as usize),
                };
                crate::a11y::row(&resp, &spoken, Some(i) == inp.search.current);
            }
            if !ui.is_rect_visible(cell) {
                continue;
            }
            let is_cur = Some(i) == inp.search.current;
            let hover = motion::hover_t(ui, resp.id.with("srh"), resp.hovered());
            let p = ui.painter();
            let bg = cell.shrink2(Vec2::new(8.0, 2.0));
            if is_cur {
                p.rect_filled(bg, CornerRadius::same(RADIUS), *ACCENT_SOFT);
                let pill = Rect::from_center_size(Pos2::new(bg.left() + 2.5, bg.center().y), Vec2::new(2.5, 20.0));
                p.rect_filled(pill, CornerRadius::same(1), *ACCENT);
            } else if hover > 0.01 {
                p.rect_filled(bg, CornerRadius::same(RADIUS), HOVER.gamma_multiply(hover));
            }
            let inner = cell.shrink2(Vec2::new(16.0, 7.0));
            p.text(
                inner.left_top(),
                Align2::LEFT_TOP,
                crate::docextras_ui::page_name(inp, hit.page as usize),
                crate::theme::semibold(10.5),
                if is_cur { *ACCENT } else { *TEXT_DIM },
            );
            if let Some(s) = &hit.snippet {
                let mut job = egui::text::LayoutJob::default();
                job.wrap.max_width = inner.width();
                job.wrap.max_rows = 2;
                let font = FontId::proportional(12.0);
                let byte = |c: usize| s.text.char_indices().nth(c).map_or(s.text.len(), |(b, _)| b);
                let (a, b) = (byte(s.highlight.start), byte(s.highlight.end));
                let plain = egui::TextFormat { font_id: font.clone(), color: *TEXT, ..Default::default() };
                let marked = egui::TextFormat { font_id: font, color: *TEXT_STRONG, background: Color32::from_rgba_unmultiplied(245, 190, 40, 110), ..Default::default() };
                job.append(&s.text[..a], 0.0, plain.clone());
                job.append(&s.text[a..b], 0.0, marked);
                job.append(&s.text[b..], 0.0, plain);
                let galley = ui.painter().layout_job(job);
                ui.painter().with_clip_rect(cell).galley(egui::pos2(inner.left(), inner.top() + 16.0), galley, *TEXT);
            }
            if resp.clicked() {
                chosen = Some(i);
            }
        }
    });
    if let Some(i) = chosen {
        actions.push(UiAction::SearchSelect(i));
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn human_bytes(b: u64) -> String {
    crate::l10n::bytes(b)
}

fn page_pill(ctx: &egui::Context, track: Rect, thumb: Rect, page: usize, count: usize) {
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("page-pill")));
    let text = painter.layout_no_wrap(format!("{page} / {count}"), crate::theme::semibold(12.0), *TEXT_STRONG);
    let size = text.size() + Vec2::new(20.0, 12.0);
    let y = thumb.center().y.clamp(track.top() + size.y * 0.5, track.bottom() - size.y * 0.5);
    let rect = Rect::from_center_size(egui::pos2(track.left() - 10.0 - size.x * 0.5, y), size);
    painter.rect(rect, CornerRadius::same(RADIUS), *POPUP_BG, Stroke::new(1.0, *POPUP_EDGE), StrokeKind::Inside);
    painter.galley(rect.min + Vec2::new(10.0, 6.0), text, *TEXT_STRONG);
}

fn hud_overlay(ctx: &egui::Context, rect: Rect, h: &HudInfo, vp: &Viewport, text: &mut String) {
    let s = &h.stats;
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    let fps = if h.interval_avg_ms > 0.0 { 1000.0 / h.interval_avg_ms } else { 0.0 };
    let page = PageOf(vp.current_page().map(|p| (p + 1, vp.page_count())));
    text.clear();
    let _ = write!(
        text,
        "cpu frame {:5.2} ms avg {:6.2} max  ({} frames)\n\
         interval  {:5.2} ms avg {:6.2} max  {:5.1} fps\n\
         tiles     visible {}  missing {}  pending jobs {}\n\
         content   draft pages {}  stale tiles {}\n\
         vram      {:.1} MB   page cache {:.1} MB ram + {:.1} MB mapped\n\
         last tile {:.2} ms   animating {}\n\
         zoom      {:.1}%   page {}   viewport {}x{}\n\
         gpu       {}  ({})\n\
         frames drawn {}",
        h.cpu_avg_ms,
        h.cpu_max_ms,
        h.samples,
        h.interval_avg_ms,
        h.interval_max_ms,
        fps,
        s.visible_tiles,
        s.missing_tiles,
        s.pending_jobs,
        s.draft_pages,
        s.stale_tiles,
        mb(s.vram_bytes),
        mb(s.page_cache_bytes),
        mb(s.mapped_cache_bytes),
        s.last_tile_ms,
        s.animating,
        vp.zoom_relative() * 100.0,
        page,
        h.viewport_px.0,
        h.viewport_px.1,
        h.adapter,
        h.present_mode,
        h.frames_drawn,
    );
    egui::Area::new(Id::unique("hud"))
        .fixed_pos(rect.min + Vec2::new(10.0, 10.0))
        .interactable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(12, 12, 16, 224))
                .stroke(Stroke::new(1.0, *POPUP_EDGE))
                .corner_radius(CornerRadius::same(RADIUS))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(text.as_str()).font(FontId::monospace(11.0)).color(Color32::from_rgb(196, 214, 236)))
                            .selectable(false)
                            .wrap_mode(egui::TextWrapMode::Extend),
                    );
                });
        });
}

struct PageOf(Option<(usize, usize)>);

impl std::fmt::Display for PageOf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some((p, n)) => write!(f, "{p}/{n}"),
            None => f.write_str("–"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_layout_matches_the_scroll_position() {
        let track = Rect::from_min_size(egui::pos2(100.0, 30.0), Vec2::new(12.0, 500.0));
        let l = ThumbLayout::new(500.0, (0.0, 3000.0), 1000.0).unwrap();
        assert_eq!(l.thumb_h, 125.0);
        assert_eq!(l.free, 375.0);
        let top = l.thumb(track, 0.0);
        assert_eq!(top, Rect::from_min_size(egui::pos2(102.0, 30.0), Vec2::new(8.0, 125.0)));
        assert_eq!(l.thumb(track, 1500.0).top(), 30.0 + 187.5);
        assert_eq!(l.thumb(track, 3000.0).bottom(), 530.0);
        assert_eq!(l.thumb(track, 9e9).bottom(), 530.0, "clamped");
        assert_eq!(ThumbLayout::new(500.0, (0.0, 1e6), 100.0).unwrap().thumb_h, 24.0);
        assert!(ThumbLayout::new(500.0, (5.0, 5.0), 100.0).is_none());
        assert!(ThumbLayout::new(7.0, (0.0, 100.0), 100.0).is_none());
    }

    #[test]
    fn page_of_formats() {
        assert_eq!(PageOf(Some((3, 12))).to_string(), "3/12");
        assert_eq!(PageOf(None).to_string(), "–");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_bytes(512), "512 bytes");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(34_859_340), "33.2 MB");
        assert_eq!(human_bytes(5 << 30), "5.0 GB");
    }

    #[test]
    fn thumbnail_box_fits_the_tallest_page() {
        assert_eq!(thumb_box_height([(595.0, 842.0)].into_iter()), THUMB_BOX.y);
        let h = thumb_box_height([(842.0, 595.0), (1000.0, 500.0)].into_iter());
        assert!((h - THUMB_BOX.x * 595.0 / 842.0).abs() < 1e-3, "{h}");
        assert_eq!(thumb_box_height([(842.0, 595.0), (595.0, 842.0)].into_iter()), THUMB_BOX.y);
        assert_eq!(thumb_box_height([(10_000.0, 100.0)].into_iter()), 40.0);
    }

    #[test]
    fn search_label_says_what_was_found() {
        use crate::search::Status;
        let st = |count, current, running, truncated| Status { count, current, running, truncated, active: true, invalid: false };
        assert_eq!(search_label(&st(0, None, true, false), false).0, "Searching…");
        assert_eq!(search_label(&st(0, None, false, false), false), ("No results".to_owned(), *DANGER));
        assert_eq!(search_label(&st(27, Some(2), true, false), false).0, "3 / 27");
        assert_eq!(search_label(&st(20_000, Some(0), false, true), false).0, "1 / 20000+");
        assert_eq!(search_label(&st(5, Some(0), false, false), true).0, "", "empty field");
        assert_eq!(search_label(&Status::default(), false).0, "", "no search");
    }

    #[test]
    fn menu_easing_eases_out_both_ways() {
        assert_eq!((ease_out_cubic(0.0), ease_out_cubic(1.0)), (0.0, 1.0));
        assert_eq!(ease_out_cubic(0.5), 0.875);
        assert_eq!((ease_out_cubic(-1.0), ease_out_cubic(2.0)), (0.0, 1.0), "clamped");
        let steps: Vec<f32> = (0..=20).map(|i| ease_out_cubic(i as f32 / 20.0)).collect();
        assert!(steps.windows(2).all(|w| w[1] > w[0]), "rises all the way");
        for opening in [true, false] {
            let (shut, open) = (section_ease(0.0, opening), section_ease(1.0, opening));
            assert!((shut, open) == (0.0, 1.0), "{opening}: {shut} {open}");
        }
        assert!(section_ease(0.1, true) > 0.25);
        assert!(section_ease(0.9, false) < 0.75);
        assert!((section_ease(0.3, false) - (1.0 - ease_out_cubic(0.7))).abs() < 1e-6);
    }

    #[test]
    fn chevron_turns_from_right_to_down() {
        let c = egui::pos2(100.0, 50.0);
        let near = |a: egui::Pos2, b: egui::Pos2| (a - b).length() < 1e-4;
        let [a, tip, b] = chevron_points(c, 0.0);
        assert!(near(tip, c + Vec2::new(1.75, 0.0)) && near(a, c + Vec2::new(-1.75, -3.5)) && near(b, c + Vec2::new(-1.75, 3.5)));
        let [a, tip, b] = chevron_points(c, 1.0);
        assert!(near(tip, c + Vec2::new(0.0, 1.75)) && near(a, c + Vec2::new(3.5, -1.75)) && near(b, c + Vec2::new(-3.5, -1.75)), "{a:?} {tip:?} {b:?}");
        let [a, tip, b] = chevron_points(c, 0.5);
        assert!(((a - tip).length() - (Vec2::new(-1.75, -3.5) - Vec2::new(1.75, 0.0)).length()).abs() < 1e-4);
        assert!(((b - tip).length() - (a - tip).length()).abs() < 1e-4);
        assert!(tip.x > c.x && tip.y > c.y);
        assert!(chevron_points(c, 7.0).iter().zip(chevron_points(c, 1.0)).all(|(p, q)| near(*p, q)), "clamped");
    }

    #[test]
    fn menu_row_colours_are_readable() {
        use crate::theme::contrast;
        for light in [false, true] {
            crate::theme::set_light(light);
            let keys = contrast(selected_keys_color(), ACCENT_SOFT.get());
            assert!(keys >= 4.5, "light {light}: shortcut on a selected row {keys:.2}");
            for hover in [0.0, 1.0] {
                let r = contrast(TEXT_STRONG.get(), open_row_fill(hover));
                assert!(r >= 4.5, "light {light}: open section's label {r:.2}");
            }
            let r = contrast(TEXT_STRONG.get(), mix(ACCENT_SOFT, ACCENT, 0.16));
            assert!(r >= 4.5, "light {light}: pressed selected row {r:.2}");
        }
        crate::theme::set_light(false);
    }

    #[derive(Debug, Clone)]
    struct MenuRun {
        header: Rect,
        inner: Vec<Rect>,
        nested: Vec<Rect>,
        after: Rect,
        busy: bool,
    }

    fn run_menu(ctx: &egui::Context, time: f64, events: Vec<egui::Event>) -> MenuRun {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 900.0))),
            time: Some(time),
            predicted_dt: 1.0 / 60.0,
            events,
            ..Default::default()
        };
        let mut run = MenuRun { header: Rect::NOTHING, inner: Vec::new(), nested: Vec::new(), after: Rect::NOTHING, busy: false };
        let mut out = ctx.run_ui(raw, |ui| {
            ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                menu_style(ui.style_mut());
                ui.set_width(MAIN_MENU_W);
                menu_row(ui, "Open", "Ctrl+O", false);
                let mut inner = Vec::new();
                let mut nested = Vec::new();
                run.header = submenu(ui, "Section", |ui| {
                    inner.push(menu_row(ui, "One", "Ctrl+1", true).rect);
                    inner.push(menu_row(ui, "Two", "", false).rect);
                    submenu(ui, "Inner", |ui| {
                        nested.push(menu_row(ui, "Deep one", "", false).rect);
                        nested.push(menu_row(ui, "Deep two", "", false).rect);
                    });
                    inner.push(menu_row(ui, "Three", "", false).rect);
                })
                .response
                .rect;
                run.inner = inner;
                run.nested = nested;
                run.after = menu_row(ui, "After", "", false).rect;
            });
        });
        out.textures_delta.clear();
        run.busy = out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero());
        run
    }

    fn click(p: egui::Pos2) -> [Vec<egui::Event>; 2] {
        let button = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        [vec![egui::Event::PointerMoved(p), button(true)], vec![button(false)]]
    }

    fn settle(ctx: &egui::Context, t: &mut f64, max: usize) -> Vec<MenuRun> {
        let mut runs: Vec<MenuRun> = Vec::new();
        for _ in 0..max {
            *t += 1.0 / 60.0;
            let r = run_menu(ctx, *t, Vec::new());
            let idle = !r.busy && runs.last().is_some_and(|p| !p.busy);
            runs.push(r);
            if idle {
                break;
            }
        }
        runs
    }

    fn moving_frames(runs: &[MenuRun], spacing: f32) -> usize {
        let end = section_room(runs.last().unwrap(), spacing);
        runs.iter().filter(|r| (section_room(r, spacing) - end).abs() > 1e-3).count()
    }

    fn section_room(r: &MenuRun, spacing: f32) -> f32 {
        r.after.top() - r.header.bottom() - spacing
    }

    #[test]
    fn a_section_opens_and_closes_smoothly_then_rests() {
        let ctx = egui::Context::default();
        let spacing = 2.0;
        let mut t = 1.0;
        let shut = run_menu(&ctx, t, Vec::new());
        assert!(shut.inner.is_empty());
        assert_eq!(section_room(&shut, spacing), 0.0, "a shut section takes no room");
        assert!(!settle(&ctx, &mut t, 10).last().unwrap().busy, "nothing moves: no frames asked for");
        assert_eq!(shut.header.height(), MENU_ROW_H);
        assert_eq!(shut.header.width(), MAIN_MENU_W, "rows are as wide as the menu");

        for events in click(shut.header.center()) {
            t += 1.0 / 60.0;
            run_menu(&ctx, t, events);
        }
        let runs = settle(&ctx, &mut t, 60);
        let end = runs.last().unwrap().clone();
        assert!(!end.busy, "the animation ends: no more frames asked for");
        let moving = moving_frames(&runs, spacing);
        assert!((6..=14).contains(&moving), "about {SECTION_S} s at 60 Hz: {moving} frames");
        let rooms: Vec<f32> = runs.iter().map(|r| section_room(r, spacing)).collect();
        assert!(rooms.windows(2).all(|w| w[1] >= w[0] - 1e-3), "grows without going back: {rooms:?}");
        assert!(rooms[0] > 0.0 && rooms[0] < rooms[rooms.len() - 1] * 0.6, "starts small: {rooms:?}");

        let (first, last) = (end.inner[0], *end.inner.last().unwrap());
        assert_eq!(first.top() - end.header.bottom(), SECTION_GAP_ABOVE + TRAY_MARGIN.top as f32);
        assert_eq!(end.after.top() - last.bottom(), TRAY_MARGIN.bottom as f32 + SECTION_GAP_BELOW);
        assert_eq!(first.left() - end.header.left(), TRAY_MARGIN.left as f32, "indented");
        assert_eq!(end.header.right() - first.right(), TRAY_MARGIN.right as f32);
        assert!(end.nested.is_empty(), "the nested section stays shut");

        for events in click(end.header.center()) {
            t += 1.0 / 60.0;
            run_menu(&ctx, t, events);
        }
        let runs = settle(&ctx, &mut t, 60);
        let rooms: Vec<f32> = runs.iter().map(|r| section_room(r, spacing)).collect();
        assert!(rooms.windows(2).all(|w| w[1] <= w[0] + 1e-3), "shrinks without going back: {rooms:?}");
        assert!((6..=14).contains(&moving_frames(&runs, spacing)), "{rooms:?}");
        let end = runs.last().unwrap();
        assert!(!end.busy && end.inner.is_empty() && section_room(end, spacing) == 0.0, "{rooms:?}");
    }

    #[test]
    fn a_nested_section_grows_its_parent_without_clipping() {
        let ctx = egui::Context::default();
        let mut t = 1.0;
        request_menu_section(&ctx, "Section");
        let open = run_menu(&ctx, t, Vec::new());
        assert_eq!(open.inner.len(), 3, "open at once");
        let runs = settle(&ctx, &mut t, 10);
        assert!(!runs.last().unwrap().busy && moving_frames(&runs, 2.0) == 0, "no animation for a requested section");
        assert_eq!(section_room(&runs[0], 2.0), section_room(&open, 2.0));
        let open = &runs[0];
        let inner_row = Rect::from_min_max(
            egui::pos2(open.inner[0].left(), open.inner[1].bottom() + 2.0),
            egui::pos2(open.inner[0].right(), open.inner[1].bottom() + 2.0 + MENU_ROW_H),
        );
        for events in click(inner_row.center()) {
            t += 1.0 / 60.0;
            run_menu(&ctx, t, events);
        }
        let runs = settle(&ctx, &mut t, 60);
        assert!(moving_frames(&runs, 2.0) > 3, "the nested section animates");
        for r in &runs {
            let last = *r.inner.last().unwrap();
            assert_eq!(r.after.top() - last.bottom(), TRAY_MARGIN.bottom as f32 + SECTION_GAP_BELOW, "the outer section fits its contents");
        }
        let end = runs.last().unwrap();
        assert_eq!(end.nested.len(), 2);
        let below = end.inner.last().unwrap();
        assert!(end.nested.iter().all(|n| n.bottom() < below.top()), "the nested rows sit above the outer section's last row");
        assert_eq!(end.nested[0].left() - end.inner[0].left(), TRAY_MARGIN.left as f32, "indented once more");
    }

    #[test]
    fn without_motion_a_section_opens_at_once() {
        set_menu_motion(false);
        let ctx = egui::Context::default();
        let mut t = 1.0;
        let shut = run_menu(&ctx, t, Vec::new());
        for events in click(shut.header.center()) {
            t += 1.0 / 60.0;
            run_menu(&ctx, t, events);
        }
        let runs = settle(&ctx, &mut t, 10);
        set_menu_motion(true);
        assert_eq!(moving_frames(&runs, 2.0), 0, "settled on the first frame after the click");
        assert!(!runs.last().unwrap().busy);
        assert_eq!(runs[0].inner.len(), 3);
        assert_eq!(runs[0].after.top() - runs[0].inner.last().unwrap().bottom(), TRAY_MARGIN.bottom as f32 + SECTION_GAP_BELOW);
    }

    #[test]
    fn menus_fade_in_when_they_open_and_do_not_resume_stale_animations() {
        let ctx = egui::Context::default();
        let frame = |time: f64, f: &mut dyn FnMut(&mut egui::Ui)| {
            let raw = egui::RawInput { time: Some(time), predicted_dt: 1.0 / 60.0, ..Default::default() };
            ctx.run_ui(raw, |ui| f(ui)).textures_delta.clear();
        };
        let mut seen = Vec::new();
        for i in 0..12 {
            frame(1.0 + i as f64 / 60.0, &mut |ui| seen.push(menu_fade(ui)));
        }
        assert!(seen[0] > 0.0 && seen[0] < 0.3, "starts nearly invisible, but shows on its first frame: {}", seen[0]);
        assert!(seen.windows(2).all(|w| w[1] >= w[0]) && *seen.last().unwrap() == 1.0, "{seen:?}");
        frame(2.0, &mut |_| {});
        let mut again = 1.0;
        frame(2.1, &mut |ui| again = menu_fade(ui));
        assert!(again < 0.3, "shown again: fades in again ({again})");

        let id = Id::unique("test-row");
        let mut v = 0.0;
        frame(3.0, &mut |ui| v = menu_anim(ui, id, false, HOVER_S));
        frame(3.0 + 1.0 / 60.0, &mut |ui| v = menu_anim(ui, id, true, HOVER_S));
        assert!(v > 0.0 && v < 1.0, "animating: {v}");
        frame(3.0 + 2.0 / 60.0, &mut |_| {});
        frame(3.0 + 3.0 / 60.0, &mut |ui| v = menu_anim(ui, id, false, HOVER_S));
        assert_eq!(v, 0.0, "after a gap: at its end at once");
    }

    #[test]
    fn menu_rows_tell_screen_readers_their_state() {
        use egui::accesskit::{Role, Toggled};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let nodes = |time: f64| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 600.0))), time: Some(time), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                    menu_row(ui, "Fit width", "Ctrl+2", true);
                    submenu(ui, "View", |ui| menu_row(ui, "One page", "Ctrl+4", false));
                });
            });
            out.textures_delta.clear();
            out.platform_output.accesskit_update.expect("a tree").nodes
        };
        let find = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)], name: &str| {
            nodes.iter().find(|(_, n)| n.label() == Some(name)).map(|(_, n)| n.clone()).unwrap_or_else(|| panic!("no node {name}"))
        };
        let first = nodes(1.0);
        let fit = find(&first, "Fit width");
        assert_eq!((fit.role(), fit.toggled(), fit.keyboard_shortcut()), (Role::Button, Some(Toggled::True), Some("Ctrl+2")));
        let view = find(&first, "View");
        assert_eq!((view.role(), view.is_expanded()), (Role::Button, Some(false)));
        request_menu_section(&ctx, "View");
        let _ = nodes(1.1);
        let open = nodes(1.2);
        assert_eq!(find(&open, "View").is_expanded(), Some(true));
        assert_eq!(find(&open, "One page").toggled(), Some(Toggled::False));
    }

    #[test]
    fn dialogs_toggle() {
        let mut ui = Ui::new();
        assert!(!ui.dialog_open());
        ui.open_shortcuts();
        assert!(ui.dialog_open());
        ui.open_properties();
        assert_eq!(ui.dialog, Some(Dialog::Properties), "one dialog replaces the other");
        ui.open_properties();
        assert!(!ui.dialog_open(), "the same key closes it");
        ui.toggle_toolbar();
        assert!(!ui.toolbar_visible());
        ui.focus_page_field();
        assert!(ui.toolbar_visible(), "the page field needs the toolbar");
    }
}
