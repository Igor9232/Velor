//! The command palette (Ctrl+K): every command of the main menu, the
//! toolbar and the tools, found by typing a few letters of its name, in
//! English or in Croatian, or a word it is known by ("ispis", "prepress",
//! "ocr"), with or without the diacritics (`sadrzaj` finds "Sadržaj").
//! The list shows each command's area and its shortcut; Up / Down choose,
//! Enter runs, Esc or a click outside closes.
//!
//! A command is one of the interface's existing actions ([`UiAction`], as
//! the menus send it) or one of the few requests the menus make without one
//! ([`Op`], which `app.rs` carries out with the same calls); this module
//! holds no behaviour of its own. Commands that need what is not there (a
//! document, a text selection, a form ...) are left out of the list, and
//! [`Palette::show`] only ever returns a command that is available.

use egui::{Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Margin, Modifiers, Rect, Sense, Stroke, StrokeKind, TextEdit, Vec2};

use crate::create_export::{Create, Export};
use crate::edit::{EditAction, Tool};
use crate::forms::{DataFormat, FormCmd};
use crate::l10n::{plurals, texts, Lang, Plural, Text};
use crate::nav::SideTab;
use crate::pagetools::Tool as Page;
use crate::readmode::Paper;
use crate::theme::{ACCENT_SOFT, CHROME_BG, FIELD_EDGE, HOVER, POPUP_BG, POPUP_EDGE, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::ui::{PageMode, UiAction, UiInput};

texts! { pub enum T {
    Title = "Command palette", "Paleta naredbi";
    Hint = "Type a command…", "Upišite naredbu…";
    NoMatch = "No matching command", "Nema odgovarajuće naredbe";
    NeedsDoc = "Open a document to see all commands.", "Otvorite dokument za sve naredbe.";
    Keys = "↑ ↓ choose  ·  Enter run  ·  Esc close", "↑ ↓ odabir  ·  Enter pokreni  ·  Esc zatvori";

    // Areas (the tag beside each command).
    CatFile = "File", "Datoteka";
    CatEdit = "Edit", "Uređivanje";
    CatView = "View", "Prikaz";
    CatReading = "Reading mode", "Način čitanja";
    CatPanels = "Side panel", "Bočna ploča";
    CatAnnotate = "Annotate", "Komentari";
    CatForms = "Form", "Obrazac";
    CatRedact = "Redact", "Redigiranje";
    CatPages = "Pages", "Stranice";
    CatDocument = "Document", "Dokument";
    CatOcr = "OCR", "OCR";
    CatPrepress = "Print production", "Priprema za tisak";
    CatSign = "Signatures", "Potpisi";
    CatApp = "Velor", "Velor";

    // File.
    Open = "Open…", "Otvori…";
    Save = "Save", "Spremi";
    SaveAs = "Save as / save a copy…", "Spremi kao / spremi kopiju…";
    Print = "Print…", "Ispis…";
    Reload = "Reload from disk", "Ponovno učitaj s diska";
    CloseDoc = "Close document", "Zatvori dokument";
    ReopenClosed = "Reopen the closed tab", "Ponovno otvori zatvorenu karticu";
    NewWindow = "Move the tab to a new window", "Premjesti karticu u novi prozor";
    Merge = "Merge files into one PDF…", "Spoji datoteke u jedan PDF…";
    Compare = "Compare documents…", "Usporedi dokumente…";
    NewImages = "New PDF from images…", "Novi PDF iz slika…";
    NewBlank = "New blank PDF…", "Novi prazni PDF…";
    NewText = "New PDF from a text file…", "Novi PDF iz tekstne datoteke…";
    NewClipboard = "New PDF from the image on the clipboard…", "Novi PDF iz slike u međuspremniku…";
    ExportText = "Export text of pages…", "Izvezi tekst stranica…";
    ExportMarkdown = "Export text as Markdown…", "Izvezi tekst kao Markdown…";
    ExportHtml = "Export text as HTML…", "Izvezi tekst kao HTML…";
    ExportDocx = "Export as a Word document (DOCX)…", "Izvezi kao Word dokument (DOCX)…";
    ExportCsv = "Export tables as CSV…", "Izvezi tablice kao CSV…";
    ExportPages = "Export pages as images (PNG, JPEG, TIFF)…", "Izvezi stranice kao slike (PNG, JPEG, TIFF)…";
    ExportSvg = "Export pages as SVG…", "Izvezi stranice kao SVG…";
    ExportImages = "Extract the images in pages…", "Izdvoji slike sa stranica…";
    ExportOutline = "Export bookmarks…", "Izvezi knjižne oznake…";

    // Edit.
    Undo = "Undo", "Poništi";
    Redo = "Redo", "Ponovi";
    Find = "Find…", "Traži…";
    Copy = "Copy the selected text", "Kopiraj odabrani tekst";
    SelectAll = "Select all text", "Odaberi sav tekst";
    GoToPage = "Go to page…", "Idi na stranicu…";
    ContentEdit = "Edit page content…", "Uredi sadržaj stranice…";

    // View.
    ZoomIn = "Zoom in", "Povećaj prikaz";
    ZoomOut = "Zoom out", "Smanji prikaz";
    FitPage = "Fit page", "Cijela stranica";
    ActualSize = "Actual size (100 %)", "Stvarna veličina (100 %)";
    FitWidth = "Fit width", "Prilagodi širini";
    FitVisible = "Fit visible (the content without margins)", "Prilagodi sadržaju (bez margina)";
    RotateCw = "Rotate the view clockwise", "Zakreni prikaz udesno";
    RotateCcw = "Rotate the view counter-clockwise", "Zakreni prikaz ulijevo";
    OnePage = "One page", "Jedna stranica";
    TwoPages = "Two pages", "Dvije stranice";
    TwoCover = "Two pages, cover alone", "Dvije stranice, naslovnica zasebno";
    Paged = "Page by page / continuous", "Stranicu po stranicu / neprekinuto";
    HandTool = "Hand tool", "Alat ruka";
    SelectTool = "Selection tool", "Alat za odabir";
    Marquee = "Marquee zoom", "Zumiranje okvirom";
    Loupe = "Loupe", "Povećalo";
    Snapshot = "Snapshot of an area", "Snimka područja";
    Present = "Presentation", "Prezentacija";
    FullScreen = "Full screen", "Cijeli zaslon";
    Toolbar = "Show or hide the toolbar", "Prikaži ili sakrij alatnu traku";
    Reflow = "Reflow the text to the window", "Prilagođeni tekst (po širini prozora)";
    ReadAloud = "Read aloud from the page in view", "Čitaj naglas od prikazane stranice";
    StopReading = "Stop reading aloud", "Zaustavi čitanje naglas";
    Hud = "Performance overlay", "Prikaz performansi";

    // Reading mode.
    Day = "Day (the document's colours)", "Dnevni (boje dokumenta)";
    Night = "Night", "Noćni";
    Sepia = "Sepia", "Sepija";
    Custom = "Custom colours", "Vlastite boje";

    // Side panel.
    Thumbnails = "Page thumbnails", "Sličice stranica";
    Outline = "Outline (bookmarks)", "Sadržaj (knjižne oznake)";
    Comments = "Comments list", "Popis komentara";
    Attachments = "Attachments", "Privici";
    Layers = "Layers", "Slojevi";
    Tags = "Tags (document structure)", "Oznake strukture dokumenta";
    SigPanel = "Signature panel", "Ploča s potpisima";

    // Annotate.
    AnnotToolbar = "Annotation toolbar", "Alatna traka za komentare";
    DeleteAnnot = "Delete the selected comments", "Izbriši odabrane komentare";

    // Form.
    FormHighlight = "Highlight form fields", "Istakni polja obrasca";
    FormRequired = "Highlight required fields", "Istakni obavezna polja";
    FormExportFdf = "Export form data (FDF)…", "Izvezi podatke obrasca (FDF)…";
    FormExportXfdf = "Export form data (XFDF)…", "Izvezi podatke obrasca (XFDF)…";
    FormExportCsv = "Export form data (CSV)…", "Izvezi podatke obrasca (CSV)…";
    FormImport = "Import form data…", "Uvezi podatke obrasca…";
    FormCalculate = "Calculate fields automatically", "Automatski izračunaj polja";
    CommentsFdf = "Export comments (FDF)…", "Izvezi komentare (FDF)…";
    CommentsXfdf = "Export comments (XFDF)…", "Izvezi komentare (XFDF)…";
    CommentsImport = "Import comments…", "Uvezi komentare…";
    Flatten = "Flatten form fields and comments…", "Spljošti polja obrasca i komentare…";
    FormReset = "Reset form…", "Poništi obrazac…";
    FormDesign = "Edit form (add and change fields)", "Uredi obrazac (dodaj i mijenjaj polja)";

    // Redact.
    RedactMark = "Mark for redaction", "Označi za redigiranje";
    RedactSearch = "Mark all search results for redaction", "Označi sve rezultate pretraživanja za redigiranje";
    RedactApply = "Apply redactions…", "Primijeni redigiranje…";
    RedactRemove = "Remove all redaction marks", "Ukloni sve oznake redigiranja";
    Sanitize = "Remove hidden information…", "Ukloni skrivene podatke…";

    // Pages.
    Organize = "Organize pages…", "Organiziraj stranice…";
    Extract = "Extract pages…", "Izdvoji stranice…";
    Split = "Split the document…", "Podijeli dokument…";
    DeletePages = "Delete pages…", "Izbriši stranice…";
    Insert = "Insert pages…", "Umetni stranice…";
    RotatePages = "Rotate pages…", "Zakreni stranice…";
    Crop = "Crop pages…", "Obreži stranice…";
    Resize = "Resize pages…", "Promijeni veličinu stranica…";
    Spreads = "Split spreads…", "Podijeli dvostrane prikaze…";
    NUp = "Pages per sheet (n-up)…", "Više stranica po listu…";
    Blank = "Insert blank pages…", "Umetni prazne stranice…";
    Stamp = "Watermark, header and footer, Bates…", "Vodeni žig, zaglavlje i podnožje, Bates…";
    Bookmarks = "Edit bookmarks", "Uredi knjižne oznake";

    // Document.
    Properties = "Document properties", "Svojstva dokumenta";
    Protect = "Protect with a password…", "Zaštiti lozinkom…";
    Unprotect = "Remove the protection…", "Ukloni zaštitu…";
    Reduce = "Reduce file size…", "Smanji veličinu datoteke…";
    WebView = "Save for fast web view…", "Spremi za brzi prikaz na webu…";
    PdfaCheck = "Check a PDF standard (PDF/A, PDF/X)…", "Provjeri PDF normu (PDF/A, PDF/X)…";
    PdfaConvert = "Convert to PDF/A…", "Pretvori u PDF/A…";
    Destinations = "Named destination…", "Imenovano odredište…";
    ReadingOrder = "Copy page text in reading order", "Kopiraj tekst stranice redom čitanja";

    // OCR.
    OcrPage = "Recognize text: this page", "Prepoznaj tekst: ova stranica";
    OcrVisible = "Recognize text: pages in view", "Prepoznaj tekst: vidljive stranice";
    OcrAll = "Recognize text: all pages", "Prepoznaj tekst: sve stranice";
    OcrRange = "Recognize text: page range…", "Prepoznaj tekst: raspon stranica…";

    // Print production.
    Boxes = "Page boxes (trim, bleed)", "Okviri stranice (trim, bleed)";
    Measure = "Measure", "Mjerenje";
    Preview = "Output preview (separations, soft proof)", "Pregled izlaza (separacije, probni otisak)";
    Inspect = "Inspect objects", "Pregled objekata";
    Rulers = "Rulers and guides", "Ravnala i vodilice";
    Preflight = "Preflight and fixups", "Provjera i ispravci";
    PrepressInfo = "Print production info…", "Podaci za tisak…";

    // Signatures.
    Sign = "Sign the document…", "Potpiši dokument…";
    Timestamp = "Add document time-stamp…", "Dodaj vremenski žig dokumenta…";
    Ltv = "Add long-term validation data…", "Dodaj podatke za dugoročnu provjeru…";
    SigDetails = "Signature details…", "Pojedinosti potpisa…";
    Trust = "Trust and validation settings…", "Postavke pouzdanosti i provjere…";

    // The program.
    Settings = "Settings…", "Postavke…";
    Shortcuts = "Keyboard shortcuts", "Tipkovnički prečaci";
    Updates = "Check for updates…", "Provjeri ažuriranja…";
    About = "About Velor", "O Veloru";
    DefaultApp = "Make Velor the default PDF app…", "Postavi Velor kao zadani program za PDF…";
} }

plurals! { pub enum N {
    Commands = ["{0} command", "{0} commands"], ["{0} naredba", "{0} naredbe", "{0} naredbi"];
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

// ------------------------------------------------------------- commands

/// What a command does that is not a [`UiAction`]: what the menus do with
/// the interface's state or a tool's request, carried out by `app.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Show this tab of the side panel (opening the panel).
    Panel(SideTab),
    Toolbar,
    Find,
    GoToPage,
    Properties,
    Shortcuts,
    Settings,
    SignatureDetails,
    ZoomIn,
    ZoomOut,
    FitPage,
    FitWidth,
    ActualSize,
    /// Page by page on or off (Ctrl+7).
    TogglePaged,
    Reading(Paper),
    /// The reflow view (Ctrl+Shift+L).
    Reflow,
    /// "Compare documents…" (`compare_ui.rs`).
    Compare,
    /// "Edit content…" (`content_tool.rs`).
    ContentEdit,
    Sign,
    Timestamp,
    Ltv,
    Trust,
    Updates,
    About,
    DefaultApp,
}

/// What running a command does.
#[derive(Debug, Clone, PartialEq)]
pub enum Run {
    /// The interface action the menu sends.
    Act(UiAction),
    Do(Op),
}

/// The area a command belongs to (the tag beside it; also searched).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cat {
    File,
    Edit,
    View,
    Reading,
    Panels,
    Annotate,
    Forms,
    Redact,
    Pages,
    Document,
    Ocr,
    Prepress,
    Sign,
    App,
}

impl Cat {
    fn text(self) -> T {
        match self {
            Cat::File => T::CatFile,
            Cat::Edit => T::CatEdit,
            Cat::View => T::CatView,
            Cat::Reading => T::CatReading,
            Cat::Panels => T::CatPanels,
            Cat::Annotate => T::CatAnnotate,
            Cat::Forms => T::CatForms,
            Cat::Redact => T::CatRedact,
            Cat::Pages => T::CatPages,
            Cat::Document => T::CatDocument,
            Cat::Ocr => T::CatOcr,
            Cat::Prepress => T::CatPrepress,
            Cat::Sign => T::CatSign,
            Cat::App => T::CatApp,
        }
    }
}

/// What a command needs to be offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    Doc,
    /// A document open (or tabs) to close.
    Tab,
    /// Unsaved changes, not being saved.
    Dirty,
    /// A document, not being saved.
    Save,
    Undo,
    Redo,
    Selection,
    /// A document that can be edited (annotations, forms).
    Edit,
    /// … whose permissions allow comments.
    Annotate,
    /// … with a form.
    Form,
    AnnotSelected,
    RedactMarks,
    /// Editing, no redaction or sanitizing running.
    Rewrite,
    Signed,
    SigFields,
    Ocr,
    Attachments,
    Tagged,
    Layers,
    /// "Edit content" allowed by the document's permissions.
    Content,
}

