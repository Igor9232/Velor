//! Window, frame loop and input handling.
//!
//! The UI thread only does input, viewport maths, `Engine::prepare/render`
//! and egui. Opening files and the file dialog run on their own threads and
//! report back through the event loop proxy.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::{Point, Vec2};
use pdfrust_core::{wgpu, DocLayout, EngineConfig, PageSource, RotatedSource, Rotation};
use pdfrust_render::{Engine, FrameStats, Gpu};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::args::{Args, InitialZoom};
use crate::capture::Offscreen;
use crate::loader::{self, LoadResult};
use crate::overlay::{self, Quad, QuadPainter};
use crate::previews::{self, PreviewCache};
use crate::recent::{self, Recent};
use crate::search::{Hit, Search};
use crate::startup;
use crate::stats::{summarize, Ring, Summary};
use crate::textsel::TextSel;
use crate::thumbs::Thumbs;
use crate::ui::{self, DocInfo, DocStatus, HudInfo, PageMode, ThumbLayout, UiAction, UiInput, UiOutput};
use crate::uicache::{pointer_event_needs_egui, RunReason, UiCache, UiKey};
use crate::viewport::{Viewport, NOTCH_LOGICAL_PX};

mod navigation;
/// Pure input decisions (shortcut modifiers, gestures, autoscroll, the
/// horizontal scrollbar), unit tested.
mod input;
/// Several documents in tabs (`app/tabs.rs`).
mod tabs;
/// Applying the settings (theme, recent list, preview cache, default view).
mod prefs;
/// Annotating, filling in forms and saving (input, display, files).
#[path = "edit_app.rs"]
mod edit_app;
/// Recovering from a lost GPU device (`app/device.rs`).
mod device;
/// Attachments, open behaviour, typed link actions, document information
/// (`app/extras.rs`, `docextras.rs`).
mod extras;
/// Layers, reading mode, NoZoom scale, Fit visible, page by page
/// (`app/views.rs`).
mod views;
/// Text recognition (OCR): documents, view, search and selection, saving
/// (`app/ocr.rs`, `ocr_ui.rs`).
mod ocr;
/// Screen readers (AccessKit), keyboard navigation between the parts of
/// the window, High Contrast, the interface size (`a11y_app.rs`).
#[path = "a11y_app.rs"]
mod a11y_app;
/// Session restore, crash recovery, presentation, view tools, search
/// scopes, a tab in a new window (`app/workflow.rs`).
mod workflow;
/// File → Compare documents… and the compare view (`compare_ui.rs`,
/// `compare_worker.rs`).
#[path = "compare_ui.rs"]
pub(crate) mod compare_ui;
/// View → Reflow, the reading view (`reflow_ui.rs`, `reflow.rs`).
#[path = "reflow_ui.rs"]
pub(crate) mod reflow_ui;

#[cfg(test)]
pub fn device_check_texts() {
    device::check_texts();
}

pub enum AppEvent {
    /// Background work (tiles) finished; redraw.
    Wake,
    /// A document finished opening (or failed).
    Loaded(Box<LoadResult>),
    /// The file dialog closed.
    Dialog(Option<PathBuf>),
    /// A page tool moved on (file chosen, progress, finished), or an update
    /// check or download finished (`updater_ui.rs`): egui runs again.
    PageTools,
    /// Saving (see `edit_app.rs`).
    Edit(Box<edit_app::EditEvent>),
    /// Documents to open in tabs: from another instance (`instance.rs`),
    /// the file dialog.
    Open(Box<crate::instance::OpenRequest>),
    /// A screen reader asked for the tree, an action, or left (`a11y_app.rs`).
    #[cfg(feature = "a11y")]
    AccessKit(egui_winit::accesskit_winit::Event),
}

#[cfg(feature = "a11y")]
impl From<egui_winit::accesskit_winit::Event> for AppEvent {
    fn from(e: egui_winit::accesskit_winit::Event) -> Self {
        AppEvent::AccessKit(e)
    }
}

/// Everything that exists only once the window is up.
struct Gfx {
    window: Arc<Window>,
    gpu: Gpu,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Whether `config` has been applied to `surface` and is valid.
    surface_ready: bool,
    engine: Engine,
    egui_renderer: egui_wgpu::Renderer,
    egui_state: egui_winit::State,
    offscreen: Option<Offscreen>,
    adapter_name: String,
    /// `config.present_mode` as shown in the HUD.
    present_mode_name: String,
    /// Draws the scrollbar without egui; `None` without immediates or with
    /// `--egui-every-frame` (egui paints it then).
    quads: Option<QuadPainter>,
    refresh_ms: f64,
}

/// Output of the last egui run, re-drawn on frames that skip egui.
struct EguiFrame {
    prims: Vec<egui::ClippedPrimitive>,
    ppp: f32,
    out: UiOutput,
    /// `prims` are in the renderer's vertex/index buffers.
    uploaded: bool,
}

/// What egui cost in one frame, ms.
#[derive(Debug, Clone, Copy, Default)]
struct EguiTiming {
    ran: Option<RunReason>,
    /// `take_egui_input` + `run_ui` + platform output.
    ui_ms: f64,
    tess_ms: f64,
    /// `Renderer::update_buffers`, when it was called.
    upload_ms: Option<f64>,
    /// `Renderer::render` (encoding only).
    render_ms: f64,
}

struct Pan {
    last: Point,
    /// (time, window-pixel delta) of recent moves for the release fling.
    samples: VecDeque<(f64, Vec2)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ShotPhase {
    WaitingForDocument,
    Settling,
}

struct Screenshot {
    out: PathBuf,
    size: (u32, u32),
    deadline: Instant,
    phase: ShotPhase,
    frames_in_phase: u32,
    ready_frames: u32,
}

struct Bench {
    seconds: f64,
    /// Physical pixels per second.
    speed_px: f64,
    /// When the document was shown; the timed scroll starts only once the
    /// initial view is ready (or `--max-wait-ms` has passed).
    wait_started: Option<f64>,
    /// How long the wait for the initial view took, s, and whether it gave up.
    waited: Option<(f64, bool)>,
    warmup_until: Option<f64>,
    started: Option<f64>,
    intervals: Vec<f64>,
    cpu: Vec<f64>,
    /// Time spent in `get_current_texture` and in `Queue::present` (where a
    /// vsync'd swapchain blocks), ms.
    acquire: Vec<f64>,
    present: Vec<f64>,
    last_stats: FrameStats,
    max_missing: u32,
    max_draft: u32,
    max_stale: u32,
    /// egui cost per frame during the timed run, ms (run_ui and tessellate
    /// on frames egui ran, update_buffers on frames it uploaded).
    egui_runs: usize,
    egui_ui: Vec<f64>,
    egui_tess: Vec<f64>,
    egui_upload: Vec<f64>,
    egui_render: Vec<f64>,
    /// `--bench-zoom`: zoom instead of scrolling.
    zoom: Option<ZoomBench>,
}

/// `--bench-zoom`: the first 40 % of the run is wheel notches (animated,
/// 1.2x each, six in and six out, one every 0.6 s), the next 40 % a
/// continuous zoom without animation (what a pinch sends), in and out, the
/// rest quarter turns of the view, one every 0.5 s.
#[derive(Default)]
struct ZoomBench {
    next_notch: f64,
    notches: u32,
    /// Was the view zooming in the previous frame, and since when it is not.
    was_zooming: bool,
    settled_at: Option<f64>,
    /// `FrameStats::zoom_stretch` of every zooming frame, by phase.
    stretch_notch: Vec<f64>,
    stretch_pinch: Vec<f64>,
    /// (seconds into the run, zoom, stretch) of every zooming frame.
    timeline: Vec<(f64, f64, f64)>,
    /// Time from the end of a zoom to a view with no missing tile, ms.
    sharp_lag: Vec<f64>,
    next_turn: f64,
    /// A quarter turn is due (made after the borrow of the benchmark ends).
    turn_due: bool,
    turned_at: Option<f64>,
    /// Time from a quarter turn to a view with nothing missing, ms.
    turn_lag: Vec<f64>,
}

/// Milestones of the shown document, logged once each.
struct Timeline {
    /// The engine got the document.
    shown_at: Instant,
    /// Every visible page shows something (a preview, possibly a stored
    /// one, or all of its exact tiles).
    first_content: bool,
    first_complete: bool,
    ready: bool,
}

/// Pages around the current one whose stored previews are read.
const STORED_PREVIEW_RADIUS: usize = 12;

/// Everything in view is drawn from current content: no missing, pending,
/// draft or stale tiles, and nothing animating in the engine.
fn view_ready(s: &FrameStats) -> bool {
    s.missing_tiles == 0 && s.pending_jobs == 0 && s.draft_pages == 0 && s.stale_tiles == 0 && !s.animating
}

pub struct App {
    args: Args,
    proxy: EventLoopProxy<AppEvent>,
    gfx: Option<Gfx>,
    egui_ctx: egui::Context,
    ui: ui::Ui,
    vp: Viewport,
    status: DocStatus,
    /// Layout of the shown document, until the first frame applies it.
    pending_view: Option<Arc<DocLayout>>,
    /// The CLI view options apply to the first document only.
    cli_view_applied: bool,
    load_generation: u64,
    wake_pending: Arc<AtomicBool>,
    dialog_open: bool,
    epoch: Instant,

    modifiers: ModifiersState,
    /// Cursor in window physical pixels.
    cursor: Option<Point>,
    pan: Option<Pan>,
    /// Page area inside the window, physical pixels: origin and size.
    viewport_origin: (u32, u32),
    viewport_size: (u32, u32),
    hovering_file: bool,
    hud: bool,

    cpu_times: Ring,
    intervals: Ring,
    last_frame_start: Option<Instant>,
    frames_drawn: u64,
    last_stats: FrameStats,
    egui_repaint_at: Option<Instant>,
    pending_free: Vec<egui::TextureId>,
    ui_cache: UiCache,
    egui_frame: Option<EguiFrame>,
    quit_at: Option<Instant>,

    screenshot: Option<Screenshot>,
    bench: Option<Bench>,
    exiting: bool,
    pub exit_code: i32,
    window_opened: Option<Instant>,
    /// The GPU device begun in `main`, until the window takes it.
    early_gpu: Option<startup::EarlyStart>,
    timeline: Option<Timeline>,
    /// Duration of the last `get_current_texture` call, ms.
    last_acquire_ms: f64,
    /// Duration of the last `Queue::present` call, ms.
    last_present_ms: f64,
    /// On-disk preview cache (`None` when disabled).
    previews: Option<PreviewCache>,
    /// Which captured previews the disk cache wants (its capture filter).
    cache_wants: Option<Arc<dyn Fn(u32) -> bool + Send + Sync>>,
    /// Thumbnails for the side panel.
    thumbs: Thumbs,
    /// Recently opened documents.
    recent: Recent,
    /// File of the document being opened or shown.
    doc: Option<DocInfo>,
    /// Page to show once the document just opened is laid out (the one it
    /// was left on).
    restore_page: Option<usize>,
    /// Text search (`None` if its thread could not be started).
    search: Option<Search>,
    /// Positions of the search results along the scrollbar (fractions of
    /// the document height), for the `Search::change` they were made from.
    search_marks: (u64, Vec<f32>),
    /// Quads of the last frame (kept for its allocation).
    quad_buf: Vec<Quad>,
    /// Start the search of the open search bar once the new document's
    /// first view is set (the search starts at the page in view).
    search_on_view: bool,
    /// Text of the pages in view and the selection (`None` if its thread
    /// could not be started).
    textsel: Option<TextSel>,
    /// The pointer is over text (I-beam cursor).
    text_cursor: bool,
    /// Time and window position of the last left press (double clicks).
    last_click: Option<(f64, Point)>,
    /// The search bar floating over the page area, physical pixels.
    overlay_px: Option<[f64; 4]>,
    /// The shown document as the engine gets it: turned by `rotation`.
    source: Option<Arc<RotatedSource>>,
    rotation: Rotation,
    /// How pages are arranged (kept for the next document).
    page_mode: PageMode,
    /// Disk cache identity of the shown document (its previews are cached
    /// only while the view is not turned).
    preview_key: Option<previews::DocKey>,
    /// After a turn: when to free the page contents handed over to the new
    /// orientation that it did not take (at the latest).
    release_handover_at: Option<Instant>,
    /// Dialogs of the "Page tools" menu.
    page_tools: crate::pagetools::PageTools,
    /// Outline, links and history (`nav.rs`, `app/navigation.rs`).
    nav: crate::nav::Nav,
    nav_extra: navigation::NavExtra,
    /// Digital signatures of the shown document (checked in the background).
    signatures: crate::signatures::Signatures,
    /// Signing, time-stamps, validation data, trust settings (`sign_dialog.rs`).
    signing: crate::sign_dialog::Signing,
    /// Editing page content (`content_tool.rs`); closed until chosen.
    content_tool: crate::content_tool::ContentTool,
    /// Print production tools (off unless chosen in the menu).
    prepress: crate::prepress::Prepress,
    /// Display ICC monitor colour management (`display_icc.rs`).
    display_color: crate::display_icc::DisplayColor,
    /// Printing (dialog, job thread, progress panel); idle until used.
    printing: crate::print::Printing,
    /// Annotations, form filling, saving (nothing until used).
    edit: crate::edit::Editor,
    /// The other open documents (`app/tabs.rs`); the shown one is the above.
    tabs: tabs::Tabs,
    /// Hand / select tool, Space held, middle-button autoscroll, the
    /// horizontal scrollbar (`app/input.rs`).
    viewer: input::Viewer,
    /// Runs a frame from any thread (set once the window is up).
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Lost GPU devices made again (`app/device.rs`).
    device: device::Recovery,
    /// Attachments, properties, labels, destinations, tags of the shown
    /// document (`docextras.rs`; parked with its tab).
    extras: crate::docextras::DocExtras,
    /// How the shown document is viewed: layers, reading mode, Fit
    /// visible (`app/views.rs`).
    views: views::Views,
    /// Text recognition (`ocr_ui.rs`, `app/ocr.rs`); idle until used.
    ocr: crate::ocr_ui::Ocr,
    /// Screen readers, keyboard focus, High Contrast (`a11y_app.rs`).
    a11y: a11y_app::A11yState,
    /// Session, recovery, presentation, view tools (`app/workflow.rs`).
    workflow: workflow::Workflow,
    /// Comparing documents (`compare_ui.rs`); idle until used.
    compare: compare_ui::CompareUi,
    /// The reflow reading view (`reflow_ui.rs`); closed until used.
    reflow: reflow_ui::ReflowUi,
    /// The command palette (Ctrl+K, `command_palette.rs`).
    palette: crate::command_palette::Palette,
}

/// Search results: yellow, the current one orange (premultiplied, as
/// `overlay::color` gives them).
const HIT_COLOR: [f32; 4] = [0.34, 0.29, 0.02, 0.34];
const CURRENT_HIT_COLOR: [f32; 4] = [0.55, 0.30, 0.02, 0.55];
const MARK_COLOR: [f32; 4] = [0.95, 0.62, 0.10, 0.95];
/// The horizontal scrollbar's thumb (a mid grey that shows on light and
/// dark pages), idle and hovered / dragged; premultiplied.
const HBAR_IDLE: [f32; 4] = [0.27, 0.27, 0.27, 0.50];
const HBAR_STRONG: [f32; 4] = [0.33, 0.33, 0.33, 0.72];
/// Where middle-button autoscroll started: a translucent disc and a dot.
const AUTOSCROLL_RING: [f32; 4] = [0.20, 0.20, 0.20, 0.35];
const AUTOSCROLL_DOT: [f32; 4] = [0.85, 0.85, 0.85, 0.85];
/// Highlights drawn in one frame at most.
const MAX_HIGHLIGHTS: usize = 3000;

/// Layout of a document's pages, arranged as `mode` (`rtl`: rows of two
/// pages read right to left, `docview::DocView::right_to_left`).
fn layout_of(source: &dyn PageSource, mode: PageMode, rtl: bool) -> DocLayout {
    let sizes = (0..source.page_count()).map(|i| source.page_size(i));
    let (gap, margin) = (DocLayout::DEFAULT_GAP, DocLayout::DEFAULT_MARGIN);
    match (mode, rtl) {
        (PageMode::Single, _) => DocLayout::vertical(sizes, gap, margin),
        (PageMode::Two, false) => DocLayout::spreads(sizes, gap, margin, false),
        (PageMode::TwoCover, false) => DocLayout::spreads(sizes, gap, margin, true),
        (PageMode::Two, true) => DocLayout::spreads_rtl(sizes, gap, margin, false),
        (PageMode::TwoCover, true) => DocLayout::spreads_rtl(sizes, gap, margin, true),
    }
}

/// A rectangle of a page's own space (`[x0, y0, x1, y1]`) where the view
/// shows it on that page, whose turned rectangle is `page`.
fn turned_rect(r: &[f32; 4], page: pdfrust_core::kurbo::Rect, rot: Rotation) -> [f32; 4] {
    if rot == Rotation::None {
        return *r;
    }
    let inner = rot.inner_size(page.size());
    let m = rot.map_rect(inner, pdfrust_core::kurbo::Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64));
    [m.x0 as f32, m.y0 as f32, m.x1 as f32, m.y1 as f32]
}

/// The selection: translucent blue.
const SELECTION_COLOR: [f32; 4] = [0.07, 0.15, 0.32, 0.32];

/// Pages that show in `view`.
fn visible_pages(layout: &DocLayout, view: &pdfrust_core::ViewState) -> std::ops::Range<usize> {
    let (w, h) = (view.viewport_px.0 as f64, view.viewport_px.1 as f64);
    layout.pages_in(pdfrust_core::kurbo::Rect::new(
        view.scroll.x,
        view.scroll.y,
        view.scroll.x + w / view.zoom,
        view.scroll.y + h / view.zoom,
    ))
}

/// Quad for a rectangle of page space on `page`, clipped to the page area;
/// `None` if nothing of it shows.
fn page_quad(r: &[f32; 4], page: pdfrust_core::kurbo::Rect, view: &pdfrust_core::ViewState, color: [f32; 4], radius: f32) -> Option<Quad> {
    let zoom = view.zoom;
    let (w, h) = (view.viewport_px.0 as f64, view.viewport_px.1 as f64);
    let (ox, oy) = (view.viewport_origin_px.0 as f64, view.viewport_origin_px.1 as f64);
    // A pixel of padding around the text.
    let x0 = ((page.x0 + r[0] as f64 - view.scroll.x) * zoom - 1.0).max(0.0);
    let y0 = ((page.y0 + r[1] as f64 - view.scroll.y) * zoom - 1.0).max(0.0);
    let x1 = ((page.x0 + r[2] as f64 - view.scroll.x) * zoom + 1.0).min(w);
    let y1 = ((page.y0 + r[3] as f64 - view.scroll.y) * zoom + 1.0).min(h);
    if x1 - x0 < 0.5 || y1 - y0 < 0.5 {
        return None;
    }
    Some(Quad { rect: [(ox + x0) as f32, (oy + y0) as f32, (ox + x1) as f32, (oy + y1) as f32], color, radius })
}

