//! Several documents open at once, one tab each (the strip itself is
//! `crate::tabbar`, the single-instance hand-over `crate::instance`).
//!
//! The shown tab's state lives where it always did, in the `App` fields
//! (`vp`, `status`, `source`, `doc`, `edit`, ...), so the reader works on it
//! exactly as before and a single document costs nothing extra. The other
//! tabs are parked [`DocTab`]s; switching swaps the per-document fields with
//! the parked ones and points the shared parts at the new document:
//!
//! - per tab (parked with the tab, idle while parked): the viewport (zoom,
//!   scroll, fit, layout), rotation and page layout, status and file, the
//!   engine source, the thumbnails, outline/links/history (`Nav`, whose
//!   thread starts on first use), the signature check (one-shot thread),
//!   the text search (its thread waits on a channel) with its results, the
//!   editor with unsaved changes, the side panel's tab;
//! - shared, re-targeted on a switch: the render engine
//!   (`Engine::set_document`), the text selection thread (the selection is
//!   dropped), print production, printing, the preview cache.
//!
//! Switching back is fast: when a tab is left, its source is replaced by
//! `RotatedSource::turned` of the same orientation, which keeps the page
//! contents the engine had interpreted alive (handover). The engine's new
//! source for the tab takes them instead of interpreting and decoding the
//! pages again; what it does not take is freed once its view is ready
//! (`release_handover`, as after a turn). The most recently left tab always
//! keeps its pages (at most what the engine's page cache held); older tabs
//! keep theirs while all parked pages together stay within half the
//! engine's page cache budgets, and drop them otherwise.
//!
//! A tab that was still opening (or asking for its password) when it was
//! left opens again when it is shown again; tabs opened together open only
//! when shown, so background tabs cost nothing.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::Vec2;
use pdfrust_core::{DocLayout, EngineConfig, RotatedSource, Rotation};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

use super::{file_name, now_secs, App, Timeline};
use crate::edit::{Editor, Pending};
use crate::instance::OpenRequest;
use crate::nav::{Nav, SideTab};
use crate::recent;
use crate::search::Search;
use crate::signatures::Signatures;
use crate::tabbar::{Strip, TabAction, TabView};
use crate::thumbs::Thumbs;
use crate::ui::{DocInfo, DocStatus, PageMode};
use crate::viewport::Viewport;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// A tab that is not shown: the per-document state of `App`, parked.
pub(super) struct DocTab {
    vp: Viewport,
    status: DocStatus,
    pending_view: Option<Arc<DocLayout>>,
    doc: Option<DocInfo>,
    restore_page: Option<usize>,
    source: Option<Arc<RotatedSource>>,
    rotation: Rotation,
    page_mode: PageMode,
    preview_key: Option<crate::previews::DocKey>,
    thumbs: Thumbs,
    nav: Nav,
    signatures: Signatures,
    edit: Editor,
    search: Option<Search>,
    timeline: Option<Timeline>,
    side_tab: SideTab,
    /// Open this file when the tab is shown (it was still opening, or was
    /// opened in the background).
    deferred: Option<PathBuf>,
    /// Its layer changes and views (`docview.rs`).
    docview: crate::docview::DocView,
    /// Its attachments, properties, labels, tags (`docextras.rs`). Last:
    /// dropped after the rest of the tab (a temporary copy it shows is
    /// deleted then).
    extras: crate::docextras::DocExtras,
}

impl DocTab {
    fn fresh(wake: &Wake, scale: f64, page_mode: PageMode, status: DocStatus) -> Self {
        let mut signatures = Signatures::new();
        signatures.set_wake(wake.clone());
        Self {
            vp: Viewport::new(scale),
            status,
            pending_view: None,
            doc: None,
            restore_page: None,
            source: None,
            rotation: Rotation::None,
            page_mode,
            preview_key: None,
            thumbs: Thumbs::new(),
            nav: Nav::new(wake.clone()),
            signatures,
            edit: Editor::new(),
            search: None,
            timeline: None,
            side_tab: SideTab::default(),
            deferred: None,
            docview: Default::default(),
            extras: crate::docextras::DocExtras::new(wake.clone()),
        }
    }

    fn path(&self) -> Option<&Path> {
        self.doc.as_ref().map(|d| d.path.as_path()).or(self.deferred.as_deref())
    }

    /// The document's own title when it asks for it (`/DisplayDocTitle`,
    /// with "Honour the document's initial view" on), else the file name.
    fn name(&self) -> String {
        self.extras.display_title.clone().unwrap_or_else(|| tab_name(self.path(), &self.status))
    }

    fn dirty(&self) -> bool {
        self.edit.dirty()
    }
}

/// Which parked tabs keep their pages: `sizes` are (heap, mapped) bytes of
/// each, most recently left first. The most recent keeps them if they fit
/// the engine's page cache (they came from it); the others while all kept
/// pages stay within half of each budget.
fn keep_handovers(sizes: &[(usize, usize)], ram_budget: usize, mapped_budget: usize) -> Vec<bool> {
    let (mut ram, mut mapped, mut first) = (0usize, 0usize, true);
    sizes
        .iter()
        .map(|&(r, m)| {
            if r == 0 && m == 0 {
                return true;
            }
            if std::mem::take(&mut first) {
                // (Not counted against the others' half.)
                return r <= ram_budget && m <= mapped_budget;
            }
            let keep = ram + r <= ram_budget / 2 && mapped + m <= mapped_budget / 2;
            if keep {
                ram += r;
                mapped += m;
            }
            keep
        })
        .collect()
}

/// Where the shown tab `active` is after a tab moved from `from` to `to`.
fn moved_index(active: usize, from: usize, to: usize) -> usize {
    if active == from {
        to
    } else if from < active && active <= to {
        active - 1
    } else if to <= active && active < from {
        active + 1
    } else {
        active
    }
}

