//! Text recognition (OCR) in the reader's interface: the "Recognize text"
//! submenu of the main menu, the compact progress pill over the page area
//! (pages done / total, the page being read, Cancel), the one-time "looks
//! scanned" hint, the offer in the search bar when a search of a scan
//! finds nothing, and the dialogs (page range, language problems, saving
//! the text into the PDF, removing it, exporting it).
//!
//! Nothing is recognized unless the user asks; recognition runs on its own
//! thread (`ocr_worker.rs`) and can always be cancelled. What it reads
//! becomes part of the page text at once (`ocr_text.rs`). The app's side
//! (documents, search, selection, saving) is `app/ocr.rs`.
//!
//! The main menu and the search bar are drawn by `ui.rs`, which knows
//! nothing of this state: they read the [`MenuState`] the app publishes each
//! frame ([`publish`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::{Align2, Id, Margin, RichText, TextEdit};
use pdfrust_ocr::{CancelToken, DocKey, LanguageChoice, LayerOptions, LayerReport, OcrPage};
use pdfrust_scene::Document;

use crate::l10n::Text;
use crate::ocr_job::{self, Job, JobEvent, Phase, Problem, Scope};
use crate::ocr_store::Prefs;
use crate::ocr_text::overlay;
use crate::ocr_worker::{Analysis, Event, Focus, JobSpec, Languages, Wake, Worker};
use crate::theme::{DANGER, TEXT, TEXT_DIM, WARN};
use crate::toolkit::{self, Poll, Task};
use crate::ui::UiAction;
use text::T;

