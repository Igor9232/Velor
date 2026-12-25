//! File → Compare documents…: the setup dialog (which two versions, the
//! options), the comparison running on a worker with its progress, and the
//! compare view — the two versions side by side, old on the left and new on
//! the right, with the changes marked (deleted red on the left, inserted
//! green on the right, replaced amber and moved blue on both), the list of
//! changes, next / previous change (F7 / Shift+F7), filters, the report and
//! an annotated copy.
//!
//! The pages of the compare view are CPU renderings (`compare_worker.rs`),
//! made at the width they are shown at and again after zooming: the GPU
//! engine shows one document per window. A child of `app` (`app.rs` calls
//! [`App::compare_frame`], [`App::compare_modal`] and [`CompareUi::show`]).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::{Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use pdfrust_core::PageSource;
use pdfrust_scene::compare::{Change, ChangeKind, CompareOptions, DocChangeKind, Note, PageAlignment, ReportFormat, ReportLabels};

use super::{App, AppEvent};
use crate::compare_worker::{self as worker, ImageKey, Images, OpenError, Outcome, Side};
use crate::icons::Icon;
use crate::l10n::Text;
use crate::theme::{ACCENT_SOFT, CANVAS_BG, CHROME_BG, CHROME_EDGE, HOVER, PAGE_EDGE, TEXT, TEXT_DIM};
use crate::toolkit::{self, Poll, Task, Wake};
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Compare documents…", "Usporedi dokumente…";
        Title = "Compare documents", "Usporedba dokumenata";
        Intro = "Shows what changed between two versions of a document: text, pages and graphics.", "Prikazuje što se promijenilo između dviju inačica dokumenta: tekst, stranice i grafika.";
        OldSide = "Old version (left)", "Starija inačica (lijevo)";
        NewSide = "New version (right)", "Novija inačica (desno)";
        ChooseFile = "Choose a file…", "Odaberi datoteku…";
        // {0}: a file name.
        Saved = "{0} — as saved", "{0} — spremljena inačica";
        Edited = "{0} — with unsaved changes", "{0} — s nespremljenim promjenama";
        OpenTab = "{0} (open)", "{0} (otvoren)";
        // {0}: a file name, {1}: the revision, {2}: how many there are.
        Revision = "{0} — revision {1} of {2}", "{0} — inačica {1} od {2}";
        NotChosen = "Not chosen", "Nije odabrano";
        Options = "Options", "Mogućnosti";
        MatchPages = "Match pages by their content (finds inserted and moved pages)", "Upari stranice po sadržaju (pronalazi umetnute i premještene stranice)";
        IgnoreCase = "Ignore upper and lower case", "Zanemari velika i mala slova";
        IgnoreWhitespace = "Ignore spaces between words", "Zanemari razmake između riječi";
        IgnoreDiacritics = "Ignore diacritics (č = c)", "Zanemari dijakritičke znakove (č = c)";
        IgnoreHeaders = "Ignore running headers and footers", "Zanemari zaglavlja i podnožja";
        IgnorePageNumbers = "Ignore page numbers", "Zanemari brojeve stranica";
        Graphics = "Compare graphics and images too", "Usporedi i grafiku i slike";
        Compare = "Compare", "Usporedi";
        CompareAgain = "Compare again", "Ponovno usporedi";
        Cancel = "Cancel", "Odustani";
        Close = "Close", "Zatvori";
        Working = "Comparing…", "Uspoređujem…";
        Opening = "Opening the documents…", "Otvaram dokumente…";
        NeedBoth = "Choose both versions.", "Odaberite obje inačice.";
        Same = "Choose two different versions.", "Odaberite dvije različite inačice.";
        // {0}: a file name.
        Password = "{0} is protected by a password. Show it in its tab and compare from there (the shown document is compared as it is open).", "Datoteka {0} zaštićena je lozinkom. Prikažite je u njezinoj kartici i usporedite odande (prikazani se dokument uspoređuje onakav kakav je otvoren).";
        // {0}: a file name, {1}: the reason.
        OpenFailed = "{0} could not be opened: {1}", "Datoteku {0} nije moguće otvoriti: {1}";
        Lost = "The comparison stopped unexpectedly.", "Usporedba se neočekivano prekinula.";
        // {0}, {1}: the two file names.
        ViewTitle = "{0}  \u{2194}  {1}", "{0}  \u{2194}  {1}";
        Changes = "Changes", "Promjene";
        NoChanges = "No differences found.", "Nisu pronađene razlike.";
        PrevTip = "Previous change (Shift+F7)", "Prethodna promjena (Shift+F7)";
        NextTip = "Next change (F7)", "Sljedeća promjena (F7)";
        Prev = "Previous", "Prethodna";
        Next = "Next", "Sljedeća";
        Linked = "Scroll together", "Pomiči zajedno";
        LinkedTip = "Scroll and zoom both versions together, page beside its counterpart", "Pomiči i povećavaj obje inačice zajedno, stranicu uz njezin par";
        ZoomIn = "Zoom in (Ctrl+wheel)", "Povećaj (Ctrl+kotačić)";
        ZoomOut = "Zoom out (Ctrl+wheel)", "Smanji (Ctrl+kotačić)";
        Fit = "Fit width", "Prilagodi širini";
        Show = "Show", "Prikaži";
        SaveReport = "Save report…", "Spremi izvješće…";
        Export = "Export annotated copy…", "Izvezi označenu kopiju…";
        ExportTip = "A copy of the new version with every change highlighted and commented", "Kopija novije inačice u kojoj je svaka promjena istaknuta i komentirana";
        ExportNeedsFile = "An annotated copy is made from a saved file; the new version is not one (unsaved changes or an earlier revision).", "Označena kopija izrađuje se iz spremljene datoteke, a novija inačica to nije (nespremljene promjene ili ranija inačica).";
        Markdown = "Markdown", "Markdown";
        TextFile = "Text", "Tekst";
        PdfFiles = "PDF documents", "PDF dokumenti";
        // {0}: a file name.
        SavedTo = "Saved {0}.", "Spremljeno: {0}.";
        // {0}: a file name, {1}: how many annotations.
        Exported = "Saved {0} with {1} annotations.", "Spremljeno: {0}, oznaka: {1}.";
        // {0}: the reason.
        WriteFailed = "Could not write the file: {0}", "Datoteku nije moguće zapisati: {0}";
        // {0}: what is missing.
        Incomplete = "Incomplete: {0}", "Nepotpuno: {0}";
        Document = "Document", "Dokument";
        OnlyOld = "Only in the old version", "Samo u starijoj inačici";
        OnlyNew = "Only in the new version", "Samo u novijoj inačici";
        // {0}: a page number.
        PageN = "page {0}", "str. {0}";
        MovedFrom = "from page {0}", "sa str. {0}";
        Old = "Old", "Starija";
        New = "New", "Novija";
        Summary = "Summary", "Sažetak";
        Pages = "pages", "stranica";
        Page = "Page", "Stranica";
        ChangedPages = "Changed pages", "Promijenjene stranice";
        NoneWord = "none", "nijedna";
        Inserted = "Inserted", "Umetnuto";
        Deleted = "Deleted", "Izbrisano";
        Replaced = "Replaced", "Zamijenjeno";
        Moved = "Moved", "Premješteno";
        PageInserted = "Page inserted", "Umetnuta stranica";
        PageDeleted = "Page deleted", "Izbrisana stranica";
        PageMoved = "Page moved", "Premještena stranica";
        PageSize = "Page size", "Veličina stranice";
        PageRotation = "Page rotation", "Zakretanje stranice";
        Visual = "Graphics", "Grafika";
        Metadata = "Metadata", "Metapodaci";
        Outline = "Bookmarks", "Knjižne oznake";
        Attachments = "Attachments", "Privici";
        Comments = "Comments", "Komentari";
        Fields = "Form fields", "Polja obrasca";
        NoteTokens = "too much text; later pages were not compared", "previše teksta; kasnije stranice nisu uspoređene";
        NoteTime = "the time limit was reached", "dosegnuto je vremensko ograničenje";
        NoteChanges = "too many differences; the rest are not listed", "previše razlika; ostale nisu navedene";
        NoteAlign = "too many pages to match by content; compared page by page", "previše stranica za uparivanje po sadržaju; uspoređeno stranicu po stranicu";
        NoteDiff = "heavily changed passages are shown as one replacement", "jako izmijenjeni odlomci prikazani su kao jedna zamjena";
        NoteRegions = "some pages have more changed regions than shown", "neke stranice imaju više promijenjenih područja nego što je prikazano";
        NoteCancelled = "cancelled", "otkazano";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

