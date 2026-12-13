//! "Page tools" in the main menu: extract, split, merge, delete, insert and
//! rotate pages (`pdfrust-edit`). Each tool is a small dialog; the file
//! choice runs rfd's dialogs on their own thread (as `App::open_dialog`
//! does) and the tool itself on a background thread, with its progress in
//! the dialog. These six tools write a new file; the open document is never
//! changed by them. The split dialog previews its parts (every N pages, at
//! pages, page ranges, top-level bookmarks, blank separator pages, size,
//! odd and even), the merge list is reordered by dragging, takes page
//! ranges per file and interleaves two files.
//!
//! `PageTools` also hosts the other page tools, each in a file of its own:
//! the page organizer (`organizer_view.rs`), the crop tool and page box
//! dialogs (`page_boxes.rs`), stamps (`stamp_dialog.rs`), new documents and
//! export (`create_export.rs`) and the bookmark editor
//! (`bookmark_editor.rs`). Those that change the open document write it
//! only on an explicit "Save"/"Apply" (after the notices), then the app
//! shows it again (`UiAction::Reload`, keeping page and zoom); unsaved
//! organizer or bookmark edits keep the window, the document and its tab
//! open (`guard_close`). Nothing here runs unless the menu is used.
//!
//! The "Document" submenu ([`document_menu`]) hosts the protection dialog
//! (`protect_dialog.rs`), file size and Fast Web View (`optimize_dialog.rs`)
//! and PDF standards (`pdfa_dialog.rs`). Every tool that rewrites an
//! encrypted input offers to keep its protection (`security_ui.rs`,
//! `pdfrust_edit::OutputSecurity::Keep`), on by default when it can be kept;
//! only splitting by size still writes unencrypted parts.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Align, Button, CornerRadius, Frame, Id, Layout, Margin, RichText, Stroke, TextEdit, Vec2};
use pdfrust_edit::{Doc, EditError, Notices, Options, Outcome, Output, OutputSecurity, ProcessError, Progress, Split};

use crate::l10n::{Plural, Text};
use crate::theme::{ACCENT, DANGER, ON_ACCENT, POPUP_EDGE, TEXT, TEXT_DIM};
use text::{edit_error, pages_input, range_error, N, T};
use crate::ui::UiAction;

/// Every user-visible string of the page tools, in English and Croatian.
pub mod text {
    use crate::l10n::{plurals, texts, Lang};

    texts! { pub enum T {
        Menu = "Page tools", "Alati za stranice";
        Extract = "Extract pages…", "Izdvoji stranice…";
        Split = "Split…", "Podijeli…";
        Merge = "Merge files…", "Spoji datoteke…";
        Delete = "Delete pages…", "Izbriši stranice…";
        Insert = "Insert pages…", "Umetni stranice…";
        Rotate = "Rotate pages…", "Zakreni stranice…";

        TitleExtract = "Extract pages", "Izdvajanje stranica";
        TitleSplit = "Split the document", "Dijeljenje dokumenta";
        TitleMerge = "Merge files", "Spajanje datoteka";
        TitleDelete = "Delete pages", "Brisanje stranica";
        TitleInsert = "Insert pages", "Umetanje stranica";
        TitleRotate = "Rotate pages", "Zakretanje stranica";

        IntroExtract = "The pages are copied into a new PDF file, in the order given.", "Stranice se kopiraju u novu PDF datoteku zadanim redoslijedom.";
        IntroSplit = "The document is written as several PDF files into a folder.", "Dokument se zapisuje u mapu kao nekoliko PDF datoteka.";
        IntroMerge = "The files are joined into one new PDF file, in this order.", "Datoteke se ovim redoslijedom spajaju u jednu novu PDF datoteku.";
        IntroDelete = "A copy of the document without these pages is saved as a new file.", "Kopija dokumenta bez ovih stranica sprema se kao nova datoteka.";
        IntroInsert = "A copy of the document with pages of another PDF is saved as a new file.", "Kopija dokumenta sa stranicama iz drugog PDF-a sprema se kao nova datoteka.";
        IntroRotate = "A copy of the document with these pages turned is saved as a new file.", "Kopija dokumenta sa zakrenutim stranicama sprema se kao nova datoteka.";

        Pages = "Pages", "Stranice";
        PagesHint = "e.g. 1-3, 7", "npr. 1-3, 7";
        All = "all", "sve";
        Every = "Every", "Dijelovi po";
        EveryUnit = "pages", "str.";
        At = "Before pages", "Ispred stranica";
        AtHint = "e.g. 5, 9", "npr. 5, 9";
        From = "From", "Iz datoteke";
        NoFile = "No file chosen", "Datoteka nije odabrana";
        Choose = "Choose…", "Odaberi…";
        After = "After page", "Iza stranice";
        AfterHint = "0 puts them first", "0 ih stavlja na početak";
        Angle = "Turn", "Zakreni";
        Cw = "90° clockwise", "90° udesno";
        Half = "180°", "180°";
        Ccw = "90° counter-clockwise", "90° ulijevo";
        AddFiles = "Add files…", "Dodaj datoteke…";
        Up = "Move up", "Pomakni gore";
        Down = "Move down", "Pomakni dolje";
        Remove = "Remove", "Ukloni";
        NoFiles = "No files yet.", "Još nema datoteka.";

        DoExtract = "Extract…", "Izdvoji…";
        DoSplit = "Split…", "Podijeli…";
        DoMerge = "Merge…", "Spoji…";
        DoSave = "Save as…", "Spremi kao…";
        Cancel = "Cancel", "Odustani";
        Close = "Close", "Zatvori";
        Open = "Open", "Otvori";
        Show = "Show in folder", "Prikaži u mapi";

        SaveTitle = "Save the new PDF", "Spremanje novog PDF-a";
        FolderTitle = "Folder for the parts", "Mapa za dijelove";
        AddTitle = "Add PDF files", "Dodavanje PDF datoteka";
        FromTitle = "Insert pages from", "Umetanje stranica iz datoteke";
        Filter = "PDF documents", "PDF dokumenti";

        // File name suggestions: {0} is the document's name, {1} the pages.
        NameExtract = "{0} (pages {1}).pdf", "{0} (stranice {1}).pdf";
        NameEdited = "{0} (edited).pdf", "{0} (uređeno).pdf";
        NameMerged = "{0} (merged).pdf", "{0} (spojeno).pdf";

        Waiting = "Waiting for the file dialog…", "Čeka se odabir datoteke…";
        // {0} and {1} are page counts.
        Working = "Writing page {0} of {1}…", "Zapisujem stranicu {0} od {1}…";
        Cancelling = "Stopping…", "Zaustavljam…";
        // {0} is a file name.
        Saved = "Saved {0}.", "Datoteka {0} je spremljena.";
        OpenQuestion = "Open the new file?", "Otvoriti novu datoteku?";
        Decrypted = "The original is encrypted; the new file is not.", "Izvornik je šifriran, a nova datoteka nije.";
        SignaturesRemoved = "The original's digital signatures are not in the new file.", "Digitalni potpisi izvornika nisu u novoj datoteci.";
        Password = "Password", "Lozinka";
        PasswordHint = "of the protected file", "zaštićene datoteke";
        NoticeEncrypted = "The original is encrypted; the new file will not be.", "Izvornik je šifriran; nova datoteka neće biti.";
        NoticeSigned = "The document is digitally signed. The signatures cannot stay valid in the new file and are removed.", "Dokument je digitalno potpisan. Potpisi ne mogu ostati valjani u novoj datoteci pa se uklanjaju.";
        Continue = "Continue…", "Nastavi…";
        Replace = "Replace", "Zamijeni";
        NeedTwo = "Add at least two files.", "Dodajte barem dvije datoteke.";
        NeedFile = "Choose the file to take pages from.", "Odaberite datoteku iz koje se uzimaju stranice.";
        BadCount = "Enter how many pages each part has.", "Upišite koliko stranica ima svaki dio.";
        BadAfter = "Enter a page number of this document (0 puts the pages first).", "Upišite broj stranice ovog dokumenta (0 stavlja stranice na početak).";

        // Errors of the tools (`pdfrust_edit::EditError`, `RangeError`).
        ErrOpen = "Could not open {0}: {1}.", "Nije moguće otvoriti {0}: {1}.";
        ErrPassword = "{0} is protected by a password.", "Datoteka {0} zaštićena je lozinkom.";
        ErrNoPages = "There are no pages to write.", "Nema stranica za zapisivanje.";
        ErrAllDeleted = "A document cannot have all of its pages deleted.", "Nije moguće izbrisati sve stranice dokumenta.";
        ErrSameAsInput = "{0} is being read; choose another name for the new file.", "Datoteka {0} upravo se čita; odaberite drugi naziv za novu datoteku.";
        ErrWrite = "Could not write {0}: {1}.", "Nije moguće zapisati {0}: {1}.";
        ErrUnreadable = "{0} could not be read completely.", "Datoteku {0} nije moguće potpuno pročitati.";
        ErrCancelled = "Cancelled.", "Prekinuto.";
        ErrInUse = "{0} is open in another program (or shown here); close it, or save under another name.", "Datoteka {0} otvorena je u drugom programu (ili ovdje); zatvorite je ili spremite pod drugim nazivom.";
        ErrExists = "These files exist already: {0}.", "Ove datoteke već postoje: {0}.";
        ErrRestricted = "The permissions of {0} do not allow changing its pages; enter its owner password.", "Dozvole datoteke {0} ne dopuštaju mijenjanje stranica; unesite lozinku vlasnika.";
        ErrRangeEmpty = "Enter the pages, for example 1-3, 7.", "Upišite stranice, na primjer 1-3, 7.";
        ErrRangeInvalid = "\u{201c}{0}\u{201d} is not a page or a range of pages.", "„{0}“ nije stranica ni raspon stranica.";
        ReasonNotPdf = "not a readable PDF file", "to nije čitljiva PDF datoteka";
        ReasonParse = "the file could not be parsed", "datoteku nije moguće raščlaniti";
        ReasonTree = "the page tree could not be read", "stablo stranica nije moguće pročitati";
        ReasonNoPages = "the document has no pages", "dokument nema stranica";
        ErrThread = "The tool could not be started: {0}", "Alat nije moguće pokrenuti: {0}";

        // Split modes and the preview.
        SplitRanges = "Page ranges", "Rasponi stranica";
        RangesHint = "e.g. 1-3; 4-10; 11-", "npr. 1-3; 4-10; 11-";
        SplitBookmarks = "At each top-level bookmark", "Na svakoj glavnoj knjižnoj oznaci";
        SplitBlank = "At blank separator pages", "Na praznim stranicama razdjelnicama";
        KeepSeparators = "Keep the blank pages", "Zadrži prazne stranice";
        SplitSize = "Parts of at most", "Dijelovi od najviše";
        SizeUnit = "MB", "MB";
        SplitOddEven = "Odd and even pages", "Neparne i parne stranice";
        Preview = "Parts", "Dijelovi";
        PreviewWorking = "Working out the parts…", "Određujem dijelove…";
        PreviewSize = "The parts are found while writing.", "Dijelovi se određuju tijekom zapisivanja.";
        NoBookmarks = "The document has no bookmarks that lead to its pages.", "Dokument nema knjižnih oznaka koje vode na njegove stranice.";
        BadSize = "Enter the largest size of a part in MB.", "Upišite najveću veličinu dijela u MB.";
        // {0}: the file's stem.
        NameOdd = "{0} (odd pages).pdf", "{0} (neparne stranice).pdf";
        NameEven = "{0} (even pages).pdf", "{0} (parne stranice).pdf";
        // Merge.
        FilePagesLabel = "Pages of the selected file", "Stranice odabrane datoteke";
        Interleave = "Interleave two files (page 1 of each, then page 2 …)", "Isprepletaj dvije datoteke (1. stranica svake, pa 2. …)";
        ReverseSecond = "The second file from its last page (scanned backs)", "Druga datoteka od zadnje stranice (skenirane poleđine)";
        NeedExactlyTwo = "Interleaving needs exactly two files.", "Za isprepletanje trebaju točno dvije datoteke.";
        DragHint = "Drag the files to change their order.", "Povucite datoteke da promijenite redoslijed.";
        DocumentMenu = "Document", "Dokument";
    } }

