//! Applying redactions: the dialog (the marks per page, the look of the
//! marks, rasterizing, the output file, an explicit confirmation), the
//! worker that runs `pdfrust_edit::redact_doc` and the report.
//!
//! A redaction MARK is an annotation: it covers what is under it on screen,
//! can be removed and changes nothing else. APPLYING the marks writes a new
//! file (by default "<name>-redacted.pdf" next to the original) from which
//! the text, images and drawings under them are removed for good. The
//! original is replaced only when the user chooses its own name and
//! confirms that too. The workers are shared with `sanitize_ui.rs`; the
//! application side is `rewrite_app.rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Align, Button, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use pdfrust_edit::{Doc, Notices, PendingRedaction, Progress, Rasterize, RedactOptions, RedactOutcome};

use crate::edit::EditAction;
use crate::l10n::Text;
use crate::theme::{ACCENT, ACCENT_FILL, DANGER, DANGER_FILL, ON_ACCENT_FILL, RADIUS, TEXT, TEXT_DIM, WARN};
use crate::ui::UiAction;

pub use text::T;

/// What the redaction interface asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum RedactCmd {
    /// "Apply redactions…" (the edits must be saved first).
    Open,
    /// The Redact menu is shown: count the marks of the session.
    Count,
    /// Remove every redaction mark (an undoable annotation change).
    RemoveMarks,
    /// Choose the output file.
    ChooseOutput,
    Apply,
    /// Stop a redaction that runs.
    Cancel,
    Close,
}

/// Results of the redaction and sanitizing workers.
pub enum RewriteEvent {
    /// The marks of the file were counted (`tab`: the tab that asked).
    Counted { tab: u64, job: u64, result: Result<(Vec<PendingRedaction>, Notices), String> },
    Redacted { tab: u64, job: u64, result: Result<RedactOutcome, String> },
    Scanned { tab: u64, job: u64, result: Result<(pdfrust_edit::SanitizeReport, Notices), String> },
    Sanitized { tab: u64, job: u64, result: Result<pdfrust_edit::SanitizeOutcome, String> },
    /// A worker moved on (the progress shown changes).
    Progress,
    /// The output file dialog closed.
    Output { tab: u64, sanitize: bool, path: Option<PathBuf> },
}

/// How workers report back (to the application's event loop).
pub type Send = Arc<dyn Fn(RewriteEvent) + std::marker::Send + Sync>;

/// `<stem><suffix>.pdf` next to `path`.
pub fn default_output(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into());
    path.with_file_name(format!("{stem}{suffix}.pdf"))
}

/// The file name of `p` (its path when it has none).
pub fn file_label(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Whether two paths name the same file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b) || a == b
}

/// Marks per page (page, marks), in page order.
pub fn per_page(pending: &[PendingRedaction]) -> Vec<(usize, usize)> {
    let mut v: Vec<(usize, usize)> = Vec::new();
    for p in pending {
        match v.iter_mut().find(|e| e.0 == p.page) {
            Some(e) => e.1 += 1,
            None => v.push((p.page, 1)),
        }
    }
    v.sort_unstable();
    v
}

/// `(page, marks)` as "p. 1 (2), p. 4 (1)".
pub fn per_page_text(v: &[(usize, usize)]) -> String {
    v.iter().map(|(p, n)| T::PageMarks.fill(&[&(p + 1), n])).collect::<Vec<_>>().join(", ")
}

/// A report, line by line, in the interface language: what was removed,
/// the pages turned into images, every fail-safe notice, and what the new
/// file lost (encryption, signatures).
pub fn report_lines(o: &RedactOutcome) -> Vec<String> {
    let r = &o.report;
    let mut out = vec![T::RAreas.fill(&[&r.areas, &pdfrust_edit::describe_pages(&r.pages)])];
    let counts = [
        (r.glyphs_removed, T::RGlyphs),
        (r.images_redacted, T::RImages),
        (r.images_removed, T::RImagesRemoved),
        (r.paths_removed, T::RPaths),
        (r.paths_clipped + r.shadings_clipped, T::RClipped),
        (r.annotations_removed, T::RAnnots),
        (r.fields_cleared, T::RFields),
        (r.structure_texts_removed, T::RStructure),
    ];
    for (n, t) in counts {
        if n > 0 {
            out.push(t.fill(&[&n]));
        }
    }
    if r.rasterized.is_empty() {
        out.push(T::RNoRaster.get().to_owned());
    } else {
        out.push(T::RRaster.fill(&[&pdfrust_edit::describe_pages(&r.rasterized)]));
    }
    for n in &r.notices {
        out.push(T::RNotice.fill(&[n]));
    }
    if o.outcome.decrypted {
        out.push(T::RDecrypted.get().to_owned());
    }
    if o.outcome.signatures_removed {
        out.push(T::RUnsigned.get().to_owned());
    }
    out
}

