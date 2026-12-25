//! The viewer workflow features on the window: session restore and
//! "Reopen closed tab" (`session.rs`), crash recovery of unsaved edits
//! (`recovery.rs`), full screen and presentation (`present.rs`), marquee
//! zoom, the loupe and snapshots (`viewtools.rs`), search scopes
//! (`search_scope.rs`) and moving a tab to a window of its own.
//!
//! Everything here is idle until used: per frame a few `Option` checks, a
//! session text made at most every [`SESSION_EVERY`] seconds, the editor's
//! update bytes at most every `recovery::INTERVAL_SECS` while a document
//! has unsaved changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, PhysicalKey};
use winit::window::{Fullscreen, WindowAttributes};

use super::{now_secs, App};
use crate::l10n::Text;
use crate::overlay::Quad;
use crate::present::{Step, Typed};
use crate::recovery::{self, FileState, Meta};
use crate::search_scope::{self, Group, Item, Kind, MultiSearch, Scope};
use crate::session::{self, ClosedTabs, Session, TabState, WindowState};
use crate::ui::{DocStatus, PageMode};
use crate::viewport::ViewMemo;
use crate::viewtools;
use crate::workflow::Action;

/// The session is written at most this often while running (seconds).
const SESSION_EVERY: f64 = 20.0;
/// A notice stays this long (seconds).
const NOTICE_SECS: f64 = 8.0;
/// The other window has this long to say it opened the document.
const HANDOFF_SECS: f64 = 30.0;
/// The loupe's side, points.
const LOUPE_SIDE: f32 = 220.0;
/// The loupe renders pages at most this many pixels on a side (textures).
const LOUPE_MAX_SIDE: f64 = 8000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Marquee,
    Snapshot,
}

struct Drag {
    kind: DragKind,
    /// Window pixels.
    start: Option<Point>,
    cur: Point,
}

struct Presenting {
    was_fullscreen: bool,
    memo: ViewMemo,
    page_mode: PageMode,
    paged: bool,
    black: bool,
    typed: Typed,
    last_move: f64,
}

struct LoupeTex {
    page: usize,
    wanted: f64,
    scale: f64,
    rotation: u32,
    doc: usize,
    tex: egui::TextureHandle,
    size: (usize, usize),
}

struct Loupe {
    mag: f64,
    tex: Option<LoupeTex>,
    /// Job id and what it is for (page, wanted scale, rotation, document).
    job: Option<(u64, usize, f64, u32, usize)>,
    /// (page, point in turned page space) under the pointer.
    at: Option<(usize, Point)>,
}

struct Snap {
    doc: Arc<pdfrust_scene::Document>,
    page: usize,
    /// Turned page space.
    rect: Rect,
    rotation: u32,
    /// Physical pixels per point of the view when it was taken.
    view_zoom: f64,
    dpi: Option<u32>,
    job: Option<u64>,
    image: Option<(usize, usize, Arc<Vec<u8>>)>,
    status: String,
}

struct Handoff {
    file: PathBuf,
    tab: u64,
    deadline: f64,
    child: std::process::Child,
}

struct Offer {
    meta: Meta,
    state: Option<FileState>,
    busy: bool,
}

/// What a background task (a file dialog, a write) came back with.
enum Done {
    Scanned(Vec<(Meta, FileState)>),
    Folder(Option<PathBuf>, String, pdfrust_scene::SearchOptions, bool),
    Png(Option<PathBuf>),
    Recovered { key: String, result: Result<PathBuf, String> },
}

/// What the interface asked for this run (handled after it).
enum Ev {
    Result(usize, usize),
    Offer(usize, OfferAnswer),
    OfferLater,
    SnapDpi(Option<u32>),
    SnapSave,
    SnapClose,
}

#[derive(Clone, Copy)]
enum OfferAnswer {
    Recover,
    SaveCopy,
    Discard,
}

/// Where to go once a document is shown (a result in another tab or file).
struct Jump {
    path: PathBuf,
    page: usize,
    rect: Option<[f32; 4]>,
}

pub(super) struct Workflow {
    /// The data folder (`None`: automation modes, nothing persists).
    dir: Option<PathBuf>,
    /// Started with `--new-window`: it does not write the session.
    secondary: bool,
    /// History was on at the last look (off: nothing persists).
    history: bool,
    restore: Option<Session>,
    /// The crash-loop guard counts this start until it got going.
    guard: bool,
    last_session: String,
    session_at: f64,
    /// The window's last place while neither maximized nor full screen.
    normal: Option<(i32, i32, u32, u32)>,
    pub(super) closed: ClosedTabs,
    /// A tab moved to another window is not a closed tab.
    pub(super) handing_off: bool,
    notice: Option<(String, f64)>,
    writer: Option<recovery::Writer>,
    /// Update fingerprints written, per document.
    written: HashMap<String, u64>,
    recovery_at: f64,
    offers: Vec<Offer>,
    present: Option<Presenting>,
    /// Full screen hides the interface (F11).
    chrome_hidden: bool,
    fullscreen: bool,
    drag: Option<Drag>,
    loupe: Option<Loupe>,
    renderer: Option<viewtools::Renderer>,
    snap: Option<Snap>,
    handoff: Option<Handoff>,
    handoffs: u32,
    /// Tell the window that started this one when the document is shown.
    ready_file: Option<PathBuf>,
    results: search_scope::Results,
    bookmarks_wait: Option<(String, pdfrust_scene::SearchOptions)>,
    jump: Option<Jump>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    events: Vec<Ev>,
    dialog: bool,
    scan_pending: bool,
}

impl Default for Workflow {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            dir: None,
            secondary: false,
            history: false,
            restore: None,
            guard: false,
            last_session: String::new(),
            session_at: 0.0,
            normal: None,
            closed: ClosedTabs::default(),
            handing_off: false,
            notice: None,
            writer: None,
            written: HashMap::new(),
            recovery_at: 0.0,
            offers: Vec::new(),
            present: None,
            chrome_hidden: false,
            fullscreen: false,
            drag: None,
            loupe: None,
            renderer: None,
            snap: None,
            handoff: None,
            handoffs: 0,
            ready_file: None,
            results: Default::default(),
            bookmarks_wait: None,
            jump: None,
            tx,
            rx,
            events: Vec::new(),
            dialog: false,
            scan_pending: false,
        }
    }
}

/// Whether a window at `r` (x, y, w, h) shows enough on one of `monitors`
/// (x, y, w, h) to be grabbed: its title bar's middle part is on one.
pub(super) fn on_a_monitor(r: (i32, i32, u32, u32), monitors: &[(i32, i32, u32, u32)]) -> bool {
    let (x, y, w, _) = r;
    let (cx, cy) = (x as i64 + w as i64 / 2, y as i64 + 16);
    monitors.iter().any(|&(mx, my, mw, mh)| cx >= mx as i64 && cx < mx as i64 + mw as i64 && cy >= my as i64 && cy < my as i64 + mh as i64)
}

/// Pre-computed for the egui run (the closure has no access to `App`).
pub(super) struct Overlay {
    loupe: Option<(egui::Rect, egui::TextureId, egui::Rect)>,
    hide_cursor: bool,
    repaint_in: Option<f64>,
    hint: Option<String>,
}

