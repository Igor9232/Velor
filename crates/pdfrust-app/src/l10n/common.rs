//! Texts of the main window (`ui.rs`, `app.rs`, `loader.rs`, `main.rs`):
//! toolbar, main menu, welcome and error states, search bar, the shortcut
//! list and the document properties.

use super::{plurals, texts};

texts! { pub enum T {
    // Toolbar tooltips.
    TipThumbnails = "Thumbnails  (F4)", "Sličice  (F4)";
    TipOpen = "Open a PDF  (Ctrl+O)", "Otvori PDF  (Ctrl+O)";
    TipMenu = "Menu", "Izbornik";
    TipFind = "Find  (Ctrl+F)", "Traži  (Ctrl+F)";
    TipPrevPage = "Previous page  (Left)", "Prethodna stranica  (strelica lijevo)";
    TipNextPage = "Next page  (Right)", "Sljedeća stranica  (strelica desno)";
    TipPage = "Page  (Ctrl+G)", "Stranica  (Ctrl+G)";
    TipZoomOut = "Zoom out  (Ctrl+Minus)", "Smanji  (Ctrl+minus)";
    TipZoom = "Zoom", "Zumiranje";
    TipZoomLevels = "Zoom levels", "Razine zumiranja";
    TipZoomIn = "Zoom in  (Ctrl+Plus)", "Povećaj  (Ctrl+plus)";
    TipFitWidth = "Fit width  (Ctrl+2)", "Prilagodi širini  (Ctrl+2)";
    TipFitPage = "Fit page  (Ctrl+0)", "Cijela stranica  (Ctrl+0)";
    TipRotate = "Rotate clockwise  (Ctrl+R)", "Zakreni udesno  (Ctrl+R)";
    TipSave = "Save  (Ctrl+S)", "Spremi  (Ctrl+S)";
    TipSaveCopy = "Save a copy  (Ctrl+Shift+S)", "Spremi kopiju  (Ctrl+Shift+S)";
    TipPrint = "Print  (Ctrl+P)", "Ispis  (Ctrl+P)";
    TipLayout = "Page layout  (Ctrl+4 / 5 / 6 / 7)", "Raspored stranica  (Ctrl+4 / 5 / 6 / 7)";
    TipPrepress = "Print production: page boxes, bleed, measuring, separations", "Priprema za tisak: okviri, bleed, mjerenje, separacije";

    // Zoom menu.
    FitWidth = "Fit width", "Prilagodi širini";
    FitPage = "Fit page", "Cijela stranica";
    ActualSize = "Actual size", "Stvarna veličina";

    // Main menu.
    MenuOpen = "Open…", "Otvori…";
    MenuOpenRecent = "Open recent", "Nedavni dokumenti";
    MenuClearRecent = "Clear this list", "Očisti popis";
    MenuFind = "Find…", "Traži…";
    MenuCopy = "Copy", "Kopiraj";
    MenuSelectAll = "Select all", "Odaberi sve";
    MenuOnePage = "One page", "Jedna stranica";
    MenuTwoPages = "Two pages", "Dvije stranice";
    MenuTwoCover = "Two pages, cover alone", "Dvije stranice, naslovnica zasebno";
    MenuRotateCw = "Rotate clockwise", "Zakreni udesno";
    MenuRotateCcw = "Rotate counter-clockwise", "Zakreni ulijevo";
    MenuThumbnails = "Thumbnails", "Sličice";
    MenuHideToolbar = "Hide toolbar", "Sakrij alatnu traku";
    MenuFullScreen = "Full screen", "Cijeli zaslon";
    MenuProperties = "Document properties", "Svojstva dokumenta";
    MenuShortcuts = "Keyboard shortcuts", "Tipkovnički prečaci";
    MenuPalette = "Command palette…", "Paleta naredbi…";
    MenuHud = "Performance overlay", "Prikaz performansi";
    MenuSettings = "Settings…", "Postavke…";
    MenuView = "View", "Prikaz";

    // Modern Ribbon & Header.
    MenuFile = "File", "Datoteka";
    TabHome = "Home", "Početak";
    TabAnnotate = "Annotate", "Bilješke";
    TabEdit = "Edit", "Uredi";
    TabPage = "Page", "Stranice";
    TabTools = "Tools", "Alati";
    TipSwitchLight = "Switch to light theme", "Prebaci na svijetlu temu";
    TipSwitchDark = "Switch to dark theme", "Prebaci na tamnu temu";
    TipCollapseRibbon = "Hide tool ribbon", "Sakrij traku alata";
    TipExpandRibbon = "Show tool ribbon", "Prikaži traku alata";
    TipPalette = "Command palette  (Ctrl+K)", "Paleta naredbi  (Ctrl+K)";
    PaletteChip = "Commands", "Naredbe";
    RibbonSelect = "Select", "Odabir";
    RibbonHand = "Hand", "Ruka";
    RibbonFitWidth = "Fit width", "Širina";
    RibbonFitPage = "Fit page", "Stranica";
    RibbonFitVisible = "Fit content", "Sadržaj";
    RibbonRotateL = "Rotate left", "Ulijevo";
    RibbonRotateR = "Rotate right", "Udesno";
    RibbonReadMode = "Reading", "Čitanje";
    RibbonReflow = "Reflow", "Tekst";
    RibbonPresent = "Present", "Prezentacija";
    RibbonViewTools = "More", "Više";
    RibbonEditContent = "Edit text & objects", "Uredi tekst i objekte";
    RibbonFormDesign = "Edit form", "Uredi obrazac";
    RibbonFormData = "Form data", "Podaci obrasca";
    RibbonBookmarks = "Bookmarks", "Oznake";
    RibbonDestinations = "Destinations", "Odredišta";
    RibbonOrganize = "Organize", "Organiziraj";
    RibbonInsert = "Insert", "Umetni";
    RibbonExtract = "Extract", "Izdvoji";
    RibbonSplit = "Split", "Podijeli";
    RibbonMerge = "Merge", "Spoji";
    RibbonRotatePages = "Rotate", "Zakreni";
    RibbonDeletePages = "Delete", "Izbriši";
    RibbonCropBoxes = "Crop & size", "Obreži";
    RibbonStampWatermark = "Watermark", "Vodeni žig";
    RibbonOcr = "OCR", "OCR";
    RibbonSign = "Sign", "Potpiši";
    RibbonRedact = "Redact", "Redigiraj";
    RibbonSanitize = "Sanitize", "Očisti";
    RibbonProtect = "Protect", "Zaštiti";
    RibbonOptimize = "Optimize", "Optimiziraj";
    RibbonCompare = "Compare", "Usporedi";
    RibbonPrepress = "Print prod.", "Tisak";
    RibbonExport = "Export", "Izvezi";

    // Status bar & navigation rail.
    TipFirstPage = "First page  (Home)", "Prva stranica  (Home)";
    TipLastPage = "Last page  (End)", "Zadnja stranica  (End)";
    TipOnePage = "Single page  (Ctrl+4)", "Jedna stranica  (Ctrl+4)";
    TipTwoPages = "Two pages  (Ctrl+5)", "Dvije stranice  (Ctrl+5)";
    TipTwoCover = "Book view with cover  (Ctrl+6)", "Dvije stranice s naslovnicom  (Ctrl+6)";
    TipPaged = "Page by page / continuous  (Ctrl+7)", "Stranicu po stranicu / neprekinuto  (Ctrl+7)";
    TipZoomSlider = "Zoom", "Zumiranje";
    TipDocProps = "Document properties  (Ctrl+D)", "Svojstva dokumenta  (Ctrl+D)";
    TipCycleReading = "Switch reading mode  (Ctrl+Shift+N)", "Promijeni način čitanja  (Ctrl+Shift+N)";
    TipClosePanel = "Hide panel  (F4)", "Sakrij ploču  (F4)";
    TipNewTab = "Open another PDF  (Ctrl+O)", "Otvori još jedan PDF  (Ctrl+O)";

    // Welcome dashboard.
    WelcomeSubtitle = "Fast, GPU-accelerated PDF reader and editor", "Brz, GPU-ubrzan PDF čitač i uređivač";
    QuickTools = "QUICK TOOLS", "BRZI ALATI";
    ToolMergeTitle = "Merge PDFs", "Spoji PDF-ove";
    ToolMergeDesc = "Combine multiple files into one", "Spojite više datoteka u jednu";
    ToolImagesTitle = "Images to PDF", "Slike u PDF";
    ToolImagesDesc = "Convert PNG and JPEG to PDF", "Pretvorite PNG i JPEG u PDF";
    ToolBlankTitle = "Blank PDF", "Prazan PDF";
    ToolBlankDesc = "Create an empty document", "Izradite prazan dokument";
    ToolTextTitle = "Text to PDF", "Tekst u PDF";
    ToolTextDesc = "Turn a plain text file into PDF", "Pretvorite tekstnu datoteku u PDF";
    ToolClipTitle = "From Clipboard", "Iz međuspremnika";
    ToolClipDesc = "Make a PDF from a copied image", "Izradite PDF iz kopirane slike";
    ToolCompareTitle = "Compare PDFs", "Usporedi PDF-ove";
    ToolCompareDesc = "Inspect text and page differences", "Pronađite razlike teksta i stranica";
    Clear = "Clear", "Očisti";
    NoRecentHint = "Recently opened PDFs will appear here.", "Nedavno otvoreni PDF-ovi prikazat će se ovdje.";

    // Document area.
    Opening = "Opening {0}…", "Otvaram {0}…";
    DropToOpen = "Drop to open", "Ispustite za otvaranje";
    WelcomeTitle = "Open a PDF", "Otvorite PDF";
    WelcomeHint = "Drop a file anywhere in this window, or choose one.", "Ispustite datoteku bilo gdje u ovaj prozor ili je odaberite.";
    WelcomeOpen = "Open file…", "Otvori datoteku…";
    Recent = "RECENT", "NEDAVNO";
    RecentPage = "page {0}", "stranica {0}";
    CouldNotOpen = "Could not open {0}", "Nije moguće otvoriti {0}";
    ErrorHint = "Drop another PDF or press Ctrl+O", "Ispustite drugi PDF ili pritisnite Ctrl+O";

    // Search bar.
    SearchHint = "Find in document", "Traži u dokumentu";
    SearchPrev = "Previous  (Shift+Enter)", "Prethodni  (Shift+Enter)";
    SearchNext = "Next  (Enter)", "Sljedeći  (Enter)";
    CloseEsc = "Close  (Esc)", "Zatvori  (Esc)";
    Searching = "Searching…", "Traženje…";
    NoResults = "No results", "Nema rezultata";
    SearchCase = "Match case", "Razlikuj velika i mala slova";
    SearchWord = "Whole words only", "Samo cijele riječi";
    SearchDiacritics = "Ignore diacritics (c also finds č and ć)", "Zanemari dijakritičke znakove (c pronalazi i č i ć)";
    SearchRegex = "Regular expression", "Regularni izraz";
    SearchList = "List of results", "Popis rezultata";
    // `{0}`: what is wrong with the expression (from the expression engine).
    SearchBadRegex = "Invalid expression: {0}", "Neispravan izraz: {0}";

    // More menu entries.
    FitHeight = "Fit height", "Prilagodi visini";
    FitVisible = "Fit visible", "Prilagodi sadržaju";
    MenuPaged = "Page by page", "Stranicu po stranicu";
    MenuReload = "Reload", "Ponovno učitaj";
    MenuHandTool = "Hand tool", "Alat ruka";
    MenuSelectTool = "Selection tool", "Alat za odabir";

    // Dialogs.
    Close = "Close", "Zatvori";
    Cancel = "Cancel", "Odustani";
    PropFile = "File", "Datoteka";
    PropFolder = "Folder", "Mapa";
    PropSize = "Size", "Veličina";
    PropPages = "Pages", "Broj stranica";
    PropPageSize = "Page size", "Veličina stranice";
    PropPageSizeValue = "{0} × {1} mm  (page {2})", "{0} × {1} mm  (stranica {2})";
    PropZoom = "Zoom", "Zumiranje";
    PropRotation = "View rotation", "Zakretanje prikaza";
    PropRotationValue = "{0}° clockwise", "{0}° udesno";

    // File dialog (app.rs).
    OpenPdfTitle = "Open PDF", "Otvori PDF";
    PdfDocuments = "PDF documents", "PDF dokumenti";
    AllFiles = "All files", "Sve datoteke";

    // Errors of opening a document (loader.rs) and of starting (main.rs, app.rs).
    ErrIo = "The file could not be read: {0}", "Datoteku nije moguće pročitati: {0}";
    ErrInvalid = "This is not a PDF document, or one this program cannot read ({0}).", "Ovo nije PDF dokument ili ga ovaj program ne može pročitati ({0}).";
    ErrPageRange = "Page {0} does not exist.", "Stranica {0} ne postoji.";
    ErrPage = "Page {0} could not be read: {1}", "Stranicu {0} nije moguće pročitati: {1}";
    ErrLocked = "The document is protected by a password.", "Dokument je zaštićen lozinkom.";
    ErrNoPages = "The document has no pages.", "Dokument nema stranica.";
    ErrBadPageSize = "Page {0} has an invalid size.", "Stranica {0} ima neispravnu veličinu.";
    ErrCrashed = "The PDF reader stopped with an error: {0}", "Čitač PDF-a zaustavio se zbog pogreške: {0}";
    ErrThread = "The document could not be opened: {0}", "Dokument nije moguće otvoriti: {0}";
    ErrWindowSystem = "The window system could not be set up: {0}", "Nije moguće pokrenuti sustav prozora: {0}";
    ErrWindowStopped = "The window system stopped: {0}", "Sustav prozora se zaustavio: {0}";
    ErrGpu = "The graphics card could not be used: {0}", "Grafičku karticu nije moguće koristiti: {0}";
    ErrWindow = "The window could not be created: {0}", "Prozor nije moguće stvoriti: {0}";
} }