/// What writing from a file means (shown before it is written); `keep`:
/// the new file keeps the password protection.
pub fn notice_lines(n: &Notices, keep: bool) -> Vec<&'static str> {
    let mut v = Vec::new();
    if n.encrypted && !keep {
        v.push(T::NEncrypted.get());
    }
    if n.signed {
        v.push(T::NSigned.get());
    }
    if n.restricted {
        v.push(T::NRestricted.get());
    }
    v
}

/// Where the dialog is.
pub enum Stage {
    /// The file's marks are being counted.
    Counting,
    Ready,
    Running,
    Failed(String),
}

/// The "Apply redactions" dialog.
pub struct RedactDialog {
    /// The file the marks are applied from.
    pub source: PathBuf,
    pub stage: Stage,
    /// (page, marks).
    pub per_page: Vec<(usize, usize)>,
    pub notices: Notices,
    /// Colour of the boxes drawn where content was removed (`None`: none).
    pub fill: Option<[f32; 3]>,
    pub overlay: String,
    pub rasterize: Rasterize,
    pub dpi: f32,
    pub out: PathBuf,
    /// "I understand this cannot be undone."
    pub confirm: bool,
    /// The output is the original: replacing it is confirmed too.
    pub replace: bool,
    /// An encrypted document: the new file is encrypted again as it is.
    pub keep_password: bool,
    pub progress: Option<Arc<Progress>>,
    pub job: u64,
}

/// How the new file of a redaction or sanitizing is written: encrypted
/// again as the input (`keep`) or not.
pub fn output(keep: bool) -> pdfrust_edit::Output {
    pdfrust_edit::Output { security: if keep { pdfrust_edit::OutputSecurity::Keep } else { pdfrust_edit::OutputSecurity::Decrypt }, ..Default::default() }
}

/// "Keep the document's password protection" (only for an encrypted one).
pub fn keep_password_ui(ui: &mut egui::Ui, n: &Notices, keep: &mut bool) {
    if n.encrypted {
        ui.checkbox(keep, T::KeepPassword.get());
    }
}

impl RedactDialog {
    pub fn new(source: PathBuf, job: u64) -> Self {
        RedactDialog {
            out: default_output(&source, "-redacted"),
            source,
            stage: Stage::Counting,
            per_page: Vec::new(),
            notices: Notices::default(),
            fill: Some([0.0; 3]),
            overlay: String::new(),
            rasterize: Rasterize::WhenUnsafe,
            dpi: 150.0,
            confirm: false,
            replace: false,
            keep_password: true,
            progress: None,
            job,
        }
    }

    pub fn running(&self) -> bool {
        matches!(self.stage, Stage::Running)
    }

    /// The output replaces the original.
    pub fn in_place(&self) -> bool {
        same_file(&self.out, &self.source)
    }

    pub fn can_apply(&self) -> bool {
        matches!(self.stage, Stage::Ready) && !self.per_page.is_empty() && self.confirm && (!self.in_place() || self.replace)
    }

    pub fn options(&self) -> RedactOptions {
        let overlay = self.overlay.trim();
        RedactOptions {
            fill: self.fill,
            overlay_text: (!overlay.is_empty()).then(|| overlay.to_owned()),
            rasterize: self.rasterize,
            dpi: self.dpi.clamp(72.0, 600.0),
            ..Default::default()
        }
    }

    /// What egui's key needs to know.
    pub fn key(&self) -> (u8, usize, usize) {
        let s = match &self.stage {
            Stage::Counting => 0,
            Stage::Ready => 1,
            Stage::Running => 2,
            Stage::Failed(_) => 4,
        };
        let (d, t) = self.progress.as_ref().map_or((0, 0), |p| p.pages());
        (s, d, t)
    }
}

// ------------------------------------------------------------- workers

fn open(path: &Path, password: Option<&str>) -> Result<Doc, String> {
    Doc::open_with(path, password).map_err(|e| crate::pagetools::text::edit_error(&e))
}

