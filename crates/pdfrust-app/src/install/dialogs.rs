//! The installer's part of the interface: the first-run Setup wizard, three
//! main menu entries ("Install Velor…" only when the program does not run
//! from its install folder, "Make default PDF app…", "About Velor") and
//! their dialogs. About also shows the copyright line and opens the texts
//! compiled into the program (`legal.rs`): the open-source licenses and the
//! license agreement, read-only, with nothing to accept.
//!
//! The Setup wizard opens by itself when a copy that is not installed (one
//! just downloaded) starts interactively without a document (see
//! [`setup_wanted`]). The interface language is picked right there (and in
//! the Install dialog), at once and for good; one click installs. "Run
//! without installing" keeps the copy portable and is remembered
//! (`setup_dismissed` in `settings.txt`), as is an installation made from
//! it; the main menu keeps offering "Install Velor…". After installing,
//! both dialogs offer the Settings page for the default PDF app and to start
//! the installed copy, which closes this one (see [`take_exit_request`]).
//!
//! Costs nothing until used: what the menu shows is worked out the first
//! time it is opened, and the dialogs read the installation's state only
//! when they open. Installing runs on a thread of its own; while it runs
//! the dialog asks egui for a repaint every 50 ms to see it finish.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use egui::{Align, Button, Color32, CornerRadius, Frame, Id, Layout, Margin, RichText, Sense, Stroke, Vec2};

use super::text::{self, fill};
use super::{about, legal, Installed, Options, ShellExt, Status};
use crate::l10n::{Lang, Text};
use crate::theme::{ACCENT, ACCENT_FILL, ACCENT_SOFT, DANGER, FIELD_BG, FIELD_EDGE, GOOD, ON_ACCENT_FILL, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::updater::CheckMode;

/// Width of the dialogs' content.
const WIDTH: f32 = 460.0;
/// Width of the text views' content (100 monospaced columns and a margin).
const TEXT_WIDTH: f32 = 780.0;
/// The height of the dialogs' buttons (that of `toolkit::primary`), so that
/// buttons side by side line up.
const BUTTON_H: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// The first-run wizard: install, or run without installing.
    Setup,
    Install,
    DefaultApp,
    About,
    /// About's "Open-source licenses": the third-party notices in full.
    Notices,
    /// About's "License": Velor's license in the interface language.
    Eula,
}

impl Which {
    /// Names for `--dialog`.
    pub fn from_name(s: &str) -> Option<Which> {
        match s {
            "setup" => Some(Which::Setup),
            "install" => Some(Which::Install),
            "default-app" => Some(Which::DefaultApp),
            "about" => Some(Which::About),
            "notices" => Some(Which::Notices),
            "eula" => Some(Which::Eula),
            _ => None,
        }
    }

    /// The text a text view shows.
    fn doc(self) -> Option<legal::Doc> {
        match self {
            Which::Notices => Some(legal::Doc::Notices),
            Which::Eula => Some(legal::Doc::Eula),
            _ => None,
        }
    }

    fn installs(self) -> bool {
        matches!(self, Which::Setup | Which::Install)
    }
}

// ------------------------------------------------------- when Setup opens

/// What decides whether the Setup wizard opens at start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SetupCheck {
    /// `--screenshot`, `--bench-scroll`, `--quit-after`.
    pub automated: bool,
    /// Documents on the command line (opened from Explorer, "Open with"):
    /// reading is never held up by a question.
    pub has_files: bool,
    /// `--dialog …` asked for a dialog.
    pub explicit_dialog: bool,
    /// `--no-history` (or `PDFRUST_NO_HISTORY`): a run that leaves no
    /// traces, which could not keep the answer either.
    pub no_history: bool,
    /// The program runs from its install folder (or there is none).
    pub running_installed: bool,
    /// The wizard was answered before (`settings.txt`).
    pub dismissed: bool,
}

/// Whether the Setup wizard opens: an interactive start of a copy that is
/// not installed, without documents, not answered before.
pub fn should_show_setup(c: &SetupCheck) -> bool {
    !(c.automated || c.has_files || c.explicit_dialog || c.no_history || c.running_installed || c.dismissed)
}

/// Whether this start opens the Setup wizard (Windows only; never in unit
/// tests unless `PDFRUST_INSTALL_TEST_ROOT` is set). The installation is
/// looked at only when nothing else says no.
pub fn setup_wanted(args: &crate::args::Args) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if cfg!(test) && !set(super::TEST_ROOT_VAR) {
        return false;
    }
    let mut c = SetupCheck {
        automated: args.screenshot.is_some() || args.bench_scroll.is_some() || args.quit_after.is_some(),
        has_files: args.files().next().is_some(),
        explicit_dialog: args.dialog.is_some(),
        no_history: args.no_history || set("PDFRUST_NO_HISTORY"),
        running_installed: false,
        dismissed: crate::settings::get().setup_dismissed,
    };
    if !should_show_setup(&c) {
        return false;
    }
    // Without the install locations there is nothing to offer.
    c.running_installed = super::Layout::current().map_or(true, |l| super::running_from(&l));
    should_show_setup(&c)
}

