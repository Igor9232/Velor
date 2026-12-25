//! Document navigation: the outline (bookmarks) in the side panel, link
//! annotations on the pages, a back/forward history of places, and the
//! dialogs that guard external links.
//!
//! Nothing here runs until it is used: the outline is read when the
//! "Outline" tab is first shown, the links of a page when the pointer is
//! first over that page, both on one background thread (`pdfrust-nav`).
//! Pages are never interpreted for this (`Document::outline` and
//! `Document::page_links` read objects only), and nothing is drawn on the
//! pages: links only change the pointer and act on clicks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontId, Frame, Id, Margin, Rect, RichText, Sense, Stroke, Vec2};
use pdfrust_core::kurbo::Point;
use pdfrust_scene::{Dest, Document, Link, OutlineItem, Target};

use crate::l10n::{texts, Text};
use crate::theme::{ACCENT, ACCENT_SOFT, HOVER, ON_ACCENT, POPUP_BG, POPUP_EDGE, RADIUS, TEXT, TEXT_DIM, TEXT_DISABLED};

// Every string of this feature the user sees.
texts! { pub enum T {
    TabPages = "Pages", "Stranice";
    TabOutline = "Outline", "Sadržaj";
    TabOutlineTip = "Bookmarks of the document", "Oznake dokumenta";
    TabResults = "Results", "Rezultati";
    TabResultsTip = "Search results", "Rezultati pretraživanja";
    OutlineLoading = "Reading the outline…", "Čitanje sadržaja…";
    OutlineNone = "No outline", "Nema sadržaja";
    OutlineNoneHint = "This document has no bookmarks.", "Ovaj dokument nema oznaka.";
    OpenTitle = "Open link", "Otvaranje poveznice";
    OpenQuestion = "Open this address in your browser?", "Otvoriti ovu adresu u pregledniku?";
    OpenButton = "Open", "Otvori";
    CancelButton = "Cancel", "Odustani";
    CloseButton = "Close", "Zatvori";
    BlockedTitle = "Link not opened", "Poveznica nije otvorena";
    // `{0}`: the link's scheme or kind ("javascript", "file", "launch", ...).
    BlockedText = "This link points to {0} and is not opened.", "Ova poveznica vodi na vrstu adrese \u{201E}{0}\u{201C} i neće se otvoriti.";
    BlockedNoScheme = "This link points to an address without a scheme and is not opened.", "Ova poveznica vodi na adresu bez sheme i neće se otvoriti.";
    OpenFailed = "The address could not be opened: {0}", "Adresu nije moguće otvoriti: {0}";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// `Prompt::Blocked` of an address without a scheme.
const NO_SCHEME: &str = "an address without a scheme";

/// Link pages whose links are kept.
const MAX_LINK_PAGES: usize = 64;
/// Places kept in each direction of the history.
const MAX_HISTORY: usize = 64;
/// Pointer travel (logical pixels) after which a press on a link becomes a
/// drag (selection or pan) instead of a click.
pub const CLICK_SLOP: f64 = 4.0;
/// Height of an outline row, points.
const ROW_H: f32 = 28.0;

/// Tab of the side panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SideTab {
    #[default]
    Pages,
    Outline,
    /// The search results (while there is a search).
    Results,
    /// The document's attachments, when it has any (`attachments_panel.rs`).
    Attachments,
    /// The structure tree of a tagged document (`tags_panel.rs`).
    Tags,
    /// The document's layers, when it has any (`layers_panel.rs`).
    Layers,
    /// The digital signatures, when the document has signature fields
    /// (`sig_panel.rs`).
    Signatures,
    /// The document's comments (`comments_panel.rs`).
    Comments,
}

/// What the interface asks for (through `UiAction::Nav`).
#[derive(Debug, Clone, PartialEq)]
pub enum NavAction {
    /// Read the outline (the tab is shown and it was not read yet).
    LoadOutline,
    /// Expand or collapse outline row `i`.
    Toggle(usize),
    /// An outline row was chosen.
    Activate(usize),
    /// The user agreed to open the address of the open prompt.
    OpenUri,
    /// The prompt was closed without opening anything.
    DismissPrompt,
    /// The password dialog: open with the typed password, or give up.
    PasswordSubmit,
    PasswordCancel,
}

/// A place to go back to: a point of a page's own space at the top left of
/// the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub page: usize,
    pub at: Point,
}

/// Back / forward history of places.
#[derive(Debug, Default)]
pub struct History {
    back: VecDeque<Place>,
    forward: Vec<Place>,
}

impl History {
    /// About to leave `from` for somewhere else.
    pub fn push(&mut self, from: Place) {
        if self.back.back() != Some(&from) {
            self.back.push_back(from);
            if self.back.len() > MAX_HISTORY {
                self.back.pop_front();
            }
        }
        self.forward.clear();
    }

