//! Shared machinery of the page-organizing dialogs (organizer, crop and page
//! boxes, stamps, bookmarks, create and export): background tasks, file
//! dialogs on their own thread, and [`WriteFlow`], the one way these tools
//! write a file: open the inputs and tell what writing from them means
//! (encrypted, signed, restricted) BEFORE writing, ask where to write (or
//! write over the shown file when the user chose "Save"), run the tool on a
//! background thread with its progress, and report. Every tool of
//! `pdfrust-edit` writes into a temporary file and replaces the target only
//! when it is complete, so a failed write leaves the original as it was.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use egui::{Align, Button, CornerRadius, Frame, Layout, Margin, RichText, Stroke, TextEdit, Vec2};
use pdfrust_edit::{EditError, Notices, Options, Outcome, Output, OutputSecurity, ProcessError, Progress, SecurityOutcome};

use crate::l10n::{Plural, Text};
use crate::pagetools::text::{edit_error, N as PN, T as PT};
use crate::theme::{ACCENT_FILL, DANGER, ON_ACCENT_FILL, POPUP_BG, POPUP_EDGE, RADIUS_MODAL, TEXT, TEXT_DIM, TEXT_STRONG, WARN};
use crate::ui::UiAction;
use text::T;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Strings of the shared parts, in English and Croatian.
pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Save = "Save", "Spremi";
        SaveAs = "Save as…", "Spremi kao…";
        Options = "Options", "Mogućnosti";
        Preview = "Preview", "Pregled";
        TryAgain = "Try again", "Pokušaj ponovno";
        Discard = "Discard", "Odbaci";
        KeepEditing = "Keep editing", "Nastavi uređivati";
        // {0}: a file name.
        SavedOver = "Saved {0}; it is shown again as saved.", "Datoteka {0} je spremljena i ponovno prikazana.";
        MissingGlyphs = "Some characters are not in the standard fonts and were written as \u{201c}?\u{201d}.", "Neki znakovi nisu u standardnim fontovima pa su zapisani kao „?“.";
        NoticeRestricted = "The permissions of the document do not allow changing it; enter its owner password.", "Dozvole dokumenta ne dopuštaju mijenjanje; unesite lozinku vlasnika.";
        OverQuestion = "The open file is replaced. Undo is not possible afterwards.", "Otvorena datoteka bit će zamijenjena. Poslije se to ne može poništiti.";
        Folder = "Folder", "Mapa";
        ChooseFolder = "Choose a folder", "Odaberite mapu";
        ImagesFilter = "Images", "Slike";
        TextFilter = "Text files", "Tekstne datoteke";
        JsonFilter = "JSON files", "JSON datoteke";
        Unsaved = "Unsaved changes", "Nespremljene promjene";
        UnsavedBody = "Apply or cancel the changes of the open page tool first.", "Najprije primijenite ili odbacite promjene otvorenog alata za stranice.";
        Ok = "OK", "U redu";
        Working = "Working…", "Radim…";
        SaveFirst = "The document has unsaved changes; save them (or undo them) first.", "Dokument ima nespremljene promjene; najprije ih spremite (ili poništite).";
        AfterSave = "Saved", "Spremljeno";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

// ------------------------------------------------------------------ tasks

/// A value computed on a background thread.
pub struct Task<T> {
    pub progress: Arc<Progress>,
    rx: Receiver<T>,
}

pub enum Poll<T> {
    Pending,
    Done(T),
    /// The thread ended without an answer (it panicked).
    Lost,
}

impl<T: Send + 'static> Task<T> {
    /// Run `f` on a thread named `name`; `wake` runs the interface again
    /// when it is done (and as its progress moves).
    pub fn spawn(wake: &Wake, name: &str, f: impl FnOnce(&Progress) -> T + Send + 'static) -> Option<Self> {
        let w = wake.clone();
        let progress = Arc::new(Progress::with_wake(move || w()));
        let (tx, rx) = channel();
        let p = progress.clone();
        let w = wake.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = tx.send(f(&p));
                w();
            })
            .ok()?;
        Some(Self { progress, rx })
    }

    pub fn poll(&mut self) -> Poll<T> {
        match self.rx.try_recv() {
            Ok(v) => Poll::Done(v),
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Lost,
        }
    }
}

// ---------------------------------------------------------- file dialogs

fn with_dir(d: rfd::FileDialog, dir: Option<PathBuf>) -> rfd::FileDialog {
    match dir {
        Some(dir) => d.set_directory(dir),
        None => d,
    }
}

/// "Save as" for a file of `ext` (added when the name has none).
pub fn save_dialog(title: &str, filter: &str, ext: &'static [&'static str], dir: Option<PathBuf>, name: &str) -> Option<PathBuf> {
    let d = with_dir(rfd::FileDialog::new().set_title(title).add_filter(filter, ext).set_file_name(name), dir);
    d.save_file().map(|p| if p.extension().is_none() { p.with_extension(ext[0]) } else { p })
}

pub fn open_dialog(title: &str, filter: &str, ext: &[&str], dir: Option<PathBuf>) -> Option<PathBuf> {
    with_dir(rfd::FileDialog::new().set_title(title).add_filter(filter, ext), dir).pick_file()
}