/// What is there to act on, for [`Needs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Avail {
    pub doc: bool,
    /// A document is open or opening, or there are tabs.
    pub tab: bool,
    pub dirty: bool,
    pub saving: bool,
    pub undo: bool,
    pub redo: bool,
    pub selection: bool,
    pub edit: bool,
    pub annotate: bool,
    pub form: bool,
    pub annot_selected: bool,
    pub redact_marks: bool,
    pub rewriting: bool,
    pub signed: bool,
    pub sig_fields: bool,
    pub ocr: bool,
    pub attachments: bool,
    pub tagged: bool,
    pub layers: bool,
    pub content: bool,
}

impl Avail {
    /// What the interface's input says is there (as the menus see it).
    pub fn from_input(inp: &UiInput) -> Self {
        let doc = matches!(inp.status, crate::ui::DocStatus::Ready { .. });
        let e = inp.edit;
        let edit = doc && e.available;
        let annotate = edit && e.annotate_denied.is_none();
        let (attachments, tagged) = crate::docextras_ui::side_tabs(inp.extras);
        Avail {
            doc,
            tab: !matches!(inp.status, crate::ui::DocStatus::Empty) || inp.tabs.is_some(),
            dirty: doc && e.dirty,
            saving: e.saving,
            undo: doc && e.can_undo,
            redo: doc && e.can_redo,
            selection: doc && inp.has_selection,
            edit,
            annotate,
            form: edit && e.has_form,
            annot_selected: annotate && e.selected,
            // (Not counted yet: offered; "Apply redactions…" counts them
            // itself, and removing none changes nothing.)
            redact_marks: edit && e.redact_marks.is_none_or(|n| n > 0),
            rewriting: e.rewriting,
            signed: doc && inp.signatures.any(),
            sig_fields: doc && crate::sig_panel::wanted(inp.signatures),
            ocr: crate::ocr_ui::offered(),
            attachments: doc && attachments,
            tagged: doc && tagged,
            layers: doc && inp.layers.is_some(),
            content: doc && !crate::content_tool::menu_state().denied,
        }
    }

    pub fn allows(&self, n: Needs) -> bool {
        match n {
            Needs::Nothing => true,
            Needs::Doc => self.doc,
            Needs::Tab => self.tab,
            Needs::Dirty => self.dirty && !self.saving,
            Needs::Save => self.doc && !self.saving,
            Needs::Undo => self.undo,
            Needs::Redo => self.redo,
            Needs::Selection => self.selection,
            Needs::Edit => self.edit,
            Needs::Annotate => self.annotate,
            Needs::Form => self.form,
            Needs::AnnotSelected => self.annot_selected,
            Needs::RedactMarks => self.redact_marks && !self.rewriting,
            Needs::Rewrite => self.edit && !self.rewriting,
            Needs::Signed => self.signed,
            Needs::SigFields => self.sig_fields,
            Needs::Ocr => self.ocr,
            Needs::Attachments => self.attachments,
            Needs::Tagged => self.tagged,
            Needs::Layers => self.layers,
            Needs::Content => self.content,
        }
    }
}

/// A command's name: one of this table, or an annotation tool (named as
/// the Annotate menu names it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    Own(T),
    Tool(Tool),
}

impl Label {
    fn get(self) -> &'static str {
        match self {
            Label::Own(t) => t.get(),
            Label::Tool(t) => crate::annot_text::tool_name(t),
        }
    }

    /// The name in the interface language, and in the other one (empty for
    /// a tool: its other-language words are in the command's `words`).
    fn both(self) -> (&'static str, &'static str) {
        match self {
            Label::Own(t) => {
                let other = if crate::l10n::lang() == Lang::En { Lang::Hr } else { Lang::En };
                (t.get(), t.get_in(other))
            }
            Label::Tool(t) => (crate::annot_text::tool_name(t), ""),
        }
    }
}