/// Every user-visible string of text recognition, in English and Croatian.
pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Menu = "Recognize text (OCR)", "Prepoznavanje teksta (OCR)";
        ThisPage = "This page", "Ova stranica";
        VisiblePages = "Pages in view", "Vidljive stranice";
        AllPages = "All pages", "Sve stranice";
        PageRange = "Page range…", "Raspon stranica…";
        Language = "Language", "Jezik";
        LangProfile = "Windows language", "Jezik sustava Windows";
        // {0}: a language's name.
        LangProfileNamed = "Windows language ({0})", "Jezik sustava Windows ({0})";
        LangAuto = "Automatic", "Automatski";
        LangLoading = "Looking for languages…", "Traže se jezici…";
        LangNone = "No OCR language is installed", "Nije instaliran nijedan OCR jezik";
        Force = "Also pages that have text", "I stranice koje imaju tekst";
        SaveLayer = "Save recognized text into the PDF…", "Spremi prepoznati tekst u PDF…";
        RemoveLayer = "Remove recognized text layer…", "Ukloni sloj prepoznatog teksta…";
        Export = "Export recognized text", "Izvezi prepoznati tekst";
        ExportText = "Plain text (.txt)…", "Običan tekst (.txt)…";
        ExportHocr = "hOCR (.hocr)…", "hOCR (.hocr)…";
        Suggest = "Suggest for scanned documents", "Predlaži za skenirane dokumente";
        Cancel = "Cancel", "Odustani";
        Close = "Close", "Zatvori";
        Ok = "OK", "U redu";

        Hint = "This document looks scanned.", "Ovaj dokument izgleda skenirano.";
        HintAction = "Recognize text", "Prepoznaj tekst";
        DontSuggest = "Don't suggest again", "Ne predlaži više";
        Dismiss = "Dismiss", "Zatvori";
        SearchOffer = "Scanned pages have no text to search.", "Skenirane stranice nemaju teksta za pretraživanje.";

        // {0}: a page number; {1} and {2}: pages done and in all.
        Progress = "Recognizing text… page {0} ({1} of {2})", "Prepoznavanje teksta… stranica {0} ({1} od {2})";
        Starting = "Recognizing text…", "Prepoznavanje teksta…";
        Cancelling = "Stopping…", "Zaustavljam…";
        // {0} and {1}: pages recognized and asked for.
        Finished = "Text recognized ({0} of {1} pages)", "Tekst prepoznat (stranica: {0} od {1})";
        Stopped = "Recognition stopped", "Prepoznavanje zaustavljeno";
        AlreadyText = "These pages already have text (\u{201c}Also pages that have text\u{201d} reads them anyway).", "Ove stranice već imaju tekst (\u{201e}I stranice koje imaju tekst\u{201c} ih ipak čita).";
        AlreadyDone = "These pages are recognized already.", "Ove su stranice već prepoznate.";
        // {0}: a count.
        SkippedText = "Already with text: {0}", "Već s tekstom: {0}";
        FailedPages = "Could not be read: {0}", "Nije pročitano: {0}";
        NoWords = "No words were found on the recognized pages.", "Na prepoznatim stranicama nisu pronađene riječi.";

        RangeTitle = "Recognize text on pages", "Prepoznavanje teksta na stranicama";
        RangeIntro = "The text of these pages is recognized for searching, selecting and copying; the document is not changed.", "Tekst ovih stranica prepoznaje se za pretraživanje, označavanje i kopiranje; dokument se ne mijenja.";
        Pages = "Pages", "Stranice";
        PagesHint = "e.g. 1-3, 7", "npr. 1-3, 7";
        Recognize = "Recognize", "Prepoznaj";

        ProblemTitle = "Text recognition is not available", "Prepoznavanje teksta nije dostupno";
        NoLanguage = "No language with text recognition (OCR) is installed in Windows. Add one in Settings \u{2192} Time & language \u{2192} Language & region: choose a language, open its Language options and install Optical character recognition.", "U sustavu Windows nije instaliran nijedan jezik s prepoznavanjem teksta (OCR). Dodajte ga u Postavke \u{2192} Vrijeme i jezik \u{2192} Jezik i regija: odaberite jezik, otvorite Mogućnosti jezika i instalirajte Optičko prepoznavanje znakova.";
        // {0}: a language tag; {1}: the installed ones.
        NotInstalled = "Text recognition for {0} is not installed in Windows (installed: {1}). Add it in Settings \u{2192} Time & language \u{2192} Language & region: choose the language, open its Language options and install Optical character recognition.", "Prepoznavanje teksta za {0} nije instalirano u sustavu Windows (instalirano: {1}). Dodajte ga u Postavke \u{2192} Vrijeme i jezik \u{2192} Jezik i regija: odaberite jezik, otvorite Mogućnosti jezika i instalirajte Optičko prepoznavanje znakova.";
        Unsupported = "Text recognition needs the OCR engine of Windows 10 or 11.", "Za prepoznavanje teksta potreban je OCR mehanizam sustava Windows 10 ili 11.";
        // {0}: the engine's message.
        EngineFailed = "Text recognition failed: {0}", "Prepoznavanje teksta nije uspjelo: {0}";
        OpenSettings = "Open language settings", "Otvori postavke jezika";

        SaveTitle = "Save recognized text into the PDF", "Spremanje prepoznatog teksta u PDF";
        SaveIntro = "The recognized text is written into the PDF as invisible text, so that other programs can search and copy it. The pages look the same.", "Prepoznati tekst zapisuje se u PDF kao nevidljivi tekst kako bi ga i drugi programi mogli pretraživati i kopirati. Stranice izgledaju isto.";
        // {0}: a count.
        SavePages = "Recognized pages: {0}", "Prepoznate stranice: {0}";
        SaveNew = "Save as new file…", "Spremi kao novu datoteku…";
        SaveHere = "Save into this file", "Spremi u ovu datoteku";
        SaveHereNote = "\u{201c}Save into this file\u{201d} appends the text to the open file as an incremental update and shows the file again.", "\u{201e}Spremi u ovu datoteku\u{201c} dodaje tekst otvorenoj datoteci kao inkrementalno ažuriranje i ponovno je prikazuje.";
        Signed = "This document is digitally signed. The text is added as an incremental update: the signed bytes stay intact and the signatures can still be verified, but they will report that the document was changed after signing.", "Dokument je digitalno potpisan. Tekst se dodaje kao inkrementalno ažuriranje: potpisani sadržaj ostaje netaknut i potpisi se i dalje mogu provjeriti, ali će pokazivati da je dokument promijenjen nakon potpisivanja.";
        Encrypted = "This document is encrypted; recognized text cannot be written into it. Export the text instead.", "Dokument je šifriran; prepoznati tekst ne može se zapisati u njega. Umjesto toga izvezite tekst.";
        SaveFirst = "The document has unsaved changes. Save them (or undo them) first, then save the recognized text.", "Dokument ima nespremljene promjene. Najprije ih spremite (ili poništite), a zatim spremite prepoznati tekst.";
        NothingRecognized = "No text has been recognized in this document yet.", "U ovom dokumentu još nije prepoznat tekst.";
        Busy = "Text recognition is still running; wait for it or cancel it first.", "Prepoznavanje teksta još traje; pričekajte ga ili ga najprije prekinite.";
        Writing = "Writing…", "Zapisujem…";
        Waiting = "Waiting for the file dialog…", "Čeka se odabir datoteke…";
        // {0}: a file name.
        Saved = "Saved {0}.", "Datoteka {0} je spremljena.";
        SavedHere = "The recognized text was saved into {0}; it is shown again as saved.", "Prepoznati tekst spremljen je u datoteku {0}, koja je ponovno prikazana.";
        // {0}: a count.
        PagesWritten = "Pages with a new text layer: {0}", "Stranice s novim slojem teksta: {0}";
        PagesReplaced = "Pages whose text layer was replaced: {0}", "Stranice kojima je sloj teksta zamijenjen: {0}";
        PagesHadText = "Left alone, they have text of their own: {0}", "Preskočene jer imaju vlastiti tekst: {0}";
        PagesEmpty = "Without recognized words: {0}", "Bez prepoznatih riječi: {0}";
        NothingWritten = "Nothing was written: the recognized pages already have text of their own.", "Ništa nije zapisano: prepoznate stranice već imaju vlastiti tekst.";
        SaveFailed = "Could not save", "Spremanje nije uspjelo";
        FileChanged = "The file was changed on disk since it was opened; nothing was written into it. Save a new file instead.", "Datoteka je na disku promijenjena otkad je otvorena; ništa nije zapisano u nju. Umjesto toga spremite novu datoteku.";
        Open = "Open", "Otvori";
        Show = "Show in folder", "Prikaži u mapi";
        RemoveTitle = "Remove recognized text layer", "Uklanjanje sloja prepoznatog teksta";
        RemoveIntro = "The invisible text that Velor wrote into this PDF is removed; the pages stay as they are.", "Nevidljivi tekst koji je Velor zapisao u ovaj PDF uklanja se; stranice ostaju kakve jesu.";
        // {0}: a count.
        Removed = "Text layer removed from pages: {0}", "Sloj teksta uklonjen sa stranica: {0}";
        NoLayer = "This document has no text layer written by Velor.", "Ovaj dokument nema sloj teksta koji je zapisao Velor.";
        PdfFilter = "PDF documents", "PDF dokumenti";
        TextFilter = "Text files", "Tekstne datoteke";
        HocrFilter = "hOCR files", "hOCR datoteke";
        // {0}: the document's name (without extension).
        NameSearchable = "{0} (searchable).pdf", "{0} (pretraživo).pdf";
        NameNoLayer = "{0} (without text layer).pdf", "{0} (bez sloja teksta).pdf";
        NameText = "{0} (text).txt", "{0} (tekst).txt";
        NameHocr = "{0}.hocr", "{0}.hocr";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// What the interface asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Recognize(Scope),
    /// The page range dialog.
    AskRange,
    Cancel,
    SetLanguage(LanguageChoice),
    SetForce(bool),
    SetSuggest(bool),
    LoadLanguages,
    /// The hint: closed for this document, or turned off.
    DismissHint,
    DontSuggest,
    /// "Save recognized text into the PDF…", "Remove recognized text layer…".
    SaveLayer,
    RemoveLayer,
    /// From their dialog: a new file (`false`) or the open one.
    Write { remove: bool, here: bool },
    Export(Format),
    OpenLanguageSettings,
    CloseDialog,
}

/// Export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Hocr,
}

// ---------------------------------------------------------- menu state

/// What the main menu and the search bar show (published by the app).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenuState {
    /// `Some(false)`: no OCR here (the commands are hidden).
    pub supported: Option<bool>,
    pub has_doc: bool,
    pub page_count: usize,
    /// Recognized pages of the shown document.
    pub recognized: usize,
    /// It has a text layer of ours.
    pub has_layer: bool,
    pub running: bool,
    pub languages: Option<Result<Languages, Problem>>,
    pub loading_languages: bool,
    pub language: LanguageChoice,
    pub force: bool,
    pub suggest: bool,
    /// The shown document looks scanned and is not recognized yet (the
    /// search bar's offer).
    pub scanned: bool,
}