fn base_options(password: Option<String>) -> pdfrust_edit::Options {
    pdfrust_edit::Options { password, ..Default::default() }
}

fn spawn(name: &str, f: impl FnOnce() + std::marker::Send + 'static) -> bool {
    std::thread::Builder::new().name(name.into()).spawn(f).is_ok()
}

/// Count the redaction marks of `path` (and what writing from it means).
pub fn spawn_count(tab: u64, job: u64, path: PathBuf, password: Option<String>, send: Send) -> bool {
    spawn("pdfrust-redact", move || {
        let result = open(&path, password.as_deref()).map(|d| (pdfrust_edit::pending_redactions(&d), d.notices()));
        send(RewriteEvent::Counted { tab, job, result });
    })
}

/// Apply the marks of `path` into `out`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_apply(tab: u64, job: u64, path: PathBuf, out: PathBuf, opts: RedactOptions, password: Option<String>, keep: bool, progress: Arc<Progress>, send: Send) -> bool {
    spawn("pdfrust-redact", move || {
        let result = open(&path, password.as_deref()).and_then(|d| {
            pdfrust_edit::redact_doc_out(d, &out, &opts, &base_options(password), &output(keep), &progress).map_err(|e| crate::security_ui::process_error(&e))
        });
        send(RewriteEvent::Redacted { tab, job, result });
    })
}

/// Scan `path` for hidden information.
pub fn spawn_scan(tab: u64, job: u64, path: PathBuf, password: Option<String>, send: Send) -> bool {
    spawn("pdfrust-sanitize", move || {
        let result = open(&path, password.as_deref()).map(|d| (pdfrust_edit::scan_doc(&d), d.notices()));
        send(RewriteEvent::Scanned { tab, job, result });
    })
}

/// Sanitize `path` into `out`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_sanitize(
    tab: u64,
    job: u64,
    path: PathBuf,
    out: PathBuf,
    opts: pdfrust_edit::SanitizeOptions,
    password: Option<String>,
    keep: bool,
    progress: Arc<Progress>,
    send: Send,
) -> bool {
    spawn("pdfrust-sanitize", move || {
        let result = open(&path, password.as_deref()).and_then(|d| {
            pdfrust_edit::sanitize_doc_out(d, &out, &opts, &base_options(password), &output(keep), &progress).map_err(|e| crate::security_ui::process_error(&e))
        });
        send(RewriteEvent::Sanitized { tab, job, result });
    })
}

// ------------------------------------------------------------- reports

/// A report waiting for the file it belongs to to be shown (it opens in a
/// tab of its own): (file, title, lines).
static REPORT: Mutex<Option<(PathBuf, String, Vec<String>)>> = Mutex::new(None);

pub fn stash_report(path: &Path, title: String, lines: Vec<String>) {
    *REPORT.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_path_buf(), title, lines));
}

/// The report for `path`, once.
pub fn take_report(path: &Path) -> Option<(String, Vec<String>)> {
    let mut r = REPORT.lock().unwrap_or_else(|e| e.into_inner());
    if r.as_ref().is_some_and(|(p, _, _)| same_file(p, path)) {
        return r.take().map(|(_, t, l)| (t, l));
    }
    None
}

// ------------------------------------------------------------- the dialog

/// The dialog's title (also its name for screen readers).
fn heading(ui: &mut egui::Ui, s: &str, color: Color32) {
    ui.add(egui::Label::new(RichText::new(s).font(crate::theme::semibold(crate::theme::TITLE)).color(color)).wrap());
    crate::a11y::dialog_title(ui, s);
    ui.add_space(2.0);
}

fn dim(ui: &mut egui::Ui, s: &str) {
    ui.add(egui::Label::new(RichText::new(s).color(TEXT_DIM)).wrap());
}

/// A coloured swatch button: `on` marks the choice.
fn swatch(ui: &mut egui::Ui, c: Option<[f32; 3]>, on: bool, tip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), egui::Sense::click());
    let p = ui.painter();
    match c {
        Some(c) => {
            let col = Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
            p.rect_filled(rect.shrink(3.0), 3.0, col);
            p.rect_stroke(rect.shrink(3.0), 3.0, Stroke::new(1.0, *TEXT_DIM), egui::StrokeKind::Inside);
        }
        None => {
            p.rect_stroke(rect.shrink(3.0), 3.0, Stroke::new(1.0, *TEXT_DIM), egui::StrokeKind::Inside);
            p.line_segment([rect.shrink(4.0).left_bottom(), rect.shrink(4.0).right_top()], Stroke::new(1.2, *DANGER));
        }
    }
    if on {
        p.rect_stroke(rect, 4.0, Stroke::new(2.0, *ACCENT), egui::StrokeKind::Inside);
    }
    resp.on_hover_text(tip).clicked()
}