fn kind_name(k: ChangeKind) -> &'static str {
    match k {
        ChangeKind::Inserted => T::Inserted.get(),
        ChangeKind::Deleted => T::Deleted.get(),
        ChangeKind::Replaced => T::Replaced.get(),
        ChangeKind::Moved => T::Moved.get(),
        ChangeKind::PageInserted => T::PageInserted.get(),
        ChangeKind::PageDeleted => T::PageDeleted.get(),
        ChangeKind::PageMoved => T::PageMoved.get(),
        ChangeKind::PageSize => T::PageSize.get(),
        ChangeKind::PageRotation => T::PageRotation.get(),
        ChangeKind::Visual => T::Visual.get(),
    }
}

fn doc_kind_name(k: DocChangeKind) -> &'static str {
    match k {
        DocChangeKind::Metadata => T::Metadata.get(),
        DocChangeKind::Outline => T::Outline.get(),
        DocChangeKind::Attachment => T::Attachments.get(),
        DocChangeKind::Comment => T::Comments.get(),
        DocChangeKind::FormField => T::Fields.get(),
    }
}

fn note_text(n: Note) -> &'static str {
    match n {
        Note::TokenLimit => T::NoteTokens.get(),
        Note::TimeLimit => T::NoteTime.get(),
        Note::ChangeLimit => T::NoteChanges.get(),
        Note::AlignmentSimplified => T::NoteAlign.get(),
        Note::DiffSimplified => T::NoteDiff.get(),
        Note::RegionLimit => T::NoteRegions.get(),
        Note::Cancelled => T::NoteCancelled.get(),
    }
}

/// The report's words in the interface language.
pub fn report_labels() -> ReportLabels {
    let s = |t: T| t.get().to_owned();
    ReportLabels {
        title: s(T::Title),
        old: s(T::Old),
        new: s(T::New),
        summary: s(T::Summary),
        pages: s(T::Pages),
        page: s(T::Page),
        no_differences: s(T::NoChanges),
        document: s(T::Document),
        truncated: T::Incomplete.fill(&[&""]).trim_end().trim_end_matches(':').to_owned() + ":",
        kinds: ChangeKind::ALL.map(|k| kind_name(k).to_owned()),
        doc_kinds: DocChangeKind::ALL.map(|k| doc_kind_name(k).to_owned()),
        notes: [Note::TokenLimit, Note::TimeLimit, Note::ChangeLimit, Note::AlignmentSimplified, Note::DiffSimplified, Note::RegionLimit, Note::Cancelled]
            .map(|n| note_text(n).to_owned()),
        changed_pages: s(T::ChangedPages),
        none: s(T::NoneWord),
    }
}

/// A change in one line ("Replaced: “a” → “b”"), for the list and the
/// annotations of the annotated copy.
pub fn describe(c: &Change) -> String {
    let q = |s: &str| format!("\u{201c}{}\u{201d}", s.replace('\n', " "));
    let k = kind_name(c.kind);
    match c.kind {
        ChangeKind::Inserted | ChangeKind::PageInserted if !c.new_text.is_empty() => format!("{k}: {}", q(&c.new_text)),
        ChangeKind::Deleted | ChangeKind::PageDeleted if !c.old_text.is_empty() => format!("{k}: {}", q(&c.old_text)),
        ChangeKind::Replaced => format!("{k}: {} \u{2192} {}", q(&c.old_text), q(&c.new_text)),
        ChangeKind::Moved => {
            let from = c.old_page.map(|p| format!(" ({})", T::MovedFrom.fill(&[&(p + 1)]))).unwrap_or_default();
            format!("{k}{from}: {}", q(&c.new_text))
        }
        ChangeKind::PageSize | ChangeKind::PageRotation => format!("{k}: {} \u{2192} {}", c.old_text, c.new_text),
        _ => k.to_owned(),
    }
}