static MENU: Mutex<Option<MenuState>> = Mutex::new(None);

/// Make `s` what the menu shows. Returns whether it changed.
pub fn publish(s: MenuState) -> bool {
    let mut g = MENU.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref() == Some(&s) {
        return false;
    }
    *g = Some(s);
    true
}

fn menu_state() -> MenuState {
    MENU.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

/// Text recognition can be started now (the page's menu offers it).
pub fn offered() -> bool {
    let m = menu_state();
    cfg!(windows) && m.supported != Some(false) && m.has_doc && !m.running
}

fn act(actions: &mut Vec<UiAction>, a: Action) {
    actions.push(UiAction::Ocr(a));
}

/// The "Recognize text" submenu of the main menu (nothing where OCR is
/// not available).
pub fn menu(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    let m = menu_state();
    if !cfg!(windows) || m.supported == Some(false) {
        return;
    }
    let item = crate::ui::menu_item;
    ui.add_enabled_ui(has_doc && m.has_doc, |ui| {
        crate::ui::submenu(ui, T::Menu.get(), |ui| {
            ui.set_min_width(260.0);
            if m.languages.is_none() && !m.loading_languages {
                act(actions, Action::LoadLanguages);
            }
            ui.add_enabled_ui(!m.running, |ui| {
                if item(ui, T::ThisPage.get(), "", false) {
                    act(actions, Action::Recognize(Scope::Page));
                }
                if item(ui, T::VisiblePages.get(), "", false) {
                    act(actions, Action::Recognize(Scope::Visible));
                }
                if item(ui, T::AllPages.get(), "", false) {
                    act(actions, Action::Recognize(Scope::All));
                }
                if item(ui, T::PageRange.get(), "", false) {
                    act(actions, Action::AskRange);
                }
            });
            ui.separator();
            crate::ui::submenu(ui, T::Language.get(), |ui| {
                ui.set_min_width(220.0);
                match &m.languages {
                    None => {
                        ui.add(egui::Label::new(RichText::new(T::LangLoading.get()).color(*TEXT_DIM)).selectable(false));
                    }
                    Some(Err(_)) => {
                        ui.add(egui::Label::new(RichText::new(T::LangNone.get()).color(*TEXT_DIM)).selectable(false));
                    }
                    Some(Ok(l)) => {
                        let profile = l.profile_tag.as_deref().and_then(|t| l.installed.iter().find(|i| i.tag == t)).map(|i| i.name.clone());
                        let label = profile.map_or_else(|| T::LangProfile.get().to_owned(), |n| T::LangProfileNamed.fill(&[&n]));
                        if item(ui, &label, "", m.language == LanguageChoice::UserProfile) {
                            act(actions, Action::SetLanguage(LanguageChoice::UserProfile));
                        }
                        if item(ui, T::LangAuto.get(), "", m.language == LanguageChoice::Auto) {
                            act(actions, Action::SetLanguage(LanguageChoice::Auto));
                        }
                        ui.separator();
                        for i in &l.installed {
                            let on = matches!(&m.language, LanguageChoice::Tag(t) if t.eq_ignore_ascii_case(&i.tag));
                            if item(ui, &i.name, "", on) {
                                act(actions, Action::SetLanguage(LanguageChoice::Tag(i.tag.clone())));
                            }
                        }
                    }
                }
            });
            if item(ui, T::Force.get(), "", m.force) {
                act(actions, Action::SetForce(!m.force));
            }
            ui.separator();
            ui.add_enabled_ui(m.recognized > 0 && !m.running, |ui| {
                if item(ui, T::SaveLayer.get(), "", false) {
                    act(actions, Action::SaveLayer);
                }
            });
            ui.add_enabled_ui(m.has_layer && !m.running, |ui| {
                if item(ui, T::RemoveLayer.get(), "", false) {
                    act(actions, Action::RemoveLayer);
                }
            });
            ui.add_enabled_ui(m.recognized > 0, |ui| {
                crate::ui::submenu(ui, T::Export.get(), |ui| {
                    ui.set_min_width(180.0);
                    if item(ui, T::ExportText.get(), "", false) {
                        act(actions, Action::Export(Format::Text));
                    }
                    if item(ui, T::ExportHocr.get(), "", false) {
                        act(actions, Action::Export(Format::Hocr));
                    }
                });
            });
            ui.separator();
            if item(ui, T::Suggest.get(), "", m.suggest) {
                act(actions, Action::SetSuggest(!m.suggest));
            }
        });
    });
}

/// Under the search field: a search of a scanned document found nothing;
/// recognizing its text is offered.
pub fn search_offer(ui: &mut egui::Ui, st: &crate::search::Status, actions: &mut Vec<UiAction>) {
    if !(st.active && !st.running && st.count == 0) {
        return;
    }
    let m = menu_state();
    if !cfg!(windows) || m.supported == Some(false) || !m.scanned || m.running || m.recognized > 0 {
        return;
    }
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(T::SearchOffer.get()).size(crate::theme::CAPTION).color(*TEXT_DIM)).wrap());
        if ui.small_button(T::HintAction.get()).clicked() {
            act(actions, Action::Recognize(Scope::All));
        }
    });
}

// --------------------------------------------------------------- state

/// The shown document as text recognition knows it.
#[derive(Debug, Clone)]
struct Shown {
    /// `PageSource::id`.
    id: u64,
    key: Option<DocKey>,
    scanned: bool,
    has_layer: bool,
}

/// A running (or just finished) job.
struct Run {
    job: Job,
    key: DocKey,
    cancel: CancelToken,
    /// Pages asked for (also those done before).
    asked: usize,
    /// When the summary of a finished job goes (seconds of `ctx.input` time).
    hide_at: Option<f64>,
}