    /// Where "back" goes from `here` (which becomes "forward").
    pub fn back(&mut self, here: Place) -> Option<Place> {
        let to = self.back.pop_back()?;
        self.forward.push(here);
        Some(to)
    }

    pub fn forward(&mut self, here: Place) -> Option<Place> {
        let to = self.forward.pop()?;
        self.back.push_back(here);
        Some(to)
    }

    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }
}

/// One row of the outline as the panel lists it (the tree in pre-order).
#[derive(Debug, Clone)]
pub struct Row {
    pub title: String,
    pub target: Option<Target>,
    pub depth: u16,
    /// Index after this row's subtree.
    pub end: usize,
    /// Page the row leads to, for the current-page highlight.
    pub page: Option<usize>,
    /// Colour, bold, italic (`/C`, `/F`).
    pub style: crate::link_actions::RowStyle,
    /// What choosing it does (`link_actions.rs`); empty: follow `target`.
    pub actions: Vec<pdfrust_scene::Action>,
}

impl Row {
    fn has_children(&self, index: usize) -> bool {
        self.end > index + 1
    }
}

pub fn flatten(items: &[OutlineItem]) -> (Vec<Row>, Vec<bool>) {
    fn walk(items: &[OutlineItem], depth: u16, rows: &mut Vec<Row>, open: &mut Vec<bool>) {
        for it in items {
            let i = rows.len();
            let page = match &it.target {
                Some(Target::Dest(d)) => Some(d.page),
                _ => None,
            };
            rows.push(Row { title: it.title.clone(), target: it.target.clone(), depth, end: i + 1, page, style: Default::default(), actions: Vec::new() });
            open.push(it.open);
            walk(&it.children, depth.saturating_add(1), rows, open);
            rows[i].end = rows.len();
        }
    }
    let (mut rows, mut open) = (Vec::new(), Vec::new());
    walk(items, 0, &mut rows, &mut open);
    (rows, open)
}

/// The rows of an outline read with its actions and styles.
pub fn flatten_nodes(nodes: &[pdfrust_scene::OutlineNode]) -> (Vec<Row>, Vec<bool>) {
    let (items, extra) = crate::link_actions::outline_items(nodes);
    let (mut rows, open) = flatten(&items);
    for (row, (style, actions)) in rows.iter_mut().zip(extra) {
        row.style = style;
        row.actions = actions;
    }
    (rows, open)
}

/// The rows shown with the expanded state `open`.
pub fn visible_rows(rows: &[Row], open: &[bool]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        out.push(i);
        i = if open.get(i).copied().unwrap_or(false) { i + 1 } else { rows[i].end.max(i + 1) };
    }
    out
}

/// The row of the current page among the rows `shown`: the one leading to
/// the latest page at or before `page` (the last such one on a tie).
pub fn current_row(rows: &[Row], shown: impl IntoIterator<Item = usize>, page: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for i in shown {
        if let Some(p) = rows[i].page.filter(|&p| p <= page) {
            if best.is_none_or(|(bp, _)| p >= bp) {
                best = Some((p, i));
            }
        }
    }
    best.map(|b| b.1)
}

pub enum OutlineState {
    NotRead,
    Reading,
    Ready { rows: Vec<Row>, open: Vec<bool> },
}

/// The prompt shown after a click on an external link.
#[derive(Debug, Clone, PartialEq)]
pub enum Prompt {
    /// Ask before opening this http(s) or mailto address.
    Confirm(String),
    /// Say that a link of this kind is not followed.
    Blocked(String),
    /// Opening failed.
    Failed(String),
}

/// What happens when a link (or an outline row) is used.
#[derive(Debug, Clone, PartialEq)]
pub enum Go {
    Dest(Dest),
    Prompt(Prompt),
}

/// The scheme of an address ("https", "mailto", ...), lower case.
pub fn scheme(uri: &str) -> Option<String> {
    let (s, _) = uri.split_once(':')?;
    let ok = !s.is_empty()
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    ok.then(|| s.to_ascii_lowercase())
}

/// What following `target` does: navigate, or ask / refuse.
pub fn resolve(target: &Target) -> Go {
    match target {
        Target::Dest(d) => Go::Dest(*d),
        Target::Uri(uri) => {
            // Control characters (or a space in the scheme part) are never
            // handed to the shell.
            let clean = !uri.chars().any(|c| c.is_control());
            match scheme(uri) {
                Some(s) if clean && matches!(s.as_str(), "http" | "https" | "mailto") => Go::Prompt(Prompt::Confirm(uri.clone())),
                Some(s) => Go::Prompt(Prompt::Blocked(s)),
                None => Go::Prompt(Prompt::Blocked(NO_SCHEME.into())),
            }
        }
        Target::Action(kind) => Go::Prompt(Prompt::Blocked(kind.clone())),
    }
}

