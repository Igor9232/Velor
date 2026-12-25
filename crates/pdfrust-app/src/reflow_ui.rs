//! View → Reflow (Ctrl+Shift+L): the shown document as continuous text set
//! to the window's width (`reflow.rs` makes the blocks), in the reading
//! mode's colours, at a text size of its own (Ctrl+wheel, Ctrl+plus /
//! minus / 0 change the text, not the page zoom). It starts at the page in
//! view and reads on as it is scrolled; earlier pages on request. Ctrl+F
//! finds in the reflowed text; the text is selectable and copies unless the
//! document forbids copying. Clicking the text marks a place: leaving
//! (Esc, the button, the shortcut) shows the pages there, else at the page
//! that was at the top. A reading aid: the bar says that layout and images
//! are simplified.
//!
//! A child of `app` (`app.rs` calls [`App::reflow_frame`],
//! [`App::reflow_toggle`], [`App::reflow_modal`] and [`ReflowUi::show`]).

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use pdfrust_core::PageSource;

use super::{now_secs, App, AppEvent};
use crate::icons::Icon;
use crate::l10n::Text;
use crate::reflow::{find_all, Builder, Kind, ReflowPage};
use crate::theme::{CHROME_BG, CHROME_EDGE, SURFACE_BG, TEXT, TEXT_DIM};
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Reflow", "Prilagođeni tekst";
        Simplified = "Reading view: the layout and images are simplified.", "Prikaz za čitanje: raspored i slike su pojednostavljeni.";
        Back = "Page view", "Prikaz stranica";
        BackTip = "Back to the pages, at the place you clicked (Esc)", "Natrag na stranice, na mjesto koje ste kliknuli (Esc)";
        Smaller = "Smaller text (Ctrl+\u{2212})", "Manji tekst (Ctrl+\u{2212})";
        Larger = "Larger text (Ctrl++)", "Veći tekst (Ctrl++)";
        Find = "Find", "Traži";
        FindTip = "Find in the text (Ctrl+F)", "Traži u tekstu (Ctrl+F)";
        FindHint = "Find in the text", "Traži u tekstu";
        // {0}: the current match, {1}: how many there are.
        Matches = "{0} of {1}", "{0} od {1}";
        NoMatches = "Not found", "Nije pronađeno";
        PrevMatch = "Previous (Shift+F3)", "Prethodni (Shift+F3)";
        NextMatch = "Next (F3, Enter)", "Sljedeći (F3, Enter)";
        // {0}: a page label or number.
        PageMarker = "Page {0}", "Stranica {0}";
        Earlier = "Show earlier pages", "Prikaži prethodne stranice";
        Loading = "Loading…", "Učitavam…";
        Limit = "The reading view holds this many pages at once. To read on, go back to the page view and open it again further on.", "Prikaz za čitanje odjednom drži ovoliko stranica. Za nastavak se vratite na prikaz stranica i ponovno ga otvorite dalje u dokumentu.";
        // {0}: the figure's description.
        Figure = "Figure: {0}", "Slika: {0}";
        FigureNoAlt = "Figure (no description)", "Slika (bez opisa)";
        EmptyPage = "(no text on this page)", "(na ovoj stranici nema teksta)";
        NoCopy = "The document does not allow copying its text.", "Dokument ne dopušta kopiranje teksta.";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// The shortcut that opens and closes the view.
pub const SHORTCUT: &str = "Ctrl+Shift+L";

/// View → Reflow asked for (set by the menu, taken each frame), and
/// whether the view is open (the menu's check mark).
static REQUEST: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);

/// The menu item (View menu).
pub fn menu_item(ui: &mut egui::Ui, has_doc: bool) {
    ui.add_enabled_ui(has_doc, |ui| {
        if crate::ui::menu_item(ui, T::Menu.get(), SHORTCUT, OPEN.load(Ordering::Relaxed)) {
            REQUEST.store(true, Ordering::Relaxed);
        }
    });
}

/// Pages and characters the view holds at most.
const MAX_PAGES: usize = 400;
const MAX_CHARS: usize = 4_000_000;
/// Pages asked for at a time.
const BATCH: usize = 3;
const DEFAULT_SIZE: f32 = 17.0;