/// Quads for the selected text on the pages in view.
fn selection_quads(out: &mut Vec<Quad>, sel: &mut TextSel, layout: &DocLayout, view: &pdfrust_core::ViewState, rot: Rotation) {
    let before = out.len();
    for page in visible_pages(layout, view) {
        let rect = layout.page_rect(page);
        for r in sel.rects(page as u32) {
            if out.len() - before >= MAX_HIGHLIGHTS {
                return;
            }
            out.extend(page_quad(&turned_rect(r, rect, rot), rect, view, SELECTION_COLOR, 0.0));
        }
    }
}

/// Quads for the search results on the pages in view, clipped to the page
/// area. `hits` are in document order.
fn highlight_quads(
    out: &mut Vec<Quad>,
    hits: &[Hit],
    current: Option<usize>,
    layout: &DocLayout,
    view: &pdfrust_core::ViewState,
    rot: Rotation,
) {
    let pages = visible_pages(layout, view);
    let first = hits.partition_point(|hit| (hit.page as usize) < pages.start);
    let before = out.len();
    for (i, hit) in hits.iter().enumerate().skip(first) {
        if hit.page as usize >= pages.end || out.len() - before >= MAX_HIGHLIGHTS {
            break;
        }
        let page = layout.page_rect(hit.page as usize);
        let color = if Some(i) == current { CURRENT_HIT_COLOR } else { HIT_COLOR };
        for r in &hit.rects {
            out.extend(page_quad(&turned_rect(r, page, rot), page, view, color, 2.0));
        }
    }
}

/// Where the search results are along the document, as fractions of its
/// height, without the ones that would fall on the same spot of a scrollbar.
fn result_marks(hits: &[Hit], layout: &DocLayout, rot: Rotation) -> Vec<f32> {
    const STEPS: f64 = 1500.0;
    let total = layout.extent().height;
    let mut out: Vec<f32> = Vec::new();
    if total <= 0.0 {
        return out;
    }
    let mut last = -1i64;
    for hit in hits {
        if hit.page as usize >= layout.page_count() {
            continue;
        }
        let page = layout.page_rect(hit.page as usize);
        let y = page.y0 + hit.rects.first().map_or(0.0, |r| turned_rect(r, page, rot)[1] as f64);
        let step = ((y / total).clamp(0.0, 1.0) * STEPS) as i64;
        if step != last {
            last = step;
            out.push((step as f64 / STEPS) as f32);
        }
    }
    out
}

/// The application icon at `size` (64 or 256) pixels, for the window.
fn app_icon(size: u32) -> Option<winit::window::Icon> {
    let png: &[u8] = match size {
        64 => include_bytes!("../assets/icon-64.png"),
        _ => include_bytes!("../assets/icon-256.png"),
    };
    let size = if size == 64 { 64 } else { 256 };
    let rgba = previews::decode(png, (size, size))?;
    winit::window::Icon::from_rgba(rgba, size, size).ok()
}

fn wheel_zooms() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PDFRUST_WHEEL_ZOOM").is_some_and(|v| !v.is_empty() && v != "0"))
}

