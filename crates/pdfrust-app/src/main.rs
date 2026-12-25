//! `pdfrust` – the application shell: window, input, viewport physics, egui
//! UI, HUD and the `--screenshot` / `--bench-scroll` automation modes.

// A Windows application: no console window opens with it. The output of the
// command-line modes (`--screenshot`, `--bench-scroll`, `--help`, the log)
// still arrives: redirected to a file or pipe through the inherited handles,
// and otherwise in the console it was started from (see `attach_console`).
#![windows_subsystem = "windows"]

// Screen readers, keyboard navigation, High Contrast, interface size
// (`a11y.rs`; the pages' content `a11y_doc.rs`; the app's side `a11y_app.rs`).
mod a11y;
mod a11y_doc;
mod a11y_speech;
mod app;
mod args;
mod capture;
// The command palette (Ctrl+K): any command found by typing its name.
mod command_palette;
mod display_icc;
mod docinfo;
// Document information: attachments, properties, destinations, tags,
// typed link actions, open behaviour (`docextras.rs`).
mod attachments_panel;
mod destinations_panel;
mod docextras;
mod docextras_text;
mod docextras_ui;
mod link_actions;
mod open_behavior;
mod properties;
mod tags_panel;
mod docview;
mod fitvisible;
mod layers_panel;
mod readmode;
// Comparing documents (File → Compare documents…, `app/compare_ui.rs`) and
// the reflow reading view (View → Reflow, `app/reflow_ui.rs`).
mod compare_worker;
mod reflow;
mod edit;
mod editui;
// Interactive forms (data exchange, flatten, XFA, the form designer),
// applying redactions and removing hidden information.
mod forms;
mod forms_ui;
mod redact_ui;
mod sanitize_ui;
// The annotation tools: tool logic, properties, stamps and signatures, the
// page's menu, the Comments panel, icons and texts.
mod annot_icons;
mod annot_props;
mod annot_text;
mod annot_tools;
mod comments_panel;
mod context_menu;
mod stamps;
// Organizing pages: the organizer, crop and page boxes, stamps, create and
// export, the bookmark editor (opened from `pagetools.rs`).
mod bookmark_editor;
mod create_export;
mod organizer;
mod organizer_view;
mod page_boxes;
mod stamp_dialog;
// Editing page content in place (text, images, drawings).
mod content_tool;
mod content_tool_ui;
mod toolkit;
mod security_ui;
mod protect_dialog;
mod optimize_dialog;
mod pdfa_dialog;
#[allow(dead_code)] // until the app offers Reload (see filewatch.rs)
mod filewatch;
mod icons;
mod install;
mod instance;
mod l10n;
mod loader;
mod motion;
// Digital signatures: the side panel, signing, trust settings, the network
// transport (`signatures.rs` checks them).
mod net;
mod sig_panel;
mod sign_dialog;
mod trust_settings;
// The signed update check (off by default; inert unless configured).
mod updater;
mod updater_ui;
// Offline ECDSA P-256 license verification and dialog (zero network calls).
mod nav;
// Text recognition (OCR): recognized text in search and selection, the
// job logic, the threads, stored results, the interface.
mod ocr_job;
mod ocr_store;
mod ocr_text;
mod ocr_ui;
mod ocr_worker;
mod overlay;
mod pagetools;
mod file_undo;
mod password;
mod prepress;
mod previews;
mod print;
mod recent;
// Viewer workflow: session restore, crash recovery, presentation, view
// tools, search scopes (`app/workflow.rs` is the window side).
mod present;
mod recovery;
mod search_scope;
mod session;
mod viewtools;
mod workflow;
mod search;
mod settings;
mod signatures;
mod startup;
mod stats;
mod tabbar;
mod textsel;
mod theme;
mod thumbs;
mod ui;
mod uicache;
mod viewport;

pub use app::AppEvent;

/// Started from a console without redirection: write to that console. (A
/// Windows application has no output handles then; started from Explorer
/// there is no console to attach to and nothing happens.)
#[cfg(windows)]
fn attach_console() {
    extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn AttachConsole(process: u32) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: plain Win32 calls without pointers.
    unsafe {
        let usable = |h: isize| h != 0 && h != -1;
        if !usable(GetStdHandle(STD_OUTPUT_HANDLE)) && !usable(GetStdHandle(STD_ERROR_HANDLE)) {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_console() {}

fn main() {
    attach_console();
    // `--install`, `--uninstall`: no window, no log (see install/mod.rs).
    if let Some(code) = install::command_line() {
        std::process::exit(code);
    }
    // `--apply-update`: a staged program update putting itself in place (no
    // window); a normal start after an update deletes the staged copy in the
    // background (see updater.rs).
    if let Some(code) = updater::command_line() {
        std::process::exit(code);
    }
    // `--print-test DIR` / `--print-to PRINTER`: the print pipeline, no window.
    if let Some(code) = print::cli::run_if_requested(&std::env::args().skip(1).collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    let args = match args::Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            if e.is_empty() {
                print!("{}", args::USAGE);
                std::process::exit(0);
            }
            eprintln!("error: {e}\n\n{}", args::USAGE);
            std::process::exit(64);
        }
    };
    // Velor already runs: the documents open as tabs there (`instance.rs`).
    let server = match instance::startup(&args) {
        instance::Startup::Exit(code) => std::process::exit(code),
        instance::Startup::Run(server) => server,
    };
    let automated = args.screenshot.is_some() || args.bench_scroll.is_some() || args.quit_after.is_some();
    // Language and palette first: every message from here on uses them.
    settings::init(!automated || args.use_settings, args.lang, args.theme);
    startup::set_history_off(args.no_history || !settings::get().remember_recent);
    startup::init(!automated);
    if !automated {
        // Before the first window: the taskbar groups by it.
        startup::set_app_id();
    }

    // The graphics device takes the longest: begun before anything else.
    let early_gpu = startup::begin_gpu(args.backend);

    let event_loop = match winit::event_loop::EventLoop::<AppEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            log::error!("cannot create event loop: {e}");
            startup::report(&l10n::Text::fill(l10n::common::T::ErrWindowSystem, &[&e]));
            std::process::exit(1);
        }
    };
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
    if let Some(s) = server {
        let proxy = event_loop.create_proxy();
        s.spawn(move |r| proxy.send_event(AppEvent::Open(Box::new(r))).is_ok());
    }
    let mut app = app::App::new(args, event_loop.create_proxy(), early_gpu);
    if let Err(e) = event_loop.run_app(&mut app) {
        log::error!("event loop: {e}");
        startup::report(&l10n::Text::fill(l10n::common::T::ErrWindowStopped, &[&e]));
        std::process::exit(1);
    }
    let code = app.exit_code;
    drop(app);
    std::process::exit(code);
}