/// A dialog of text recognition.
enum Dialog {
    Range { text: String, error: Option<String>, count: usize },
    Problem(Problem),
    Message { title: &'static str, body: String },
    /// Save the text into the PDF (`remove`: remove our layer).
    Write { remove: bool, signed: bool, pages: usize, here: bool },
    /// A file is being written (`title`: what for).
    Busy { title: &'static str },
    Report { title: &'static str, lines: Vec<String>, file: Option<PathBuf> },
}

/// What a file task produced.
pub enum FileResult {
    /// The file dialog was closed.
    Cancelled,
    Layer { path: PathBuf, here: bool, report: LayerReport },
    Removed { path: PathBuf, here: bool, pages: usize },
    Exported { path: PathBuf },
    Failed(String),
}

/// What [`Ocr::poll`] found for the app.
#[derive(Debug, Default)]
pub struct Polled {
    /// Pages of `DocKey` whose recognized text arrived.
    pub pages: Vec<(DocKey, usize)>,
    /// The open file was written: show it again.
    pub reload: bool,
    /// Something shown changed.
    pub changed: bool,
}

/// Text recognition's state (an `App` field).
#[derive(Default)]
pub struct Ocr {
    worker: Option<Worker>,
    shown: Option<Shown>,
    stop_analysis: Option<Arc<AtomicBool>>,
    run: Option<Run>,
    next_id: u64,
    pub focus: Arc<Focus>,
    languages: Option<Result<Languages, Problem>>,
    loading_languages: bool,
    prefs: Option<Prefs>,
    /// Documents whose hint was closed (this session).
    dismissed: HashSet<DocKey>,
    dialog: Option<Dialog>,
    task: Option<Task<FileResult>>,
    /// Whether the app runs an automation mode (no hint).
    pub automated: bool,
}

impl Ocr {
    fn worker(&mut self, wake: &Wake) -> Option<&Worker> {
        if self.worker.is_none() {
            self.worker = Worker::start(wake.clone());
        }
        self.worker.as_ref()
    }

    pub fn prefs(&mut self) -> &Prefs {
        self.prefs.get_or_insert_with(crate::ocr_store::load_prefs)
    }

    fn set_prefs(&mut self, f: impl FnOnce(&mut Prefs)) {
        let mut p = self.prefs().clone();
        f(&mut p);
        crate::ocr_store::save_prefs(&p);
        self.prefs = Some(p);
    }

    /// The key of the shown document, once known.
    pub fn shown_key(&self) -> Option<DocKey> {
        self.shown.as_ref().and_then(|s| s.key)
    }

    pub fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.job.is_active())
    }

    /// A modal dialog of text recognition is open.
    pub fn modal(&self) -> bool {
        self.dialog.is_some()
    }

    /// `doc` is shown (or none): a new one is analysed on a thread of its
    /// own (key, stored results, does it look scanned) unless
    /// `hint_pages` is empty.
    pub fn set_shown(&mut self, doc: Option<&Arc<Document>>, hint_pages: Vec<usize>, wake: &Wake) {
        use pdfrust_core::PageSource;
        let id = doc.map(|d| d.id());
        if self.shown.as_ref().map(|s| s.id) == id {
            return;
        }
        if let Some(s) = self.stop_analysis.take() {
            s.store(true, Ordering::Relaxed);
        }
        self.shown = None;
        let Some(doc) = doc else { return };
        self.shown = Some(Shown { id: doc.id(), key: None, scanned: false, has_layer: false });
        if !cfg!(windows) {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_analysis = Some(stop.clone());
        let store = crate::ocr_store::active_dir();
        if let Some(w) = self.worker(wake) {
            w.analyze(doc.clone(), hint_pages, store, stop);
        }
    }

    /// The menu's state as of now.
    pub fn menu_state(&mut self, has_doc: bool, page_count: usize) -> MenuState {
        let prefs = self.prefs().clone();
        let key = self.shown_key();
        let recognized = key.map_or(0, |k| overlay().count(k));
        let shown = self.shown.clone();
        MenuState {
            supported: match &self.languages {
                Some(Err(Problem::Unsupported)) => Some(false),
                Some(_) => Some(true),
                None => None,
            },
            has_doc: has_doc && shown.is_some(),
            page_count,
            recognized,
            has_layer: shown.as_ref().is_some_and(|s| s.has_layer),
            running: self.running(),
            languages: self.languages.clone(),
            loading_languages: self.loading_languages,
            language: prefs.language,
            force: prefs.force,
            suggest: prefs.suggest,
            scanned: shown.is_some_and(|s| s.scanned),
        }
    }

    /// Whether the hint shows for the shown document.
    fn hint(&mut self) -> bool {
        let suggest = self.prefs().suggest;
        let Some(s) = &self.shown else { return false };
        let Some(key) = s.key else { return false };
        ocr_job::hint_shows(suggest, self.dismissed.contains(&key), s.scanned, overlay().count(key), self.running(), self.automated)
            && self.languages.as_ref().is_none_or(|l| l.is_ok())
    }

    /// Take what the threads have done.
    pub fn poll(&mut self) -> Polled {
        let mut out = Polled::default();
        let events = self.worker.as_ref().map(|w| w.poll()).unwrap_or_default();
        for ev in events {
            out.changed = true;
            match ev {
                Event::Languages(r) => {
                    self.loading_languages = false;
                    self.languages = Some(r);
                }
                Event::Analysis(a) => self.analysed(a),
                Event::Job { id, ev } => {
                    let Some(run) = self.run.as_mut().filter(|r| r.job.id == id) else { continue };
                    if let Some(page) = run.job.on(&ev) {
                        out.pages.push((run.key, page));
                    }
                    match &ev {
                        JobEvent::Failed(p) => {
                            if matches!(p, Problem::Unsupported) {
                                self.languages = Some(Err(Problem::Unsupported));
                            }
                            self.dialog = Some(Dialog::Problem(p.clone()));
                        }
                        JobEvent::Finished | JobEvent::Cancelled => run.hide_at = None,
                        _ => {}
                    }
                }
            }
        }
        if let Some(t) = &mut self.task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Lost => {
                    self.task = None;
                    self.dialog = None;
                    out.changed = true;
                }
                Poll::Done(r) => {
                    self.task = None;
                    out.changed = true;
                    out.reload = self.file_done(r);
                }
            }
        }
        out
    }

    fn analysed(&mut self, a: Analysis) {
        let Some(s) = self.shown.as_mut().filter(|s| s.id == a.doc_id) else { return };
        s.key = Some(a.key);
        s.scanned = a.scanned;
        s.has_layer = a.has_layer;
        if a.imported > 0 {
            log::info!("OCR: {} recognized pages taken from the stored results", a.imported);
        }
    }

    pub fn load_languages(&mut self, wake: &Wake) {
        if self.loading_languages || matches!(self.languages, Some(Ok(_))) {
            return;
        }
        self.loading_languages = true;
        if let Some(w) = self.worker(wake) {
            w.languages();
        }
    }

    pub fn set_language(&mut self, l: LanguageChoice) {
        self.set_prefs(|p| p.language = l);
    }

    pub fn set_force(&mut self, on: bool) {
        self.set_prefs(|p| p.force = on);
    }