fn now_secs(epoch: Instant) -> f64 {
    epoch.elapsed().as_secs_f64()
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

impl App {
    pub fn new(args: Args, proxy: EventLoopProxy<AppEvent>, early_gpu: startup::EarlyStart) -> Self {
        let egui_ctx = egui::Context::default();
        let epoch = Instant::now();
        let screenshot = args.screenshot.clone().map(|out| Screenshot {
            out,
            size: args.size.unwrap_or((1280, 800)),
            deadline: epoch + Duration::from_millis(args.max_wait_ms),
            phase: if args.file.is_some() { ShotPhase::WaitingForDocument } else { ShotPhase::Settling },
            frames_in_phase: 0,
            ready_frames: 0,
        });
        let bench = args.bench_scroll.map(|seconds| Bench {
            seconds,
            speed_px: 0.0,
            wait_started: None,
            waited: None,
            warmup_until: None,
            started: None,
            intervals: Vec::new(),
            cpu: Vec::new(),
            acquire: Vec::new(),
            present: Vec::new(),
            last_stats: FrameStats::default(),
            max_missing: 0,
            max_draft: 0,
            max_stale: 0,
            zoom: args.bench_zoom.map(|_| ZoomBench::default()),
            egui_runs: 0,
            egui_ui: Vec::new(),
            egui_tess: Vec::new(),
            egui_upload: Vec::new(),
            egui_render: Vec::new(),
        });
        let quit_at = args.quit_after.map(|s| epoch + Duration::from_secs_f64(s));
        let page_mode = args.page_mode.unwrap_or_else(crate::settings::default_page_mode);
        // The automation modes leave no traces and do not depend on earlier runs.
        let automated = args.screenshot.is_some() || args.bench_scroll.is_some() || args.quit_after.is_some();
        let recent = Recent::load(recent::history_file(args.no_history || automated || !crate::settings::get().remember_recent));
        let mut ui = ui::Ui::new();
        if args.sidebar {
            ui.toggle_sidebar();
        }
        ui.open_menu = args.open_menu.as_deref().and_then(|m| crate::args::MENUS.iter().copied().find(|&k| k == m));
        // Screenshots show menus as they end up; Windows' "Animation
        // effects" off means no motion either.
        crate::ui::set_menu_motion(!automated && crate::theme::system_animations());
        ui::setup_style(&egui_ctx);
        match args.dialog.as_deref() {
            Some("shortcuts") => ui.open_shortcuts(),
            Some("properties") => ui.open_properties(),
            Some("signatures") => ui.signatures.open = true,
            Some("settings") => ui.settings.open = true,
            _ => {}
        }
        if let Some(w) = args.dialog.as_deref().and_then(crate::install::dialogs::Which::from_name) {
            ui.open_install_dialog(w);
        } else if crate::install::dialogs::setup_wanted(&args) {
            // A copy that is not installed (one just downloaded), started
            // without a document: the first-run Setup wizard, until it is
            // answered (`install/dialogs.rs`).
            ui.open_install_dialog(crate::install::dialogs::Which::Setup);
        }
        if let Some(text) = &args.find {
            ui.set_search_text(text);
            ui.open_search();
        }
        let tools_proxy = proxy.clone();
        let mut page_tools = crate::pagetools::PageTools::new(Arc::new(move || {
            let _ = tools_proxy.send_event(AppEvent::PageTools);
        }));
        if let Some(tool) = args.dialog.as_deref().and_then(crate::pagetools::Tool::from_name) {
            page_tools.open(tool);
        }
        if args.outline_tab {
            ui.set_side_tab(crate::nav::SideTab::Outline);
        }
        let nav_extra = navigation::NavExtra { scripted: args.pointer.map(|p| (Point::new(p.0, p.1), args.click)), ..Default::default() };
        let mut prepress = crate::prepress::Prepress::new();
        prepress.apply_args(&args);
        let mut printing = {
            let proxy = proxy.clone();
            // A few events per printed page at most.
            crate::print::Printing::new(Arc::new(move || {
                let _ = proxy.send_event(AppEvent::Wake);
            }))
        };
        match args.dialog.as_deref() {
            Some("print") => printing.open_dialog(),
            Some("print-progress") => printing.demo_progress(),
            _ => {}
        }
        // `--dialog palette`: start with the command palette open (screenshots).
        let mut palette = crate::command_palette::Palette::default();
        if args.dialog.as_deref() == Some("palette") {
            palette.toggle();
        }
        let edit = crate::edit::Editor {
            demo: args.edit_demo,
            script: args.edit_script.as_deref().map_or_else(Default::default, |s| s.split(';').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect()),
            ..crate::edit::Editor::new()
        };
        Self {
            printing,
            hud: args.hud,
            args,
            proxy,
            gfx: None,
            egui_ctx,
            ui,
            vp: Viewport::new(1.0),
            status: DocStatus::Empty,
            pending_view: None,
            cli_view_applied: false,
            load_generation: 0,
            wake_pending: Arc::new(AtomicBool::new(false)),
            dialog_open: false,
            epoch,
            modifiers: ModifiersState::empty(),
            cursor: None,
            pan: None,
            viewport_origin: (0, 0),
            viewport_size: (1, 1),
            hovering_file: false,
            cpu_times: Ring::new(120),
            intervals: Ring::new(120),
            last_frame_start: None,
            frames_drawn: 0,
            last_stats: FrameStats::default(),
            egui_repaint_at: None,
            pending_free: Vec::new(),
            ui_cache: UiCache::default(),
            egui_frame: None,
            quit_at,
            screenshot,
            bench,
            exiting: false,
            exit_code: 0,
            window_opened: None,
            early_gpu: Some(early_gpu),
            timeline: None,
            last_acquire_ms: 0.0,
            last_present_ms: 0.0,
            previews: None,
            cache_wants: None,
            thumbs: Thumbs::new(),
            recent,
            doc: None,
            restore_page: None,
            search: None,
            search_marks: (0, Vec::new()),
            quad_buf: Vec::new(),
            search_on_view: false,
            textsel: None,
            text_cursor: false,
            last_click: None,
            overlay_px: None,
            source: None,
            rotation: Rotation::None,
            page_mode,
            preview_key: None,
            release_handover_at: None,
            page_tools,
            nav: crate::nav::Nav::new(Arc::new(|| {})),
            nav_extra,
            signatures: crate::signatures::Signatures::new(),
            signing: crate::sign_dialog::Signing::new(),
            content_tool: crate::content_tool::ContentTool::new(),
            prepress,
            display_color: Default::default(),
            edit,
            tabs: Default::default(),
            viewer: Default::default(),
            wake: None,
            device: Default::default(),
            views: Default::default(),
            extras: Default::default(),
            ocr: Default::default(),
            a11y: Default::default(),
            workflow: Default::default(),
            compare: Default::default(),
            reflow: Default::default(),
            palette,
        }
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            // Screenshot mode drives frames itself from `about_to_wait`.
            if self.screenshot.is_none() {
                g.window.request_redraw();
            }
        }
    }

    // ------------------------------------------------------------- startup

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let shot = self.screenshot.is_some();
        // Made hidden: the AccessKit adapter must exist before the window
        // is first shown (it is shown right after, `a11y_app.rs`).
        let mut attrs = Window::default_attributes()
            .with_title("Velor")
            .with_visible(!shot && !cfg!(feature = "a11y"))
            .with_min_inner_size(LogicalSize::new(560.0, 360.0))
            .with_window_icon(app_icon(64));
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_taskbar_icon(app_icon(256));
        }
        attrs = match (self.args.size, &self.screenshot) {
            (_, Some(s)) => attrs.with_inner_size(PhysicalSize::new(s.size.0, s.size.1)),
            (Some((w, h)), None) => attrs.with_inner_size(PhysicalSize::new(w, h)),
            (None, None) => attrs.with_inner_size(LogicalSize::new(1100.0, 860.0)),
        };
        // An automated run must not get in the way of whoever uses the computer:
        // its window takes no focus and goes to a second monitor.
        if self.bench.is_some() || self.args.quit_after.is_some() {
            attrs = attrs.with_active(false);
            let primary = event_loop.primary_monitor();
            if let Some(m) = event_loop.available_monitors().find(|m| Some(m) != primary.as_ref()) {
                let p = m.position();
                attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(p.x + 40, p.y + 40));
            }
        }
        // The last session's window place (`app/workflow.rs`).
        let attrs = self.workflow_init(event_loop, attrs);
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| crate::l10n::Text::fill(crate::l10n::common::T::ErrWindow, &[&e]))?);
        #[cfg(feature = "a11y")]
        let accesskit = if shot { None } else { self.a11y_adapter(event_loop, &window) };
        #[cfg(feature = "a11y")]
        if !shot {
            window.set_visible(true);
        }
        self.window_opened = Some(Instant::now());
        pdfrust_render::memlog::mark("window", None);
        let (api, early) = self.early_gpu.take().unwrap_or_else(|| startup::begin_gpu(self.args.backend));
        let (gpu, surface) = Gpu::with_surface_from(early, window.clone(), api).map_err(|e| crate::l10n::Text::fill(crate::l10n::common::T::ErrGpu, &[&e]))?;
        let info = gpu.adapter.get_info();
        startup::gpu_ready(match info.backend {
            wgpu::Backend::Dx12 => wgpu::Backends::DX12,
            wgpu::Backend::Vulkan => wgpu::Backends::VULKAN,
            wgpu::Backend::Gl => wgpu::Backends::GL,
            wgpu::Backend::Metal => wgpu::Backends::METAL,
            _ => wgpu::Backends::all(),
        });
        let adapter_name = format!("{} ({:?})", info.name, info.backend);
        crate::install::about::set_gpu(&info);

        let size = window.inner_size();
        let requested = self.args.present_mode.unwrap_or(wgpu::PresentMode::Fifo);
        let caps = surface.get_capabilities(&gpu.adapter);
        let present_mode = if caps.present_modes.contains(&requested) {
            requested
        } else {
            log::warn!("present mode {requested:?} not supported, using Fifo");
            wgpu::PresentMode::Fifo
        };
        let config = gpu
            .surface_config(&surface, size.width, size.height, present_mode)
            .map_err(|e| format!("surface: {e}"))?;
        let format = config.format;

        let wake = {
            let flag = self.wake_pending.clone();
            let proxy = self.proxy.clone();
            let f: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if !flag.swap(true, Ordering::AcqRel) {
                    let _ = proxy.send_event(AppEvent::Wake);
                }
            });
            f
        };
        self.previews = previews::cache_dir(self.args.no_preview_cache || !crate::settings::get().keep_previews).and_then(|dir| {
            log::info!("preview cache: {}", dir.display());
            PreviewCache::start(dir, previews::DEFAULT_CAP_BYTES, EngineConfig::default().preview_size, wake.clone())
        });
        self.search = Search::start(wake.clone());
        self.textsel = TextSel::start(wake.clone());
        self.nav = crate::nav::Nav::new(wake.clone());
        crate::thumbs::set_wake(wake.clone());
        self.signatures.set_wake(wake.clone());
        self.signing.set_wake(wake.clone());
        self.content_tool.set_wake(wake.clone());
        self.prepress.set_wake(wake.clone());
        self.tabs.set_wake(wake.clone());
        self.extras.set_wake(wake.clone());
        // An update check or download that finished: its notice or dialog
        // is egui's, so egui must run again (`AppEvent::Wake` only draws).
        crate::updater_ui::set_wake({
            let proxy = self.proxy.clone();
            Arc::new(move || {
                let _ = proxy.send_event(AppEvent::PageTools);
            })
        });
        crate::ui::covers::set_wake({
            let proxy = self.proxy.clone();
            Arc::new(move || {
                let _ = proxy.send_event(AppEvent::PageTools);
            })
        });
        self.wake = Some(wake.clone());
        self.a11y_init(wake.clone());
        // The print dialog's preview renders with the same device.
        self.printing.set_gpu(&gpu);
        let engine = Engine::new(&gpu, format, engine_config(&gpu), wake);
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, format, egui_wgpu::RendererOptions::default());
        pdfrust_render::memlog::mark("egui renderer", Some(&gpu.device));
        let max_tex = gpu.device.limits().max_texture_dimension_2d as usize;
        #[allow(unused_mut)]
        let mut egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(max_tex),
        );
        #[cfg(feature = "a11y")]
        {
            egui_state.accesskit = accesskit;
        }
        let offscreen = self.screenshot.as_ref().map(|s| Offscreen::new(&gpu.device, s.size.0, s.size.1, format));
        let refresh_ms = window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz())
            .filter(|&mhz| mhz > 0)
            .map_or(1000.0 / 60.0, |mhz| 1_000_000.0 / mhz as f64);

        let quads = if self.args.egui_every_frame { None } else { QuadPainter::new(&gpu.device, format) };
        if quads.is_none() && !self.args.egui_every_frame {
            log::info!("overlay: immediates unavailable, egui paints the scrollbar");
        }
        self.ui.set_paint_scrollbar(quads.is_none());
        let present_mode_name = format!("{:?}", config.present_mode);
        self.vp = Viewport::new(window.scale_factor());
        let mut gfx = Gfx {
            window,
            gpu,
            surface,
            config,
            surface_ready: false,
            engine,
            egui_renderer,
            egui_state,
            offscreen,
            adapter_name,
            present_mode_name,
            quads,
            refresh_ms,
        };
        if !shot {
            configure_surface(&mut gfx);
        }
        log::info!(
            "window {}x{} scale {} format {:?} present {:?} refresh {:.2} ms",
            size.width,
            size.height,
            gfx.window.scale_factor(),
            format,
            gfx.config.present_mode,
            refresh_ms
        );
        pdfrust_render::memlog::mark("surface configured", Some(&gfx.gpu.device));
        self.gfx = Some(gfx);
        self.tint_caption();
        self.sync_display_icc();

        // The document(s) of the command line (several: in tabs).
        self.tabs_open_cli();
        self.request_redraw();
        Ok(())
    }

    /// Sync the GPU compositor and prepress renderer with the active monitor's
    /// ICC colour profile (no-op in headless screenshot mode or when the
    /// window stays on the same monitor).
    fn sync_display_icc(&mut self) {
        if self.screenshot.is_some() {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        let hwnd = crate::sign_dialog::window_handle(&g.window);
        if let Some(lut) = self.display_color.sync(hwnd) {
            g.engine.set_display_lut(lut.clone());
            self.prepress.set_display_lut(lut);
            g.window.request_redraw();
        }
    }

    // ------------------------------------------------------------ documents

    /// Note the page the shown document is on, for the next time it is opened.
    fn remember_position(&mut self) {
        if !self.has_doc() || self.pending_view.is_some() {
            return;
        }
        if let (Some(doc), Some(page)) = (&self.doc, self.vp.current_page()) {
            self.recent.set_page(&doc.path, page);
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        if self.edit_guard_open(&path) {
            return;
        }
        // (Unsaved page organizer or bookmark edits: apply or cancel first.)
        if self.page_tools.guard_close() {
            self.ui_changed();
            return;
        }
        self.remember_position();
        let path = recent::normalize(&path);
        // A file Document → Protect… has just written: with its new
        // password, without asking (`PageTools::take_open_password`).
        if let Some(pw) = self.page_tools.take_open_password(&path) {
            self.nav_extra.pending_password = Some(pw);
        }
        // The same file again (F5, after a save): with the password it
        // opened with, without asking again.
        if self.nav_extra.pending_password.is_none() && self.edit.path.as_deref().is_some_and(|p| tabs::same_path(p, &path)) {
            self.nav_extra.pending_password = self.edit.password.as_ref().map(|p| p.duplicate());
        }
        self.thumbs.clear();
        self.cache_wants = None;
        self.restore_page = None;
        if let Some(s) = &mut self.search {
            s.set_document(None);
        }
        if let Some(t) = &mut self.textsel {
            t.set_document(None);
        }
        self.nav.set_document(None);
        self.extras_document(None);
        self.nav_extra.password.cancel();
        self.prepress.set_document(None);
        self.printing.set_document(None, None);
        self.text_cursor = false;
        self.source = None;
        self.rotation = Rotation::None;
        self.preview_key = None;
        self.release_handover_at = None;
        self.signatures.clear();
        self.doc = Some(DocInfo { bytes: std::fs::metadata(&path).ok().map(|m| m.len()), path: path.clone() });
        self.edit_document_shown(None, None, None);
        self.load_generation += 1;
        let name = file_name(&path);
        self.status = DocStatus::Loading { name: name.clone() };
        self.ui_cache.invalidate();
        // The new document replaces the current one right away. (Its
        // renderer is made while the file loads.)
        if let Some(g) = &mut self.gfx {
            g.engine.set_document(None);
            g.engine.warm_up();
            g.window.set_title(&format!("{name} — Velor"));
        }
        self.vp.set_layout(None);
        self.pending_view = None;
        if let Some(p) = &mut self.previews {
            p.set_document(None);
        }
        let password = self.nav_extra.pending_password.take();
        loader::spawn_open_with(path, self.load_generation, self.previews.is_some(), password, self.proxy.clone());
        self.request_redraw();
    }

    fn on_loaded(&mut self, r: LoadResult) {
        if r.generation != self.load_generation {
            return; // superseded by a newer open
        }
        let name = file_name(&r.path);
        match r.result {
            Ok(mut loaded) => {
                log::info!(
                    "opened {} ({} pages) in {:.1} ms",
                    r.path.display(),
                    loaded.layout.page_count(),
                    loaded.open_ms
                );
                // The view the tab shows: its layers, reading mode, display.
                self.views_prepare(&mut loaded, &r.path);
                // Every document starts unturned (the command line may turn
                // the first one).
                self.rotation = if self.cli_view_applied { Rotation::None } else { self.args.rotate.unwrap_or_default() };
                // Opened again after a save: turned as before.
                if let Some(v) = &self.edit.reopen_view {
                    self.rotation = v.rotation;
                }
                self.preview_key = loaded.key.clone();
                let source = RotatedSource::new(loaded.source, self.rotation);
                let layout = if self.rotation == Rotation::None && self.page_mode == PageMode::Single {
                    loaded.layout
                } else {
                    Arc::new(layout_of(&*source, self.page_mode, self.views.doc.right_to_left))
                };
                self.source = Some(source.clone());
                if let Some(g) = &mut self.gfx {
                    g.engine.set_document(Some((source, layout.clone())));
                }
                self.install_capture();
                if let Some(s) = &mut self.search {
                    s.set_document(Some(loaded.document.clone()));
                }
                if let Some(t) = &mut self.textsel {
                    t.set_document(Some(loaded.document.clone()));
                }
                self.nav.set_document(Some(loaded.document.clone()));
                self.extras_document(Some((&loaded.document, r.path.as_path())));
                self.thumbs.set_document(Some(loaded.document.clone()), self.rotation.degrees());
                self.signatures.start(loaded.document.clone());
                self.prepress.set_document(Some(loaded.document.clone()));
                self.printing.set_document(Some(loaded.document.clone()), Some(&r.path));
                self.edit_document_shown(Some(loaded.document.clone()), Some(r.path.clone()), r.password);
                self.views_shown();
                // Open where it was left; then it is the most recent document.
                self.restore_page = self.recent.page_of(&r.path).filter(|&p| p > 0 && p < layout.page_count() && Self::restores_position());
                self.recent.touch(&r.path, self.restore_page.unwrap_or(0));
                self.timeline = Some(Timeline {
                    shown_at: Instant::now(),
                    first_content: false,
                    first_complete: false,
                    ready: false,
                });
                self.pending_view = Some(layout);
                self.status = DocStatus::Ready { name };
                // The search bar was left open: look in the new document.
                self.search_on_view = self.ui.search_open();
            }
            Err(message) => {
                log::warn!("failed to open {}: {message}", r.path.display());
                if let Some(g) = &mut self.gfx {
                    g.engine.set_document(None);
                }
                self.doc = None;
                self.source = None;
                self.edit_document_shown(None, None, None);
                self.status = DocStatus::Error { name, message };
                if r.locked {
                    self.on_locked(&r.path, r.with_password);
                }
            }
        }
        self.ui_cache.invalidate();
        if let Some(s) = &mut self.screenshot {
            if s.phase == ShotPhase::WaitingForDocument {
                s.phase = ShotPhase::Settling;
                s.frames_in_phase = 0;
                s.ready_frames = 0;
            }
        }
        self.request_redraw();
    }

    fn open_dialog(&mut self) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let proxy = self.proxy.clone();
        // rfd's dialog is modal and blocking: run it on its own thread.
        let r = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
            let paths = rfd::FileDialog::new()
                .set_title(crate::l10n::t(crate::l10n::common::T::OpenPdfTitle))
                .add_filter(crate::l10n::t(crate::l10n::common::T::PdfDocuments), &["pdf"])
                .add_filter(crate::l10n::t(crate::l10n::common::T::AllFiles), &["*"])
                .pick_files();
            let _ = proxy.send_event(AppEvent::Dialog(None));
            // Several files: one tab each (`app/tabs.rs`).
            if let Some(paths) = paths.filter(|p| !p.is_empty()) {
                let _ = proxy.send_event(AppEvent::Open(Box::new(crate::instance::OpenRequest { paths, raise: false, ack: None })));
            }
        });
        if r.is_err() {
            self.dialog_open = false;
        }
    }

    /// First frame with a new document: initial view (fit width, top), then
    /// the CLI options for the first document.
    fn apply_pending_view(&mut self, now: f64) {
        let Some(layout) = self.pending_view.take() else { return };
        self.vp.reset_for_document(layout);
        if self.edit_restore_view(now) {
            return;
        }
        let restore = self.restore_page.take();
        if self.cli_view_applied {
            self.apply_default_view(restore, now);
            return;
        }
        self.cli_view_applied = true;
        // A page given on the command line wins over the remembered one.
        let page = self.args.page.map(|p| p - 1).or(restore);
        match self.args.zoom.or_else(|| Some(crate::settings::default_zoom())) {
            Some(InitialZoom::Percent(p)) => {
                self.vp.set_zoom_relative(p / 100.0, false, now);
                if let Some(p) = page {
                    self.vp.go_to_page(p);
                }
            }
            Some(InitialZoom::FitPage) => {
                self.vp.go_to_page(page.unwrap_or(0));
                self.vp.fit_page(now);
            }
            Some(InitialZoom::FitWidth) | None => {
                if let Some(p) = page {
                    self.vp.go_to_page(p);
                }
            }
        }
    }

    // ---------------------------------------------------------------- input

    fn cursor_in_viewport(&self) -> Option<Point> {
        let c = self.cursor?;
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        self.point_in_viewport(c).then(|| Point::new(c.x - ox, c.y - oy))
    }

    /// Whether a window position (physical pixels) is inside the page area.
    fn point_in_viewport(&self, c: Point) -> bool {
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let p = Point::new(c.x - ox, c.y - oy);
        // The search bar floats over the page area but belongs to egui.
        if self.overlay_px.is_some_and(|r| c.x >= r[0] && c.y >= r[1] && c.x < r[2] && c.y < r[3]) {
            return false;
        }
        if self.prepress.panel_contains(c) || self.edit_blocks(c) {
            return false;
        }
        if !(p.x >= 0.0 && p.y >= 0.0 && p.x < w && p.y < h) {
            return false;
        }
        // A menu, dialog or tooltip of egui lying over the page belongs to
        // egui: its hover and clicks need egui runs (areas as of egui's last
        // run; the panels are `Background`).
        let ppp = self.egui_ctx.pixels_per_point() as f64;
        !self.egui_ctx.layer_id_at(egui::pos2((c.x / ppp) as f32, (c.y / ppp) as f32)).is_some_and(|l| l.order != egui::Order::Background)
    }

    /// Page and point on it (page space) under a window position; positions
    /// outside the page area count as its nearest edge.
    fn page_point(&self, c: Point) -> Option<(u32, Point)> {
        let layout = self.vp.layout()?;
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let v = Point::new((c.x - ox).clamp(0.0, w), (c.y - oy).clamp(0.0, h));
        let (page, p) = layout.doc_to_page(self.vp.screen_to_doc(v))?;
        // In the page's own space (the text knows nothing of the view's turn).
        let inner = self.rotation.inner_size(layout.page_rect(page).size());
        Some((page as u32, self.rotation.unmap_point(inner, p)))
    }

    /// Print production: the document point under a window position (inside
    /// the page area) and the layout, for the measure tool and the ink
    /// readout.
    fn prepress_point(&self, c: Point) -> Option<(Point, Arc<DocLayout>)> {
        let layout = self.vp.layout()?.clone();
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        Some((self.vp.screen_to_doc(Point::new(c.x - ox, c.y - oy)), layout))
    }

    /// Whether the pointer is over text, for the cursor shape.
    fn update_text_cursor(&mut self) {
        let over = match (self.cursor, &self.textsel) {
            (Some(c), Some(t)) if self.pan.is_none() && self.point_in_viewport(c) => {
                t.is_dragging() || (!self.viewer.pans() && !self.on_hbar(c) && self.page_point(c).is_some_and(|(page, p)| t.is_text_at(page, p)))
            }
            _ => false,
        };
        if over != self.text_cursor {
            self.text_cursor = over;
            self.ui_changed();
        }
    }

    /// Copy the selected text (it reaches the clipboard when the text
    /// thread has put it together).
    fn copy_selection(&mut self) {
        // An encrypted document that forbids copying, opened without its
        // owner password (`docinfo::Security::copy_denied`).
        if self.edit.info.security.copy_denied() {
            use crate::edit::text::T;
            self.edit.message = Some((crate::l10n::t(T::CopyDeniedTitle).into(), crate::l10n::t(T::CopyDeniedBody).into()));
            self.ui_changed();
            return;
        }
        if let Some(t) = &mut self.textsel {
            t.copy();
        }
    }

    fn select_all(&mut self) {
        let n = self.vp.page_count();
        if let Some(t) = &mut self.textsel {
            t.select_all(n);
        }
        self.ui_changed();
    }

    fn has_doc(&self) -> bool {
        matches!(self.status, DocStatus::Ready { .. })
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let Some(anchor) = self.cursor_in_viewport() else { return };
        // The loupe's magnification (`app/workflow.rs`).
        if self.workflow_wheel(&delta) {
            return;
        }
        if !self.has_doc() || self.egui_ctx.egui_is_using_pointer() {
            return;
        }
        let now = now_secs(self.epoch);
        // PDFRUST_WHEEL_ZOOM=1: the wheel zooms without Ctrl (for tools that
        // can turn the wheel but not hold a key, and for those who prefer it).
        let ctrl = self.modifiers.control_key() || wheel_zooms();
        let shift = self.modifiers.shift_key();
        match delta {
            MouseScrollDelta::LineDelta(x, y) => {
                let (x, y) = (x as f64, y as f64);
                if ctrl {
                    self.vp.zoom_by(1.2_f64.powf(y), anchor, now);
                } else {
                    let notch = self.vp.logical(NOTCH_LOGICAL_PX);
                    let mut d = Vec2::new(-x * notch, -y * notch);
                    if shift {
                        d = Vec2::new(d.y, d.x);
                    }
                    self.vp.scroll_smooth(d, now);
                }
            }
            MouseScrollDelta::PixelDelta(p) => {
                if ctrl {
                    self.vp.zoom_by((p.y * 0.0025).exp(), anchor, now);
                } else {
                    let mut d = Vec2::new(-p.x, -p.y);
                    if shift {
                        d = Vec2::new(d.y, d.x);
                    }
                    self.vp.scroll_immediate(d, now);
                }
            }
        }
        self.request_redraw();
    }

    fn on_mouse_button(&mut self, button: MouseButton, state: ElementState) {
        // Presentation clicks, marquee and snapshot drags (`app/workflow.rs`).
        if self.workflow_mouse(button, state) {
            return;
        }
        if self.history_button(button, state) {
            return;
        }
        let now = now_secs(self.epoch);
        // Middle-button autoscroll lasts until the next press of any button.
        if state == ElementState::Pressed && self.viewer.autoscroll.take().is_some() {
            self.viewer.middle_press = None;
            self.ui_changed();
            return;
        }
        if button == MouseButton::Left && state == ElementState::Released && self.link_release() {
            self.request_redraw();
            return;
        }
        // The horizontal scrollbar over the bottom of the page area.
        if button == MouseButton::Left {
            match state {
                ElementState::Pressed if self.hbar_press() => return,
                ElementState::Released if self.viewer.hbar_grab.take().is_some() => {
                    self.ui_changed();
                    return;
                }
                _ => {}
            }
        }
        // The right button: the page's menu (`context_menu.rs`).
        if button == MouseButton::Right {
            if state == ElementState::Pressed && self.pan.is_none() && self.has_doc() && !self.modal_open() && !self.egui_ctx.egui_is_using_pointer() {
                if let Some(c) = self.cursor.filter(|&c| self.point_in_viewport(c)) {
                    if self.edit_context_press(c) {
                        self.request_redraw();
                    }
                }
            }
            return;
        }
        if !matches!(button, MouseButton::Left | MouseButton::Middle) {
            return;
        }
        match state {
            ElementState::Pressed => {
                if self.pan.is_none() && self.has_doc() && !self.egui_ctx.egui_is_using_pointer() {
                    if let (Some(_), Some(c)) = (self.cursor_in_viewport(), self.cursor) {
                        let left = button == MouseButton::Left;
                        // Space held: the left button only pans.
                        let space = self.viewer.space_held;
                        // Print production: the measure tool takes the left button.
                        if left && !space && self.prepress.measuring() {
                            if let Some((d, layout)) = self.prepress_point(c) {
                                let (zoom, snap) = (self.vp.zoom(), self.vp.logical(8.0));
                                if self.prepress.press(d, &layout, self.rotation, zoom, snap) {
                                    self.ui_changed();
                                    return;
                                }
                            }
                        }
                        // The editor before links: an annotation tool, a form
                        // field or an annotation under the pointer gets the
                        // click (links are no editable annotations).
                        if left && !space && self.edit_press(c) {
                            self.request_redraw();
                            return;
                        }
                        // A link, unless an annotation tool is on (marking up
                        // a link's text selects it).
                        if left && !space && self.edit.tool == crate::edit::Tool::None && self.link_press() {
                            self.request_redraw();
                            return;
                        }
                        if button == MouseButton::Middle {
                            self.viewer.middle_press = Some((now, c));
                        }
                        // On text the left button selects (not with the hand
                        // tool); anywhere else (and the middle button
                        // everywhere) it pans.
                        let mut selecting = false;
                        if left && !self.viewer.pans() {
                            let double = self.last_click.is_some_and(|(t, p)| now - t < 0.4 && (p - c).hypot() < 5.0);
                            self.last_click = Some((now, c));
                            let extend = self.modifiers.shift_key();
                            let at = self.page_point(c);
                            if let Some(t) = &mut self.textsel {
                                selecting = match at {
                                    Some((page, p)) if double => t.select_word(page, p),
                                    Some((page, p)) => t.press(page, p, extend),
                                    None => false,
                                };
                                if !selecting && !extend {
                                    t.clear();
                                }
                            }
                        }
                        if !selecting {
                            self.vp.stop();
                            self.pan = Some(Pan { last: c, samples: VecDeque::new() });
                            // Space held to pan: its release does not page.
                            self.viewer.space_used |= self.viewer.space_held;
                        }
                        self.ui_changed();
                    }
                }
            }
            ElementState::Released => {
                if self.prepress.release() {
                    self.ui_changed();
                }
                if let Some(t) = &mut self.textsel {
                    t.release();
                }
                if button == MouseButton::Left {
                    self.edit_release();
                }
                // A middle click (no drag): autoscroll from that point.
                if button == MouseButton::Middle {
                    if let (Some(down), Some(c)) = (self.viewer.middle_press.take(), self.cursor) {
                        if input::is_middle_click(down, (now, c), self.vp.logical(4.0)) {
                            self.pan = None;
                            self.vp.stop();
                            self.viewer.autoscroll = Some(down.1);
                            self.ui_changed();
                            return;
                        }
                    }
                }
                if let Some(pan) = self.pan.take() {
                    // Fling with the velocity of the last ~60 ms of movement.
                    let recent: Vec<_> = pan.samples.iter().filter(|(t, _)| now - t < 0.06).collect();
                    if recent.len() >= 2 {
                        let span = (now - recent[0].0).max(1.0 / 240.0);
                        let sum = recent.iter().fold(Vec2::ZERO, |a, (_, d)| a + *d);
                        let v = sum / span;
                        if v.hypot() > self.vp.logical(150.0) {
                            self.vp.fling(-v, now);
                        }
                    }
                }
            }
        }
        self.request_redraw();
    }

    fn on_cursor_moved(&mut self, p: Point) {
        self.cursor = Some(p);
        if self.workflow_cursor(p) {
            return;
        }
        if self.viewer.hbar_grab.is_some() {
            self.hbar_drag(p);
            return;
        }
        let over_bar = self.on_hbar(p);
        if over_bar != self.viewer.hbar_hover {
            self.viewer.hbar_hover = over_bar;
            self.request_redraw();
        }
        self.link_drag(p);
        // Print production: measuring, and the ink under the pointer.
        if self.pan.is_none() && (self.prepress.measuring() || self.prepress.menu_state().preview) {
            let inside = self.point_in_viewport(p);
            let at = self.prepress_point(p);
            let (zoom, snap) = (self.vp.zoom(), self.vp.logical(8.0));
            if let Some((d, layout)) = &at {
                if self.prepress.drag(*d, layout, self.rotation, zoom, snap) {
                    self.ui_changed();
                    return;
                }
            }
            if let Some(layout) = self.vp.layout().cloned() {
                let d = at.filter(|_| inside).map(|a| a.0);
                if self.prepress.pointer(d, &layout, self.rotation) {
                    self.ui_changed();
                }
            }
        }
        if self.edit_drag(p) {
            return;
        }
        if let Some(pan) = &mut self.pan {
            let d = p - pan.last;
            pan.last = p;
            let now = now_secs(self.epoch);
            pan.samples.push_back((now, d));
            while pan.samples.len() > 32 {
                pan.samples.pop_front();
            }
            self.vp.scroll_immediate(-d, now);
            self.request_redraw();
        } else if self.textsel.as_ref().is_some_and(|t| t.is_dragging()) {
            self.drag_selection();
        } else {
            self.update_text_cursor();
            self.update_link_hover();
            self.edit_hover();
        }
    }

    /// Move the end of the selection to where the pointer is.
    fn drag_selection(&mut self) {
        let at = self.cursor.and_then(|c| self.page_point(c));
        if let (Some((page, p)), Some(t)) = (at, &mut self.textsel) {
            let before = t.change();
            t.drag(page, p);
            if t.change() != before {
                self.request_redraw();
            }
        }
    }

    // ------------------------------------------------- horizontal scrollbar

    /// Whether window position `c` is on the horizontal scrollbar.
    fn on_hbar(&self, c: Point) -> bool {
        self.viewer.hbar.is_some_and(|b| b.contains(c.x, c.y, self.vp.logical(3.0)))
    }

    /// A left press: on the horizontal scrollbar it grabs the thumb (or
    /// moves the thumb under the pointer and grabs it). Returns whether it
    /// was on the bar.
    fn hbar_press(&mut self) -> bool {
        let (Some(c), Some(b)) = (self.cursor, self.viewer.hbar) else { return false };
        if !self.has_doc() || self.egui_ctx.egui_is_using_pointer() || self.modal_open() || !self.on_hbar(c) || !self.point_in_viewport(c) {
            return false;
        }
        let w = b.thumb[2] - b.thumb[0];
        let grab = if c.x >= b.thumb[0] && c.x < b.thumb[2] { c.x - b.thumb[0] } else { w * 0.5 };
        self.vp.stop();
        self.viewer.hbar_grab = Some(grab);
        self.hbar_drag(c);
        self.ui_changed();
        true
    }

    fn hbar_drag(&mut self, c: Point) {
        let (Some(grab), Some(b)) = (self.viewer.hbar_grab, self.viewer.hbar) else { return };
        let (x_range, _) = self.vp.scroll_range(self.vp.zoom());
        let x = b.scroll_for(c.x - grab, x_range);
        self.vp.set_scroll_x(x, now_secs(self.epoch));
        self.request_redraw();
    }

    /// The horizontal scrollbar for the view as it is now (`None` while the
    /// pages fit the width).
    fn hbar_now(&self) -> Option<input::HBar> {
        if !self.has_doc() || !self.vp.can_scroll_x() {
            return None;
        }
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let (x_range, _) = self.vp.scroll_range(self.vp.zoom());
        input::HBar::new([ox, oy, ox + w, oy + h], self.vp.logical(6.0), self.vp.scroll().x, x_range, w / self.vp.zoom())
    }

    /// Quads of the horizontal scrollbar (a thin overlay bar: thumb only,
    /// stronger while hovered or dragged).
    fn hbar_quads(&self, out: &mut Vec<Quad>) {
        let Some(b) = self.viewer.hbar else { return };
        let strong = self.viewer.hbar_hover || self.viewer.hbar_grab.is_some();
        let color = if strong { HBAR_STRONG } else { HBAR_IDLE };
        let r = b.thumb.map(|v| v as f32);
        out.push(Quad { rect: r, color, radius: (r[3] - r[1]) * 0.5 });
    }

    // --------------------------------------------------------- autoscroll

    /// Per frame: the middle-button autoscroll moves the view by the
    /// pointer's distance from where it was clicked. Returns whether it is on.
    fn autoscroll_step(&mut self, dt: f64, now: f64) -> bool {
        let Some(origin) = self.viewer.autoscroll else { return false };
        if !self.has_doc() || self.modal_open() {
            self.viewer.autoscroll = None;
            return false;
        }
        if let Some(c) = self.cursor {
            let v = input::autoscroll_speed(c - origin, self.vp.logical(10.0), self.vp.logical(6000.0));
            if v != Vec2::ZERO {
                self.vp.scroll_immediate(v * dt, now);
            }
        }
        true
    }

    /// Quads marking where autoscroll was started: a small ring of dots.
    fn autoscroll_quads(&self, out: &mut Vec<Quad>) {
        let Some(o) = self.viewer.autoscroll else { return };
        let r = self.vp.logical(11.0);
        let d = self.vp.logical(3.0) as f32;
        out.push(Quad {
            rect: [(o.x - r) as f32, (o.y - r) as f32, (o.x + r) as f32, (o.y + r) as f32],
            color: AUTOSCROLL_RING,
            radius: r as f32,
        });
        let (x, y) = (o.x as f32, o.y as f32);
        out.push(Quad { rect: [x - d, y - d, x + d, y + d], color: AUTOSCROLL_DOT, radius: d });
    }

    /// A dialog that takes the keyboard and the pointer is open: password,
    /// "Save changes?", an editing message, page tools, print options, a
    /// link prompt, one of the interface's dialogs (shortcuts, properties,
    /// settings, signatures, install), the compare or reflow view, or the
    /// command palette. Global shortcuts wait until it is closed, so
    /// dialogs never stack.
    fn modal_open(&self) -> bool {
        self.palette.is_open()
            || self.ui.dialog_open()
            || self.page_tools.is_open()
            || self.signing.is_open()
            || self.content_tool.is_open()
            || self.nav_modal_open()
            || self.printing.dialog_open()
            || self.edit.prompt
            || self.edit.message.is_some()
            || self.ocr.modal()
            || self.compare_modal()
            || self.reflow_modal()
    }

    fn on_key(&mut self, event_loop: &ActiveEventLoop, ev: &KeyEvent, egui_consumed: bool) {
        // Presentation keys, Ctrl+L, Ctrl+Shift+T, Z / M / S (`app/workflow.rs`).
        if self.workflow_key(ev, egui_consumed) {
            return;
        }
        // F6 / Shift+F6, F10 and Alt alone, Esc back to the document (`a11y_app.rs`).
        if self.a11y_key(ev) {
            return;
        }
        let space = matches!(ev.logical_key, Key::Named(NamedKey::Space)) || ev.physical_key == PhysicalKey::Code(KeyCode::Space);
        if ev.state != ElementState::Pressed {
            if space && std::mem::take(&mut self.viewer.space_held) {
                // A tap of Space (no repeat, no pan meanwhile) pages.
                if !std::mem::take(&mut self.viewer.space_used) && self.has_doc() && !egui_consumed && !self.modal_open() {
                    let now = now_secs(self.epoch);
                    if self.modifiers.shift_key() {
                        self.vp.page_up(now);
                    } else {
                        self.vp.page_down(now);
                    }
                }
                self.update_text_cursor();
                self.ui_changed();
            }
            return;
        }
        // Ctrl+Alt is AltGr (it types `[`, `]`, `@` … on European layouts),
        // never Ctrl (`app/input.rs`).
        let mods = input::Mods::from_state(self.modifiers);
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let code = match ev.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        let ch = match &ev.logical_key {
            Key::Character(s) => s.as_str(),
            _ => "",
        };
        let letter = |l: char| input::is_letter(&ev.logical_key, code, l);
        let now = now_secs(self.epoch);
        // Ctrl+K opens the command palette and closes it again (not over
        // another dialog); while it is open its keys are egui's — the
        // field, Up / Down, Enter, Esc (`command_palette.rs`).
        if ctrl && !shift && !mods.alt && !ev.repeat && letter('k') && (self.palette.is_open() || !self.modal_open()) {
            self.palette_toggle();
            return;
        }
        if self.palette.is_open() {
            return;
        }
        if self.edit_key(ev, egui_consumed) {
            self.ui_changed();
            return;
        }
        // Ctrl+Tab, Ctrl+W / Ctrl+F4, Alt+1..9 (`app/tabs.rs`), not while
        // a dialog, the compare or reflow view or the page content tool
        // covers the tab shown: the tab would change (or close) under it.
        if !self.modal_open() && self.tabs_key(ev) {
            return;
        }
        // Tab / Shift+Tab / Enter through the links in view while the
        // document has the keyboard (after the form fields, `edit_key`).
        if self.a11y_doc_key(ev, egui_consumed) {
            return;
        }
        // A text field has the keyboard: what types text is its, before any
        // shortcut (F-keys and Ctrl shortcuts type nothing).
        if egui_consumed && input::types_text(ev.text.as_deref(), mods) {
            return;
        }
        let modal = self.modal_open();

        // Global shortcuts, also while a text field has focus.
        match (&ev.logical_key, code) {
            (Key::Named(NamedKey::F11), _) | (_, Some(KeyCode::F11)) if !ev.repeat => {
                self.toggle_fullscreen();
                return;
            }
            (Key::Named(NamedKey::F12), _) | (_, Some(KeyCode::F12)) if !ev.repeat => {
                self.hud = !self.hud;
                self.ui_changed();
                return;
            }
            (Key::Named(NamedKey::F5), _) | (_, Some(KeyCode::F5)) if !ev.repeat && self.has_doc() && !modal => {
                self.reload();
                return;
            }
            (Key::Named(NamedKey::F3), _) | (_, Some(KeyCode::F3)) if self.has_doc() && !modal => {
                // Find next / previous; opens the bar if there is no search yet.
                if self.search.as_ref().is_some_and(|s| s.status().active) {
                    self.step_search(!shift);
                } else {
                    self.ui.open_search();
                    self.ui_changed();
                }
                return;
            }
            (Key::Named(NamedKey::F1), _) | (_, Some(KeyCode::F1)) if !ev.repeat && !modal => {
                self.ui.open_shortcuts();
                self.ui_changed();
                return;
            }
            (Key::Named(NamedKey::F4), _) | (_, Some(KeyCode::F4)) if !ev.repeat && self.has_doc() && !modal => {
                self.ui.toggle_sidebar();
                self.ui_changed();
                return;
            }
            (Key::Named(NamedKey::F8), _) | (_, Some(KeyCode::F8)) if !ev.repeat && self.has_doc() && !modal => {
                self.ui.toggle_toolbar();
                self.ui_changed();
                return;
            }
            (Key::Named(NamedKey::Escape), _) if !ev.repeat && !modal => {
                // (An open dialog takes Escape itself.)
                if self.viewer.autoscroll.take().is_some() {
                    self.ui_changed();
                    return;
                }
                if self.ui.search_open() {
                    self.close_search();
                    return;
                }
                if self.prepress.escape() {
                    self.ui_changed();
                    return;
                }
                if self.textsel.as_ref().is_some_and(|t| t.has_selection()) {
                    if let Some(t) = &mut self.textsel {
                        t.clear();
                    }
                    self.ui_changed();
                    return;
                }
                if let Some(g) = &self.gfx {
                    if g.window.fullscreen().is_some() {
                        g.window.set_fullscreen(None);
                        return;
                    }
                }
            }
            _ => {}
        }
        // Ctrl+Shift+L opens and closes the reflow view (`reflow_ui.rs`).
        if ctrl && shift && !mods.alt && !ev.repeat && letter('l') && self.has_doc() && (!modal || self.reflow.is_open()) {
            self.reflow_toggle();
            return;
        }
        // Ctrl+, toggles the settings: also closes them.
        if ctrl && !ev.repeat && (code == Some(KeyCode::Comma) || ch == ",") && (!modal || self.ui.settings.open) {
            self.ui.settings.toggle();
            self.ui_changed();
            return;
        }
        if ctrl && !ev.repeat && !modal && letter('o') {
            self.open_dialog();
            return;
        }
        if ctrl && !ev.repeat && self.has_doc() && !modal {
            if letter('d') {
                self.ui.open_properties();
                self.ui_changed();
                return;
            }
            if letter('g') {
                self.ui.focus_page_field();
                self.ui_changed();
                return;
            }
            if letter('r') {
                self.rotate_view(!shift);
                return;
            }
            if letter('p') {
                // As the menu's Print (`forms_app.rs::request_print`).
                self.request_print();
                return;
            }
            let mode = match code {
                Some(KeyCode::Digit4 | KeyCode::Numpad4) => Some(PageMode::Single),
                Some(KeyCode::Digit5 | KeyCode::Numpad5) => Some(PageMode::Two),
                Some(KeyCode::Digit6 | KeyCode::Numpad6) => Some(PageMode::TwoCover),
                _ => None,
            };
            if let Some(m) = mode {
                self.set_page_mode(m);
                self.ui_changed();
                return;
            }
            // Ctrl+3 fit visible, Ctrl+7 page by page, Ctrl+Shift+N the
            // reading mode (`app/views.rs`).
            if matches!(code, Some(KeyCode::Digit3 | KeyCode::Numpad3)) || ch == "3" {
                self.views_fit_visible();
                return;
            }
            if matches!(code, Some(KeyCode::Digit7 | KeyCode::Numpad7)) || ch == "7" {
                let paged = !self.vp.paged();
                self.views_set_paged(paged);
                return;
            }
            if shift && letter('n') {
                let next = crate::settings::get().reading.cycled();
                self.settings_change(crate::settings::Change::Reading(next));
                return;
            }
            if letter('f') {
                self.ui.open_search();
                let text = self.ui.search_text().to_owned();
                if self.search.as_ref().is_some_and(|s| !s.status().active) {
                    self.start_search(&text);
                }
                self.ui_changed();
                return;
            }
        }
        if egui_consumed || !self.has_doc() || modal {
            return;
        }
        if self.history_key(&ev.logical_key) {
            return;
        }

        if ctrl && !ev.repeat {
            if letter('c') {
                self.copy_selection();
                return;
            }
            if letter('a') {
                self.select_all();
                return;
            }
        }
        // Tools: H the hand (the left button pans), V selection (on text it
        // selects), as in other PDF readers.
        if !ctrl && !mods.alt && !ev.repeat && (letter('h') || letter('v')) {
            let hand = letter('h');
            if self.viewer.hand != hand {
                self.viewer.hand = hand;
                log::info!("{} tool", if hand { "hand" } else { "select" });
                self.update_text_cursor();
                self.ui_changed();
            }
            return;
        }
        // Space held: the hand meanwhile. A tap pages on release; held, the
        // key repeats page (unless the left button pans).
        if space && !ctrl {
            if !ev.repeat {
                self.viewer.space_held = true;
                self.viewer.space_used = false;
                self.update_text_cursor();
                self.ui_changed();
            } else if self.pan.is_none() {
                self.viewer.space_used = true;
                if shift {
                    self.vp.page_up(now);
                } else {
                    self.vp.page_down(now);
                }
                self.request_redraw();
            }
            return;
        }
        let line = self.vp.logical(60.0);
        let vp = &mut self.vp;
        if ctrl {
            let zoom_in = matches!(code, Some(KeyCode::Equal | KeyCode::NumpadAdd)) || ch == "+" || ch == "=";
            let zoom_out = matches!(code, Some(KeyCode::Minus | KeyCode::NumpadSubtract)) || ch == "-";
            let fit_page = matches!(code, Some(KeyCode::Digit0 | KeyCode::Numpad0)) || ch == "0";
            let actual = matches!(code, Some(KeyCode::Digit1 | KeyCode::Numpad1)) || ch == "1";
            let fit_width = matches!(code, Some(KeyCode::Digit2 | KeyCode::Numpad2)) || ch == "2";
            // (Ctrl+3 is Fit visible, above; Fit height is in the zoom menu.)
            if zoom_in {
                vp.zoom_by_centre(1.25, now);
            } else if zoom_out {
                vp.zoom_by_centre(1.0 / 1.25, now);
            } else if fit_page {
                vp.fit_page(now);
            } else if actual {
                vp.set_zoom_relative(1.0, true, now);
            } else if fit_width {
                vp.fit_width(now);
            } else if matches!(ev.logical_key, Key::Named(NamedKey::Home)) {
                vp.home(now);
            } else if matches!(ev.logical_key, Key::Named(NamedKey::End)) {
                vp.end(now);
            } else {
                return;
            }
        } else {
            match &ev.logical_key {
                Key::Named(NamedKey::PageDown) => vp.page_down(now),
                Key::Named(NamedKey::PageUp) => vp.page_up(now),
                Key::Named(NamedKey::Home) => vp.home(now),
                Key::Named(NamedKey::End) => vp.end(now),
                Key::Named(NamedKey::ArrowDown) => vp.scroll_smooth(Vec2::new(0.0, line), now),
                Key::Named(NamedKey::ArrowUp) => vp.scroll_smooth(Vec2::new(0.0, -line), now),
                // Sideways when there is something to scroll, else by page.
                Key::Named(NamedKey::ArrowRight) if vp.can_scroll_x() => vp.scroll_smooth(Vec2::new(line, 0.0), now),
                Key::Named(NamedKey::ArrowLeft) if vp.can_scroll_x() => vp.scroll_smooth(Vec2::new(-line, 0.0), now),
                Key::Named(NamedKey::ArrowRight) => vp.next_page(),
                Key::Named(NamedKey::ArrowLeft) => vp.prev_page(),
                _ => return,
            }
        }
        let _ = event_loop;
        self.request_redraw();
    }

    /// Which finished previews the engine reads back: the ones the thumbnail
    /// panel lacks and, while the view is not turned, the ones the disk cache
    /// lacks (it keeps unturned previews only). To be set again after every
    /// `Engine::set_document`, which resets it.
    fn install_capture(&mut self) {
        let Some(g) = &mut self.gfx else { return };
        let for_thumbs = self.thumbs.capture_filter();
        self.cache_wants = None;
        if let Some(p) = &mut self.previews {
            p.set_document(if self.rotation == Rotation::None { self.preview_key.clone() } else { None });
            if p.has_document() {
                self.cache_wants = Some(p.capture_filter());
            }
        }
        let for_cache = self.cache_wants.clone();
        g.engine.set_preview_capture(Some(Arc::new(move |page| {
            for_thumbs(page) || for_cache.as_ref().is_some_and(|f| f(page))
        })));
    }

    /// F5: open the shown file again from disk (changed by another program),
    /// showing the same place, zoom and turn. With unsaved changes,
    /// opening asks first ("Save changes?") and the view starts afresh.
    fn reload(&mut self) {
        let Some(path) = self.doc.as_ref().map(|d| d.path.clone()) else { return };
        if self.edit.saving || !path.is_file() {
            log::warn!("reload: {} is being saved or is gone", path.display());
            return;
        }
        if !self.edit.dirty() {
            let (w, h) = self.vp.size();
            self.edit.reopen_view = Some(crate::edit::ViewSnapshot {
                rotation: self.rotation,
                fit: self.vp.fit(),
                fit_height: self.vp.fits_height(),
                zoom_relative: self.vp.zoom_relative(),
                centre: self.vp.screen_to_doc(Point::new(w * 0.5, h * 0.5)),
                page: self.vp.current_page(),
            });
        }
        log::info!("reload {}", path.display());
        self.open_path(path);
    }

    /// Turn the view a quarter clockwise (`cw`) or counter-clockwise.
    fn rotate_view(&mut self, cw: bool) {
        let rotation = self.rotation.turned(cw);
        self.change_view(rotation, self.page_mode);
    }

    fn set_page_mode(&mut self, mode: PageMode) {
        if mode != self.page_mode {
            self.change_view(self.rotation, mode);
        }
    }

    /// Show the document turned by `new` and laid out as `mode`, keeping the
    /// spot in the middle of the view in the middle. The engine gets a new
    /// source (so no tile of the old view is reused), but the pages it had
    /// interpreted are handed over, so nothing is interpreted again.
    fn change_view(&mut self, new: Rotation, mode: PageMode) {
        let Some(source) = self.source.clone() else { return };
        if !self.has_doc() || self.pending_view.is_some() {
            return;
        }
        let now = now_secs(self.epoch);
        let old = self.rotation;
        // The point in the middle of the view, in its page's own space.
        let anchor = self.vp.layout().and_then(|l| {
            let (w, h) = self.vp.size();
            let (page, p) = l.doc_to_page(self.vp.screen_to_doc(Point::new(w * 0.5, h * 0.5)))?;
            let inner = old.inner_size(l.page_rect(page).size());
            Some((page, old.unmap_point(inner, p), inner))
        });
        let turned = source.turned(new);
        let layout = Arc::new(layout_of(&*turned, mode, self.views.doc.right_to_left));
        self.rotation = new;
        self.page_mode = mode;
        self.source = Some(turned.clone());
        if let Some(g) = &mut self.gfx {
            g.engine.set_document(Some((turned, layout.clone())));
        }
        if new != old {
            // Thumbnails show the turned pages.
            self.thumbs.clear();
            self.thumbs.set_rotation(new.degrees());
        }
        self.install_capture();
        self.search_marks.0 = u64::MAX;
        self.release_handover_at = Some(Instant::now() + Duration::from_secs(5));
        let centre = anchor.map(|(page, p, inner)| layout.page_rect(page).origin() + (new.transform(inner) * p).to_vec2());
        self.vp.relayout(layout, centre, now);
        log::info!("view: turned {}°, {} layout", new.degrees(), mode.name());
        self.ui_changed();
    }

    /// Look for `text` from the page in view on (an empty text clears).
    fn start_search(&mut self, text: &str) {
        let start = self.vp.current_page().unwrap_or(0);
        let options = self.ui.search_options();
        if let Some(s) = &mut self.search {
            s.query_with(text, options, start);
        }
        self.ui_changed();
    }

    /// A result chosen in the list of results.
    fn select_search(&mut self, i: usize) {
        let hit = self.search.as_mut().and_then(|s| s.select(i).cloned());
        if let Some(hit) = hit {
            self.reveal_hit(&hit);
        }
        self.ui_changed();
    }

    /// Hand (`true`) or selection tool.
    fn set_hand(&mut self, hand: bool) {
        if self.viewer.hand != hand {
            self.viewer.hand = hand;
            log::info!("{} tool", if hand { "hand" } else { "select" });
            self.update_text_cursor();
        }
        self.ui_changed();
    }

    /// For printing "Current view only": the page in view and the part of
    /// it that shows, in its own (unturned) page space.
    fn print_view(&self) -> Option<(usize, pdfrust_core::kurbo::Rect)> {
        let layout = self.vp.layout()?;
        let page = self.vp.current_page()?;
        if page >= layout.page_count() {
            return None;
        }
        let (w, h) = self.vp.size();
        let a = self.vp.screen_to_doc(Point::new(0.0, 0.0));
        let b = self.vp.screen_to_doc(Point::new(w, h));
        let pr = layout.page_rect(page);
        let seen = pdfrust_core::kurbo::Rect::from_points(a, b).intersect(pr);
        if seen.width() <= 0.0 || seen.height() <= 0.0 {
            return None;
        }
        let inner = self.rotation.inner_size(pr.size());
        Some((page, self.rotation.unmap_rect(inner, seen - pr.origin().to_vec2())))
    }

    /// Go to the next or previous search result.
    fn step_search(&mut self, forward: bool) {
        let hit = self.search.as_mut().and_then(|s| s.step(forward).cloned());
        if let Some(hit) = hit {
            self.reveal_hit(&hit);
        }
        self.ui_changed();
    }

    fn close_search(&mut self) {
        self.ui.close_search();
        if let Some(s) = &mut self.search {
            s.clear();
        }
        self.ui_changed();
    }

    /// Scroll so that a search result is in view.
    fn reveal_hit(&mut self, hit: &Hit) {
        let (Some(layout), Some(r)) = (self.vp.layout(), hit.first_rect()) else { return };
        if hit.page as usize >= layout.page_count() {
            return;
        }
        let page = layout.page_rect(hit.page as usize);
        let inner = self.rotation.inner_size(page.size());
        let r = self.rotation.map_rect(inner, r) + page.origin().to_vec2();
        self.vp.reveal(r, now_secs(self.epoch));
        self.request_redraw();
    }

    /// The state egui shows, as of now (see `uicache.rs`).
    fn ui_key(&self, target_size: (u32, u32)) -> UiKey {
        let ppp_now = self.egui_ctx.pixels_per_point();
        let thumb_px = if self.ui.paints_scrollbar() {
            // egui paints the thumb: re-run when it moves by a whole pixel
            // (egui snaps filled rectangles to pixels anyway).
            self.egui_frame.as_ref().and_then(|f| f.out.scrollbar.map(|s| s.track)).and_then(|track| {
                let l = ThumbLayout::for_viewport(track, &self.vp)?;
                let r = overlay::rect_px(l.thumb(track, self.vp.scroll().y), ppp_now);
                Some(r.map(|v| v as i32))
            })
        } else {
            None
        };
        UiKey {
            has_doc: matches!(self.status, DocStatus::Ready { .. }),
            page: self.vp.current_page(),
            page_count: self.vp.page_count(),
            zoom_bits: self.vp.zoom_relative().to_bits(),
            fit: self.vp.fit(),
            hovering_file: self.hovering_file,
            panning: self.pan.is_some(),
            hud: self.hud,
            target: target_size,
            ppp_bits: ppp_now.to_bits(),
            thumb_px,
            sidebar: self.ui.sidebar_open(),
            thumbs_gen: if self.ui.sidebar_open() { self.thumbs.generation() } else { 0 },
            toolbar: self.ui.toolbar_visible(),
            search_gen: self.search.as_ref().map_or(0, |s| s.change()),
            text_cursor: self.text_cursor,
            has_selection: self.textsel.as_ref().is_some_and(|t| t.has_selection()),
            rotation: self.rotation.degrees(),
            page_mode: self.page_mode,
            prepress: self.prepress.ui_key(),
            // (The notice that the file changed is part of what egui shows.)
            edit: self.edit_ui_key()
                ^ match self.edit.file_change {
                    None => 0,
                    Some(crate::filewatch::Change::Modified) => 2 << 60,
                    Some(crate::filewatch::Change::Removed) => 3 << 60,
                },
            tabs: self.tabs.ui_key() ^ self.workflow.ui_key(),
            appearance: crate::theme::generation(),
            views: self.views_ui_key() ^ self.ui.chrome_key(),
        }
    }

    /// Interface state changed outside egui (a key): run it again.
    fn ui_changed(&mut self) {
        self.ui_cache.invalidate();
        self.request_redraw();
    }

    /// Ctrl+K: open the command palette, or close it.
    fn palette_toggle(&mut self) {
        self.palette.toggle();
        self.ui_changed();
    }

    /// A command of the palette that is not an interface action: what the
    /// menu entry or the shortcut does (`command_palette.rs` offered it
    /// only when it is available).
    fn palette_run(&mut self, op: crate::command_palette::Op) {
        use crate::command_palette::Op;
        let now = now_secs(self.epoch);
        match op {
            Op::Panel(tab) => {
                self.ui.set_side_tab(tab);
                if !self.ui.sidebar_open() {
                    self.ui.toggle_sidebar();
                }
            }
            Op::Toolbar => self.ui.toggle_toolbar(),
            // As Ctrl+F.
            Op::Find => {
                self.ui.open_search();
                let text = self.ui.search_text().to_owned();
                if self.search.as_ref().is_some_and(|s| !s.status().active) {
                    self.start_search(&text);
                }
            }
            Op::GoToPage => self.ui.focus_page_field(),
            Op::Properties => self.ui.open_properties(),
            Op::Shortcuts => self.ui.open_shortcuts(),
            Op::Settings => {
                if !self.ui.settings.open {
                    self.ui.settings.toggle();
                }
            }
            Op::SignatureDetails => self.ui.signatures.open = true,
            // As Ctrl+Plus / Minus / 0 / 2 / 1.
            Op::ZoomIn => self.vp.zoom_by_centre(1.25, now),
            Op::ZoomOut => self.vp.zoom_by_centre(1.0 / 1.25, now),
            Op::FitPage => self.vp.fit_page(now),
            Op::FitWidth => self.vp.fit_width(now),
            Op::ActualSize => self.vp.set_zoom_relative(1.0, true, now),
            Op::TogglePaged => {
                let paged = !self.vp.paged();
                self.views_set_paged(paged);
            }
            Op::Reading(paper) => {
                let mode = crate::readmode::ReadingMode { paper, ..crate::settings::get().reading };
                self.settings_change(crate::settings::Change::Reading(mode));
            }
            Op::Reflow => {
                if !self.reflow.is_open() {
                    self.reflow_toggle();
                }
            }
            Op::Compare => compare_ui::request_open(),
            Op::ContentEdit => crate::content_tool::request_open(),
            Op::Sign => crate::sign_dialog::request(crate::sign_dialog::Request::Sign { field: None }),
            Op::Timestamp => crate::sign_dialog::request(crate::sign_dialog::Request::Timestamp),
            Op::Ltv => crate::sign_dialog::request(crate::sign_dialog::Request::Ltv),
            Op::Trust => crate::sign_dialog::request(crate::sign_dialog::Request::Trust),
            Op::Updates => crate::updater_ui::open(),
            Op::About => self.ui.open_install_dialog(crate::install::dialogs::Which::About),
            Op::DefaultApp => self.ui.open_install_dialog(crate::install::dialogs::Which::DefaultApp),
        }
        self.ui_changed();
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(g) = &self.gfx {
            let fs = g.window.fullscreen().is_some();
            g.window.set_fullscreen(if fs { None } else { Some(Fullscreen::Borderless(None)) });
        }
    }

    fn apply_ui_actions(&mut self, actions: Vec<UiAction>) {
        // "Go to field" of the signature panel (`forms_app.rs`).
        self.forms_sig_goto();
        // A page tool could not write over the open file: let go of it and
        // let the tool write again, as saving the annotations does
        // (`toolkit.rs`, `edit_app.rs`); if that fails too, open it again.
        if crate::toolkit::take_release_request() {
            self.page_tools.release_documents();
            self.edit_release_document();
            crate::toolkit::document_released();
            self.ui_changed();
        }
        if crate::toolkit::take_reopen() {
            self.reload();
        }
        for a in actions {
            log::debug!("interface action: {a:?}");
            match a {
                UiAction::OpenDialog => self.open_dialog(),
                UiAction::OpenPath(p) => self.open_documents(vec![p], None),
                UiAction::Tab(a) => self.tab_action(a),
                UiAction::ClearRecent => {
                    self.recent.clear();
                    // With the history: the stored recognized text (`ocr_store.rs`).
                    crate::ocr_store::clear();
                    self.ui_changed();
                }
                UiAction::ToggleFullscreen => self.toggle_fullscreen(),
                UiAction::ToggleHud => {
                    self.hud = !self.hud;
                    self.ui_changed();
                }
                UiAction::OpenPalette => self.palette_toggle(),
                UiAction::ReadAloud(start) => self.a11y_read_aloud(start),
                UiAction::Search(text) => self.start_search(&text),
                UiAction::SearchNext => self.step_search(true),
                UiAction::SearchPrev => self.step_search(false),
                UiAction::SearchClosed => self.close_search(),
                UiAction::Copy => self.copy_selection(),
                UiAction::SelectAll => self.select_all(),
                UiAction::Rotate(cw) => self.rotate_view(cw),
                UiAction::SetPageMode(m) => {
                    self.set_page_mode(m);
                    self.ui_changed();
                }
                UiAction::PageTool(tool) => {
                    // They work on the saved file (not on unsaved changes).
                    if self.edit_page_tools_allowed() {
                        self.page_tools.open(tool);
                        // An unlocked document is not asked for again.
                        if let Some(pw) = &self.edit.password {
                            self.page_tools.set_password(pw.as_str());
                        }
                    }
                    self.ui_changed();
                }
                UiAction::Nav(a) => self.nav_action(a),
                UiAction::Prepress(a) => {
                    self.prepress.apply(a);
                    self.ui_changed();
                }
                // Required form fields left empty: a notice first (`forms_app.rs`).
                UiAction::Print => self.request_print(),
                UiAction::Edit(a) => self.edit_action(a),
                UiAction::Settings(c) => self.settings_change(c),
                UiAction::Reload => {
                    if self.has_doc() && !self.modal_open() {
                        self.reload();
                    }
                }
                UiAction::SetHand(hand) => self.set_hand(hand),
                UiAction::SearchSelect(i) => self.select_search(i),
                UiAction::FileNotice(a) => self.edit_file_notice(a),
                UiAction::Extras(a) => self.extras_action(a),
                UiAction::Layers(a) => self.views_layers(a),
                UiAction::FitVisible => self.views_fit_visible(),
                UiAction::SetPaged(on) => self.views_set_paged(on),
                UiAction::Ocr(a) => self.ocr_action(a),
                UiAction::Workflow(a) => self.workflow_action(a),
            }
        }
    }

    // ---------------------------------------------------------------- frame

    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        let t_start = Instant::now();
        let now = now_secs(self.epoch);
        // egui's (or the HUD's) repaint time may pass while frames are drawn
        // back to back, when the event loop never reaches `new_events` with
        // `ResumeTimeReached`.
        if self.egui_repaint_at.is_some_and(|t| t_start >= t) {
            self.egui_repaint_at = None;
            self.ui_cache.invalidate();
        }
        // A lost GPU device is made again before anything is drawn.
        if !self.device_check(event_loop) {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };

        let target_size = match (&g.offscreen, &self.screenshot) {
            (Some(o), _) => (o.width, o.height),
            _ => (g.config.width, g.config.height),
        };
        if self.screenshot.is_none() && (!g.surface_ready || target_size.0 == 0 || target_size.1 == 0) {
            return; // minimised
        }

        // 1. Viewport animation (and the benchmark's constant scroll).
        if let Some(b) = &mut self.bench {
            if let (Some(start), Some(last), Some(zb)) = (b.started, self.last_frame_start, b.zoom.as_mut()) {
                let dt = t_start.duration_since(last).as_secs_f64().min(0.1);
                let half = b.seconds * 0.4;
                let t = now - start;
                if t >= half * 2.0 {
                    if now >= zb.next_turn && zb.turned_at.is_none() {
                        zb.turn_due = true;
                        zb.next_turn = now + 0.5;
                    }
                } else if t < half {
                    if now >= zb.next_notch {
                        // `PDFRUST_BENCH_NOTCH_MS=<ms>`: a fast spin of the
                        // wheel instead of one notch at a time.
                        let gap = std::env::var("PDFRUST_BENCH_NOTCH_MS").ok().and_then(|v| v.parse::<f64>().ok());
                        let inwards = (zb.notches / 6) % 2 == usize::from(gap.is_some()) as u32;
                        self.vp.zoom_by_centre(if inwards { 1.2 } else { 1.0 / 1.2 }, now);
                        zb.notches += 1;
                        // (A pause after each spin.)
                        let pause = gap.is_none() || zb.notches.is_multiple_of(6);
                        zb.next_notch = now + if pause { 0.6 } else { gap.unwrap_or(0.0) / 1000.0 };
                    }
                } else {
                    // One octave per second, in for a quarter of the run, out
                    // for the rest; no animation, like pinch events.
                    let inwards = t < half * 1.5;
                    let factor = (if inwards { dt } else { -dt }).exp2();
                    let centre = Point::new(self.vp.size().0 * 0.5, self.vp.size().1 * 0.5);
                    let z = self.vp.zoom_target() * factor;
                    self.vp.zoom_to(z, centre, false, now);
                }
            } else if let (Some(_), Some(last)) = (b.started, self.last_frame_start) {
                let dt = t_start.duration_since(last).as_secs_f64().min(0.1);
                let (_, (_, y_max)) = self.vp.scroll_range(self.vp.zoom());
                if self.vp.scroll().y >= y_max - 1e-6 {
                    self.vp.home(now);
                } else {
                    self.vp.scroll_immediate(Vec2::new(0.0, b.speed_px * dt), now);
                }
            }
        }
        if self.bench.as_mut().and_then(|b| b.zoom.as_mut()).is_some_and(|zb| std::mem::take(&mut zb.turn_due)) {
            self.rotate_view(true);
            if let Some(zb) = self.bench.as_mut().and_then(|b| b.zoom.as_mut()) {
                zb.turned_at = Some(now);
            }
        }
        // Search results that arrived; the first one is brought into view.
        if let Some(s) = &mut self.search {
            let polled = s.poll();
            if polled.first && self.pending_view.is_none() {
                if let Some(hit) = s.current_hit().cloned() {
                    self.reveal_hit(&hit);
                }
            }
        }
        // News of a print job (none: a `None` check).
        if self.printing.poll() {
            self.ui_cache.invalidate();
        }
        // Text recognition: the shown document, the view, recognized pages.
        self.ocr_frame();
        // Comparing documents, the reflow view (`compare_ui.rs`, `reflow_ui.rs`).
        self.compare_frame();
        self.reflow_frame();
        // The shown file changed on disk (another program saved over it).
        self.edit_poll_file();
        // Attachments, properties, tags, link actions read in the background.
        self.poll_extras();
        // Session, recovery, hand-over, loupe and search workers (`app/workflow.rs`).
        self.workflow_frame(now);
        // Page texts that arrived (the cursor shape may depend on them), and
        // while a selection is dragged past the top or bottom edge, the view
        // follows.
        let mut autoscroll = false;
        if self.textsel.as_mut().is_some_and(|t| t.poll()) {
            self.update_text_cursor();
        }
        self.poll_nav(now);
        if let (true, Some(c)) = (self.textsel.as_ref().is_some_and(|t| t.is_dragging()), self.cursor) {
            let top = self.viewport_origin.1 as f64;
            let bottom = top + self.viewport_size.1 as f64;
            let edge = self.vp.logical(24.0);
            let past = if c.y < top + edge { c.y - (top + edge) } else if c.y > bottom - edge { c.y - (bottom - edge) } else { 0.0 };
            if past != 0.0 {
                let dt = self.last_frame_start.map_or(0.0, |l| t_start.duration_since(l).as_secs_f64().min(0.05));
                let speed = (past * 14.0).clamp(-self.vp.logical(4000.0), self.vp.logical(4000.0));
                self.vp.scroll_immediate(Vec2::new(0.0, speed * dt), now);
                self.drag_selection();
                autoscroll = true;
            }
        }
        // Middle-button autoscroll.
        let dt = self.last_frame_start.map_or(0.0, |l| t_start.duration_since(l).as_secs_f64().min(0.05));
        if self.autoscroll_step(dt, now) {
            autoscroll = true;
        }
        self.vp.update(now);
        // Fit visible's bounds that arrived; the layers tab's rows.
        self.views_frame(now);
        self.views_refresh_panel();
        let edit_geometry = self.edit.active().then(|| {
            self.edit_geometry(
                self.egui_ctx.pixels_per_point(),
                self.egui_frame.as_ref().map_or(egui::Rect::NOTHING, |f| f.out.viewport_rect),
            )
        });
        let ppp_now = self.egui_ctx.pixels_per_point();
        // The loupe, the hidden pointer of a presentation (`app/workflow.rs`).
        let wf_overlay = self.workflow_overlay(ppp_now);
        let key = self.ui_key(target_size);
        // The pointer over the pages: a hand while the left button pans
        // (hand tool, Space held), arrows while autoscrolling.
        let page_cursor = match self.cursor {
            _ if self.viewer.autoscroll.is_some() => Some(egui::CursorIcon::AllScroll),
            Some(c)
                if self.viewer.pans()
                    && (self.viewer.space_held || self.edit.tool == crate::edit::Tool::None)
                    && self.has_doc()
                    && self.pan.is_none()
                    && self.nav.hover.is_none()
                    && self.point_in_viewport(c) =>
            {
                Some(egui::CursorIcon::Grab)
            }
            _ => None,
        };
        let Some(g) = self.gfx.as_mut() else { return };
        if let Some(text) = self.textsel.as_mut().and_then(|t| t.take_copied()) {
            log::debug!("copied {} characters", text.chars().count());
            let text = if cfg!(windows) { text.replace('\n', "\r\n") } else { text };
            // PDFRUST_CLIPBOARD_FILE=path: write there instead (automated
            // checks that must not touch the user's clipboard).
            match std::env::var_os("PDFRUST_CLIPBOARD_FILE").filter(|v| !v.is_empty()) {
                Some(path) => {
                    if let Err(e) = std::fs::write(&path, text) {
                        log::warn!("could not write {}: {e}", std::path::Path::new(&path).display());
                    }
                }
                None => g.egui_state.set_clipboard_text(text),
            }
        }

        // 2. egui, only when something it shows or reacts to may have
        //    changed (see `uicache.rs`); otherwise the last run's primitives
        //    and GPU buffers are drawn again.
        // A screenshot with the HUD shows the numbers of its own frame, not
        // ones up to `HUD_INTERVAL` old.
        let force = self.args.egui_every_frame || (self.screenshot.is_some() && self.hud);
        let reason = self.ui_cache.decide(&key, now, force);
        let mut timing = EguiTiming { ran: reason, ..Default::default() };
        let mut repaint_delay = None;
        let mut ui_actions: Vec<UiAction> = Vec::new();
        if reason.is_some() {
            let t_ui = Instant::now();
            let mut raw = g.egui_state.take_egui_input(&g.window);
            if self.screenshot.is_some() {
                raw.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(target_size.0 as f32 / ppp_now, target_size.1 as f32 / ppp_now),
                ));
                if let Some((x, y)) = self.args.ui_pointer {
                    raw.events.push(egui::Event::PointerMoved(egui::pos2(x, y)));
                }
            }
            let hud_info = self.hud.then(|| HudInfo {
                cpu_avg_ms: self.cpu_times.avg(),
                cpu_max_ms: self.cpu_times.max(),
                interval_avg_ms: self.intervals.avg(),
                interval_max_ms: self.intervals.max(),
                samples: self.cpu_times.len(),
                stats: self.last_stats,
                adapter: &g.adapter_name,
                present_mode: &g.present_mode_name,
                frames_drawn: self.frames_drawn,
                viewport_px: self.viewport_size,
            });
            let mut ui_out = UiOutput::default();
            // The Comments tab's list, only while it shows (`comments_panel.rs`).
            let comments = (self.ui.sidebar_open() && self.ui.side_tab() == crate::nav::SideTab::Comments).then(|| self.edit.comments_view()).flatten();
            let (ui_state, vp) = (&mut self.ui, &mut self.vp);
            let password = &mut self.nav_extra.password;
            let edit = &mut self.edit;
            let input = UiInput {
                status: &self.status,
                hud: hud_info.as_ref(),
                hud_on: self.hud,
                hovering_file: self.hovering_file,
                panning: self.pan.is_some(),
                now,
                recent: self.recent.entries(),
                thumbs: &self.thumbs,
                doc: self.doc.as_ref(),
                search: self.search.as_ref().map(|s| s.status()).unwrap_or_default(),
                search_error: self.search.as_ref().and_then(|s| s.error()),
                search_hits: self.search.as_ref().map_or(&[][..], |s| s.hits()),
                hand: self.viewer.hand,
                info: edit.info.clone(),
                page_unit: edit.doc.as_ref().zip(vp.current_page()).and_then(|(d, p)| d.raw_pdf().pages().get(p).map(|pg| pg.user_unit() as f64)),
                text_cursor: self.text_cursor,
                has_selection: self.textsel.as_ref().is_some_and(|t| t.has_selection()),
                rotation: self.rotation.degrees(),
                page_mode: self.page_mode,
                nav: &self.nav,
                extras: &self.extras,
                signatures: &self.signatures,
                prepress: self.prepress.menu_state(),
                edit: edit.ui_state(self.textsel.as_ref().is_some_and(|t| t.has_selection())),
                tabs: self.tabs.synced(self.doc.as_ref(), &self.status, edit.dirty(), self.extras.display_title.as_deref()),
                layers: self.views.panel(),
                paged: vp.paged(),
                comments,
            };
            let tools = &mut self.page_tools;
            let tools_doc = match (&self.doc, tools.wants_doc() && matches!(self.status, DocStatus::Ready { .. })) {
                (Some(d), true) => {
                    // The view as the page tools see it (organizer, crop
                    // tool, bookmark editor): the top left of the view, the
                    // page the crop tool draws on.
                    let rot = self.rotation;
                    let layout = vp.layout().cloned();
                    let view = layout.as_ref().and_then(|l| {
                        let (page, p) = l.doc_to_page(vp.screen_to_doc(Point::ZERO))?;
                        let q = rot.unmap_point(rot.inner_size(l.page_rect(page).size()), p);
                        Some((page, q.x, q.y))
                    });
                    let ppp = self.egui_ctx.pixels_per_point();
                    let origin = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
                    let page_rect = tools.overlay_page().zip(layout.as_ref()).filter(|(p, l)| *p < l.page_count()).map(|(p, l)| {
                        let (r, s) = (l.page_rect(p), vp.scroll());
                        crate::pagetools::screen_rect([r.x0, r.y0, r.x1, r.y1], vp.zoom(), (s.x, s.y), origin, ppp)
                    });
                    Some(crate::pagetools::DocCtx {
                        path: d.path.clone(),
                        page: vp.current_page().unwrap_or(0),
                        count: vp.page_count(),
                        scene: edit.doc.clone(),
                        view,
                        page_rect,
                        viewport: self.egui_frame.as_ref().map(|f| f.out.viewport_rect),
                        rotation: rot.degrees(),
                        dirty: edit.dirty(),
                    })
                }
                _ => None,
            };
            let prepress = &mut self.prepress;
            let printing = &mut self.printing;
            // Text recognition's progress, hint and dialogs (`ocr_ui.rs`).
            let ocr = &mut self.ocr;
            // The compare view and the reflow view cover the window.
            let (compare, reflow) = (&mut self.compare, &mut self.reflow);
            // The shown document for signing (`sign_dialog.rs`).
            let signing = &mut self.signing;
            let (sign_doc, sign_dirty, sign_page) = (edit.doc.clone(), edit.dirty(), vp.current_page().unwrap_or(0));
            // An encrypted document's password, for signing it (wiped when dropped).
            let sign_password = edit.password.as_ref().filter(|p| !p.is_empty()).map(|p| p.duplicate());
            let sign_hwnd = crate::sign_dialog::window_handle(&g.window);
            // Drawing the signature's place: the page in view on screen.
            let sign_rect = if signing.drawing() {
                let (ppp, origin) = (self.egui_ctx.pixels_per_point(), (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64));
                vp.layout().filter(|l| sign_page < l.page_count()).map(|l| {
                    let (r, s) = (l.page_rect(sign_page), vp.scroll());
                    crate::pagetools::screen_rect([r.x0, r.y0, r.x1, r.y1], vp.zoom(), (s.x, s.y), origin, ppp)
                })
            } else {
                None
            };
            let (sign_viewport, sign_rotation) = (self.egui_frame.as_ref().map(|f| f.out.viewport_rect), self.rotation.degrees());
            // Editing page content (`content_tool.rs`): the page in view on screen.
            let content_tool = &mut self.content_tool;
            let (content_page, content_count) = (vp.current_page().unwrap_or(0), vp.page_count());
            let content_rect = if content_tool.open {
                let (ppp, origin) = (self.egui_ctx.pixels_per_point(), (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64));
                vp.layout().filter(|l| content_page < l.page_count()).map(|l| {
                    let (r, s) = (l.page_rect(content_page), vp.scroll());
                    crate::pagetools::screen_rect([r.x0, r.y0, r.x1, r.y1], vp.zoom(), (s.x, s.y), origin, ppp)
                })
            } else {
                None
            };
            let content_password = edit.password.as_ref().filter(|p| !p.is_empty()).map(|p| p.as_str().to_owned());
            let content_modify = edit.info.security.modify();
            // The keyboard focus ring, the High Contrast offer (`a11y_app.rs`).
            let (a11y_ring, a11y_hc, a11y_reading) = (self.a11y.keyboard, self.a11y.hc.filter(|_| self.a11y.hc_offer), crate::settings::get().reading);
            let mut a11y_hc_answered = false;
            let workflow = &mut self.workflow;
            // The command palette (Ctrl+K) and the command chosen in it.
            let palette = &mut self.palette;
            let palette_was_open = palette.is_open();
            let mut palette_op = None;
            let full = self.egui_ctx.run_ui(raw, |ui| {
                let search_hits = input.search_hits.len();
                ui_out = ui_state.show_with_editor(ui, &input, vp, Some(edit), search_hits, &mut ui_actions);
                tools.show(ui.ctx(), tools_doc.as_ref(), &mut ui_actions);
                if let Some(p) = tools.take_goto() {
                    vp.go_to_page(p);
                }
                let sign_cx = match (input.doc, &sign_doc, matches!(input.status, DocStatus::Ready { .. })) {
                    (Some(d), Some(doc), true) => Some(crate::sign_dialog::SignCtx {
                        path: &d.path,
                        doc,
                        page: sign_page,
                        dirty: sign_dirty,
                        hwnd: sign_hwnd,
                        checked: input.signatures.checked(),
                        page_rect: sign_rect,
                        viewport: sign_viewport,
                        rotation: sign_rotation,
                        password: sign_password.as_ref(),
                    }),
                    _ => None,
                };
                signing.show(ui.ctx(), sign_cx, &mut ui_actions);
                let content_cx = match (input.doc, matches!(input.status, DocStatus::Ready { .. })) {
                    (Some(d), true) => Some(crate::content_tool::ContentCtx {
                        path: &d.path,
                        page: content_page,
                        count: content_count,
                        page_rect: content_rect,
                        viewport: sign_viewport,
                        rotation: sign_rotation,
                        dirty: sign_dirty,
                        modify: content_modify,
                        password: content_password.clone(),
                    }),
                    _ => None,
                };
                crate::content_tool_ui::show(content_tool, ui.ctx(), content_cx.as_ref(), &mut ui_actions);
                password.show(ui.ctx(), &mut ui_actions);
                // (The shown file and its password: print production's fixups
                // write from it; a chosen preflight finding shows its page.)
                prepress.set_file(input.doc.map(|d| d.path.as_path()), sign_password.as_ref());
                prepress.show(ui.ctx(), ui_out.viewport_rect, matches!(input.status, DocStatus::Ready { .. }), &mut ui_actions);
                if let Some(p) = prepress.take_goto() {
                    vp.go_to_page(p);
                }
                // The print panel belongs to the interface like the search bar.
                if let Some(r) = printing.show(ui.ctx(), ui_out.viewport_rect, ui_out.search_bar) {
                    ui_out.search_bar = Some(ui_out.search_bar.map_or(r, |s| s.union(r)));
                }
                compare.show(ui.ctx());
                reflow.show(ui.ctx());
                if let Some(r) = ocr.show(ui.ctx(), ui_out.viewport_rect, &mut ui_actions) {
                    ui_out.search_bar = Some(ui_out.search_bar.map_or(r, |s| s.union(r)));
                }
                // "This file was changed by another program", also over the page area.
                if let (Some(change), DocStatus::Ready { .. }) = (edit.file_change, input.status) {
                    // (A foreground area: the pointer over it goes to egui,
                    // see `point_in_viewport`.)
                    let (_, answer) = crate::filewatch::notice(ui.ctx(), ui_out.viewport_rect, change, edit.dirty());
                    if let Some(a) = answer {
                        ui_actions.push(UiAction::FileNotice(a));
                    }
                }
                if let Some(g) = &edit_geometry {
                    let mut g = g.clone();
                    g.viewport = ui_out.viewport_rect;
                    let covers = crate::editui::show(ui.ctx(), edit, &g, &mut ui_actions);
                    let k = ui.ctx().pixels_per_point() as f64;
                    edit.covers = covers.iter().map(|r| [r.min.x as f64 * k, r.min.y as f64 * k, r.max.x as f64 * k, r.max.y as f64 * k]).collect();
                } else {
                    edit.covers.clear();
                }
                if let Some(c) = page_cursor {
                    ui.ctx().set_cursor_icon(c);
                }
                if let Some(sys) = &a11y_hc {
                    let (mode, answered) = crate::a11y::hc_notice(ui.ctx(), ui_out.viewport_rect, sys, a11y_reading);
                    if let Some(m) = mode {
                        ui_actions.push(UiAction::Settings(crate::settings::Change::Reading(m)));
                    }
                    a11y_hc_answered |= answered;
                }
                if a11y_ring {
                    crate::a11y::paint_focus_ring(ui.ctx());
                }
                workflow.show(ui.ctx(), ui_out.viewport_rect, &wf_overlay, now);
                // Over everything: the palette runs only what is available
                // as the menus see it (the same actions they send).
                if palette.is_open() {
                    match palette.show(ui.ctx(), &crate::command_palette::Avail::from_input(&input)) {
                        Some(crate::command_palette::Run::Act(a)) => ui_actions.push(a),
                        Some(crate::command_palette::Run::Do(op)) => palette_op = Some(op),
                        None => {}
                    }
                }
            });
            // Closed in this run (a command chosen, a click outside) after it
            // was drawn: once more without it.
            if palette_was_open && !self.palette.is_open() {
                self.ui_changed();
            }
            // The wheel over the content tool's layer scrolls the view.
            if let Some((dx, dy)) = crate::content_tool::take_scroll() {
                let k = self.egui_ctx.pixels_per_point() as f64;
                self.vp.scroll_immediate(Vec2::new(-f64::from(dx) * k, -f64::from(dy) * k), now);
            }
            #[allow(unused_mut)]
            let mut platform_output = full.platform_output;
            // With a screen reader: the pages in view join egui's tree.
            #[cfg(feature = "a11y")]
            if let Some(u) = platform_output.accesskit_update.as_mut() {
                self.a11y_augment(u);
            }
            if a11y_hc_answered {
                self.a11y.hc_offer = false;
            }
            let g = self.gfx.as_mut().unwrap();
            g.egui_state.handle_platform_output_with_event_loop(&g.window, event_loop, platform_output);
            let t_tess = Instant::now();
            timing.ui_ms = (t_tess - t_ui).as_secs_f64() * 1000.0;

            // egui texture uploads are applied right away so an early return
            // below (surface timeout etc.) never loses them; frees are
            // deferred until after a frame has actually been painted.
            let mut textures_delta = full.textures_delta;
            for (id, deltas) in &textures_delta.set {
                for delta in deltas {
                    g.egui_renderer.update_texture(&g.gpu.device, &g.gpu.queue, *id, delta);
                }
            }
            self.pending_free.extend(textures_delta.free.iter().copied());
            textures_delta.clear();
            let ppp = full.pixels_per_point;
            let prims = self.egui_ctx.tessellate(full.shapes, ppp);
            timing.tess_ms = t_tess.elapsed().as_secs_f64() * 1000.0;
            // Not uploaded yet: if this frame returns early (no surface
            // texture), the next frame uploads these before drawing them.
            self.egui_frame = Some(EguiFrame { prims, ppp, out: ui_out, uploaded: false });
            self.ui_cache.ran(key.clone(), now);
            let delay = full.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
            if delay.is_zero() {
                // egui wants another pass right away.
                self.ui_cache.invalidate();
            }
            repaint_delay = Some(delay);
            if let Some(op) = palette_op {
                self.palette_run(op);
            }
        }
        if !ui_actions.is_empty() {
            self.apply_ui_actions(ui_actions);
        }
        // What the workflow windows asked for (`app/workflow.rs`).
        self.workflow_after_ui();
        // "Current view only" prints what is in view as of now.
        let view = if self.has_doc() { self.print_view() } else { None };
        self.printing.set_view(view);
        if self.printing.take_start() {
            // A field being filled in is printed as typed.
            self.edit_finish_typing();
            let page = self.vp.current_page().unwrap_or(0);
            if let Some(g) = &self.gfx {
                self.printing.start(&g.gpu, &g.window, page);
            }
        }
        let Some(ef) = self.egui_frame.as_ref() else { return };
        let ppp = ef.ppp;
        let ui_out = ef.out;
        self.overlay_px = ui_out.search_bar.map(|r| {
            let p = ppp as f64;
            [r.min.x as f64 * p, r.min.y as f64 * p, r.max.x as f64 * p, r.max.y as f64 * p]
        });

        // 3. Page area in physical pixels, then the view for the engine.
        let r = ui_out.viewport_rect;
        let x0 = (r.min.x * ppp).round().clamp(0.0, target_size.0 as f32) as u32;
        let y0 = (r.min.y * ppp).round().clamp(0.0, target_size.1 as f32) as u32;
        let x1 = (r.max.x * ppp).round().clamp(x0 as f32, target_size.0 as f32) as u32;
        let y1 = (r.max.y * ppp).round().clamp(y0 as f32, target_size.1 as f32) as u32;
        self.viewport_origin = (x0, y0);
        self.viewport_size = ((x1 - x0).max(1), (y1 - y0).max(1));
        self.vp.set_size(self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        if self.pending_view.is_some() {
            let remembered = self.extras_remembered();
            self.apply_pending_view(now);
            // The document's own first view, layout and panel (`app/extras.rs`).
            self.extras_open_view(remembered, now);
        }
        self.edit_demo_step();
        self.edit_script_step();
        if self.search_on_view && self.pending_view.is_none() {
            self.search_on_view = false;
            let text = self.ui.search_text().to_owned();
            self.start_search(&text);
        }
        // The key of egui's last run was taken before it: what its actions
        // and the new page area changed since (the sidebar or toolbar
        // toggled: the fit zoom %, the thumb) needs another run, and a frame
        // to make it, or the toolbar shows the old zoom until the next input.
        let ui_stale = self.ui_cache.is_stale(&self.ui_key(target_size));
        if ui_stale {
            self.ui_cache.invalidate();
        }
        self.viewer.hbar = self.hbar_now();
        if self.viewer.hbar.is_none() {
            self.viewer.hbar_grab = None;
            self.viewer.hbar_hover = false;
        }
        let view = self.vp.view_state(self.viewport_origin, now);
        let mut edit_quads = Vec::new();
        self.edit_quads(&mut edit_quads);
        self.hbar_quads(&mut edit_quads);
        self.autoscroll_quads(&mut edit_quads);
        self.workflow_quads(&mut edit_quads);
        // The focused link's ring; the pages for a screen reader (`a11y_app.rs`).
        self.a11y_frame(&view, &mut edit_quads);
        let g = self.gfx.as_mut().unwrap();
        if let Some(p) = &mut self.previews {
            // Stored previews in, captured ones out (messages only; the
            // cache thread does the disk I/O).
            let center = self.vp.current_page();
            if self.pending_view.is_none() && self.rotation == Rotation::None && p.has_document() && p.needs_requests_around(center) {
                if let (Some(cur), n) = (center, self.vp.page_count()) {
                    let lo = cur.saturating_sub(STORED_PREVIEW_RADIUS);
                    let hi = (cur + STORED_PREVIEW_RADIUS + 1).min(n);
                    let mut pages: Vec<u32> = (lo..hi).map(|i| i as u32).collect();
                    pages.sort_by_key(|&i| (i as i64 - cur as i64).unsigned_abs());
                    let engine = &g.engine;
                    p.request(pages, |i| engine.preview_size_of(i));
                }
            }
            for s in p.take_loaded() {
                self.thumbs.add(&self.egui_ctx, s.page, s.width, s.height, &s.rgba);
                g.engine.seed_preview(s.page, s.width, s.height, s.rgba);
            }
        }
        self.thumbs.poll(&self.egui_ctx);
        for px in g.engine.take_preview_pixels() {
            self.thumbs.add(&self.egui_ctx, px.page, px.width, px.height, &px.rgba);
            if let (Some(p), Some(wants)) = (&mut self.previews, &self.cache_wants) {
                if wants(px.page) {
                    p.store(px.page, px.width, px.height, px.rgba);
                }
            }
        }
        let stats = g.engine.prepare(&view);
        self.last_stats = stats;
        // After a turn: once the new orientation is on screen, the page
        // contents handed over to it that it did not ask for are freed.
        if let Some(at) = self.release_handover_at {
            if view_ready(&stats) || Instant::now() >= at {
                if let Some(s) = &self.source {
                    s.release_handover();
                }
                self.release_handover_at = None;
            }
        }

        // Drawn without egui, from the viewport as it is now: the search
        // results on the pages in view, then the scrollbar (track, thumb and
        // the marks of the results along it). The state behind them (the
        // page texts wanted, print production's frame) is kept up to date
        // whether or not the quad pipeline exists; without it (no
        // immediates, `--egui-every-frame`) the same quads go through egui's
        // renderer, and egui paints the scrollbar itself.
        let mut quads = std::mem::take(&mut self.quad_buf);
        quads.clear();
        let has_quads = g.quads.is_some();
        let layout = self.vp.layout();
        let selecting = self.textsel.as_ref().is_some_and(|t| t.is_dragging());
        if let (Some(t), Some(layout)) = (&mut self.textsel, layout) {
            // The text of the pages in view, once the view is at rest (and
            // while a drag selection scrolls the view).
            if input::wants_page_text(view.zooming, view.velocity.hypot(), selecting) {
                t.want(visible_pages(layout, &view));
            }
            if t.has_selection() {
                selection_quads(&mut quads, t, layout, &view, self.rotation);
            }
        }
        if let (Some(s), Some(layout)) = (&self.search, layout) {
            highlight_quads(&mut quads, s.hits(), s.current(), layout, &view, self.rotation);
            if self.search_marks.0 != s.change() {
                self.search_marks = (s.change(), result_marks(s.hits(), layout, self.rotation));
            }
        }
        // Print production: box outlines, measurement, output preview, and
        // the info dialog's gathering.
        if let Some(layout) = layout {
            self.prepress.frame(&view, layout, self.rotation, ppp, &mut quads);
        }
        // Page by page: the neighbours of the shown row are covered.
        views::paged_masks(&mut quads, &self.vp, &view);
        quads.append(&mut edit_quads);
        // Quads over egui (fallback only: over the scrollbar egui paints).
        let mut over = Vec::new();
        if let Some(sb) = ui_out.scrollbar {
            if has_quads {
                quads.push(Quad { rect: overlay::rect_px(sb.panel, ppp), color: overlay::color(ui::SCROLLBAR_BG), radius: 0.0 });
                if let Some(l) = ThumbLayout::for_viewport(sb.track, &self.vp) {
                    quads.push(Quad {
                        rect: overlay::rect_px(l.thumb(sb.track, self.vp.scroll().y), ppp),
                        color: overlay::color(sb.thumb_color),
                        // egui adds 0.4 pt to rounded corners when tessellating.
                        radius: (ui::THUMB_RADIUS + 0.4) * ppp,
                    });
                }
            }
            if self.search.as_ref().is_some_and(|s| !s.hits().is_empty()) {
                let marks = if has_quads { &mut quads } else { &mut over };
                for &f in &self.search_marks.1 {
                    let y = sb.track.top() + f * sb.track.height();
                    let r = egui::Rect::from_min_max(egui::pos2(sb.track.left() + 2.0, y - 1.0), egui::pos2(sb.track.right() - 2.0, y + 1.0));
                    marks.push(Quad { rect: overlay::rect_px(r, ppp), color: MARK_COLOR, radius: 0.0 });
                }
            }
        }
        // Without the quad pipeline: the quads as egui meshes, drawn under
        // (page overlays) and over (scrollbar marks) the interface.
        let fallback = (!has_quads && !(quads.is_empty() && over.is_empty()))
            .then(|| (self.egui_ctx.tessellate(overlay::shapes(&quads, ppp), ppp), self.egui_ctx.tessellate(overlay::shapes(&over, ppp), ppp)));
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [target_size.0, target_size.1], pixels_per_point: ppp };
        self.prepress.prepare(&g.gpu.device, &g.gpu.queue, g.config.format);
        let t_prepared = Instant::now();

        // 4. Acquire the target as late as possible (it may wait for vsync).
        let surface_tex = if g.offscreen.is_some() {
            None
        } else {
            match g.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t) => Some((t, false)),
                wgpu::CurrentSurfaceTexture::Suboptimal(t) => Some((t, true)),
                wgpu::CurrentSurfaceTexture::Timeout => {
                    g.window.request_redraw();
                    return;
                }
                wgpu::CurrentSurfaceTexture::Occluded => return,
                wgpu::CurrentSurfaceTexture::Outdated => {
                    configure_surface(g);
                    g.window.request_redraw();
                    return;
                }
                wgpu::CurrentSurfaceTexture::Lost => {
                    log::warn!("surface lost, recreating");
                    match g.gpu.instance.create_surface(g.window.clone()) {
                        Ok(s) => g.surface = s,
                        Err(e) => log::error!("cannot recreate surface: {e}"),
                    }
                    configure_surface(g);
                    g.window.request_redraw();
                    return;
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    log::error!("surface validation error");
                    return;
                }
            }
        };
        let t_acquired = Instant::now();
        self.last_acquire_ms = (t_acquired - t_prepared).as_secs_f64() * 1000.0;
        let surface_view = surface_tex
            .as_ref()
            .map(|(t, _)| t.texture.create_view(&wgpu::TextureViewDescriptor::default()));
        let target_view = match (&surface_view, &g.offscreen) {
            (Some(v), _) => v,
            (None, Some(o)) => &o.view,
            (None, None) => return,
        };

        // 5. One render pass: clear, pages, scrollbar, egui.
        let device = &g.gpu.device;
        let queue = &g.gpu.queue;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust frame") });
        let ef = self.egui_frame.as_mut().unwrap();
        let mut cmds = Vec::new();
        // Fallback overlays: egui's buffers hold them with the interface this
        // frame (so the next frame without them uploads the interface again).
        let combined: Option<Vec<egui::ClippedPrimitive>> =
            fallback.map(|(under, over)| under.into_iter().chain(ef.prims.iter().cloned()).chain(over).collect());
        if let Some(prims) = &combined {
            let t = Instant::now();
            cmds = g.egui_renderer.update_buffers(device, queue, &mut encoder, prims, &screen);
            timing.upload_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
            ef.uploaded = false;
        } else if !ef.uploaded {
            let t = Instant::now();
            cmds = g.egui_renderer.update_buffers(device, queue, &mut encoder, &ef.prims, &screen);
            timing.upload_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
            ef.uploaded = true;
        }
        // Presentation: on black (`app/workflow.rs`).
        let bg = if self.workflow.presenting() { [0.0, 0.0, 0.0, 1.0] } else { crate::theme::canvas_clear() };
        let black_screen = self.workflow.black();
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pdfrust main pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: bg[0] as f64,
                                g: bg[1] as f64,
                                b: bg[2] as f64,
                                a: bg[3] as f64,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            if !black_screen {
                g.engine.render(&mut pass);
            }
            self.prepress.draw(&mut pass, target_size);
            // The engine leaves its viewport/scissor set; the quads and egui
            // set their own. Scrollbar under egui (tooltips may cover it).
            if let Some(qp) = &g.quads {
                qp.draw(&mut pass, target_size, &quads);
            }
            let t = Instant::now();
            g.egui_renderer.render(&mut pass, combined.as_deref().unwrap_or(&ef.prims[..]), &screen);
            timing.render_ms = t.elapsed().as_secs_f64() * 1000.0;
        }
        cmds.push(encoder.finish());
        queue.submit(cmds);
        self.quad_buf = quads;
        let mut reconfigure = false;
        if let Some((tex, suboptimal)) = surface_tex {
            g.window.pre_present_notify();
            let t_present = Instant::now();
            g.gpu.queue.present(tex);
            self.last_present_ms = t_present.elapsed().as_secs_f64() * 1000.0;
            if self.frames_drawn == 0 {
                log::info!("first frame on screen");
                pdfrust_render::memlog::mark("first frame", Some(&g.gpu.device));
                startup::started();
            }
            reconfigure = suboptimal;
        } else {
            let _ = device.poll(wgpu::PollType::Poll);
        }
        for id in self.pending_free.drain(..) {
            g.egui_renderer.free_texture(&id);
        }
        if reconfigure {
            configure_surface(g);
        }

        // 6. Bookkeeping.
        let t_end = Instant::now();
        let cpu_ms = (t_prepared - t_start + (t_end - t_acquired)).as_secs_f64() * 1000.0;
        let interval_ms = self.last_frame_start.map(|l| (t_start - l).as_secs_f64() * 1000.0);
        self.last_frame_start = Some(t_start);
        self.cpu_times.push(cpu_ms as f32);
        if let Some(i) = interval_ms.filter(|&i| i < 250.0) {
            self.intervals.push(i as f32);
        }
        self.frames_drawn += 1;
        if self.args.log_frames {
            eprintln!(
                "frame {} t={:.3}s cpu={:.2}ms missing={} pending={} draft={} stale={} anim={} egui={} ui={:.3} tess={:.3} upload={} render={:.3}",
                self.frames_drawn,
                now,
                cpu_ms,
                stats.missing_tiles,
                stats.pending_jobs,
                stats.draft_pages,
                stats.stale_tiles,
                self.vp.is_animating(now),
                timing.ran.map_or("skip".to_string(), |r| format!("{r:?}")),
                timing.ui_ms,
                timing.tess_ms,
                timing.upload_ms.map_or("-".to_string(), |v| format!("{v:.3}")),
                timing.render_ms,
            );
        }
        self.log_milestones(&stats, t_end);

        // 7. What drives the next frame.
        let mut again = self.vp.is_animating(now_secs(self.epoch)) || stats.animating || autoscroll || ui_stale || self.prepress.wants_frame();
        match repaint_delay {
            // egui did not run: its last request still stands.
            None => {
                // A skipped frame may leave the HUD's numbers behind; make
                // sure it is refreshed even if no other frame follows.
                if let Some(due) = self.ui_cache.hud_refresh_at(&key) {
                    let at = self.epoch + Duration::from_secs_f64(due);
                    self.egui_repaint_at = Some(self.egui_repaint_at.map_or(at, |t| t.min(at)));
                }
            }
            Some(d) if d.is_zero() => {
                again = true;
                self.egui_repaint_at = None;
            }
            Some(d) => self.egui_repaint_at = egui_wake_at(d, t_end),
        }
        let repaint_delay = repaint_delay.unwrap_or(Duration::MAX);
        if self.args.log_frames {
            eprintln!(
                "  next: repaint_delay={:?} vp_anim={} engine_anim={}",
                repaint_delay,
                self.vp.is_animating(now_secs(self.epoch)),
                stats.animating
            );
        }
        if self.bench.is_some() {
            again = true;
            self.bench_frame(now, cpu_ms, interval_ms, stats, timing, event_loop);
        }
        if self.screenshot.is_some() {
            self.screenshot_frame(stats, event_loop);
        } else if again {
            self.gfx.as_ref().unwrap().window.request_redraw();
        }
    }

    /// Log when the view of the current document was first fully drawn
    /// (possibly from drafts) and when it was first ready (refined), as
    /// times since the window opened and since the document was shown.
    fn log_milestones(&mut self, stats: &FrameStats, now: Instant) {
        if self.pending_view.is_some() {
            return;
        }
        let Some(t) = &mut self.timeline else { return };
        let since = |a: Option<Instant>| a.map_or(0.0, |a| (now - a).as_secs_f64() * 1000.0);
        let win = since(self.window_opened);
        let doc = since(Some(t.shown_at));
        if !t.first_content && stats.visible_tiles > 0 && (stats.missing_previews == 0 || stats.missing_tiles == 0) {
            t.first_content = true;
            log::info!(
                "first frame with a preview on every visible page: {win:.0} ms after window open, {doc:.0} ms after the document was shown ({} stored previews)",
                stats.seeded_previews
            );
        }
        if !t.first_complete && stats.visible_tiles > 0 && stats.missing_tiles == 0 {
            t.first_complete = true;
            log::info!(
                "first complete frame: {win:.0} ms after window open, {doc:.0} ms after the document was shown \
                 ({} draft pages, {} stale tiles)",
                stats.draft_pages,
                stats.stale_tiles
            );
        }
        if !t.ready && stats.visible_tiles > 0 && view_ready(stats) {
            t.ready = true;
            log::info!("view ready (no draft, no stale tiles): {win:.0} ms after window open, {doc:.0} ms after the document was shown");
            pdfrust_render::memlog::mark("view ready", self.gfx.as_ref().map(|g| &g.gpu.device));
        }
    }

    fn screenshot_frame(&mut self, stats: FrameStats, event_loop: &ActiveEventLoop) {
        let now = now_secs(self.epoch);
        let animating = self.vp.is_animating(now);
        let wake = self.wake_pending.load(Ordering::Acquire);
        let busy = self.nav_busy();
        // `--tab-script` steps, an `--instance-test` hand-over still to come.
        let busy = busy || self.tabs_busy();
        // Print production work (output preview, info dialog) still running.
        let prepress_busy = self.prepress.busy();
        let Some(s) = &mut self.screenshot else { return };
        let timed_out = Instant::now() >= s.deadline;
        if s.phase == ShotPhase::Settling {
            s.frames_in_phase += 1;
            let ready = view_ready(&stats) && !animating && !wake && !prepress_busy;
            if ready && s.frames_in_phase >= 3 && self.pending_view.is_none() {
                s.ready_frames += 1;
            } else {
                s.ready_frames = 0;
            }
        }
        // With the thumbnail panel open, give the previews just rendered time
        // to be read back and turned into thumbnails (a frame is ~4 ms here).
        let settle = if self.ui.sidebar_open() { 100 } else { 2 };
        // A search has to have gone through the whole document.
        let searching = self.search.as_ref().is_some_and(|s| s.status().running);
        // And the signature check, whose bar changes the page area.
        let searching = searching || self.signatures.busy();
        // (And an `--edit-script` has to have run.)
        let searching = searching || !self.edit.script.is_empty() || self.edit.saving || matches!(self.status, DocStatus::Loading { .. });
        let done = s.phase == ShotPhase::Settling && s.ready_frames >= settle && !searching && !busy;
        if !done && !timed_out {
            return;
        }
        let out = s.out.clone();
        let g = self.gfx.as_ref().unwrap();
        let saved = g.offscreen.as_ref().unwrap().save_png(&g.gpu.device, &g.gpu.queue, &out);
        let cpu = self.cpu_times.clone();
        println!("screenshot: {}", out.display());
        println!("status: {}{}", status_line(&self.status), if done { "" } else { " (view not ready)" });
        println!(
            "frames: {}  cpu frame avg {:.2} ms  max {:.2} ms (last {})",
            self.frames_drawn,
            cpu.avg(),
            cpu.max(),
            cpu.len()
        );
        println!("view: zoom {:.1}%  page {}", self.vp.zoom_relative() * 100.0, self.vp.current_page().map_or(0, |p| p + 1));
        print_stats(&stats);
        let rs = g.engine.raster_stats();
        println!(
            "raster: tiles {}  previews {}  pieces {}  gpu jobs {}  gpu {:.0} ms total / {:.1} max  tile max {:.0} ms  page loads {}  encodes {} in {:.0} ms  dropped {}",
            rs.tiles,
            rs.previews,
            rs.pieces,
            rs.gpu_jobs,
            rs.gpu_ms_total,
            rs.gpu_ms_max,
            rs.tile_ms_max,
            rs.page_loads,
            rs.encodes,
            rs.encode_ms_total,
            rs.dropped
        );
        pdfrust_render::memlog::mark("screenshot taken", Some(&g.gpu.device));
        pdfrust_render::memlog::hold();
        self.exit_code = match (&saved, &self.status) {
            (Err(e), _) => {
                eprintln!("error: {e}");
                1
            }
            _ if !done => {
                eprintln!("error: timed out after {} ms waiting for the engine (phase {:?})", self.args.max_wait_ms, s.phase);
                3
            }
            (Ok(()), DocStatus::Error { message, .. }) => {
                eprintln!("error: document failed to open: {message}");
                2
            }
            _ => 0,
        };
        self.exiting = true;
        event_loop.exit();
    }

    fn bench_frame(
        &mut self,
        now: f64,
        cpu_ms: f64,
        interval_ms: Option<f64>,
        stats: FrameStats,
        egui: EguiTiming,
        event_loop: &ActiveEventLoop,
    ) {
        let refresh_ms = self.gfx.as_ref().map_or(1000.0 / 60.0, |g| g.refresh_ms);
        let ready = self.has_doc() && self.pending_view.is_none();
        let failed = matches!(self.status, DocStatus::Error { .. });
        let speed = self.vp.logical(4000.0);
        let view_settled = view_ready(&stats) && !self.vp.is_animating(now) && !self.wake_pending.load(Ordering::Acquire);
        let max_wait = self.args.max_wait_ms as f64 / 1000.0;
        let acquire_ms = self.last_acquire_ms;
        let present_ms = self.last_present_ms;
        let Some(b) = &mut self.bench else { return };
        if failed {
            if let DocStatus::Error { message, .. } = &self.status {
                eprintln!("error: document failed to open: {message}");
            }
            self.exit_code = 2;
            event_loop.exit();
            return;
        }
        if !ready {
            return;
        }
        // Wait for the initial view to be ready (drafts refined, nothing
        // missing) so the timed run measures scrolling, not page loading.
        if b.waited.is_none() {
            let since = *b.wait_started.get_or_insert(now);
            let timed_out = now - since >= max_wait;
            if !view_settled && !timed_out {
                return;
            }
            b.waited = Some((now - since, timed_out));
            if timed_out {
                eprintln!(
                    "warning: initial view not ready after {} ms (missing {}, pending {}, draft {}, stale {}); scrolling anyway",
                    self.args.max_wait_ms, stats.missing_tiles, stats.pending_jobs, stats.draft_pages, stats.stale_tiles
                );
            }
        }
        match (b.warmup_until, b.started) {
            (None, _) => b.warmup_until = Some(now + 0.5),
            (Some(w), None) if now >= w => {
                b.started = Some(now);
                b.speed_px = speed;
            }
            (Some(_), None) => {}
            (Some(_), Some(start)) => {
                if let Some(i) = interval_ms {
                    b.intervals.push(i);
                }
                b.cpu.push(cpu_ms);
                b.acquire.push(acquire_ms);
                b.present.push(present_ms);
                b.last_stats = stats;
                b.max_missing = b.max_missing.max(stats.missing_tiles);
                b.max_draft = b.max_draft.max(stats.draft_pages);
                b.max_stale = b.max_stale.max(stats.stale_tiles);
                let seconds = b.seconds;
                if let Some(zb) = &mut b.zoom {
                    if let Some(t0) = zb.turned_at {
                        // At least one frame of the turned view was made.
                        if now > t0 && stats.missing_tiles == 0 && stats.missing_previews == 0 && stats.stale_tiles == 0 {
                            zb.turn_lag.push((now - t0) * 1000.0);
                            zb.turned_at = None;
                        }
                    }
                    // The turns (the last fifth of the run) are timed above;
                    // the view also counts as zooming for a moment after one.
                    let zooming = stats.zoom_stretch > 0.0 && now - start < seconds * 0.8;
                    if zooming {
                        let list = if now - start < seconds * 0.4 { &mut zb.stretch_notch } else { &mut zb.stretch_pinch };
                        list.push(stats.zoom_stretch as f64);
                        zb.timeline.push((now - start, 0.0, stats.zoom_stretch as f64));
                        zb.settled_at = None;
                    } else {
                        if zb.was_zooming {
                            zb.settled_at = Some(now);
                        }
                        if let (Some(t0), 0) = (zb.settled_at, stats.missing_tiles) {
                            zb.sharp_lag.push((now - t0) * 1000.0);
                            zb.settled_at = None;
                        }
                    }
                    zb.was_zooming = zooming;
                }
                if egui.ran.is_some() {
                    b.egui_runs += 1;
                    b.egui_ui.push(egui.ui_ms);
                    b.egui_tess.push(egui.tess_ms);
                }
                if let Some(u) = egui.upload_ms {
                    b.egui_upload.push(u);
                }
                b.egui_render.push(egui.render_ms);
                if now - start >= b.seconds {
                    let iv = summarize(&b.intervals);
                    let cpu = summarize(&b.cpu);
                    let acq = summarize(&b.acquire);
                    let pre = summarize(&b.present);
                    let over = b.intervals.iter().filter(|&&i| i > 2.0 * refresh_ms).count();
                    let (waited, wait_timed_out) = b.waited.unwrap_or((0.0, false));
                    println!(
                        "initial view ready after {:.0} ms{}",
                        waited * 1000.0,
                        if wait_timed_out { " (timed out, not ready)" } else { "" }
                    );
                    println!(
                        "bench-scroll: {:.1} s at {:.0} px/s, {} frames, refresh {:.2} ms",
                        b.seconds, b.speed_px, iv.count, refresh_ms
                    );
                    println!(
                        "frame interval: avg {:.2} ms  p50 {:.2}  p99 {:.2}  max {:.2}",
                        iv.avg, iv.p50, iv.p99, iv.max
                    );
                    println!(
                        "cpu frame time: avg {:.2} ms  p50 {:.2}  p99 {:.2}  max {:.2}",
                        cpu.avg, cpu.p50, cpu.p99, cpu.max
                    );
                    println!(
                        "surface acquire wait: avg {:.2} ms  p50 {:.2}  p99 {:.2}  max {:.2}",
                        acq.avg, acq.p50, acq.p99, acq.max
                    );
                    println!(
                        "present call: avg {:.2} ms  p50 {:.2}  p99 {:.2}  max {:.2}",
                        pre.avg, pre.p50, pre.p99, pre.max
                    );
                    println!("frames over 2x refresh ({:.2} ms): {over}", 2.0 * refresh_ms);
                    if let Some(zb) = &b.zoom {
                        let (n, p, lag) = (summarize(&zb.stretch_notch), summarize(&zb.stretch_pinch), summarize(&zb.sharp_lag));
                        println!("bench-zoom: {} wheel notches, then a continuous zoom", zb.notches);
                        println!(
                            "stretch of the sharpest layer while zooming (1 = sharp), wheel: {} frames  avg {:.3}  p50 {:.3}  p99 {:.3}  max {:.3}",
                            n.count, n.avg, n.p50, n.p99, n.max
                        );
                        println!(
                            "stretch of the sharpest layer while zooming (1 = sharp), continuous: {} frames  avg {:.3}  p50 {:.3}  p99 {:.3}  max {:.3}",
                            p.count, p.avg, p.p50, p.p99, p.max
                        );
                        println!(
                            "time to a sharp view after a zoom ends: {} zooms  avg {:.1} ms  p50 {:.1}  max {:.1}",
                            lag.count, lag.avg, lag.p50, lag.max
                        );
                        if std::env::var_os("PDFRUST_BENCH_TIMELINE").is_some() {
                            // Worst and mean stretch per half second.
                            let mut i = 0;
                            while i < zb.timeline.len() {
                                let bucket = (zb.timeline[i].0 * 2.0).floor();
                                let mut j = i;
                                let (mut worst, mut sum) = (0.0_f64, 0.0);
                                while j < zb.timeline.len() && (zb.timeline[j].0 * 2.0).floor() == bucket {
                                    worst = worst.max(zb.timeline[j].2);
                                    sum += zb.timeline[j].2;
                                    j += 1;
                                }
                                println!("  t {:5.1} s: {} frames  mean {:.3}  worst {:.3}", bucket * 0.5, j - i, sum / (j - i) as f64, worst);
                                i = j;
                            }
                        }
                        let turn = summarize(&zb.turn_lag);
                        println!(
                            "time to a sharp view after a quarter turn: {} turns  avg {:.1} ms  p50 {:.1}  max {:.1}",
                            turn.count, turn.avg, turn.p50, turn.max
                        );
                    }
                    let frames = b.cpu.len();
                    let line = |name: &str, s: Summary| {
                        println!(
                            "egui {name}: {} of {frames} frames  avg {:.3} ms  p99 {:.3}  max {:.3}  (per frame {:.4} ms)",
                            s.count,
                            s.avg,
                            s.p99,
                            s.max,
                            s.avg * s.count as f64 / frames.max(1) as f64
                        )
                    };
                    println!("egui ran on {} of {frames} frames", b.egui_runs);
                    line("run_ui", summarize(&b.egui_ui));
                    line("tessellate", summarize(&b.egui_tess));
                    line("update_buffers", summarize(&b.egui_upload));
                    line("render", summarize(&b.egui_render));
                    println!(
                        "max missing tiles during run: {}  max draft pages: {}  max stale tiles: {}",
                        b.max_missing, b.max_draft, b.max_stale
                    );
                    print_stats(&b.last_stats);
                    if wait_timed_out {
                        self.exit_code = 3;
                    }
                    event_loop.exit();
                }
            }
        }
    }
}