#[derive(Default)]
struct Find {
    open: bool,
    text: String,
    focus: bool,
    /// (page, block, byte range) of every match, in reading order.
    hits: Vec<(usize, usize, Range<usize>)>,
    current: usize,
    /// The text and the pages the hits were found for.
    for_text: String,
    for_pages: usize,
    /// Bring the current match into view.
    reveal: bool,
}

#[derive(Default)]
pub(super) struct ReflowUi {
    open: bool,
    doc: Option<Arc<pdfrust_scene::Document>>,
    builder: Option<Builder>,
    name: String,
    pages: BTreeMap<usize, ReflowPage>,
    chars: usize,
    /// The page the view was opened at.
    start: usize,
    /// Pages asked for (and not arrived).
    asked: Vec<usize>,
    /// Ask for the pages after the last one / before the first one.
    want_next: bool,
    want_earlier: bool,
    /// The first page shown on the last run (to keep it in place when
    /// earlier pages arrive).
    last_lo: usize,
    keep: Option<usize>,
    size: f32,
    find: Find,
    /// The place clicked: page and rectangle (page space).
    clicked: Option<(usize, [f32; 4])>,
    /// The page at the top of the view.
    top: Option<usize>,
    /// Leave (asked from the view).
    leave: bool,
    copy_ok: bool,
    paper: Color32,
    ink: Color32,
}

impl ReflowUi {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// The pages shown: the run of pages there around the start page.
    fn shown(&self) -> Range<usize> {
        if !self.pages.contains_key(&self.start) {
            return self.start..self.start;
        }
        let mut lo = self.start;
        while lo > 0 && self.pages.contains_key(&(lo - 1)) {
            lo -= 1;
        }
        let mut hi = self.start + 1;
        while self.pages.contains_key(&hi) {
            hi += 1;
        }
        lo..hi
    }

    fn full(&self) -> bool {
        self.pages.len() >= MAX_PAGES || self.chars >= MAX_CHARS
    }
}

fn to_color(c: [f32; 3]) -> Color32 {
    let v = c.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
    Color32::from_rgb(v[0], v[1], v[2])
}

impl App {
    /// A dialog-like view is open (the app's shortcuts wait).
    pub(super) fn reflow_modal(&self) -> bool {
        self.reflow.open
    }