/// The colour of a kind of change: strong (outlines, the list's dot).
fn color(k: ChangeKind) -> Color32 {
    let [r, g, b] = worker::kind_color(k);
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

fn tint(k: ChangeKind, alpha: u8) -> Color32 {
    let c = color(k);
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

/// File → Compare documents… asked for (set by the menu, taken each frame).
static REQUEST: AtomicBool = AtomicBool::new(false);

/// Open the "Compare documents…" dialog (from the command palette).
pub fn request_open() {
    REQUEST.store(true, Ordering::Relaxed);
}

/// The menu item (under the page tools of the File menu).
pub fn menu_item(ui: &mut egui::Ui, has_doc: bool) {
    let _ = has_doc;
    if crate::ui::menu_item(ui, T::Menu.get(), "", false) {
        REQUEST.store(true, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ state

struct Candidate {
    label: String,
    side: Side,
}

struct Setup {
    candidates: Vec<Candidate>,
    old: Option<usize>,
    new: Option<usize>,
    opts: CompareOptions,
    error: Option<String>,
    /// A file dialog open for the old (`true`) or the new side.
    pick: Option<(bool, Task<Option<PathBuf>>)>,
    /// The shown file's earlier revisions being looked for.
    revisions: Option<(PathBuf, String, Task<Vec<usize>>)>,
}

struct Job {
    task: Task<Result<Outcome, OpenError>>,
    cancel: Arc<AtomicBool>,
    opts: CompareOptions,
    sides: (Side, Side),
}

struct View {
    out: Outcome,
    opts: CompareOptions,
    sides: (Side, Side),
    images: Option<Images>,
    textures: HashMap<(u8, usize), (u32, egui::TextureHandle)>,
    lru: VecDeque<(u8, usize)>,
    sent: Vec<ImageKey>,
    linked: bool,
    zoom: f32,
    filter: [bool; 10],
    show_doc: bool,
    selected: Option<usize>,
    /// Bring the selected change into view (both sides).
    reveal: bool,
    by_old: HashMap<usize, Vec<usize>>,
    by_new: HashMap<usize, Vec<usize>>,
    message: Option<String>,
    busy: Option<Task<Option<String>>>,
    options_open: bool,
}

/// Textures of pages kept at most.
const MAX_TEXTURES: usize = 48;
/// Width of the list of changes.
const LIST_W: f32 = 300.0;
const GAP: f32 = 16.0;

#[derive(Default)]
pub(super) struct CompareUi {
    setup: Option<Setup>,
    job: Option<Job>,
    view: Option<View>,
    wake: Option<Wake>,
    /// "Compare again" from the view: start with these.
    restart: Option<(Side, Side, CompareOptions)>,
}

impl CompareUi {
    /// Takes the keyboard and the pointer (the app's shortcuts wait).
    pub(super) fn modal(&self) -> bool {
        self.setup.is_some() || self.job.is_some() || self.view.is_some()
    }
}

fn default_options() -> CompareOptions {
    CompareOptions { ignore_page_numbers: true, ..Default::default() }
}

impl App {
    /// Each frame: a request from the menu, the tasks of the dialog, the
    /// comparison finished.
    pub(super) fn compare_frame(&mut self) {
        if self.compare.wake.is_none() {
            let proxy = self.proxy.clone();
            self.compare.wake = Some(Arc::new(move || {
                let _ = proxy.send_event(AppEvent::PageTools);
            }));
        }
        let Some(wake) = self.compare.wake.clone() else { return };
        if REQUEST.swap(false, Ordering::Relaxed) && !self.compare.modal() {
            self.compare.setup = Some(self.compare_setup(&wake));
            self.ui_changed();
        }
        if let Some((old, new, opts)) = self.compare.restart.take() {
            self.compare.start(old, new, opts, &wake);
        }
        let mut changed = false;
        if let Some(s) = &mut self.compare.setup {
            if let Some((old, task)) = &mut s.pick {
                match task.poll() {
                    Poll::Pending => {}
                    Poll::Done(path) => {
                        let is_old = *old;
                        s.pick = None;
                        if let Some(p) = path {
                            s.candidates.push(Candidate { label: toolkit::file_name(&p), side: Side::File(p) });
                            let k = s.candidates.len() - 1;
                            if is_old {
                                s.old = Some(k);
                            } else {
                                s.new = Some(k);
                            }
                        }
                        changed = true;
                    }
                    Poll::Lost => s.pick = None,
                }
            }
            if let Some((path, name, task)) = &mut s.revisions {
                let done = match task.poll() {
                    Poll::Pending => None,
                    Poll::Done(l) => Some(l),
                    Poll::Lost => Some(Vec::new()),
                };
                if let Some(list) = done {
                    let total = list.len() + 1;
                    for (k, &len) in list.iter().enumerate() {
                        s.candidates.push(Candidate {
                            label: T::Revision.fill(&[name, &(k + 1), &total]),
                            side: Side::Revision { path: path.clone(), len, number: k + 1 },
                        });
                    }
                    // No other old version chosen: the latest earlier revision.
                    if s.old.is_none() && !list.is_empty() {
                        s.old = Some(s.candidates.len() - 1);
                    }
                    s.revisions = None;
                    changed = true;
                }
            }
        }
        if let Some(j) = &mut self.compare.job {
            match j.task.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    let j = self.compare.job.take().unwrap();
                    match r {
                        Ok(out) => self.compare.open_view(out, j.opts, j.sides, &wake),
                        Err(e) => {
                            let msg = match e {
                                OpenError::Password(n) => T::Password.fill(&[&n]),
                                OpenError::Failed(n, why) => T::OpenFailed.fill(&[&n, &why]),
                            };
                            let mut s = Setup {
                                candidates: Vec::new(),
                                old: None,
                                new: None,
                                opts: j.opts,
                                error: Some(msg),
                                pick: None,
                                revisions: None,
                            };
                            s.candidates.push(Candidate { label: side_label(&j.sides.0), side: j.sides.0 });
                            s.candidates.push(Candidate { label: side_label(&j.sides.1), side: j.sides.1 });
                            s.old = Some(0);
                            s.new = Some(1);
                            self.compare.setup = Some(s);
                        }
                    }
                    changed = true;
                }
                Poll::Lost => {
                    self.compare.job = None;
                    let mut s = self.compare_setup(&wake);
                    s.error = Some(T::Lost.get().to_owned());
                    self.compare.setup = Some(s);
                    changed = true;
                }
            }
        }
        if let Some(v) = &mut self.compare.view {
            if let Some(t) = &mut v.busy {
                match t.poll() {
                    Poll::Pending => {}
                    Poll::Done(m) => {
                        v.busy = None;
                        if m.is_some() {
                            v.message = m;
                        }
                        changed = true;
                    }
                    Poll::Lost => v.busy = None,
                }
            }
        }
        if changed {
            self.ui_changed();
        }
    }

    /// A dialog or the compare view is open.
    pub(super) fn compare_modal(&self) -> bool {
        self.compare.modal()
    }

    /// The dialog's choices: the shown document (as saved, with its unsaved
    /// changes), the other tabs, the shown file's earlier revisions.
    fn compare_setup(&mut self, wake: &Wake) -> Setup {
        let mut s = Setup { candidates: Vec::new(), old: None, new: None, opts: default_options(), error: None, pick: None, revisions: None };
        let shown_path = self.doc.as_ref().map(|d| d.path.clone()).filter(|_| self.has_doc());
        let shown_doc = self.edit.doc.clone().filter(|_| self.has_doc());
        let name = shown_path.as_deref().map(toolkit::file_name).unwrap_or_default();
        if let Some(doc) = &shown_doc {
            if self.edit.dirty() {
                s.candidates.push(Candidate { label: T::Saved.fill(&[&name]), side: Side::Open { name: name.clone(), doc: doc.clone(), path: shown_path.clone() } });
                s.old = Some(0);
                if let Some(edited) = self.edit.session.as_ref().and_then(|x| x.edited_document().ok()) {
                    s.candidates.push(Candidate { label: T::Edited.fill(&[&name]), side: Side::Open { name: name.clone(), doc: edited, path: None } });
                    s.new = Some(1);
                }
            } else {
                s.candidates.push(Candidate { label: T::OpenTab.fill(&[&name]), side: Side::Open { name: name.clone(), doc: doc.clone(), path: shown_path.clone() } });
                s.new = Some(0);
            }
        }
        // The other tabs (opened again from their files).
        let dirty = self.edit.dirty();
        if let Some(strip) = self.tabs.synced(self.doc.as_ref(), &self.status, dirty, None) {
            for (i, t) in strip.tabs.iter().enumerate() {
                if i == strip.active {
                    continue;
                }
                if let Some(p) = &t.path {
                    s.candidates.push(Candidate { label: T::OpenTab.fill(&[&t.name]), side: Side::File(p.clone()) });
                    if s.old.is_none() {
                        s.old = Some(s.candidates.len() - 1);
                    }
                }
            }
        }
        if let Some(p) = shown_path {
            let path = p.clone();
            if let Some(t) = Task::spawn(wake, "pdfrust-compare-revisions", move |_| worker::file_revisions(&path)) {
                s.revisions = Some((p, name, t));
            }
        }
        s
    }
}

fn side_label(s: &Side) -> String {
    match s {
        Side::Open { name, path: None, .. } => T::Edited.fill(&[name]),
        Side::Open { name, .. } => name.clone(),
        Side::File(p) => toolkit::file_name(p),
        Side::Revision { path, number, .. } => format!("{} #{number}", toolkit::file_name(path)),
    }
}

/// The same version on both sides.
fn same_side(a: &Side, b: &Side) -> bool {
    match (a, b) {
        (Side::Open { doc: x, .. }, Side::Open { doc: y, .. }) => Arc::ptr_eq(x, y),
        (Side::File(x), Side::File(y)) => toolkit::same_file(x, y),
        (Side::Revision { path: p, len: a, .. }, Side::Revision { path: q, len: b, .. }) => a == b && toolkit::same_file(p, q),
        (Side::Open { path: Some(p), name, .. }, Side::File(q)) | (Side::File(q), Side::Open { path: Some(p), name, .. }) => {
            let _ = name;
            toolkit::same_file(p, q)
        }
        _ => false,
    }
}

impl CompareUi {
    fn start(&mut self, old: Side, new: Side, opts: CompareOptions, wake: &Wake) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (a, b, o, c) = (old.clone(), new.clone(), opts.clone(), cancel.clone());
        let task = Task::spawn(wake, "pdfrust-compare", move |progress| {
            let mut last = u32::MAX;
            worker::run_compare(&a, &b, &o, &c, &mut |f| {
                let permille = (f.clamp(0.0, 1.0) * 1000.0) as u32;
                if last == u32::MAX || permille >= last + 5 {
                    last = permille;
                    progress.set(permille as usize, 1000);
                }
                if progress.is_cancelled() {
                    c.store(true, Ordering::Relaxed);
                }
            })
        });
        match task {
            Some(task) => self.job = Some(Job { task, cancel, opts, sides: (old, new) }),
            None => {
                self.setup = Some(Setup {
                    candidates: Vec::new(),
                    old: None,
                    new: None,
                    opts,
                    error: Some(T::Lost.get().to_owned()),
                    pick: None,
                    revisions: None,
                })
            }
        }
    }

    fn open_view(&mut self, out: Outcome, opts: CompareOptions, sides: (Side, Side), wake: &Wake) {
        let mut by_old: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut by_new: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, c) in out.result.changes.iter().enumerate() {
            if let Some(p) = c.old_page {
                by_old.entry(p).or_default().push(i);
            }
            if let Some(p) = c.new_page {
                by_new.entry(p).or_default().push(i);
            }
        }
        let images = Images::spawn([out.old.doc.clone(), out.new.doc.clone()], wake.clone());
        let selected = (!out.result.changes.is_empty()).then_some(0);
        self.view = Some(View {
            out,
            opts,
            sides,
            images,
            textures: HashMap::new(),
            lru: VecDeque::new(),
            sent: Vec::new(),
            linked: true,
            zoom: 1.0,
            filter: [true; 10],
            show_doc: true,
            selected,
            reveal: selected.is_some(),
            by_old,
            by_new,
            message: None,
            busy: None,
            options_open: false,
        });
    }

    /// The dialogs and the view (inside the egui run).
    pub(super) fn show(&mut self, ctx: &egui::Context) {
        let Some(wake) = self.wake.clone() else { return };
        if self.setup.is_some() {
            self.setup_ui(ctx, &wake);
        }
        if let Some(j) = &self.job {
            let (done, total) = j.task.progress.pages();
            let width = toolkit::dialog_width(ctx, 420.0);
            let r = egui::Modal::new(Id::unique("pdfrust-compare-job")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
                ui.set_width(width);
                toolkit::heading(ui, T::Title.get(), if done == 0 { T::Opening.get() } else { T::Working.get() });
                let f = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(f).show_percentage());
                toolkit::button_row(ui, |ui| ui.button(T::Cancel.get()).clicked())
            });
            if r.inner {
                j.cancel.store(true, Ordering::Relaxed);
                j.task.progress.cancel();
            }
        }
        if self.view.is_some() {
            self.view_ui(ctx, &wake);
        }
    }

    fn setup_ui(&mut self, ctx: &egui::Context, wake: &Wake) {
        let Some(s) = &mut self.setup else { return };
        let mut close = false;
        let mut go = false;
        let busy = s.pick.is_some();
        let width = toolkit::dialog_width(ctx, 540.0);
        let r = egui::Modal::new(Id::unique("pdfrust-compare-setup")).frame(toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            toolkit::heading(ui, T::Title.get(), T::Intro.get());
            for (old, title) in [(true, T::OldSide.get()), (false, T::NewSide.get())] {
                ui.label(RichText::new(title).color(*TEXT_DIM));
                ui.horizontal(|ui| {
                    let chosen = if old { s.old } else { s.new };
                    let text = chosen.and_then(|k| s.candidates.get(k)).map_or_else(|| T::NotChosen.get().to_owned(), |c| c.label.clone());
                    let mut pick = chosen;
                    // Narrower in a small window, leaving room for "Choose file…".
                    let combo_w = (width - 140.0).max(160.0);
                    egui::ComboBox::from_id_salt(("pdfrust-compare-side", old)).width(combo_w).selected_text(text).truncate().show_ui(ui, |ui| {
                        for (k, c) in s.candidates.iter().enumerate() {
                            ui.selectable_value(&mut pick, Some(k), c.label.as_str());
                        }
                    });
                    if pick != chosen {
                        if old {
                            s.old = pick;
                        } else {
                            s.new = pick;
                        }
                        s.error = None;
                    }
                    if ui.add_enabled(!busy, egui::Button::new(T::ChooseFile.get())).clicked() {
                        let title = T::ChooseFile.get().to_owned();
                        let filter = T::PdfFiles.get().to_owned();
                        if let Some(t) = Task::spawn(wake, "pdfrust-compare-pick", move |_| toolkit::open_dialog(&title, &filter, toolkit::PDF, None)) {
                            s.pick = Some((old, t));
                        }
                    }
                });
                ui.add_space(6.0);
            }
            if s.revisions.is_some() {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(RichText::new(T::Opening.get()).size(crate::theme::LABEL).color(*TEXT_DIM));
                });
            }
            ui.add_space(4.0);
            ui.label(RichText::new(T::Options.get()).color(*TEXT_DIM));
            options_ui(ui, &mut s.opts);
            if let Some(e) = &s.error {
                ui.add_space(6.0);
                toolkit::error(ui, e);
            }
            toolkit::button_row(ui, |ui| {
                if toolkit::primary(ui, T::Compare.get()).clicked() {
                    go = true;
                }
                if ui.button(T::Cancel.get()).clicked() {
                    close = true;
                }
            });
        });
        if r.should_close() && !busy {
            close = true;
        }
        if go {
            match (s.old.and_then(|k| s.candidates.get(k)), s.new.and_then(|k| s.candidates.get(k))) {
                (Some(a), Some(b)) if same_side(&a.side, &b.side) => s.error = Some(T::Same.get().to_owned()),
                (Some(a), Some(b)) => {
                    let (a, b, o) = (a.side.clone(), b.side.clone(), s.opts.clone());
                    self.setup = None;
                    self.start(a, b, o, wake);
                    return;
                }
                _ => s.error = Some(T::NeedBoth.get().to_owned()),
            }
        }
        if close {
            self.setup = None;
        }
    }

    fn view_ui(&mut self, ctx: &egui::Context, wake: &Wake) {
        let Some(v) = &mut self.view else { return };
        let screen = ctx.content_rect();
        let area = egui::Modal::default_area(Id::unique("pdfrust-compare-view")).anchor(Align2::LEFT_TOP, Vec2::ZERO);
        let mut close = false;
        let mut again = false;
        // Keys of the view (the app's shortcuts wait while it is open).
        let (next, prev, esc) = ctx.input_mut(|i| {
            (i.consume_key(Modifiers::NONE, Key::F7), i.consume_key(Modifiers::SHIFT, Key::F7), i.consume_key(Modifiers::NONE, Key::Escape))
        });
        if next || prev {
            v.step(!prev);
        }
        if esc && !v.options_open {
            close = true;
        }
        v.take_images(ctx);
        egui::Modal::new(Id::unique("pdfrust-compare-view"))
            .area(area)
            .frame(Frame::new().fill(*CANVAS_BG))
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_max_size(screen.size());
                let bar_h = 46.0;
                let bar = Rect::from_min_size(screen.min, Vec2::new(screen.width(), bar_h));
                ui.painter().rect_filled(bar, CornerRadius::ZERO, *CHROME_BG);
                ui.painter().line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
                ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(Vec2::new(12.0, 8.0))), |ui| {
                    ui.horizontal_centered(|ui| v.toolbar(ui, wake, &mut close, &mut again));
                });
                let body = Rect::from_min_max(Pos2::new(screen.left(), bar.bottom()), screen.max);
                let list = Rect::from_min_max(body.min, Pos2::new(body.left() + LIST_W, body.bottom()));
                ui.painter().rect_filled(list, CornerRadius::ZERO, *CHROME_BG);
                ui.painter().line_segment([list.right_top(), list.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
                ui.scope_builder(egui::UiBuilder::new().max_rect(list.shrink(10.0)), |ui| v.list_ui(ui));
                let pages = Rect::from_min_max(Pos2::new(list.right() + 1.0, body.top()), body.max);
                ui.scope_builder(egui::UiBuilder::new().max_rect(pages), |ui| v.pages_ui(ui));
            });
        if again {
            let (a, b) = v.sides.clone();
            self.restart = Some((a, b, v.opts.clone()));
            close = true;
        }
        if close {
            self.view = None;
        }
    }
}