/// "Launch installed Velor" started the installed copy: this one closes.
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether the application should close now (asked once; the window closes
/// as by its close button, so unsaved changes are still asked about).
pub fn take_exit_request() -> bool {
    EXIT_REQUESTED.swap(false, Ordering::Relaxed)
}

/// The wizard's "Check for updates automatically" over the current mode:
/// ticked is "Automatically"; not ticked takes automatic checks back to "on
/// request" and leaves any other choice as it is.
fn update_mode(auto: bool, current: CheckMode) -> CheckMode {
    match (auto, current) {
        (true, _) => CheckMode::Automatic,
        (false, CheckMode::Automatic) => CheckMode::OnRequest,
        (false, m) => m,
    }
}

/// Whether "Check for updates automatically" starts ticked: as the setting
/// is, and in the first-run Setup wizard also over the default "never", so
/// a new copy finds its updates by itself (not over a "never" the user
/// chose; the box can be unticked right there, and Settings has the rest).
fn auto_ticked(p: &crate::updater::Prefs, setup: bool) -> bool {
    p.mode == CheckMode::Automatic || (setup && p.mode == CheckMode::Never && !p.chosen)
}

// ------------------------------------------------------------------ state

enum Stage {
    Ask,
    Working(JoinHandle<Result<Installed, String>>),
    Done(Result<Installed, String>),
}

/// What the install dialogs show (a copy of the stage: drawing it may
/// change `self`).
enum View {
    Ask,
    Working,
    Done(Installed),
    Failed(String),
}

/// What a click in a dialog asks for.
enum Action {
    None,
    Close,
    Switch(Which),
    Install,
    /// "Run without installing": the wizard is not offered again.
    Portable,
    OpenSettings,
    /// The default apps page, from the "installed" view (which stays open).
    MakeDefault,
    /// Start the installed program, then close this copy.
    Launch(PathBuf),
    OpenLog(PathBuf),
    /// A text view's "Open as text file".
    OpenText(legal::Doc),
}

pub struct Dialogs {
    open: Option<Which>,
    stage: Stage,
    desktop: bool,
    /// The Explorer shell extension (opt-in; an update starts from the
    /// installed choice).
    shell_extension: bool,
    /// Its DLL is next to this program or already installed (the option is
    /// offered only then).
    shell_available: bool,
    /// This build has an update source (the option is offered only then).
    updates_offered: bool,
    /// "Check for updates automatically".
    auto_updates: bool,
    /// The default apps page was opened from the "installed" view.
    settings_opened: bool,
    /// The install locations, once needed.
    layout: Option<Result<super::Layout, String>>,
    /// The running program is not the installed one (menu offers Install).
    offer_install: Option<bool>,
    /// Read when a dialog opens.
    status: Status,
    running: Vec<u32>,
    error: Option<String>,
}

impl Default for Dialogs {
    fn default() -> Self {
        Self::new()
    }
}

impl Dialogs {
    pub fn new() -> Self {
        Dialogs {
            open: None,
            stage: Stage::Ask,
            desktop: false,
            shell_extension: false,
            shell_available: false,
            updates_offered: false,
            auto_updates: false,
            settings_opened: false,
            layout: None,
            offer_install: None,
            status: Status::default(),
            running: Vec::new(),
            error: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn layout(&mut self) -> Result<&super::Layout, String> {
        self.layout.get_or_insert_with(super::Layout::current).as_ref().map_err(|e| e.clone())
    }

    fn offers_install(&mut self) -> bool {
        if let Some(o) = self.offer_install {
            return o;
        }
        let o = self.layout().is_ok_and(|l| !super::running_from(l));
        self.offer_install = Some(o);
        o
    }

    pub fn open(&mut self, which: Which) {
        let (status, running, shell_available) = match self.layout() {
            Ok(l) if which.installs() => {
                let dll = std::env::current_exe().is_ok_and(|me| super::shell_dll_available(l, &me));
                (super::status(l), super::running_copies(l), dll)
            }
            Ok(l) => (super::status(l), Vec::new(), false),
            Err(_) => (Status::default(), Vec::new(), false),
        };
        self.status = status;
        if which.installs() && !matches!(self.stage, Stage::Working(_)) {
            self.running = running;
            self.stage = Stage::Ask;
            self.shell_extension = self.status.shell_extension;
            self.shell_available = shell_available;
            self.updates_offered = crate::updater::configured();
            // (A build without an update source offers nothing and changes nothing.)
            self.auto_updates = self.updates_offered && auto_ticked(&crate::settings::get().updates, which == Which::Setup);
            self.settings_opened = false;
        }
        self.error = None;
        self.open = Some(which);
    }

    /// The installer's entries of the main menu.
    pub fn menu(&mut self, ui: &mut egui::Ui) {
        if self.offers_install() && item(ui, text::MENU_INSTALL.get()) {
            self.open(Which::Install);
        }
        if item(ui, text::MENU_DEFAULT_APP.get()) {
            self.open(Which::DefaultApp);
        }
        if item(ui, text::MENU_ABOUT.get()) {
            self.open(Which::About);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let Some(which) = self.open else { return };
        if let Some(doc) = which.doc() {
            return self.show_text(ctx, doc);
        }
        if let Stage::Working(h) = &self.stage {
            if h.is_finished() {
                let Stage::Working(h) = std::mem::replace(&mut self.stage, Stage::Ask) else { unreachable!() };
                self.stage = Stage::Done(h.join().unwrap_or_else(|_| Err(text::INSTALLER_STOPPED.get().to_owned())));
                if matches!(self.stage, Stage::Done(Ok(_))) {
                    // Installed: this copy, started again, does not ask
                    // again (the menu still offers "Install Velor…").
                    crate::settings::mark_setup_dismissed();
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        // The body scrolls when the window is short (or the interface is
        // scaled up to 125-200 %), so the buttons are never cut off.
        let width = crate::toolkit::dialog_width(ctx, WIDTH);
        let max_h = (ctx.content_rect().height() - 160.0).clamp(240.0, 620.0);
        let r = egui::Modal::new(Id::unique("pdfrust-install-dialog")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            crate::toolkit::scroll(ui, "install-scroll", max_h, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                match which {
                    Which::Setup | Which::Install => self.install_body(ui, which),
                    Which::DefaultApp => self.default_app_body(ui),
                    Which::About => self.about_body(ui),
                    Which::Notices | Which::Eula => Action::None,
                }
            })
        });
        let working = matches!(self.stage, Stage::Working(_));
        let action = if r.should_close() && !working { Action::Close } else { r.inner };
        match action {
            Action::None => {}
            Action::Close => {
                // Closing the wizard before installing (Esc, a click
                // outside) is "Run without installing" too.
                if which == Which::Setup && matches!(self.stage, Stage::Ask) {
                    self.apply_update_choice();
                    crate::settings::mark_setup_dismissed();
                }
                self.close(ctx);
            }
            Action::Portable => {
                self.apply_update_choice();
                crate::settings::mark_setup_dismissed();
                self.close(ctx);
            }
            Action::Switch(w) => self.open(w),
            Action::Install => self.start_install(),
            Action::OpenSettings => match self.layout().and_then(|l| super::open_default_apps(l)) {
                Ok(()) => self.close(ctx),
                Err(e) => self.error = Some(fill(text::DEFAULT_FAILED.get(), &[&e])),
            },
            Action::MakeDefault => match self.layout().and_then(|l| super::open_default_apps(l)) {
                Ok(()) => {
                    self.settings_opened = true;
                    self.error = None;
                }
                Err(e) => self.error = Some(fill(text::DEFAULT_FAILED.get(), &[&e])),
            },
            Action::Launch(exe) => match super::launch(&exe) {
                Ok(()) => {
                    log::info!("started {}; closing this copy", exe.display());
                    EXIT_REQUESTED.store(true, Ordering::Relaxed);
                    self.close(ctx);
                }
                Err(e) => self.error = Some(fill(text::LAUNCH_FAILED.get(), &[&e])),
            },
            Action::OpenLog(log) => {
                let dir = log.parent().map(|d| d.to_owned()).unwrap_or_default();
                if let Err(e) = super::reveal(Some(&log), &dir) {
                    self.error = Some(e);
                }
            }
            Action::OpenText(doc) => self.open_text(doc),
        }
    }

    fn open_text(&mut self, doc: legal::Doc) {
        if let Err(e) = legal::open_copy(doc) {
            self.error = Some(fill(text::OPEN_TEXT_FAILED.get(), &[&e]));
        }
    }

    /// About's full texts (the third-party notices, the license): a wider
    /// dialog around a scrolling view of the text; "Back" returns to About.
    fn show_text(&mut self, ctx: &egui::Context, doc: legal::Doc) {
        let width = crate::toolkit::dialog_width(ctx, TEXT_WIDTH);
        let text_h = (ctx.content_rect().height() - 250.0).clamp(160.0, 900.0);
        let (heading, intro) = match doc {
            legal::Doc::Notices => (text::NOTICES_TITLE, text::NOTICES_INTRO),
            legal::Doc::Eula => (text::EULA_TITLE, text::EULA_INTRO),
        };
        let r = egui::Modal::new(Id::unique("pdfrust-legal-text")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            title(ui, heading.get());
            para(ui, intro.get());
            ui.add_space(4.0);
            legal::view(ui, doc, text_h);
            if let Some(e) = &self.error {
                error(ui, e);
            }
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), BUTTON_H + 2.0), Layout::right_to_left(Align::Center), |ui| {
                if ui.add(Button::new(text::CLOSE.get()).min_size(Vec2::new(0.0, BUTTON_H))).clicked() {
                    return Action::Close;
                }
                if ui.add(Button::new(text::BACK.get()).min_size(Vec2::new(0.0, BUTTON_H))).clicked() {
                    return Action::Switch(Which::About);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if ui.add(Button::new(text::OPEN_AS_TEXT.get()).min_size(Vec2::new(0.0, BUTTON_H))).clicked() {
                        Action::OpenText(doc)
                    } else {
                        Action::None
                    }
                })
                .inner
            })
            .inner
        });
        match if r.should_close() { Action::Close } else { r.inner } {
            Action::Close => self.close(ctx),
            Action::Switch(w) => self.open(w),
            Action::OpenText(doc) => self.open_text(doc),
            _ => {}
        }
    }

    /// The wizard's "Check for updates automatically", once answered
    /// (installed, or run without installing): seen and left or changed,
    /// it is the user's choice from now on.
    fn apply_update_choice(&self) {
        if !self.updates_offered {
            return;
        }
        let p = crate::settings::get().updates;
        let mode = update_mode(self.auto_updates, p.mode);
        if mode != p.mode || !p.chosen {
            crate::settings::update(|s| s.updates.choose(mode));
        }
    }

    fn close(&mut self, ctx: &egui::Context) {
        self.open = None;
        // Once more without the dialog.
        ctx.request_repaint();
    }

    fn start_install(&mut self) {
        let l = match self.layout() {
            Ok(l) => l.clone(),
            Err(e) => {
                self.stage = Stage::Done(Err(e));
                return;
            }
        };
        let source = match std::env::current_exe() {
            Ok(s) => s,
            Err(e) => {
                self.stage = Stage::Done(Err(e.to_string()));
                return;
            }
        };
        self.apply_update_choice();
        // (An option that is not offered is off: without its DLL the shell
        // extension would only be reported missing.)
        let shell_extension = Some(self.shell_extension && self.shell_available);
        let (running, desktop) = (self.running.clone(), self.desktop);
        let job = std::thread::Builder::new().name("pdfrust-install".into()).spawn(move || {
            if !running.is_empty() {
                // (A copy that does not close has its file renamed aside.)
                super::close_copies(&running, Duration::from_secs(10));
            }
            super::install(&l, &Options { source, desktop_shortcut: desktop, shell_extension })
        });
        self.stage = match job {
            Ok(h) => Stage::Working(h),
            Err(e) => Stage::Done(Err(e.to_string())),
        };
    }

    /// The Setup wizard and the Install dialog.
    fn install_body(&mut self, ui: &mut egui::Ui, which: Which) -> Action {
        let view = match &self.stage {
            Stage::Ask => View::Ask,
            Stage::Working(_) => View::Working,
            Stage::Done(Ok(i)) => View::Done(i.clone()),
            Stage::Done(Err(e)) => View::Failed(e.clone()),
        };
        match view {
            View::Ask => self.ask_body(ui, which == Which::Setup),
            View::Working => {
                header(ui, text::INSTALL_TITLE.get(), false);
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(16.0).color(*ACCENT));
                    para(ui, text::INSTALL_WORKING.get());
                });
                Action::None
            }
            View::Done(i) => self.done_body(ui, &i),
            View::Failed(e) => {
                header(ui, text::INSTALL_FAILED_TITLE.get(), false);
                error(ui, &e);
                buttons(ui, Some(text::SETUP_TRY_AGAIN.get()), text::CLOSE.get(), Action::Install)
            }
        }
    }

    /// What installing does and its options.
    fn ask_body(&mut self, ui: &mut egui::Ui, setup: bool) -> Action {
        let dir = match self.layout() {
            Ok(l) => l.dir.display().to_string(),
            Err(e) => {
                header(ui, text::INSTALL_FAILED_TITLE.get(), false);
                error(ui, &e);
                return buttons(ui, None, text::CLOSE.get(), Action::None);
            }
        };
        header(ui, if setup { text::SETUP_TITLE.get() } else { text::INSTALL_TITLE.get() }, false);
        para(ui, if setup { text::SETUP_INTRO.get() } else { text::INSTALL_INTRO.get() });
        ui.add_space(4.0);
        section(ui, text::SETUP_GETS.get());
        for t in [text::SETUP_OPEN_WITH, text::SETUP_START_MENU, text::SETUP_NO_ADMIN] {
            check_item(ui, t.get());
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(text::SETUP_FOLDER.get()).size(12.0).color(TEXT_DIM)).selectable(false));
            ui.add(egui::Label::new(RichText::new(dir).size(12.0).color(TEXT)).wrap());
        });
        if let Some(v) = &self.status.version {
            pill(ui, &fill(text::SETUP_REPLACES.get(), &[v]));
        }
        if !self.running.is_empty() {
            para(ui, text::INSTALL_CLOSES.get());
        }
        ui.add_space(6.0);
        ui.checkbox(&mut self.desktop, text::SETUP_DESKTOP.get());
        if self.shell_available {
            ui.checkbox(&mut self.shell_extension, text::SETUP_SHELL_EXT.get()).on_hover_text(text::INSTALL_SHELL_EXT_NOTE.get());
            hint(ui, text::SETUP_SHELL_EXT_HINT.get());
        }
        if self.updates_offered {
            ui.checkbox(&mut self.auto_updates, text::SETUP_UPDATES.get());
            if let Some(host) = crate::updater::update_host() {
                hint(ui, &fill(text::SETUP_UPDATES_HINT.get(), &[&host]));
            }
        }
        let primary = if self.status.installed() { text::SETUP_UPDATE } else { text::SETUP_INSTALL };
        if !setup {
            return buttons(ui, Some(primary.get()), text::CANCEL.get(), Action::Install);
        }
        // The wizard: running portable on the left, installing on the right.
        ui.add_space(14.0);
        let a = ui
            .allocate_ui_with_layout(Vec2::new(ui.available_width(), BUTTON_H + 2.0), Layout::right_to_left(Align::Center), |ui| {
                if accent(ui, primary.get(), 0.0).clicked() {
                    return Action::Install;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if ui.add(Button::new(text::SETUP_PORTABLE.get()).min_size(Vec2::new(0.0, BUTTON_H))).clicked() {
                        Action::Portable
                    } else {
                        Action::None
                    }
                })
                .inner
            })
            .inner;
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(text::SETUP_LATER.get()).size(11.5).color(TEXT_DIM)).wrap().selectable(false));
        a
    }

    /// Installed: the default PDF app, the installed copy, or stay here.
    fn done_body(&mut self, ui: &mut egui::Ui, i: &Installed) -> Action {
        let t = if i.updated { text::SETUP_DONE_UPDATED } else { text::SETUP_DONE_TITLE };
        header(ui, &fill(t.get(), &[super::VERSION]), true);
        para(ui, text::SETUP_DONE_BODY.get());
        if let ShellExt::NoDll(dll) = &i.shell_extension {
            error(ui, &fill(text::INSTALLED_NO_DLL.get(), &[&dll.display().to_string()]));
        }
        if self.settings_opened {
            ui.add(egui::Label::new(RichText::new(text::DEFAULT_HOW.get()).color(TEXT)).wrap());
        }
        if let Some(e) = &self.error {
            error(ui, e);
        }
        ui.add_space(10.0);
        let w = ui.available_width();
        let mut action = Action::None;
        let b = accent(ui, text::SETUP_MAKE_DEFAULT.get(), w);
        if b.clicked() {
            action = Action::MakeDefault;
        }
        // (Not offered when this is the installed copy.)
        if self.offers_install() {
            let launch = Button::new(RichText::new(text::SETUP_LAUNCH.get()).color(TEXT)).corner_radius(CornerRadius::same(crate::theme::RADIUS)).min_size(Vec2::new(w, BUTTON_H));
            if ui.add(launch).on_hover_text(text::SETUP_LAUNCH_HINT.get()).clicked() {
                action = Action::Launch(i.exe.clone());
            }
        }
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(Vec2::new(w, 28.0), Layout::right_to_left(Align::Center), |ui| {
            if ui.add(Button::new(RichText::new(text::SETUP_CONTINUE.get()).color(TEXT_DIM)).frame(false)).clicked() {
                action = Action::Close;
            }
        });
        action
    }

    fn default_app_body(&mut self, ui: &mut egui::Ui) -> Action {
        title(ui, text::DEFAULT_TITLE.get());
        if self.status.registered {
            para(ui, text::DEFAULT_WHY.get());
            ui.add(egui::Label::new(RichText::new(text::DEFAULT_HOW.get()).color(TEXT)).wrap());
            if let Some(e) = &self.error {
                error(ui, e);
            }
            buttons(ui, Some(text::OPEN_SETTINGS.get()), text::CANCEL.get(), Action::OpenSettings)
        } else {
            para(ui, text::DEFAULT_NOT_INSTALLED.get());
            let primary = self.offers_install().then_some(text::MENU_INSTALL.get());
            buttons(ui, primary, text::CLOSE.get(), Action::Switch(Which::Install))
        }
    }

    fn about_body(&mut self, ui: &mut egui::Ui) -> Action {
        title(ui, text::ABOUT_TITLE.get());
        let gpu = about::gpu();
        let log = crate::startup::log_path();
        let mut rows: Vec<(&str, String)> = vec![
            (text::ABOUT_VERSION.get(), super::VERSION.to_owned()),
            (text::ABOUT_BUILD.get(), about::build()),
        ];
        match gpu {
            Some(g) => {
                rows.push((text::ABOUT_GPU.get(), g.name.clone()));
                rows.push((text::ABOUT_API.get(), g.api.to_owned()));
                if !g.driver.is_empty() {
                    rows.push((text::ABOUT_DRIVER.get(), g.driver.clone()));
                }
            }
            None => rows.push((text::ABOUT_GPU.get(), text::ABOUT_NO_GPU.get().to_owned())),
        }
        if let Ok(exe) = std::env::current_exe() {
            rows.push((text::ABOUT_PROGRAM.get(), exe.display().to_string()));
        }
        rows.push((text::ABOUT_LOG.get(), log.as_ref().map_or_else(|| text::ABOUT_NO_LOG.get().to_owned(), |p| p.display().to_string())));
        egui::Grid::new("about-grid").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
            for (k, v) in rows {
                ui.add(egui::Label::new(RichText::new(k).color(TEXT_DIM)).selectable(false));
                ui.add(egui::Label::new(RichText::new(v).color(TEXT)).wrap());
                ui.end_row();
            }
        });
        // The copyright line, and the texts the program comes with (no
        // acceptance step: shown on request only).
        ui.add_space(8.0);
        ui.add(egui::Label::new(RichText::new(legal::COPYRIGHT).size(12.0).color(TEXT_DIM)).selectable(false));
        let mut link_action = Action::None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for (label, which) in [(text::ABOUT_NOTICES, Which::Notices), (text::ABOUT_EULA, Which::Eula)] {
                if link(ui, label.get()).clicked() {
                    link_action = Action::Switch(which);
                }
            }
        });
        if let Some(e) = &self.error {
            error(ui, e);
        }
        let action = match log {
            Some(p) => buttons(ui, Some(text::OPEN_LOG_FOLDER.get()), text::CLOSE.get(), Action::OpenLog(p)),
            None => buttons(ui, None, text::CLOSE.get(), Action::None),
        };
        if matches!(action, Action::None) {
            link_action
        } else {
            action
        }
    }
}