pub struct Command {
    label: Label,
    pub cat: Cat,
    /// The shortcut shown on the right (empty: none).
    pub keys: &'static str,
    /// More words it is found by, in both languages (lower case).
    words: &'static str,
    pub needs: Needs,
    pub run: Run,
}

impl Command {
    pub fn label(&self) -> &'static str {
        self.label.get()
    }
}

const fn c(label: T, cat: Cat, keys: &'static str, needs: Needs, run: Run, words: &'static str) -> Command {
    Command { label: Label::Own(label), cat, keys, words, needs, run }
}

const fn act(a: UiAction) -> Run {
    Run::Act(a)
}

const fn edit(a: EditAction) -> Run {
    Run::Act(UiAction::Edit(a))
}

const fn form(f: FormCmd) -> Run {
    Run::Act(UiAction::Edit(EditAction::Form(f)))
}

const fn page(t: Page) -> Run {
    Run::Act(UiAction::PageTool(t))
}

const fn prepress(a: crate::prepress::Action) -> Run {
    Run::Act(UiAction::Prepress(a))
}

const fn tool(t: Tool, words: &'static str) -> Command {
    Command {
        label: Label::Tool(t),
        cat: Cat::Annotate,
        keys: "",
        words,
        needs: Needs::Annotate,
        run: Run::Act(UiAction::Edit(EditAction::Tool(t))),
    }
}

const fn op(o: Op) -> Run {
    Run::Do(o)
}