impl Workflow {
    /// The interface cache key's part (things egui shows from here).
    pub(super) fn ui_key(&self) -> u64 {
        let mut k = 0u64;
        k |= u64::from(self.chrome_hidden) << 1;
        k |= u64::from(self.present.is_some()) << 2;
        k |= u64::from(self.notice.is_some()) << 3;
        k |= u64::from(self.results.open) << 4;
        k |= u64::from(!self.offers.is_empty()) << 5;
        k |= u64::from(self.snap.is_some()) << 6;
        k |= u64::from(self.loupe.is_some()) << 7;
        k |= u64::from(self.drag.is_some()) << 8;
        if k == 0 {
            0
        } else {
            k << 40
        }
    }

    pub(super) fn presenting(&self) -> bool {
        self.present.is_some()
    }

    pub(super) fn black(&self) -> bool {
        self.present.as_ref().is_some_and(|p| p.black)
    }

    fn note(&mut self, text: String, now: f64) {
        self.notice = Some((text, now + NOTICE_SECS));
    }

    /// The egui part: notices, the loupe, results, the recovery offer, the
    /// snapshot dialog (run inside `App::frame`'s egui run).
    pub(super) fn show(&mut self, ctx: &egui::Context, area: egui::Rect, o: &Overlay, now: f64) {
        if let Some((rect, tex, uv)) = o.loupe {
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("pdfrust-loupe")));
            p.rect_filled(rect, egui::CornerRadius::same(8), egui::Color32::WHITE);
            p.image(tex, rect, uv, egui::Color32::WHITE);
            p.rect_stroke(rect, egui::CornerRadius::same(8), egui::Stroke::new(1.5, *crate::theme::ACCENT), egui::StrokeKind::Outside);
        }
        if o.hide_cursor {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if let Some(s) = o.repaint_in {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(s.max(0.05)));
        }
        let text = self.notice.as_ref().filter(|(_, until)| now < *until).map(|(t, _)| t.clone()).or_else(|| o.hint.clone());
        if self.notice.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.notice = None;
        }
        if let Some(t) = text {
            egui::Area::new(egui::Id::unique("pdfrust-workflow-notice"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::CENTER_BOTTOM)
                .fixed_pos(egui::pos2(area.center().x, area.bottom() - 24.0))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(*crate::theme::POPUP_BG)
                        .stroke(egui::Stroke::new(1.0, crate::theme::POPUP_EDGE))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(egui::RichText::new(t).color(*crate::theme::TEXT)).selectable(false));
                        });
                });
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        if let Some((g, i)) = search_scope::results_window(ctx, area, &mut self.results) {
            self.events.push(Ev::Result(g, i));
        }
        self.offer_window(ctx);
        self.snapshot_window(ctx);
    }

    fn offer_window(&mut self, ctx: &egui::Context) {
        use crate::recovery::T;
        if self.offers.is_empty() {
            return;
        }
        let mut events = Vec::new();
        egui::Window::new(T::Title.get()).id(egui::Id::unique("pdfrust-recovery")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
            ui.set_max_width(520.0);
            ui.label(T::Intro.get());
            ui.add_space(6.0);
            for (i, o) in self.offers.iter().enumerate() {
                ui.separator();
                let name = o.meta.path.file_name().map_or_else(|| o.meta.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                ui.label(egui::RichText::new(name).strong()).on_hover_text(o.meta.path.display().to_string());
                let state = o.state;
                match state {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(T::Checking.get());
                        });
                    }
                    Some(FileState::Changed) if o.meta.has_base => {
                        ui.label(egui::RichText::new(T::Changed.get()).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                    }
                    Some(FileState::Missing) if o.meta.has_base => {
                        ui.label(egui::RichText::new(T::Gone.get()).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                    }
                    Some(FileState::Changed | FileState::Missing) => {
                        ui.label(egui::RichText::new(T::Lost.get()).size(crate::theme::CAPTION).color(*crate::theme::DANGER));
                    }
                    Some(FileState::Same) => {}
                }
                ui.add_enabled_ui(!o.busy && state.is_some(), |ui| {
                    ui.horizontal(|ui| {
                        if state == Some(FileState::Same) && ui.button(T::Recover.get()).on_hover_text(T::RecoverTip.get()).clicked() {
                            events.push(Ev::Offer(i, OfferAnswer::Recover));
                        }
                        if (state == Some(FileState::Same) || o.meta.has_base) && ui.button(T::SaveCopy.get()).clicked() {
                            events.push(Ev::Offer(i, OfferAnswer::SaveCopy));
                        }
                        if ui.button(T::Discard.get()).clicked() {
                            events.push(Ev::Offer(i, OfferAnswer::Discard));
                        }
                    });
                });
            }
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(T::Later.get()).clicked() {
                    events.push(Ev::OfferLater);
                }
            });
        });
        self.events.extend(events);
    }

    fn snapshot_window(&mut self, ctx: &egui::Context) {
        use crate::viewtools::T;
        let Some(s) = &self.snap else { return };
        let mut events = Vec::new();
        let mut open = true;
        egui::Window::new(crate::workflow::T::SnapshotTitle.get())
            .id(egui::Id::unique("pdfrust-snapshot"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -24.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(T::Resolution.get());
                    let label = |d: Option<u32>| d.map_or_else(|| T::AtZoom.get().to_owned(), |d| format!("{d} dpi"));
                    let mut dpi = s.dpi;
                    let r = egui::ComboBox::from_id_salt("snapshot-dpi").selected_text(label(dpi)).show_ui(ui, |ui| {
                        for d in viewtools::SNAPSHOT_DPI {
                            ui.selectable_value(&mut dpi, d, label(d));
                        }
                    });
                    crate::a11y::label(&r.response, egui::accesskit::Role::ComboBox, T::Resolution.get());
                    if dpi != s.dpi {
                        events.push(Ev::SnapDpi(dpi));
                    }
                });
                if s.job.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(T::Rendering.get());
                    });
                } else if !s.status.is_empty() {
                    ui.label(egui::RichText::new(&s.status).size(crate::theme::CAPTION).color(*crate::theme::TEXT_DIM));
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(s.image.is_some() && s.job.is_none(), egui::Button::new(T::SavePng.get())).clicked() {
                        events.push(Ev::SnapSave);
                    }
                    if ui.button(crate::workflow::T::Close.get()).clicked() {
                        events.push(Ev::SnapClose);
                    }
                });
            });
        if !open {
            events.push(Ev::SnapClose);
        }
        self.events.extend(events);
    }
}

impl App {
    fn wf_now(&self) -> f64 {
        now_secs(self.epoch)
    }