/// Text of the tooltip over a link: the address of an external one.
pub fn link_tip(target: &Target) -> Option<&str> {
    match target {
        Target::Uri(u) => Some(u.as_str()),
        _ => None,
    }
}

enum Cmd {
    Document(Option<Arc<Document>>),
    Outline { generation: u64 },
    Links { generation: u64, page: u32 },
}

enum Event {
    Outline { generation: u64, rows: Vec<Row>, open: Vec<bool> },
    Links { generation: u64, page: u32, links: Arc<Vec<Link>> },
}

/// The link under the pointer.
#[derive(Debug, Clone)]
pub struct Hover {
    pub page: u32,
    pub link: Link,
    /// Pointer position when the hover began, egui points (for the tooltip).
    pub at: egui::Pos2,
}

pub struct Nav {
    tx: Option<Sender<Cmd>>,
    rx: Option<Receiver<Event>>,
    notify: Arc<dyn Fn() + Send + Sync>,
    /// The document, until the thread is started.
    deferred: Option<Arc<Document>>,
    generation: u64,
    has_doc: bool,
    pub outline: OutlineState,
    links: HashMap<u32, Arc<Vec<Link>>>,
    link_order: VecDeque<u32>,
    pending: HashSet<u32>,
    pub history: History,
    pub hover: Option<Hover>,
    /// A left press on a link: window position, target (released without
    /// moving far: the link is followed).
    pub press: Option<(Point, Target)>,
    pub prompt: Option<Prompt>,
    /// Bumped when anything the interface shows changes.
    change: u64,
}