/// Every command, in the order an empty search lists them (one line each:
/// a table to read down).
#[rustfmt::skip]
pub static COMMANDS: &[Command] = &[
    // File.
    c(T::Open, Cat::File, "Ctrl+O", Needs::Nothing, act(UiAction::OpenDialog), "open file browse document otvori datoteku dokument"),
    c(T::Save, Cat::File, "Ctrl+S", Needs::Dirty, edit(EditAction::Save), "save store spremi pohrani"),
    c(T::SaveAs, Cat::File, "Ctrl+Shift+S", Needs::Save, edit(EditAction::SaveAs), "save as copy spremi kao kopija"),
    c(T::Print, Cat::File, crate::print::text::SHORTCUT, Needs::Doc, act(UiAction::Print), "print printer paper ispis ispisi pisac printaj tiskaj"),
    c(T::Reload, Cat::File, "F5", Needs::Doc, act(UiAction::Reload), "reload refresh revert osvjezi ucitaj"),
    c(T::CloseDoc, Cat::File, "Ctrl+W", Needs::Tab, act(UiAction::Tab(crate::tabbar::TabAction::CloseShown)), "close tab zatvori kartica"),
    c(T::ReopenClosed, Cat::File, crate::session::SHORTCUT_REOPEN, Needs::Nothing, act(UiAction::Workflow(crate::workflow::Action::ReopenClosed)), "reopen restore tab vrati karticu"),
    c(T::NewWindow, Cat::File, "", Needs::Doc, act(UiAction::Workflow(crate::workflow::Action::NewWindow)), "window detach tab prozor"),
    c(T::Merge, Cat::File, "", Needs::Nothing, page(Page::Merge), "merge combine join append spoji spajanje datoteke"),
    c(T::Compare, Cat::File, "", Needs::Nothing, op(Op::Compare), "compare diff difference two documents usporedi usporedba razlike"),
    c(T::NewImages, Cat::File, "", Needs::Nothing, page(Page::Create(Create::Images)), "new create images jpg png scan novi stvori slike"),
    c(T::NewBlank, Cat::File, "", Needs::Nothing, page(Page::Create(Create::Blank)), "new create empty blank novi stvori prazan"),
    c(T::NewText, Cat::File, "", Needs::Nothing, page(Page::Create(Create::Text)), "new create txt text novi stvori tekst"),
    c(T::NewClipboard, Cat::File, "", Needs::Nothing, page(Page::Create(Create::Clipboard)), "new paste clipboard novi zalijepi medjuspremnik"),
    c(T::ExportText, Cat::File, "", Needs::Doc, page(Page::Export(Export::Text)), "export save txt izvoz izvezi"),
    c(T::ExportMarkdown, Cat::File, "", Needs::Doc, page(Page::Export(Export::Markdown)), "export md izvoz izvezi"),
    c(T::ExportHtml, Cat::File, "", Needs::Doc, page(Page::Export(Export::Html)), "export web izvoz izvezi"),
    c(T::ExportDocx, Cat::File, "", Needs::Doc, page(Page::Export(Export::Docx)), "export word docx office convert izvoz izvezi pretvori"),
    c(T::ExportCsv, Cat::File, "", Needs::Doc, page(Page::Export(Export::Csv)), "export tables excel spreadsheet izvoz izvezi tablice"),
    c(T::ExportPages, Cat::File, "", Needs::Doc, page(Page::Export(Export::Pages)), "export png jpg jpeg tiff picture izvoz izvezi slike"),
    c(T::ExportSvg, Cat::File, "", Needs::Doc, page(Page::Export(Export::Svg)), "export svg vector izvoz izvezi vektor"),
    c(T::ExportImages, Cat::File, "", Needs::Doc, page(Page::Export(Export::Images)), "extract images pictures photos izdvoji slike fotografije"),
    c(T::ExportOutline, Cat::File, "", Needs::Doc, page(Page::Export(Export::Outline)), "export bookmarks outline toc izvoz izvezi sadrzaj oznake"),
    // Edit.
    c(T::Undo, Cat::Edit, "Ctrl+Z", Needs::Undo, edit(EditAction::Undo), "undo back ponisti vrati"),
    c(T::Redo, Cat::Edit, "Ctrl+Y", Needs::Redo, edit(EditAction::Redo), "redo again ponovi"),
    c(T::Find, Cat::Edit, "Ctrl+F", Needs::Doc, op(Op::Find), "find search look trazi pretraga pretrazi nadi"),
    c(T::Copy, Cat::Edit, "Ctrl+C", Needs::Selection, act(UiAction::Copy), "copy clipboard kopiraj"),
    c(T::SelectAll, Cat::Edit, "Ctrl+A", Needs::Doc, act(UiAction::SelectAll), "select all text odaberi oznaci sve"),
    c(T::GoToPage, Cat::Edit, "Ctrl+G", Needs::Doc, op(Op::GoToPage), "goto jump page number idi skoci stranica broj"),
    c(T::ContentEdit, Cat::Edit, "", Needs::Content, op(Op::ContentEdit), "edit content text images change modify correct uredi promijeni ispravi tekst slike"),
    // View.
    c(T::ZoomIn, Cat::View, "Ctrl+Plus", Needs::Doc, op(Op::ZoomIn), "zoom in bigger magnify zumiraj uvecaj povecaj"),
    c(T::ZoomOut, Cat::View, "Ctrl+Minus", Needs::Doc, op(Op::ZoomOut), "zoom out smaller zumiraj umanji"),
    c(T::FitPage, Cat::View, "Ctrl+0", Needs::Doc, op(Op::FitPage), "fit whole page zoom prilagodi zumiranje"),
    c(T::ActualSize, Cat::View, "Ctrl+1", Needs::Doc, op(Op::ActualSize), "actual 100 zoom real size zumiranje"),
    c(T::FitWidth, Cat::View, "Ctrl+2", Needs::Doc, op(Op::FitWidth), "fit width zoom zumiranje sirina"),
    c(T::FitVisible, Cat::View, "Ctrl+3", Needs::Doc, act(UiAction::FitVisible), "fit visible content margins zoom zumiranje margine"),
    c(T::RotateCw, Cat::View, "Ctrl+R", Needs::Doc, act(UiAction::Rotate(true)), "rotate turn right clockwise zakreni okreni desno"),
    c(T::RotateCcw, Cat::View, "Ctrl+Shift+R", Needs::Doc, act(UiAction::Rotate(false)), "rotate turn left anticlockwise zakreni okreni lijevo"),
    c(T::OnePage, Cat::View, "Ctrl+4", Needs::Doc, act(UiAction::SetPageMode(PageMode::Single)), "layout single raspored jedna"),
    c(T::TwoPages, Cat::View, "Ctrl+5", Needs::Doc, act(UiAction::SetPageMode(PageMode::Two)), "layout spread dual side by side raspored dvije"),
    c(T::TwoCover, Cat::View, "Ctrl+6", Needs::Doc, act(UiAction::SetPageMode(PageMode::TwoCover)), "layout book cover spread raspored knjiga naslovnica"),
    c(T::Paged, Cat::View, "Ctrl+7", Needs::Doc, op(Op::TogglePaged), "paged single continuous scroll neprekinuto listanje"),
    c(T::HandTool, Cat::View, "H", Needs::Doc, act(UiAction::SetHand(true)), "hand pan move drag ruka pomicanje"),
    c(T::SelectTool, Cat::View, "V", Needs::Doc, act(UiAction::SetHand(false)), "select text cursor pointer odabir pokazivac"),
    c(T::Marquee, Cat::View, crate::present::SHORTCUT_MARQUEE, Needs::Doc, act(UiAction::Workflow(crate::workflow::Action::Marquee)), "marquee zoom rectangle area okvir zumiranje"),
    c(T::Loupe, Cat::View, crate::present::SHORTCUT_LOUPE, Needs::Doc, act(UiAction::Workflow(crate::workflow::Action::Loupe)), "loupe magnifier magnify lupa povecalo"),
    c(T::Snapshot, Cat::View, crate::present::SHORTCUT_SNAPSHOT, Needs::Doc, act(UiAction::Workflow(crate::workflow::Action::Snapshot)), "snapshot screenshot copy image area snimka slika kopiraj"),
    c(T::Present, Cat::View, crate::present::SHORTCUT_PRESENT, Needs::Doc, act(UiAction::Workflow(crate::workflow::Action::Present)), "present presentation slideshow slides prezentacija"),
    c(T::FullScreen, Cat::View, "F11", Needs::Nothing, act(UiAction::ToggleFullscreen), "fullscreen full screen kiosk zaslon"),
    c(T::Toolbar, Cat::View, "F8", Needs::Doc, op(Op::Toolbar), "toolbar hide show alatna traka sakrij prikazi"),
    c(T::Reflow, Cat::View, "Ctrl+Shift+L", Needs::Doc, op(Op::Reflow), "reflow read mobile text wrap prilagodeni citanje tekst"),
    c(T::ReadAloud, Cat::View, "Ctrl+Shift+B", Needs::Doc, act(UiAction::ReadAloud(true)), "read aloud speak speech voice tts citaj naglas glas govor"),
    c(T::StopReading, Cat::View, "Ctrl+Shift+E", Needs::Doc, act(UiAction::ReadAloud(false)), "stop reading speech voice zaustavi citanje glas"),
    c(T::Hud, Cat::View, "F12", Needs::Nothing, act(UiAction::ToggleHud), "performance fps hud debug performanse"),
    // Reading mode.
    c(T::Day, Cat::Reading, "", Needs::Doc, op(Op::Reading(Paper::Day)), "day light normal white dan dnevni svijetli bijeli"),
    c(T::Night, Cat::Reading, "", Needs::Doc, op(Op::Reading(Paper::Night)), "night dark black invert noc nocni tamni crni"),
    c(T::Sepia, Cat::Reading, "", Needs::Doc, op(Op::Reading(Paper::Sepia)), "sepia warm paper sepija topli"),
    c(T::Custom, Cat::Reading, "", Needs::Doc, op(Op::Reading(Paper::Custom)), "custom colours colors own boje vlastite"),
    // Side panel.
    c(T::Thumbnails, Cat::Panels, "F4", Needs::Doc, op(Op::Panel(SideTab::Pages)), "thumbnails pages sidebar slicice stranice"),
    c(T::Outline, Cat::Panels, "", Needs::Doc, op(Op::Panel(SideTab::Outline)), "outline bookmarks toc contents chapters sadrzaj oznake poglavlja"),
    c(T::Comments, Cat::Panels, "", Needs::Doc, op(Op::Panel(SideTab::Comments)), "comments annotations notes review komentari biljeske"),
    c(T::Attachments, Cat::Panels, "", Needs::Attachments, op(Op::Panel(SideTab::Attachments)), "attachments embedded files privici prilozi datoteke"),
    c(T::Layers, Cat::Panels, "", Needs::Layers, op(Op::Panel(SideTab::Layers)), "layers optional content ocg slojevi"),
    c(T::Tags, Cat::Panels, "", Needs::Tagged, op(Op::Panel(SideTab::Tags)), "tags structure accessibility oznake struktura pristupacnost"),
    c(T::SigPanel, Cat::Panels, "", Needs::SigFields, op(Op::Panel(SideTab::Signatures)), "signatures signed panel potpisi potpisan ploca"),
    // Annotate.
    c(T::AnnotToolbar, Cat::Annotate, "", Needs::Annotate, edit(EditAction::ToggleStrip), "annotate comment toolbar komentiraj komentar traka"),
    tool(Tool::Highlight, "highlight marker isticanje istakni oznaci"),
    tool(Tool::Underline, "underline podcrtavanje podcrtaj"),
    tool(Tool::StrikeOut, "strike out strikethrough cross precrtavanje precrtaj"),
    tool(Tool::Squiggly, "squiggly wavy underline valovito podcrtavanje"),
    tool(Tool::Caret, "insert text caret umetanje teksta umetni"),
    tool(Tool::Replace, "replace text zamjena teksta zamijeni"),
    tool(Tool::Note, "sticky note comment biljeska komentar"),
    tool(Tool::TextBox, "text box free text tekstni okvir"),
    tool(Tool::Typewriter, "typewriter type text pisaci stroj tipkaj"),
    tool(Tool::Callout, "callout arrow box oblacic pokazivac"),
    tool(Tool::Ink, "draw ink pen freehand crtanje crtaj olovka"),
    tool(Tool::Line, "line crta linija"),
    tool(Tool::Arrow, "arrow strelica"),
    tool(Tool::Rect, "rectangle square box pravokutnik kvadrat"),
    tool(Tool::Ellipse, "ellipse circle oval elipsa krug"),
    tool(Tool::Polygon, "polygon shape mnogokut poligon"),
    tool(Tool::Polyline, "polyline izlomljena crta"),
    tool(Tool::Cloud, "cloud revision oblak"),
    tool(Tool::Stamp, "stamp approved pecat odobreno"),
    tool(Tool::Signature, "fill sign signature handwritten ispuni potpisi potpis rukom"),
    tool(Tool::Link, "link hyperlink url poveznica veza"),
    tool(Tool::Distance, "measure distance length mjerenje udaljenost duljina"),
    tool(Tool::Perimeter, "measure perimeter mjerenje opseg"),
    tool(Tool::Area, "measure area mjerenje povrsina"),
    c(T::DeleteAnnot, Cat::Annotate, "Delete", Needs::AnnotSelected, edit(EditAction::DeleteSelected), "delete remove comments annotations izbrisi obrisi komentare"),
    // Form.
    c(T::FormHighlight, Cat::Forms, "", Needs::Form, form(FormCmd::ToggleHighlight), "form fields highlight obrazac polja istakni"),
    c(T::FormRequired, Cat::Forms, "", Needs::Form, form(FormCmd::ToggleRequired), "form required mandatory fields obrazac obavezna polja"),
    c(T::FormExportFdf, Cat::Forms, "", Needs::Form, form(FormCmd::Export(DataFormat::Fdf)), "form data export fdf obrazac podaci izvezi"),
    c(T::FormExportXfdf, Cat::Forms, "", Needs::Form, form(FormCmd::Export(DataFormat::Xfdf)), "form data export xfdf xml obrazac podaci izvezi"),
    c(T::FormExportCsv, Cat::Forms, "", Needs::Form, form(FormCmd::Export(DataFormat::Csv)), "form data export csv excel obrazac podaci izvezi"),
    c(T::FormImport, Cat::Forms, "", Needs::Form, form(FormCmd::Import), "form data import fill obrazac podaci uvezi"),
    c(T::FormCalculate, Cat::Forms, "", Needs::Form, form(FormCmd::ToggleCalculations), "form calculate calculations obrazac izracun racunaj"),
    c(T::CommentsFdf, Cat::Forms, "", Needs::Edit, form(FormCmd::ExportComments(DataFormat::Fdf)), "comments annotations export fdf komentari izvezi"),
    c(T::CommentsXfdf, Cat::Forms, "", Needs::Edit, form(FormCmd::ExportComments(DataFormat::Xfdf)), "comments annotations export xfdf komentari izvezi"),
    c(T::CommentsImport, Cat::Forms, "", Needs::Annotate, form(FormCmd::ImportComments), "comments annotations import komentari uvezi"),
    c(T::Flatten, Cat::Forms, "", Needs::Edit, form(FormCmd::OpenFlatten), "flatten burn in fields comments spljosti"),
    c(T::FormReset, Cat::Forms, "", Needs::Form, form(FormCmd::OpenReset), "form reset clear empty obrazac ponisti ocisti"),
    c(T::FormDesign, Cat::Forms, "", Needs::Edit, form(FormCmd::ToggleDesign), "form designer create fields obrazac dizajner polja"),
    // Redact.
    c(T::RedactMark, Cat::Redact, "", Needs::Annotate, edit(EditAction::Tool(Tool::Redact)), "redact redaction black out censor zacrni zacrnjenje redigiraj cenzuriraj"),
    c(T::RedactSearch, Cat::Redact, "", Needs::Annotate, edit(EditAction::RedactSearch), "redact redaction search results zacrni zacrnjenje redigiraj"),
    c(T::RedactApply, Cat::Redact, "", Needs::RedactMarks, edit(EditAction::Redact(crate::redact_ui::RedactCmd::Open)), "redact redaction apply burn zacrni zacrnjenje redigiraj primijeni"),
    c(T::RedactRemove, Cat::Redact, "", Needs::RedactMarks, edit(EditAction::Redact(crate::redact_ui::RedactCmd::RemoveMarks)), "redact redaction marks remove clear zacrnjenje redigiranje ukloni"),
    c(T::Sanitize, Cat::Redact, "", Needs::Rewrite, edit(EditAction::Sanitize(crate::sanitize_ui::SanitizeCmd::Open)), "sanitize hidden metadata privacy clean ocisti skriveno metapodaci privatnost"),
    // Pages.
    c(T::Organize, Cat::Pages, "", Needs::Doc, page(Page::Organize), "organize reorder move sort arrange pages organiziraj preslozi premjesti stranice"),
    c(T::Extract, Cat::Pages, "", Needs::Doc, page(Page::Extract), "extract pages save izdvoji izvuci stranice"),
    c(T::Split, Cat::Pages, "", Needs::Doc, page(Page::Split), "split divide separate podijeli razdvoji"),
    c(T::DeletePages, Cat::Pages, "", Needs::Doc, page(Page::Delete), "delete remove pages izbrisi obrisi ukloni stranice"),
    c(T::Insert, Cat::Pages, "", Needs::Doc, page(Page::Insert), "insert add pages file umetni dodaj stranice"),
    c(T::RotatePages, Cat::Pages, "", Needs::Doc, page(Page::Rotate), "rotate turn pages zakreni okreni stranice"),
    c(T::Crop, Cat::Pages, "", Needs::Doc, page(Page::Crop), "crop trim margins obrezi izrezi margine"),
    c(T::Resize, Cat::Pages, "", Needs::Doc, page(Page::Boxes(crate::page_boxes::Kind::Resize)), "resize scale paper size a4 letter promijeni velicinu papir"),
    c(T::Spreads, Cat::Pages, "", Needs::Doc, page(Page::Boxes(crate::page_boxes::Kind::Spreads)), "split spreads scan book podijeli dvostrane"),
    c(T::NUp, Cat::Pages, "", Needs::Doc, page(Page::Boxes(crate::page_boxes::Kind::NUp)), "nup n-up pages per sheet imposition vise stranica list"),
    c(T::Blank, Cat::Pages, "", Needs::Doc, page(Page::Boxes(crate::page_boxes::Kind::Blank)), "insert blank empty pages umetni prazne stranice"),
    c(T::Stamp, Cat::Pages, "", Needs::Doc, page(Page::Stamp), "watermark header footer page numbers bates background stamp vodeni zig zaglavlje podnozje brojevi stranica pozadina"),
    c(T::Bookmarks, Cat::Pages, "", Needs::Doc, page(Page::Bookmarks), "bookmarks outline edit toc knjizne oznake sadrzaj uredi"),
    // Document.
    c(T::Properties, Cat::Document, "Ctrl+D", Needs::Doc, op(Op::Properties), "properties info metadata details svojstva podaci informacije"),
    c(T::Protect, Cat::Document, "", Needs::Doc, page(Page::Protect(crate::protect_dialog::Mode::Protect)), "protect password encrypt lock security zastiti lozinka sifriraj zakljucaj"),
    c(T::Unprotect, Cat::Document, "", Needs::Doc, page(Page::Protect(crate::protect_dialog::Mode::Remove)), "unprotect remove password decrypt unlock ukloni zastitu lozinku otkljucaj"),
    c(T::Reduce, Cat::Document, "", Needs::Doc, page(Page::Optimize(crate::optimize_dialog::Kind::Reduce)), "reduce compress optimize shrink smaller file size smanji kompresija optimiziraj velicina"),
    c(T::WebView, Cat::Document, "", Needs::Doc, page(Page::Optimize(crate::optimize_dialog::Kind::WebView)), "fast web view linearize optimize brzi web"),
    c(T::PdfaCheck, Cat::Document, "", Needs::Doc, page(Page::Standards(crate::pdfa_dialog::Mode::Check)), "pdfa pdf/a pdfx validate check standard archive provjeri norma arhiva"),
    c(T::PdfaConvert, Cat::Document, "", Needs::Doc, page(Page::Standards(crate::pdfa_dialog::Mode::Convert)), "pdfa pdf/a convert archive pretvori arhiva"),
    c(T::Destinations, Cat::Document, "", Needs::Doc, act(UiAction::Extras(crate::docextras::Action::OpenDestinations)), "named destinations anchors odrediste sidra"),
    c(T::ReadingOrder, Cat::Document, "", Needs::Doc, act(UiAction::Extras(crate::docextras::Action::CopyReadingOrder)), "reading order copy text tags redoslijed citanja kopiraj"),
    // OCR.
    c(T::OcrPage, Cat::Ocr, "", Needs::Ocr, act(UiAction::Ocr(crate::ocr_ui::Action::Recognize(crate::ocr_job::Scope::Page))), "ocr recognize text scan scanned prepoznaj tekst skenirano"),
    c(T::OcrVisible, Cat::Ocr, "", Needs::Ocr, act(UiAction::Ocr(crate::ocr_ui::Action::Recognize(crate::ocr_job::Scope::Visible))), "ocr recognize text scan prepoznaj tekst skenirano"),
    c(T::OcrAll, Cat::Ocr, "", Needs::Ocr, act(UiAction::Ocr(crate::ocr_ui::Action::Recognize(crate::ocr_job::Scope::All))), "ocr recognize text scan whole document prepoznaj tekst skenirano cijeli dokument"),
    c(T::OcrRange, Cat::Ocr, "", Needs::Ocr, act(UiAction::Ocr(crate::ocr_ui::Action::AskRange)), "ocr recognize text scan range prepoznaj tekst raspon"),
    // Print production.
    c(T::Boxes, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::ToggleBoxes), "prepress print production boxes trim bleed crop media tisak okviri"),
    c(T::Measure, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::ToggleMeasure), "prepress measure ruler distance angle mjerenje mjeri"),
    c(T::Preview, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::TogglePreview), "prepress output preview separations cmyk ink soft proof tisak separacije boje"),
    c(T::Inspect, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::ToggleInspect), "prepress inspect inspector objects fonts colours pregled objekti inspektor"),
    c(T::Rulers, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::ToggleRulers), "prepress rulers guides grid ravnala vodilice"),
    c(T::Preflight, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::TogglePreflight), "prepress preflight fixups check pdfx provjera ispravci tisak"),
    c(T::PrepressInfo, Cat::Prepress, "", Needs::Doc, prepress(crate::prepress::Action::OpenInfo), "prepress print info output intent tisak podaci"),
    // Signatures.
    c(T::Sign, Cat::Sign, "", Needs::Doc, op(Op::Sign), "sign signature digital certificate esign potpis potpisi digitalni certifikat"),
    c(T::Timestamp, Cat::Sign, "", Needs::Signed, op(Op::Timestamp), "timestamp tsa time stamp vremenski zig"),
    c(T::Ltv, Cat::Sign, "", Needs::Signed, op(Op::Ltv), "ltv long term validation dugorocna provjera"),
    c(T::SigDetails, Cat::Sign, "", Needs::Signed, op(Op::SignatureDetails), "signature details validity valid certificate potpis pojedinosti valjanost"),
    c(T::Trust, Cat::Sign, "", Needs::Nothing, op(Op::Trust), "trust certificates validation root pouzdanost certifikati provjera"),
    // The program.
    c(T::Settings, Cat::App, "Ctrl+,", Needs::Nothing, op(Op::Settings), "settings preferences options language theme postavke opcije jezik tema"),
    c(T::Shortcuts, Cat::App, "F1", Needs::Nothing, op(Op::Shortcuts), "keyboard shortcuts keys hotkeys help precaci tipke pomoc"),
    c(T::Updates, Cat::App, "", Needs::Nothing, op(Op::Updates), "update updates new version azuriranje azuriraj nova verzija"),
    c(T::About, Cat::App, "", Needs::Nothing, op(Op::About), "about version licence o programu verzija"),
    c(T::DefaultApp, Cat::App, "", Needs::Nothing, op(Op::DefaultApp), "default app program associate zadani program"),
];