    pub fn set_suggest(&mut self, on: bool) {
        self.set_prefs(|p| p.suggest = on);
    }

    pub fn dismiss_hint(&mut self) {
        if let Some(k) = self.shown_key() {
            self.dismissed.insert(k);
        }
    }

    pub fn ask_range(&mut self, count: usize) {
        self.dialog = Some(Dialog::Range { text: String::new(), error: None, count });
    }

    pub fn message(&mut self, title: &'static str, body: String) {
        self.dialog = Some(Dialog::Message { title, body });
    }

    pub fn close_dialog(&mut self) {
        if !matches!(self.dialog, Some(Dialog::Busy { .. })) {
            self.dialog = None;
        }
    }

    /// Recognize `pages` of `doc` (whose key is `key`), cancelling a job
    /// that runs. Pages recognized already are left out unless pages with
    /// text are asked for or another language was chosen.
    pub fn start(&mut self, doc: Arc<Document>, key: DocKey, pages: Vec<usize>, wake: &Wake) {
        let prefs = self.prefs().clone();
        let todo = ocr_job::still_to_do(
            &pages,
            |p| overlay().page(key, p).is_some_and(|o| !ocr_job::language_differs(&o.language, &prefs.language)),
            prefs.force,
        );
        if todo.is_empty() {
            self.message(T::Menu.get(), T::AlreadyDone.get().to_owned());
            return;
        }
        if let Some(r) = &self.run {
            r.cancel.cancel();
        }
        self.next_id += 1;
        let cancel = CancelToken::new();
        let spec = JobSpec {
            id: self.next_id,
            doc,
            key,
            pages: todo.clone(),
            language: prefs.language.clone(),
            force: prefs.force,
            cancel: cancel.clone(),
            focus: self.focus.clone(),
            store: crate::ocr_store::active_dir(),
        };
        self.run = Some(Run { job: Job::new(self.next_id, todo.len()), key, cancel, asked: pages.len(), hide_at: None });
        if let Some(w) = self.worker(wake) {
            w.recognize(spec);
        }
        // The hint has done its work.
        self.dismissed.insert(key);
    }

    pub fn cancel(&mut self) {
        if let Some(r) = &mut self.run {
            r.job.cancel();
            r.cancel.cancel();
        }
    }

    // ------------------------------------------------------------ files

    /// "Save recognized text into the PDF…" / "Remove recognized text
    /// layer…": the dialog.
    pub fn ask_write(&mut self, remove: bool, signed: bool, pages: usize, here: bool) {
        self.dialog = Some(Dialog::Write { remove, signed, pages, here });
    }

    /// Write the text layer (or remove ours) on a background thread: into a
    /// new file asked for with a dialog, or into `path` itself.
    pub fn write(&mut self, doc: Arc<Document>, key: DocKey, path: PathBuf, remove: bool, here: bool, wake: &Wake) {
        let pages: Vec<OcrPage> = overlay().pages(key).iter().map(|p| (**p).clone()).collect();
        let stem = toolkit::stem(&path);
        let dir = path.parent().map(Path::to_path_buf);
        let shown = path.clone();
        let task = Task::spawn(wake, "pdfrust-ocr-save", move |_| {
            let target = if here {
                shown.clone()
            } else {
                let name = if remove { T::NameNoLayer.fill(&[&stem]) } else { T::NameSearchable.fill(&[&stem]) };
                match toolkit::save_dialog(T::SaveTitle.get(), T::PdfFilter.get(), &["pdf"], dir, &name) {
                    Some(p) => p,
                    None => return FileResult::Cancelled,
                }
            };
            let here = here || toolkit::same_file(&target, &shown);
            if remove {
                match pdfrust_ocr::remove_text_layers(&doc) {
                    Ok(None) => FileResult::Failed(T::NoLayer.get().to_owned()),
                    Ok(Some((update, changed))) => match write_update(&doc, &update, &target, here) {
                        Ok(()) => FileResult::Removed { path: target, here, pages: changed.len() },
                        Err(e) => FileResult::Failed(e),
                    },
                    Err(e) => FileResult::Failed(e.to_string()),
                }
            } else {
                match pdfrust_ocr::text_layer_update(&doc, &pages, &LayerOptions::default()) {
                    // Nothing to write (the pages have text of their own).
                    Ok((update, report)) if update.is_empty() => FileResult::Layer { path: target, here: false, report },
                    Ok((update, report)) => match write_update(&doc, &update, &target, here) {
                        Ok(()) => FileResult::Layer { path: target, here, report },
                        Err(e) => FileResult::Failed(e),
                    },
                    Err(e) => FileResult::Failed(e.to_string()),
                }
            }
        });
        self.dialog = Some(Dialog::Busy { title: if remove { T::RemoveTitle.get() } else { T::SaveTitle.get() } });
        self.task = task;
        if self.task.is_none() {
            self.dialog = None;
        }
    }