fn buttons(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), f);
}

/// A filled button for the step that matters; `danger` in the warning colour.
pub fn primary(ui: &mut egui::Ui, label: &str, enabled: bool, danger: bool) -> bool {
    let fill = if danger { *DANGER_FILL } else { *ACCENT_FILL };
    let r = ui.add_enabled(
        enabled,
        Button::new(RichText::new(label).font(crate::theme::semibold(crate::theme::BODY)).color(ON_ACCENT_FILL))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(RADIUS))
            .min_size(Vec2::new(72.0, 30.0)),
    );
    if enabled {
        crate::a11y::default_button(&r);
    }
    r.clicked()
}

/// A modal dialog in the editor's style, `width` wide (less in a narrow
/// window).
pub fn modal<R>(ctx: &egui::Context, id: &str, width: f32, body: impl FnOnce(&mut egui::Ui) -> R) -> egui::ModalResponse<R> {
    let width = crate::toolkit::dialog_width(ctx, width);
    egui::Modal::new(egui::Id::unique(id)).frame(crate::toolkit::dialog_frame(ctx)).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 6.0;
        body(ui)
    })
}

/// A list of report lines in a scrolling box (as tall as the window
/// allows).
pub fn report_box(ui: &mut egui::Ui, lines: &[String]) {
    let h = crate::toolkit::list_height(ui.ctx(), 0.45, 300.0, 480.0);
    crate::toolkit::scroll(ui, "pdfrust-report-box", h, |ui| {
        for l in lines {
            ui.add(egui::Label::new(RichText::new(l).color(TEXT)).wrap());
        }
    });
}