impl Nav {
    pub fn new(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            tx: None,
            rx: None,
            notify,
            deferred: None,
            generation: 0,
            has_doc: false,
            outline: OutlineState::NotRead,
            links: HashMap::new(),
            link_order: VecDeque::new(),
            pending: HashSet::new(),
            history: History::default(),
            hover: None,
            press: None,
            prompt: None,
            change: 0,
        }
    }

    /// The thread, started on first use.
    fn sender(&mut self) -> Option<&Sender<Cmd>> {
        if self.tx.is_none() {
            let (tx, cmd_rx) = mpsc::channel();
            let (out_tx, rx) = mpsc::channel();
            let notify = self.notify.clone();
            std::thread::Builder::new()
                .name("pdfrust-nav".into())
                .spawn(move || run(cmd_rx, out_tx, notify))
                .map_err(|e| log::warn!("links and outline are unavailable: {e}"))
                .ok()?;
            self.tx = Some(tx);
            self.rx = Some(rx);
        }
        self.tx.as_ref()
    }

    /// A new document is shown (or none). Costs nothing until the outline
    /// or a link is wanted.
    pub fn set_document(&mut self, doc: Option<Arc<Document>>) {
        self.generation += 1;
        self.has_doc = doc.is_some();
        self.outline = OutlineState::NotRead;
        self.links.clear();
        self.link_order.clear();
        self.pending.clear();
        self.history.clear();
        self.hover = None;
        self.press = None;
        self.prompt = None;
        self.change += 1;
        self.deferred = None;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Document(doc));
        } else if let Some(doc) = doc {
            // Remembered for the thread, started when something is wanted.
            self.deferred = Some(doc);
        }
    }

    pub fn change(&self) -> u64 {
        self.change
    }

    fn send(&mut self, cmd: Cmd) {
        let deferred = self.deferred.take();
        let Some(tx) = self.sender() else { return };
        if let Some(doc) = deferred {
            let _ = tx.send(Cmd::Document(Some(doc)));
        }
        let _ = tx.send(cmd);
    }

    pub fn load_outline(&mut self) {
        if self.has_doc && matches!(self.outline, OutlineState::NotRead) {
            self.outline = OutlineState::Reading;
            let generation = self.generation;
            self.send(Cmd::Outline { generation });
            self.change += 1;
        }
    }

    /// The links of `page` if they are at hand; asks for them otherwise.
    pub fn links(&mut self, page: u32) -> Option<&Arc<Vec<Link>>> {
        if !self.has_doc {
            return None;
        }
        if !self.links.contains_key(&page) && self.pending.insert(page) {
            let generation = self.generation;
            self.send(Cmd::Links { generation, page });
        }
        self.links.get(&page)
    }

    /// Take what the thread produced; returns whether links arrived.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let mut links_arrived = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                Event::Outline { generation, rows, open } if generation == self.generation => {
                    self.outline = OutlineState::Ready { rows, open };
                    self.change += 1;
                }
                Event::Links { generation, page, links } if generation == self.generation => {
                    self.pending.remove(&page);
                    if self.links.insert(page, links).is_none() {
                        self.link_order.push_back(page);
                    }
                    while self.link_order.len() > MAX_LINK_PAGES {
                        if let Some(old) = self.link_order.pop_front() {
                            self.links.remove(&old);
                        }
                    }
                    links_arrived = true;
                }
                _ => {}
            }
        }
        links_arrived
    }

    /// The link at `p` of `page`, if the page's links are at hand (asks for
    /// them otherwise).
    pub fn link_at(&mut self, page: u32, p: Point) -> Option<Link> {
        // The topmost (last drawn) link wins.
        self.links(page)?.iter().rev().find(|l| l.contains(p)).cloned()
    }

    /// Whether links of `page` are still being read.
    pub fn is_pending(&self, page: u32) -> bool {
        self.pending.contains(&page)
    }

    pub fn toggle(&mut self, row: usize) {
        if let OutlineState::Ready { open, .. } = &mut self.outline {
            if let Some(o) = open.get_mut(row) {
                *o = !*o;
                self.change += 1;
            }
        }
    }

    pub fn row_target(&self, row: usize) -> Option<Target> {
        match &self.outline {
            OutlineState::Ready { rows, .. } => rows.get(row)?.target.clone(),
            _ => None,
        }
    }

    /// The typed actions of outline row `row` (empty: none known).
    pub fn row_actions(&self, row: usize) -> Vec<pdfrust_scene::Action> {
        match &self.outline {
            OutlineState::Ready { rows, .. } => rows.get(row).map(|r| r.actions.clone()).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub fn modal_open(&self) -> bool {
        self.prompt.is_some()
    }
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>, notify: Arc<dyn Fn() + Send + Sync>) {
    let mut doc: Option<Arc<Document>> = None;
    while let Ok(cmd) = rx.recv() {
        let ev = match cmd {
            Cmd::Document(d) => {
                doc = d;
                continue;
            }
            Cmd::Outline { generation } => {
                let Some(d) = &doc else { continue };
                let t0 = std::time::Instant::now();
                // With each entry's actions, colour and style.
                let nodes = d.outline_nodes();
                log::info!("outline: {} top-level items read in {:.1} ms", nodes.len(), t0.elapsed().as_secs_f64() * 1000.0);
                let (rows, open) = flatten_nodes(&nodes);
                Event::Outline { generation, rows, open }
            }
            Cmd::Links { generation, page } => {
                let Some(d) = &doc else { continue };
                Event::Links { generation, page, links: Arc::new(d.page_links(page as usize)) }
            }
        };
        if tx.send(ev).is_err() {
            return;
        }
        notify();
    }
}

/// Open `uri` (already confirmed, http/https/mailto only) with the
/// system's default handler. `PDFRUST_OPEN_URL_FILE=path` writes it there
/// instead (automated checks).
pub fn open_external(uri: &str) -> Result<(), String> {
    debug_assert!(matches!(resolve(&Target::Uri(uri.to_owned())), Go::Prompt(Prompt::Confirm(_))));
    if let Some(path) = std::env::var_os("PDFRUST_OPEN_URL_FILE").filter(|v| !v.is_empty()) {
        return std::fs::write(&path, uri).map_err(|e| e.to_string());
    }
    shell_open(uri)
}

#[cfg(windows)]
fn shell_open(uri: &str) -> Result<(), String> {
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (op, file) = (wide("open"), wide(uri));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
    let r = unsafe { ShellExecuteW(0, op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    if r > 32 {
        Ok(())
    } else {
        Err(format!("error {r}"))
    }
}

#[cfg(not(windows))]
fn shell_open(uri: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener).arg(uri).spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ interface

/// The icon of a side panel tab.
pub fn tab_icon(t: SideTab) -> crate::icons::Icon {
    use crate::icons::Icon;
    match t {
        SideTab::Pages => Icon::Pages,
        SideTab::Outline => Icon::Bookmark,
        SideTab::Results => Icon::List,
        SideTab::Attachments => Icon::Paperclip,
        SideTab::Tags => Icon::Tag,
        SideTab::Layers => Icon::Layers,
        SideTab::Signatures => Icon::Signature,
        SideTab::Comments => Icon::Comment,
    }
}

/// The localized title of a side panel tab.
pub fn tab_title(t: SideTab) -> &'static str {
    match t {
        SideTab::Pages => T::TabPages.get(),
        SideTab::Outline => T::TabOutline.get(),
        SideTab::Results => T::TabResults.get(),
        SideTab::Attachments => crate::docextras::T::TabAttachments.get(),
        SideTab::Tags => crate::docextras::T::TabTags.get(),
        SideTab::Layers => crate::layers_panel::T::Tab.get(),
        SideTab::Signatures => crate::sig_panel::tab_label(),
        SideTab::Comments => crate::annot_text::T::TabComments.get(),
    }
}

/// Optional longer tooltip description for a side panel tab.
pub fn tab_tip(t: SideTab) -> Option<&'static str> {
    match t {
        SideTab::Outline => Some(T::TabOutlineTip.get()),
        SideTab::Results => Some(T::TabResultsTip.get()),
        SideTab::Attachments => Some(crate::docextras::T::TabAttachmentsTip.get()),
        SideTab::Tags => Some(crate::docextras::T::TabTagsTip.get()),
        SideTab::Layers => Some(crate::layers_panel::T::TabTip.get()),
        SideTab::Signatures => Some(crate::sig_panel::tab_tip()),
        SideTab::Comments => Some(crate::annot_text::T::TabCommentsTip.get()),
        SideTab::Pages => None,
    }
}

/// Legacy top tab bar helper (kept for compatibility if called directly).
#[allow(dead_code)]
pub fn side_tabs(ui: &mut egui::Ui, tab: SideTab, outline_empty: bool, results: bool, extra: (bool, bool), layers: bool) -> SideTab {
    let mut chosen = tab;
    let full = ui.available_rect_before_wrap();
    let bar = Rect::from_min_size(full.min, Vec2::new(full.width(), 36.0));
    ui.allocate_rect(bar, Sense::hover());
    let mut tabs = vec![SideTab::Pages, SideTab::Outline, SideTab::Comments];
    if results {
        tabs.push(SideTab::Results);
    }
    if extra.0 {
        tabs.push(SideTab::Attachments);
    }
    if extra.1 {
        tabs.push(SideTab::Tags);
    }
    if layers {
        tabs.push(SideTab::Layers);
    }
    if crate::sig_panel::tab_shown() {
        tabs.push(SideTab::Signatures);
    }
    let n = tabs.len() as f32;
    let w = (bar.width() - 16.0 - 4.0 * (n - 1.0)) / n;
    for (i, t) in tabs.into_iter().enumerate() {
        let label = tab_title(t);
        let r = Rect::from_min_size(egui::pos2(bar.left() + 8.0 + i as f32 * (w + 4.0), bar.top() + 6.0), Vec2::new(w, 24.0));
        let resp = ui.interact(r, Id::unique(("side-tab", i)), Sense::click());
        let selected = t == tab;
        let dim = t == SideTab::Outline && outline_empty && !selected;
        let hover = crate::motion::hover_t(ui, resp.id.with("h"), resp.hovered());
        let bg = if selected {
            *ACCENT_SOFT
        } else if hover > 0.01 {
            HOVER.gamma_multiply(hover)
        } else {
            Color32::TRANSPARENT
        };
        if bg.a() > 0 {
            ui.painter().rect_filled(r, CornerRadius::same(RADIUS), bg);
        }
        let color = if selected {
            *ACCENT
        } else if dim {
            *TEXT_DISABLED
        } else {
            crate::motion::mix(*TEXT_DIM, *TEXT, hover)
        };
        crate::icons::paint(ui.painter(), Rect::from_center_size(r.center(), Vec2::splat(15.0)), tab_icon(t), color);
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
        let tip = match tab_tip(t) {
            Some(tip) => format!("{label} — {tip}"),
            None => label.to_owned(),
        };
        if resp.on_hover_text(tip).clicked() {
            chosen = t;
        }
    }
    chosen
}

/// The outline tab: a collapsible tree; rows lead to their destination.
pub fn outline_panel(ui: &mut egui::Ui, nav: &Nav, current_page: Option<usize>, actions: &mut Vec<NavAction>) {
    let (rows, open) = match &nav.outline {
        OutlineState::NotRead => {
            actions.push(NavAction::LoadOutline);
            return message(ui, T::OutlineLoading.get(), None);
        }
        OutlineState::Reading => return message(ui, T::OutlineLoading.get(), None),
        OutlineState::Ready { rows, open } if rows.is_empty() => {
            let _ = open;
            return message(ui, T::OutlineNone.get(), Some(T::OutlineNoneHint.get()));
        }
        OutlineState::Ready { rows, open } => (rows, open),
    };
    let visible = visible_rows(rows, open);
    let current = current_page.and_then(|p| current_row(rows, visible.iter().copied(), p));
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().scroll.fade.strength = 0.0;
    egui::ScrollArea::vertical().id_salt("outline-list").auto_shrink(false).show_rows(ui, ROW_H, visible.len(), |ui, range| {
        for &i in &visible[range] {
            let row = &rows[i];
            let (cell, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
            // A tree item with its level and state, for screen readers (`a11y.rs`).
            crate::a11y::tree_item(&resp, &row.title, row.depth as usize + 1, row.has_children(i).then(|| open[i]), Some(i) == current);
            if !ui.is_rect_visible(cell) {
                continue;
            }
            let indent = 8.0 + row.depth.min(10) as f32 * 13.0;
            let arrow = Rect::from_min_size(egui::pos2(cell.left() + indent, cell.top()), Vec2::new(18.0, ROW_H));
            let is_cur = Some(i) == current;
            let hover = crate::motion::hover_t(ui, resp.id.with("ol-h"), resp.hovered());
            let p = ui.painter();
            let bg = Rect::from_min_max(egui::pos2(cell.left() + 6.0, cell.top() + 1.5), egui::pos2(cell.right() - 6.0, cell.bottom() - 1.5));
            if is_cur {
                p.rect_filled(bg, CornerRadius::same(RADIUS), *ACCENT_SOFT);
                let pill = Rect::from_center_size(egui::pos2(bg.left() + 2.5, bg.center().y), Vec2::new(2.5, 14.0));
                p.rect_filled(pill, CornerRadius::same(1), *ACCENT);
            } else if hover > 0.01 {
                p.rect_filled(bg, CornerRadius::same(RADIUS), HOVER.gamma_multiply(hover));
            }
            let has_children = row.has_children(i);
            if has_children {
                let open_t = crate::motion::toggle_t(ui, resp.id.with("ol-o"), open[i]);
                let c = arrow.center();
                let (s, co) = (open_t * std::f32::consts::FRAC_PI_2).sin_cos();
                let at = |x: f32, y: f32| c + Vec2::new(x * co - y * s, x * s + y * co);
                let col = crate::motion::mix(*TEXT_DIM, *TEXT, hover.max(if is_cur { 1.0 } else { 0.0 }));
                p.line(vec![at(-1.75, -3.5), at(1.75, 0.0), at(-1.75, 3.5)], Stroke::new(1.4, col));
            }
            let text_rect = Rect::from_min_max(egui::pos2(arrow.right() + 2.0, cell.top()), egui::pos2(cell.right() - 10.0, cell.bottom()));
            let base_color = if is_cur {
                *ACCENT
            } else if row.target.is_none() {
                *TEXT_DIM
            } else {
                crate::motion::mix(*TEXT, *crate::theme::TEXT_STRONG, hover)
            };
            // The entry's own colour (made readable on the panel), bold and
            // italic (`/C`, `/F`).
            let color = match row.style.color {
                Some(c) if !is_cur => crate::link_actions::readable(c, *crate::theme::CHROME_BG, *TEXT),
                _ => base_color,
            };
            let font_id = if row.style.bold || is_cur { crate::theme::semibold(crate::theme::LABEL) } else { FontId::proportional(crate::theme::LABEL) };
            let format = egui::TextFormat { font_id, color, italics: row.style.italic, ..Default::default() };
            let galley = p.layout_job(egui::text::LayoutJob::single_section(row.title.clone(), format));
            let truncated = galley.size().x > text_rect.width();
            let at = egui::pos2(text_rect.left(), text_rect.center().y - galley.size().y * 0.5);
            let clipped = p.with_clip_rect(text_rect.intersect(ui.clip_rect()));
            clipped.galley(at, galley, color);
            let pointer = resp.interact_pointer_pos();
            let resp = if truncated { resp.on_hover_text(row.title.as_str()) } else { resp };
            if resp.clicked() {
                let on_arrow = pointer.is_some_and(|q| q.x < arrow.right() + 2.0);
                if has_children && (on_arrow || row.target.is_none()) {
                    actions.push(NavAction::Toggle(i));
                } else {
                    actions.push(NavAction::Activate(i));
                }
            }
            if resp.double_clicked() && has_children {
                actions.push(NavAction::Toggle(i));
            }
        }
    });
}

fn message(ui: &mut egui::Ui, title: &str, hint: Option<&str>) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(RichText::new(title).color(TEXT_DIM)).selectable(false));
        if let Some(h) = hint {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(h).size(crate::theme::CAPTION).color(TEXT_DISABLED)).selectable(false).wrap());
        }
    });
}