fn status_line(s: &DocStatus) -> String {
    match s {
        DocStatus::Empty => "empty".into(),
        DocStatus::Loading { name } => format!("loading {name}"),
        DocStatus::Ready { name } => format!("ready {name}"),
        DocStatus::Error { name, message } => format!("error {name}: {message}"),
    }
}

fn print_stats(s: &FrameStats) {
    println!(
        "frame stats: visible_tiles {}  missing_tiles {}  pending_jobs {}  draft_pages {}  stale_tiles {}  vram {:.1} MB  page_cache {:.1} MB  mapped_cache {:.1} MB  last_tile {:.2} ms  animating {}",
        s.visible_tiles,
        s.missing_tiles,
        s.pending_jobs,
        s.draft_pages,
        s.stale_tiles,
        s.vram_bytes as f64 / 1048576.0,
        s.page_cache_bytes as f64 / 1048576.0,
        s.mapped_cache_bytes as f64 / 1048576.0,
        s.last_tile_ms,
        s.animating
    );
}

impl App {
    /// Close the window, unless a tab has unsaved changes (then "Save
    /// changes?" asks first, the shown tab's or else another's).
    fn close_window(&mut self, event_loop: &ActiveEventLoop) {
        // (Unsaved page organizer or bookmark edits: apply or cancel first.)
        if self.page_tools.guard_close() {
            self.ui_changed();
            return;
        }
        if self.tabs_close_requested() || self.edit_close_requested() {
            return;
        }
        crate::toolkit::clean_temp();
        self.remember_position();
        // The session; this run's recovery records go (`app/workflow.rs`).
        self.workflow_exit();
        event_loop.exit();
    }
}