/// Whether two normalized paths name the same file (Windows: ignoring case).
pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a == b || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn tab_name(path: Option<&Path>, status: &DocStatus) -> String {
    match (path, status) {
        (Some(p), _) => file_name(p),
        (None, DocStatus::Loading { name } | DocStatus::Ready { name } | DocStatus::Error { name, .. }) => name.clone(),
        (None, DocStatus::Empty) => "Velor".into(),
    }
}

/// Exchange the shown document's state with a parked tab's.
fn swap_doc(app: &mut App, t: &mut DocTab) {
    use std::mem::swap;
    swap(&mut app.vp, &mut t.vp);
    swap(&mut app.status, &mut t.status);
    swap(&mut app.pending_view, &mut t.pending_view);
    swap(&mut app.doc, &mut t.doc);
    swap(&mut app.restore_page, &mut t.restore_page);
    swap(&mut app.source, &mut t.source);
    swap(&mut app.rotation, &mut t.rotation);
    swap(&mut app.page_mode, &mut t.page_mode);
    swap(&mut app.preview_key, &mut t.preview_key);
    swap(&mut app.thumbs, &mut t.thumbs);
    swap(&mut app.nav, &mut t.nav);
    swap(&mut app.signatures, &mut t.signatures);
    swap(&mut app.edit, &mut t.edit);
    swap(&mut app.search, &mut t.search);
    swap(&mut app.timeline, &mut t.timeline);
    swap(&mut app.views.doc, &mut t.docview);
    swap(&mut app.extras, &mut t.extras);
}

struct Entry {
    /// Stable id (egui ids of the strip).
    id: u64,
    /// `None` for the shown tab.
    parked: Option<Box<DocTab>>,
    /// When it was left (larger: more recently).
    left_at: u64,
}

/// A step of `--tab-script`.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// Show tab N (0-based) once the current view is ready, then wait
    /// until its view is ready.
    Switch(usize),
    /// Scroll down offscreen for this many frames, counting egui runs.
    Scroll(u32),
    /// Close the shown tab as Ctrl+W does (asking about unsaved changes).
    Close,
}

#[derive(Default)]
struct Script {
    steps: VecDeque<Step>,
    /// The switch of the first step was made at this time.
    switched: Option<Instant>,
    /// Scrolling: frames done, egui runs seen, the last egui run seen.
    frames: u32,
    egui_runs: u32,
    last_run: Option<f64>,
}

/// The open documents.
pub(super) struct Tabs {
    entries: Vec<Entry>,
    active: usize,
    next_id: u64,
    stamp: u64,
    /// Bumped on every change the strip shows.
    generation: u64,
    strip: Strip,
    wake: Option<Wake>,
    /// Files dropped on the window, opened together after the drop.
    pub(super) dropped: Vec<PathBuf>,
    /// Requests that came before the window was up.
    queued: Vec<OpenRequest>,
    /// Requests handed over by other instances.
    forwarded: usize,
    /// The "Save as" dialog is open for the tab with this id: tabs are
    /// neither switched nor closed until it answers.
    save_dialog: Option<u64>,
    script: Script,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            entries: vec![Entry { id: 1, parked: None, left_at: 0 }],
            active: 0,
            next_id: 2,
            stamp: 0,
            generation: 0,
            strip: Strip::default(),
            wake: None,
            dropped: Vec::new(),
            queued: Vec::new(),
            forwarded: 0,
            save_dialog: None,
            script: Script::default(),
        }
    }
}

impl Tabs {
    pub(super) fn set_wake(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    fn wake(&self) -> Wake {
        self.wake.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The interface cache key's part: 0 with a single tab (no strip).
    pub(super) fn ui_key(&self) -> u64 {
        if self.entries.len() < 2 {
            0
        } else {
            self.generation | 1 << 63
        }
    }

    fn parked(&self, i: usize) -> Option<&DocTab> {
        self.entries.get(i)?.parked.as_deref()
    }

    /// The strip to show (`None` with a single tab); `doc`, `status` and
    /// `dirty` are the shown tab's. Rebuilt only after a change of tabs.
    /// `title`: the shown document's own title, when it asks for it shown
    /// (the tab's tooltip keeps the file).
    pub(super) fn synced(&mut self, doc: Option<&DocInfo>, status: &DocStatus, dirty: bool, title: Option<&str>) -> Option<&Strip> {
        if self.entries.len() < 2 {
            return None;
        }
        if self.strip.generation != self.generation || self.strip.tabs.len() != self.entries.len() {
            self.strip.tabs = self
                .entries
                .iter()
                .map(|e| match e.parked.as_deref() {
                    Some(t) => TabView { id: e.id, name: t.name(), path: t.path().map(Path::to_path_buf), dirty: t.dirty() },
                    None => TabView { id: e.id, name: String::new(), path: None, dirty: false },
                })
                .collect();
            self.strip.generation = self.generation;
        }
        self.strip.active = self.active;
        let path = doc.map(|d| d.path.as_path());
        let t = &mut self.strip.tabs[self.active];
        if t.path.as_deref() != path {
            t.path = path.map(Path::to_path_buf);
            t.name.clear();
        }
        if t.name.is_empty() || (path.is_none() && !matches!(status, DocStatus::Empty)) || title.is_some_and(|x| x != t.name) {
            t.name = title.filter(|_| path.is_some()).map_or_else(|| tab_name(path, status), str::to_owned);
        }
        t.dirty = dirty;
        Some(&self.strip)
    }

    fn changed(&mut self) {
        self.generation += 1;
    }

    /// Keep the pages of the most recently left tabs within the budget.
    fn trim_handovers(&mut self, config: &EngineConfig) {
        let (ram_budget, mapped_budget) = (config.page_cache_budget as usize, config.mapped_cache_budget as usize);
        let mut order: Vec<usize> = (0..self.entries.len()).filter(|&i| self.parked(i).is_some_and(|t| t.source.is_some())).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(self.entries[i].left_at));
        let sources: Vec<&Arc<RotatedSource>> = order.iter().filter_map(|&i| self.parked(i)?.source.as_ref()).collect();
        let sizes: Vec<(usize, usize)> = sources.iter().map(|s| s.handover_bytes()).collect();
        for (src, (keep, (r, _))) in sources.iter().zip(keep_handovers(&sizes, ram_budget, mapped_budget).into_iter().zip(&sizes)) {
            if !keep {
                log::info!("tabs: freeing the kept pages of a tab ({:.0} MB)", *r as f64 / 1048576.0);
                src.release_handover();
            }
        }
    }

    /// Pages kept for parked tabs: (pages, heap bytes, mapped bytes).
    fn kept(&self) -> (usize, usize, usize) {
        let mut out = (0, 0, 0);
        for t in self.entries.iter().filter_map(|e| e.parked.as_deref()) {
            if let Some(s) = &t.source {
                let (r, m) = s.handover_bytes();
                out = (out.0 + s.handover_len(), out.1 + r, out.2 + m);
            }
        }
        out
    }
}

impl App {
    // ------------------------------------------------------------- opening