// ----------------------------------------------------------------- pieces

/// A plain entry of the main menu (closes the menu when clicked).
fn item(ui: &mut egui::Ui, label: &str) -> bool {
    crate::ui::menu_item(ui, label, "", false)
}

/// A dialog's title (also its name for screen readers).
fn title(ui: &mut egui::Ui, t: &str) {
    crate::a11y::dialog_title(ui, t);
    ui.add(egui::Label::new(RichText::new(t).font(crate::theme::semibold(17.0)).color(TEXT_STRONG)).wrap().selectable(false));
    ui.add_space(8.0);
}

/// The install dialogs' title row: the title (after a check mark when
/// `done`) and, on the right, the interface language.
fn header(ui: &mut egui::Ui, t: &str, done: bool) {
    crate::a11y::dialog_title(ui, t);
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), Layout::right_to_left(Align::Center), |ui| {
        language_picker(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if done {
                check_badge(ui);
            }
            ui.add(egui::Label::new(RichText::new(t).font(crate::theme::semibold(17.0)).color(TEXT_STRONG)).wrap().selectable(false));
        });
    });
    ui.add_space(6.0);
}

/// "Hrvatski | English": switches the interface language at once (this
/// frame's later widgets and every one after) and saves it.
fn language_picker(ui: &mut egui::Ui) {
    let current = crate::l10n::lang();
    let frame =
        Frame::new().fill(*FIELD_BG).stroke(Stroke::new(1.0, *FIELD_EDGE)).corner_radius(CornerRadius::same(13)).inner_margin(Margin::same(2));
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for l in [Lang::Hr, Lang::En] {
                let on = l == current;
                let label = RichText::new(l.native_name()).size(12.5).color(if on { *ON_ACCENT_FILL } else { *TEXT });
                let b = Button::new(label)
                    .fill(if on { *ACCENT_FILL } else { Color32::TRANSPARENT })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(11))
                    .min_size(Vec2::new(0.0, 22.0))
                    .selected(on);
                if ui.add(b).on_hover_text(text::LANGUAGE.get()).clicked() && !on {
                    crate::settings::choose_language(Some(l));
                    // The part drawn before the click: once more.
                    ui.ctx().request_repaint();
                }
            }
        });
    });
}