    fn wf_wake(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.wake.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    fn wf_automated(&self) -> bool {
        self.screenshot.is_some() || self.bench.is_some() || self.args.quit_after.is_some()
    }

    fn wf_history_on() -> bool {
        crate::settings::get().remember_recent && !crate::startup::history_off()
    }

    // ------------------------------------------------------------- startup

    /// Before the window: what persists, the last session and the window's
    /// place from it, the recovery records to offer.
    pub(super) fn workflow_init(&mut self, event_loop: &ActiveEventLoop, mut attrs: WindowAttributes) -> WindowAttributes {
        self.workflow.ready_file = std::env::var_os("PDFRUST_READY_FILE").filter(|v| !v.is_empty()).map(PathBuf::from);
        if self.wf_automated() {
            return attrs;
        }
        let Some(dir) = crate::previews::data_root() else { return attrs };
        self.workflow.dir = Some(dir.clone());
        self.workflow.secondary = self.args.new_window;
        self.workflow.history = Self::wf_history_on();
        if !self.workflow.history {
            session::forget(&dir);
            recovery::delete_all(&dir.join("recovery"));
            return attrs;
        }
        self.workflow.writer = recovery::Writer::start(dir.join("recovery"));
        // Records of earlier runs are looked for once the window is up.
        self.workflow.scan_pending = true;
        let no_files = self.args.files().next().is_none();
        if no_files && !self.workflow.secondary && session::on_startup() == session::OnStartup::Reopen {
            if !session::begin_start(&dir) {
                log::warn!("session: the last two starts did not get going; not restoring the last session");
                self.workflow.notice = Some((session::T::CrashLoop.get().to_owned(), NOTICE_SECS));
                // This start is empty: the next may restore again.
                session::mark_started(&dir);
            } else if let Some(s) = session::load(&dir).filter(|s| !s.tabs.is_empty()) {
                if let (Some(w), None) = (s.window, self.args.size) {
                    let monitors: Vec<(i32, i32, u32, u32)> =
                        event_loop.available_monitors().map(|m| (m.position().x, m.position().y, m.size().width, m.size().height)).collect();
                    attrs = attrs.with_inner_size(winit::dpi::PhysicalSize::new(w.width, w.height));
                    if on_a_monitor((w.x, w.y, w.width, w.height), &monitors) {
                        attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(w.x, w.y));
                    }
                    if w.maximized {
                        attrs = attrs.with_maximized(true);
                    }
                    self.workflow.normal = Some((w.x, w.y, w.width, w.height));
                }
                self.workflow.guard = true;
                self.workflow.restore = Some(s);
            } else {
                session::mark_started(&dir);
            }
        }
        attrs
    }

    /// No documents on the command line: the last session (`tabs.rs`).
    pub(super) fn workflow_restore_session(&mut self) {
        let Some(s) = self.workflow.restore.take() else { return };
        let (tabs, active, missing) = session::plan(&s, |p| p.is_file());
        log::info!("session: reopening {} tab(s), {missing} missing", tabs.len());
        let now = self.wf_now();
        if missing > 0 {
            self.workflow.note(session::T::Missing.fill(&[&missing]), now);
        }
        if tabs.is_empty() {
            self.workflow_mark_started();
            return;
        }
        if s.sidebar && !self.ui.sidebar_open() {
            self.ui.toggle_sidebar();
        }
        // The view comes from the session, not from the command line.
        self.cli_view_applied = true;
        self.tabs_restore(tabs, active);
    }

    fn workflow_mark_started(&mut self) {
        if std::mem::take(&mut self.workflow.guard) {
            if let Some(d) = &self.workflow.dir {
                session::mark_started(d);
            }
        }
    }

    // ------------------------------------------------------------ per frame

    /// Once per frame, before the interface runs.
    pub(super) fn workflow_frame(&mut self, now: f64) {
        // Records of earlier runs that ended without saving (on a thread:
        // the files are compared with what the records were made for).
        if std::mem::take(&mut self.workflow.scan_pending) {
            if let Some(rec) = self.workflow.dir.as_ref().map(|d| d.join("recovery")) {
                let (tx, wake) = (self.workflow.tx.clone(), self.wf_wake());
                let _ = std::thread::Builder::new().name("pdfrust-recovery-scan".into()).spawn(move || {
                    let found: Vec<(Meta, FileState)> = recovery::scan(&rec, recovery::process_alive)
                        .into_iter()
                        .map(|m| {
                            let s = recovery::file_state(&m);
                            (m, s)
                        })
                        .collect();
                    if !found.is_empty() {
                        let _ = tx.send(Done::Scanned(found));
                        wake();
                    }
                });
            }
        }
        // The window that started this one waits for the document to show.
        if self.workflow.ready_file.is_some() && self.has_doc() {
            if let Some(f) = self.workflow.ready_file.take() {
                let _ = std::fs::write(&f, b"ok");
            }
        }
        // A restored session got going: the crash-loop guard is satisfied.
        if self.workflow.guard && self.frames_drawn > 0 && !matches!(self.status, DocStatus::Loading { .. }) {
            self.workflow_mark_started();
        }
        // Full screen (F11 or presentation) hides the interface.
        let fs = self.gfx.as_ref().is_some_and(|g| g.window.fullscreen().is_some());
        if fs != self.workflow.fullscreen {
            self.workflow.fullscreen = fs;
            if fs && self.workflow.present.is_none() {
                self.workflow.note(crate::present::T::LeaveHint.get().to_owned(), now - NOTICE_SECS + 3.0);
            }
        }
        let hidden = fs || self.workflow.present.is_some();
        if hidden != self.workflow.chrome_hidden {
            self.workflow.chrome_hidden = hidden;
            crate::present::set_chrome_hidden(hidden);
            self.ui_changed();
        }
        // History switched off meanwhile: nothing more is kept.
        if self.workflow.dir.is_some() && self.workflow.history && !Self::wf_history_on() {
            self.workflow.history = false;
            if let Some(d) = &self.workflow.dir {
                session::forget(d);
            }
            if let Some(w) = &self.workflow.writer {
                w.delete_all();
            }
            self.workflow.written.clear();
            self.workflow.closed.clear();
        }
        self.workflow_window_place();
        if self.workflow.history && !self.workflow.secondary && now - self.workflow.session_at >= SESSION_EVERY {
            self.workflow.session_at = now;
            self.workflow_save_session(false);
        }
        if now - self.workflow.recovery_at >= recovery::INTERVAL_SECS {
            self.workflow.recovery_at = now;
            self.workflow_recovery_step();
        }
        self.workflow_poll(now);
    }

    /// The window's place while it is neither maximized nor full screen.
    fn workflow_window_place(&mut self) {
        let Some(g) = &self.gfx else { return };
        let w = &g.window;
        if w.fullscreen().is_some() || w.is_maximized() || w.is_minimized() == Some(true) {
            return;
        }
        if let Ok(p) = w.outer_position() {
            let s = w.inner_size();
            if s.width >= 64 && s.height >= 64 {
                self.workflow.normal = Some((p.x, p.y, s.width, s.height));
            }
        }
    }

    fn workflow_session(&self) -> Session {
        let (tabs, active) = self.tabs_session();
        let maximized = self.gfx.as_ref().is_some_and(|g| g.window.is_maximized());
        let window = self.workflow.normal.map(|(x, y, width, height)| WindowState { x, y, width, height, maximized });
        Session { window, sidebar: self.ui.sidebar_open(), active, tabs }
    }

    /// Write the session when it changed (`now`: on this thread, at exit).
    fn workflow_save_session(&mut self, now: bool) {
        let Some(dir) = self.workflow.dir.clone() else { return };
        if !self.workflow.history || self.workflow.secondary || self.wf_automated() {
            return;
        }
        // (Before the restore, and the presentation's own view, are not a session.)
        if self.workflow.restore.is_some() || (self.workflow.present.is_some() && !now) {
            return;
        }
        let text = self.workflow_session().format();
        if text == self.workflow.last_session {
            return;
        }
        self.workflow.last_session = text.clone();
        if now {
            if let Err(e) = session::store(&dir, &text) {
                log::warn!("session: could not save it: {e}");
            }
        } else {
            let _ = std::thread::Builder::new().name("pdfrust-session".into()).spawn(move || {
                if let Err(e) = session::store(&dir, &text) {
                    log::warn!("session: could not save it: {e}");
                }
            });
        }
    }