/// The options' check boxes.
fn options_ui(ui: &mut egui::Ui, o: &mut CompareOptions) {
    let mut by_content = o.alignment == PageAlignment::Similarity;
    if ui.checkbox(&mut by_content, T::MatchPages.get()).changed() {
        o.alignment = if by_content { PageAlignment::Similarity } else { PageAlignment::SameNumbers };
    }
    ui.checkbox(&mut o.ignore_case, T::IgnoreCase.get());
    ui.checkbox(&mut o.ignore_whitespace, T::IgnoreWhitespace.get());
    ui.checkbox(&mut o.ignore_diacritics, T::IgnoreDiacritics.get());
    ui.checkbox(&mut o.ignore_headers_footers, T::IgnoreHeaders.get());
    ui.checkbox(&mut o.ignore_page_numbers, T::IgnorePageNumbers.get());
    ui.checkbox(&mut o.visual, T::Graphics.get());
}

impl View {
    fn visible(&self, i: usize) -> bool {
        self.out.result.changes.get(i).is_some_and(|c| self.filter[c.kind.index()])
    }

    /// Select the next (`forward`) or previous change that the filters show.
    fn step(&mut self, forward: bool) {
        let n = self.out.result.changes.len();
        if n == 0 {
            return;
        }
        let start = self.selected;
        let mut k = start;
        for _ in 0..n {
            k = Some(match (k, forward) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            });
            if k.is_some_and(|i| self.visible(i)) {
                break;
            }
        }
        if k.is_some_and(|i| self.visible(i)) {
            self.selected = k;
            self.reveal = true;
        }
    }

    /// The bar over the two pages, laid out from the right: Close first
    /// (so that it is never pushed out of a narrow window), then the
    /// actions, then the title and the last message in what room is left,
    /// cut short with an ellipsis. Below 900 points the report and export
    /// actions fold into a "More" menu.
    fn toolbar(&mut self, ui: &mut egui::Ui, wake: &Wake, close: &mut bool, again: &mut bool) {
        let narrow = ui.available_width() < 900.0;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(T::Close.get()).on_hover_text("Esc").clicked() {
                *close = true;
            }
            ui.separator();
            let idle = self.busy.is_none();
            let can_export = self.out.new.path.is_some();
            if narrow {
                let r = crate::motion::icon_btn(ui, Icon::More, Vec2::splat(26.0), false, &format!("{} · {}", T::SaveReport.get(), T::Export.get()));
                egui::Popup::menu(&r).align(egui::RectAlign::BOTTOM_END).show(|ui| {
                    ui.add_enabled_ui(idle, |ui| {
                        if crate::ui::menu_item(ui, T::SaveReport.get(), "", false) {
                            self.save_report(wake);
                        }
                    });
                    ui.add_enabled_ui(idle && can_export, |ui| {
                        if crate::ui::menu_item(ui, T::Export.get(), "", false) {
                            self.export(wake);
                        }
                    });
                    if !can_export {
                        ui.add(egui::Label::new(RichText::new(T::ExportNeedsFile.get()).size(crate::theme::CAPTION).color(*TEXT_DIM)).wrap());
                    }
                });
            } else {
                let r = ui.add_enabled(idle && can_export, egui::Button::new(T::Export.get()));
                let r = if can_export { r.on_hover_text(T::ExportTip.get()) } else { r.on_disabled_hover_text(T::ExportNeedsFile.get()) };
                if r.clicked() {
                    self.export(wake);
                }
                if ui.add_enabled(idle, egui::Button::new(T::SaveReport.get())).clicked() {
                    self.save_report(wake);
                }
            }
            self.options_button(ui, again);
            ui.separator();
            // Zoom (from the right: in, the percentage, out).
            ui.spacing_mut().item_spacing.x = 2.0;
            if crate::motion::icon_btn(ui, Icon::Plus, Vec2::splat(26.0), false, T::ZoomIn.get()).clicked() {
                self.zoom = (self.zoom * 1.25).min(6.0);
            }
            if ui.button(crate::l10n::percent(self.zoom as f64 * 100.0)).on_hover_text(T::Fit.get()).clicked() {
                self.zoom = 1.0;
            }
            if crate::motion::icon_btn(ui, Icon::Minus, Vec2::splat(26.0), false, T::ZoomOut.get()).clicked() {
                self.zoom = (self.zoom / 1.25).max(0.25);
            }
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.separator();
            ui.checkbox(&mut self.linked, T::Linked.get()).on_hover_text(T::LinkedTip.get());
            ui.separator();
            let has = !self.out.result.changes.is_empty();
            if ui.add_enabled(has, egui::Button::new(T::Next.get())).on_hover_text(T::NextTip.get()).clicked() {
                self.step(true);
            }
            if ui.add_enabled(has, egui::Button::new(T::Prev.get())).on_hover_text(T::PrevTip.get()).clicked() {
                self.step(false);
            }
            ui.add_space(12.0);
            // The title and the message in the room left.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let title = T::ViewTitle.fill(&[&self.out.old.name, &self.out.new.name]);
                let room = ui.available_width();
                let title_w = if self.message.is_some() { room * 0.6 } else { room };
                ui.allocate_ui_with_layout(Vec2::new(title_w, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_max_width(title_w);
                    ui.add(egui::Label::new(RichText::new(title).color(*TEXT).size(crate::theme::BODY)).truncate().selectable(false));
                });
                if let Some(m) = &self.message {
                    ui.add(egui::Label::new(RichText::new(m).color(*TEXT_DIM)).truncate());
                }
            });
        });
    }

    /// The Options button of the bar and its menu (the options, Compare
    /// again).
    fn options_button(&mut self, ui: &mut egui::Ui, again: &mut bool) {
        let r = ui.button(T::Options.get());
        egui::Popup::menu(&r).show(|ui| {
            self.options_open = true;
            ui.set_min_width(300.0);
            options_ui(ui, &mut self.opts);
            ui.add_space(6.0);
            if toolkit::primary(ui, T::CompareAgain.get()).clicked() {
                *again = true;
                ui.close();
            }
        });
        if !egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&r)) {
            self.options_open = false;
        }
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) {
        let r = &self.out.result;
        ui.label(RichText::new(T::Changes.get()).color(*TEXT).size(crate::theme::SUBTITLE));
        // The filters: one chip per kind that occurs.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for k in ChangeKind::ALL {
                let n = r.summary.count(k);
                if n == 0 {
                    continue;
                }
                let on = &mut self.filter[k.index()];
                let label = RichText::new(format!("{} {n}", kind_name(k))).size(crate::theme::CAPTION).color(if *on { *TEXT } else { *TEXT_DIM });
                let b = egui::Button::new(label).fill(if *on { tint(k, 60) } else { Color32::TRANSPARENT }).stroke(Stroke::new(1.0, tint(k, 160)));
                if ui.add(b).on_hover_text(T::Show.get()).clicked() {
                    *on = !*on;
                }
            }
            if !r.doc_changes.is_empty() {
                let label = RichText::new(format!("{} {}", T::Document.get(), r.doc_changes.len())).size(crate::theme::CAPTION);
                if ui.add(egui::Button::new(label).selected(self.show_doc)).clicked() {
                    self.show_doc = !self.show_doc;
                }
            }
        });
        if !r.notes.is_empty() {
            let notes: Vec<&str> = r.notes.iter().map(|n| note_text(*n)).collect();
            toolkit::warn(ui, &T::Incomplete.fill(&[&notes.join("; ")]));
        }
        if !r.has_differences() {
            ui.add_space(12.0);
            toolkit::dim(ui, T::NoChanges.get());
            return;
        }
        ui.add_space(6.0);
        let rows: Vec<usize> = (0..r.changes.len()).filter(|&i| self.visible(i)).collect();
        let doc_rows = if self.show_doc { r.doc_changes.len() } else { 0 };
        let row_h = 44.0;
        let mut clicked = None;
        let follow = self.reveal.then_some(self.selected).flatten();
        egui::ScrollArea::vertical().id_salt("pdfrust-compare-list").auto_shrink([false, false]).show_rows(ui, row_h, rows.len() + doc_rows, |ui, range| {
            for k in range {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h - 2.0), Sense::click());
                let p = ui.painter();
                if let Some(&i) = rows.get(k) {
                    let c = &r.changes[i];
                    if Some(i) == self.selected {
                        p.rect_filled(rect, CornerRadius::same(5), *ACCENT_SOFT);
                    } else if resp.hovered() {
                        p.rect_filled(rect, CornerRadius::same(5), *HOVER);
                    }
                    if follow == Some(i) {
                        resp.scroll_to_me(None);
                    }
                    p.circle_filled(Pos2::new(rect.left() + 9.0, rect.top() + 13.0), 4.0, color(c.kind));
                    let page = match (c.old_page, c.new_page) {
                        (_, Some(n)) => T::PageN.fill(&[&(n + 1)]),
                        (Some(o), None) => T::PageN.fill(&[&(o + 1)]),
                        _ => String::new(),
                    };
                    p.text(Pos2::new(rect.left() + 20.0, rect.top() + 5.0), Align2::LEFT_TOP, kind_name(c.kind), FontId::proportional(crate::theme::LABEL), *TEXT);
                    p.text(Pos2::new(rect.right() - 6.0, rect.top() + 5.0), Align2::RIGHT_TOP, page, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                    let snippet = match c.kind {
                        ChangeKind::Replaced => format!("{} \u{2192} {}", c.old_text, c.new_text),
                        ChangeKind::Deleted | ChangeKind::PageDeleted => c.old_text.clone(),
                        ChangeKind::PageSize | ChangeKind::PageRotation => format!("{} \u{2192} {}", c.old_text, c.new_text),
                        ChangeKind::PageMoved => c.old_page.map(|o| T::MovedFrom.fill(&[&(o + 1)])).unwrap_or_default(),
                        _ => c.new_text.clone(),
                    };
                    let snippet: String = snippet.chars().take(90).collect::<String>().replace('\n', " ");
                    let galley = ui.painter().layout_no_wrap(snippet, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                    let clip = Rect::from_min_max(Pos2::new(rect.left() + 20.0, rect.top() + 22.0), Pos2::new(rect.right() - 4.0, rect.bottom()));
                    ui.painter().with_clip_rect(clip).galley(clip.min, galley, *TEXT_DIM);
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    crate::a11y::row(&resp, &describe(c), Some(i) == self.selected);
                } else if let Some(d) = r.doc_changes.get(k - rows.len()) {
                    p.circle_stroke(Pos2::new(rect.left() + 9.0, rect.top() + 13.0), 4.0, Stroke::new(1.5, *TEXT_DIM));
                    p.text(Pos2::new(rect.left() + 20.0, rect.top() + 5.0), Align2::LEFT_TOP, format!("{}: {}", doc_kind_name(d.kind), d.name), FontId::proportional(crate::theme::LABEL), *TEXT);
                    let line = match (&d.old, &d.new) {
                        (Some(a), Some(b)) => format!("{a} \u{2192} {b}"),
                        (Some(a), None) => format!("{}: {a}", T::OnlyOld.get()),
                        (None, Some(b)) => format!("{}: {b}", T::OnlyNew.get()),
                        (None, None) => String::new(),
                    };
                    let line: String = line.chars().take(90).collect();
                    let galley = ui.painter().layout_no_wrap(line, FontId::proportional(crate::theme::CAPTION), *TEXT_DIM);
                    let clip = Rect::from_min_max(Pos2::new(rect.left() + 20.0, rect.top() + 22.0), Pos2::new(rect.right() - 4.0, rect.bottom()));
                    ui.painter().with_clip_rect(clip).galley(clip.min, galley, *TEXT_DIM);
                }
            }
        });
        if let Some(i) = clicked {
            self.selected = Some(i);
            self.reveal = true;
        }
    }

    /// Finished page images become textures.
    fn take_images(&mut self, ctx: &egui::Context) {
        let Some(imgs) = &self.images else { return };
        while let Ok((k, w, h, rgba)) = imgs.rx.try_recv() {
            if rgba.len() != w * h * 4 {
                continue;
            }
            let image = egui::ColorImage::from_rgba_premultiplied([w, h], &rgba);
            let tex = ctx.load_texture(format!("compare-{}-{}", k.side, k.page), image, egui::TextureOptions::LINEAR);
            self.textures.insert((k.side, k.page), (k.width, tex));
            self.lru.retain(|x| *x != (k.side, k.page));
            self.lru.push_back((k.side, k.page));
            while self.lru.len() > MAX_TEXTURES {
                if let Some(old) = self.lru.pop_front() {
                    self.textures.remove(&old);
                }
            }
        }
    }

    fn page_size(&self, side: u8, page: usize) -> Vec2 {
        let d = if side == 0 { &self.out.old.doc } else { &self.out.new.doc };
        if page >= d.page_count() {
            return Vec2::new(595.0, 842.0);
        }
        let s = d.page_size(page);
        Vec2::new(s.width as f32, s.height as f32)
    }

    /// Points to screen points: the widest page of both fills a column.
    fn scale(&self, column: f32) -> f32 {
        let widest = (0..self.out.old.doc.page_count())
            .map(|p| self.page_size(0, p).x)
            .chain((0..self.out.new.doc.page_count()).map(|p| self.page_size(1, p).x))
            .fold(1.0f32, f32::max);
        ((column - 2.0 * GAP) / widest).max(0.05) * self.zoom
    }

    fn pages_ui(&mut self, ui: &mut egui::Ui) {
        let area = ui.max_rect();
        let column = ((area.width() - GAP) / 2.0).max(120.0);
        let s = self.scale(column);
        // Ctrl+wheel zooms the view.
        if ui.rect_contains_pointer(area) {
            let z = ui.input(|i| i.zoom_delta());
            if (z - 1.0).abs() > 1e-3 {
                self.zoom = (self.zoom * z).clamp(0.25, 6.0);
            }
        }
        let ppp = ui.ctx().pixels_per_point();
        let mut wanted: Vec<ImageKey> = Vec::new();
        if self.linked {
            self.linked_ui(ui, area, column, s, ppp, &mut wanted);
        } else {
            for side in 0..2u8 {
                let r = Rect::from_min_size(Pos2::new(area.left() + side as f32 * (column + GAP), area.top()), Vec2::new(column, area.height()));
                ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| self.side_ui(ui, side, column, s, ppp, &mut wanted));
            }
        }
        self.reveal = false;
        // The images to make: the ones shown, at their size.
        wanted.retain(|k| self.textures.get(&(k.side, k.page)).is_none_or(|(w, _)| (*w as f32 - k.width as f32).abs() > 0.2 * k.width as f32));
        if wanted != self.sent {
            if let Some(i) = &self.images {
                i.want(wanted.clone());
            }
            self.sent = wanted;
        }
    }

    /// The pairs as rows: each page beside its counterpart.
    fn linked_ui(&mut self, ui: &mut egui::Ui, area: Rect, column: f32, s: f32, ppp: f32, wanted: &mut Vec<ImageKey>) {
        let pairs = self.out.result.pairs.clone();
        let heights: Vec<f32> = pairs
            .iter()
            .map(|p| {
                let a = p.old.map_or(0.0, |o| self.page_size(0, o).y);
                let b = p.new.map_or(0.0, |n| self.page_size(1, n).y);
                a.max(b) * s + GAP
            })
            .collect();
        let mut tops = Vec::with_capacity(heights.len() + 1);
        let mut y = GAP;
        for h in &heights {
            tops.push(y);
            y += h;
        }
        let total = Vec2::new((column * 2.0 + GAP).max(area.width()).max(2.0 * (self.widest_shown(s) + 2.0 * GAP) + GAP), y.max(area.height()));
        let mut sa = egui::ScrollArea::both().id_salt("pdfrust-compare-linked").auto_shrink([false, false]);
        if let Some(target) = self.reveal.then(|| self.target(&tops, s, area.height())).flatten() {
            sa = sa.vertical_scroll_offset(target);
        }
        sa.show_viewport(ui, |ui, view| {
            let (rect, _) = ui.allocate_exact_size(total, Sense::hover());
            let origin = rect.min;
            let col_w = total.x / 2.0 - GAP / 2.0;
            for (k, p) in pairs.iter().enumerate() {
                let top = tops[k];
                if top > view.bottom() || top + heights[k] < view.top() {
                    continue;
                }
                let mut places = [None, None];
                for (side, page) in [(0u8, p.old), (1u8, p.new)] {
                    let left = origin.x + side as f32 * (col_w + GAP);
                    match page {
                        Some(pg) => {
                            let size = self.page_size(side, pg) * s;
                            let r = Rect::from_min_size(Pos2::new(left + (col_w - size.x) / 2.0, origin.y + top), size);
                            self.paint_page(ui, r, side, pg, s, ppp, wanted);
                            places[side as usize] = Some(r);
                        }
                        None => {
                            let other = p.old.or(p.new).map_or(Vec2::new(400.0, 600.0), |pg| self.page_size(1 - side, pg) * s);
                            let r = Rect::from_min_size(Pos2::new(left + (col_w - other.x) / 2.0, origin.y + top), other);
                            ui.painter().rect_stroke(r, CornerRadius::same(2), Stroke::new(1.0, *PAGE_EDGE), StrokeKind::Inside);
                            let t = if side == 0 { T::OnlyNew.get() } else { T::OnlyOld.get() };
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, t, FontId::proportional(crate::theme::BODY), *TEXT_DIM);
                        }
                    }
                }
                // The connector of a moved text selected on this row.
                if let (Some(i), Some(a), Some(b)) = (self.selected, places[0], places[1]) {
                    if let Some(c) = self.out.result.changes.get(i).filter(|c| c.kind == ChangeKind::Moved && c.pair == k) {
                        if let (Some(ra), Some(rb)) = (c.old_rects.first(), c.new_rects.first()) {
                            let pa = to_screen(a, s, *ra).right_center();
                            let pb = to_screen(b, s, *rb).left_center();
                            ui.painter().line_segment([pa, pb], Stroke::new(1.5, color(ChangeKind::Moved)));
                        }
                    }
                }
            }
        });
    }

    fn widest_shown(&self, s: f32) -> f32 {
        let a = (0..self.out.old.doc.page_count()).map(|p| self.page_size(0, p).x).fold(0.0f32, f32::max);
        let b = (0..self.out.new.doc.page_count()).map(|p| self.page_size(1, p).x).fold(0.0f32, f32::max);
        a.max(b) * s
    }

    /// The scroll offset that shows the selected change (linked rows).
    fn target(&self, tops: &[f32], s: f32, view_h: f32) -> Option<f32> {
        let c = self.out.result.changes.get(self.selected?)?;
        let top = *tops.get(c.pair)?;
        let y = c.new_rects.first().or(c.old_rects.first()).map_or(0.0, |r| r.y0 as f32 * s);
        Some((top + y - view_h * 0.3).max(0.0))
    }

    /// One version's pages one after the other (not linked).
    fn side_ui(&mut self, ui: &mut egui::Ui, side: u8, column: f32, s: f32, ppp: f32, wanted: &mut Vec<ImageKey>) {
        let doc = if side == 0 { self.out.old.doc.clone() } else { self.out.new.doc.clone() };
        let n = doc.page_count();
        let mut tops = Vec::with_capacity(n);
        let mut y = GAP;
        for p in 0..n {
            tops.push(y);
            y += self.page_size(side, p).y * s + GAP;
        }
        let width = (self.widest_shown(s) + 2.0 * GAP).max(column);
        let mut sa = egui::ScrollArea::both().id_salt(("pdfrust-compare-side", side)).auto_shrink([false, false]);
        if self.reveal {
            if let Some(c) = self.selected.and_then(|i| self.out.result.changes.get(i)) {
                let (page, rect) = if side == 0 { (c.old_page, c.old_rects.first()) } else { (c.new_page, c.new_rects.first()) };
                if let Some(p) = page.filter(|&p| p < n) {
                    let y = tops[p] + rect.map_or(0.0, |r| r.y0 as f32 * s) - ui.max_rect().height() * 0.3;
                    sa = sa.vertical_scroll_offset(y.max(0.0));
                }
            }
        }
        sa.show_viewport(ui, |ui, view| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, y.max(view.height())), Sense::hover());
            for p in 0..n {
                let size = self.page_size(side, p) * s;
                if tops[p] > view.bottom() || tops[p] + size.y < view.top() {
                    continue;
                }
                let r = Rect::from_min_size(Pos2::new(rect.left() + (width - size.x) / 2.0, rect.top() + tops[p]), size);
                self.paint_page(ui, r, side, p, s, ppp, wanted);
            }
        });
    }

    /// A page with its changes marked.
    #[allow(clippy::too_many_arguments)]
    fn paint_page(&self, ui: &egui::Ui, r: Rect, side: u8, page: usize, s: f32, ppp: f32, wanted: &mut Vec<ImageKey>) {
        let p = ui.painter();
        p.rect_filled(r, CornerRadius::ZERO, Color32::WHITE);
        let width = ((r.width() * ppp / 64.0).ceil() * 64.0).clamp(64.0, worker::MAX_IMAGE_SIDE as f32) as u32;
        match self.textures.get(&(side, page)) {
            Some((w, tex)) => {
                p.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                if (*w as f32 - width as f32).abs() > 0.2 * width as f32 {
                    wanted.push(ImageKey { side, page, width });
                }
            }
            None => wanted.push(ImageKey { side, page, width }),
        }
        p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, *PAGE_EDGE), StrokeKind::Outside);
        let list = if side == 0 { self.by_old.get(&page) } else { self.by_new.get(&page) };
        let Some(list) = list else { return };
        let clip = p.with_clip_rect(r.expand(3.0));
        for &i in list {
            if !self.visible(i) {
                continue;
            }
            let c = &self.out.result.changes[i];
            let selected = self.selected == Some(i);
            let (rects, detail) = if side == 0 { (&c.old_rects, &c.old_detail) } else { (&c.new_rects, &c.new_detail) };
            match c.kind {
                ChangeKind::PageInserted | ChangeKind::PageDeleted | ChangeKind::PageMoved | ChangeKind::PageSize | ChangeKind::PageRotation => {
                    clip.rect_stroke(r, CornerRadius::ZERO, Stroke::new(if selected { 4.0 } else { 2.5 }, color(c.kind)), StrokeKind::Inside);
                }
                // Deleted text shows on the old page only, inserted on the new.
                ChangeKind::Inserted if side == 0 => {}
                ChangeKind::Deleted if side == 1 => {}
                kind => {
                    for &q in rects.iter() {
                        let sr = to_screen(r, s, q).expand(1.0);
                        let fill = if detail.is_empty() { tint(kind, if selected { 110 } else { 70 }) } else { tint(kind, 40) };
                        if kind == ChangeKind::Visual {
                            clip.rect_stroke(sr, CornerRadius::same(2), Stroke::new(if selected { 2.5 } else { 1.5 }, color(kind)), StrokeKind::Outside);
                            clip.rect_filled(sr, CornerRadius::same(2), tint(kind, 25));
                        } else {
                            clip.rect_filled(sr, CornerRadius::same(2), fill);
                        }
                        if selected {
                            clip.rect_stroke(sr.expand(1.5), CornerRadius::same(3), Stroke::new(1.5, color(kind)), StrokeKind::Outside);
                        }
                    }
                    for &q in detail.iter() {
                        clip.rect_filled(to_screen(r, s, q), CornerRadius::same(1), tint(kind, if selected { 150 } else { 110 }));
                    }
                }
            }
        }
    }

    fn save_report(&mut self, wake: &Wake) {
        let r = &self.out.result;
        let labels = report_labels();
        let (a, b) = (&self.out.old, &self.out.new);
        let md = pdfrust_scene::compare::write_report(r, &a.name, &b.name, &a.labels, &b.labels, ReportFormat::Markdown, &labels);
        let txt = pdfrust_scene::compare::write_report(r, &a.name, &b.name, &a.labels, &b.labels, ReportFormat::Text, &labels);
        let name = format!("{}.md", toolkit::stem(std::path::Path::new(&b.name)));
        let (title, fmd, ftxt) = (T::SaveReport.get().trim_end_matches('…').to_owned(), T::Markdown.get().to_owned(), T::TextFile.get().to_owned());
        self.busy = Task::spawn(wake, "pdfrust-compare-report", move |_| {
            let path = rfd::FileDialog::new().set_title(&title).add_filter(&fmd, &["md"]).add_filter(&ftxt, &["txt"]).set_file_name(&name).save_file()?;
            let text_file = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"));
            let body = if text_file { txt } else { md };
            let body = if cfg!(windows) && text_file { body.replace('\n', "\r\n") } else { body };
            Some(match std::fs::write(&path, body.as_bytes()) {
                Ok(()) => T::SavedTo.fill(&[&toolkit::file_name(&path)]),
                Err(e) => T::WriteFailed.fill(&[&e]),
            })
        });
    }

    fn export(&mut self, wake: &Wake) {
        let Some(source) = self.out.new.path.clone() else { return };
        let result = self.out.result.clone();
        let name = format!("{} (compared).pdf", toolkit::stem(&source));
        let dir = source.parent().map(|p| p.to_path_buf());
        let (title, filter) = (T::Export.get().trim_end_matches('…').to_owned(), T::PdfFiles.get().to_owned());
        // The comments' texts, in the interface language, made here.
        let texts: Vec<String> = result.changes.iter().map(describe).collect();
        self.busy = Task::spawn(wake, "pdfrust-compare-export", move |_| {
            let target = toolkit::save_dialog(&title, &filter, toolkit::PDF, dir, &name)?;
            if toolkit::same_file(&target, &source) {
                return Some(T::WriteFailed.fill(&[&T::ExportNeedsFile.get()]));
            }
            let index: HashMap<*const Change, usize> = result.changes.iter().enumerate().map(|(i, c)| (c as *const Change, i)).collect();
            let describe = |c: &Change| index.get(&(c as *const Change)).and_then(|&i| texts.get(i)).cloned().unwrap_or_default();
            Some(match worker::export_annotated(&source, None, &result, &describe, &target) {
                Ok(n) => T::Exported.fill(&[&toolkit::file_name(&target), &n]),
                Err(e) => T::WriteFailed.fill(&[&e]),
            })
        });
    }
}