plurals! { pub enum N {
    Results = ["{0} result", "{0} results"], ["{0} rezultat", "{0} rezultata", "{0} rezultata"];
    ResultsMore = ["{0}+ results", "{0}+ results"], ["{0}+ rezultat", "{0}+ rezultata", "{0}+ rezultata"];
    Pages = ["{0} page", "{0} pages"], ["{0} stranica", "{0} stranice", "{0} stranica"];
} }

/// The shortcut list: keys and what they do, in both languages.
pub const SHORTCUTS: &[([&str; 2], [&str; 2])] = &[
    (["Ctrl + O", "Ctrl + O"], ["Open a document", "Otvori dokument"]),
    // The command palette (`command_palette.rs`).
    (["Ctrl + K", "Ctrl + K"], ["Command palette: find and run any command by its name", "Paleta naredbi: pronađite i pokrenite bilo koju naredbu po nazivu"]),
    (["Ctrl + Tab / Ctrl + Shift + Tab", "Ctrl + Tab / Ctrl + Shift + Tab"], ["Next / previous tab", "Sljedeća / prethodna kartica"]),
    (["Ctrl + W / Ctrl + F4", "Ctrl + W / Ctrl + F4"], ["Close the document (its tab)", "Zatvori dokument (njegovu karticu)"]),
    (["Alt + 1 … 9", "Alt + 1 … 9"], ["Go to tab 1 … 9", "Idi na karticu 1 … 9"]),
    (["Ctrl + P", "Ctrl + P"], ["Print", "Ispis"]),
    (["Ctrl + S / Ctrl + Shift + S", "Ctrl + S / Ctrl + Shift + S"], ["Save / save as", "Spremi / spremi kao"]),
    (["Ctrl + Z / Ctrl + Y", "Ctrl + Z / Ctrl + Y"], ["Undo / redo a change (comments, form fields)", "Poništi / ponovi promjenu (komentari, polja obrasca)"]),
    (["Ctrl + ,", "Ctrl + ,"], ["Settings", "Postavke"]),
    (["Ctrl + wheel", "Ctrl + kotačić"], ["Zoom at the pointer", "Zumiranje na mjestu pokazivača"]),
    (["Ctrl + Plus / Minus", "Ctrl + plus / minus"], ["Zoom in / out", "Povećaj / smanji"]),
    (["Ctrl + 0", "Ctrl + 0"], ["Fit page", "Cijela stranica"]),
    (["Ctrl + 1", "Ctrl + 1"], ["Actual size (100 %)", "Stvarna veličina (100 %)"]),
    (["Ctrl + 2", "Ctrl + 2"], ["Fit width", "Prilagodi širini"]),
    (["Ctrl + 3", "Ctrl + 3"], ["Fit visible (the content, without the margins, fills the width)", "Prilagodi sadržaju (sadržaj bez margina ispunjava širinu)"]),
    (["Ctrl + G", "Ctrl + G"], ["Go to page", "Idi na stranicu"]),
    (["Ctrl + R / Ctrl + Shift + R", "Ctrl + R / Ctrl + Shift + R"], ["Rotate the view right / left", "Zakreni prikaz udesno / ulijevo"]),
    (["Ctrl + 4 / 5 / 6", "Ctrl + 4 / 5 / 6"], ["One page / two pages / two with cover", "Jedna stranica / dvije stranice / dvije s naslovnicom"]),
    (["Ctrl + 7", "Ctrl + 7"], ["Page by page / continuous", "Stranicu po stranicu / neprekinuto"]),
    (["Ctrl + Shift + N", "Ctrl + Shift + N"], ["Reading mode: day, night, sepia", "Način čitanja: dnevni, noćni, sepija"]),
    (["Ctrl + F", "Ctrl + F"], ["Find in the document", "Traži u dokumentu"]),
    (["Enter / Shift + Enter", "Enter / Shift + Enter"], ["Next / previous result (also F3)", "Sljedeći / prethodni rezultat (i F3)"]),
    (["Left / Right", "Strelica lijevo / desno"], ["Previous / next page", "Prethodna / sljedeća stranica"]),
    (["Page Up / Page Down", "Page Up / Page Down"], ["Scroll one screen", "Pomak za jedan zaslon"]),
    (["Space / Shift + Space", "Razmaknica / Shift + razmaknica"], ["Scroll one screen", "Pomak za jedan zaslon"]),
    (["Home / End", "Home / End"], ["First / last page", "Prva / zadnja stranica"]),
    (["Alt + Left / Right", "Alt + strelica lijevo / desno"], ["Back / forward (after a link or bookmark)", "Natrag / naprijed (nakon poveznice ili oznake)"]),
    (["Drag on text", "Povlačenje po tekstu"], ["Select text (double-click: a word)", "Odabir teksta (dvostruki klik: riječ)"]),
    (["Ctrl + C / Ctrl + A", "Ctrl + C / Ctrl + A"], ["Copy the selection / select all", "Kopiraj odabrano / odaberi sve"]),
    (["Drag elsewhere", "Povlačenje drugdje"], ["Pan the page (also the middle button)", "Pomicanje stranice (i srednjom tipkom)"]),
    (["H / V", "H / V"], ["Hand tool (drag pans) / selection tool", "Alat ruka (povlačenje pomiče) / alat za odabir"]),
    (["Hold Space + drag", "Držanje razmaknice + povlačenje"], ["Pan the page meanwhile", "Pomicanje stranice dok je držite"]),
    (["Middle click", "Klik srednjom tipkom"], ["Autoscroll toward the pointer (click or Esc ends)", "Automatsko pomicanje prema pokazivaču (klik ili Esc završava)"]),
    (["F5", "F5"], ["Reload the file (same page and zoom)", "Ponovno učitaj datoteku (ista stranica i zumiranje)"]),
    (["F4", "F4"], ["Thumbnails and outline", "Sličice i sadržaj"]),
    (["F8", "F8"], ["Show or hide the toolbar", "Prikaži ili sakrij alatnu traku"]),
    (["F11", "F11"], ["Full screen, without the interface (Esc leaves)", "Cijeli zaslon, bez sučelja (Esc za izlaz)"]),
    // Presentation, view tools, tabs (`app/workflow.rs`).
    (["Ctrl + L", "Ctrl + L"], ["Presentation: one page on black (Esc leaves)", "Prezentacija: jedna stranica na crnom (Esc za izlaz)"]),
    (["Right / Left / click / right-click", "Strelica desno / lijevo / klik / desni klik"], ["Presentation: next / previous page", "Prezentacija: sljedeća / prethodna stranica"]),
    (["Number + Enter / B", "Broj + Enter / B"], ["Presentation: go to that page / black screen", "Prezentacija: idi na tu stranicu / crni zaslon"]),
    (["Z", "Z"], ["Marquee zoom: drag a rectangle to zoom to it", "Zumiranje okvirom: povucite pravokutnik"]),
    (["M", "M"], ["Loupe on / off (the wheel changes its magnification)", "Povećalo uključeno / isključeno (kotačić mijenja povećanje)"]),
    (["S", "S"], ["Snapshot: drag a rectangle to copy it as an image", "Snimka područja: povucite pravokutnik da ga kopirate kao sliku"]),
    (["Ctrl + Shift + T", "Ctrl + Shift + T"], ["Reopen the tab closed last", "Ponovno otvori zadnju zatvorenu karticu"]),
    (["Ctrl + D", "Ctrl + D"], ["Document properties", "Svojstva dokumenta"]),
    (["F12", "F12"], ["Performance overlay", "Prikaz performansi"]),
    // The reflow view and the compare view (`reflow_ui.rs`, `compare_ui.rs`).
    (["Ctrl + Shift + L", "Ctrl + Shift + L"], ["Reflow: the text set to the window's width (Esc leaves)", "Prilagođeni tekst: tekst složen po širini prozora (Esc za izlaz)"]),
    (["F7 / Shift + F7", "F7 / Shift + F7"], ["Compare view: next / previous change", "Usporedba: sljedeća / prethodna promjena"]),
    // Keyboard access (`a11y.rs`).
    (["F6 / Shift + F6", "F6 / Shift + F6"], ["Next / previous part of the window (toolbar, tabs, side panel, document, search)", "Sljedeći / prethodni dio prozora (alatna traka, kartice, bočna ploča, dokument, traženje)"]),
    (["F10 / Alt", "F10 / Alt"], ["Open the main menu", "Otvori glavni izbornik"]),
    (["Esc", "Esc"], ["Back to the document (from a field or a button)", "Natrag na dokument (iz polja ili s gumba)"]),
    (["Tab / Shift + Tab", "Tab / Shift + Tab"], ["In the document: next / previous form field or link", "U dokumentu: sljedeće / prethodno polje obrasca ili poveznica"]),
    (["Enter", "Enter"], ["On a link: follow it", "Na poveznici: otvori je"]),
    (["Ctrl + Shift + B / Ctrl + Shift + E", "Ctrl + Shift + B / Ctrl + Shift + E"], ["Read aloud from the page in view / stop (also Esc)", "Čitaj naglas od prikazane stranice / zaustavi (i Esc)"]),
    // Comments and form editing (`annot_app.rs`, `forms_app.rs`).
    (["Ctrl + X / Ctrl + V / Ctrl + D", "Ctrl + X / Ctrl + V / Ctrl + D"], ["Selected comments: cut / paste / duplicate (Ctrl + C copies)", "Odabrani komentari: izreži / zalijepi / udvostruči (Ctrl + C kopira)"]),
    (["Arrows / Shift + arrows", "Strelice / Shift + strelice"], ["Selected comments or form fields: move by 1 / 10 points", "Odabrani komentari ili polja obrasca: pomak za 1 / 10 točaka"]),
    (["Delete", "Delete"], ["Delete the selected comments, form fields or pages", "Izbriši odabrane komentare, polja obrasca ili stranice"]),
    (["Enter / Backspace", "Enter / Backspace"], ["Drawing a polygon or polyline: finish / take back the last point", "Crtanje mnogokuta ili izlomljene crte: završi / ukloni zadnju točku"]),
    (["Shift + click / drag", "Shift + klik / povlačenje"], ["Form editing: add fields to the selection / select with a rubber band", "Uređivanje obrasca: dodaj polja odabiru / odaberi povlačenjem okvira"]),
    // The page organizer (`organizer_view.rs`).
    (["Arrows / Page Up / Page Down", "Strelice / Page Up / Page Down"], ["Page organizer: go to another page (with Shift: select)", "Organizator stranica: prijelaz na drugu stranicu (sa Shiftom: odabir)"]),
    (["Ctrl + X / Ctrl + C / Ctrl + V", "Ctrl + X / Ctrl + C / Ctrl + V"], ["Page organizer: cut / copy / paste pages", "Organizator stranica: izreži / kopiraj / zalijepi stranice"]),
    (["Ctrl + A / Ctrl + S", "Ctrl + A / Ctrl + S"], ["Page organizer: select all pages / save", "Organizator stranica: odaberi sve stranice / spremi"]),
];