// ------------------------------------------------------------ searching

/// `s` in lower case, Croatian (and other common Latin) diacritics taken
/// off, everything but letters and digits made a space, spaces single.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = true;
    for ch in s.chars().flat_map(char::to_lowercase) {
        let m = match ch {
            'č' | 'ć' | 'ç' => 'c',
            'š' | 'ś' => 's',
            'ž' | 'ź' | 'ż' => 'z',
            'đ' => 'd',
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'ě' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ő' => 'o',
            'ú' | 'ù' | 'û' | 'ü' | 'ű' => 'u',
            'ñ' | 'ń' => 'n',
            'ý' => 'y',
            'ł' => 'l',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        };
        if m == ' ' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(m);
            space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// How well `field` (folded) matches the folded query `q` (its words
/// `tokens`): the whole of it (1000), its start (900), the query's words
/// together from the start of one of its words (800), a start of one of its
/// words for every query word (700, more for whole words), somewhere in it
/// (400); 0: not at all. Single letters match only at the start of a word.
fn field_score(field: &str, q: &str, tokens: &[&str]) -> u32 {
    if field.is_empty() || tokens.is_empty() {
        return 0;
    }
    if field == q {
        return 1000;
    }
    if field.starts_with(q) {
        return 900;
    }
    // Several words, as they stand in it ("pdf a" in "check a pdf standard pdf a").
    if tokens.len() > 1 && field.contains(&format!(" {q}")) {
        return 800;
    }
    let words: Vec<&str> = field.split(' ').collect();
    if tokens.iter().all(|t| words.iter().any(|w| w.starts_with(t))) {
        let whole = tokens.iter().filter(|t| words.contains(t)).count() as u32;
        let first = u32::from(words[0].starts_with(tokens[0]));
        return 700 + 10 * whole.min(5) + 20 * first;
    }
    if tokens.iter().all(|t| t.chars().count() > 1 && field.contains(t)) {
        return 400;
    }
    0
}

/// How well command `c` matches the folded query: its best field, less
/// a little for a name in the other language and more for a word it is
/// only known by or its area. (A list of words or an area matches only
/// word by word: where in it a word stands means nothing, so it never
/// outranks a name that starts with the query.) 0: no match.
fn score(c: &Command, q: &str, tokens: &[&str]) -> u32 {
    let (name, other) = c.label.both();
    let cat = c.cat.text();
    let cat_other = if crate::l10n::lang() == Lang::En { cat.get_in(Lang::Hr) } else { cat.get_in(Lang::En) };
    // (field, less, at most)
    let fields =
        [(fold(name), 0, 1000), (fold(other), 15, 1000), (fold(c.words), 40, 730), (fold(cat.get()), 60, 730), (fold(cat_other), 70, 730)];
    let best = fields.iter().map(|(f, less, most)| field_score(f, q, tokens).min(*most).saturating_sub(*less)).max().unwrap_or(0);
    if best > 0 {
        return best;
    }
    // The query's words spread over the fields ("export word").
    let all: String = fields.iter().map(|(f, _, _)| f.as_str()).collect::<Vec<_>>().join(" ");
    match field_score(&all, q, tokens) {
        0 => 0,
        s if s >= 700 => 300,
        _ => 150,
    }
}

/// The commands for `query` that `avail` allows, best first (as indices
/// into [`COMMANDS`]); for an empty query every available one, those run
/// lately (`recent`, newest first) at the top.
pub fn rank(query: &str, avail: &Avail, recent: &[usize]) -> Vec<usize> {
    let q = fold(query);
    let offered = |i: &usize| avail.allows(COMMANDS[*i].needs);
    if q.is_empty() {
        let mut out: Vec<usize> = recent.iter().copied().filter(|&i| i < COMMANDS.len()).filter(offered).collect();
        out.extend((0..COMMANDS.len()).filter(offered).filter(|i| !recent.contains(i)));
        return out;
    }
    let tokens: Vec<&str> = q.split(' ').collect();
    let mut scored: Vec<(u32, usize)> =
        (0..COMMANDS.len()).filter(offered).map(|i| (score(&COMMANDS[i], &q, &tokens), i)).filter(|(s, _)| *s > 0).collect();
    // Best first; equals in the list's order (a stable sort).
    scored.sort_by_key(|s| std::cmp::Reverse(s.0));
    scored.into_iter().map(|(_, i)| i).collect()
}

// --------------------------------------------------------------- palette

/// A move of the selection in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
}