/// egui's repaint requests this long or longer are not kept: the next input
/// runs it anyway (a request waits a few minutes at most:
/// `updater_ui::MAX_WAIT`).
pub(crate) const EGUI_WAIT_LIMIT: Duration = Duration::from_secs(3600);

/// When the window wakes by itself for egui (step 7 of `frame`): `delay`
/// after the end of the frame (`t_end`) in which egui asked for it, unless
/// it is [`EGUI_WAIT_LIMIT`] or more. The event loop waits until then
/// (`about_to_wait`) and [`egui_timer_due`] runs egui at that time.
fn egui_wake_at(delay: Duration, t_end: Instant) -> Option<Instant> {
    (delay < EGUI_WAIT_LIMIT).then(|| t_end + delay)
}

/// The window woke at the time egui asked for (`new_events`): egui runs.
fn egui_timer_due(at: Option<Instant>, now: Instant) -> bool {
    at.is_some_and(|t| now >= t)
}

/// After this long without input or new tiles the render engine gives
/// back what the view does not use (`EngineConfig::idle_trim`);
/// `PDFRUST_IDLE_TRIM_MS=<ms>` (0: never): measurement override.
const IDLE_TRIM: Duration = Duration::from_secs(20);

/// The render engine's configuration on this machine: cache budgets fitted
/// to its memory (`Gpu::fit_budgets`), the idle trim on.
fn engine_config(gpu: &Gpu) -> EngineConfig {
    let idle = std::env::var("PDFRUST_IDLE_TRIM_MS").ok().and_then(|v| v.parse::<u64>().ok()).map_or(IDLE_TRIM, Duration::from_millis);
    EngineConfig { idle_trim: Some(idle).filter(|d| !d.is_zero()), ..gpu.fit_budgets(EngineConfig::default()) }
}