/// A document that could not be opened, in words of the interface language.
pub fn source_error(e: &pdfrust_core::SourceError) -> String {
    use pdfrust_core::SourceError as E;
    use super::Text;
    match e {
        E::Io(io) => T::ErrIo.fill(&[io]),
        E::Invalid(why) => T::ErrInvalid.fill(&[why]),
        E::PageOutOfRange(p) => T::ErrPageRange.fill(&[p]),
        E::Page { page, reason } => T::ErrPage.fill(&[page, reason]),
        E::PasswordRequired => T::ErrLocked.get().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_list_is_complete() {
        for (keys, what) in SHORTCUTS {
            assert!(keys.iter().chain(what.iter()).all(|s| !s.trim().is_empty()));
        }
        // The keys the feature work added (there is no registry of the
        // shortcuts to check against: `app.rs::on_key`, `edit_app.rs`,
        // `annot_app.rs`, `organizer_view.rs`, `a11y_app.rs` read them).
        let listed = |k: &str| SHORTCUTS.iter().any(|(keys, _)| keys[0].split(" / ").any(|x| x.trim() == k));
        for k in ["Ctrl + 3", "Ctrl + 7", "Ctrl + Shift + N", "F6", "Ctrl + D", "Delete", "Enter", "Backspace", "Ctrl + X", "Ctrl + V", "Page Up", "Ctrl + S", "V", "Ctrl + L", "Z", "M", "S", "Ctrl + Shift + T", "F11"] {
            assert!(listed(k), "{k}");
        }
        // Each annotation tool with a key of its own is listed with it.
        for t in std::iter::once(crate::edit::Tool::None).chain(crate::annot_tools::TOOLS) {
            let k = crate::editui::tool_shortcut(t);
            assert!(k.is_empty() || listed(k), "{t:?}: {k}");
        }
    }
}