    plurals! { pub enum N {
        FilePages = ["{0} page", "{0} pages"], ["{0} stranica", "{0} stranice", "{0} stranica"];
        Parts = ["{0} file", "{0} files"], ["{0} datoteka", "{0} datoteke", "{0} datoteka"];
        // {0}: files, {1}: the folder.
        SavedParts = ["Wrote {0} file to {1}.", "Wrote {0} files to {1}."],
            ["U mapu {1} zapisana je {0} datoteka.", "U mapu {1} zapisane su {0} datoteke.", "U mapu {1} zapisano je {0} datoteka."];
        // {0}: the document's page count, {1}: the page asked for.
        NoSuchPage = ["Page {1} does not exist; the document has {0} page.", "Page {1} does not exist; the document has {0} pages."],
            ["Stranica {1} ne postoji; dokument ima {0} stranicu.", "Stranica {1} ne postoji; dokument ima {0} stranice.", "Stranica {1} ne postoji; dokument ima {0} stranica."];
    } }

    /// A page list as `pdfrust_edit::parse_pages` reads it: the word for
    /// "all" of either language becomes `all`.
    pub fn pages_input(s: &str) -> String {
        let all = [T::All.get_in(Lang::En), T::All.get_in(Lang::Hr)];
        s.split(',')
            .map(|part| if all.iter().any(|a| part.trim().eq_ignore_ascii_case(a)) { "all" } else { part })
            .collect::<Vec<_>>()
            .join(",")
    }

    use crate::l10n::{Plural, Text};
    use pdfrust_edit::{EditError, RangeError};

    fn name(p: &std::path::Path) -> String {
        super::file_name(p)
    }

    /// A tool's error in words of the interface language.
    pub fn edit_error(e: &EditError) -> String {
        match e {
            EditError::Open { path, reason } => T::ErrOpen.fill(&[&name(path), &reason_text(reason)]),
            EditError::Password(path) => T::ErrPassword.fill(&[&name(path)]),
            EditError::NoPages => T::ErrNoPages.get().to_owned(),
            EditError::PageOutOfRange { page, count } => N::NoSuchPage.count(*count as u64, &[&(page + 1)]),
            EditError::AllPagesDeleted => T::ErrAllDeleted.get().to_owned(),
            EditError::SameAsInput(path) => T::ErrSameAsInput.fill(&[&name(path)]),
            EditError::Write { path, error } => T::ErrWrite.fill(&[&name(path), error]),
            EditError::Unreadable(path) => T::ErrUnreadable.fill(&[&name(path)]),
            EditError::Cancelled => T::ErrCancelled.get().to_owned(),
            EditError::InUse(path) => T::ErrInUse.fill(&[&name(path)]),
            EditError::Exists(paths) => {
                let names: Vec<String> = paths.iter().take(3).map(|p| name(p)).collect();
                let mut list = names.join(", ");
                if paths.len() > 3 {
                    list.push_str(", …");
                }
                T::ErrExists.fill(&[&list])
            }
            EditError::Restricted(path) => T::ErrRestricted.fill(&[&name(path)]),
        }
    }

    /// A page list that could not be read, in words of the interface language.
    pub fn range_error(e: &RangeError) -> String {
        match e {
            RangeError::Empty => T::ErrRangeEmpty.get().to_owned(),
            RangeError::Invalid(part) => T::ErrRangeInvalid.fill(&[part]),
            RangeError::OutOfRange { page, count } => N::NoSuchPage.count(*count as u64, &[page]),
        }
    }

    /// The reasons `pdfrust_edit` gives for a file that does not open (other
    /// reasons, from the system, are in its language already).
    fn reason_text(reason: &str) -> String {
        let known = [
            ("not a readable PDF file", T::ReasonNotPdf),
            ("the file could not be parsed", T::ReasonParse),
            ("the page tree could not be read", T::ReasonTree),
            ("the document has no pages", T::ReasonNoPages),
        ];
        known.iter().find(|(en, _)| *en == reason).map_or_else(|| reason.to_owned(), |(_, t)| t.get().to_owned())
    }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
        crate::l10n::tests::check_plurals::<N>();
        // The tables of the tools this menu opens.
        crate::toolkit::text::check_texts();
        crate::organizer_view::text::check_texts();
        crate::page_boxes::text::check_texts();
        crate::stamp_dialog::text::check_texts();
        crate::create_export::text::check_texts();
        crate::bookmark_editor::text::check_texts();
        crate::security_ui::text::check_texts();
        crate::protect_dialog::text::check_texts();
        crate::optimize_dialog::text::check_texts();
        crate::pdfa_dialog::text::check_texts();
    }
}

/// The tools of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Extract,
    Split,
    Merge,
    Delete,
    Insert,
    Rotate,
    /// The page organizer (`organizer_view.rs`).
    Organize,
    /// The crop tool on the page (`page_boxes.rs`).
    Crop,
    /// Resize, split spreads, n-up, blank pages (`page_boxes.rs`).
    Boxes(crate::page_boxes::Kind),
    /// Watermarks, backgrounds, headers and footers, Bates
    /// (`stamp_dialog.rs`).
    Stamp,
    /// New documents (`create_export.rs`).
    Create(crate::create_export::Create),
    /// Export (`create_export.rs`).
    Export(crate::create_export::Export),
    /// The bookmark editor (`bookmark_editor.rs`).
    Bookmarks,
    /// Protect, change or remove the password protection
    /// (`protect_dialog.rs`).
    Protect(crate::protect_dialog::Mode),
    /// Reduce the file size, save for fast web view (`optimize_dialog.rs`).
    Optimize(crate::optimize_dialog::Kind),
    /// Check a PDF standard, convert to PDF/A (`pdfa_dialog.rs`).
    Standards(crate::pdfa_dialog::Mode),
}

impl Tool {
    /// For `--dialog page-extract` etc.
    pub fn from_name(s: &str) -> Option<Self> {
        use crate::create_export::{Create, Export};
        use crate::page_boxes::Kind;
        Some(match s {
            "page-extract" => Tool::Extract,
            "page-split" => Tool::Split,
            "page-merge" => Tool::Merge,
            "page-delete" => Tool::Delete,
            "page-insert" => Tool::Insert,
            "page-rotate" => Tool::Rotate,
            "organize" => Tool::Organize,
            "page-crop" => Tool::Crop,
            "page-resize" => Tool::Boxes(Kind::Resize),
            "page-spreads" => Tool::Boxes(Kind::Spreads),
            "page-nup" => Tool::Boxes(Kind::NUp),
            "page-blank" => Tool::Boxes(Kind::Blank),
            "stamp" => Tool::Stamp,
            "new-images" => Tool::Create(Create::Images),
            "new-blank" => Tool::Create(Create::Blank),
            "new-text" => Tool::Create(Create::Text),
            "export-text" => Tool::Export(Export::Text),
            "export-outline" => Tool::Export(Export::Outline),
            "export-images" => Tool::Export(Export::Images),
            "export-pages" => Tool::Export(Export::Pages),
            "bookmarks" => Tool::Bookmarks,
            "protect" => Tool::Protect(crate::protect_dialog::Mode::Protect),
            "unprotect" => Tool::Protect(crate::protect_dialog::Mode::Remove),
            "reduce" => Tool::Optimize(crate::optimize_dialog::Kind::Reduce),
            "web-view" => Tool::Optimize(crate::optimize_dialog::Kind::WebView),
            "pdfa-check" => Tool::Standards(crate::pdfa_dialog::Mode::Check),
            "pdfa" => Tool::Standards(crate::pdfa_dialog::Mode::Convert),
            _ => return None,
        })
    }

    /// One of the six dialogs of this file.
    fn classic(self) -> bool {
        matches!(self, Tool::Extract | Tool::Split | Tool::Merge | Tool::Delete | Tool::Insert | Tool::Rotate)
    }

    /// Works without a document.
    fn without_doc(self) -> bool {
        matches!(self, Tool::Merge | Tool::Create(_))
    }

    fn title(self) -> &'static str {
        match self {
            Tool::Extract => T::TitleExtract.get(),
            Tool::Split => T::TitleSplit.get(),
            Tool::Merge => T::TitleMerge.get(),
            Tool::Delete => T::TitleDelete.get(),
            Tool::Insert => T::TitleInsert.get(),
            Tool::Rotate => T::TitleRotate.get(),
            _ => "",
        }
    }

    fn intro(self) -> &'static str {
        match self {
            Tool::Extract => T::IntroExtract.get(),
            Tool::Split => T::IntroSplit.get(),
            Tool::Merge => T::IntroMerge.get(),
            Tool::Delete => T::IntroDelete.get(),
            Tool::Insert => T::IntroInsert.get(),
            Tool::Rotate => T::IntroRotate.get(),
            _ => "",
        }
    }
}

/// The "Page tools" submenu of the main menu.
pub fn menu(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    use crate::page_boxes::Kind;
    crate::ui::submenu(ui, T::Menu.get(), |ui| {
        ui.set_min_width(220.0);
        let mut item = |ui: &mut egui::Ui, tool: Tool, label: &str| {
            // (A chosen row closes the menu itself.)
            if ui.add_enabled_ui(has_doc || tool.without_doc(), |ui| crate::ui::menu_item(ui, label, "", false)).inner {
                actions.push(UiAction::PageTool(tool));
            }
        };
        item(ui, Tool::Organize, crate::organizer_view::text::T::MenuDots.get());
        ui.separator();
        for (tool, label) in [
            (Tool::Extract, T::Extract.get()),
            (Tool::Split, T::Split.get()),
            (Tool::Merge, T::Merge.get()),
            (Tool::Delete, T::Delete.get()),
            (Tool::Insert, T::Insert.get()),
            (Tool::Rotate, T::Rotate.get()),
        ] {
            item(ui, tool, label);
        }
        ui.separator();
        item(ui, Tool::Crop, crate::page_boxes::text::T::MenuCrop.get());
        for k in [Kind::Resize, Kind::Spreads, Kind::NUp, Kind::Blank] {
            item(ui, Tool::Boxes(k), k.menu());
        }
        ui.separator();
        item(ui, Tool::Stamp, crate::stamp_dialog::text::T::Menu.get());
        item(ui, Tool::Bookmarks, crate::bookmark_editor::text::T::Menu.get());
    });
}

/// The "Document" submenu of the main menu: protection, file size, Fast
/// Web View, PDF standards.
pub fn document_menu(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    use crate::optimize_dialog::{text::T as OT, Kind};
    use crate::pdfa_dialog::{text::T as AT, Mode as AMode};
    use crate::protect_dialog::{text::T as ST, Mode};
    ui.add_enabled_ui(has_doc, |ui| {
        crate::ui::submenu(ui, T::DocumentMenu.get(), |ui| {
            ui.set_min_width(220.0);
            let mut item = |ui: &mut egui::Ui, tool: Tool, label: &str| {
                if crate::ui::menu_item(ui, label, "", false) {
                    actions.push(UiAction::PageTool(tool));
                }
            };
            // (The dialog says "Change protection" for a protected document.)
            item(ui, Tool::Protect(Mode::Protect), ST::MenuProtect.get());
            item(ui, Tool::Protect(Mode::Remove), ST::MenuRemove.get());
            ui.separator();
            item(ui, Tool::Optimize(Kind::Reduce), OT::MenuReduce.get());
            item(ui, Tool::Optimize(Kind::WebView), OT::MenuWebView.get());
            ui.separator();
            item(ui, Tool::Standards(AMode::Check), AT::MenuCheck.get());
            item(ui, Tool::Standards(AMode::Convert), AT::MenuConvert.get());
        });
    });
}

/// A tool asked for from a dialog that has no actions to push (the
/// properties' "Check…"); `PageTools::show` opens it.
static REQUEST: std::sync::Mutex<Option<Tool>> = std::sync::Mutex::new(None);