/// Rows a page key moves.
const PAGE_ROWS: usize = 8;
const ROW_H: f32 = 34.0;
/// Commands run lately that an empty search lists first.
const RECENT: usize = 5;

#[derive(Debug, Default)]
pub struct Palette {
    open: bool,
    query: String,
    /// Row of the list that Enter runs.
    selected: usize,
    /// Runs left in which the field asks for the keyboard focus (more than
    /// one: on the run in which the palette first appears egui only measures
    /// it, see `ui.rs`'s search bar).
    focus: u8,
    /// The selection moved by a key: scroll it into view.
    reveal: bool,
    /// Commands run lately (indices into [`COMMANDS`]), newest first.
    recent: Vec<usize>,
}

impl Palette {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Ctrl+K: open (empty, the field focused) or close.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open = true;
            self.query.clear();
            self.selected = 0;
            self.focus = 4;
            self.reveal = true;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
        self.focus = 0;
        self.reveal = false;
    }

    /// Move the selection in a list of `n` rows (Up from the first goes to
    /// the last and Down from the last to the first; the page keys stop at
    /// the ends).
    pub fn step(&mut self, s: Step, n: usize) {
        if n == 0 {
            self.selected = 0;
            return;
        }
        let k = self.selected.min(n - 1);
        self.selected = match s {
            Step::Up => (k + n - 1) % n,
            Step::Down => (k + 1) % n,
            Step::PageUp => k.saturating_sub(PAGE_ROWS),
            Step::PageDown => (k + PAGE_ROWS).min(n - 1),
        };
        self.reveal = true;
    }

    /// Run row `k` of `list`: the palette closes and the command is
    /// returned, if `avail` allows it (never one that is not there).
    fn run(&mut self, list: &[usize], k: usize, avail: &Avail) -> Option<Run> {
        let &i = list.get(k)?;
        let c = COMMANDS.get(i)?;
        if !avail.allows(c.needs) {
            return None;
        }
        self.recent.retain(|&r| r != i);
        self.recent.insert(0, i);
        self.recent.truncate(RECENT);
        self.close();
        Some(c.run.clone())
    }

    /// Show the palette (when open). Returns the command chosen (the
    /// palette is closed then).
    pub fn show(&mut self, ctx: &egui::Context, avail: &Avail) -> Option<Run> {
        if !self.open {
            return None;
        }
        // The keys of the list, before the field sees them. (Ctrl+K is the
        // app's: it closes the palette before egui runs, and egui must not
        // take it as a key of the field.)
        let (up, down, page_up, page_down, enter, escape) = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::K);
            let up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
            let up = i.consume_key(Modifiers::SHIFT, Key::Tab) || up;
            let down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
            let down = i.consume_key(Modifiers::NONE, Key::Tab) || down;
            let page_up = i.consume_key(Modifiers::NONE, Key::PageUp);
            let page_down = i.consume_key(Modifiers::NONE, Key::PageDown);
            let enter = i.consume_key(Modifiers::NONE, Key::Enter);
            let escape = i.consume_key(Modifiers::NONE, Key::Escape);
            (up, down, page_up, page_down, enter, escape)
        });
        if escape {
            self.close();
            return None;
        }
        let screen = ctx.content_rect();
        let width = (screen.width() - 32.0).clamp(260.0, 610.0);
        let top = (screen.height() * 0.12).clamp(16.0, 130.0);
        let list_h = (screen.height() - top - 160.0).clamp(ROW_H * 3.0, ROW_H * 10.5);
        let id = Id::unique("pdfrust-command-palette");
        let field_id = Id::unique("pdfrust-command-palette-field");
        let frame = Frame::new()
            .fill(*POPUP_BG)
            .stroke(Stroke::new(1.0, POPUP_EDGE))
            .corner_radius(CornerRadius::same(crate::theme::RADIUS_MODAL))
            .inner_margin(Margin::same(10))
            .shadow(ctx.global_style().visuals.window_shadow);
        let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, Vec2::new(0.0, top));
        let mut clicked = None;
        let mut list = Vec::new();
        let r = egui::Modal::new(id).area(area).frame(frame).backdrop_color(Color32::from_black_alpha(96)).show(ctx, |ui| {
            let fade = crate::motion::fade_in(ui, id.with("fade"));
            if fade < 1.0 {
                ui.multiply_opacity(fade);
            }
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            crate::a11y::dialog_title(ui, T::Title.get());
            if self.focus > 0 {
                ui.ctx().memory_mut(|m| m.request_focus(field_id));
            }
            // Modern borderless search input row with vector search icon.
            let field = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (ic_rect, _) = ui.allocate_exact_size(Vec2::new(24.0, 32.0), Sense::hover());
                    crate::icons::paint(
                        ui.painter(),
                        Rect::from_center_size(ic_rect.center(), Vec2::splat(16.0)),
                        crate::icons::Icon::Search,
                        *crate::theme::ACCENT,
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.query)
                            .id(field_id)
                            .frame(Frame::NONE)
                            .hint_text(T::Hint.get())
                            .font(FontId::proportional(15.0))
                            .margin(Margin::symmetric(2, 6))
                            .desired_width((width - 40.0).max(160.0)),
                    )
                })
                .inner;
            crate::a11y::label(&field, egui::accesskit::Role::SearchInput, T::Title.get());
            let sep = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover()).0;
            ui.painter().rect_filled(sep, CornerRadius::ZERO, *crate::theme::CHROME_EDGE);
            if self.focus > 0 {
                if field.has_focus() {
                    self.focus = 0;
                } else {
                    self.focus -= 1;
                    ui.ctx().request_repaint();
                }
            }
            if field.changed() {
                self.selected = 0;
                self.reveal = true;
            }
            list = rank(&self.query, avail, &self.recent);
            for (s, on) in [(Step::Up, up), (Step::Down, down), (Step::PageUp, page_up), (Step::PageDown, page_down)] {
                if on {
                    self.step(s, list.len());
                }
            }
            self.selected = self.selected.min(list.len().saturating_sub(1));
            if list.is_empty() {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(T::NoMatch.get()).color(*TEXT_DIM)).selectable(false));
                });
                ui.add_space(16.0);
            } else {
                let moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO);
                let scroll = egui::ScrollArea::vertical().id_salt("pdfrust-command-palette-list").max_height(list_h).auto_shrink([false, true]);
                scroll.show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (k, &i) in list.iter().enumerate() {
                        let resp = row(ui, &COMMANDS[i], k == self.selected);
                        if resp.hovered() && moved {
                            self.selected = k;
                        }
                        if resp.clicked() {
                            clicked = Some(k);
                        }
                        if k == self.selected && std::mem::take(&mut self.reveal) {
                            resp.scroll_to_me(None);
                        }
                    }
                });
            }
            let sep2 = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover()).0;
            ui.painter().rect_filled(sep2, CornerRadius::ZERO, *crate::theme::CHROME_EDGE);
            // The hint of the keys (and without a document, that there is more),
            // and the number of commands, which a screen reader is told.
            ui.horizontal(|ui| {
                let hint = if avail.doc { T::Keys.get() } else { T::NeedsDoc.get() };
                ui.add(egui::Label::new(egui::RichText::new(hint).size(11.5).color(*TEXT_DIM)).selectable(false));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let count = N::Commands.count(list.len() as u64, &[]);
                    let r = ui.add(egui::Label::new(egui::RichText::new(&count).size(11.5).color(*TEXT_DIM)).selectable(false));
                    if crate::a11y::on(&r) {
                        let shown = list.get(self.selected).map(|&i| format!("{}, {count}", COMMANDS[i].label())).unwrap_or(count);
                        crate::a11y::live(&r, &shown);
                    }
                });
            });
        });
        if let Some(k) = clicked {
            return self.run(&list, k, avail);
        }
        if enter {
            return self.run(&list, self.selected, avail);
        }
        if r.backdrop_response.clicked() || r.should_close() {
            self.close();
        }
        None
    }
}