pub fn show(ctx: &egui::Context, d: &mut RedactDialog, actions: &mut Vec<UiAction>) {
    let mut act = |c: RedactCmd| actions.push(UiAction::Edit(EditAction::Redact(c)));
    let name = file_label(&d.out);
    let r = modal(ctx, "pdfrust-redact-dialog", 500.0, |ui| {
        match &d.stage {
            Stage::Counting => {
                heading(ui, T::Title.get(), *TEXT);
                ui.horizontal(|ui| {
                    ui.spinner();
                    dim(ui, T::Counting.get());
                });
                buttons(ui, |ui| {
                    if ui.button(T::Cancel.get()).clicked() {
                        act(RedactCmd::Close);
                    }
                });
            }
            Stage::Ready => {
                heading(ui, T::Title.get(), *TEXT);
                dim(ui, T::Explain.get());
                ui.add_space(4.0);
                if d.per_page.is_empty() {
                    ui.label(RichText::new(T::NoMarks.get()).color(*WARN));
                } else {
                    let total: usize = d.per_page.iter().map(|p| p.1).sum();
                    ui.label(RichText::new(T::Marks.fill(&[&total, &d.per_page.len()])).color(TEXT).strong());
                    ui.add(egui::Label::new(RichText::new(per_page_text(&d.per_page)).size(crate::theme::LABEL).color(TEXT_DIM)).wrap());
                }
                for n in notice_lines(&d.notices, d.keep_password) {
                    ui.label(RichText::new(n).color(*WARN));
                }
                keep_password_ui(ui, &d.notices, &mut d.keep_password);
                ui.add_space(6.0);
                egui::Grid::new("pdfrust-redact-opts").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(T::Fill.get());
                    ui.horizontal(|ui| {
                        for (c, tip) in [(Some([0.0; 3]), T::Black.get()), (Some([1.0; 3]), T::White.get()), (Some([0.5; 3]), T::Grey.get()), (None, T::NoFill.get())] {
                            if swatch(ui, c, d.fill == c, tip) {
                                d.fill = c;
                            }
                        }
                    });
                    ui.end_row();
                    ui.label(T::Overlay.get());
                    ui.add(egui::TextEdit::singleline(&mut d.overlay).margin(Margin::symmetric(8, 5)).hint_text(T::OverlayHint.get()).desired_width(240.0));
                    ui.end_row();
                    ui.label(T::Rasterize.get());
                    egui::ComboBox::from_id_salt("pdfrust-redact-raster")
                        .width(240.0)
                        .selected_text(raster_name(d.rasterize))
                        .show_ui(ui, |ui| {
                            for r in [Rasterize::WhenUnsafe, Rasterize::Always, Rasterize::Never] {
                                ui.selectable_value(&mut d.rasterize, r, raster_name(r));
                            }
                        });
                    ui.end_row();
                    if d.rasterize != Rasterize::Never {
                        ui.label(T::Dpi.get());
                        ui.add(egui::Slider::new(&mut d.dpi, 72.0..=600.0).step_by(1.0).suffix(" dpi"));
                        ui.end_row();
                    }
                    ui.label(T::Output.get());
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(&name).color(TEXT)).truncate());
                        if ui.button(T::Change.get()).clicked() {
                            act(RedactCmd::ChooseOutput);
                        }
                    });
                    ui.end_row();
                });
                ui.add_space(6.0);
                if d.in_place() {
                    ui.checkbox(&mut d.replace, RichText::new(T::ReplaceOriginal.get()).color(*DANGER));
                }
                ui.checkbox(&mut d.confirm, RichText::new(T::Confirm.get()).color(TEXT));
                ui.add_space(8.0);
                buttons(ui, |ui| {
                    if primary(ui, T::Apply.get(), d.can_apply(), true) {
                        act(RedactCmd::Apply);
                    }
                    if ui.button(T::Cancel.get()).clicked() {
                        act(RedactCmd::Close);
                    }
                });
            }
            Stage::Running => {
                heading(ui, T::Title.get(), *TEXT);
                let (done, total) = d.progress.as_ref().map_or((0, 0), |p| p.pages());
                let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(frac).text(T::Running.fill(&[&done, &total])));
                buttons(ui, |ui| {
                    if ui.button(T::Stop.get()).clicked() {
                        act(RedactCmd::Cancel);
                    }
                });
            }
            Stage::Failed(msg) => {
                heading(ui, T::FailedTitle.get(), *DANGER);
                dim(ui, msg);
                dim(ui, T::OriginalSafe.get());
                buttons(ui, |ui| {
                    if ui.button(T::Close.get()).clicked() {
                        act(RedactCmd::Close);
                    }
                });
            }
        }
    });
    if r.should_close() && !d.running() {
        act(RedactCmd::Close);
    }
}