    /// Open the view at the page in view, or leave it.
    pub(super) fn reflow_toggle(&mut self) {
        if self.reflow.open {
            self.reflow_leave(true);
            return;
        }
        let Some(doc) = self.edit.doc.clone().filter(|_| self.has_doc()) else { return };
        let proxy = self.proxy.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = proxy.send_event(AppEvent::PageTools);
        });
        let Some(builder) = Builder::spawn(doc.clone(), wake) else { return };
        let start = self.vp.current_page().unwrap_or(0).min(doc.page_count().saturating_sub(1));
        let (paper, ink) = match crate::settings::get().reading.recolor() {
            Some(r) => (to_color(r.map_rgb([1.0; 3])), to_color(r.map_rgb([0.0; 3]))),
            // Day paper: white on a light theme; on a dark one a calm dark
            // page with the theme's own text, not a white glare.
            None if crate::theme::is_light() => (Color32::WHITE, Color32::from_rgb(0x1d, 0x1d, 0x1f)),
            None => (*SURFACE_BG, *TEXT),
        };
        let size = if self.reflow.size > 0.0 { self.reflow.size } else { DEFAULT_SIZE };
        let mut find = Find::default();
        if self.ui.search_open() && !self.ui.search_text().trim().is_empty() {
            find.open = true;
            find.text = self.ui.search_text().to_owned();
        }
        let pages: Vec<usize> = (start..(start + BATCH).min(doc.page_count())).collect();
        builder.want(pages.clone());
        self.reflow = ReflowUi {
            open: true,
            name: self.doc.as_ref().map(|d| crate::toolkit::file_name(&d.path)).unwrap_or_default(),
            doc: Some(doc),
            builder: Some(builder),
            start,
            asked: pages,
            last_lo: start,
            size,
            find,
            copy_ok: !self.edit.info.security.copy_denied(),
            paper,
            ink,
            ..Default::default()
        };
        OPEN.store(true, Ordering::Relaxed);
        self.ui_changed();
    }

    /// Close the view; with `jump`, show the place clicked (else the page
    /// that was at the top).
    fn reflow_leave(&mut self, jump: bool) {
        let r = std::mem::take(&mut self.reflow);
        self.reflow.size = r.size;
        OPEN.store(false, Ordering::Relaxed);
        if jump {
            match (r.clicked, r.top) {
                (Some((page, rect)), _) => self.reflow_reveal(page, rect),
                (None, Some(page)) => self.vp.go_to_page(page),
                (None, None) => self.vp.go_to_page(r.start),
            }
        }
        self.ui_changed();
    }

    /// Scroll the pages so that `rect` of `page` (its own space) is in view.
    fn reflow_reveal(&mut self, page: usize, rect: [f32; 4]) {
        let Some(layout) = self.vp.layout() else { return };
        if page >= layout.page_count() {
            return;
        }
        let pr = layout.page_rect(page);
        let inner = self.rotation.inner_size(pr.size());
        let r = pdfrust_core::kurbo::Rect::new(rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64);
        let r = self.rotation.map_rect(inner, r) + pr.origin().to_vec2();
        self.vp.go_to_page(page);
        self.vp.reveal(r, now_secs(self.epoch));
    }

    /// Each frame: the menu's request, the pages that arrived, the pages to
    /// ask for.
    pub(super) fn reflow_frame(&mut self) {
        if REQUEST.swap(false, Ordering::Relaxed) && (self.reflow.open || !self.modal_open()) {
            self.reflow_toggle();
        }
        if !self.reflow.open {
            return;
        }
        // The shown document went (another tab, closed, opened again).
        let same = match (&self.reflow.doc, &self.edit.doc) {
            (Some(a), Some(b)) => a.id() == b.id() && self.has_doc(),
            _ => false,
        };
        if !same {
            self.reflow_leave(false);
            return;
        }
        if std::mem::take(&mut self.reflow.leave) {
            self.reflow_leave(true);
            return;
        }
        let r = &mut self.reflow;
        let mut changed = false;
        if let Some(b) = &r.builder {
            while let Ok(p) = b.rx.try_recv() {
                r.asked.retain(|&x| x != p.page);
                r.chars += p.chars();
                r.pages.insert(p.page, p);
                changed = true;
            }
        }
        let count = r.doc.as_ref().map_or(0, |d| d.page_count());
        let shown = r.shown();
        let mut ask: Vec<usize> = Vec::new();
        if std::mem::take(&mut r.want_next) && !r.full() && shown.end < count && r.asked.is_empty() {
            ask.extend(shown.end..(shown.end + BATCH).min(count));
        }
        if std::mem::take(&mut r.want_earlier) && !r.full() && shown.start > 0 && r.asked.is_empty() {
            ask.extend(shown.start.saturating_sub(BATCH)..shown.start);
        }
        if !ask.is_empty() {
            if let Some(b) = &r.builder {
                b.want(ask.clone());
            }
            r.asked = ask;
            changed = true;
        }
        if changed {
            self.ui_changed();
        }
    }
}