/// A round check mark before the title of the "installed" view.
fn check_badge(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    let (p, c) = (ui.painter(), r.center());
    let s = Stroke::new(1.8, *GOOD);
    p.circle_stroke(c, 10.0, s);
    p.line_segment([c + Vec2::new(-4.5, 0.2), c + Vec2::new(-1.3, 3.4)], s);
    p.line_segment([c + Vec2::new(-1.3, 3.4), c + Vec2::new(4.8, -3.2)], s);
}

/// A small upper-case heading.
fn section(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t.to_uppercase()).size(10.5).color(TEXT_DIM)).selectable(false));
}

/// One thing installing gives, after an accent check mark.
fn check_item(ui: &mut egui::Ui, t: &str) {
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::new(16.0, 18.0), Sense::hover());
        let (p, c) = (ui.painter(), r.center());
        let s = Stroke::new(1.6, *ACCENT);
        p.line_segment([c + Vec2::new(-4.5, 0.0), c + Vec2::new(-1.5, 3.0)], s);
        p.line_segment([c + Vec2::new(-1.5, 3.0), c + Vec2::new(4.5, -3.5)], s);
        ui.add(egui::Label::new(RichText::new(t).color(TEXT)).wrap().selectable(false));
    });
}

/// A note on a soft accent background ("Replaces installed version …").
fn pill(ui: &mut egui::Ui, t: &str) {
    Frame::new().fill(*ACCENT_SOFT).corner_radius(CornerRadius::same(6)).inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(t).color(TEXT)).wrap().selectable(false));
    });
}