/// A rectangle of page space on the page shown at `page` (scale `s`).
fn to_screen(page: Rect, s: f32, r: pdfrust_core::kurbo::Rect) -> Rect {
    Rect::from_min_max(
        Pos2::new(page.left() + r.x0 as f32 * s, page.top() + r.y0 as f32 * s),
        Pos2::new(page.left() + r.x1 as f32 * s, page.top() + r.y1 as f32 * s),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo;

    fn change(kind: ChangeKind) -> Change {
        Change {
            kind,
            pair: 0,
            old_page: Some(2),
            new_page: Some(3),
            old_rects: vec![kurbo::Rect::new(0.0, 0.0, 10.0, 10.0)],
            new_rects: vec![],
            old_detail: vec![],
            new_detail: vec![],
            old_text: "staro".into(),
            new_text: "novo".into(),
        }
    }

    #[test]
    fn texts_in_both_languages() {
        text::check_texts();
    }

    #[test]
    fn descriptions_and_report_labels_follow_the_language() {
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(describe(&change(ChangeKind::Replaced)), "Zamijenjeno: \u{201c}staro\u{201d} \u{2192} \u{201c}novo\u{201d}");
        assert_eq!(describe(&change(ChangeKind::Moved)), "Premješteno (sa str. 3): \u{201c}novo\u{201d}");
        let l = report_labels();
        assert_eq!(l.kinds[ChangeKind::Visual.index()], "Grafika");
        assert_eq!(l.truncated, "Nepotpuno:");
        crate::l10n::set_lang(crate::l10n::Lang::En);
        assert_eq!(describe(&change(ChangeKind::Deleted)), "Deleted: \u{201c}staro\u{201d}");
        assert_eq!(report_labels().truncated, "Incomplete:");
    }

    #[test]
    fn the_same_version_is_not_compared_with_itself() {
        let a = Side::File("C:/x/a.pdf".into());
        assert!(same_side(&a, &Side::File("C:/x/a.pdf".into())));
        assert!(!same_side(&a, &Side::File("C:/x/b.pdf".into())));
        let r1 = Side::Revision { path: "C:/x/a.pdf".into(), len: 10, number: 1 };
        let r2 = Side::Revision { path: "C:/x/a.pdf".into(), len: 20, number: 2 };
        assert!(!same_side(&r1, &r2) && same_side(&r1, &r1.clone()) && !same_side(&r1, &a));
    }
}