fn raster_name(r: Rasterize) -> &'static str {
    match r {
        Rasterize::WhenUnsafe => T::RasterUnsafe.get(),
        Rasterize::Always => T::RasterAlways.get(),
        Rasterize::Never => T::RasterNever.get(),
    }
}

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Redact", "Redigiranje";
        MenuMark = "Mark for redaction", "Označi za redigiranje";
        MenuMarkSearch = "Mark all search results", "Označi sve rezultate pretraživanja";
        MenuApply = "Apply redactions…", "Primijeni redigiranje…";
        MenuRemoveMarks = "Remove all redaction marks", "Ukloni sve oznake redigiranja";
        MenuSanitize = "Remove hidden information…", "Ukloni skrivene podatke…";
        // {0}: marks.
        MenuMarks = "{0} marks (not applied yet)", "Oznaka: {0} (još nisu primijenjene)";
        MarkTip = "A mark only covers content on screen; it can be removed. Applying the marks removes the content for good.", "Oznaka samo prekriva sadržaj na zaslonu i može se ukloniti. Primjena oznaka trajno uklanja sadržaj.";

        Title = "Apply redactions (permanent)", "Primjena redigiranja (trajno)";
        Explain = "Redaction marks only cover content on screen and can still be removed. Applying them writes a new file from which the text, images and drawings under the marks are removed for good. This cannot be undone.", "Oznake redigiranja samo prekrivaju sadržaj na zaslonu i još se mogu ukloniti. Primjena zapisuje novu datoteku iz koje se tekst, slike i crteži ispod oznaka trajno uklanjaju. To nije moguće poništiti.";
        Counting = "Reading the redaction marks…", "Čitanje oznaka redigiranja…";
        NoMarks = "This document has no redaction marks. Mark content with the redaction tool first.", "Ovaj dokument nema oznaka redigiranja. Najprije označite sadržaj alatom za redigiranje.";
        // {0}: marks, {1}: pages.
        Marks = "{0} marks on {1} pages", "Oznaka: {0}, stranica: {1}";
        // {0}: page, {1}: marks.
        PageMarks = "p. {0} ({1})", "str. {0} ({1})";
        Fill = "Box colour", "Boja okvira";
        Black = "Black", "Crna";
        White = "White", "Bijela";
        Grey = "Grey", "Siva";
        NoFill = "No box (only remove)", "Bez okvira (samo ukloni)";
        Overlay = "Text in the box", "Tekst u okviru";
        OverlayHint = "e.g. REDACTED", "npr. REDIGIRANO";
        Rasterize = "Pages as images", "Stranice kao slike";
        RasterUnsafe = "Only when needed for safety", "Samo kad je potrebno radi sigurnosti";
        RasterAlways = "Always (every redacted page)", "Uvijek (svaka redigirana stranica)";
        RasterNever = "Never (remove what is unsure)", "Nikad (ukloni ono što je nesigurno)";
        Dpi = "Resolution", "Razlučivost";
        Output = "New file", "Nova datoteka";
        Change = "Change…", "Promijeni…";
        ReplaceOriginal = "Replace the original file (it cannot be recovered)", "Zamijeni izvornu datoteku (ne može se vratiti)";
        Confirm = "I understand that the marked content is removed permanently.", "Razumijem da se označeni sadržaj trajno uklanja.";
        Apply = "Apply redactions", "Primijeni redigiranje";
        Cancel = "Cancel", "Odustani";
        Stop = "Stop", "Zaustavi";
        Close = "Close", "Zatvori";
        // {0}: pages done, {1}: pages.
        Running = "Redacting… {0} / {1}", "Redigiranje… {0} / {1}";
        DoneTitle = "Redactions applied", "Redigiranje primijenjeno";
        // {0}: file name.
        DoneBody = "Written to {0}. Check it before you share it.", "Zapisano u {0}. Provjerite ga prije dijeljenja.";
        FailedTitle = "The redactions were not applied", "Redigiranje nije primijenjeno";
        OriginalSafe = "Nothing was written; the original file is unchanged.", "Ništa nije zapisano; izvorna datoteka je nepromijenjena.";
        SaveFirstTitle = "Save your changes first", "Najprije spremite promjene";
        SaveFirstBody = "Redactions are applied to the file as it is saved; save your changes (or undo them) first.", "Redigiranje se primjenjuje na datoteku kako je spremljena; najprije spremite promjene (ili ih poništite).";
        NoFile = "This document is not a file on disk.", "Ovaj dokument nije datoteka na disku.";
        OutputTitle = "Save the redacted file as", "Spremi redigiranu datoteku kao";

        // The report. {0}: count.
        // {0}: areas, {1}: pages.
        RAreas = "Areas applied: {0} (pages {1})", "Primijenjena područja: {0} (stranice {1})";
        RGlyphs = "Text characters removed: {0}", "Uklonjeni znakovi teksta: {0}";
        RImages = "Images blanked under the marks: {0}", "Slike izbrisane ispod oznaka: {0}";
        RImagesRemoved = "Images removed (could not be read): {0}", "Uklonjene slike (nije ih moguće pročitati): {0}";
        RPaths = "Drawings removed: {0}", "Uklonjeni crteži: {0}";
        RClipped = "Drawings cut at the marks: {0}", "Crteži odrezani na oznakama: {0}";
        RAnnots = "Annotations removed: {0}", "Uklonjene bilješke: {0}";
        RFields = "Form fields cleared: {0}", "Ispražnjena polja obrasca: {0}";
        RStructure = "Alternative texts removed: {0}", "Uklonjeni zamjenski tekstovi: {0}";
        // {0}: pages.
        RRaster = "Pages replaced by an image: {0}", "Stranice zamijenjene slikom: {0}";
        RNoRaster = "No page was replaced by an image.", "Nijedna stranica nije zamijenjena slikom.";
        // {0}: the library's notice.
        RNotice = "Fail-safe: {0}", "Sigurnosno uklanjanje: {0}";
        RDecrypted = "The new file is not encrypted.", "Nova datoteka nije šifrirana.";
        RUnsigned = "The digital signatures of the original are not in the new file.", "Digitalni potpisi izvornika nisu u novoj datoteci.";

        // Before writing.
        NEncrypted = "This document is encrypted; the new file will not be.", "Ovaj je dokument šifriran; nova datoteka neće biti.";
        KeepPassword = "Keep the document's password protection", "Zadrži zaštitu dokumenta lozinkom";
        NSigned = "This document is signed; the new file will have no signatures.", "Ovaj je dokument potpisan; nova datoteka neće imati potpise.";
        NRestricted = "The document's permissions do not allow this without its owner password.", "Dozvole dokumenta to ne dopuštaju bez lozinke vlasnika.";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names_and_marks_per_page() {
        let p = Path::new("C:/docs/ugovor.pdf");
        assert_eq!(default_output(p, "-redacted"), Path::new("C:/docs/ugovor-redacted.pdf"));
        assert_eq!(default_output(Path::new("x"), "-sanitized"), Path::new("x-sanitized.pdf"));
        let m = |page| PendingRedaction { page, rects: vec![[0.0, 0.0, 1.0, 1.0]], fill: None, overlay: None };
        let v = per_page(&[m(3), m(0), m(3)]);
        assert_eq!(v, vec![(0, 1), (3, 2)]);
        assert_eq!(per_page_text(&v), "p. 1 (1), p. 4 (2)");
    }

    #[test]
    fn applying_needs_marks_a_confirmation_and_another_name() {
        let mut d = RedactDialog::new(PathBuf::from("C:/docs/a.pdf"), 1);
        assert_eq!(d.out, Path::new("C:/docs/a-redacted.pdf"));
        assert!(!d.can_apply(), "still counting");
        d.stage = Stage::Ready;
        assert!(!d.can_apply(), "no marks");
        d.per_page = vec![(0, 2)];
        assert!(!d.can_apply(), "not confirmed");
        d.confirm = true;
        assert!(d.can_apply());
        // Over the original: only with that confirmed too.
        d.out = d.source.clone();
        assert!(d.in_place() && !d.can_apply());
        d.replace = true;
        assert!(d.can_apply());
        let o = d.options();
        assert_eq!(o.fill, Some([0.0; 3]));
        assert!(o.apply_annotations && o.overlay_text.is_none() && o.sanitize.is_none());
        d.overlay = "  REDACTED ".into();
        assert_eq!(d.options().overlay_text.as_deref(), Some("REDACTED"));
    }

    #[test]
    fn the_report_names_rasterized_pages_and_every_notice() {
        let report = pdfrust_edit::RedactReport {
            pages: vec![0, 2],
            areas: 3,
            glyphs_removed: 40,
            rasterized: vec![2],
            notices: vec!["page 3: a shading could not be rewritten".into()],
            ..Default::default()
        };
        let o = RedactOutcome {
            outcome: pdfrust_edit::Outcome { files: vec![PathBuf::from("a-redacted.pdf")], pages: 3, bytes: 10, decrypted: false, signatures_removed: true },
            report,
        };
        let l = report_lines(&o);
        assert_eq!(l[0], "Areas applied: 3 (pages 1, 3)");
        assert!(l.contains(&"Text characters removed: 40".to_string()));
        assert!(l.contains(&"Pages replaced by an image: 3".to_string()));
        assert!(l.contains(&"Fail-safe: page 3: a shading could not be rewritten".to_string()));
        assert!(l.last().unwrap().contains("signatures"));
        assert!(!l.iter().any(|x| x.contains("encrypted")));
    }

    #[test]
    fn an_encrypted_document_keeps_its_password_when_asked() {
        let n = Notices { encrypted: true, ..Default::default() };
        assert!(notice_lines(&n, false).contains(&T::NEncrypted.get()));
        assert!(notice_lines(&n, true).is_empty(), "kept: nothing to warn about");
        assert_eq!(output(true).security, pdfrust_edit::OutputSecurity::Keep);
        assert_eq!(output(false).security, pdfrust_edit::OutputSecurity::Decrypt);
        assert!(RedactDialog::new(PathBuf::from("a.pdf"), 1).keep_password, "kept by default");
    }

    #[test]
    fn reports_wait_for_their_file() {
        stash_report(Path::new("C:/x/b-redacted.pdf"), "t".into(), vec!["l".into()]);
        assert!(take_report(Path::new("C:/x/other.pdf")).is_none());
        assert_eq!(take_report(Path::new("C:/x/b-redacted.pdf")).map(|r| r.1), Some(vec!["l".to_string()]));
        assert!(take_report(Path::new("C:/x/b-redacted.pdf")).is_none(), "once");
    }
}