    /// Whether the shown tab may be replaced by a document being opened
    /// (the welcome screen, or a document that failed to open).
    fn tab_replaceable(&self) -> bool {
        matches!(self.status, DocStatus::Empty | DocStatus::Error { .. }) && !self.edit.dirty() && !self.edit.saving
    }

    /// Index of the tab showing `path` (normalized).
    fn tab_of(&self, path: &Path) -> Option<usize> {
        (0..self.tabs.len()).find(|&i| {
            let p = if i == self.tabs.active { self.doc.as_ref().map(|d| d.path.as_path()) } else { self.tabs.parked(i).and_then(DocTab::path) };
            p.is_some_and(|p| same_path(p, path))
        })
    }

    fn scale_factor(&self) -> f64 {
        self.gfx.as_ref().map_or(1.0, |g| g.window.scale_factor())
    }

    /// Open documents the user asked for: each in a tab of its own (an
    /// open one is just shown). The one at `select` (index into `paths`;
    /// default the last) is shown; the others open when they are shown.
    pub(super) fn open_documents(&mut self, paths: Vec<PathBuf>, select: Option<usize>) {
        if paths.is_empty() {
            return;
        }
        if self.edit.saving {
            // Opened once the save is done (`tabs_open_queued`).
            self.tabs.queued.push(OpenRequest { paths, raise: false, ack: None });
            return;
        }
        let paths: Vec<PathBuf> = paths.iter().map(|p| recent::normalize(p)).collect();
        let select = select.unwrap_or(paths.len() - 1).min(paths.len() - 1);
        let replace = self.tab_replaceable();
        // One new document instead of the welcome screen: as before.
        if paths.len() == 1 && replace && self.tab_of(&paths[0]).is_none() {
            self.open_path(paths[0].clone());
            return;
        }
        let old = self.tabs.entries[self.tabs.active].id;
        let mut target = None;
        let mut added = false;
        for (k, p) in paths.into_iter().enumerate() {
            let i = match self.tab_of(&p) {
                Some(i) => i,
                None => {
                    let name = file_name(&p);
                    let mut t = DocTab::fresh(&self.tabs.wake(), self.scale_factor(), self.page_mode, DocStatus::Loading { name });
                    self.recent.touch(&p, self.recent.page_of(&p).unwrap_or(0));
                    t.deferred = Some(p);
                    let id = self.tabs.next_id;
                    self.tabs.next_id += 1;
                    self.tabs.entries.push(Entry { id, parked: Some(Box::new(t)), left_at: 0 });
                    added = true;
                    self.tabs.entries.len() - 1
                }
            };
            if k == select {
                target = Some(i);
            }
        }
        self.tabs.changed();
        if let Some(t) = target {
            self.tabs_activate(t);
        }
        // The welcome screen (or a failed document) gives way.
        if replace && added && self.tabs.entries[self.tabs.active].id != old {
            if let Some(i) = self.tabs.entries.iter().position(|e| e.id == old) {
                self.tabs.entries.remove(i);
                if self.tabs.active > i {
                    self.tabs.active -= 1;
                }
            }
        }
        self.ui_changed();
    }

    /// The documents of the command line, and requests that came before
    /// the window.
    pub(super) fn tabs_open_cli(&mut self) {
        let files: Vec<PathBuf> = self.args.files().cloned().collect();
        if files.len() > 1 {
            let select = self.args.active_tab.map_or(0, |n| n - 1);
            // The editing options of the command line go with the tab shown first.
            let (demo, script) = (self.edit.demo, std::mem::take(&mut self.edit.script));
            self.open_documents(files, Some(select));
            self.edit.demo = demo;
            self.edit.script = script;
        } else if let Some(p) = files.into_iter().next() {
            self.open_path(p);
        } else {
            // No documents: the last session, if the setting says so
            // (`app/workflow.rs`).
            self.workflow_restore_session();
        }
        for r in std::mem::take(&mut self.tabs.queued) {
            self.tabs_open_request(r);
        }
        if let Some(s) = self.args.tab_script.clone() {
            for step in s.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let parts: Vec<&str> = step.split_whitespace().collect();
                match parts.as_slice() {
                    ["switch", n] if n.parse::<usize>().is_ok_and(|n| n >= 1) => self.tabs.script.steps.push_back(Step::Switch(n.parse::<usize>().unwrap_or(1) - 1)),
                    ["scroll", n] if n.parse::<u32>().is_ok() => self.tabs.script.steps.push_back(Step::Scroll(n.parse().unwrap_or(0))),
                    ["close"] => self.tabs.script.steps.push_back(Step::Close),
                    _ => eprintln!("tab-script: unknown step {step:?}"),
                }
            }
        }
    }