pub fn request(tool: Tool) {
    if let Ok(mut r) = REQUEST.lock() {
        *r = Some(tool);
    }
}

/// "Organize pages" for the View menu.
pub fn view_menu_item(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    if ui.add_enabled(has_doc, Button::new(crate::organizer_view::text::T::Menu.get())).clicked() {
        actions.push(UiAction::PageTool(Tool::Organize));
        ui.close();
    }
}

/// "New document" and "Export" for the file part of the main menu.
pub fn file_menu(ui: &mut egui::Ui, has_doc: bool, actions: &mut Vec<UiAction>) {
    crate::create_export::menus(ui, has_doc, actions);
}

/// The shown document, as the tools see it.
#[derive(Default)]
pub struct DocCtx {
    pub path: PathBuf,
    /// 0-based page in view.
    pub page: usize,
    pub count: usize,
    /// The document as the view shows it (thumbnails, page sizes, labels,
    /// text, content bounds).
    pub scene: Option<Arc<pdfrust_scene::Document>>,
    /// The top left of the view: page and point of its own (shown) space.
    pub view: Option<(usize, f64, f64)>,
    /// Page `page` on screen (egui points), for the crop tool.
    pub page_rect: Option<egui::Rect>,
    /// The page area on screen (egui points).
    pub viewport: Option<egui::Rect>,
    /// The view's turn, degrees clockwise.
    pub rotation: u32,
    /// The tab has unsaved annotation or form changes: the tools that stay
    /// open beside the view (crop, bookmarks) do not write then.
    pub dirty: bool,
}