/// A small note below a check box, in line with its text.
fn hint(ui: &mut egui::Ui, t: &str) {
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.add(egui::Label::new(RichText::new(t).size(11.5).color(TEXT_DIM)).wrap().selectable(false));
    });
}

/// A text in the accent colour that opens something, like a link.
fn link(ui: &mut egui::Ui, t: &str) -> egui::Response {
    let b = Button::new(RichText::new(t).color(*ACCENT)).frame(false).min_size(Vec2::new(0.0, 24.0));
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn para(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(TEXT_DIM)).wrap().selectable(false));
}

fn error(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(DANGER)).wrap());
}

/// The accent-coloured button of a dialog (`width` 0: as wide as its
/// text), marked as its default button for screen readers; styled like
/// `toolkit::primary`, as tall as the buttons beside it.
fn accent(ui: &mut egui::Ui, t: &str, width: f32) -> egui::Response {
    let b = Button::new(RichText::new(t).font(crate::theme::semibold(13.0)).color(*ON_ACCENT_FILL))
        .fill(*ACCENT_FILL)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(crate::theme::RADIUS))
        .min_size(Vec2::new(width.max(72.0), BUTTON_H));
    let r = ui.add(b);
    crate::a11y::default_button(&r);
    r
}

/// The row of buttons at the bottom right: an accent-coloured `primary`
/// (doing `on_primary`) and a plain `close`.
fn buttons(ui: &mut egui::Ui, primary: Option<&str>, close: &str, on_primary: Action) -> Action {
    ui.add_space(12.0);
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), BUTTON_H + 2.0), Layout::right_to_left(Align::Center), |ui| {
        if let Some(p) = primary {
            if accent(ui, p, 0.0).clicked() {
                return on_primary;
            }
        }
        if ui.add(Button::new(close).min_size(Vec2::new(0.0, BUTTON_H))).clicked() {
            return Action::Close;
        }
        Action::None
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_names() {
        assert_eq!(Which::from_name("setup"), Some(Which::Setup));
        assert_eq!(Which::from_name("install"), Some(Which::Install));
        assert_eq!(Which::from_name("default-app"), Some(Which::DefaultApp));
        assert_eq!(Which::from_name("about"), Some(Which::About));
        assert_eq!(Which::from_name("notices"), Some(Which::Notices));
        assert_eq!(Which::from_name("eula"), Some(Which::Eula));
        assert_eq!(Which::from_name("shortcuts"), None);
        assert!(Which::Setup.installs() && Which::Install.installs() && !Which::About.installs() && !Which::Notices.installs());
        assert_eq!((Which::Notices.doc(), Which::Eula.doc(), Which::About.doc()), (Some(legal::Doc::Notices), Some(legal::Doc::Eula), None));
        assert!(!Dialogs::new().is_open());
    }

    /// Every condition on its own keeps the wizard closed; only an
    /// interactive start of a copy that is not installed, without
    /// documents, a `--dialog` or an earlier answer opens it.
    #[test]
    fn setup_opens_only_on_a_plain_first_start() {
        let first = SetupCheck::default();
        assert!(should_show_setup(&first), "not installed, not answered, nothing asked for");
        let no = [
            SetupCheck { automated: true, ..first },
            SetupCheck { has_files: true, ..first },
            SetupCheck { explicit_dialog: true, ..first },
            SetupCheck { no_history: true, ..first },
            SetupCheck { running_installed: true, ..first },
            SetupCheck { dismissed: true, ..first },
        ];
        for c in no {
            assert!(!should_show_setup(&c), "{c:?}");
        }
        // Installed and answered; a document from Explorer in an installed copy.
        assert!(!should_show_setup(&SetupCheck { running_installed: true, dismissed: true, ..first }));
        assert!(!should_show_setup(&SetupCheck { running_installed: true, has_files: true, ..first }));
        // Unit tests never look at the real installation.
        assert!(!setup_wanted(&crate::args::Args::default()) || std::env::var_os(super::super::TEST_ROOT_VAR).is_some());
        let shot = crate::args::Args::parse(["--screenshot", "x.png"].map(String::from)).unwrap();
        assert!(!setup_wanted(&shot));
        let doc = crate::args::Args::parse(["doc.pdf"].map(String::from)).unwrap();
        assert!(!setup_wanted(&doc));
    }

    #[test]
    fn the_update_choice_maps_onto_the_check_mode() {
        use CheckMode::*;
        assert_eq!(update_mode(true, Never), Automatic);
        assert_eq!(update_mode(true, OnRequest), Automatic);
        assert_eq!(update_mode(false, Automatic), OnRequest);
        assert_eq!(update_mode(false, Never), Never, "an earlier \"never\" stays");
        assert_eq!(update_mode(false, OnRequest), OnRequest);
        assert!(!take_exit_request(), "nothing asked to exit");
    }

    /// The first-run wizard ticks automatic checks over the default; a
    /// choice the user made (or an older file's "on request") stays.
    #[test]
    fn the_setup_wizard_ticks_automatic_checks_by_default() {
        use crate::updater::Prefs;
        use CheckMode::*;
        let default = Prefs::default();
        assert!(auto_ticked(&default, true), "a new copy: ticked");
        assert!(!auto_ticked(&default, false), "the Install dialog shows the setting as it is");
        let mut never = default;
        never.choose(Never);
        assert!(!auto_ticked(&never, true), "a \"never\" the user chose");
        assert!(!auto_ticked(&Prefs { mode: OnRequest, ..default }, true));
        for setup in [false, true] {
            assert!(auto_ticked(&Prefs { mode: Automatic, ..default }, setup));
        }
    }

    /// A dialog in a test layout (nothing real is read), as `open` would
    /// leave it.
    fn dialog(which: Which, version: Option<&str>) -> Dialogs {
        let root = std::env::temp_dir().join(format!("pdfrust-setup-ui-{}", std::process::id()));
        let mut d = Dialogs::new();
        d.layout = Some(Ok(super::super::Layout::test(&root, "setup-ui")));
        d.offer_install = Some(true);
        d.status =
            Status { program: version.is_some(), registered: version.is_some(), version: version.map(str::to_owned), shell_extension: false };
        d.running = if version.is_some() { vec![1] } else { Vec::new() };
        d.shell_available = true;
        d.updates_offered = true;
        d.open = Some(which);
        d
    }

    /// The names of the interactive widgets `d` shows, and the roles and
    /// places of those without one (a few egui runs without a window).
    fn widgets(d: &mut Dialogs) -> (Vec<String>, Vec<String>) {
        use egui::accesskit::{Action as A, Role as R};
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.enable_accesskit();
        let (mut names, mut unnamed) = (Vec::new(), Vec::new());
        for _ in 0..4 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| d.show(ui.ctx()));
            out.textures_delta.clear();
            let mut update = out.platform_output.accesskit_update.expect("AccessKit is on: a tree comes with every run");
            crate::a11y::fill_missing_names(&mut update);
            names.clear();
            unnamed.clear();
            for (_, n) in &update.nodes {
                let interactive = matches!(n.role(), R::Button | R::DefaultButton | R::CheckBox | R::RadioButton | R::Switch | R::Link | R::ComboBox | R::TextInput)
                    || (matches!(n.role(), R::Unknown | R::GenericContainer) && n.supports_action(A::Click));
                if !interactive {
                    continue;
                }
                match n.label().map(str::trim).filter(|l| !l.is_empty()) {
                    Some(l) => names.push(l.to_owned()),
                    None if !n.labelled_by().is_empty() => {}
                    None => unnamed.push(format!("{:?} {:?}", n.role(), n.bounds().map(|b| (b.x0.round(), b.y0.round())))),
                }
            }
        }
        (names, unnamed)
    }

    /// Every button and check box of the wizard and the Install dialog has
    /// a name for screen readers, in both languages, in each of its views.
    #[test]
    fn every_setup_widget_has_a_name() {
        let ok = |updated| Stage::Done(Ok(Installed { exe: PathBuf::from(r"C:\x\pdfrust.exe"), updated, shell_extension: ShellExt::Off }));
        for lang in [Lang::En, Lang::Hr] {
            crate::l10n::set_lang(lang);
            let t = |k: text::T| k.get().to_owned();
            let mut cases: Vec<(&str, Dialogs, Vec<String>)> = vec![
                ("setup", dialog(Which::Setup, None), vec![t(text::SETUP_INSTALL), t(text::SETUP_PORTABLE), t(text::SETUP_DESKTOP), t(text::SETUP_SHELL_EXT), t(text::SETUP_UPDATES)]),
                ("setup over an installation", dialog(Which::Setup, Some("0.0.9")), vec![t(text::SETUP_UPDATE), t(text::SETUP_PORTABLE)]),
                ("install", dialog(Which::Install, None), vec![t(text::SETUP_INSTALL), t(text::CANCEL), t(text::SETUP_DESKTOP)]),
            ];
            let mut done = dialog(Which::Setup, None);
            done.stage = ok(false);
            cases.push(("installed", done, vec![t(text::SETUP_MAKE_DEFAULT), t(text::SETUP_LAUNCH), t(text::SETUP_CONTINUE)]));
            let mut failed = dialog(Which::Install, None);
            failed.stage = Stage::Done(Err("disk full".into()));
            cases.push(("failed", failed, vec![t(text::SETUP_TRY_AGAIN), t(text::CLOSE)]));
            for (name, mut d, want) in cases {
                let (names, unnamed) = widgets(&mut d);
                assert!(unnamed.is_empty(), "{name} ({lang:?}): widgets without a name: {unnamed:?}");
                for w in want.iter().map(String::as_str).chain(["Hrvatski", "English"]) {
                    assert!(names.iter().any(|n| n == w), "{name} ({lang:?}): no {w:?} in {names:?}");
                }
                assert!(d.is_open(), "{name}: showing it changes nothing");
            }
        }
        crate::l10n::set_lang(Lang::En);
    }

    /// About offers the license texts, and their views (the notices are
    /// long: only the rows in view become widgets) have named buttons, in
    /// both languages.
    #[test]
    fn about_offers_the_license_texts() {
        for lang in [Lang::En, Lang::Hr] {
            crate::l10n::set_lang(lang);
            let t = |k: text::T| k.get().to_owned();
            let cases = [
                (Which::About, vec![t(text::ABOUT_NOTICES), t(text::ABOUT_EULA), t(text::CLOSE)]),
                (Which::Notices, vec![t(text::OPEN_AS_TEXT), t(text::BACK), t(text::CLOSE)]),
                (Which::Eula, vec![t(text::OPEN_AS_TEXT), t(text::BACK), t(text::CLOSE)]),
            ];
            for (which, want) in cases {
                let mut d = dialog(which, None);
                let (names, unnamed) = widgets(&mut d);
                assert!(unnamed.is_empty(), "{which:?} ({lang:?}): widgets without a name: {unnamed:?}");
                for w in &want {
                    assert!(names.iter().any(|n| n == w), "{which:?} ({lang:?}): no {w:?} in {names:?}");
                }
                assert!(d.is_open(), "{which:?}: showing it changes nothing");
            }
        }
        crate::l10n::set_lang(Lang::En);
    }
}