    /// Documents from another instance, the file dialog or a drop.
    pub(super) fn tabs_open_request(&mut self, mut r: OpenRequest) {
        // Taken: the other instance may exit now. (Answered at once, also
        // when the request waits for the window or for a save: the sender
        // gives up after a few seconds and would open the files itself.)
        if let Some(ack) = r.ack.take() {
            let _ = ack.send(());
        }
        if self.gfx.is_none() || self.edit.saving {
            self.tabs.queued.push(r);
            return;
        }
        let n = r.paths.len();
        self.open_documents(r.paths, None);
        if r.raise {
            self.tabs.forwarded += 1;
            log::info!("tabs: {n} document(s) from another instance; {} tab(s) open", self.tabs.len());
            if let (Some(g), None) = (&self.gfx, &self.screenshot) {
                if g.window.is_minimized() == Some(true) {
                    g.window.set_minimized(false);
                }
                g.window.focus_window();
            }
        }
    }

    /// Requests that waited for a save to finish.
    pub(super) fn tabs_open_queued(&mut self) {
        if self.gfx.is_none() || self.edit.saving {
            return;
        }
        for r in std::mem::take(&mut self.tabs.queued) {
            self.tabs_open_request(r);
        }
    }

    // ------------------------------------------------------- "Save as"

    /// Id of the shown tab.
    pub(super) fn tabs_shown_id(&self) -> u64 {
        self.tabs.entries[self.tabs.active].id
    }

    /// The "Save as" dialog opened for tab `id` (`None`: it closed).
    pub(super) fn tabs_save_dialog(&mut self, id: Option<u64>) {
        self.tabs.save_dialog = id;
    }

    /// Show the tab with id `id`. Returns whether it is shown (false: it
    /// was closed, or cannot be shown now).
    pub(super) fn tabs_show_id(&mut self, id: u64) -> bool {
        match self.tabs.entries.iter().position(|e| e.id == id) {
            Some(i) => self.tabs_activate(i),
            None => false,
        }
    }

    /// Files dropped on the window open together (after the drop).
    pub(super) fn tabs_open_dropped(&mut self) {
        if !self.tabs.dropped.is_empty() {
            let paths = std::mem::take(&mut self.tabs.dropped);
            self.open_documents(paths, None);
        }
    }

    // ----------------------------------------------------------- switching

    /// Show tab `i`. Returns whether it is shown now.
    pub(super) fn tabs_activate(&mut self, i: usize) -> bool {
        self.tabs_switch(i, false)
    }

    fn tabs_switch(&mut self, i: usize, closing: bool) -> bool {
        let old = self.tabs.active;
        if i >= self.tabs.len() || i == old || self.edit.saving || self.tabs.save_dialog.is_some() || self.tabs.entries[i].parked.is_none() {
            return i == old;
        }
        // What is being typed goes into the document it was typed into.
        self.edit_finish_typing();
        let deferred_here = self.tabs_park(closing);
        let mut t = self.tabs.entries[i].parked.take().expect("parked tab");
        swap_doc(self, &mut t);
        // (`deferred` and `side_tab` are not swapped: `t` still has the
        // shown tab's.)
        let deferred = t.deferred.take();
        t.deferred = deferred_here;
        let side_tab = std::mem::replace(&mut t.side_tab, self.ui.side_tab());
        self.ui.show_tab(side_tab);
        self.tabs.stamp += 1;
        self.tabs.entries[old].parked = Some(t);
        self.tabs.entries[old].left_at = self.tabs.stamp;
        self.tabs.active = i;
        self.tabs.changed();
        self.tabs_show(deferred);
        if !closing {
            // The engine's budgets (fitted to this machine, `engine_config`).
            let config = self.gfx.as_ref().map(|g| g.engine.config().clone()).unwrap_or_default();
            self.tabs.trim_handovers(&config);
        }
        true
    }

    /// The shown tab is about to be parked (or closed). Returns the file to
    /// open again when it is shown again.
    fn tabs_park(&mut self, closing: bool) -> Option<PathBuf> {
        self.remember_position();
        // A load still in flight belongs to the tab being left.
        self.load_generation += 1;
        self.pan = None;
        self.text_cursor = false;
        self.nav.hover = None;
        self.nav.press = None;
        self.vp.stop();
        self.search_on_view = false;
        let mut again = None;
        if matches!(self.status, DocStatus::Loading { .. }) || self.nav_extra.password.is_open() {
            // (A locked document has no `doc`; its prompt knows the file.)
            again = self.nav_extra.password.take().map(|(p, _)| p).or_else(|| self.doc.as_ref().map(|d| d.path.clone()));
            if let Some(p) = &again {
                self.status = DocStatus::Loading { name: file_name(p) };
            }
        }
        if !closing && again.is_none() {
            if let Some(s) = self.source.take() {
                // Keep the pages the engine has interpreted for the way back.
                self.source = Some(s.turned(self.rotation));
            }
        }
        self.release_handover_at = None;
        again
    }

    /// The tab just swapped in is shown: the shared parts follow it.
    fn tabs_show(&mut self, deferred: Option<PathBuf>) {
        let doc = self.edit.doc.clone();
        // Printing and prepress see the tab's unsaved changes too (in the
        // document's own colours, `app/views.rs`).
        let shown = self.views_print_doc();
        let layout = self.pending_view.clone().or_else(|| self.vp.layout().cloned());
        let scale = self.scale_factor();
        self.vp.set_scale_factor(scale);
        if let Some(g) = &mut self.gfx {
            match (&self.source, layout) {
                (Some(s), Some(l)) if deferred.is_none() => g.engine.set_document(Some((s.clone(), l))),
                _ => g.engine.set_document(None),
            }
        }
        self.install_capture();
        if let Some(t) = &mut self.textsel {
            t.set_document(doc.clone());
        }
        drop(doc);
        self.prepress.set_document(shown.clone());
        self.printing.set_document(shown, self.doc.as_ref().map(|d| d.path.as_path()));
        if self.search.is_none() {
            self.search = Search::start(self.tabs.wake());
        }
        self.signatures.poll();
        self.search_marks.0 = u64::MAX;
        // Handed-over pages the new source does not take are freed once its
        // view is ready.
        self.release_handover_at = self.source.as_ref().map(|_| Instant::now() + Duration::from_secs(5));
        if matches!(self.status, DocStatus::Ready { .. }) {
            self.timeline = Some(Timeline { shown_at: Instant::now(), first_content: false, first_complete: false, ready: false });
        }
        self.tabs_title();
        // The reading mode or the display may have changed meanwhile.
        self.views_sync();
        self.ui_changed();
        if let Some(p) = deferred {
            self.open_path(p);
        }
    }