pub fn open_many_dialog(title: &str, filter: &str, ext: &[&str], dir: Option<PathBuf>) -> Option<Vec<PathBuf>> {
    with_dir(rfd::FileDialog::new().set_title(title).add_filter(filter, ext), dir).pick_files()
}

pub fn folder_dialog(title: &str, dir: Option<PathBuf>) -> Option<PathBuf> {
    with_dir(rfd::FileDialog::new().set_title(title), dir).pick_folder()
}

pub const PDF: &[&str] = &["pdf"];
pub const IMAGES: &[&str] = &["png", "jpg", "jpeg"];

/// A password typed into a dialog: wiped when it goes.
#[derive(Default)]
pub struct Secret(pub String);

impl Secret {
    pub fn get(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.clone())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8; the string is cleared after.
        unsafe {
            for b in self.0.as_mut_vec().iter_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.0.clear();
    }
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

pub fn stem(p: &Path) -> String {
    p.file_stem().map_or_else(|| "document".to_owned(), |n| n.to_string_lossy().into_owned())
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// The folder for the temporary files of the tools (blank pages, pages from
/// images, previews): one per process, removed by [`clean_temp`].
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("pdfrust-tools-{}", std::process::id()))
}

pub fn clean_temp() {
    let _ = std::fs::remove_dir_all(temp_dir());
}

/// A new file name in [`temp_dir`].
pub fn temp_file(stem: &str, ext: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = temp_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{stem}-{}.{ext}", N.fetch_add(1, Ordering::Relaxed)))
}

// --------------------------------------------------------------- widgets

/// The unified modal dialog frame across all of Velor.
pub fn dialog_frame(ctx: &egui::Context) -> Frame {
    Frame::new()
        .fill(*POPUP_BG)
        .stroke(Stroke::new(1.0, POPUP_EDGE))
        .corner_radius(CornerRadius::same(RADIUS_MODAL))
        .inner_margin(Margin::same(22))
        .shadow(ctx.global_style().visuals.window_shadow)
}

/// The unified floating surface/popover/toast frame across all of Velor.
pub fn floating_frame(ctx: &egui::Context) -> Frame {
    Frame::new()
        .fill(*POPUP_BG)
        .stroke(Stroke::new(1.0, POPUP_EDGE))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(12, 8))
        .shadow(ctx.global_style().visuals.popup_shadow)
}

/// A dialog's content width: `want`, narrowed so the dialog (with
/// [`dialog_frame`]'s margins) keeps 24 points of air each side of the
/// window, but never below 320.
pub fn dialog_width(ctx: &egui::Context, want: f32) -> f32 {
    want.min((ctx.content_rect().width() - 48.0 - 44.0).max(320.0))
}

/// The height of a list in a dialog: `share` of the window's height,
/// within `min..=max`.
pub fn list_height(ctx: &egui::Context, share: f32, min: f32, max: f32) -> f32 {
    (ctx.content_rect().height() * share).clamp(min, max)
}

/// A vertical scroll area in a modal or a floating panel: as tall as its
/// content, up to `max_h`. Straight in one it would only get the height
/// the dialog had last frame (an `egui::Area` offers no more), so it could
/// shrink but never grow back as its content grows.
pub fn scroll<R>(ui: &mut egui::Ui, id: impl egui::AsIdSalt, max_h: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let width = ui.available_width();
    ui.allocate_ui(Vec2::new(width, max_h), |ui| egui::ScrollArea::vertical().id_salt(id).max_height(max_h).auto_shrink([false, true]).show(ui, add).inner).inner
}

/// Space between the heading already laid out and the fixed action row.
/// A modal's available height is based on its *previous* frame. Using it
/// to size a growing child can add another footer's height on every pass.
pub fn form_height(ui: &egui::Ui) -> f32 {
    let heading = ui.next_widget_position().y - ui.min_rect().top();
    let frame = dialog_frame(ui.ctx()).total_margin().sum().y;
    let footer = ui.spacing().item_spacing.y + 12.0 + 32.0;
    (ui.ctx().content_rect().height() - frame - heading - footer - 32.0).max(64.0)
}

/// When a notice appears below a scrollable form, bring it into view once.
/// Leave the scroll position under the user's control on subsequent frames.
pub fn reveal_notice(ui: &egui::Ui, start: egui::Pos2, key: impl egui::AsIdSalt) {
    let id = ui.scope_id().with("notice").with(key);
    let pass = ui.ctx().cumulative_pass_nr();
    let first = ui.data_mut(|d| {
        let last = d.get_temp::<u64>(id);
        d.insert_temp(id, pass);
        last.is_none_or(|last| last + 1 < pass)
    });
    if first {
        let rect = egui::Rect::from_min_max(start, ui.min_rect().max);
        if !ui.clip_rect().contains_rect(rect) {
            ui.scroll_to_rect(rect, None);
        }
    }
}

pub enum PreviewPane {
    Options,
    Preview(Vec2),
}