impl ReflowUi {
    /// The view (inside the egui run).
    pub(super) fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        self.keys(ctx);
        self.update_hits();
        let screen = ctx.content_rect();
        let area = egui::Modal::default_area(Id::unique("pdfrust-reflow")).anchor(Align2::LEFT_TOP, Vec2::ZERO);
        egui::Modal::new(Id::unique("pdfrust-reflow"))
            .area(area)
            .frame(Frame::new().fill(self.paper))
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_max_size(screen.size());
                let bar_h = 44.0 + if self.find.open { 40.0 } else { 0.0 };
                let bar = Rect::from_min_size(screen.min, Vec2::new(screen.width(), bar_h));
                ui.painter().rect_filled(bar, CornerRadius::ZERO, *CHROME_BG);
                ui.painter().line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
                ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(Vec2::new(12.0, 6.0))), |ui| self.bar(ui));
                let body = Rect::from_min_max(Pos2::new(screen.left(), bar.bottom()), screen.max);
                ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| self.body(ui));
            });
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let (esc, find, bigger, smaller, reset, next, prev) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::COMMAND, Key::F),
                i.consume_key(Modifiers::COMMAND, Key::Plus) || i.consume_key(Modifiers::COMMAND, Key::Equals),
                i.consume_key(Modifiers::COMMAND, Key::Minus),
                i.consume_key(Modifiers::COMMAND, Key::Num0),
                i.consume_key(Modifiers::NONE, Key::F3),
                i.consume_key(Modifiers::SHIFT, Key::F3),
            )
        });
        if esc {
            if self.find.open {
                self.find.open = false;
            } else {
                self.leave = true;
                ctx.request_repaint();
            }
        }
        if find {
            self.find.open = true;
            self.find.focus = true;
        }
        if bigger {
            self.size = (self.size * 1.1).min(48.0);
        }
        if smaller {
            self.size = (self.size / 1.1).max(9.0);
        }
        if reset {
            self.size = DEFAULT_SIZE;
        }
        if next || prev {
            self.step(!prev);
        }
        // Ctrl+wheel: the text size.
        let z = ctx.input(|i| i.zoom_delta());
        if (z - 1.0).abs() > 1e-3 {
            self.size = (self.size * z).clamp(9.0, 48.0);
        }
    }

    fn step(&mut self, forward: bool) {
        let n = self.find.hits.len();
        if n == 0 {
            return;
        }
        self.find.current = if forward { (self.find.current + 1) % n } else { (self.find.current + n - 1) % n };
        self.find.reveal = true;
    }

    /// The matches again when the text or the pages changed.
    fn update_hits(&mut self) {
        let f = &mut self.find;
        if !f.open {
            f.hits.clear();
            return;
        }
        if f.for_text == f.text && f.for_pages == self.pages.len() {
            return;
        }
        let first = f.for_text != f.text;
        f.hits.clear();
        if !f.text.trim().is_empty() {
            for (pi, p) in &self.pages {
                for (bi, b) in p.blocks.iter().enumerate() {
                    for r in find_all(&b.text, f.text.trim()) {
                        f.hits.push((*pi, bi, r));
                    }
                }
            }
        }
        f.for_text = f.text.clone();
        f.for_pages = self.pages.len();
        if first {
            f.current = 0;
            f.reveal = !f.hits.is_empty();
        }
        f.current = f.current.min(f.hits.len().saturating_sub(1));
    }

    fn bar(&mut self, ui: &mut egui::Ui) {
        // The controls from the right first; the file name gets the room
        // left (cut short with an ellipsis), so a long name never runs
        // into Back, Find or the size buttons.
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if ui.button(T::Back.get()).on_hover_text(T::BackTip.get()).clicked() {
                    self.leave = true;
                }
                ui.separator();
                if ui.button(T::Find.get()).on_hover_text(T::FindTip.get()).clicked() {
                    self.find.open = !self.find.open;
                    self.find.focus = self.find.open;
                }
                ui.separator();
                if ui.button("A+").on_hover_text(T::Larger.get()).clicked() {
                    self.size = (self.size * 1.1).min(48.0);
                }
                ui.label(RichText::new(format!("{:.0}", self.size)).color(*TEXT_DIM));
                if ui.button("A\u{2212}").on_hover_text(T::Smaller.get()).clicked() {
                    self.size = (self.size / 1.1).max(9.0);
                }
                if !self.copy_ok {
                    ui.label(RichText::new(T::NoCopy.get()).color(*TEXT_DIM).size(crate::theme::LABEL));
                }
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                    let room = ui.available_width();
                    let simplified = ui.painter().layout_no_wrap(T::Simplified.get().to_owned(), FontId::proportional(crate::theme::LABEL), *TEXT_DIM).size().x;
                    ui.allocate_ui_with_layout(Vec2::new((room - simplified - 10.0).max(40.0), 24.0), egui::Layout::left_to_right(Align::Center), |ui| {
                        ui.set_max_width((room - simplified - 10.0).max(40.0));
                        ui.add(egui::Label::new(RichText::new(&self.name).color(*TEXT).size(crate::theme::BODY)).truncate().selectable(false));
                    });
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(RichText::new(T::Simplified.get()).color(*TEXT_DIM).size(crate::theme::LABEL)).truncate().selectable(false));
                });
            });
        });
        if self.find.open {
            ui.horizontal(|ui| {
                ui.set_height(32.0);
                let r = ui.add(egui::TextEdit::singleline(&mut self.find.text).margin(Margin::symmetric(8, 5)).desired_width(260.0).hint_text(T::FindHint.get()));
                if std::mem::take(&mut self.find.focus) {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    let back = ui.input(|i| i.modifiers.shift);
                    self.step(!back);
                    r.request_focus();
                }
                let n = self.find.hits.len();
                let status = if self.find.text.trim().is_empty() {
                    String::new()
                } else if n == 0 {
                    T::NoMatches.get().to_owned()
                } else {
                    T::Matches.fill(&[&(self.find.current + 1), &n])
                };
                let (prev, next) = ui
                    .add_enabled_ui(n > 0, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let p = crate::motion::icon_btn(ui, Icon::Up, Vec2::splat(26.0), false, T::PrevMatch.get()).clicked();
                        let x = crate::motion::icon_btn(ui, Icon::Down, Vec2::splat(26.0), false, T::NextMatch.get()).clicked();
                        (p, x)
                    })
                    .inner;
                if prev {
                    self.step(false);
                }
                if next {
                    self.step(true);
                }
                ui.label(RichText::new(status).color(*TEXT_DIM));
            });
        }
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        let size = self.size;
        let (paper, ink) = (self.paper, self.ink);
        let dim = ink.linear_multiply(0.55);
        let rule = ink.linear_multiply(0.18);
        let highlight = Color32::from_rgba_unmultiplied(250, 205, 60, 120);
        let current_hl = Color32::from_rgba_unmultiplied(245, 140, 30, 170);
        let shown = self.shown();
        if shown.start < self.last_lo {
            // Earlier pages arrived: the page that was first stays where it was.
            self.keep = Some(self.last_lo);
        }
        self.last_lo = shown.start;
        let count = self.doc.as_ref().map_or(0, |d| d.page_count());
        let width = ui.available_width();
        let column = (size * 36.0).min(width - 48.0).max(200.0);
        let margin = ((width - column) / 2.0).max(16.0);
        let mut top: Option<usize> = None;
        let mut clicked: Option<(usize, [f32; 4])> = None;
        let current = self.find.hits.get(self.find.current).cloned().filter(|_| self.find.open);
        let reveal = std::mem::take(&mut self.find.reveal);
        let keep = self.keep.take();
        let mut near_end = false;
        let mut earlier = false;
        egui::ScrollArea::vertical().id_salt("pdfrust-reflow-text").auto_shrink([false, false]).show_viewport(ui, |ui, view| {
            let origin = ui.cursor().min.y;
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(column);
                    ui.add_space(size);
                    if shown.start > 0 && !self.full() {
                        ui.vertical_centered(|ui| {
                            if ui.button(T::Earlier.get()).clicked() {
                                earlier = true;
                            }
                        });
                        ui.add_space(size);
                    }
                    for page in shown.clone() {
                        let Some(p) = self.pages.get(&page) else { continue };
                        // The page marker: a thin rule and the label.
                        let (mr, _) = ui.allocate_exact_size(Vec2::new(column, size * 1.6), Sense::hover());
                        let y = mr.center().y;
                        ui.painter().line_segment([Pos2::new(mr.left(), y), Pos2::new(mr.right(), y)], Stroke::new(1.0, rule));
                        let label = if p.label.is_empty() { (page + 1).to_string() } else { p.label.clone() };
                        let g = ui.painter().layout_no_wrap(T::PageMarker.fill(&[&label]), FontId::proportional(size * 0.68), dim);
                        let lr = Rect::from_center_size(mr.center(), g.size() + Vec2::new(16.0, 2.0));
                        ui.painter().rect_filled(lr, CornerRadius::ZERO, paper);
                        ui.painter().galley(lr.center() - g.size() / 2.0, g, dim);
                        if keep == Some(page) {
                            ui.scroll_to_rect(mr, Some(Align::TOP));
                        }
                        if mr.top() - origin <= view.top() + size {
                            top = Some(page);
                        }
                        if p.blocks.is_empty() {
                            ui.label(RichText::new(T::EmptyPage.get()).color(dim).size(size * 0.85));
                        }
                        for (bi, b) in p.blocks.iter().enumerate() {
                            let hits: Vec<(Range<usize>, bool)> = self
                                .find
                                .hits
                                .iter()
                                .enumerate()
                                .filter(|(_, (pg, bk, _))| *pg == page && *bk == bi)
                                .map(|(k, (_, _, r))| (r.clone(), k == self.find.current))
                                .collect();
                            let is_current = current.as_ref().is_some_and(|(pg, bk, _)| *pg == page && *bk == bi);
                            let resp = match &b.kind {
                                Kind::Heading(level) => {
                                    let k = [1.55, 1.35, 1.2, 1.1, 1.0, 1.0][(*level as usize).clamp(1, 6) - 1];
                                    ui.add_space(size * 0.5);
                                    let r = self.text_block(ui, &b.text, size * k, ink, true, &hits, highlight, current_hl);
                                    ui.add_space(size * 0.25);
                                    Some(r)
                                }
                                Kind::Paragraph => {
                                    let r = self.text_block(ui, &b.text, size, ink, false, &hits, highlight, current_hl);
                                    ui.add_space(size * 0.55);
                                    Some(r)
                                }
                                Kind::Item { label, depth } => {
                                    let r = ui
                                        .horizontal_top(|ui| {
                                            ui.add_space(size * 1.2 * *depth as f32);
                                            let lw = size * 1.6;
                                            let (lr, _) = ui.allocate_exact_size(Vec2::new(lw, size * 1.3), Sense::hover());
                                            ui.painter().text(lr.right_top() + Vec2::new(-size * 0.4, 0.0), Align2::RIGHT_TOP, label, FontId::proportional(size), ink);
                                            self.text_block(ui, &b.text, size, ink, false, &hits, highlight, current_hl)
                                        })
                                        .inner;
                                    ui.add_space(size * 0.25);
                                    Some(r)
                                }
                                Kind::Table(rows) => {
                                    self.table(ui, rows, size, ink, dim, rule, column, page, bi);
                                    ui.add_space(size * 0.6);
                                    None
                                }
                                Kind::Figure => {
                                    let text = if b.text.is_empty() { T::FigureNoAlt.get().to_owned() } else { T::Figure.fill(&[&b.text]) };
                                    let r = Frame::new()
                                        .fill(ink.linear_multiply(0.05))
                                        .stroke(Stroke::new(1.0, rule))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same((size * 0.6) as i8))
                                        .show(ui, |ui| {
                                            ui.set_width(column - size * 1.2);
                                            ui.add(egui::Label::new(RichText::new(text).italics().color(dim).size(size * 0.9)).wrap().selectable(self.copy_ok))
                                        })
                                        .inner;
                                    ui.add_space(size * 0.6);
                                    Some(r)
                                }
                            };
                            if let Some(r) = resp {
                                if is_current && reveal {
                                    r.scroll_to_me(Some(Align::Center));
                                }
                                if r.clicked() {
                                    let at = r.interact_pointer_pos().map_or(0, |pos| {
                                        let f = ((pos.y - r.rect.top()) / r.rect.height().max(1.0)).clamp(0.0, 1.0);
                                        (f * b.text.len() as f32) as usize
                                    });
                                    if let Some(place) = b.place(at) {
                                        clicked = Some((page, place));
                                    }
                                }
                            }
                        }
                    }
                    let bottom = ui.cursor().min.y - origin;
                    if shown.end < count {
                        if self.full() {
                            ui.add_space(size);
                            ui.label(RichText::new(T::Limit.get()).color(dim).size(size * 0.85));
                        } else {
                            ui.add_space(size);
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(size));
                                ui.label(RichText::new(T::Loading.get()).color(dim).size(size * 0.85));
                            });
                            if bottom - view.bottom() < view.height() * 1.5 {
                                near_end = true;
                            }
                        }
                    }
                    ui.add_space(size * 3.0);
                });
            });
        });
        if near_end {
            self.want_next = true;
            ui.ctx().request_repaint();
        }
        if earlier {
            self.want_earlier = true;
            ui.ctx().request_repaint();
        }
        if let Some(c) = clicked {
            self.clicked = Some(c);
        }
        if top.is_some() {
            self.top = top;
        }
        if self.want_next || self.want_earlier || self.leave {
            // The app takes them in its next frame (`reflow_frame`).
            ui.ctx().request_repaint();
        }
    }

    /// A paragraph or heading, with the matches marked.
    #[allow(clippy::too_many_arguments)]
    fn text_block(&self, ui: &mut egui::Ui, text: &str, size: f32, color: Color32, strong: bool, hits: &[(Range<usize>, bool)], hl: Color32, current: Color32) -> egui::Response {
        let mut job = LayoutJob::default();
        let format = |bg: Color32| TextFormat {
            font_id: FontId::proportional(size),
            color,
            background: bg,
            line_height: Some(size * if strong { 1.25 } else { 1.5 }),
            ..Default::default()
        };
        let mut at = 0;
        for (r, cur) in hits {
            if r.start < at || r.end > text.len() {
                continue;
            }
            job.append(&text[at..r.start], 0.0, format(Color32::TRANSPARENT));
            job.append(&text[r.clone()], 0.0, format(if *cur { current } else { hl }));
            at = r.end;
        }
        job.append(&text[at..], 0.0, format(Color32::TRANSPARENT));
        let label = egui::Label::new(job).wrap().selectable(self.copy_ok);
        let label = if self.copy_ok { label } else { label.sense(Sense::click()) };
        ui.add(label)
    }

    /// A table: a grid when its columns fit, else one row after the other.
    #[allow(clippy::too_many_arguments)]
    fn table(&self, ui: &mut egui::Ui, rows: &[Vec<String>], size: f32, ink: Color32, dim: Color32, rule: Color32, column: f32, page: usize, block: usize) {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let cell_w = column / cols as f32;
        let fits = cell_w >= size * 5.5;
        if fits {
            egui::Grid::new(("pdfrust-reflow-table", page, block)).striped(true).min_col_width(cell_w - 8.0).max_col_width(cell_w - 8.0).show(ui, |ui| {
                for (ri, row) in rows.iter().enumerate() {
                    for c in 0..cols {
                        let t = row.get(c).map(String::as_str).unwrap_or("");
                        let mut rt = RichText::new(t).size(size * 0.9).color(ink);
                        if ri == 0 {
                            rt = rt.strong();
                        }
                        ui.add(egui::Label::new(rt).wrap().selectable(self.copy_ok));
                    }
                    ui.end_row();
                }
            });
        } else {
            // Too wide: each row as its cells one below the other.
            let header = rows.first();
            for (ri, row) in rows.iter().enumerate().skip(1.min(rows.len() - 1)) {
                ui.painter().line_segment([ui.cursor().min, ui.cursor().min + Vec2::new(column, 0.0)], Stroke::new(1.0, rule));
                ui.add_space(4.0);
                for (c, t) in row.iter().enumerate() {
                    let head = header.filter(|_| ri > 0).and_then(|h| h.get(c)).filter(|h| !h.is_empty());
                    ui.horizontal_wrapped(|ui| {
                        if let Some(h) = head {
                            ui.add(egui::Label::new(RichText::new(format!("{h}:")).size(size * 0.85).color(dim)).selectable(self.copy_ok));
                        }
                        ui.add(egui::Label::new(RichText::new(t).size(size * 0.9).color(ink)).wrap().selectable(self.copy_ok));
                    });
                }
                ui.add_space(4.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_in_both_languages() {
        text::check_texts();
    }

    #[test]
    fn the_shown_run_of_pages() {
        let mut r = ReflowUi { start: 5, ..Default::default() };
        assert_eq!(r.shown(), 5..5);
        for p in [3, 4, 5, 6, 8] {
            r.pages.insert(p, ReflowPage { page: p, label: String::new(), blocks: Vec::new() });
        }
        assert_eq!(r.shown(), 3..7);
        assert!(!r.full());
    }
}