    fn tabs_title(&self) {
        let Some(g) = &self.gfx else { return };
        let title = match (&self.doc, &self.status) {
            (_, DocStatus::Empty) => "Velor".to_owned(),
            (d, s) => {
                // The document's own title when it asks for it (`/DisplayDocTitle`).
                let name = self.extras.display_title.clone().unwrap_or_else(|| tab_name(d.as_ref().map(|d| d.path.as_path()), s));
                if self.edit.dirty() {
                    format!("• {name} — Velor")
                } else {
                    format!("{name} — Velor")
                }
            }
        };
        g.window.set_title(&title);
    }

    // ------------------------------------------------------------- closing

    /// Close tab `i`, asking first about unsaved changes.
    pub(super) fn tabs_close(&mut self, i: usize) {
        if self.edit.saving || self.edit.prompt || self.tabs.save_dialog.is_some() || i >= self.tabs.len() {
            return;
        }
        // (Unsaved page organizer or bookmark edits: apply or cancel first,
        // as for opening another file and closing the window.)
        if self.page_tools.guard_close() {
            self.ui_changed();
            return;
        }
        if i == self.tabs.active {
            // A field or note being typed counts as unsaved (`Editor::dirty`).
            self.edit_finish_typing();
        }
        if i != self.tabs.active {
            if self.tabs.parked(i).is_some_and(DocTab::dirty) {
                // Shown first, so the question is about what is seen.
                if self.tabs_activate(i) {
                    self.tabs_ask_close();
                }
            } else {
                self.tabs_remove_parked(i);
            }
            return;
        }
        if self.edit.dirty() {
            self.tabs_ask_close();
        } else {
            self.tabs_close_shown();
        }
    }

    fn tabs_ask_close(&mut self) {
        self.edit.pending = Some(Pending::CloseTab);
        self.edit.prompt = true;
        self.ui_changed();
    }

    fn tabs_remove_parked(&mut self, i: usize) {
        if i == self.tabs.active || self.tabs.parked(i).is_none() {
            return;
        }
        // For "Reopen closed tab"; its crash recovery record goes (it was
        // saved or its changes discarded).
        if let Some(t) = self.tabs.parked(i) {
            let (state, path) = (parked_state(t), t.path().map(Path::to_path_buf));
            self.workflow_tab_closed(state, path.as_deref());
        }
        let e = self.tabs.entries.remove(i);
        if self.tabs.active > i {
            self.tabs.active -= 1;
        }
        drop(e);
        self.tabs.changed();
        self.ui_changed();
    }

    /// Close the shown tab without asking (its changes were saved or
    /// discarded): the neighbour is shown, or the welcome screen.
    pub(super) fn tabs_close_shown(&mut self) {
        let i = self.tabs.active;
        if self.tabs.len() > 1 {
            let next = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
            if self.tabs_switch(next, true) {
                self.tabs_remove_parked(i);
            }
            return;
        }
        // The last tab: back to the welcome screen.
        if matches!(self.status, DocStatus::Empty) {
            return;
        }
        let (state, path) = (self.tabs_shown_state(), self.doc.as_ref().map(|d| d.path.clone()));
        self.workflow_tab_closed(state, path.as_deref());
        self.tabs_park(true);
        let mut t = DocTab::fresh(&self.tabs.wake(), self.scale_factor(), self.page_mode, DocStatus::Empty);
        swap_doc(self, &mut t);
        self.search = t.search.take();
        if let Some(s) = &mut self.search {
            s.set_document(None);
        }
        drop(t);
        self.tabs.changed();
        self.tabs_show(None);
    }

    /// The window is being closed: a parked tab with unsaved changes is
    /// shown and asked about first. Returns whether a question is open.
    pub(super) fn tabs_close_requested(&mut self) -> bool {
        if self.edit.saving || self.edit.dirty() {
            return false; // the shown tab is asked about (`edit_close_requested`)
        }
        match (0..self.tabs.len()).find(|&i| self.tabs.parked(i).is_some_and(DocTab::dirty)) {
            Some(i) => self.tabs_activate(i) && self.edit_close_requested(),
            None => false,
        }
    }

    /// After the answer about the shown tab while closing the window: the
    /// next tab with unsaved changes. Returns whether one is asked about.
    pub(super) fn tabs_close_window_next(&mut self) -> bool {
        let Some(i) = (0..self.tabs.len()).find(|&i| self.tabs.parked(i).is_some_and(DocTab::dirty)) else { return false };
        if !self.tabs_activate(i) {
            return false;
        }
        self.edit.pending = Some(Pending::Close);
        self.edit.prompt = true;
        self.ui_changed();
        true
    }

    // ----------------------------------------------------- strip and keys