/// Show the options and preview side by side, or one at a time when narrow.
/// Both panes share the same height budget. Only their contents can scroll.
pub fn preview_form(
    ui: &mut egui::Ui,
    id: &str,
    options_width: f32,
    max_height: f32,
    mut preview_only: bool,
    mut draw: impl FnMut(&mut egui::Ui, PreviewPane),
) -> bool {
    const GAP: f32 = 24.0;
    let width = ui.available_width();
    let compact = width < options_width + GAP + 184.0;
    if compact {
        let choices = [(false, T::Options.get()), (true, T::Preview.get())];
        if let Some(value) = crate::motion::segmented_pill(ui, id, preview_only, &choices) {
            preview_only = value;
        }
    }
    let height = form_height(ui).min(max_height);
    if compact {
        let pane = if preview_only { PreviewPane::Preview(Vec2::new(width, height)) } else { PreviewPane::Options };
        scroll(ui, (id, preview_only), height, |ui| {
            ui.set_min_height(height);
            draw(ui, pane);
        });
        return preview_only;
    }
    ui.horizontal_top(|ui| {
        let fields = ui.vertical(|ui| {
            ui.set_width(options_width);
            scroll(ui, (id, false), height, |ui| draw(ui, PreviewPane::Options));
        }).response.rect;
        ui.add_space(GAP - ui.spacing().item_spacing.x);
        let preview = ui.vertical(|ui| {
            let size = Vec2::new(width - options_width - GAP, height);
            ui.set_width(size.x);
            scroll(ui, (id, true), height, |ui| draw(ui, PreviewPane::Preview(size)));
        }).response.rect;
        // A layout separator fills all remaining vertical space, including
        // the space needed by the buttons. Paint only the measured height.
        ui.painter().vline(fields.right() + GAP * 0.5, fields.union(preview).y_range(), Stroke::new(1.0, *POPUP_EDGE));
    });
    false
}

pub fn heading(ui: &mut egui::Ui, title: &str, intro: &str) {
    ui.add(egui::Label::new(RichText::new(title).font(crate::theme::semibold(crate::theme::TITLE)).color(TEXT_STRONG)).selectable(false));
    crate::a11y::dialog_title(ui, title);
    if !intro.is_empty() {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(intro).color(TEXT_DIM)).wrap());
    }
    ui.add_space(10.0);
}

/// A field's label, `width` points wide, left-aligned and vertically centred
/// at standard control height (28 pt) so it aligns cleanly with inputs.
pub fn label(ui: &mut egui::Ui, s: &str, width: f32) {
    ui.allocate_ui_with_layout(Vec2::new(width, 28.0), Layout::left_to_right(Align::Center), |ui| {
        ui.add(egui::Label::new(RichText::new(s).color(TEXT_DIM)).selectable(false));
    });
}

pub fn dim(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(TEXT_DIM)).wrap());
}

pub fn warn(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(WARN)).wrap());
}

pub fn error(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(DANGER)).wrap());
}

pub fn text_field(ui: &mut egui::Ui, value: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(TextEdit::singleline(value).desired_width(width).margin(Margin::symmetric(8, 5)).hint_text(hint))
}

/// A number field: `value` is kept when the text does not parse.
pub fn num_field(ui: &mut egui::Ui, value: &mut f64, text: &mut String, width: f32) -> bool {
    if text.is_empty() {
        *text = show_num(*value);
    }
    let r = text_field(ui, text, "", width);
    if r.changed() {
        if let Some(v) = parse_num(text) {
            *value = v;
            return true;
        }
    }
    if r.lost_focus() {
        *text = show_num(*value);
    }
    false
}

/// A number as the fields show it (no decimals for whole numbers).
pub fn show_num(v: f64) -> String {
    crate::l10n::num(v, if (v - v.round()).abs() < 1e-9 { 0 } else { 2 })
}

/// A number typed with a decimal point or comma.
pub fn parse_num(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").replace('\u{a0}', "").parse::<f64>().ok().filter(|v| v.is_finite())
}

pub fn primary(ui: &mut egui::Ui, label: &str) -> egui::Response {
    primary_width(ui, label, 76.)
}

pub fn primary_width(ui: &mut egui::Ui, label: &str, width: f32) -> egui::Response {
    let text = ui.painter().layout_no_wrap(label.to_owned(), crate::theme::semibold(crate::theme::BODY), *ON_ACCENT_FILL);
    let size = Vec2::new((text.size().x + 32.0).max(width), 32.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    let hover = crate::motion::hover_t(ui, r.id, r.hovered() || r.has_focus());
    let press = crate::motion::press(ui, &r);
    let bg = crate::motion::mix(ACCENT_FILL, egui::Color32::BLACK, 0.08 * hover + 0.14 * press);
    let p = ui.painter();
    p.rect_filled(rect.shrink(press), crate::theme::RADIUS, bg);
    if r.has_focus() {
        p.rect_stroke(rect.expand(2.), 11, Stroke::new(1.5, *crate::theme::ACCENT), egui::StrokeKind::Outside);
    }
    p.galley(rect.center() - text.size() * 0.5 + Vec2::new(0.0, press), text, *ON_ACCENT_FILL);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    crate::a11y::default_button(&r);
    r
}

/// A row of buttons from the right.
pub fn button_row<R>(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.add_space(12.0);
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), f).inner
}