    /// Export the recognized text of `key` as `format` (a file dialog
    /// first).
    pub fn export(&mut self, key: DocKey, path: Option<PathBuf>, format: Format, wake: &Wake) {
        let pages: Vec<OcrPage> = overlay().pages(key).iter().map(|p| (**p).clone()).collect();
        if pages.is_empty() {
            self.message(T::Export.get(), T::NothingRecognized.get().to_owned());
            return;
        }
        let stem = path.as_deref().map_or_else(|| "document".to_owned(), toolkit::stem);
        let dir = path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let task = Task::spawn(wake, "pdfrust-ocr-export", move |_| {
            let (name, filter, ext): (String, &str, &'static [&'static str]) = match format {
                Format::Text => (T::NameText.fill(&[&stem]), T::TextFilter.get(), &["txt"]),
                Format::Hocr => (T::NameHocr.fill(&[&stem]), T::HocrFilter.get(), &["hocr"]),
            };
            let Some(target) = toolkit::save_dialog(T::Export.get(), filter, ext, dir, &name) else { return FileResult::Cancelled };
            let body = match format {
                Format::Text => pdfrust_ocr::to_text(&pages),
                Format::Hocr => pdfrust_ocr::to_hocr(&pages, &stem),
            };
            match write_file(&target, body.as_bytes()) {
                Ok(()) => FileResult::Exported { path: target },
                Err(e) => FileResult::Failed(e.to_string()),
            }
        });
        self.dialog = Some(Dialog::Busy { title: T::Export.get() });
        self.task = task;
        if self.task.is_none() {
            self.dialog = None;
        }
    }

    /// A file task ended; returns whether the open file was written.
    fn file_done(&mut self, r: FileResult) -> bool {
        let name = |p: &Path| toolkit::file_name(p);
        match r {
            FileResult::Cancelled => {
                self.dialog = None;
                false
            }
            FileResult::Failed(e) => {
                self.dialog = Some(Dialog::Message { title: T::SaveFailed.get(), body: e });
                false
            }
            FileResult::Exported { path } => {
                self.dialog = Some(Dialog::Report { title: T::Export.get(), lines: vec![T::Saved.fill(&[&name(&path)])], file: Some(path) });
                false
            }
            FileResult::Removed { path, here, pages } => {
                let first = if here { T::SavedHere.fill(&[&name(&path)]) } else { T::Saved.fill(&[&name(&path)]) };
                self.dialog = Some(Dialog::Report { title: T::RemoveTitle.get(), lines: vec![first, T::Removed.fill(&[&pages])], file: (!here).then_some(path) });
                here
            }
            FileResult::Layer { path, here, report } => {
                let lines = report_lines(&report, here, &name(&path));
                let wrote = !report.written.is_empty() || !report.replaced.is_empty();
                self.dialog = Some(Dialog::Report { title: T::SaveTitle.get(), lines, file: (wrote && !here).then_some(path) });
                if here && wrote {
                    if let Some(s) = &mut self.shown {
                        s.has_layer = true;
                    }
                }
                here && wrote
            }
        }
    }

    // ------------------------------------------------------------ drawing

    /// The pill, the hint and the dialogs. Returns the area they take over
    /// the page area (the pointer there goes to egui).
    pub fn show(&mut self, ctx: &egui::Context, viewport: egui::Rect, actions: &mut Vec<UiAction>) -> Option<egui::Rect> {
        let mut area: Option<egui::Rect> = None;
        let mut add = |r: egui::Rect| area = Some(area.map_or(r, |a| a.union(r)));
        let now = ctx.input(|i| i.time);
        let frame = toolkit::floating_frame(ctx);
        let bottom = egui::pos2(viewport.center().x, viewport.bottom() - 14.0);
        let width = (viewport.width() - 40.0).clamp(200.0, 520.0);

        // Progress (and the summary of a job that ended, for a few seconds).
        let mut pill_shown = false;
        if let Some(run) = &mut self.run {
            let active = run.job.is_active();
            if !active && run.hide_at.is_none() {
                run.hide_at = Some(now + 6.0);
            }
            if run.hide_at.is_some_and(|t| now >= t) {
                self.run = None;
            } else {
                pill_shown = true;
                let job = run.job.clone();
                let asked = run.asked;
                if let Some(t) = run.hide_at {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64((t - now).max(0.05)));
                }
                let r = egui::Area::new(Id::unique("pdfrust-ocr-progress"))
                    .order(egui::Order::Foreground)
                    .pivot(Align2::CENTER_BOTTOM)
                    .fixed_pos(bottom)
                    .show(ctx, |ui| {
                        frame.show(ui, |ui| {
                            ui.set_max_width(width);
                            pill(ui, &job, asked, actions);
                        });
                    });
                add(r.response.rect);
            }
        }

        // The hint, where the pill would be.
        if !pill_shown && self.hint() {
            let r = egui::Area::new(Id::unique("pdfrust-ocr-hint"))
                .order(egui::Order::Foreground)
                .pivot(Align2::CENTER_BOTTOM)
                .fixed_pos(bottom)
                .show(ctx, |ui| {
                    frame.show(ui, |ui| {
                        ui.set_max_width(width);
                        // The text on its own line (with the close button),
                        // the choices under it.
                        ui.horizontal(|ui| {
                            ui.scope(|ui| {
                                ui.set_max_width((width - 36.0).max(120.0));
                                let l = ui.add(egui::Label::new(RichText::new(T::Hint.get()).color(*TEXT)).wrap());
                                crate::a11y::notice(&l, T::Hint.get());
                            });
                            ui.add_space(8.0);
                            if crate::motion::icon_btn(ui, crate::icons::Icon::Close, egui::Vec2::splat(24.0), false, T::Dismiss.get()).clicked() {
                                act(actions, Action::DismissHint);
                            }
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if toolkit::primary(ui, T::HintAction.get()).clicked() {
                                act(actions, Action::Recognize(Scope::All));
                            }
                            if ui.button(T::DontSuggest.get()).clicked() {
                                act(actions, Action::DontSuggest);
                            }
                        });
                    });
                });
            add(r.response.rect);
        }

        if self.dialog.is_some() {
            self.dialog_ui(ctx, actions);
            add(viewport);
        }
        area
    }

    fn dialog_ui(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        let Some(dialog) = &mut self.dialog else { return };
        let frame = toolkit::dialog_frame(ctx);
        let width = toolkit::dialog_width(ctx, 480.0);
        let r = egui::Modal::new(Id::unique("pdfrust-ocr-dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            match dialog {
                Dialog::Range { text, error, count } => {
                    toolkit::heading(ui, T::RangeTitle.get(), T::RangeIntro.get());
                    let mut go = false;
                    ui.horizontal(|ui| {
                        toolkit::label(ui, T::Pages.get(), 72.0);
                        let r = ui.add(TextEdit::singleline(text).desired_width(220.0).margin(Margin::symmetric(6, 5)).hint_text(T::PagesHint.get()));
                        if !r.has_focus() && text.is_empty() {
                            r.request_focus();
                        }
                        go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    });
                    if let Some(e) = error {
                        toolkit::error(ui, e);
                    }
                    toolkit::button_row(ui, |ui| {
                        if toolkit::primary(ui, T::Recognize.get()).clicked() {
                            go = true;
                        }
                        if ui.button(T::Cancel.get()).clicked() {
                            act(actions, Action::CloseDialog);
                        }
                    });
                    if go {
                        match toolkit::pages(text, *count) {
                            Ok(p) if !p.is_empty() => {
                                act(actions, Action::Recognize(Scope::Pages(p)));
                                act(actions, Action::CloseDialog);
                            }
                            Ok(_) => *error = Some(T::PagesHint.get().to_owned()),
                            Err(e) => *error = Some(e),
                        }
                    }
                    false
                }
                Dialog::Problem(p) => {
                    let body = match p {
                        Problem::Unsupported => T::Unsupported.get().to_owned(),
                        Problem::NoLanguage => T::NoLanguage.get().to_owned(),
                        Problem::NotInstalled { tag, available } => T::NotInstalled.fill(&[&*tag, &*available]),
                        Problem::Other(e) => T::EngineFailed.fill(&[&*e]),
                    };
                    let settings = matches!(p, Problem::NoLanguage | Problem::NotInstalled { .. });
                    toolkit::heading(ui, T::ProblemTitle.get(), "");
                    ui.add(egui::Label::new(RichText::new(body).color(*TEXT)).wrap());
                    toolkit::button_row(ui, |ui| {
                        if settings && cfg!(windows) && ui.button(T::OpenSettings.get()).clicked() {
                            act(actions, Action::OpenLanguageSettings);
                        }
                        ui.button(T::Close.get()).clicked()
                    })
                }
                Dialog::Message { title, body } => {
                    toolkit::heading(ui, title, "");
                    ui.add(egui::Label::new(RichText::new(body.as_str()).color(*TEXT)).wrap());
                    toolkit::button_row(ui, |ui| toolkit::primary(ui, T::Ok.get()).clicked())
                }
                Dialog::Write { remove, signed, pages, here } => {
                    let (remove, signed, pages, here) = (*remove, *signed, *pages, *here);
                    if remove {
                        toolkit::heading(ui, T::RemoveTitle.get(), T::RemoveIntro.get());
                    } else {
                        toolkit::heading(ui, T::SaveTitle.get(), T::SaveIntro.get());
                        toolkit::dim(ui, &T::SavePages.fill(&[&pages]));
                    }
                    if signed {
                        ui.add(egui::Label::new(RichText::new(T::Signed.get()).color(*WARN)).wrap());
                    }
                    if here {
                        toolkit::dim(ui, T::SaveHereNote.get());
                    }
                    toolkit::button_row(ui, |ui| {
                        if toolkit::primary(ui, T::SaveNew.get()).clicked() {
                            act(actions, Action::Write { remove, here: false });
                        }
                        if here && ui.button(T::SaveHere.get()).clicked() {
                            act(actions, Action::Write { remove, here: true });
                        }
                        ui.button(T::Cancel.get()).clicked()
                    })
                }
                Dialog::Busy { title } => {
                    toolkit::heading(ui, title, "");
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.add(egui::Label::new(RichText::new(T::Writing.get()).color(*TEXT_DIM)).selectable(false));
                    });
                    false
                }
                Dialog::Report { title, lines, file } => {
                    toolkit::heading(ui, title, "");
                    let max_h = (ui.ctx().content_rect().height() - 240.0).clamp(140.0, 440.0);
                    toolkit::scroll(ui, "pdfrust-ocr-report", max_h, |ui| {
                        for (i, l) in lines.iter().enumerate() {
                            if i == 0 {
                                ui.add(egui::Label::new(RichText::new(l.as_str()).color(*TEXT)).wrap());
                            } else {
                                toolkit::dim(ui, l);
                            }
                        }
                    });
                    let file = file.clone();
                    toolkit::button_row(ui, |ui| {
                        let mut close = false;
                        if let Some(f) = &file {
                            if f.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) && toolkit::primary(ui, T::Open.get()).clicked() {
                                actions.push(UiAction::OpenPath(f.clone()));
                                close = true;
                            }
                            if ui.button(T::Show.get()).clicked() {
                                toolkit::reveal(f);
                            }
                        }
                        close | ui.button(T::Close.get()).clicked()
                    })
                }
            }
        });
        if r.inner || (r.should_close() && !matches!(self.dialog, Some(Dialog::Busy { .. }))) {
            self.dialog = None;
        }
    }
}