/// One command of the list: its name, its area as a crisp aligned pill, and
/// its keyboard shortcut in a clean keycap on the right.
fn row(ui: &mut egui::Ui, c: &Command, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let label = c.label();
    let cat = c.cat.text().get();
    let hover = crate::motion::hover_t(ui, resp.id.with("p-h"), resp.hovered());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if selected {
            *ACCENT_SOFT
        } else if hover > 0.01 {
            HOVER.gamma_multiply(hover)
        } else {
            Color32::TRANSPARENT
        };
        if bg.a() > 0 {
            p.rect_filled(rect, CornerRadius::same(crate::theme::RADIUS), bg);
        }
        if selected {
            let bar = Rect::from_center_size(egui::pos2(rect.left() + 3.5, rect.center().y), Vec2::new(2.5, 16.0));
            p.rect_filled(bar, CornerRadius::same(1), *crate::theme::ACCENT);
        }
        let mid = rect.center().y;
        // Aligned right columns: fixed 108px shortcut zone on the right, then
        // category pill directly left of it, so category pills never zigzag!
        let kbd_col_left = rect.right() - 106.0;
        if !c.keys.is_empty() {
            crate::motion::paint_kbd(p, rect.right() - 8.0, mid, c.keys);
        }
        let g = p.layout_no_wrap(cat.to_owned(), FontId::proportional(11.0), *TEXT_DIM);
        let tag_w = g.size().x + 14.0;
        let tag_right = if c.keys.is_empty() { kbd_col_left - 4.0 } else { (kbd_col_left - 4.0).min(rect.right() - 10.0) };
        let tag = Rect::from_min_size(egui::pos2(tag_right - tag_w, mid - 9.5), Vec2::new(tag_w, 19.0));
        let tag_fill = if selected { crate::motion::mix(*CHROME_BG, *ACCENT_SOFT, 0.3) } else { *CHROME_BG };
        p.rect(tag, CornerRadius::same(9), tag_fill, Stroke::new(1.0, FIELD_EDGE), StrokeKind::Inside);
        p.galley(egui::pos2(tag.left() + 7.0, mid - g.size().y * 0.5), g, *TEXT_DIM);

        let room = (tag.left() - rect.left() - 24.0).max(20.0);
        let color = if selected { *TEXT_STRONG } else { crate::motion::mix(*TEXT, *TEXT_STRONG, hover) };
        let font = if selected { crate::theme::semibold(13.5) } else { FontId::proportional(13.5) };
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        let g = p.layout_job(job);
        p.galley(egui::pos2(rect.left() + 12.0, mid - g.size().y * 0.5), g, color);
    }
    if crate::a11y::on(&resp) {
        let name = if c.keys.is_empty() { format!("{label}, {cat}") } else { format!("{label}, {cat}, {}", c.keys) };
        crate::a11y::row(&resp, &name, selected);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything there (a document with a form, a selection, signatures …).
    fn all() -> Avail {
        Avail {
            doc: true,
            tab: true,
            dirty: true,
            saving: false,
            undo: true,
            redo: true,
            selection: true,
            edit: true,
            annotate: true,
            form: true,
            annot_selected: true,
            redact_marks: true,
            rewriting: false,
            signed: true,
            sig_fields: true,
            ocr: true,
            attachments: true,
            tagged: true,
            layers: true,
            content: true,
        }
    }

    fn first(q: &str) -> &'static Command {
        let r = rank(q, &all(), &[]);
        assert!(!r.is_empty(), "nothing for {q:?}");
        &COMMANDS[r[0]]
    }

    fn top(q: &str, n: usize) -> Vec<&'static str> {
        rank(q, &all(), &[]).into_iter().take(n).map(|i| COMMANDS[i].label()).collect()
    }

    fn index_of(run: &Run) -> usize {
        COMMANDS.iter().position(|c| &c.run == run).expect("a command")
    }

    #[test]
    fn texts_have_both_languages() {
        check_texts();
        crate::l10n::tests::check_table::<T>();
        for n in [0, 1, 2, 5, 21, 22] {
            assert!(!N::Commands.count(n, &[]).is_empty());
        }
    }

    #[test]
    fn diacritics_and_case_fold_away() {
        assert_eq!(fold("Čćšžđ ČĆŠŽĐ"), "ccszd ccszd");
        assert_eq!(fold("  Sadržaj (knjižne oznake)…  "), "sadrzaj knjizne oznake");
        assert_eq!(fold("Spremi kao / spremi kopiju…"), "spremi kao spremi kopiju");
        assert_eq!(fold("PDF/A"), "pdf a");
        assert_eq!(fold(""), "");
    }

    #[test]
    fn croatian_and_english_words_find_their_command() {
        for (q, run) in [
            ("potpis", Run::Do(Op::Sign)),
            ("ispis", Run::Act(UiAction::Print)),
            ("print", Run::Act(UiAction::Print)),
            ("noc", Run::Do(Op::Reading(Paper::Night))),
            ("noć", Run::Do(Op::Reading(Paper::Night))),
            ("sadrzaj", Run::Do(Op::Panel(SideTab::Outline))),
            ("SADRŽAJ", Run::Do(Op::Panel(SideTab::Outline))),
            ("zastiti", Run::Act(UiAction::PageTool(Page::Protect(crate::protect_dialog::Mode::Protect)))),
            ("reflow", Run::Do(Op::Reflow)),
            ("compare", Run::Do(Op::Compare)),
            ("usporedi", Run::Do(Op::Compare)),
            ("postavke", Run::Do(Op::Settings)),
            ("export word", Run::Act(UiAction::PageTool(Page::Export(Export::Docx)))),
            ("izvezi docx", Run::Act(UiAction::PageTool(Page::Export(Export::Docx)))),
            ("pdf/a", Run::Act(UiAction::PageTool(Page::Standards(crate::pdfa_dialog::Mode::Check)))),
        ] {
            assert_eq!(first(q).run, run, "{q:?}: {:?}", top(q, 3));
        }
        assert_eq!(first("ocr").cat, Cat::Ocr);
        assert_eq!(first("prepress").cat, Cat::Prepress);
        assert_eq!(first("redact").cat, Cat::Redact);
        assert_eq!(first("compress").run, Run::Act(UiAction::PageTool(Page::Optimize(crate::optimize_dialog::Kind::Reduce))));
        // "smanji": file size and the zoom both, at the top.
        let reduce = index_of(&Run::Act(UiAction::PageTool(Page::Optimize(crate::optimize_dialog::Kind::Reduce))));
        let zoom_out = index_of(&Run::Do(Op::ZoomOut));
        let r = rank("smanji", &all(), &[]);
        assert!(r[..2].contains(&reduce) && r[..2].contains(&zoom_out), "{:?}", top("smanji", 3));
        // An annotation tool by its other-language name.
        assert_eq!(first("isticanje").run, Run::Act(UiAction::Edit(EditAction::Tool(Tool::Highlight))));
    }

    #[test]
    fn the_interface_language_comes_first_but_both_are_searched() {
        crate::l10n::set_lang(Lang::Hr);
        assert_eq!(first("print").run, Run::Act(UiAction::Print));
        assert_eq!(first("ispis").run, Run::Act(UiAction::Print));
        assert_eq!(COMMANDS[index_of(&Run::Act(UiAction::Print))].label(), "Ispis…");
        assert_eq!(first("isticanje").run, Run::Act(UiAction::Edit(EditAction::Tool(Tool::Highlight))));
        crate::l10n::set_lang(Lang::En);
    }

    #[test]
    fn whole_and_starting_matches_rank_above_ones_inside() {
        let q = "print";
        let t = ["print"];
        assert!(field_score("print", q, &t) > field_score("print production info", q, &t));
        assert!(field_score("print production info", q, &t) > field_score("fast print view", q, &t));
        assert!(field_score("fast print view", q, &t) > field_score("reprint", q, &t));
        assert!(field_score("reprint", q, &t) > 0);
        assert_eq!(field_score("open", q, &t), 0);
        // One letter: only at the start of a word.
        assert_eq!(field_score("open", "p", &["p"]), 0);
        assert!(field_score("open page", "p", &["p"]) > 0);
        // "zoom": the commands that start with it before "Marquee zoom".
        let r = top("zoom", 3);
        assert_eq!(&r[..2], &["Zoom in", "Zoom out"], "{r:?}");
    }

    #[test]
    fn without_a_document_only_what_works_is_offered() {
        let none = Avail::default();
        let r = rank("", &none, &[]);
        let runs: Vec<&Run> = r.iter().map(|&i| &COMMANDS[i].run).collect();
        assert!(runs.contains(&&Run::Act(UiAction::OpenDialog)));
        assert!(runs.contains(&&Run::Do(Op::Settings)));
        assert!(runs.contains(&&Run::Act(UiAction::PageTool(Page::Merge))));
        for &i in &r {
            assert!(matches!(COMMANDS[i].needs, Needs::Nothing), "{} needs {:?}", COMMANDS[i].label(), COMMANDS[i].needs);
        }
        assert!(rank("ispis", &none, &[]).iter().all(|&i| COMMANDS[i].run != Run::Act(UiAction::Print)));
        assert!(rank("potpis", &none, &[]).iter().all(|&i| COMMANDS[i].run != Run::Do(Op::Sign)));
        // A document without a form, signatures or comments allowed.
        let plain = Avail { doc: true, tab: true, edit: true, ..Default::default() };
        let r = rank("", &plain, &[]);
        assert!(r.iter().all(|&i| !matches!(COMMANDS[i].needs, Needs::Form | Needs::Signed | Needs::Annotate | Needs::Undo | Needs::Dirty)));
        assert!(r.iter().any(|&i| COMMANDS[i].run == Run::Act(UiAction::Print)));
    }

    #[test]
    fn an_unavailable_command_is_never_run() {
        let mut p = Palette::default();
        p.toggle();
        let print = index_of(&Run::Act(UiAction::Print));
        assert_eq!(p.run(&[print], 0, &Avail::default()), None);
        assert!(p.is_open(), "nothing ran: the palette stays");
        assert_eq!(p.run(&[print], 0, &all()), Some(Run::Act(UiAction::Print)));
        assert!(!p.is_open());
        assert_eq!(p.recent, vec![print]);
        // Out of the list: nothing.
        p.toggle();
        assert_eq!(p.run(&[print], 3, &all()), None);
    }

    #[test]
    fn keys_move_the_selection_and_wrap() {
        let mut p = Palette::default();
        p.toggle();
        assert!(p.is_open() && p.query.is_empty() && p.selected == 0 && p.focus > 0);
        p.step(Step::Up, 5);
        assert_eq!(p.selected, 4, "up from the first: the last");
        p.step(Step::Down, 5);
        assert_eq!(p.selected, 0, "down from the last: the first");
        p.step(Step::Down, 5);
        p.step(Step::Down, 5);
        assert_eq!(p.selected, 2);
        p.step(Step::PageDown, 20);
        assert_eq!(p.selected, 10);
        p.step(Step::PageDown, 12);
        assert_eq!(p.selected, 11, "page down stops at the end");
        p.step(Step::PageUp, 12);
        p.step(Step::PageUp, 12);
        assert_eq!(p.selected, 0, "page up stops at the start");
        p.step(Step::Down, 0);
        assert_eq!(p.selected, 0);
        p.toggle();
        assert!(!p.is_open() && p.query.is_empty());
    }

    #[test]
    fn commands_run_lately_come_first() {
        let settings = index_of(&Run::Do(Op::Settings));
        let print = index_of(&Run::Act(UiAction::Print));
        let r = rank("", &all(), &[settings, print]);
        assert_eq!(&r[..2], &[settings, print]);
        assert_eq!(r.iter().filter(|&&i| i == settings).count(), 1);
        assert_eq!(r.len(), rank("", &all(), &[]).len());
        // Not available now: not listed, even if run before.
        assert!(!rank("", &Avail::default(), &[print]).contains(&print));
    }

    #[test]
    fn every_annotation_tool_and_page_tool_is_a_command() {
        for (_, tools) in crate::editui::MENU_SECTIONS {
            for &t in tools {
                let run = Run::Act(UiAction::Edit(EditAction::Tool(t)));
                assert!(COMMANDS.iter().any(|c| c.run == run), "{t:?}");
            }
        }
        for c in COMMANDS {
            assert!(!c.label().trim().is_empty());
            // Plain lower-case words (what a search is folded to).
            assert!(
                c.words.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || " /-".contains(ch)),
                "{}: {}",
                c.label(),
                c.words
            );
        }
        // No command twice.
        for (i, a) in COMMANDS.iter().enumerate() {
            assert!(COMMANDS[i + 1..].iter().all(|b| b.run != a.run), "{} twice", a.label());
        }
    }

    #[test]
    fn what_is_available_follows_the_interface() {
        use crate::ui::DocStatus;
        let thumbs = crate::thumbs::Thumbs::new();
        let nav = crate::nav::Nav::new(std::sync::Arc::new(|| {}));
        let signatures = crate::signatures::Signatures::new();
        let extras = crate::docextras::DocExtras::default();
        let of = |status: &DocStatus, edit: crate::edit::UiState, has_selection: bool| {
            let inp = UiInput {
                status,
                hud: None,
                hud_on: false,
                hovering_file: false,
                panning: false,
                now: 0.0,
                recent: &[],
                thumbs: &thumbs,
                doc: None,
                search: Default::default(),
                search_error: None,
                search_hits: &[],
                hand: false,
                info: Default::default(),
                page_unit: None,
                text_cursor: false,
                has_selection,
                rotation: 0,
                page_mode: PageMode::Single,
                nav: &nav,
                signatures: &signatures,
                prepress: Default::default(),
                edit,
                tabs: None,
                layers: None,
                paged: false,
                extras: &extras,
                comments: None,
            };
            Avail::from_input(&inp)
        };
        let empty = of(&DocStatus::Empty, Default::default(), false);
        assert!(!empty.doc && !empty.tab && !empty.edit && !empty.selection && !empty.signed && !empty.content);
        let loading = of(&DocStatus::Loading { name: "a.pdf".into() }, Default::default(), false);
        assert!(!loading.doc && loading.tab, "a document opening can be closed, nothing else");
        let ready = DocStatus::Ready { name: "a.pdf".into() };
        let e = crate::edit::UiState { available: true, dirty: true, can_undo: true, has_form: true, selected: true, ..Default::default() };
        let a = of(&ready, e, true);
        assert!(a.doc && a.tab && a.edit && a.annotate && a.form && a.dirty && a.undo && !a.redo && a.selection && a.annot_selected);
        assert!(a.allows(Needs::Dirty) && a.allows(Needs::Form) && !a.allows(Needs::Signed) && !a.allows(Needs::Layers));
        // Comments not allowed by the document: no annotation commands.
        let denied = of(&ready, crate::edit::UiState { annotate_denied: Some("no"), ..e }, false);
        assert!(denied.edit && !denied.annotate && !denied.annot_selected && !denied.selection);
        // Redaction marks not counted yet: offered (the dialog counts them).
        assert!(a.redact_marks);
        assert!(!of(&ready, crate::edit::UiState { redact_marks: Some(0), ..e }, false).redact_marks);
        // Saving: Save waits.
        assert!(!of(&ready, crate::edit::UiState { saving: true, ..e }, false).allows(Needs::Dirty));
    }

    #[test]
    fn its_shortcut_is_listed_once_and_used_by_nothing_else() {
        let uses = crate::l10n::common::SHORTCUTS.iter().filter(|(keys, _)| keys[0].split(" / ").any(|x| x.trim() == "Ctrl + K")).count();
        assert_eq!(uses, 1);
        assert!(COMMANDS.iter().all(|c| c.keys != "Ctrl+K"));
    }

    /// Runs of the palette without a window; the events go to the first.
    fn run_frames(
        ctx: &egui::Context,
        p: &mut Palette,
        avail: &Avail,
        events: Vec<egui::Event>,
        frames: usize,
    ) -> (Option<Run>, Option<egui::accesskit::TreeUpdate>) {
        let mut out = None;
        let mut tree = None;
        let mut events = Some(events);
        for _ in 0..frames {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0))),
                events: events.take().unwrap_or_default(),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                if let Some(r) = p.show(ui.ctx(), avail) {
                    out = Some(r);
                }
            });
            full.textures_delta.clear();
            tree = full.platform_output.accesskit_update;
        }
        (out, tree)
    }

    fn key(k: egui::Key) -> egui::Event {
        egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn arrows_enter_and_escape_work_in_the_window() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut p = Palette::default();
        p.toggle();
        p.query = "zoom".into();
        let (r, _) = run_frames(&ctx, &mut p, &all(), Vec::new(), 3);
        assert_eq!(r, None);
        let (r, _) = run_frames(&ctx, &mut p, &all(), vec![key(egui::Key::ArrowDown)], 1);
        assert_eq!((r, p.selected), (None, 1));
        let (r, _) = run_frames(&ctx, &mut p, &all(), vec![key(egui::Key::Enter)], 1);
        assert_eq!(r, Some(Run::Do(Op::ZoomOut)));
        assert!(!p.is_open(), "Enter runs and closes");
        p.toggle();
        let (r, _) = run_frames(&ctx, &mut p, &all(), vec![key(egui::Key::Escape)], 1);
        assert_eq!(r, None);
        assert!(!p.is_open(), "Esc closes");
        // Enter with nothing found: nothing, the palette stays.
        p.toggle();
        p.query = "qqqxxyz".into();
        let (r, _) = run_frames(&ctx, &mut p, &all(), vec![key(egui::Key::Enter)], 1);
        assert_eq!(r, None);
        assert!(p.is_open());
    }

    /// Roles a user acts on (as in `a11y.rs`'s test): each needs a name.
    fn interactive(n: &egui::accesskit::Node) -> bool {
        use egui::accesskit::{Action, Role as R};
        matches!(
            n.role(),
            R::Button
                | R::DefaultButton
                | R::CheckBox
                | R::TextInput
                | R::SearchInput
                | R::ComboBox
                | R::ScrollBar
                | R::Link
                | R::MenuItem
                | R::ListItem
                | R::ListBoxOption
        ) || (matches!(n.role(), R::Unknown | R::GenericContainer) && n.supports_action(Action::Click))
    }

    #[test]
    fn every_widget_of_the_palette_has_a_name() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.enable_accesskit();
        for (query, avail) in [("", all()), ("pa", all()), ("", Avail::default()), ("qqqxxyz", all())] {
            let mut p = Palette::default();
            p.toggle();
            p.query = query.into();
            let (_, tree) = run_frames(&ctx, &mut p, &avail, Vec::new(), 4);
            let mut tree = tree.expect("AccessKit is on");
            crate::a11y::fill_missing_names(&mut tree);
            let missing: Vec<String> = tree
                .nodes
                .iter()
                .filter(|(_, n)| interactive(n) && !(n.label().is_some_and(|l| !l.trim().is_empty()) || !n.labelled_by().is_empty()))
                .map(|(_, n)| format!("{:?} {:?}", n.role(), n.bounds()))
                .collect();
            assert!(missing.is_empty(), "{query:?}: widgets without a name: {missing:?}");
            let rows = tree.nodes.iter().filter(|(_, n)| n.role() == egui::accesskit::Role::ListItem).count();
            assert!(rows > 0 || query == "qqqxxyz", "{query:?}: the rows are in the tree");
        }
    }
}