/// Show `path` selected in Explorer.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

// ------------------------------------------------------------ writing

/// What a tool wrote, for the report.
#[derive(Debug, Clone, Default)]
pub struct Done {
    pub files: Vec<PathBuf>,
    pub decrypted: bool,
    pub signatures_removed: bool,
    /// More to say (warnings in the interface language).
    pub notes: Vec<String>,
    /// The file written over (the shown document is shown again).
    pub over: Option<PathBuf>,
    /// The new file is encrypted as the input was (`OutputSecurity::Keep`).
    pub kept: bool,
}

impl Done {
    pub fn of(o: &Outcome) -> Self {
        Self { files: o.files.clone(), decrypted: o.decrypted, signatures_removed: o.signatures_removed, ..Self::default() }
    }

    pub fn note(mut self, yes: bool, s: &str) -> Self {
        if yes {
            self.notes.push(s.to_owned());
        }
        self
    }
}

/// The work of a tool: write into `out` (a file or a folder), with the
/// options (password, replace). May run more than once (again after "Try
/// again" or "Replace").
pub type Job = Arc<dyn Fn(&Path, &Options, &Progress) -> Result<Done, EditError> + Send + Sync>;

/// A [`Job`] that writes its file as [`Output`] says (the `_out` tools of
/// `pdfrust-edit`): the flow offers to keep an encrypted input's protection
/// and, where the tool asked for it ([`WriteFlow::offer_web_view`]), Fast
/// Web View.
pub type JobOut = Arc<dyn Fn(&Path, &Options, &Output, &Progress) -> Result<Done, ProcessError> + Send + Sync>;

/// [`Job`] as a [`JobOut`] (it ignores the output settings).
fn plain(job: Job) -> JobOut {
    Arc::new(move |out, opts, _, p| job(out, opts, p).map_err(ProcessError::Edit))
}

/// Where a tool writes.
#[derive(Debug, Clone)]
pub enum Target {
    /// Over this file (the shown document: "Save").
    Over(PathBuf),
    /// Ask for a PDF file name.
    AskFile { dir: Option<PathBuf>, name: String },
    /// Ask for a file of another kind.
    AskOther { dir: Option<PathBuf>, name: String, filter: &'static str, ext: &'static [&'static str] },
    /// Ask for a folder.
    AskFolder { dir: Option<PathBuf> },
    /// This file or folder (asked for already).
    #[cfg_attr(not(test), allow(dead_code))]
    Given(PathBuf),
}

/// What inspecting the inputs found: the notices, what keeping the
/// protection would do (an encrypted input, a tool that can keep it), and
/// the password in the form that opens the inputs (when not as typed).
type Inspected = (Notices, Option<SecurityOutcome>, Option<String>);

enum Phase {
    Idle,
    Inspecting(Task<Result<Inspected, EditError>>),
    Notice(Notices),
    Picking(Task<Option<PathBuf>>),
    Running(Task<Result<Done, ProcessError>>),
    /// The target exists ([`EditError::Exists`]): "Replace" writes over it.
    Exists,
    /// Written (the report is the tool's).
    Finished,
    /// The open file could not be replaced (`EditError::InUse`): waiting
    /// for the application to let go of it ([`take_release_request`]),
    /// then written again once.
    Release,
}

/// Where the release of the shown document stands (one at a time: the
/// interface thread runs every tool).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseState {
    None,
    /// A tool's write could not replace the open file.
    Wanted,
    /// The application let go of it: the tool writes again.
    Released,
}

thread_local! {
    static RELEASE: std::cell::Cell<ReleaseState> = const { std::cell::Cell::new(ReleaseState::None) };
    /// A write after the release failed too: the file must be opened again.
    static REOPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A tool asked to let go of the shown document (as saving the
/// annotations does, `edit_app.rs`): returns `true` once; the caller then
/// releases it and calls [`document_released`].
pub fn take_release_request() -> bool {
    RELEASE.with(|r| r.get() == ReleaseState::Wanted)
}

/// The shown document was let go of: the waiting tool writes again.
pub fn document_released() {
    RELEASE.with(|r| r.set(ReleaseState::Released));
}

/// A write over the released document failed: open it again (once).
pub fn take_reopen() -> bool {
    REOPEN.with(|r| r.replace(false))
}

/// What a failed write over a file does: release the shown document and
/// try once more (`EditError::InUse` of the open file, not tried yet).
pub fn retry_after_release(e: &ProcessError, over: bool, retried: bool) -> bool {
    over && !retried && matches!(e, ProcessError::Edit(EditError::InUse(_)))
}

/// One write of a tool, from "Save" to the report (see the module).
pub struct WriteFlow {
    phase: Phase,
    inputs: Vec<PathBuf>,
    target: Option<Target>,
    job: Option<JobOut>,
    out: Option<PathBuf>,
    pub error: Option<String>,
    pub need_password: bool,
    pub password: Secret,
    replace: bool,
    /// The job honours [`Output`] (started with [`Self::start_out`]).
    outputs: bool,
    /// What keeping an encrypted input's protection does (inspected).
    security: Option<SecurityOutcome>,
    /// The user's choice: keep the protection (on by default).
    pub keep: bool,
    /// Offer "Fast web view" below the tool's fields.
    offer_web: bool,
    pub web_view: bool,
    /// The tool sets the security of the new file itself (protect, remove
    /// protection): no notice about an encrypted input, and the tool draws
    /// the password field.
    own_security: bool,
    /// This write was tried again after the shown document was released.
    retried: bool,
}

impl WriteFlow {
    pub fn new(password: Option<&str>) -> Self {
        Self {
            phase: Phase::Idle,
            inputs: Vec::new(),
            target: None,
            job: None,
            out: None,
            error: None,
            need_password: false,
            password: Secret(password.unwrap_or_default().to_owned()),
            replace: false,
            outputs: false,
            security: None,
            keep: true,
            offer_web: false,
            web_view: false,
            own_security: false,
            retried: false,
        }
    }

    /// For the tools that set the new file's security themselves (see
    /// `own_security`).
    pub fn own_security(mut self) -> Self {
        self.own_security = true;
        self
    }

    /// Show "Optimize for fast web view" (for tools started with
    /// [`Self::start_out`]).
    pub fn offer_web_view(mut self) -> Self {
        self.offer_web = true;
        self
    }

    /// The output settings of the next write.
    fn output(&self) -> Output {
        let keep = self.outputs && self.keep && self.security.as_ref().is_some_and(crate::security_ui::can_keep);
        Output {
            security: if keep { OutputSecurity::Keep } else { OutputSecurity::Decrypt },
            optimize: None,
            linearize: self.outputs && self.offer_web && self.web_view,
        }
    }

    /// A file dialog or the tool is running (the dialog cannot close).
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Inspecting(_) | Phase::Picking(_) | Phase::Running(_) | Phase::Release)
    }

    /// Nothing started (the fields can be changed).
    pub fn idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    /// Back to the fields (after a report).
    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.error = None;
    }