/// The address of the link under the pointer, next to it.
pub fn tooltip(ctx: &egui::Context, nav: &Nav) {
    let Some(h) = &nav.hover else { return };
    let Some(tip) = link_tip(&h.link.target) else { return };
    if nav.press.is_some() || nav.prompt.is_some() {
        return;
    }
    egui::Area::new(Id::unique("link-tooltip"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(h.at + Vec2::new(14.0, 20.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(*POPUP_BG)
                .stroke(Stroke::new(1.0, POPUP_EDGE))
                .corner_radius(CornerRadius::same(RADIUS))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_max_width(420.0);
                    let short: String = if tip.chars().count() > 300 { tip.chars().take(300).chain("…".chars()).collect() } else { tip.to_owned() };
                    ui.add(egui::Label::new(RichText::new(short).size(crate::theme::LABEL).color(TEXT)).selectable(false).wrap());
                });
        });
}

/// The prompt after a click on an external link.
pub fn prompt_dialog(ctx: &egui::Context, nav: &Nav, actions: &mut Vec<NavAction>) {
    let Some(prompt) = &nav.prompt else { return };
    let frame = Frame::new()
        .fill(*POPUP_BG)
        .stroke(Stroke::new(1.0, POPUP_EDGE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(22))
        .shadow(ctx.global_style().visuals.window_shadow);
    let r = egui::Modal::new(Id::unique("pdfrust-link-dialog")).frame(frame).show(ctx, |ui| {
        ui.set_width(400.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        let (title, body, detail) = match prompt {
            Prompt::Confirm(uri) => (T::OpenTitle.get(), T::OpenQuestion.get().to_owned(), Some(uri.as_str())),
            Prompt::Blocked(kind) if kind == NO_SCHEME => (T::BlockedTitle.get(), T::BlockedNoScheme.get().to_owned(), None),
            Prompt::Blocked(kind) => (T::BlockedTitle.get(), T::BlockedText.fill(&[kind]), None),
            Prompt::Failed(why) => (T::OpenTitle.get(), T::OpenFailed.fill(&[why]), None),
        };
        ui.add(egui::Label::new(RichText::new(title).size(crate::theme::SUBTITLE).color(TEXT)).selectable(false));
        ui.add_space(8.0);
        ui.add(egui::Label::new(RichText::new(body).color(TEXT_DIM)).selectable(false).wrap());
        if let Some(d) = detail {
            ui.add_space(2.0);
            let shown: String = if d.chars().count() > 600 { d.chars().take(600).chain("…".chars()).collect() } else { d.to_owned() };
            ui.add(egui::Label::new(RichText::new(shown).color(ACCENT)).wrap());
        }
        ui.add_space(12.0);
        let mut choice = None;
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if matches!(prompt, Prompt::Confirm(_)) {
                let open = egui::Button::new(RichText::new(T::OpenButton.get()).color(ON_ACCENT)).fill(*ACCENT).stroke(Stroke::NONE);
                if ui.add(open).clicked() {
                    choice = Some(NavAction::OpenUri);
                }
                if ui.button(T::CancelButton.get()).clicked() {
                    choice = Some(NavAction::DismissPrompt);
                }
            } else if ui.button(T::CloseButton.get()).clicked() {
                choice = Some(NavAction::DismissPrompt);
            }
        });
        choice
    });
    match r.inner {
        Some(a) => actions.push(a),
        None if r.should_close() => actions.push(NavAction::DismissPrompt),
        None => {}
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, page: Option<usize>, open: bool, children: Vec<OutlineItem>) -> OutlineItem {
        OutlineItem {
            title: title.into(),
            target: page.map(|page| Target::Dest(Dest { page, at: None, has_x: false })),
            open,
            children,
        }
    }

    #[test]
    fn outline_rows_follow_the_expanded_state() {
        let tree = vec![
            item("A", Some(0), true, vec![item("A1", Some(1), false, vec![item("A1a", Some(2), false, vec![])]), item("A2", Some(4), false, vec![])]),
            item("B", Some(6), false, vec![item("B1", Some(7), false, vec![])]),
            item("C", None, false, vec![]),
        ];
        let (rows, mut open) = flatten(&tree);
        let titles = |v: &[usize]| v.iter().map(|&i| rows[i].title.as_str()).collect::<Vec<_>>();
        assert_eq!(rows.iter().map(|r| r.end).collect::<Vec<_>>(), vec![4, 3, 3, 4, 6, 6, 7]);
        assert_eq!(titles(&visible_rows(&rows, &open)), ["A", "A1", "A2", "B", "C"]);
        open[1] = true;
        assert_eq!(titles(&visible_rows(&rows, &open)), ["A", "A1", "A1a", "A2", "B", "C"]);
        open[0] = false;
        assert_eq!(titles(&visible_rows(&rows, &open)), ["A", "B", "C"]);
        // The current page's row: the latest page at or before it.
        let all = 0..rows.len();
        assert_eq!(current_row(&rows, all.clone(), 0), Some(0));
        assert_eq!(current_row(&rows, all.clone(), 3), Some(2));
        assert_eq!(current_row(&rows, all.clone(), 5), Some(3));
        assert_eq!(current_row(&rows, all, 100), Some(5));
        // Among the rows shown: a collapsed parent stands for its children.
        assert_eq!(current_row(&rows, visible_rows(&rows, &open), 3), Some(0));
    }

    #[test]
    fn only_web_and_mail_addresses_are_offered() {
        let uri = |s: &str| resolve(&Target::Uri(s.into()));
        assert_eq!(uri("https://example.com/x"), Go::Prompt(Prompt::Confirm("https://example.com/x".into())));
        assert_eq!(uri("HTTP://example.com"), Go::Prompt(Prompt::Confirm("HTTP://example.com".into())));
        assert_eq!(uri("mailto:a@b.c"), Go::Prompt(Prompt::Confirm("mailto:a@b.c".into())));
        assert_eq!(uri("file:///C:/Windows/system32/calc.exe"), Go::Prompt(Prompt::Blocked("file".into())));
        assert_eq!(uri("javascript:alert(1)"), Go::Prompt(Prompt::Blocked("javascript".into())));
        assert_eq!(uri("\\\\server\\share"), Go::Prompt(Prompt::Blocked("an address without a scheme".into())));
        assert!(matches!(uri("https://a\n.b"), Go::Prompt(Prompt::Blocked(_))), "control characters");
        assert_eq!(resolve(&Target::Action("launch".into())), Go::Prompt(Prompt::Blocked("launch".into())));
        let d = Dest { page: 3, at: None, has_x: false };
        assert_eq!(resolve(&Target::Dest(d)), Go::Dest(d));
        assert_eq!(T::BlockedText.fill(&[&"javascript"]), "This link points to javascript and is not opened.");
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(T::BlockedText.fill(&[&"javascript"]), "Ova poveznica vodi na vrstu adrese \u{201E}javascript\u{201C} i neće se otvoriti.");
        crate::l10n::set_lang(crate::l10n::Lang::En);
    }

    #[test]
    fn history_goes_back_and_forward() {
        let p = |page| Place { page, at: Point::new(0.0, page as f64) };
        let mut h = History::default();
        assert_eq!(h.back(p(0)), None);
        h.push(p(0));
        h.push(p(5));
        assert_eq!(h.back(p(9)), Some(p(5)));
        assert_eq!(h.back(p(5)), Some(p(0)));
        assert_eq!(h.back(p(0)), None);
        assert_eq!(h.forward(p(0)), Some(p(5)));
        assert_eq!(h.forward(p(5)), Some(p(9)));
        assert_eq!(h.forward(p(9)), None);
        // A new jump drops the forward places.
        assert_eq!(h.back(p(9)), Some(p(5)));
        h.push(p(5));
        assert_eq!(h.forward(p(2)), None);
        for i in 0..200 {
            h.push(p(i));
        }
        assert_eq!(h.back.len(), MAX_HISTORY);
    }

    #[test]
    fn links_and_outline_come_from_the_thread_on_demand() {
        use pdfrust_scene::testpdf::{simple, V};
        let mut b = simple(3, &[("Outlines", V::Ref(100))], |i| {
            if i != 0 {
                return Vec::new();
            }
            let link = V::dict(&[
                ("Subtype", V::name("Link")),
                ("Rect", V::rect([40.0, 500.0, 200.0, 520.0])),
                ("A", V::dict(&[("S", V::name("URI")), ("URI", V::str("https://example.com"))])),
            ]);
            vec![("Annots".into(), V::Arr(vec![link]))]
        });
        b.add(100, V::dict(&[("First", V::Ref(101)), ("Last", V::Ref(101))]));
        b.add(101, V::dict(&[("Title", V::str("Two")), ("Parent", V::Ref(100)), ("Dest", V::Arr(vec![V::Ref(12), V::name("Fit")]))]));
        let doc = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let mut nav = Nav::new(Arc::new(|| {}));
        nav.set_document(Some(doc));
        assert!(nav.tx.is_none(), "no thread before something is wanted");
        let wait = |nav: &mut Nav, until: &dyn Fn(&mut Nav) -> bool| {
            let t0 = std::time::Instant::now();
            while !until(nav) {
                nav.poll();
                assert!(t0.elapsed().as_secs() < 20, "the thread did not answer");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        assert!(nav.link_at(0, Point::new(100.0, 90.0)).is_none(), "asked for, not there yet");
        wait(&mut nav, &|n| !n.is_pending(0));
        let l = nav.link_at(0, Point::new(100.0, 90.0)).expect("the link");
        assert_eq!(link_tip(&l.target), Some("https://example.com"));
        assert!(nav.link_at(0, Point::new(100.0, 120.0)).is_none());
        nav.load_outline();
        wait(&mut nav, &|n| matches!(n.outline, OutlineState::Ready { .. }));
        assert_eq!(nav.row_target(0), Some(Target::Dest(Dest { page: 1, at: None, has_x: false })));
        // A new document starts over.
        nav.set_document(None);
        assert!(matches!(nav.outline, OutlineState::NotRead) && nav.link_at(0, Point::ZERO).is_none());
    }
}