    pub(super) fn tab_action(&mut self, a: TabAction) {
        let path_of = |app: &App, i: usize| -> Option<PathBuf> {
            if i == app.tabs.active {
                app.doc.as_ref().map(|d| d.path.clone())
            } else {
                app.tabs.parked(i).and_then(DocTab::path).map(Path::to_path_buf)
            }
        };
        match a {
            TabAction::Select(i) => {
                self.tabs_activate(i);
            }
            TabAction::Close(i) => self.tabs_close(i),
            TabAction::CloseShown => self.tabs_close(self.tabs.active),
            TabAction::CloseOthers(i) | TabAction::CloseRight(i) => {
                // Tabs with unsaved changes stay open.
                let right_only = matches!(a, TabAction::CloseRight(_));
                let keep = |j: usize| if right_only { j <= i } else { j == i };
                if !keep(self.tabs.active) && !self.edit.dirty() && !self.tabs_activate(i) {
                    return;
                }
                for j in (0..self.tabs.len()).rev() {
                    if !keep(j) && j != self.tabs.active && !self.tabs.parked(j).is_some_and(DocTab::dirty) {
                        self.tabs_remove_parked(j);
                    }
                }
            }
            TabAction::ShowInFolder(i) => {
                if let Some(p) = path_of(self, i) {
                    crate::tabbar::reveal(&p);
                }
            }
            TabAction::CopyPath(i) => {
                if let (Some(p), Some(g)) = (path_of(self, i), &mut self.gfx) {
                    let text = p.display().to_string();
                    match std::env::var_os("PDFRUST_CLIPBOARD_FILE").filter(|v| !v.is_empty()) {
                        Some(f) => {
                            let _ = std::fs::write(f, text);
                        }
                        None => g.egui_state.set_clipboard_text(text),
                    }
                }
            }
            TabAction::Move { from, to } => {
                let n = self.tabs.len();
                if from < n && to < n && from != to {
                    let e = self.tabs.entries.remove(from);
                    self.tabs.entries.insert(to, e);
                    self.tabs.active = moved_index(self.tabs.active, from, to);
                    self.tabs.changed();
                }
            }
        }
        self.ui_changed();
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab, Ctrl+W / Ctrl+F4, Alt+1..9. Returns
    /// whether the key was taken.
    pub(super) fn tabs_key(&mut self, ev: &KeyEvent) -> bool {
        if ev.state != ElementState::Pressed
            || self.edit.prompt
            || self.ui.dialog_open()
            || self.page_tools.is_open()
            || self.nav_modal_open()
            || self.printing.dialog_open()
        {
            return false;
        }
        let (ctrl, shift, alt) = (self.modifiers.control_key(), self.modifiers.shift_key(), self.modifiers.alt_key());
        let code = match ev.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        let n = self.tabs.len();
        if ctrl && !alt && (matches!(ev.logical_key, Key::Named(NamedKey::Tab)) || code == Some(KeyCode::Tab)) {
            if n > 1 {
                let i = self.tabs.active;
                self.tabs_activate(if shift { (i + n - 1) % n } else { (i + 1) % n });
            }
            return n > 1;
        }
        let close = ctrl && !alt && !shift && (code == Some(KeyCode::KeyW) || code == Some(KeyCode::F4) || matches!(&ev.logical_key, Key::Character(s) if s.eq_ignore_ascii_case("w")));
        if close {
            if !ev.repeat && (n > 1 || !matches!(self.status, DocStatus::Empty)) {
                self.tabs_close(self.tabs.active);
            }
            return true;
        }
        if alt && !ctrl && !shift && n > 1 {
            let digit = match code {
                Some(KeyCode::Digit1) => Some(1),
                Some(KeyCode::Digit2) => Some(2),
                Some(KeyCode::Digit3) => Some(3),
                Some(KeyCode::Digit4) => Some(4),
                Some(KeyCode::Digit5) => Some(5),
                Some(KeyCode::Digit6) => Some(6),
                Some(KeyCode::Digit7) => Some(7),
                Some(KeyCode::Digit8) => Some(8),
                Some(KeyCode::Digit9) => Some(9),
                _ => None,
            };
            if let Some(d) = digit {
                // Alt+9: the last tab, as in browsers.
                self.tabs_activate(if d == 9 { n - 1 } else { (d - 1).min(n - 1) });
                return true;
            }
        }
        false
    }

    // ------------------------------------------------------------ automation

    /// Screenshot mode: tab work still to do (`--tab-script`, or waiting
    /// for another instance in `--instance-test`).
    pub(super) fn tabs_busy(&mut self) -> bool {
        if self.args.instance_test.is_some() && self.screenshot.is_some() && self.tabs.forwarded == 0 {
            return true;
        }
        let Some(step) = self.tabs.script.steps.front().cloned() else { return false };
        if !self.has_doc() || self.pending_view.is_some() {
            return true;
        }
        let ready = self.timeline.as_ref().is_some_and(|t| t.ready);
        match step {
            Step::Close => {
                if ready && self.edit.script.is_empty() && !self.edit.demo {
                    self.tabs.script.steps.pop_front();
                    println!("tab-script: close tab {} of {}", self.tabs.active + 1, self.tabs.len());
                    self.tabs_close(self.tabs.active);
                }
            }
            Step::Switch(i) => match self.tabs.script.switched {
                None if ready => {
                    let before = self.tabs.kept();
                    if self.tabs_activate(i) {
                        self.tabs.script.switched = Some(Instant::now());
                        let kept = self.source.as_ref().map_or(0, |s| s.handover_len());
                        println!(
                            "tab-script: switch to tab {} ({}): {} kept pages to take; parked tabs keep {} pages, {:.1} MB heap, {:.1} MB mapped (before: {} pages)",
                            i + 1,
                            tab_name(self.doc.as_ref().map(|d| d.path.as_path()), &self.status),
                            kept,
                            self.tabs.kept().0,
                            self.tabs.kept().1 as f64 / 1048576.0,
                            self.tabs.kept().2 as f64 / 1048576.0,
                            before.0
                        );
                    } else {
                        self.tabs.script.steps.pop_front();
                    }
                }
                Some(t0) if ready => {
                    let s = self.last_stats;
                    let rs = self.gfx.as_ref().map(|g| g.engine.raster_stats());
                    println!(
                        "tab-script: tab {} view ready {:.0} ms after the switch; page cache {:.1} MB, mapped {:.1} MB, vram {:.1} MB; page loads so far {}; process {}",
                        i + 1,
                        t0.elapsed().as_secs_f64() * 1000.0,
                        s.page_cache_bytes as f64 / 1048576.0,
                        s.mapped_cache_bytes as f64 / 1048576.0,
                        s.vram_bytes as f64 / 1048576.0,
                        rs.map_or(0, |r| r.page_loads),
                        process_memory()
                    );
                    self.tabs.script.switched = None;
                    self.tabs.script.steps.pop_front();
                }
                _ => {}
            },
            Step::Scroll(frames) => {
                let open = self.tabs.len();
                let sc = &mut self.tabs.script;
                if sc.frames == 0 && sc.last_run.is_none() && !ready {
                    return true;
                }
                let run = self.ui_cache.last_run();
                if sc.frames > 0 && run != sc.last_run {
                    sc.egui_runs += 1;
                }
                sc.last_run = run;
                if sc.frames >= frames {
                    println!("tab-script: scrolled {} frames ({} tabs open): egui ran on {} of them; process {}", frames, open, sc.egui_runs, process_memory());
                    *sc = Script { steps: std::mem::take(&mut sc.steps), ..Default::default() };
                    sc.steps.pop_front();
                    return true;
                }
                sc.frames += 1;
                let now = now_secs(self.epoch);
                let d = self.vp.logical(24.0);
                self.vp.scroll_immediate(Vec2::new(0.0, d), now);
            }
        }
        true
    }
}

/// The view of a laid-out viewport, to show it again (session restore,
/// reopening a closed tab, another window).
pub(super) fn view_snapshot(vp: &Viewport, rotation: Rotation) -> Option<crate::edit::ViewSnapshot> {
    vp.layout()?;
    let (w, h) = vp.size();
    Some(crate::edit::ViewSnapshot {
        rotation,
        fit: vp.fit(),
        fit_height: vp.fits_height(),
        zoom_relative: vp.zoom_relative(),
        centre: vp.screen_to_doc(pdfrust_core::kurbo::Point::new(w * 0.5, h * 0.5)),
        page: vp.current_page(),
    })
}

/// A view for a tab never shown: fit width, at the top.
fn default_snapshot(rotation: Rotation) -> crate::edit::ViewSnapshot {
    crate::edit::ViewSnapshot { rotation, fit: Some(crate::viewport::Fit::Width), fit_height: false, zoom_relative: 1.0, centre: pdfrust_core::kurbo::Point::ZERO, page: None }
}

/// What a parked tab is, for a session (`None`: nothing to reopen).
fn parked_state(t: &DocTab) -> Option<crate::session::TabState> {
    let path = t.path()?;
    if !recent::kept_in_history(path) {
        return None;
    }
    let shown = matches!(t.status, DocStatus::Ready { .. }) && t.deferred.is_none();
    let v = shown.then(|| view_snapshot(&t.vp, t.rotation)).flatten().or(t.edit.reopen_view).unwrap_or_else(|| default_snapshot(t.rotation));
    Some(crate::session::state_of(path, &v, t.page_mode, t.side_tab))
}

impl App {
    /// What the shown tab is, for a session.
    pub(super) fn tabs_shown_state(&self) -> Option<crate::session::TabState> {
        let path = self.doc.as_ref()?.path.as_path();
        if !recent::kept_in_history(path) {
            return None;
        }
        let ready = matches!(self.status, DocStatus::Ready { .. }) && self.pending_view.is_none();
        let v = ready.then(|| view_snapshot(&self.vp, self.rotation)).flatten().or(self.edit.reopen_view).unwrap_or_else(|| default_snapshot(self.rotation));
        Some(crate::session::state_of(path, &v, self.page_mode, self.ui.side_tab()))
    }