    pub fn options(&self) -> Options {
        Options { password: self.password.get(), classic: false, replace: self.replace }
    }

    /// Start: `inputs` are opened and inspected first; then `job` writes to
    /// `target`.
    pub fn start(&mut self, wake: &Wake, inputs: Vec<PathBuf>, target: Target, job: Job) {
        self.begin(wake, inputs, target, plain(job), false);
    }

    /// [`Self::start`] for a job that writes as [`Output`] says: an
    /// encrypted input's protection is kept when the user leaves "Keep" on
    /// (and the library can keep it).
    pub fn start_out(&mut self, wake: &Wake, inputs: Vec<PathBuf>, target: Target, job: JobOut) {
        self.begin(wake, inputs, target, job, true);
    }

    fn begin(&mut self, wake: &Wake, inputs: Vec<PathBuf>, target: Target, job: JobOut, outputs: bool) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.inputs = inputs;
        self.target = Some(target);
        self.job = Some(job);
        self.outputs = outputs;
        self.security = None;
        self.keep = true;
        self.replace = false;
        self.retried = false;
        self.inspect(wake);
    }

    fn inspect(&mut self, wake: &Wake) {
        let paths = self.inputs.clone();
        let mut opts = self.options();
        let outputs = self.outputs;
        self.phase = Task::spawn(wake, "pdfrust-tool-inspect", move |_| {
            // A typed password in another normal form (AES-256).
            let mut fixed = None;
            if let (Some(first), Some(pw)) = (paths.first(), opts.password.clone()) {
                if let Ok((_, Some(p))) = crate::security_ui::open_doc(first, Some(&pw)) {
                    opts.password = Some(p.clone());
                    fixed = Some(p);
                }
            }
            let n = pdfrust_edit::inspect(&paths, &opts)?;
            let sec = if outputs && n.encrypted {
                Some(pdfrust_edit::inspect_security(&paths, &opts, &OutputSecurity::Keep)?)
            } else {
                None
            };
            Ok((n, sec, fixed))
        })
        .map_or(Phase::Idle, Phase::Inspecting);
    }

    /// The button that goes on: "Continue…", "Replace", "Try again" (`None`:
    /// the tool's own).
    pub fn pending_label(&self) -> Option<&'static str> {
        match self.phase {
            Phase::Notice(_) => Some(PT::Continue.get()),
            Phase::Exists => Some(PT::Replace.get()),
            Phase::Idle if self.need_password && self.job.is_some() => Some(T::TryAgain.get()),
            _ => None,
        }
    }

    /// The user pressed [`Self::pending_label`].
    pub fn proceed(&mut self, wake: &Wake) {
        match self.phase {
            Phase::Notice(_) => self.ask_target(wake),
            Phase::Exists => {
                self.replace = true;
                self.run(wake);
            }
            Phase::Idle if self.job.is_some() => {
                self.error = None;
                self.inspect(wake);
            }
            _ => {}
        }
    }

    /// Back from a notice or "exists" without writing.
    pub fn back(&mut self) {
        if matches!(self.phase, Phase::Notice(_) | Phase::Exists) {
            self.phase = Phase::Idle;
            self.job = None;
        }
    }

    fn ask_target(&mut self, wake: &Wake) {
        let Some(target) = self.target.clone() else { return };
        let ask = move || match target {
            Target::Over(p) | Target::Given(p) => Some(p),
            Target::AskFile { dir, name } => save_dialog(PT::SaveTitle.get(), PT::Filter.get(), PDF, dir, &name),
            Target::AskOther { dir, name, filter, ext } => save_dialog(PT::SaveTitle.get(), filter, ext, dir, &name),
            Target::AskFolder { dir } => folder_dialog(T::ChooseFolder.get(), dir),
        };
        if matches!(self.target, Some(Target::Over(_) | Target::Given(_))) {
            self.out = ask();
            self.run(wake);
            return;
        }
        self.phase = Task::spawn(wake, "pdfrust-tool-dialog", move |_| ask()).map_or(Phase::Idle, Phase::Picking);
    }

    fn run(&mut self, wake: &Wake) {
        let (Some(job), Some(out)) = (self.job.clone(), self.out.clone()) else {
            self.phase = Phase::Idle;
            return;
        };
        let opts = self.options();
        let output = self.output();
        let over = matches!(self.target, Some(Target::Over(_))).then(|| out.clone());
        self.phase = Task::spawn(wake, "pdfrust-page-tool", move |p| {
            // Writing over the open file: keep the version before it, so
            // "Undo" can put it back (`file_undo`).
            let copy = over.as_deref().filter(|o| o.is_file()).and_then(crate::file_undo::snapshot);
            let r = job(&out, &opts, &output, p).map(|mut d| {
                d.over = over;
                d.kept = output.security == OutputSecurity::Keep && !d.decrypted;
                d
            });
            match (&r, copy) {
                (Ok(Done { over: Some(o), .. }), Some(c)) => crate::file_undo::pushed(o, c),
                (_, Some(c)) => crate::file_undo::discard(&c),
                _ => {}
            }
            r
        })
        .map_or(Phase::Idle, Phase::Running);
    }

    /// Answers of the threads; returns the report once, when the tool is
    /// done.
    pub fn poll(&mut self, wake: &Wake) -> Option<Done> {
        match &mut self.phase {
            Phase::Inspecting(t) => match t.poll() {
                Poll::Pending => {}
                Poll::Lost => self.phase = Phase::Idle,
                Poll::Done(Ok((n, sec, fixed))) => {
                    if let Some(p) = fixed {
                        self.password = Secret(p);
                    }
                    if !sec.as_ref().is_some_and(crate::security_ui::can_keep) {
                        self.keep = false;
                    }
                    self.security = sec;
                    if n.restricted {
                        self.phase = Phase::Idle;
                        self.need_password = true;
                        self.error = Some(T::NoticeRestricted.get().to_owned());
                    } else if (n.encrypted && !self.own_security) || n.signed {
                        self.phase = Phase::Notice(n);
                    } else {
                        self.ask_target(wake);
                    }
                }
                Poll::Done(Err(e)) => self.failed(ProcessError::Edit(e)),
            },
            Phase::Picking(t) => match t.poll() {
                Poll::Pending => {}
                Poll::Done(Some(out)) => {
                    self.out = Some(out);
                    self.run(wake);
                }
                Poll::Done(None) | Poll::Lost => {
                    self.phase = Phase::Idle;
                    self.job = None;
                }
            },
            Phase::Running(t) => match t.poll() {
                Poll::Pending => {}
                Poll::Lost => {
                    self.phase = Phase::Idle;
                    self.job = None;
                }
                Poll::Done(Ok(d)) => {
                    self.phase = Phase::Finished;
                    self.job = None;
                    return Some(d);
                }
                Poll::Done(Err(ProcessError::Edit(EditError::Exists(paths)))) => {
                    self.error = Some(edit_error(&EditError::Exists(paths)));
                    self.phase = Phase::Exists;
                }
                Poll::Done(Err(e)) if retry_after_release(&e, matches!(self.target, Some(Target::Over(_))), self.retried) => {
                    log::info!("page tool: the open file is in use ({e}); letting go of it and writing again");
                    self.phase = Phase::Release;
                    RELEASE.with(|r| r.set(ReleaseState::Wanted));
                }
                Poll::Done(Err(e)) => {
                    if self.retried {
                        // The shown document was let go of: open it again.
                        REOPEN.with(|r| r.set(true));
                    }
                    self.failed(e);
                }
            },
            Phase::Release => {
                if RELEASE.with(|r| r.get()) == ReleaseState::Released {
                    RELEASE.with(|r| r.set(ReleaseState::None));
                    self.retried = true;
                    self.run(wake);
                }
            }
            _ => {}
        }
        None
    }

    fn failed(&mut self, e: ProcessError) {
        use pdfrust_edit::EncryptError;
        self.phase = Phase::Idle;
        let password = matches!(
            e,
            ProcessError::Edit(EditError::Password(_) | EditError::Restricted(_))
                | ProcessError::Encryption(EncryptError::WrongPassword | EncryptError::NotOwner)
        );
        self.need_password |= password;
        if !password {
            self.job = None;
        }
        if !matches!(e, ProcessError::Edit(EditError::Cancelled)) {
            self.error = Some(crate::security_ui::process_error(&e));
        }
    }

    /// Error, notices, progress and the password field (below the tool's
    /// fields).
    pub fn status_ui(&mut self, ui: &mut egui::Ui) {
        if self.offer_web && self.idle() {
            crate::security_ui::web_view_ui(ui, &mut self.web_view);
        }
        let start = ui.next_widget_position();
        if let Some(e) = &self.error {
            ui.add_space(4.0);
            error(ui, e);
        }
        if let Phase::Notice(n) = &self.phase {
            let n = *n;
            ui.add_space(4.0);
            if n.signed {
                ui.add(egui::Label::new(RichText::new(PT::NoticeSigned.get()).color(TEXT)).wrap());
            }
            if n.encrypted && !self.own_security {
                match (&self.security, self.outputs) {
                    // What keeping the protection does, and the choice.
                    (Some(sec), true) => crate::security_ui::keep_ui(ui, &mut self.keep, sec),
                    // (Tools that cannot keep it.)
                    _ => {
                        ui.add(egui::Label::new(RichText::new(PT::NoticeEncrypted.get()).color(TEXT)).wrap());
                    }
                }
            }
            if matches!(self.target, Some(Target::Over(_))) {
                dim(ui, T::OverQuestion.get());
            }
        }
        match &self.phase {
            Phase::Inspecting(_) | Phase::Picking(_) | Phase::Release => {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(PT::Waiting.get()).color(TEXT_DIM)).selectable(false));
            }
            Phase::Running(t) => {
                let (done, total) = t.progress.pages();
                ui.add_space(6.0);
                let label = if t.progress.is_cancelled() {
                    PT::Cancelling.get().to_owned()
                } else if total == 0 {
                    // (Tools that do not count pages.)
                    T::Working.get().to_owned()
                } else {
                    PT::Working.fill(&[&done, &total])
                };
                if total > 0 {
                    ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_height(6.0));
                } else {
                    ui.add(egui::Spinner::new());
                }
                ui.add(egui::Label::new(RichText::new(label).color(TEXT_DIM)).selectable(false));
            }
            _ => {}
        }
        if self.need_password && !self.own_security {
            ui.horizontal(|ui| {
                label(ui, PT::Password.get(), 96.0);
                ui.add_enabled(
                    !self.busy(),
                    TextEdit::singleline(&mut self.password.0)
                        .password(true)
                        .desired_width(220.0)
                        .margin(Margin::symmetric(6, 5))
                        .hint_text(PT::PasswordHint.get()),
                );
            });
        }
        if self.error.is_some() || !self.idle() || self.need_password {
            reveal_notice(ui, start, (std::mem::discriminant(&self.phase), self.error.as_deref()));
        }
    }

    /// While busy or waiting for "Continue": its buttons (Cancel, Continue).
    /// Returns `true` when it drew them (the tool's own are left out).
    pub fn buttons(&mut self, ui: &mut egui::Ui, wake: &Wake) -> bool {
        match &self.phase {
            Phase::Running(t) => {
                let p = t.progress.clone();
                if ui.button(PT::Cancel.get()).clicked() {
                    p.cancel();
                }
                true
            }
            Phase::Inspecting(_) | Phase::Picking(_) => {
                ui.add_enabled(false, Button::new(PT::Cancel.get()));
                true
            }
            Phase::Notice(_) | Phase::Exists => {
                let l = self.pending_label().unwrap_or_default();
                if primary(ui, l).clicked() {
                    self.proceed(wake);
                }
                if ui.button(PT::Cancel.get()).clicked() {
                    self.back();
                }
                true
            }
            _ => false,
        }
    }
}