fn configure_surface(g: &mut Gfx) {
    let size = g.window.inner_size();
    if size.width == 0 || size.height == 0 {
        g.surface_ready = false;
        return;
    }
    g.config.width = size.width;
    g.config.height = size.height;
    g.surface.configure(&g.gpu.device, &g.config);
    g.surface_ready = true;
}

impl ApplicationHandler<AppEvent> for App {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // egui's own timer (a tooltip, the update schedule): run egui, not
        // only draw the cached interface again.
        if let StartCause::ResumeTimeReached { .. } = cause {
            if egui_timer_due(self.egui_repaint_at, Instant::now()) {
                self.egui_repaint_at = None;
                self.ui_cache.invalidate();
                self.request_redraw();
            }
            // The engine's idle trim runs in its next `prepare`.
            if self.gfx.as_ref().and_then(|g| g.engine.idle_deadline()).is_some_and(|t| Instant::now() >= t) {
                self.request_redraw();
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        if let Err(e) = self.init(event_loop) {
            log::error!("{e}");
            if self.screenshot.is_some() || self.bench.is_some() {
                eprintln!("error: {e}");
            }
            startup::report(&e);
            self.exit_code = 1;
            event_loop.exit();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Wake => {
                if self.args.log_frames {
                    eprintln!("  event: wake");
                }
                self.wake_pending.store(false, Ordering::Release);
                if self.signatures.poll() {
                    self.ui_cache.invalidate();
                }
                self.request_redraw();
            }
            AppEvent::Loaded(r) => self.on_loaded(*r),
            AppEvent::PageTools => self.ui_changed(),
            AppEvent::Edit(e) => self.edit_event(*e),
            AppEvent::Open(r) => self.tabs_open_request(*r),
            AppEvent::Dialog(path) => {
                self.dialog_open = false;
                if let Some(p) = path {
                    self.open_documents(vec![p], None);
                }
            }
            #[cfg(feature = "a11y")]
            AppEvent::AccessKit(e) => self.a11y_event(e),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if self.gfx.is_none() {
            return;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            // Not an input for egui (it would answer "repaint" and loop).
            self.frame(event_loop);
            return;
        }
        let was_in_page = self.cursor_in_viewport().is_some();
        // No document: the page area holds egui's start screen / error card.
        let page_is_egui = !self.has_doc();
        let g = self.gfx.as_mut().unwrap();
        let resp = g.egui_state.on_window_event(&g.window, &event);
        // Pointer moves and wheel events inside a document's page area do
        // not change anything egui shows (they stay queued for its next run).
        let needs_egui = resp.repaint
            && match &event {
                WindowEvent::CursorMoved { position, .. } => pointer_event_needs_egui(
                    page_is_egui,
                    was_in_page,
                    self.point_in_viewport(Point::new(position.x, position.y)),
                    self.egui_ctx.egui_is_using_pointer(),
                ),
                WindowEvent::MouseWheel { .. } => {
                    pointer_event_needs_egui(page_is_egui, was_in_page, was_in_page, self.egui_ctx.egui_is_using_pointer())
                }
                _ => true,
            };
        if self.args.log_frames {
            eprintln!("  event: {event:?} repaint={} egui={needs_egui}", resp.repaint);
        }
        if needs_egui {
            self.ui_cache.invalidate();
            self.request_redraw();
        }
        // Keyboard or pointer, who has the keyboard, High Contrast (`a11y_app.rs`).
        self.a11y_window_event(&event);
        match event {
            WindowEvent::CloseRequested => {
                // A print job running: the user is asked first; the close
                // goes on once it was cancelled (`about_to_wait`).
                if self.printing.close_requested() {
                    self.ui_changed();
                    return;
                }
                self.close_window(event_loop);
            }
            WindowEvent::Resized(size) => {
                if self.screenshot.is_none() {
                    configure_surface(self.gfx.as_mut().unwrap());
                }
                if size.width == 0 || size.height == 0 {
                    // Minimized: nothing is seen until it is restored.
                    self.gfx.as_mut().unwrap().engine.trim();
                }
                self.request_redraw();
            }
            WindowEvent::Occluded(true) => self.gfx.as_mut().unwrap().engine.trim(),
            WindowEvent::Moved(_) => self.sync_display_icc(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.vp.set_scale_factor(scale_factor);
                // NoZoom annotations: their nominal size on this display.
                self.views_sync();
                self.sync_display_icc();
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(Point::new(position.x, position.y)),
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(button, state),
            WindowEvent::PinchGesture { delta, .. } => {
                if let Some(a) = self.cursor_in_viewport() {
                    let now = now_secs(self.epoch);
                    self.vp.zoom_to(self.vp.zoom_target() * input::pinch_factor(delta), a, false, now);
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event_loop, &event, resp.consumed),
            WindowEvent::HoveredFile(_) => {
                self.hovering_file = true;
                self.request_redraw();
            }
            WindowEvent::HoveredFileCancelled => {
                self.hovering_file = false;
                self.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                self.hovering_file = false;
                // Opened with the other files of the drop (`about_to_wait`).
                self.tabs.dropped.push(path);
                self.request_redraw();
            }
            WindowEvent::ThemeChanged(t) => self.system_theme_changed(t),
            WindowEvent::Focused(true) => {
                // Back in front: look for a new version now (`updater_ui.rs`),
                // which needs an egui run.
                crate::updater_ui::window_came_to_front();
                self.ui_changed();
            }
            WindowEvent::Focused(false) => {
                self.pan = None;
                self.modifiers = ModifiersState::empty();
                // Keys and buttons released elsewhere never arrive.
                self.viewer.space_held = false;
                self.viewer.hbar_grab = None;
                self.viewer.autoscroll = None;
                self.viewer.middle_press = None;
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tabs_open_dropped();
        // The user chose to cancel printing and close, and the job ended.
        if self.printing.take_close_confirmed() {
            self.close_window(event_loop);
        }
        // The Setup wizard started the installed copy: this one closes as
        // by its close button (a print job or unsaved changes are still
        // asked about).
        if crate::install::dialogs::take_exit_request() {
            if self.printing.close_requested() {
                self.ui_changed();
            } else {
                self.close_window(event_loop);
            }
        }
        if self.edit_wants_exit() {
            self.remember_position();
            self.workflow_exit();
            self.exiting = true;
            event_loop.exit();
            return;
        }
        if let Some(q) = self.quit_at {
            if Instant::now() >= q {
                if !self.exiting {
                    println!("frames drawn: {}", self.frames_drawn);
                }
                self.exiting = true;
                event_loop.exit();
                return;
            }
        }
        if self.exiting {
            return;
        }
        if self.screenshot.is_some() && self.gfx.is_some() {
            // Offscreen: no vsync, so pace ourselves; wake events cut in.
            self.frame(event_loop);
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(4)));
            return;
        }
        let deadline = match (self.egui_repaint_at, self.quit_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // (One that passed without a frame, e.g. while minimized, waits for
        // the next frame: no wake-up loop.)
        let idle_trim = self.gfx.as_ref().and_then(|g| g.engine.idle_deadline()).filter(|&t| t > Instant::now());
        let deadline = match (deadline, idle_trim) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        event_loop.set_control_flow(match deadline {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A delay egui asks for (a tooltip, the update schedule's few
    /// seconds) wakes the idle window and then runs egui: the update
    /// notice of an automatic check appears without any input.
    #[test]
    fn egui_timers_wake_the_window_and_run_egui() {
        let t = Instant::now();
        let secs = Duration::from_secs;
        let at = egui_wake_at(secs(4), t);
        assert_eq!(at, Some(t + secs(4)));
        assert!(!egui_timer_due(at, t + secs(3)), "not before");
        assert!(egui_timer_due(at, t + secs(4)) && egui_timer_due(at, t + secs(5)));
        assert!(!egui_timer_due(None, t + secs(5)), "nothing asked for");
        // "No request" (egui's Duration::MAX) and very long ones are not kept.
        assert_eq!(egui_wake_at(Duration::MAX, t), None);
        assert_eq!(egui_wake_at(EGUI_WAIT_LIMIT, t), None);
        assert!(egui_wake_at(EGUI_WAIT_LIMIT - secs(1), t).is_some());
    }
}