    /// Every tab, for the session file, and the shown one among them.
    pub(super) fn tabs_session(&self) -> (Vec<crate::session::TabState>, usize) {
        let mut out = Vec::new();
        let mut active = 0;
        for i in 0..self.tabs.len() {
            let s = if i == self.tabs.active { self.tabs_shown_state() } else { self.tabs.parked(i).and_then(parked_state) };
            if let Some(s) = s {
                if i <= self.tabs.active {
                    active = out.len();
                }
                out.push(s);
            }
        }
        (out, active)
    }

    /// Open tabs as `list` describes them (a session, a closed tab): each
    /// opens when it is shown; the one at `active` is shown now.
    pub(super) fn tabs_restore(&mut self, list: Vec<crate::session::TabState>, active: usize) {
        if list.is_empty() || self.edit.saving {
            return;
        }
        let old = self.tabs.entries[self.tabs.active].id;
        let replace = self.tab_replaceable();
        let mut target = None;
        let mut added = false;
        for (k, s) in list.into_iter().enumerate() {
            let p = recent::normalize(&s.path);
            let i = match self.tab_of(&p) {
                Some(i) => i,
                None => {
                    let mut t = DocTab::fresh(&self.tabs.wake(), self.scale_factor(), s.layout, DocStatus::Loading { name: file_name(&p) });
                    t.edit.reopen_view = Some(crate::session::snapshot_of(&s));
                    t.side_tab = s.side_tab;
                    t.deferred = Some(p);
                    let id = self.tabs.next_id;
                    self.tabs.next_id += 1;
                    self.tabs.entries.push(Entry { id, parked: Some(Box::new(t)), left_at: 0 });
                    added = true;
                    self.tabs.entries.len() - 1
                }
            };
            if k == active {
                target = Some(i);
            }
        }
        self.tabs.changed();
        if let Some(t) = target {
            self.tabs_activate(t);
        }
        if replace && added && self.tabs.entries[self.tabs.active].id != old {
            if let Some(i) = self.tabs.entries.iter().position(|e| e.id == old) {
                self.tabs.entries.remove(i);
                if self.tabs.active > i {
                    self.tabs.active -= 1;
                }
            }
        }
        self.ui_changed();
    }

    /// Index of the tab with id `id`.
    pub(super) fn tabs_index_of(&self, id: u64) -> Option<usize> {
        self.tabs.entries.iter().position(|e| e.id == id)
    }