/// The report of a finished tool; returns whether the dialog is to close.
pub fn done_ui(ui: &mut egui::Ui, d: &Done, actions: &mut Vec<UiAction>) -> bool {
    let one = (d.files.len() == 1).then(|| d.files[0].clone());
    let message = match (&one, &d.over) {
        (Some(f), Some(_)) => T::SavedOver.fill(&[&file_name(f)]),
        (Some(f), None) => PT::Saved.fill(&[&file_name(f)]),
        _ => {
            let folder = d.files.first().and_then(|f| f.parent()).map_or_else(String::new, |d| d.display().to_string());
            PN::SavedParts.count(d.files.len() as u64, &[&folder])
        }
    };
    ui.add(egui::Label::new(RichText::new(message).color(TEXT)).wrap());
    if d.decrypted {
        dim(ui, PT::Decrypted.get());
    }
    if d.kept {
        crate::security_ui::kept_ui(ui);
    }
    if d.signatures_removed {
        dim(ui, PT::SignaturesRemoved.get());
    }
    for n in &d.notes {
        warn(ui, n);
    }
    let pdf = one.as_ref().filter(|f| d.over.is_none() && f.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")));
    if pdf.is_some() {
        dim(ui, PT::OpenQuestion.get());
    }
    button_row(ui, |ui| {
        let mut close = false;
        if let Some(f) = pdf {
            if primary(ui, PT::Open.get()).clicked() {
                actions.push(UiAction::OpenPath(f.clone()));
                close = true;
            }
        }
        if d.over.is_none() && ui.button(PT::Show.get()).clicked() {
            if let Some(f) = d.files.first() {
                reveal(f);
            }
        }
        if ui.button(PT::Close.get()).clicked() {
            close = true;
        }
        close
    })
}

/// A page list typed by the user (`all` of either language), 0-based.
pub fn pages(s: &str, count: usize) -> Result<Vec<usize>, String> {
    pdfrust_edit::parse_pages(&crate::pagetools::text::pages_input(s), count).map_err(|e| crate::pagetools::text::range_error(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_open_file_is_released_and_written_once_more() {
        let busy = ProcessError::Edit(EditError::InUse("a.pdf".into()));
        assert!(retry_after_release(&busy, true, false));
        assert!(!retry_after_release(&busy, true, true), "once");
        assert!(!retry_after_release(&busy, false, false), "another file: the user closes it");
        assert!(!retry_after_release(&ProcessError::Edit(EditError::Cancelled), true, false));
        // The request is taken by the application, then answered.
        RELEASE.with(|r| r.set(ReleaseState::Wanted));
        assert!(take_release_request());
        document_released();
        assert!(!take_release_request());
        assert_eq!(RELEASE.with(|r| r.get()), ReleaseState::Released);
        RELEASE.with(|r| r.set(ReleaseState::None));
        assert!(!take_reopen());
    }

    #[test]
    fn numbers_and_page_lists_are_read() {
        text::check_texts();
        assert_eq!(parse_num(" 12,5 "), Some(12.5));
        assert_eq!(parse_num("x"), None);
        assert_eq!(pages("2-3", 5).unwrap(), vec![1, 2]);
        assert!(pages("9", 5).is_err());
    }

    #[test]
    fn a_flow_writes_after_inspecting() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = temp_file("flow-test", "pdf");
        let wake: Wake = Arc::new(|| {});
        let mut f = WriteFlow::new(None);
        let s = src.clone();
        let job: Job = Arc::new(move |out, opts, p| {
            let doc = pdfrust_edit::Doc::open(&s)?;
            pdfrust_edit::extract_doc(doc, &[0], out, opts, p).map(|o| Done::of(&o))
        });
        f.start(&wake, vec![src], Target::Given(out.clone()), job);
        let mut done = None;
        for _ in 0..500 {
            if let Some(d) = f.poll(&wake) {
                done = Some(d);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let d = done.unwrap_or_else(|| panic!("not done: {:?}", f.error));
        assert_eq!(d.files, vec![out.clone()]);
        assert!(d.over.is_none());
        assert_eq!(pdfrust_edit::Doc::open(&out).unwrap().page_count(), 1);
        let _ = std::fs::remove_file(&out);
    }

    /// An encrypted input: the flow asks first (the notice with "Keep the
    /// protection", on), then writes the file encrypted as the input; and
    /// linearized when "Fast web view" is on.
    #[test]
    fn a_flow_keeps_the_protection() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let enc = temp_file("flow-enc", "pdf");
        let e = pdfrust_edit::Encryption::new(pdfrust_edit::Algorithm::Aes256, "tajna", "vlasnik");
        pdfrust_edit::protect(pdfrust_edit::Doc::open(&src).unwrap(), &enc, &e, &Options::default(), &Progress::new()).unwrap();
        let out = temp_file("flow-kept", "pdf");
        let wake: Wake = Arc::new(|| {});
        let mut f = WriteFlow::new(Some("tajna")).offer_web_view();
        f.web_view = true;
        let s = enc.clone();
        let job: JobOut = Arc::new(move |out, opts, output, p| {
            let doc = pdfrust_edit::Doc::open_with(&s, opts.password.as_deref())?;
            pdfrust_edit::rotate_doc_out(doc, &[0], 90, out, opts, output, p).map(|o| Done::of(&o))
        });
        f.start_out(&wake, vec![enc.clone()], Target::Given(out.clone()), job);
        let mut done = None;
        for _ in 0..500 {
            if f.pending_label().is_some() {
                assert!(f.keep, "kept by default");
                assert!(f.security.as_ref().is_some_and(crate::security_ui::can_keep));
                f.proceed(&wake);
            }
            if let Some(d) = f.poll(&wake) {
                done = Some(d);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let d = done.unwrap_or_else(|| panic!("not done: {:?}", f.error));
        assert!(d.kept && !d.decrypted);
        assert!(matches!(pdfrust_edit::Doc::open(&out), Err(EditError::Password(_))));
        assert!(pdfrust_edit::Doc::open_with(&out, Some("tajna")).unwrap().is_encrypted());
        assert!(pdfrust_edit::check_linearization(&std::fs::read(&out).unwrap(), "tajna").is_ok());
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&enc);
    }
}