/// Page `pr` (layout space: x0, y0, x1, y1) on screen in egui points, for
/// a view of `zoom` scrolled by `scroll` whose page area starts at `origin`
/// (physical pixels).
pub fn screen_rect(pr: [f64; 4], zoom: f64, scroll: (f64, f64), origin: (f64, f64), ppp: f32) -> egui::Rect {
    let k = f64::from(ppp);
    let x = |v: f64| ((origin.0 + (v - scroll.0) * zoom) / k) as f32;
    let y = |v: f64| ((origin.1 + (v - scroll.1) * zoom) / k) as f32;
    egui::Rect::from_min_max(egui::pos2(x(pr[0]), y(pr[1])), egui::pos2(x(pr[2]), y(pr[3])))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SplitMode {
    Every,
    At,
    Ranges,
    Bookmarks,
    Blank,
    Size,
    OddEven,
}

/// How the split dialog cuts the document, with everything it needs (sent
/// to the preview thread and to the tool).
#[derive(Debug, Clone, PartialEq, Hash)]
struct SplitSpec {
    mode: SplitMode,
    every: String,
    at: String,
    ranges: String,
    keep: bool,
    size_mb: String,
}

impl SplitSpec {
    /// The parts (all modes but by size), named as they are written.
    fn parts(&self, doc: &Doc) -> Result<Vec<pdfrust_edit::Part>, String> {
        let n = doc.page_count();
        let stem = stem(doc.path());
        Ok(match self.mode {
            SplitMode::Every => {
                let k = self.every.trim().parse::<usize>().ok().filter(|&k| k > 0).ok_or_else(|| T::BadCount.get().to_owned())?;
                pdfrust_edit::parts_every(doc, k)
            }
            SplitMode::At => {
                let at = pdfrust_edit::parse_pages(&pages_input(&self.at), n).map_err(|e| range_error(&e))?;
                pdfrust_edit::parts_split(doc, &Split::Before(at))
            }
            SplitMode::Ranges => {
                let groups = split_groups(&self.ranges);
                if groups.is_empty() {
                    return Err(T::ErrRangeEmpty.get().to_owned());
                }
                let lists = groups
                    .iter()
                    .map(|g| pdfrust_edit::parse_pages(&pages_input(g), n).map_err(|e| range_error(&e)))
                    .collect::<Result<Vec<_>, _>>()?;
                pdfrust_edit::parts_ranges(doc, &lists)
            }
            SplitMode::Bookmarks => {
                let p = pdfrust_edit::parts_by_bookmarks(doc);
                if p.is_empty() {
                    return Err(T::NoBookmarks.get().to_owned());
                }
                p
            }
            SplitMode::Blank => pdfrust_edit::parts_by_separators(doc, |p| pdfrust_edit::is_blank_page(doc, p), self.keep),
            SplitMode::OddEven => [(true, T::NameOdd), (false, T::NameEven)]
                .into_iter()
                .map(|(odd, name)| pdfrust_edit::Part { pages: pdfrust_edit::odd_even_pages(n, odd), name: name.fill(&[&stem]) })
                .filter(|p| !p.pages.is_empty())
                .collect(),
            SplitMode::Size => return Err(T::PreviewSize.get().to_owned()),
        })
    }

    /// Bytes per part (by size).
    fn max_bytes(&self) -> Option<u64> {
        crate::toolkit::parse_num(&self.size_mb).filter(|&v| v > 0.0).map(|v| (v * 1_000_000.0) as u64)
    }

    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// Page lists separated by `;` or line breaks.
fn split_groups(s: &str) -> Vec<String> {
    s.split([';', '\n']).map(str::trim).filter(|g| !g.is_empty()).map(str::to_owned).collect()
}

/// The pages of two documents alternately (`a`'s first), the rest of the
/// longer list at the end; `reverse`: `b`'s list from its end.
fn interleave_refs(a: usize, pa: &[usize], b: usize, pb: &[usize], reverse: bool) -> Vec<pdfrust_edit::PageRef> {
    let pb: Vec<usize> = if reverse { pb.iter().rev().copied().collect() } else { pb.to_vec() };
    let mut out = Vec::with_capacity(pa.len() + pb.len());
    for i in 0..pa.len().max(pb.len()) {
        if let Some(&p) = pa.get(i) {
            out.push(pdfrust_edit::PageRef::new(a, p));
        }
        if let Some(&p) = pb.get(i) {
            out.push(pdfrust_edit::PageRef::new(b, p));
        }
    }
    out
}

/// A file of the merge list.
struct MergeFile {
    path: PathBuf,
    count: Option<usize>,
    /// Its pages to take ("all").
    pages: String,
}

impl MergeFile {
    fn new(path: PathBuf, count: Option<usize>) -> Self {
        Self { path, count, pages: T::All.get().to_owned() }
    }
}

/// What a file dialog thread sends back.
enum Picked {
    Save(Option<PathBuf>),
    Folder(Option<PathBuf>),
    /// Files for the merge list.
    Add(Option<Vec<PathBuf>>),
    /// The file to insert from, with its page count (or why it does not open).
    From(Option<(PathBuf, Result<usize, String>)>),
    /// The inputs of the tool, opened (once: the tool writes from these),
    /// what keeping an encrypted input's protection does, and the password
    /// in the form that opened them (when not as typed).
    Opened(Result<(Vec<Doc>, Option<pdfrust_edit::SecurityOutcome>, Option<String>), EditError>),
}

/// Where the new file goes, worked out before the inputs are opened.
struct Ask {
    folder: bool,
    dir: Option<PathBuf>,
    name: String,
}

/// A password typed into the dialog: wiped when it goes.
#[derive(Default)]
struct Secret(String);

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

enum Phase {
    Edit,
    Picking(Receiver<Picked>),
    Running { progress: Arc<Progress>, done: Receiver<Result<Outcome, ProcessError>> },
    Done(Outcome),
}

struct Dialog {
    tool: Tool,
    /// Defaults filled from the document.
    filled: bool,
    pages: String,
    split_mode: SplitMode,
    every: String,
    at: String,
    after: String,
    degrees: i32,
    files: Vec<MergeFile>,
    selected: Option<usize>,
    /// Split: more modes.
    ranges: String,
    keep_sep: bool,
    size_mb: String,
    /// The parts of the split as set now (`SplitSpec::key`), and the thread
    /// working them out.
    preview: Option<(u64, Result<Vec<pdfrust_edit::Part>, String>)>,
    preview_task: Option<(u64, crate::toolkit::Task<Result<Vec<pdfrust_edit::Part>, String>>)>,
    /// Merge: interleave two files.
    interleave: bool,
    reverse: bool,
    /// The folder of the split (for "Replace" after the tool found parts
    /// there), and: open the inputs again, then write over them.
    last_dir: Option<PathBuf>,
    replace_after_open: Option<PathBuf>,
    from: Option<(PathBuf, usize)>,
    error: Option<String>,
    phase: Phase,
    /// The document the dialog was opened for, and its page count.
    doc: Option<PathBuf>,
    count: usize,
    /// A file wants a password (or its owner password): the field shows.
    need_password: bool,
    password: Secret,
    /// The inputs, opened; the tool takes them.
    opened: Vec<Doc>,
    /// What to tell before writing (shown until "Continue").
    notice: Option<Notices>,
    /// The user went on despite the notices.
    confirmed: bool,
    ask: Option<Ask>,
    /// Split: the parts exist in this folder; "Replace" writes over them.
    exists: Option<PathBuf>,
    replace: bool,
    /// An encrypted input: what keeping its protection does, and the
    /// user's choice (on by default).
    security: Option<pdfrust_edit::SecurityOutcome>,
    keep: bool,
    /// Write the new file linearized (Fast Web View).
    web_view: bool,
    /// The written file kept the protection.
    kept: bool,
}

pub struct PageTools {
    wake: Arc<dyn Fn() + Send + Sync>,
    dialog: Option<Dialog>,
    /// A tool asked for, made once the document is there.
    pending: Option<Tool>,
    /// The password the shown document was opened with.
    password: crate::toolkit::Secret,
    organizer: Option<crate::organizer_view::Organizer>,
    clipboard: crate::organizer_view::Clipboard,
    crop: Option<crate::page_boxes::CropTool>,
    boxes: Option<crate::page_boxes::BoxDialog>,
    stamp: Option<crate::stamp_dialog::StampDialog>,
    create: Option<crate::create_export::CreateDialog>,
    bookmarks: Option<crate::bookmark_editor::BookmarkEditor>,
    protect: Option<crate::protect_dialog::ProtectDialog>,
    optimize: Option<crate::optimize_dialog::OptimizeDialog>,
    standards: Option<crate::pdfa_dialog::PdfaDialog>,
    /// A file written with new passwords and the password it opens with
    /// (`take_open_password`).
    open_password: Option<(PathBuf, crate::toolkit::Secret)>,
    /// A page to show (the organizer's Enter).
    goto: Option<usize>,
    /// "Apply or cancel first" (closing the window with unsaved changes).
    unsaved_note: bool,
    /// Warnings of a tool that wrote over the open file (the flag: not yet
    /// shown, the reload comes first).
    after: Option<(Vec<String>, bool)>,
}

impl PageTools {
    /// `wake` makes the application run its interface again (from any
    /// thread).
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            wake,
            dialog: None,
            pending: None,
            password: Default::default(),
            organizer: None,
            clipboard: Default::default(),
            crop: None,
            boxes: None,
            stamp: None,
            create: None,
            bookmarks: None,
            protect: None,
            optimize: None,
            standards: None,
            open_password: None,
            goto: None,
            unsaved_note: false,
            after: None,
        }
    }

    /// The password to open `path` with, when a tool has just written it
    /// with new passwords (Document → Protect…): the app opens it without
    /// asking. Taken once.
    pub fn take_open_password(&mut self, path: &Path) -> Option<crate::password::Secret> {
        if !self.open_password.as_ref().is_some_and(|(p, _)| crate::toolkit::same_file(p, path)) {
            return None;
        }
        let (_, pw) = self.open_password.take()?;
        let mut s = crate::password::Secret::new();
        s.text_mut().push_str(&pw.0);
        Some(s)
    }

    /// A dialog that takes the keyboard and the pointer is open (the crop
    /// tool and the bookmark editor do not: the view stays usable).
    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
            || self.organizer.is_some()
            || self.boxes.is_some()
            || self.stamp.is_some()
            || self.create.is_some()
            || self.protect.is_some()
            || self.optimize.is_some()
            || self.standards.is_some()
            || self.unsaved_note
            || self.after.as_ref().is_some_and(|a| !a.1)
            || self.crop.as_ref().is_some_and(|c| c.modal())
            || self.bookmarks.as_ref().is_some_and(|b| b.modal())
    }

    /// The tools want the shown document ([`DocCtx`]) this frame.
    pub fn wants_doc(&self) -> bool {
        self.is_open()
            || self.pending.is_some()
            || self.crop.is_some()
            || self.bookmarks.is_some()
            || REQUEST.lock().is_ok_and(|r| r.is_some())
    }

    /// Let go of the shown file (to write over it, `toolkit::take_release_request`):
    /// the documents the tools opened of it themselves.
    pub fn release_documents(&mut self) {
        if let Some(o) = &mut self.organizer {
            o.release_documents();
        }
        if let Some(c) = &mut self.crop {
            c.release_documents();
        }
    }

    /// The page the crop tool draws on, if it is open.
    pub fn overlay_page(&self) -> Option<usize> {
        self.crop.as_ref().map(|c| c.page())
    }

    /// A page the organizer asked to show (once).
    pub fn take_goto(&mut self) -> Option<usize> {
        self.goto.take()
    }

    /// Unsaved changes of the organizer or the bookmark editor: the window
    /// or the document must not close yet. Returns `true` (and says so)
    /// when they are there.
    pub fn guard_close(&mut self) -> bool {
        let unsaved = self.organizer.as_ref().is_some_and(|o| o.unsaved()) || self.bookmarks.as_ref().is_some_and(|b| b.dirty());
        if unsaved {
            self.unsaved_note = true;
        }
        unsaved
    }

    pub fn open(&mut self, tool: Tool) {
        if self.dialog.as_ref().is_some_and(|d| matches!(d.phase, Phase::Running { .. } | Phase::Picking(_))) {
            return;
        }
        if !tool.classic() {
            if self.is_open() {
                return;
            }
            self.pending = Some(tool);
            return;
        }
        self.dialog = Some(Dialog {
            tool,
            filled: false,
            pages: String::new(),
            split_mode: SplitMode::Every,
            every: "1".to_owned(),
            at: String::new(),
            after: String::new(),
            degrees: 90,
            files: Vec::new(),
            selected: None,
            ranges: String::new(),
            keep_sep: false,
            size_mb: "10".to_owned(),
            preview: None,
            preview_task: None,
            interleave: false,
            reverse: false,
            last_dir: None,
            replace_after_open: None,
            from: None,
            error: None,
            phase: Phase::Edit,
            doc: None,
            count: 0,
            need_password: false,
            password: Secret::default(),
            opened: Vec::new(),
            notice: None,
            confirmed: false,
            ask: None,
            exists: None,
            replace: false,
            security: None,
            keep: true,
            web_view: false,
            kept: false,
        });
    }

    /// The password the shown document was opened with: the open dialog
    /// uses it (`pdfrust_edit::Options::password`) instead of asking again.
    pub fn set_password(&mut self, password: &str) {
        self.password.0.clear();
        self.password.0.push_str(password);
        if let Some(d) = &mut self.dialog {
            if matches!(d.phase, Phase::Edit) {
                d.password.0.clear();
                d.password.0.push_str(password);
            }
        }
    }

    /// The dialogs and tools that are open.
    pub fn show(&mut self, ctx: &egui::Context, doc: Option<&DocCtx>, actions: &mut Vec<UiAction>) {
        // A document whose layout is not applied yet has no pages in view.
        let doc = doc.filter(|d| d.count > 0);
        self.show_tools(ctx, doc, actions);
        let Some(d) = &mut self.dialog else { return };
        d.poll(&self.wake);
        // (Opened from the command line, the dialog may show before the
        // document is ready.)
        if !d.filled && doc.is_some() {
            d.fill(doc);
        }
        let mut close = false;
        let width = crate::toolkit::dialog_width(ctx, 520.0);
        let r = egui::Modal::new(Id::unique("pdfrust-page-tools")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            crate::toolkit::heading(ui, d.tool.title(), d.tool.intro());
            close = d.body(ui, doc, &self.wake, actions);
        });
        let busy = matches!(d.phase, Phase::Running { .. } | Phase::Picking(_));
        if close || (r.should_close() && !busy) {
            self.dialog = None;
        }
    }

    /// The tools of the other files (organizer, crop, stamps ...).
    fn show_tools(&mut self, ctx: &egui::Context, doc: Option<&DocCtx>, actions: &mut Vec<UiAction>) {
        let wake: crate::toolkit::Wake = self.wake.clone();
        let pw = self.password.get();
        // (First: a note set further down this frame waits a frame.)
        match &mut self.after {
            Some((_, fresh @ true)) => *fresh = false,
            Some((notes, false)) => {
                let notes = notes.clone();
                let width = crate::toolkit::dialog_width(ctx, 440.0);
                let r = egui::Modal::new(Id::unique("pdfrust-tools-after")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
                    ui.set_width(width);
                    crate::toolkit::heading(ui, crate::toolkit::text::T::AfterSave.get(), "");
                    let max_h = (ui.ctx().content_rect().height() - 220.0).clamp(120.0, 420.0);
                    crate::toolkit::scroll(ui, "pdfrust-tools-after-notes", max_h, |ui| {
                        for n in &notes {
                            crate::toolkit::warn(ui, n);
                        }
                    });
                    crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, crate::toolkit::text::T::Ok.get()).clicked())
                });
                if r.inner || r.should_close() {
                    self.after = None;
                }
            }
            None => {}
        }
        // A tool asked for by a dialog (the properties' "Check…").
        if self.pending.is_none() && !self.is_open() {
            if let Some(t) = REQUEST.lock().ok().and_then(|mut r| r.take()) {
                self.pending = Some(t);
            }
        }
        if let Some(tool) = self.pending {
            match (tool, doc) {
                (Tool::Create(k), _) => {
                    self.create = Some(crate::create_export::CreateDialog::new_create(k, doc));
                    self.pending = None;
                }
                (_, Some(d)) => {
                    self.pending = None;
                    match tool {
                        Tool::Organize => self.organizer = Some(crate::organizer_view::Organizer::new(d, pw.as_deref())),
                        Tool::Crop => self.crop = Some(crate::page_boxes::CropTool::new(d, pw.as_deref())),
                        Tool::Boxes(k) => self.boxes = Some(crate::page_boxes::BoxDialog::new(k, d, pw.as_deref())),
                        Tool::Stamp => self.stamp = Some(crate::stamp_dialog::StampDialog::new(d, pw.as_deref())),
                        Tool::Export(k) => self.create = Some(crate::create_export::CreateDialog::new_export(k, d, pw.as_deref())),
                        Tool::Bookmarks => {
                            if self.bookmarks.as_ref().is_none_or(|b| !b.dirty()) {
                                self.bookmarks = Some(crate::bookmark_editor::BookmarkEditor::new(d, pw.as_deref(), &wake));
                            }
                        }
                        Tool::Protect(m) => self.protect = Some(crate::protect_dialog::ProtectDialog::new(m, d, pw.as_deref())),
                        Tool::Optimize(k) => self.optimize = Some(crate::optimize_dialog::OptimizeDialog::new(k, d, pw.as_deref())),
                        Tool::Standards(m) => self.standards = Some(crate::pdfa_dialog::PdfaDialog::new(m, d, pw.as_deref())),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if let Some(o) = &mut self.organizer {
            // (While the document is being opened again, the organizer
            // stays as it is, on its own file.)
            let own = DocCtx { path: o.model.sources[0].path.clone(), count: o.model.sources[0].count, ..Default::default() };
            let shown = doc.filter(|d| crate::toolkit::same_file(&d.path, &own.path));
            match shown.or(o.unsaved().then_some(&own)) {
                Some(d) => match o.show(ctx, d, &wake, &mut self.clipboard, actions) {
                    crate::organizer_view::Exit::Stay => {}
                    crate::organizer_view::Exit::Close => self.organizer = None,
                    crate::organizer_view::Exit::Goto(p) => {
                        self.organizer = None;
                        self.goto = Some(p);
                    }
                    crate::organizer_view::Exit::Reload => {
                        self.organizer = None;
                        actions.push(UiAction::Reload);
                    }
                },
                // The document went (another tab): unsaved changes stay
                // until it is back.
                None if !o.unsaved() => self.organizer = None,
                None => {}
            }
        }
        if let Some(c) = &mut self.crop {
            let same = doc.is_some_and(|d| crate::toolkit::same_file(&d.path, c.path()));
            match doc.filter(|_| same) {
                Some(d) => {
                    if !c.show(ctx, d, &wake, actions) {
                        self.crop = None;
                    }
                }
                None if !c.busy() => self.crop = None,
                None => {}
            }
        }
        if let (Some(b), Some(d)) = (&mut self.boxes, doc) {
            if !b.show(ctx, d, &wake, actions) {
                self.boxes = None;
            }
        }
        if let (Some(s), Some(d)) = (&mut self.stamp, doc) {
            if !s.show(ctx, d, &wake, actions) {
                let notes = s.take_notes();
                if !notes.is_empty() {
                    // Shown from the next frame on (the reload waits for no
                    // dialog to be open).
                    self.after = Some((notes, true));
                }
                self.stamp = None;
            }
        }
        if let Some(c) = &mut self.create {
            if !c.show(ctx, doc, &wake, actions) {
                self.create = None;
            }
        }
        if let (Some(p), Some(d)) = (&mut self.protect, doc) {
            let open = p.show(ctx, d, &wake, actions);
            // The written file opens with its new password.
            if let Some(r) = p.take_reopen() {
                self.open_password = Some(r);
            }
            if !open {
                self.protect = None;
            }
        }
        if let (Some(o), Some(d)) = (&mut self.optimize, doc) {
            if !o.show(ctx, d, &wake, actions) {
                self.optimize = None;
            }
        }
        if let (Some(s), Some(d)) = (&mut self.standards, doc) {
            if !s.show(ctx, d, &wake, actions) {
                self.standards = None;
            }
        }
        if let Some(b) = &mut self.bookmarks {
            let open = b.show(ctx, doc, &wake, actions);
            if let Some(p) = b.take_goto() {
                self.goto = Some(p);
            }
            if !open {
                self.bookmarks = None;
            }
        }
        if self.unsaved_note {
            let width = crate::toolkit::dialog_width(ctx, 420.0);
            let r = egui::Modal::new(Id::unique("pdfrust-tools-unsaved")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
                ui.set_width(width);
                crate::toolkit::heading(ui, crate::toolkit::text::T::Unsaved.get(), crate::toolkit::text::T::UnsavedBody.get());
                crate::toolkit::button_row(ui, |ui| crate::toolkit::primary(ui, crate::toolkit::text::T::Ok.get()).clicked())
            });
            if r.inner || r.should_close() {
                self.unsaved_note = false;
            }
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn stem(p: &Path) -> String {
    p.file_stem().map_or_else(|| "document".to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Show `path` selected in Explorer.
fn reveal(path: &Path) {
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

/// Run `f` (a blocking rfd dialog) on its own thread; its answer arrives
/// through the returned channel, and `wake` runs the interface again.
fn on_dialog_thread(wake: &Arc<dyn Fn() + Send + Sync>, f: impl FnOnce() -> Picked + Send + 'static) -> Option<Receiver<Picked>> {
    let (tx, rx) = channel();
    let wake = wake.clone();
    std::thread::Builder::new()
        .name("pdfrust-tool-dialog".into())
        .spawn(move || {
            let _ = tx.send(f());
            wake();
        })
        .ok()?;
    Some(rx)
}

impl Dialog {
    fn fill(&mut self, doc: Option<&DocCtx>) {
        self.filled = true;
        self.doc = doc.map(|d| d.path.clone());
        self.count = doc.map_or(0, |d| d.count);
        let current = doc.map_or(1, |d| d.page + 1);
        match self.tool {
            Tool::Extract | Tool::Delete => self.pages = current.to_string(),
            Tool::Rotate | Tool::Insert => self.pages = T::All.get().to_owned(),
            _ => {}
        }
        self.after = current.to_string();
        if let Some(d) = doc {
            if self.tool == Tool::Merge {
                self.files.insert(0, MergeFile::new(d.path.clone(), Some(d.count)));
            }
            if self.tool == Tool::Split {
                self.at = (d.count / 2 + 1).min(d.count).to_string();
                let half = (d.count / 2).max(1);
                self.ranges = if d.count > 1 { format!("1-{half}; {}-{}", half + 1, d.count) } else { "1".to_owned() };
            }
        }
    }

    /// Answers of the file dialog and the tool's thread.
    fn poll(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        match &self.phase {
            Phase::Picking(rx) => match rx.try_recv() {
                Ok(p) => {
                    self.phase = Phase::Edit;
                    self.picked(p, wake);
                }
                Err(TryRecvError::Disconnected) => self.phase = Phase::Edit,
                Err(TryRecvError::Empty) => {}
            },
            Phase::Running { done, .. } => match done.try_recv() {
                Ok(Ok(o)) => {
                    self.kept = self.output().security == OutputSecurity::Keep && !o.decrypted;
                    self.phase = Phase::Done(o);
                }
                Ok(Err(ProcessError::Edit(EditError::Cancelled))) => self.phase = Phase::Edit,
                Ok(Err(ProcessError::Edit(EditError::Exists(paths)))) => {
                    // (Splitting by size finds its parts while writing.)
                    self.error = Some(edit_error(&EditError::Exists(paths)));
                    self.exists = self.last_dir.clone();
                    self.phase = Phase::Edit;
                }
                Ok(Err(e)) => {
                    self.error = Some(crate::security_ui::process_error(&e));
                    self.phase = Phase::Edit;
                }
                Err(TryRecvError::Disconnected) => self.phase = Phase::Edit,
                Err(TryRecvError::Empty) => {}
            },
            _ => {}
        }
        self.poll_preview(wake);
    }

    fn split_spec(&self) -> SplitSpec {
        SplitSpec {
            mode: self.split_mode,
            every: self.every.clone(),
            at: self.at.clone(),
            ranges: self.ranges.clone(),
            keep: self.keep_sep,
            size_mb: self.size_mb.clone(),
        }
    }

    /// The split's parts as set now, worked out on a thread (blank pages are
    /// looked for in every page) whenever the settings change.
    fn poll_preview(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        if self.tool != Tool::Split {
            return;
        }
        if let Some((key, t)) = &mut self.preview_task {
            match t.poll() {
                crate::toolkit::Poll::Pending => return,
                crate::toolkit::Poll::Done(r) => self.preview = Some((*key, r)),
                crate::toolkit::Poll::Lost => self.preview = Some((*key, Err(String::new()))),
            }
            self.preview_task = None;
        }
        let spec = self.split_spec();
        let key = spec.key();
        if self.preview.as_ref().is_some_and(|p| p.0 == key) || !matches!(self.phase, Phase::Edit) {
            return;
        }
        let Some(path) = self.doc.clone() else { return };
        if spec.mode == SplitMode::Size {
            self.preview = Some((key, Err(T::PreviewSize.get().to_owned())));
            return;
        }
        let pw = (!self.password.0.is_empty()).then(|| self.password.0.clone());
        let task = crate::toolkit::Task::spawn(wake, "pdfrust-split-preview", move |_| {
            let doc = Doc::open_with(&path, pw.as_deref()).map_err(|e| edit_error(&e))?;
            spec.parts(&doc)
        });
        if let Some(t) = task {
            self.preview_task = Some((key, t));
        }
    }

    fn picked(&mut self, p: Picked, wake: &Arc<dyn Fn() + Send + Sync>) {
        match p {
            Picked::Save(Some(out)) => self.run(Target::File(out), wake),
            Picked::Folder(Some(dir)) => {
                self.last_dir = Some(dir.clone());
                // Parts that exist already are replaced only when asked.
                let existing: Vec<PathBuf> = match (self.opened.first(), self.split_mode) {
                    (Some(_), SplitMode::Size) | (None, _) => Vec::new(),
                    (Some(d), _) => self
                        .split_spec()
                        .parts(d)
                        .map(|parts| pdfrust_edit::part_targets(&parts, &dir).into_iter().filter(|t| t.exists()).collect())
                        .unwrap_or_default(),
                };
                if existing.is_empty() {
                    self.run(Target::Folder(dir), wake);
                } else {
                    self.error = Some(edit_error(&EditError::Exists(existing)));
                    self.exists = Some(dir);
                }
            }
            Picked::Add(Some(files)) => {
                if !files.is_empty() {
                    for f in files {
                        self.files.push(MergeFile::new(f, None));
                    }
                    self.selected = Some(self.files.len() - 1);
                }
                self.error = None;
            }
            Picked::Opened(Ok((docs, security, fixed))) => {
                if let Some(p) = fixed {
                    self.password = Secret(p);
                }
                self.keep = security.as_ref().is_some_and(crate::security_ui::can_keep);
                self.security = security;
                let mut n = Notices::default();
                for d in &docs {
                    let x = d.notices();
                    n.encrypted |= x.encrypted;
                    n.signed |= x.signed;
                    n.restricted |= x.restricted;
                }
                if let Some(d) = docs.iter().find(|d| d.is_restricted()) {
                    // The owner password lifts the restriction.
                    self.error = Some(edit_error(&EditError::Restricted(d.path().to_path_buf())));
                    self.need_password = true;
                    return;
                }
                self.opened = docs;
                // "Replace" after the tool found the parts: write again.
                if let Some(dir) = self.replace_after_open.take() {
                    self.replace = true;
                    self.run(Target::Folder(dir), wake);
                    return;
                }
                if (n.encrypted || n.signed) && !self.confirmed {
                    self.notice = Some(n);
                } else {
                    self.ask_target(wake);
                }
            }
            Picked::Opened(Err(e)) => {
                self.need_password |= matches!(e, EditError::Password(_) | EditError::Restricted(_));
                self.error = Some(edit_error(&e));
            }
            Picked::From(Some((path, Ok(count)))) => {
                self.from = Some((path, count));
                self.error = None;
            }
            Picked::From(Some((_, Err(e)))) => self.error = Some(e),
            Picked::Save(None) | Picked::Folder(None) => self.opened.clear(),
            Picked::Add(None) | Picked::From(None) => {}
        }
    }

    /// The dialog's contents; returns whether it is to be closed.
    fn body(&mut self, ui: &mut egui::Ui, doc: Option<&DocCtx>, wake: &Arc<dyn Fn() + Send + Sync>, actions: &mut Vec<UiAction>) -> bool {
        if let Phase::Done(o) = &self.phase {
            return done(ui, o, self.kept, actions);
        }
        // Keep Cancel and the action in view even with a long split preview,
        // a list of input files, or a notice about the output.
        let max_h = crate::toolkit::form_height(ui);
        crate::toolkit::scroll(ui, ("page-tool", self.tool.title()), max_h, |ui| {
            let editing = matches!(self.phase, Phase::Edit);
            ui.add_enabled_ui(editing, |ui| {
                self.fields(ui, wake);
                if self.offers_web_view() && self.notice.is_none() {
                    crate::security_ui::web_view_ui(ui, &mut self.web_view);
                }
            });
            let start = ui.next_widget_position();
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(e).color(DANGER)).wrap());
            }
            if let Some(n) = self.notice {
                ui.add_space(4.0);
                if n.signed {
                    ui.add(egui::Label::new(RichText::new(T::NoticeSigned.get()).color(TEXT)).wrap());
                }
                if n.encrypted {
                    match (&self.security, self.keeps_output()) {
                        (Some(sec), true) => crate::security_ui::keep_ui(ui, &mut self.keep, sec),
                        _ => {
                            ui.add(egui::Label::new(RichText::new(T::NoticeEncrypted.get()).color(TEXT)).wrap());
                        }
                    }
                }
            }
            match &self.phase {
                Phase::Picking(_) => {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(T::Waiting.get()).color(TEXT_DIM)).selectable(false));
                }
                Phase::Running { progress, .. } => {
                    let (done, total) = progress.pages();
                    ui.add_space(6.0);
                    let label = if progress.is_cancelled() {
                        T::Cancelling.get().to_owned()
                    } else {
                        T::Working.fill(&[&done, &total])
                    };
                    ui.add(egui::ProgressBar::new(if total > 0 { done as f32 / total as f32 } else { 0.0 }).desired_height(6.0));
                    ui.add(egui::Label::new(RichText::new(label).color(TEXT_DIM)).selectable(false));
                }
                _ => {}
            }
            if self.error.is_some() || self.notice.is_some() || !editing {
                crate::toolkit::reveal_notice(ui, start, (std::mem::discriminant(&self.phase), self.error.as_deref()));
            }
        });
        let mut close = false;
        crate::toolkit::button_row(ui, |ui| {
            match &self.phase {
                Phase::Running { progress, .. } => {
                    if ui.button(T::Cancel.get()).clicked() {
                        progress.cancel();
                    }
                }
                Phase::Picking(_) => {
                    ui.add_enabled(false, Button::new(T::Cancel.get()));
                }
                _ => {
                    let label = match self.tool {
                        _ if self.exists.is_some() => T::Replace.get(),
                        _ if self.notice.is_some() => T::Continue.get(),
                        Tool::Extract => T::DoExtract.get(),
                        Tool::Split => T::DoSplit.get(),
                        Tool::Merge => T::DoMerge.get(),
                        _ => T::DoSave.get(),
                    };
                    if crate::toolkit::primary(ui, label).clicked() {
                        self.start(doc, wake);
                    }
                    if ui.button(T::Cancel.get()).clicked() {
                        close = true;
                    }
                }
            }
        });
        close
    }

    fn fields(&mut self, ui: &mut egui::Ui, wake: &Arc<dyn Fn() + Send + Sync>) {
        let field = |ui: &mut egui::Ui, value: &mut String, hint: &str, width: f32| {
            ui.add(TextEdit::singleline(value).desired_width(width).margin(Margin::symmetric(6, 5)).hint_text(hint));
        };
        let label = |ui: &mut egui::Ui, s: &str| {
            ui.add_sized(Vec2::new(96.0, 26.0), egui::Label::new(RichText::new(s).color(TEXT_DIM)).selectable(false));
        };
        match self.tool {
            Tool::Extract | Tool::Delete => {
                ui.horizontal(|ui| {
                    label(ui, T::Pages.get());
                    field(ui, &mut self.pages, T::PagesHint.get(), 220.0);
                });
            }
            Tool::Rotate => {
                ui.horizontal(|ui| {
                    label(ui, T::Pages.get());
                    field(ui, &mut self.pages, T::PagesHint.get(), 220.0);
                });
                ui.horizontal(|ui| {
                    label(ui, T::Angle.get());
                    ui.vertical(|ui| {
                        ui.radio_value(&mut self.degrees, 90, T::Cw.get());
                        ui.radio_value(&mut self.degrees, 180, T::Half.get());
                        ui.radio_value(&mut self.degrees, 270, T::Ccw.get());
                    });
                });
            }
            Tool::Split => {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.split_mode, SplitMode::Every, T::Every.get());
                    field(ui, &mut self.every, "", 48.0);
                    ui.add(egui::Label::new(RichText::new(T::EveryUnit.get()).color(TEXT_DIM)).selectable(false));
                });
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.split_mode, SplitMode::At, T::At.get());
                    field(ui, &mut self.at, T::AtHint.get(), 200.0);
                });
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.split_mode, SplitMode::Ranges, T::SplitRanges.get());
                    field(ui, &mut self.ranges, T::RangesHint.get(), 220.0);
                });
                ui.radio_value(&mut self.split_mode, SplitMode::Bookmarks, T::SplitBookmarks.get());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.split_mode, SplitMode::Blank, T::SplitBlank.get());
                    ui.checkbox(&mut self.keep_sep, T::KeepSeparators.get());
                });
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.split_mode, SplitMode::Size, T::SplitSize.get());
                    field(ui, &mut self.size_mb, "", 56.0);
                    ui.add(egui::Label::new(RichText::new(T::SizeUnit.get()).color(TEXT_DIM)).selectable(false));
                });
                ui.radio_value(&mut self.split_mode, SplitMode::OddEven, T::SplitOddEven.get());
                self.preview_list(ui);
            }
            Tool::Insert => {
                ui.horizontal(|ui| {
                    label(ui, T::From.get());
                    let name = self.from.as_ref().map_or_else(|| T::NoFile.get().to_owned(), |(p, n)| {
                        format!("{}  ·  {}", file_name(p), N::FilePages.count(*n as u64, &[]))
                    });
                    if ui.button(T::Choose.get()).clicked() {
                        let dir = self.doc.as_ref().and_then(|p| p.parent().map(Path::to_path_buf));
                        self.phase = on_dialog_thread(wake, move || {
                            let mut d = rfd::FileDialog::new().set_title(T::FromTitle.get()).add_filter(T::Filter.get(), &["pdf"]);
                            if let Some(dir) = dir {
                                d = d.set_directory(dir);
                            }
                            Picked::From(d.pick_file().map(|p| {
                                let n = pdfrust_edit::Doc::open(&p).map(|d| d.page_count()).map_err(|e| edit_error(&e));
                                (p, n)
                            }))
                        })
                        .map_or(Phase::Edit, Phase::Picking);
                    }
                    ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
                });
                ui.horizontal(|ui| {
                    label(ui, T::Pages.get());
                    field(ui, &mut self.pages, T::PagesHint.get(), 220.0);
                });
                ui.horizontal(|ui| {
                    label(ui, T::After.get());
                    field(ui, &mut self.after, T::AfterHint.get(), 120.0);
                });
            }
            Tool::Merge => self.merge_list(ui, wake),
            _ => {}
        }
        if self.need_password {
            ui.horizontal(|ui| {
                label(ui, T::Password.get());
                ui.add(
                    TextEdit::singleline(&mut self.password.0)
                        .password(true)
                        .desired_width(220.0)
                        .margin(Margin::symmetric(6, 5))
                        .hint_text(T::PasswordHint.get()),
                );
            });
        }
    }

    /// The parts the split writes (names and pages), as set now.
    fn preview_list(&self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        let key = self.split_spec().key();
        let shown = self.preview.as_ref().filter(|p| p.0 == key);
        match shown.map(|p| &p.1) {
            None => {
                ui.add(egui::Label::new(RichText::new(T::PreviewWorking.get()).color(TEXT_DIM)).selectable(false));
            }
            Some(Err(e)) if e.is_empty() => {}
            Some(Err(e)) => {
                ui.add(egui::Label::new(RichText::new(e.as_str()).color(TEXT_DIM)).wrap());
            }
            Some(Ok(parts)) => {
                ui.add(egui::Label::new(RichText::new(format!("{}: {}", T::Preview.get(), N::Parts.count(parts.len() as u64, &[]))).color(TEXT_DIM)).selectable(false));
                Frame::new().stroke(Stroke::new(1.0, POPUP_EDGE)).corner_radius(CornerRadius::same(6)).inner_margin(Margin::same(6)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Its own space: straight in the dialog it could not grow.
                    let h = crate::toolkit::list_height(ui.ctx(), 0.36, 220.0, 380.0);
                    ui.allocate_ui(Vec2::new(ui.available_width(), h), |ui| {
                        // Every row is exactly ROW tall, as `show_rows` is
                        // told, so the visible range never drifts.
                        const ROW: f32 = 22.0;
                        egui::ScrollArea::vertical().max_height(h).auto_shrink([false, true]).show_rows(ui, ROW, parts.len(), |ui, range| {
                            for p in &parts[range] {
                                let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), egui::Sense::hover());
                                let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
                                let pages = pdfrust_edit::describe_pages(&p.pages);
                                let short: String = if pages.chars().count() > 28 { pages.chars().take(27).chain(['…']).collect() } else { pages };
                                row.add(egui::Label::new(RichText::new(short).color(TEXT_DIM)).selectable(false));
                                row.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(&p.name).color(TEXT)).truncate());
                                });
                            }
                        });
                    });
                });
            }
        }
    }

    fn merge_list(&mut self, ui: &mut egui::Ui, wake: &Arc<dyn Fn() + Send + Sync>) {
        let mut moved: Option<(usize, usize)> = None;
        Frame::new().stroke(Stroke::new(1.0, POPUP_EDGE)).corner_radius(CornerRadius::same(6)).inner_margin(Margin::same(4)).show(ui, |ui| {
            ui.set_min_height(150.0);
            ui.set_width(ui.available_width());
            let h = crate::toolkit::list_height(ui.ctx(), 0.42, 280.0, 440.0);
            crate::toolkit::scroll(ui, "pdfrust-merge-list", h, |ui| {
                if self.files.is_empty() {
                    ui.add(egui::Label::new(RichText::new(T::NoFiles.get()).color(TEXT_DIM)).selectable(false));
                }
                for (i, f) in self.files.iter().enumerate() {
                    let mut line = format!("{}.  {}", i + 1, file_name(&f.path));
                    if let Some(n) = f.count {
                        line.push_str("  ·  ");
                        line.push_str(&N::FilePages.count(n as u64, &[]));
                    }
                    if !pages_input(&f.pages).trim().eq_ignore_ascii_case("all") {
                        line.push_str("  ·  ");
                        line.push_str(&f.pages);
                    }
                    let selected = self.selected == Some(i);
                    let r = ui.dnd_drag_source(Id::unique(("pdfrust-merge-file", i)), i, |ui| {
                        ui.add(Button::selectable(selected, line).truncate())
                    });
                    let row = r.response;
                    if let Some(from) = row.dnd_release_payload::<usize>() {
                        moved = Some((*from, i));
                    } else if row.dnd_hover_payload::<usize>().is_some() {
                        let y = row.rect.top();
                        ui.painter().hline(row.rect.x_range(), y, Stroke::new(2.0, *ACCENT));
                    }
                    if r.inner.on_hover_text(f.path.display().to_string()).clicked() {
                        self.selected = Some(i);
                    }
                }
            });
        });
        if let Some((from, to)) = moved {
            if from != to {
                let to = if to > from { to + 1 } else { to };
                let at = pdfrust_edit::move_items(&mut self.files, &[from], to);
                self.selected = Some(at);
            }
        }
        ui.add(egui::Label::new(RichText::new(T::DragHint.get()).color(TEXT_DIM)).selectable(false));
        if let Some(f) = self.selected.and_then(|i| self.files.get_mut(i)) {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(T::FilePagesLabel.get()).color(TEXT_DIM)).selectable(false));
                ui.add(TextEdit::singleline(&mut f.pages).desired_width(160.0).margin(Margin::symmetric(6, 5)).hint_text(T::PagesHint.get()));
            });
        }
        ui.checkbox(&mut self.interleave, T::Interleave.get());
        if self.interleave {
            ui.checkbox(&mut self.reverse, T::ReverseSecond.get());
        }
        ui.horizontal(|ui| {
            if ui.button(T::AddFiles.get()).clicked() {
                let dir = self.files.last().and_then(|f| f.path.parent().map(Path::to_path_buf));
                self.phase = on_dialog_thread(wake, move || {
                    let mut d = rfd::FileDialog::new().set_title(T::AddTitle.get()).add_filter(T::Filter.get(), &["pdf"]);
                    if let Some(dir) = dir {
                        d = d.set_directory(dir);
                    }
                    Picked::Add(d.pick_files())
                })
                .map_or(Phase::Edit, Phase::Picking);
            }
            let sel = self.selected.filter(|&i| i < self.files.len());
            if ui.add_enabled(sel.is_some_and(|i| i > 0), Button::new(T::Up.get())).clicked() {
                let i = sel.unwrap();
                self.files.swap(i, i - 1);
                self.selected = Some(i - 1);
            }
            if ui.add_enabled(sel.is_some_and(|i| i + 1 < self.files.len()), Button::new(T::Down.get())).clicked() {
                let i = sel.unwrap();
                self.files.swap(i, i + 1);
                self.selected = Some(i + 1);
            }
            if ui.add_enabled(sel.is_some(), Button::new(T::Remove.get())).clicked() {
                let i = sel.unwrap();
                self.files.remove(i);
                self.selected = if self.files.is_empty() { None } else { Some(i.min(self.files.len() - 1)) };
            }
        });
    }

    /// Check the fields, then ask where to write.
    /// The main button: check the fields, open the inputs (once; the tool
    /// writes from them), tell what writing from them means (encrypted,
    /// signed) and go on when the user does, then ask where to write.
    fn start(&mut self, doc: Option<&DocCtx>, wake: &Arc<dyn Fn() + Send + Sync>) {
        self.error = None;
        let reopen = self.exists.as_ref().is_some_and(|_| self.opened.is_empty());
        if let Some(dir) = self.exists.take() {
            if !reopen {
                self.replace = true;
                self.run(Target::Folder(dir), wake);
                return;
            }
            // The tool took the inputs: open them again, then write.
            self.replace_after_open = Some(dir);
        }
        if self.notice.take().is_some() {
            self.confirmed = true;
            self.ask_target(wake);
            return;
        }
        if let Err(e) = self.validate(doc) {
            self.error = Some(e);
            self.replace_after_open = None;
            return;
        }
        let base = match self.tool {
            Tool::Merge => self.files.first().map(|f| f.path.clone()),
            _ => doc.map(|d| d.path.clone()),
        };
        let Some(base) = base else { return };
        let dir = base.parent().map(Path::to_path_buf);
        let name = match self.tool {
            Tool::Extract => {
                let pages = doc.and_then(|d| pdfrust_edit::parse_pages(&pages_input(&self.pages), d.count).ok()).unwrap_or_default();
                T::NameExtract.fill(&[&stem(&base), &pdfrust_edit::describe_pages(&pages)])
            }
            Tool::Merge => T::NameMerged.fill(&[&stem(&base)]),
            _ => T::NameEdited.fill(&[&stem(&base)]),
        };
        self.ask = Some(Ask { folder: self.tool == Tool::Split, dir, name });
        // The inputs: the files to merge (each once), or the document (and
        // the file to insert from).
        let mut paths: Vec<PathBuf> = match self.tool {
            Tool::Merge => self.files.iter().map(|f| f.path.clone()).collect(),
            _ => vec![base],
        };
        if let (Tool::Insert, Some((from, _))) = (self.tool, &self.from) {
            paths.push(from.clone());
        }
        let password = (!self.password.0.is_empty()).then(|| self.password.0.clone());
        self.opened.clear();
        self.replace = false;
        let keeps = self.keeps_output();
        self.phase = on_dialog_thread(wake, move || {
            let mut password = Secret(password.unwrap_or_default());
            let mut fixed = None;
            let mut docs: Vec<Doc> = Vec::new();
            for p in &paths {
                let same = |d: &Doc| std::fs::canonicalize(d.path()).ok().zip(std::fs::canonicalize(p).ok()).is_some_and(|(a, b)| a == b);
                if docs.iter().any(same) {
                    continue;
                }
                let pw = (!password.0.is_empty()).then_some(password.0.as_str());
                // (A typed password in another normal form opens an AES-256
                // file written with it normalized.)
                match crate::security_ui::open_doc(p, pw) {
                    Ok((d, used)) => {
                        if let Some(u) = used {
                            password = Secret(u.clone());
                            fixed = Some(u);
                        }
                        docs.push(d);
                    }
                    Err(e) => return Picked::Opened(Err(e)),
                }
            }
            let security = (keeps && docs.iter().any(Doc::is_encrypted))
                .then(|| {
                    let opts = Options { password: (!password.0.is_empty()).then(|| password.0.clone()), ..Options::default() };
                    pdfrust_edit::inspect_security(&paths, &opts, &OutputSecurity::Keep).ok()
                })
                .flatten();
            Picked::Opened(Ok((docs, security, fixed)))
        })
        .map_or(Phase::Edit, Phase::Picking);
    }

    /// Ask where to write (the inputs are open).
    fn ask_target(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let Some(ask) = self.ask.take() else { return };
        let Ask { folder, dir, name } = ask;
        self.phase = on_dialog_thread(wake, move || {
            if folder {
                let mut d = rfd::FileDialog::new().set_title(T::FolderTitle.get());
                if let Some(dir) = dir {
                    d = d.set_directory(dir);
                }
                return Picked::Folder(d.pick_folder());
            }
            let mut d = rfd::FileDialog::new().set_title(T::SaveTitle.get()).add_filter(T::Filter.get(), &["pdf"]).set_file_name(name);
            if let Some(dir) = dir {
                d = d.set_directory(dir);
            }
            Picked::Save(d.save_file().map(|p| if p.extension().is_none() { p.with_extension("pdf") } else { p }))
        })
        .map_or(Phase::Edit, Phase::Picking);
    }

    fn validate(&self, doc: Option<&DocCtx>) -> Result<(), String> {
        let count = doc.map_or(0, |d| d.count);
        match self.tool {
            Tool::Merge => {
                if self.files.len() < 2 {
                    return Err(T::NeedTwo.get().to_owned());
                }
                if self.interleave && self.files.len() != 2 {
                    return Err(T::NeedExactlyTwo.get().to_owned());
                }
                for f in &self.files {
                    if let Some(n) = f.count {
                        pdfrust_edit::parse_pages(&pages_input(&f.pages), n).map_err(|e| format!("{}: {}", file_name(&f.path), range_error(&e)))?;
                    }
                }
            }
            Tool::Split => match self.split_mode {
                SplitMode::Every => {
                    if self.every.trim().parse::<usize>().map_or(true, |n| n == 0) {
                        return Err(T::BadCount.get().to_owned());
                    }
                }
                SplitMode::At => {
                    pdfrust_edit::parse_pages(&pages_input(&self.at), count).map_err(|e| range_error(&e))?;
                }
                SplitMode::Ranges => {
                    let groups = split_groups(&self.ranges);
                    if groups.is_empty() {
                        return Err(T::ErrRangeEmpty.get().to_owned());
                    }
                    for g in groups {
                        pdfrust_edit::parse_pages(&pages_input(&g), count).map_err(|e| range_error(&e))?;
                    }
                }
                SplitMode::Size => {
                    if self.split_spec().max_bytes().is_none() {
                        return Err(T::BadSize.get().to_owned());
                    }
                }
                SplitMode::Bookmarks => {
                    if let Some((k, Err(e))) = &self.preview {
                        if *k == self.split_spec().key() && !e.is_empty() {
                            return Err(e.clone());
                        }
                    }
                }
                SplitMode::Blank | SplitMode::OddEven => {}
            },
            Tool::Insert => {
                let Some((_, n)) = &self.from else { return Err(T::NeedFile.get().to_owned()) };
                pdfrust_edit::parse_pages(&pages_input(&self.pages), *n).map_err(|e| range_error(&e))?;
                if self.after.trim().parse::<usize>().map_or(true, |a| a > count) {
                    return Err(T::BadAfter.get().to_owned());
                }
            }
            Tool::Extract | Tool::Delete | Tool::Rotate => {
                pdfrust_edit::parse_pages(&pages_input(&self.pages), count).map_err(|e| range_error(&e))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The tool can keep an encrypted input's protection (every tool:
    /// splitting by size too, `split_by_size_out`).
    fn keeps_output(&self) -> bool {
        true
    }

    /// "Fast web view" is offered (the tools writing one file).
    fn offers_web_view(&self) -> bool {
        matches!(self.tool, Tool::Extract | Tool::Merge | Tool::Delete | Tool::Insert | Tool::Rotate)
    }

    /// How the new file is written.
    fn output(&self) -> Output {
        let keep = self.keep && self.keeps_output() && self.security.as_ref().is_some_and(crate::security_ui::can_keep);
        Output {
            security: if keep { OutputSecurity::Keep } else { OutputSecurity::Decrypt },
            optimize: None,
            linearize: self.web_view && self.offers_web_view(),
        }
    }

    /// Run the tool on a background thread.
    fn run(&mut self, target: Target, wake: &Arc<dyn Fn() + Send + Sync>) {
        let Some(job) = self.job(target) else { return };
        let w = wake.clone();
        let progress = Arc::new(Progress::with_wake(move || w()));
        let (tx, rx) = channel();
        let p = progress.clone();
        let w = wake.clone();
        let spawned = std::thread::Builder::new().name("pdfrust-page-tool".into()).spawn(move || {
            let r = job(&p);
            let _ = tx.send(r);
            w();
        });
        match spawned {
            Ok(_) => self.phase = Phase::Running { progress, done: rx },
            Err(e) => self.error = Some(T::ErrThread.fill(&[&e])),
        }
    }

    /// The work, with everything it needs moved in.
    #[allow(clippy::type_complexity)]
    /// The work, with everything it needs moved in: the inputs opened by
    /// [`Dialog::start`] (each read once).
    fn job(&mut self, target: Target) -> Option<Box<dyn FnOnce(&Progress) -> Result<Outcome, ProcessError> + Send>> {
        let mut docs = std::mem::take(&mut self.opened);
        let opts = Options {
            password: (!self.password.0.is_empty()).then(|| self.password.0.clone()),
            classic: false,
            replace: self.replace,
        };
        let output = self.output();
        if docs.is_empty() {
            return None;
        }
        Some(match (self.tool, target) {
            (Tool::Merge, Target::File(out)) => {
                let files: Vec<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
                let ranges: Vec<String> = self.files.iter().map(|f| pages_input(&f.pages)).collect();
                let whole = ranges.iter().all(|r| r.trim().eq_ignore_ascii_case("all"));
                if whole && !self.interleave {
                    return Some(Box::new(move |p| pdfrust_edit::merge_docs_out(docs, &files, &out, &opts, &output, p)));
                }
                let (interleave, reverse) = (self.interleave, self.reverse);
                Box::new(move |p| {
                    // The inputs were opened once each: the document of each file.
                    let same = |a: &Path, b: &Path| std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(x, y)| x == y);
                    let idx: Vec<usize> = files.iter().map(|f| docs.iter().position(|d| same(d.path(), f)).unwrap_or(0)).collect();
                    let lists = files
                        .iter()
                        .zip(&ranges)
                        .zip(&idx)
                        .map(|((f, r), &k)| {
                            pdfrust_edit::parse_pages(r, docs[k].page_count()).map_err(|e| EditError::Open { path: f.clone(), reason: range_error(&e) })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let refs = if interleave && lists.len() == 2 {
                        interleave_refs(idx[0], &lists[0], idx[1], &lists[1], reverse)
                    } else {
                        lists.iter().zip(&idx).flat_map(|(l, &k)| l.iter().map(move |&pg| pdfrust_edit::PageRef::new(k, pg))).collect()
                    };
                    pdfrust_edit::organize_out(docs, &refs, &out, &opts, &output, p)
                })
            }
            (Tool::Split, Target::Folder(dir)) => {
                let spec = self.split_spec();
                let doc = docs.swap_remove(0);
                if spec.mode == SplitMode::Size {
                    let max = spec.max_bytes()?;
                    return Some(Box::new(move |p| pdfrust_edit::split_by_size_out(doc, max, &dir, &opts, &output, p)));
                }
                Box::new(move |p| {
                    let parts = spec.parts(&doc).map_err(|reason| EditError::Open { path: doc.path().to_path_buf(), reason })?;
                    pdfrust_edit::split_parts_out(doc, &parts, &dir, &opts, &output, p)
                })
            }
            (Tool::Insert, Target::File(out)) => {
                let (_, n) = self.from.clone()?;
                let pages = pdfrust_edit::parse_pages(&pages_input(&self.pages), n).ok()?;
                let at: usize = self.after.trim().parse().ok()?;
                // Opened as [document, file to insert from] (one, if the
                // same file).
                let from = (docs.len() > 1).then(|| docs.swap_remove(1));
                let base = docs.swap_remove(0);
                Box::new(move |p| pdfrust_edit::insert_docs_out(base, at, from, &pages, &out, &opts, &output, p))
            }
            (tool @ (Tool::Extract | Tool::Delete | Tool::Rotate), Target::File(out)) => {
                let text = pages_input(&self.pages);
                let degrees = self.degrees;
                let doc = docs.swap_remove(0);
                Box::new(move |p| {
                    let pages = pdfrust_edit::parse_pages(&text, doc.page_count())
                        .map_err(|e| EditError::Open { path: doc.path().to_path_buf(), reason: range_error(&e) })?;
                    match tool {
                        Tool::Extract => pdfrust_edit::extract_doc_out(doc, &pages, &out, &opts, &output, p),
                        Tool::Delete => pdfrust_edit::delete_doc_out(doc, &pages, &out, &opts, &output, p),
                        _ => pdfrust_edit::rotate_doc_out(doc, &pages, degrees, &out, &opts, &output, p),
                    }
                })
            }
            _ => return None,
        })
    }
}

enum Target {
    File(PathBuf),
    Folder(PathBuf),
}

/// The finished tool: what was written, and what to do with it.
fn done(ui: &mut egui::Ui, o: &Outcome, kept: bool, actions: &mut Vec<UiAction>) -> bool {
    let one = (o.files.len() == 1).then(|| o.files[0].clone());
    let message = match &one {
        Some(f) => T::Saved.fill(&[&file_name(f)]),
        None => {
            let folder = o.files.first().and_then(|f| f.parent()).map_or_else(String::new, |d| d.display().to_string());
            N::SavedParts.count(o.files.len() as u64, &[&folder])
        }
    };
    ui.add(egui::Label::new(RichText::new(message).color(TEXT)).wrap());
    if o.decrypted {
        ui.add(egui::Label::new(RichText::new(T::Decrypted.get()).color(TEXT_DIM)).wrap());
    }
    if kept {
        crate::security_ui::kept_ui(ui);
    }
    if o.signatures_removed {
        ui.add(egui::Label::new(RichText::new(T::SignaturesRemoved.get()).color(TEXT_DIM)).wrap());
    }
    if one.is_some() {
        ui.add(egui::Label::new(RichText::new(T::OpenQuestion.get()).color(TEXT_DIM)).selectable(false));
    }
    ui.add_space(12.0);
    let mut close = false;
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
        if let Some(f) = &one {
            let open = Button::new(RichText::new(T::Open.get()).color(ON_ACCENT)).fill(*ACCENT);
            if ui.add(open).clicked() {
                actions.push(UiAction::OpenPath(f.clone()));
                close = true;
            }
        }
        if ui.button(T::Show.get()).clicked() {
            if let Some(f) = o.files.first() {
                reveal(f);
            }
        }
        if ui.button(T::Close.get()).clicked() {
            close = true;
        }
    });
    close
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> DocCtx {
        DocCtx { path: PathBuf::from("C:/docs/Report.pdf"), page: 4, count: 12, ..Default::default() }
    }

    #[test]
    fn dialogs_start_with_sensible_values() {
        let mut t = PageTools::new(Arc::new(|| {}));
        for name in ["page-extract", "page-split", "page-merge", "page-delete", "page-insert", "page-rotate"] {
            let tool = Tool::from_name(name).unwrap();
            t.open(tool);
            let d = t.dialog.as_mut().unwrap();
            d.fill(Some(&ctx()));
            match tool {
                Tool::Extract | Tool::Delete => assert_eq!(d.pages, "5"),
                Tool::Rotate | Tool::Insert => assert_eq!(d.pages, "all"),
                Tool::Merge => assert_eq!(d.files.len(), 1),
                Tool::Split => assert_eq!((d.at.as_str(), d.ranges.as_str()), ("7", "1-6; 7-12")),
                _ => unreachable!(),
            }
        }
        assert!(Tool::from_name("shortcuts").is_none());
        for name in ["organize", "page-crop", "page-nup", "stamp", "new-images", "export-pages", "bookmarks"] {
            assert!(Tool::from_name(name).is_some_and(|t| !t.classic()), "{name}");
        }
        // The other tools wait for the document.
        t.dialog = None;
        t.open(Tool::Organize);
        assert!(t.pending.is_some() && t.wants_doc());
    }

    #[test]
    fn split_modes_preview_their_parts() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let doc = Doc::open(&src).unwrap();
        let n = doc.page_count();
        assert!(n >= 3);
        let spec = |mode, every: &str, ranges: &str| SplitSpec {
            mode,
            every: every.into(),
            at: "2".into(),
            ranges: ranges.into(),
            keep: false,
            size_mb: "x".into(),
        };
        let parts = spec(SplitMode::Every, "2", "").parts(&doc).unwrap();
        assert_eq!(parts.len(), n.div_ceil(2));
        assert_eq!(parts[0].pages, [0, 1]);
        let parts = spec(SplitMode::Ranges, "1", "1; 2-3").parts(&doc).unwrap();
        assert_eq!(parts.iter().map(|p| p.pages.clone()).collect::<Vec<_>>(), [vec![0], vec![1, 2]]);
        assert!(spec(SplitMode::Ranges, "1", " ; ").parts(&doc).is_err());
        let parts = spec(SplitMode::At, "1", "").parts(&doc).unwrap();
        assert_eq!(parts[0].pages, [0]);
        let parts = spec(SplitMode::OddEven, "1", "").parts(&doc).unwrap();
        assert_eq!(parts[0].pages, pdfrust_edit::odd_even_pages(n, true));
        assert!(parts[0].name.contains("odd"));
        assert!(spec(SplitMode::Every, "0", "").parts(&doc).is_err());
        assert!(spec(SplitMode::Size, "1", "").max_bytes().is_none());
        assert_ne!(spec(SplitMode::Every, "2", "").key(), spec(SplitMode::Every, "3", "").key());
        assert_eq!(split_groups("1-3; 4\n 5-"), ["1-3", "4", "5-"]);
    }

    /// Exercise the tools with keyboard input and resize the same window.
    /// A modal can be open yet completely unusable if its size grows on
    /// every frame, so check the actual rectangle after the layout settles.
    #[test]
    fn every_tool_shows_without_a_window() {
        use crate::create_export::{Create, Export};
        use crate::page_boxes::Kind;
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let before = std::fs::read(&src).unwrap();
        let scene = pdfrust_scene::Document::open(&src).unwrap();
        let doc = DocCtx {
            path: src.clone(),
            page: 1,
            count: 3,
            scene: Some(scene),
            view: Some((1, 10.0, 10.0)),
            page_rect: Some(egui::Rect::from_min_size(egui::pos2(200.0, 100.0), egui::vec2(300.0, 400.0))),
            viewport: Some(egui::Rect::from_min_size(egui::pos2(0.0, 44.0), egui::vec2(1000.0, 700.0))),
            rotation: 90,
            dirty: false,
        };
        let ctx = egui::Context::default();
        crate::ui::setup_style(&ctx);
        let key = |key: egui::Key, modifiers: egui::Modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        for tool in [
            Tool::Organize,
            Tool::Crop,
            Tool::Boxes(Kind::Resize),
            Tool::Boxes(Kind::Spreads),
            Tool::Boxes(Kind::NUp),
            Tool::Boxes(Kind::Blank),
            Tool::Stamp,
            Tool::Create(Create::Images),
            Tool::Create(Create::Blank),
            Tool::Create(Create::Text),
            Tool::Export(Export::Text),
            Tool::Export(Export::Markdown),
            Tool::Export(Export::Html),
            Tool::Export(Export::Docx),
            Tool::Export(Export::Csv),
            Tool::Export(Export::Svg),
            Tool::Export(Export::Images),
            Tool::Export(Export::Outline),
            Tool::Export(Export::Pages),
            Tool::Bookmarks,
            Tool::Extract,
            Tool::Insert,
            Tool::Delete,
            Tool::Rotate,
            Tool::Split,
            Tool::Merge,
            Tool::Protect(crate::protect_dialog::Mode::Protect),
            Tool::Protect(crate::protect_dialog::Mode::Remove),
            Tool::Optimize(crate::optimize_dialog::Kind::Reduce),
            Tool::Optimize(crate::optimize_dialog::Kind::WebView),
            Tool::Standards(crate::pdfa_dialog::Mode::Check),
            Tool::Standards(crate::pdfa_dialog::Mode::Convert),
        ] {
            let mut t = PageTools::new(Arc::new(|| {}));
            t.open(tool);
            const FRAMES: usize = 9;
            let sizes = [egui::vec2(1200.0, 800.0), egui::vec2(800.0, 540.0), egui::vec2(560.0, 360.0), egui::vec2(2560.0, 1370.0)];
            for k in 0..sizes.len() * FRAMES {
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, sizes[k / FRAMES]);
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                match k {
                    3 => raw.events.extend([key(egui::Key::ArrowRight, egui::Modifiers::NONE), key(egui::Key::ArrowDown, egui::Modifiers::SHIFT)]),
                    4 => raw.events.extend([key(egui::Key::Delete, egui::Modifiers::NONE), key(egui::Key::Z, egui::Modifiers::COMMAND)]),
                    5 => raw.events.push(key(egui::Key::A, egui::Modifiers::COMMAND)),
                    6 => raw.events.push(egui::Event::Copy),
                    _ => {}
                }
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| t.show(ui.ctx(), Some(&doc), &mut actions));
                out.textures_delta.clear();
                if (k + 1) % FRAMES == 0 && !matches!(tool, Tool::Crop | Tool::Bookmarks) {
                    let rect = ctx.memory(|m| m.top_modal_layer().and_then(|layer| m.area_rect(layer.id))).expect("visible modal");
                    assert!(screen.expand(1.0).contains_rect(rect), "{tool:?} at {rect:?} outside {screen:?}");
                }
                assert!(!actions.contains(&UiAction::Reload), "{tool:?} wrote nothing");
                if k < FRAMES {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            assert!(t.is_open() || t.wants_doc(), "{tool:?} is open");
            assert!(!t.guard_close() || tool == Tool::Organize, "{tool:?}: no unsaved changes");
        }
        assert_eq!(std::fs::read(&src).unwrap(), before, "the document is unchanged");
    }

    #[test]
    fn interleaving_alternates_and_reverses() {
        let r = interleave_refs(0, &[0, 1, 2], 1, &[0, 1], true);
        let pairs: Vec<(usize, usize)> = r.iter().map(|p| (p.doc, p.page)).collect();
        assert_eq!(pairs, [(0, 0), (1, 1), (0, 1), (1, 0), (0, 2)]);
        let r = interleave_refs(0, &[4], 0, &[1, 2], false);
        assert_eq!(r.iter().map(|p| p.page).collect::<Vec<_>>(), [4, 1, 2]);
    }

    #[test]
    fn fields_are_checked_before_asking_for_a_file() {
        text::check_texts();
        let mut t = PageTools::new(Arc::new(|| {}));
        t.open(Tool::Extract);
        let d = t.dialog.as_mut().unwrap();
        d.fill(Some(&ctx()));
        assert!(d.validate(Some(&ctx())).is_ok());
        d.pages = "13".into();
        assert!(d.validate(Some(&ctx())).unwrap_err().contains("13"));
        d.tool = Tool::Merge;
        assert_eq!(d.validate(Some(&ctx())).unwrap_err(), T::NeedTwo.get());
        d.tool = Tool::Insert;
        assert_eq!(d.validate(Some(&ctx())).unwrap_err(), T::NeedFile.get());
        d.from = Some((PathBuf::from("x.pdf"), 3));
        d.pages = "all".into();
        d.after = "12".into();
        assert!(d.validate(Some(&ctx())).is_ok());
        d.after = "13".into();
        assert_eq!(d.validate(Some(&ctx())).unwrap_err(), T::BadAfter.get());
        d.tool = Tool::Split;
        d.every = "0".into();
        assert_eq!(d.validate(Some(&ctx())).unwrap_err(), T::BadCount.get());
        // In Croatian: the word for all pages and the messages.
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        d.tool = Tool::Rotate;
        d.pages = "sve".into();
        assert!(d.validate(Some(&ctx())).is_ok());
        d.pages = "13".into();
        assert_eq!(d.validate(Some(&ctx())).unwrap_err(), "Stranica 13 ne postoji; dokument ima 12 stranica.");
        crate::l10n::set_lang(crate::l10n::Lang::En);
    }

    #[test]
    fn picking_no_files_and_locked_files_are_handled() {
        let mut t = PageTools::new(Arc::new(|| {}));
        t.open(Tool::Merge);
        let d = t.dialog.as_mut().unwrap();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        // An empty choice (this underflowed).
        d.picked(Picked::Add(Some(Vec::new())), &wake);
        assert!(d.files.is_empty() && d.selected.is_none());
        // A file that wants a password: the field shows.
        d.picked(Picked::Opened(Err(EditError::Password(PathBuf::from("x.pdf")))), &wake);
        assert!(d.need_password && d.error.as_deref().is_some_and(|e| e.contains("x.pdf")));
        for e in [EditError::InUse("a.pdf".into()), EditError::Exists(vec!["b.pdf".into()]), EditError::Restricted("c.pdf".into())] {
            assert!(!text::edit_error(&e).is_empty());
        }
    }

    #[test]
    fn a_tool_runs_in_the_background_and_reports() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = std::env::temp_dir().join(format!("pdfrust-pagetools-test-{}.pdf", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let mut t = PageTools::new(Arc::new(|| {}));
        t.open(Tool::Extract);
        let d = t.dialog.as_mut().unwrap();
        let c = DocCtx { path: src, page: 0, count: 3, ..Default::default() };
        d.fill(Some(&c));
        d.pages = "2-3".into();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        // As `start` hands them over: the inputs opened once.
        d.picked(Picked::Opened(Ok((vec![Doc::open(&c.path).unwrap()], None, None))), &wake);
        assert!(d.notice.is_none() && d.error.is_none());
        d.phase = Phase::Edit;
        d.run(Target::File(out.clone()), &wake);
        for _ in 0..500 {
            d.poll(&wake);
            if matches!(d.phase, Phase::Done(_)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        match &d.phase {
            Phase::Done(o) => assert_eq!((o.pages, o.files.clone()), (2, vec![out.clone()])),
            _ => panic!("not done: {:?}", d.error),
        }
        assert_eq!(pdfrust_edit::Doc::open(&out).unwrap().page_count(), 2);
        let _ = std::fs::remove_file(&out);
    }

    /// An encrypted document: the protection is kept by default (and the
    /// notice says how), or removed when the user unticks it.
    #[test]
    fn page_tools_keep_the_protection_when_asked() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let enc = crate::toolkit::temp_file("pagetools-enc", "pdf");
        let e = pdfrust_edit::Encryption::new(pdfrust_edit::Algorithm::Aes256, "otvori", "vlasnik");
        pdfrust_edit::protect(Doc::open(&src).unwrap(), &enc, &e, &Options::default(), &Progress::new()).unwrap();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        for keep in [true, false] {
            let out = crate::toolkit::temp_file("pagetools-kept", "pdf");
            let mut t = PageTools::new(Arc::new(|| {}));
            t.open(Tool::Rotate);
            let d = t.dialog.as_mut().unwrap();
            d.fill(Some(&DocCtx { path: enc.clone(), page: 0, count: 3, ..Default::default() }));
            d.password = Secret("otvori".into());
            let opts = Options { password: Some("otvori".into()), ..Options::default() };
            let sec = pdfrust_edit::inspect_security(&[enc.clone()], &opts, &OutputSecurity::Keep).unwrap();
            d.picked(Picked::Opened(Ok((vec![Doc::open_with(&enc, Some("otvori")).unwrap()], Some(sec), None))), &wake);
            assert!(d.notice.is_some_and(|n| n.encrypted) && d.keep, "kept by default");
            d.keep = keep;
            d.notice = None;
            d.phase = Phase::Edit;
            d.run(Target::File(out.clone()), &wake);
            for _ in 0..500 {
                d.poll(&wake);
                if matches!(d.phase, Phase::Done(_)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(matches!(d.phase, Phase::Done(_)), "not done: {:?}", d.error);
            assert_eq!(d.kept, keep);
            assert_eq!(Doc::open(&out).is_err(), keep, "keep {keep}");
            let _ = std::fs::remove_file(&out);
        }
        let _ = std::fs::remove_file(&enc);
    }
}