    /// Close the tab showing `path` (crash recovery writes that file), unless
    /// it has unsaved changes. Returns whether no tab shows it any more.
    pub(super) fn tabs_close_file(&mut self, path: &Path) -> bool {
        let Some(i) = self.tab_of(&recent::normalize(path)) else { return true };
        let dirty = if i == self.tabs.active { self.edit.dirty() } else { self.tabs.parked(i).is_some_and(DocTab::dirty) };
        if dirty {
            return false;
        }
        self.tabs_close(i);
        self.tab_of(&recent::normalize(path)).is_none()
    }

    /// Whether `path` is open in a tab.
    pub(super) fn tabs_is_open(&self, path: &Path) -> bool {
        self.tab_of(&recent::normalize(path)).is_some()
    }

    /// The open tabs to search ("All open tabs"): a shown or parked document
    /// as it is, a tab not opened yet from its file.
    pub(super) fn tabs_search_targets(&self) -> Vec<crate::search_scope::Target> {
        use crate::search_scope::{Source, Target};
        let mut out = Vec::new();
        for (i, e) in self.tabs.entries.iter().enumerate() {
            let (doc, path, status) = if i == self.tabs.active {
                (self.edit.doc.clone(), self.doc.as_ref().map(|d| d.path.clone()), &self.status)
            } else {
                let Some(t) = e.parked.as_deref() else { continue };
                (if t.deferred.is_none() { t.edit.doc.clone() } else { None }, t.path().map(Path::to_path_buf), &t.status)
            };
            let Some(path) = path else { continue };
            let label = tab_name(Some(&path), status);
            let source = match doc {
                Some(d) if matches!(status, DocStatus::Ready { .. }) => Source::Doc(d, path),
                _ => Source::Path(path),
            };
            out.push(Target { label, tab: Some(e.id), source });
        }
        out
    }
}

/// The process's private and working-set memory, for `--tab-script`.
fn process_memory() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_faults: u32,
            peak_working_set: usize,
            working_set: usize,
            quota_peak_paged: usize,
            quota_paged: usize,
            quota_peak_nonpaged: usize,
            quota_nonpaged: usize,
            pagefile: usize,
            peak_pagefile: usize,
            private: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
        }
        let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
        // SAFETY: the pseudo handle of this process and a correctly sized struct.
        if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0 {
            return format!("private {:.0} MB, working set {:.0} MB", c.private as f64 / 1048576.0, c.working_set as f64 / 1048576.0);
        }
    }
    "memory unknown".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_recent_tab_keeps_its_pages_and_older_ones_share_half_the_budget() {
        const MB: usize = 1 << 20;
        // Most recently left first.
        let keep = keep_handovers(&[(600 * MB, 0), (100 * MB, 0), (300 * MB, 0), (0, 0), (50 * MB, 0)], 768 * MB, 8192 * MB);
        assert_eq!(keep, [true, true, false, true, true]);
        // Mapped bytes count against their own budget.
        assert_eq!(keep_handovers(&[(1, 5000 * MB), (1, 4000 * MB), (1, 3000 * MB)], 768 * MB, 8192 * MB), [true, true, false]);
        assert_eq!(keep_handovers(&[(1, 1000), (1, 5000 * MB)], 768 * MB, 8192 * MB), [true, false]);
        assert_eq!(keep_handovers(&[(900 * MB, 0)], 768 * MB, 8192 * MB), [false]);
    }

    #[test]
    fn moving_a_tab_keeps_the_shown_one_shown() {
        // Tabs a b c d, `b` (1) shown.
        assert_eq!(moved_index(1, 1, 3), 3, "the shown tab itself");
        assert_eq!(moved_index(1, 0, 2), 0, "one before it moved behind it");
        assert_eq!(moved_index(1, 3, 0), 2, "one behind it moved before it");
        assert_eq!(moved_index(1, 2, 3), 1, "elsewhere");
        assert!(same_path(Path::new(r"C:\Docs\A.pdf"), Path::new(r"C:\Docs\A.pdf")));
        assert_eq!(same_path(Path::new(r"C:\Docs\A.pdf"), Path::new(r"c:\docs\a.PDF")), cfg!(windows));
        assert!(!same_path(Path::new(r"C:\Docs\A.pdf"), Path::new(r"C:\Docs\B.pdf")));
    }

    #[test]
    fn the_strip_exists_only_with_two_tabs_and_changes_only_with_them() {
        let mut tabs = Tabs::default();
        let status = DocStatus::Ready { name: "a.pdf".into() };
        let doc = DocInfo { path: PathBuf::from(r"C:\x\a.pdf"), bytes: None };
        assert_eq!(tabs.ui_key(), 0);
        assert!(tabs.synced(Some(&doc), &status, false, None).is_none(), "one document: no strip");
        let mut t = DocTab::fresh(&tabs.wake(), 1.0, PageMode::Single, DocStatus::Loading { name: "b.pdf".into() });
        t.deferred = Some(PathBuf::from(r"C:\x\b.pdf"));
        tabs.entries.push(Entry { id: 9, parked: Some(Box::new(t)), left_at: 0 });
        tabs.changed();
        let key = tabs.ui_key();
        assert_ne!(key, 0);
        let s = tabs.synced(Some(&doc), &status, true, None).unwrap().clone();
        assert_eq!(s.tabs.iter().map(|t| (t.name.as_str(), t.dirty)).collect::<Vec<_>>(), [("a.pdf", true), ("b.pdf", false)]);
        assert_eq!(s.active, 0);
        // Scrolling, a page change, a status change: the key stays.
        let _ = tabs.synced(Some(&doc), &status, false, None);
        assert_eq!(tabs.ui_key(), key);
        // The document asks for its title shown (`/DisplayDocTitle`).
        let s = tabs.synced(Some(&doc), &status, false, Some("Annual report")).unwrap().clone();
        assert_eq!(s.tabs[0].name, "Annual report");
        assert_eq!(s.tabs[0].path.as_deref(), Some(doc.path.as_path()), "the tooltip keeps the file");
        tabs.changed();
        assert_ne!(tabs.ui_key(), key);
    }
}