    /// The window closes cleanly: the session is written, this run's
    /// recovery records go.
    pub(super) fn workflow_exit(&mut self) {
        if self.workflow.present.is_some() {
            self.workflow_leave_presentation();
        }
        self.workflow_save_session(true);
        if let (Some(w), Some(dir)) = (&self.workflow.writer, &self.workflow.dir) {
            let _ = w;
            let rec = dir.join("recovery");
            for key in self.workflow.written.keys() {
                recovery::delete_record(&rec, key);
            }
        }
        self.workflow.written.clear();
        self.workflow_mark_started();
    }

    /// A tab was closed (`tabs.rs`): remembered for Ctrl+Shift+T, its
    /// recovery record goes.
    pub(super) fn workflow_tab_closed(&mut self, state: Option<TabState>, path: Option<&Path>) {
        if let (Some(s), false) = (state, self.workflow.handing_off) {
            if self.workflow.history || self.workflow.dir.is_none() {
                self.workflow.closed.push(s);
            }
        }
        if let Some(p) = path {
            // The copies kept to undo a tool's write over this file.
            crate::file_undo::forget(p);
            let key = recovery::key_of(p);
            if self.workflow.written.remove(&key).is_some() {
                if let Some(w) = &self.workflow.writer {
                    w.delete(p);
                }
            }
        }
    }

    // ------------------------------------------------------------ recovery

    /// The shown document's unsaved changes, if they changed, to the
    /// recovery record; a record of changes saved or undone goes.
    fn workflow_recovery_step(&mut self) {
        if !self.workflow.history {
            return;
        }
        let Some(w) = &self.workflow.writer else { return };
        let Some(path) = self.doc.as_ref().map(|d| d.path.clone()) else { return };
        let key = recovery::key_of(&path);
        let dirty = self.edit.dirty();
        if !dirty || self.edit.saving {
            if !self.edit.saving && self.workflow.written.remove(&key).is_some() {
                w.delete(&path);
            }
            return;
        }
        // Changes kept outside the session (a save that could not replace
        // the file) cannot be written as an update.
        if self.edit.carry.is_some() || !crate::recent::kept_in_history(&path) {
            return;
        }
        let (Some(s), Some(doc)) = (self.edit.session.as_ref(), self.edit.doc.clone()) else { return };
        let update = s.update_bytes();
        let fp = recovery::fingerprint(&update);
        if self.workflow.written.get(&key) == Some(&fp) {
            return;
        }
        self.workflow.written.insert(key, fp);
        w.write(&path, doc, update);
    }

    fn workflow_offer_answer(&mut self, i: usize, a: OfferAnswer) {
        let Some(dir) = self.workflow.dir.as_ref().map(|d| d.join("recovery")) else { return };
        let Some(o) = self.workflow.offers.get(i) else { return };
        let meta = o.meta.clone();
        let state = o.state.unwrap_or(FileState::Missing);
        match a {
            OfferAnswer::Discard => {
                recovery::delete_record(&dir, &meta.key);
                self.workflow.offers.remove(i);
            }
            OfferAnswer::Recover | OfferAnswer::SaveCopy => {
                let into_file = matches!(a, OfferAnswer::Recover);
                // The file is written: a tab showing it (the session
                // reopened it) lets go of it first.
                if into_file && !self.tabs_close_file(&meta.path) {
                    return;
                }
                if let Some(o) = self.workflow.offers.get_mut(i) {
                    o.busy = true;
                }
                let (tx, wake) = (self.workflow.tx.clone(), self.wf_wake());
                self.workflow.dialog |= !into_file;
                let _ = std::thread::Builder::new().name("pdfrust-recover".into()).spawn(move || {
                    let target = if into_file {
                        Some(meta.path.clone())
                    } else {
                        let name = meta.path.file_stem().map_or_else(|| "recovered".to_owned(), |s| format!("{} (recovered).pdf", s.to_string_lossy()));
                        let mut d = rfd::FileDialog::new().set_title(crate::recovery::T::SaveCopyTitle.get()).set_file_name(name).add_filter("PDF", &["pdf"]);
                        if let Some(parent) = meta.path.parent().filter(|p| p.is_dir()) {
                            d = d.set_directory(parent);
                        }
                        d.save_file()
                    };
                    let result = match target {
                        None => Err(String::new()),
                        Some(t) => recovery::recovered_bytes(&dir, &meta, state).and_then(|b| {
                            // A tab just closed may hold the file a moment longer.
                            let mut r = recovery::write_document(&t, &b);
                            for _ in 0..15 {
                                if r.is_ok() || !into_file {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(200));
                                r = recovery::write_document(&t, &b);
                            }
                            r.map(|_| t)
                        }),
                    };
                    let _ = tx.send(Done::Recovered { key: meta.key.clone(), result });
                    wake();
                });
            }
        }
        self.ui_changed();
    }

    // ------------------------------------------------------------ polling