/// The lines of the report on a written text layer.
fn report_lines(r: &LayerReport, here: bool, name: &str) -> Vec<String> {
    let first = if r.written.is_empty() && r.replaced.is_empty() {
        T::NothingWritten.get().to_owned()
    } else if here {
        T::SavedHere.fill(&[&name])
    } else {
        T::Saved.fill(&[&name])
    };
    let mut v = vec![first];
    for (n, t) in [
        (r.written.len(), T::PagesWritten),
        (r.replaced.len(), T::PagesReplaced),
        (r.skipped_text.len(), T::PagesHadText),
        (r.skipped_empty.len(), T::PagesEmpty),
    ] {
        if n > 0 {
            v.push(t.fill(&[&n]));
        }
    }
    v
}

/// The progress pill's content.
fn pill(ui: &mut egui::Ui, job: &Job, asked: usize, actions: &mut Vec<UiAction>) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.horizontal(|ui| {
            let (label, color) = match &job.phase {
                Phase::Running => match job.current {
                    Some((page, _)) => (T::Progress.fill(&[&(page + 1), &(job.done + 1).min(job.total), &job.total]), *TEXT),
                    None => (T::Starting.get().to_owned(), *TEXT),
                },
                Phase::Cancelling => (T::Cancelling.get().to_owned(), *TEXT_DIM),
                Phase::Finished if job.recognized == 0 && job.skipped_text > 0 && job.failed.is_empty() => (T::AlreadyText.get().to_owned(), *TEXT_DIM),
                Phase::Finished => (T::Finished.fill(&[&job.recognized, &asked.max(job.total)]), *TEXT),
                Phase::Cancelled => (T::Stopped.get().to_owned(), *TEXT_DIM),
                Phase::Failed(_) => (T::ProblemTitle.get().to_owned(), *DANGER),
            };
            ui.add(egui::Label::new(RichText::new(label).color(color)).wrap());
            ui.add_space(8.0);
            if job.is_active() {
                ui.add_enabled_ui(job.phase == Phase::Running, |ui| {
                    if ui.button(T::Cancel.get()).clicked() {
                        act(actions, Action::Cancel);
                    }
                });
            }
        });
        if job.is_active() {
            ui.add(egui::ProgressBar::new(job.fraction()).desired_height(4.0));
        } else {
            let mut notes = Vec::new();
            if job.phase == Phase::Finished && job.recognized > 0 && job.recognized == job.empty {
                notes.push(T::NoWords.get().to_owned());
            }
            if job.skipped_text > 0 && job.recognized > 0 {
                notes.push(T::SkippedText.fill(&[&job.skipped_text]));
            }
            if !job.failed.is_empty() {
                notes.push(T::FailedPages.fill(&[&job.failed.len()]));
            }
            if !notes.is_empty() {
                ui.add(egui::Label::new(RichText::new(notes.join(" \u{00B7} ")).size(crate::theme::CAPTION).color(*TEXT_DIM)).wrap());
            }
        }
    });
}