    fn workflow_poll(&mut self, now: f64) {
        while let Ok(d) = self.workflow.rx.try_recv() {
            match d {
                Done::Scanned(found) => {
                    self.workflow.offers = found.into_iter().map(|(meta, s)| Offer { meta, state: Some(s), busy: false }).collect();
                }
                Done::Folder(dir, text, opts, recursive) => {
                    self.workflow.dialog = false;
                    if let Some(dir) = dir {
                        self.workflow_search_folder(dir, &text, opts, recursive);
                    }
                }
                Done::Png(path) => {
                    self.workflow.dialog = false;
                    if let (Some(p), Some(s)) = (path, &self.workflow.snap) {
                        if let Some((w, h, rgba)) = &s.image {
                            let r = crate::previews::encode(*w as u32, *h as u32, rgba).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&p, b).map_err(|e| e.to_string()));
                            let msg = match r {
                                Ok(()) => crate::viewtools::T::Saved.fill(&[&p.display()]),
                                Err(e) => crate::viewtools::T::SaveFailed.fill(&[&e]),
                            };
                            self.workflow.note(msg, now);
                        }
                    }
                }
                Done::Recovered { key, result } => {
                    self.workflow.dialog = false;
                    let i = self.workflow.offers.iter().position(|o| o.meta.key == key);
                    match result {
                        Ok(path) => {
                            if let (Some(i), Some(d)) = (i, &self.workflow.dir) {
                                recovery::delete_record(&d.join("recovery"), &key);
                                self.workflow.offers.remove(i);
                            }
                            self.open_documents(vec![path], None);
                        }
                        Err(e) => {
                            if let Some(o) = i.and_then(|i| self.workflow.offers.get_mut(i)) {
                                o.busy = false;
                            }
                            if !e.is_empty() {
                                self.workflow.note(crate::recovery::T::Failed.fill(&[&e]), now);
                            }
                        }
                    }
                }
            }
            self.ui_changed();
        }
        // The other window opened the moved tab: it closes here.
        if let Some(h) = &mut self.workflow.handoff {
            let opened = h.file.is_file();
            let gone = matches!(h.child.try_wait(), Ok(Some(_)));
            if opened || gone || now >= h.deadline {
                let h = self.workflow.handoff.take().expect("a hand-off");
                let _ = std::fs::remove_file(&h.file);
                if opened {
                    if let Some(i) = self.tabs_index_of(h.tab) {
                        self.workflow.handing_off = true;
                        self.tabs_close(i);
                        self.workflow.handing_off = false;
                    }
                } else {
                    self.workflow.note(crate::workflow::T::NewWindowFailed.get().to_owned(), now);
                }
                self.ui_changed();
            }
        }
        // Rendered pages for the loupe and snapshots.
        if let Some(r) = self.workflow.renderer.as_mut().and_then(|r| r.poll()) {
            self.workflow_rendered(r, now);
        }
        if let Some(m) = &mut self.workflow.results.running {
            if m.poll() {
                self.ui_changed();
            }
        }
        // The bookmarks were being read for a search.
        if self.workflow.bookmarks_wait.is_some() && matches!(self.nav.outline, crate::nav::OutlineState::Ready { .. }) {
            if let Some((text, opts)) = self.workflow.bookmarks_wait.take() {
                self.workflow_scope_search(Scope::Bookmarks, &text, opts);
            }
        }
        // A result in another tab or file: once it is shown.
        if let Some(j) = &self.workflow.jump {
            let here = self.doc.as_ref().is_some_and(|d| session::same_file(&d.path, &j.path));
            if here && self.has_doc() && self.pending_view.is_none() {
                let j = self.workflow.jump.take().expect("a jump");
                self.vp.go_to_page(j.page);
                if let Some(r) = j.rect {
                    self.reveal_hit(&crate::search::Hit { page: j.page as u32, rects: vec![r], snippet: None });
                }
                self.ui_changed();
            } else if !here && !matches!(self.status, DocStatus::Loading { .. }) && !self.tabs_is_open(&j.path) {
                self.workflow.jump = None;
            }
        }
        // The loupe follows the pointer.
        self.workflow_loupe_request();
    }

    // ------------------------------------------------------------ actions

    pub(super) fn workflow_action(&mut self, a: Action) {
        let now = self.wf_now();
        match a {
            Action::Present => {
                if self.workflow.present.is_some() {
                    self.workflow_leave_presentation();
                } else {
                    self.workflow_enter_presentation();
                }
            }
            Action::Marquee => self.workflow_arm(DragKind::Marquee),
            Action::Snapshot => self.workflow_arm(DragKind::Snapshot),
            Action::Loupe => {
                self.workflow.loupe = match self.workflow.loupe.take() {
                    Some(_) => None,
                    None if self.has_doc() => {
                        self.workflow.note(crate::viewtools::T::LoupeHint.fill(&[&3]), now);
                        Some(Loupe { mag: 3.0, tex: None, job: None, at: None })
                    }
                    None => None,
                };
                self.ui_changed();
            }
            Action::NewWindow => self.workflow_new_window(),
            Action::ReopenClosed => self.workflow_reopen_closed(),
            Action::ScopeSearch { scope, text, opts } => self.workflow_scope_search(scope, &text, opts),
            Action::SearchFolder { text, opts, recursive } => {
                if self.workflow.dialog {
                    return;
                }
                self.workflow.dialog = true;
                let (tx, wake) = (self.workflow.tx.clone(), self.wf_wake());
                let start = self.doc.as_ref().and_then(|d| d.path.parent().map(Path::to_path_buf));
                let _ = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
                    let mut d = rfd::FileDialog::new().set_title(crate::search_scope::T::FolderTitle.get());
                    if let Some(s) = start {
                        d = d.set_directory(s);
                    }
                    let _ = tx.send(Done::Folder(d.pick_folder(), text, opts, recursive));
                    wake();
                });
            }
        }
        self.ui_changed();
    }

    fn workflow_reopen_closed(&mut self) {
        if self.workflow.closed.is_empty() {
            return;
        }
        let mut closed = std::mem::take(&mut self.workflow.closed);
        let t = closed.pop(|p| !p.is_file() || self.tabs_is_open(p));
        self.workflow.closed = closed;
        if let Some(t) = t {
            self.tabs_restore(vec![t], 0);
        }
    }

    fn workflow_new_window(&mut self) {
        if !self.has_doc() {
            return;
        }
        if self.edit.dirty() || self.edit.saving {
            use crate::workflow::T;
            self.edit.message = Some((T::SaveFirstTitle.get().into(), T::SaveFirstBody.get().into()));
            return;
        }
        if self.workflow.handoff.is_some() {
            return;
        }
        let Some(state) = self.tabs_shown_state() else { return };
        let Ok(exe) = std::env::current_exe() else { return };
        self.workflow.handoffs += 1;
        let dir = self.workflow.dir.clone().unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("handoff-{}-{}.ok", std::process::id(), self.workflow.handoffs));
        let _ = std::fs::remove_file(&file);
        let mut cmd = std::process::Command::new(exe);
        cmd.args(crate::workflow::new_window_args(&state)).env("PDFRUST_READY_FILE", &file);
        if !Self::wf_history_on() {
            cmd.arg("--no-history");
        }
        match cmd.spawn() {
            Ok(child) => {
                let tab = self.tabs_shown_id();
                self.workflow.handoff = Some(Handoff { file, tab, deadline: self.wf_now() + HANDOFF_SECS, child });
            }
            Err(e) => {
                log::warn!("new window: {e}");
                let now = self.wf_now();
                self.workflow.note(crate::workflow::T::NewWindowFailed.get().to_owned(), now);
            }
        }
    }

    // ------------------------------------------------------------ presentation

    fn workflow_enter_presentation(&mut self) {
        if !self.has_doc() || self.pending_view.is_some() || self.modal_open() {
            return;
        }
        let was_fullscreen = self.gfx.as_ref().is_some_and(|g| g.window.fullscreen().is_some());
        let now = self.wf_now();
        self.workflow.present = Some(Presenting {
            was_fullscreen,
            memo: self.vp.memo(),
            page_mode: self.page_mode,
            paged: self.vp.paged(),
            black: false,
            typed: Typed::default(),
            last_move: now,
        });
        self.workflow.drag = None;
        self.workflow.loupe = None;
        if let Some(g) = &self.gfx {
            if !was_fullscreen {
                g.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        if self.page_mode != PageMode::Single {
            self.change_view(self.rotation, PageMode::Single);
        }
        if !self.vp.paged() {
            self.views_set_paged(true);
        }
        self.vp.fit_page(now);
        crate::present::set_chrome_hidden(true);
        self.workflow.chrome_hidden = true;
        self.workflow.note(crate::present::T::PresentHint.get().to_owned(), now - NOTICE_SECS + 4.0);
        log::info!("presentation: on");
        self.ui_changed();
    }

    fn workflow_leave_presentation(&mut self) {
        let Some(p) = self.workflow.present.take() else { return };
        if let Some(g) = &self.gfx {
            if !p.was_fullscreen {
                g.window.set_fullscreen(None);
            }
        }
        if self.page_mode != p.page_mode {
            self.change_view(self.rotation, p.page_mode);
        }
        if self.vp.paged() != p.paged {
            self.views_set_paged(p.paged);
        }
        self.vp.restore(&p.memo);
        log::info!("presentation: off");
        self.ui_changed();
    }

    fn workflow_present_step(&mut self, s: Step) {
        let now = self.wf_now();
        let n = self.vp.page_count();
        let Some(p) = &mut self.workflow.present else { return };
        // Any key shows the screen again after B.
        if p.black && s != Step::Black && s != Step::Leave {
            p.black = false;
            self.ui_changed();
            return;
        }
        match s {
            Step::Leave => return self.workflow_leave_presentation(),
            Step::Black => p.black = !p.black,
            Step::Digit(d) => p.typed.push(d),
            Step::Back => {
                if !p.typed.pop() {
                    self.vp.prev_page();
                }
            }
            Step::Enter => match p.typed.take(n) {
                Some(page) => self.vp.go_to_page(page),
                None => self.vp.next_page(),
            },
            Step::Next => self.vp.next_page(),
            Step::Prev => self.vp.prev_page(),
            Step::First => self.vp.go_to_page(0),
            Step::Last => self.vp.go_to_page(n.saturating_sub(1)),
        }
        let _ = now;
        self.ui_changed();
    }

    // ------------------------------------------------------------ input

    /// Keys of the workflow features (before every other key). Returns
    /// whether the key was taken.
    pub(super) fn workflow_key(&mut self, ev: &KeyEvent, egui_consumed: bool) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let mods = super::input::Mods::from_state(self.modifiers);
        let code = match ev.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        let letter = |l: char| super::input::is_letter(&ev.logical_key, code, l);
        // A dialog (a password, a link prompt) has the keyboard.
        if self.workflow.present.is_some() && !self.modal_open() {
            if mods.ctrl && !mods.shift && letter('l') && !ev.repeat {
                self.workflow_leave_presentation();
                return true;
            }
            let named = match &ev.logical_key {
                Key::Named(n) => Some(format!("{n:?}")),
                _ => None,
            };
            let ch = match &ev.logical_key {
                Key::Character(s) => s.as_str(),
                _ => "",
            };
            if mods.ctrl || mods.alt {
                return false;
            }
            if let Some(s) = crate::present::key_step(named.as_deref(), ch) {
                if !(ev.repeat && matches!(s, Step::Leave | Step::Black | Step::Digit(_))) {
                    self.workflow_present_step(s);
                }
                return true;
            }
            return false;
        }
        let modal = self.modal_open();
        if modal {
            return false;
        }
        if mods.ctrl && !mods.alt && !ev.repeat {
            if !mods.shift && letter('l') && self.has_doc() {
                self.workflow_enter_presentation();
                return true;
            }
            if mods.shift && letter('t') {
                self.workflow_reopen_closed();
                return true;
            }
            return false;
        }
        if matches!(ev.logical_key, Key::Named(winit::keyboard::NamedKey::Escape)) && !ev.repeat {
            if self.workflow.drag.take().is_some() {
                self.workflow.notice = None;
                self.ui_changed();
                return true;
            }
            if self.workflow.loupe.take().is_some() {
                self.workflow.notice = None;
                self.ui_changed();
                return true;
            }
            return false;
        }
        // Single letters, only while the document has the keyboard and no
        // field, note or annotation is being worked on.
        let busy = egui_consumed || self.edit.typing() || self.edit.field.is_some() || self.edit.selected.is_some() || self.edit.tool != crate::edit::Tool::None;
        if mods.alt || mods.shift || ev.repeat || busy || !self.has_doc() {
            return false;
        }
        if letter('z') {
            self.workflow_arm(DragKind::Marquee);
            return true;
        }
        if letter('m') {
            self.workflow_action(Action::Loupe);
            return true;
        }
        if letter('s') {
            self.workflow_arm(DragKind::Snapshot);
            return true;
        }
        false
    }

    fn workflow_arm(&mut self, kind: DragKind) {
        if !self.has_doc() {
            return;
        }
        let now = self.wf_now();
        if kind == DragKind::Snapshot && self.edit.info.security.copy_denied() {
            use crate::edit::text::T;
            self.edit.message = Some((T::CopyDeniedTitle.get().into(), T::CopyDeniedBody.get().into()));
            self.ui_changed();
            return;
        }
        let hint = match kind {
            DragKind::Marquee => crate::viewtools::T::MarqueeHint.get(),
            DragKind::Snapshot => crate::viewtools::T::SnapshotHint.get(),
        };
        self.workflow.note(hint.to_owned(), now);
        self.workflow.drag = Some(Drag { kind, start: None, cur: Point::ZERO });
        self.ui_changed();
    }

    /// Mouse buttons (before every other use). Returns whether it was taken.
    pub(super) fn workflow_mouse(&mut self, button: MouseButton, state: ElementState) -> bool {
        if self.workflow.present.is_some() {
            if self.modal_open() {
                return false;
            }
            let link = self.nav.hover.is_some() || self.nav.press.is_some();
            match (button, state) {
                // A link keeps working.
                (MouseButton::Left, _) if link => return false,
                (MouseButton::Left, ElementState::Pressed) => {
                    if self.cursor_in_viewport().is_some() {
                        self.workflow_present_step(Step::Next);
                    }
                }
                (MouseButton::Right, ElementState::Pressed) => self.workflow_present_step(Step::Prev),
                _ => {}
            }
            return true;
        }
        let Some(d) = &mut self.workflow.drag else { return false };
        if button != MouseButton::Left {
            return false;
        }
        match state {
            ElementState::Pressed => {
                let Some(c) = self.cursor.filter(|&c| self.point_in_viewport(c)) else { return false };
                let Some(d) = &mut self.workflow.drag else { return false };
                d.start = Some(c);
                d.cur = c;
                self.request_redraw();
                true
            }
            ElementState::Released => {
                let Some(start) = d.start else { return false };
                let (kind, end) = (d.kind, d.cur);
                self.workflow.drag = None;
                self.workflow.notice = None;
                self.workflow_drag_done(kind, start, end);
                self.ui_changed();
                true
            }
        }
    }

    /// The pointer moved. Returns whether it was taken (a drag of a tool).
    pub(super) fn workflow_cursor(&mut self, p: Point) -> bool {
        let now = self.wf_now();
        if let Some(pr) = &mut self.workflow.present {
            let was_hidden = crate::present::pointer_hidden(pr.last_move, now);
            pr.last_move = now;
            if was_hidden {
                self.ui_changed();
            }
            return false;
        }
        if let Some(d) = &mut self.workflow.drag {
            if d.start.is_some() {
                d.cur = p;
                self.request_redraw();
                return true;
            }
        }
        if self.workflow.loupe.is_some() {
            self.ui_changed();
        }
        false
    }

    /// The wheel changes the loupe's magnification while it is on.
    pub(super) fn workflow_wheel(&mut self, delta: &MouseScrollDelta) -> bool {
        let Some(l) = &mut self.workflow.loupe else { return false };
        let y = match delta {
            MouseScrollDelta::LineDelta(_, y) => *y as f64,
            MouseScrollDelta::PixelDelta(p) => p.y / 50.0,
        };
        if y == 0.0 {
            return true;
        }
        l.mag = (l.mag + y.signum()).clamp(viewtools::LOUPE_MIN, viewtools::LOUPE_MAX);
        let mag = l.mag;
        let now = self.wf_now();
        self.workflow.note(crate::viewtools::T::LoupeHint.fill(&[&mag]), now);
        self.ui_changed();
        true
    }

    /// A tool's rectangle (window pixels) was dragged.
    fn workflow_drag_done(&mut self, kind: DragKind, a: Point, b: Point) {
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let Some(r) = viewtools::drag_rect(a, b, self.vp.logical(6.0)) else { return };
        let d0 = self.vp.screen_to_doc(Point::new(r.x0 - ox, r.y0 - oy));
        let d1 = self.vp.screen_to_doc(Point::new(r.x1 - ox, r.y1 - oy));
        let doc_rect = Rect::from_points(d0, d1);
        let now = self.wf_now();
        match kind {
            DragKind::Marquee => self.vp.zoom_to_rect(doc_rect, now),
            DragKind::Snapshot => {
                let Some(layout) = self.vp.layout().cloned() else { return };
                let Some((page, _)) = layout.doc_to_page(doc_rect.center()) else { return };
                let pr = layout.page_rect(page);
                let clipped = doc_rect.intersect(pr);
                if clipped.width() <= 0.0 || clipped.height() <= 0.0 {
                    return;
                }
                let Some(doc) = self.edit.doc.clone() else { return };
                self.workflow.snap = Some(Snap {
                    doc,
                    page,
                    rect: clipped - pr.origin().to_vec2(),
                    rotation: self.rotation.degrees(),
                    view_zoom: self.vp.zoom(),
                    dpi: None,
                    job: None,
                    image: None,
                    status: String::new(),
                });
                self.workflow_snap_render();
            }
        }
    }

    fn workflow_renderer(&mut self) -> Option<&mut viewtools::Renderer> {
        if self.workflow.renderer.is_none() {
            self.workflow.renderer = viewtools::Renderer::start(self.wf_wake());
        }
        self.workflow.renderer.as_mut()
    }

    fn workflow_snap_render(&mut self) {
        let Some(s) = &self.workflow.snap else { return };
        let scale = s.dpi.map_or(s.view_zoom, |d| d as f64 / 72.0);
        let (doc, page, rot) = (s.doc.clone(), s.page, s.rotation);
        let id = self.workflow_renderer().map(|r| r.request(doc, page, rot, scale));
        if let Some(s) = &mut self.workflow.snap {
            s.job = id;
        }
    }

    fn workflow_rendered(&mut self, r: viewtools::Rendered, now: f64) {
        // A snapshot's page.
        if let Some(s) = &mut self.workflow.snap {
            if s.job == Some(r.id) {
                s.job = None;
                let px = Rect::new(s.rect.x0 * r.scale, s.rect.y0 * r.scale, s.rect.x1 * r.scale, s.rect.y1 * r.scale);
                if let Some((w, h, rgba)) = viewtools::crop(r.width, r.height, &r.rgba, px) {
                    let wanted = s.dpi.map_or(s.view_zoom, |d| d as f64 / 72.0);
                    s.status = match viewtools::copy_image(w, h, &rgba) {
                        Ok(()) => crate::viewtools::T::Copied.fill(&[&w, &h]),
                        Err(e) => crate::viewtools::T::CopyFailed.fill(&[&e]),
                    };
                    if r.scale < wanted * 0.99 {
                        s.status.push('\n');
                        s.status.push_str(&crate::viewtools::T::TooLarge.fill(&[&((r.scale * 72.0).round() as u32)]));
                    }
                    s.image = Some((w, h, Arc::new(rgba)));
                }
                self.ui_changed();
                return;
            }
        }
        // The loupe's page.
        if let Some(l) = &mut self.workflow.loupe {
            if let Some((id, page, wanted, rotation, doc)) = l.job {
                if id == r.id {
                    l.job = None;
                    let image = egui::ColorImage::from_rgba_premultiplied([r.width, r.height], &r.rgba);
                    let tex = self.egui_ctx.load_texture("pdfrust-loupe", image, egui::TextureOptions::LINEAR);
                    l.tex = Some(LoupeTex { page, wanted, scale: r.scale, rotation, doc, tex, size: (r.width, r.height) });
                    self.ui_changed();
                }
            }
        }
        let _ = now;
    }

    /// The loupe wants the page under the pointer at its magnification.
    fn workflow_loupe_request(&mut self) {
        let Some(l) = &self.workflow.loupe else { return };
        let at = self.cursor.filter(|&c| self.point_in_viewport(c)).and_then(|c| {
            let layout = self.vp.layout()?;
            let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
            layout.doc_to_page(self.vp.screen_to_doc(Point::new(c.x - ox, c.y - oy)))
        });
        let mag = l.mag;
        let Some(doc) = self.edit.doc.clone() else { return };
        let doc_id = Arc::as_ptr(&doc) as *const u8 as usize;
        let rotation = self.rotation.degrees();
        let zoom = self.vp.zoom();
        if let Some(l) = &mut self.workflow.loupe {
            l.at = at;
        }
        let Some((page, _)) = at else { return };
        let size = self.vp.layout().map(|l| l.page_rect(page).size()).unwrap_or_default();
        let wanted = (zoom * mag).min(LOUPE_MAX_SIDE / size.width.max(size.height).max(1.0));
        let l = self.workflow.loupe.as_ref().expect("the loupe");
        let have = l.tex.as_ref().is_some_and(|t| t.page == page && t.rotation == rotation && t.doc == doc_id && (t.wanted - wanted).abs() <= wanted * 0.05);
        let asked = l.job.is_some_and(|(_, p, w, r, d)| p == page && r == rotation && d == doc_id && (w - wanted).abs() <= wanted * 0.05);
        if have || asked {
            return;
        }
        if let Some(id) = self.workflow_renderer().map(|r| r.request(doc, page, rotation, wanted)) {
            if let Some(l) = &mut self.workflow.loupe {
                l.job = Some((id, page, wanted, rotation, doc_id));
            }
        }
    }

    /// What the egui run shows (computed before it).
    pub(super) fn workflow_overlay(&self, ppp: f32) -> Overlay {
        let now = self.wf_now();
        let mut o = Overlay { loupe: None, hide_cursor: false, repaint_in: None, hint: None };
        if let Some(p) = &self.workflow.present {
            let left = crate::present::HIDE_POINTER_AFTER - (now - p.last_move);
            if left <= 0.0 {
                o.hide_cursor = true;
            } else {
                o.repaint_in = Some(left);
            }
            if !p.typed.text().is_empty() {
                o.hint = Some(crate::present::T::GoTo.fill(&[&p.typed.text()]));
            }
        }
        if let (Some(l), Some(c)) = (&self.workflow.loupe, self.cursor) {
            if let (Some(t), Some((page, at))) = (&l.tex, l.at) {
                if t.page == page {
                    let side_px = LOUPE_SIDE as f64 * ppp as f64;
                    if let Some(uv) = viewtools::loupe_uv(at, side_px, l.mag, self.vp.zoom(), t.scale, t.size.0, t.size.1) {
                        let centre = egui::pos2(c.x as f32 / ppp, c.y as f32 / ppp);
                        let rect = egui::Rect::from_center_size(centre, egui::Vec2::splat(LOUPE_SIDE));
                        let uv = egui::Rect::from_min_max(egui::pos2(uv.x0 as f32, uv.y0 as f32), egui::pos2(uv.x1 as f32, uv.y1 as f32));
                        o.loupe = Some((rect, t.tex.id(), uv));
                    }
                }
            }
        }
        o
    }

    /// The tool rectangle being dragged.
    pub(super) fn workflow_quads(&self, out: &mut Vec<Quad>) {
        let Some(d) = &self.workflow.drag else { return };
        let Some(s) = d.start else { return };
        let r = Rect::from_points(s, d.cur);
        let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
        let fill = [0.06, 0.18, 0.40, 0.18];
        let edge = [0.15, 0.45, 0.95, 0.95];
        let t = self.vp.logical(1.0) as f32;
        out.push(Quad { rect: [x0, y0, x1, y1], color: fill, radius: 0.0 });
        out.push(Quad { rect: [x0, y0, x1, y0 + t], color: edge, radius: 0.0 });
        out.push(Quad { rect: [x0, y1 - t, x1, y1], color: edge, radius: 0.0 });
        out.push(Quad { rect: [x0, y0, x0 + t, y1], color: edge, radius: 0.0 });
        out.push(Quad { rect: [x1 - t, y0, x1, y1], color: edge, radius: 0.0 });
    }

    /// After the egui run: what its windows asked for.
    pub(super) fn workflow_after_ui(&mut self) {
        let events = std::mem::take(&mut self.workflow.events);
        let now = self.wf_now();
        for e in events {
            match e {
                Ev::Result(g, i) => self.workflow_open_result(g, i),
                Ev::Offer(i, a) => self.workflow_offer_answer(i, a),
                Ev::OfferLater => self.workflow.offers.clear(),
                Ev::SnapDpi(d) => {
                    if let Some(s) = &mut self.workflow.snap {
                        s.dpi = d;
                        s.image = None;
                    }
                    self.workflow_snap_render();
                }
                Ev::SnapSave => {
                    if !self.workflow.dialog {
                        self.workflow.dialog = true;
                        let (tx, wake) = (self.workflow.tx.clone(), self.wf_wake());
                        let name = self.doc.as_ref().and_then(|d| d.path.file_stem()).map_or_else(|| "snapshot.png".to_owned(), |s| format!("{} snapshot.png", s.to_string_lossy()));
                        let _ = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
                            let p = rfd::FileDialog::new()
                                .set_title(crate::viewtools::T::SaveTitle.get())
                                .set_file_name(name)
                                .add_filter(crate::viewtools::T::PngImages.get(), &["png"])
                                .save_file();
                            let _ = tx.send(Done::Png(p));
                            wake();
                        });
                    }
                }
                Ev::SnapClose => self.workflow.snap = None,
            }
            self.ui_changed();
        }
        let _ = now;
    }

    // ------------------------------------------------------------ search scopes

    fn workflow_scope_search(&mut self, scope: Scope, text: &str, opts: pdfrust_scene::SearchOptions) {
        let r = &mut self.workflow.results;
        r.running = None;
        r.groups.clear();
        r.note = None;
        let query = match pdfrust_scene::Query::new(text, opts) {
            Ok(q) => q,
            Err(pdfrust_scene::QueryError::Empty) => {
                r.open = false;
                self.ui_changed();
                return;
            }
            Err(pdfrust_scene::QueryError::Regex(e)) => {
                r.open = true;
                r.title = scope.label().to_owned();
                r.note = Some(crate::l10n::common::T::SearchBadRegex.fill(&[&e]));
                self.ui_changed();
                return;
            }
        };
        r.open = true;
        r.title = scope.label().to_owned();
        let label = self.doc.as_ref().map_or_else(String::new, |d| super::file_name(&d.path));
        let (tab, path) = (Some(self.tabs_shown_id()), self.doc.as_ref().map(|d| d.path.clone()));
        let items: Vec<Item> = match scope {
            Scope::Document => Vec::new(),
            Scope::Tabs => {
                let targets = self.tabs_search_targets();
                self.workflow.results.running = MultiSearch::start(search_scope::Job::Targets(targets), query, self.wf_wake());
                self.ui_changed();
                return;
            }
            Scope::Comments => self.edit.comments_view().map(|c| search_scope::match_comments(&query, &c.list)).unwrap_or_default(),
            Scope::Bookmarks => match &self.nav.outline {
                crate::nav::OutlineState::Ready { rows, .. } => search_scope::match_bookmarks(&query, rows.iter().map(|r| (r.title.as_str(), r.page))),
                _ => {
                    self.nav_action(crate::nav::NavAction::LoadOutline);
                    self.workflow.bookmarks_wait = Some((text.to_owned(), opts));
                    self.workflow.results.note = Some(crate::search_scope::T::ReadingOutline.get().to_owned());
                    self.ui_changed();
                    return;
                }
            },
            Scope::Fields => self.edit.session().map(|s| search_scope::match_fields(&query, &s.forms().fields)).unwrap_or_default(),
        };
        if !items.is_empty() {
            self.workflow.results.groups = vec![Group { label, tab, path, items }];
        }
        self.ui_changed();
    }

    fn workflow_search_folder(&mut self, dir: PathBuf, text: &str, opts: pdfrust_scene::SearchOptions, recursive: bool) {
        let wake = self.wf_wake();
        let r = &mut self.workflow.results;
        r.groups.clear();
        r.note = None;
        r.open = true;
        r.title = dir.display().to_string();
        match pdfrust_scene::Query::new(text, opts) {
            Ok(q) => r.running = MultiSearch::start(search_scope::Job::Folder { dir, recursive }, q, wake),
            Err(pdfrust_scene::QueryError::Empty) => {
                r.running = None;
                r.note = Some(crate::l10n::common::T::SearchHint.get().to_owned());
            }
            Err(pdfrust_scene::QueryError::Regex(e)) => {
                r.running = None;
                r.note = Some(crate::l10n::common::T::SearchBadRegex.fill(&[&e]));
            }
        }
        self.ui_changed();
    }

    fn workflow_open_result(&mut self, g: usize, i: usize) {
        let r = &self.workflow.results;
        let groups = r.running.as_ref().map_or(&r.groups, |m| &m.groups);
        let Some(group) = groups.get(g) else { return };
        let Some(item) = group.items.get(i).cloned() else { return };
        let (tab, path) = (group.tab, group.path.clone());
        match item.kind {
            Kind::Comment(id) => self.edit_action(crate::edit::EditAction::Comment(crate::comments_panel::CommentCmd::Jump { page: item.page, id })),
            Kind::Bookmark(row) => self.nav_action(crate::nav::NavAction::Activate(row)),
            Kind::Field => self.vp.go_to_page(item.page),
            Kind::Text(rect) => {
                let Some(path) = path else { return };
                // In its tab (shown first), else opened in a new one.
                if let Some(id) = tab.filter(|&id| self.tabs_index_of(id).is_some()) {
                    if id != self.tabs_shown_id() && !self.tabs_show_id(id) {
                        return;
                    }
                } else {
                    self.open_documents(vec![path.clone()], None);
                }
                // (Taken on the next frame, once the document is shown.)
                self.workflow.jump = Some(Jump { path, page: item.page, rect });
            }
        }
        self.ui_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_put_back_only_where_it_can_be_grabbed() {
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 2560, 1440)];
        assert!(on_a_monitor((100, 100, 800, 600), &monitors));
        assert!(on_a_monitor((2000, 50, 800, 600), &monitors), "the second monitor");
        assert!(!on_a_monitor((5000, 100, 800, 600), &monitors), "a monitor that is gone");
        assert!(!on_a_monitor((100, -500, 800, 600), &monitors), "its title bar above the screen");
        assert!(!on_a_monitor((100, 100, 800, 600), &[]));
    }
}