/// Write `data` to `target` (a temporary file renamed over it).
fn write_file(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = pdfrust_annot::incr::write_temp(target, data, &[])?;
    pdfrust_annot::incr::replace(&tmp, target, std::time::Duration::from_secs(2)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Write `doc` followed by the incremental `update` to `target`. Into a
/// new file: a temporary file renamed over it. Into the open file
/// (`here`): only if it is still the file `doc` was read from (as long,
/// ending in the same bytes); the whole file is written next to it and
/// renamed over it, or, while the reader still maps it (Windows), the
/// update is appended to it, as the editor's save does in that case. A
/// failed append is cut off again.
pub fn write_update(doc: &Document, update: &[u8], target: &Path, here: bool) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let base: &[u8] = doc.pdf().data().as_ref();
    let io = |e: std::io::Error| e.to_string();
    if here {
        // Still the file as opened?
        let mut f = std::fs::File::open(target).map_err(io)?;
        let len = f.metadata().map_err(io)?.len();
        if len != base.len() as u64 {
            return Err(T::FileChanged.get().to_owned());
        }
        let tail = len.min(64 * 1024);
        let mut end = vec![0u8; tail as usize];
        f.seek(SeekFrom::Start(len - tail)).map_err(io)?;
        f.read_exact(&mut end).map_err(io)?;
        if end[..] != base[base.len() - tail as usize..] {
            return Err(T::FileChanged.get().to_owned());
        }
    }
    let tmp = pdfrust_annot::incr::write_temp(target, base, update).map_err(io)?;
    match pdfrust_annot::incr::replace(&tmp, target, std::time::Duration::from_millis(if here { 200 } else { 5000 })) {
        Ok(()) => Ok(()),
        Err(e) if here => {
            let _ = std::fs::remove_file(&tmp);
            log::info!("OCR text layer: replacing the open file failed ({e}); appending the update to it");
            let mut t = std::fs::OpenOptions::new().read(true).write(true).open(target).map_err(io)?;
            if t.metadata().map_err(io)?.len() != base.len() as u64 {
                return Err(T::FileChanged.get().to_owned());
            }
            let written = (|| {
                t.seek(SeekFrom::Start(base.len() as u64))?;
                t.write_all(update)?;
                t.sync_all()
            })();
            if let Err(e) = written {
                let _ = t.set_len(base.len() as u64);
                return Err(e.to_string());
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.to_string())
        }
    }
}

/// Open Windows' language settings (an explicit click).
pub fn open_language_settings() {
    #[cfg(windows)]
    {
        if let Err(e) = std::process::Command::new("explorer.exe").arg("ms-settings:regionlanguage").spawn() {
            log::warn!("could not open the language settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfrust-ocr-ui-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d.join(name)
    }

    #[test]
    fn texts_have_both_languages() {
        text::check_texts();
    }

    #[test]
    fn a_text_layer_is_written_as_an_incremental_update() {
        let doc = crate::ocr_text::tests::scan_document(51);
        let base: &[u8] = doc.pdf().data().as_ref();
        let base = base.to_vec();
        let pages = vec![crate::ocr_text::tests::ocr(0, &[&[("Searchable", [2.0, 2.0, 25.0, 8.0])]]), crate::ocr_text::tests::ocr(1, &[&[("Dup", [20.0, 360.0, 60.0, 375.0])]])];
        let (update, report) = pdfrust_ocr::text_layer_update(&doc, &pages, &LayerOptions::default()).unwrap();
        assert_eq!(report.written, vec![0]);
        assert_eq!(report.skipped_text, vec![1], "the page with text of its own is left alone");
        assert_eq!(report_lines(&report, false, "a.pdf").len(), 3);

        // A new file: the original bytes, then the update.
        let out = temp("new.pdf");
        write_update(&doc, &update, &out, false).unwrap();
        let written = std::fs::read(&out).unwrap();
        assert!(written.starts_with(&base) && written.len() == base.len() + update.len());
        let reread = Document::open(&out).unwrap();
        assert!(pdfrust_ocr::has_text_layer(&reread, 0));
        assert!(reread.page_text(0).unwrap().text().contains("Searchable"));

        // Into "the open file": only while it is the file as read.
        let here = temp("here.pdf");
        std::fs::write(&here, &base).unwrap();
        write_update(&doc, &update, &here, true).unwrap();
        assert_eq!(std::fs::read(&here).unwrap(), written);
        // Now it is longer than the document read: refused, untouched.
        assert_eq!(write_update(&doc, &update, &here, true), Err(T::FileChanged.get().to_owned()));
        assert_eq!(std::fs::read(&here).unwrap(), written);
        // Same length, other bytes: refused.
        let mut other = base.clone();
        let n = other.len();
        other[n - 3] ^= 1;
        std::fs::write(&here, &other).unwrap();
        assert!(write_update(&doc, &update, &here, true).is_err());

        // And removed again.
        let (undo, changed) = pdfrust_ocr::remove_text_layers(&reread).unwrap().unwrap();
        assert_eq!(changed, vec![0]);
        let out2 = temp("removed.pdf");
        write_update(&reread, &undo, &out2, false).unwrap();
        let back = Document::open(&out2).unwrap();
        assert!(!pdfrust_ocr::has_text_layer(&back, 0));
        drop((reread, back));
        let _ = std::fs::remove_dir_all(out.parent().unwrap());
    }

    #[test]
    fn exports_of_recognized_pages() {
        let pages = vec![crate::ocr_text::tests::ocr(0, &[&[("Dobar", [1.0, 1.0, 5.0, 3.0]), ("dan", [6.0, 1.0, 9.0, 3.0])]])];
        let out = temp("export.txt");
        write_file(&out, pdfrust_ocr::to_text(&pages).as_bytes()).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "Dobar dan\n");
        let h = pdfrust_ocr::to_hocr(&pages, "x");
        assert!(h.contains("ocrx_word") && h.contains(">dan<"));
    }

    #[test]
    fn the_menu_state_is_published_once_per_change() {
        let s = MenuState { has_doc: true, page_count: 3, ..MenuState::default() };
        publish(s.clone());
        assert!(!publish(s.clone()));
        assert!(publish(MenuState { recognized: 1, ..s }));
        assert_eq!(menu_state().recognized, 1);
    }
}
