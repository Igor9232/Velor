//! Every text of the annotation tools (toolbar, property bar, stamps,
//! signatures, the page's menu, the Comments panel), in English and
//! Croatian.

use crate::edit::Tool;
use crate::l10n::{texts, Text};

texts! { pub enum T {
    // Tools.
    ToolPointer = "Select", "Odabir";
    ToolHighlight = "Highlight", "Isticanje";
    ToolUnderline = "Underline", "Podcrtavanje";
    ToolStrikeOut = "Strike out", "Precrtavanje";
    ToolSquiggly = "Squiggly underline", "Valovito podcrtavanje";
    ToolCaret = "Insert text", "Umetanje teksta";
    ToolReplace = "Replace text", "Zamjena teksta";
    ToolNote = "Sticky note", "Bilješka";
    ToolTextBox = "Text box", "Tekstni okvir";
    ToolTypewriter = "Typewriter", "Pisaći stroj";
    ToolCallout = "Callout", "Oblačić s pokazivačem";
    ToolInk = "Draw", "Crtanje";
    ToolLine = "Line", "Crta";
    ToolArrow = "Arrow", "Strelica";
    ToolRect = "Rectangle", "Pravokutnik";
    ToolEllipse = "Ellipse", "Elipsa";
    ToolPolygon = "Polygon", "Mnogokut";
    ToolPolyline = "Polyline", "Izlomljena crta";
    ToolCloud = "Cloud", "Oblak";
    ToolStamp = "Stamp", "Pečat";
    ToolSignature = "Fill & Sign", "Ispuni i potpiši";
    ToolRedact = "Mark for redaction", "Označi za zacrnjenje";
    ToolLink = "Link", "Poveznica";
    ToolDistance = "Distance", "Udaljenost";
    ToolPerimeter = "Perimeter", "Opseg";
    ToolArea = "Area", "Površina";
    TipMoreTools = "More tools", "Još alata";
    // Sections of the main menu's Annotate submenu.
    SecMarkup = "Text markup and notes", "Oznake teksta i bilješke";
    SecDrawing = "Drawing", "Crtanje";
    SecText = "Text", "Tekst";
    SecStamps = "Stamps and signature", "Pečati i potpis";
    SecMeasure = "Measuring", "Mjerenje";
    TipStamps = "Choose a stamp", "Odaberite pečat";
    TipSignatures = "Signatures", "Potpisi";
    TextHint = "Type text", "Upišite tekst";
    PolyHint = "Click to add points; Enter or a double click finishes", "Klikom dodajte točke; Enter ili dvoklik završava";
    Locked = "The annotation is locked.", "Komentar je zaključan.";

    // The property bar.
    TipColor = "Colour", "Boja";
    TipFill = "Fill", "Ispuna";
    TipRedactFill = "Fill once redacted", "Ispuna nakon zacrnjenja";
    NoFill = "None", "Bez ispune";
    CustomColor = "Custom colour", "Vlastita boja";
    TipOpacity = "Opacity", "Neprozirnost";
    TipWidth = "Line width", "Debljina crte";
    TipLineStyle = "Line style", "Stil crte";
    StyleSolid = "Solid", "Puna";
    StyleDashed = "Dashed", "Isprekidana";
    DashLength = "Dash", "Crtica";
    Cloudy = "Cloudy border", "Rub u obliku oblaka";
    CloudIntensity = "Intensity", "Jačina";
    TipStartEnding = "Start of the line", "Početak crte";
    TipEndEnding = "End of the line", "Kraj crte";
    EndNone = "None", "Bez završetka";
    EndSquare = "Square", "Kvadrat";
    EndCircle = "Circle", "Krug";
    EndDiamond = "Diamond", "Romb";
    EndOpenArrow = "Open arrow", "Otvorena strelica";
    EndClosedArrow = "Closed arrow", "Zatvorena strelica";
    EndButt = "Bar", "Poprečna crta";
    EndROpenArrow = "Reversed open arrow", "Obrnuta otvorena strelica";
    EndRClosedArrow = "Reversed closed arrow", "Obrnuta zatvorena strelica";
    EndSlash = "Slash", "Kosa crta";
    TipFont = "Font", "Pismo";
    FontSans = "Sans serif", "Bez serifa";
    FontSerif = "Serif", "Sa serifima";
    FontMono = "Monospace", "Jednake širine";
    TipFontSize = "Font size", "Veličina slova";
    TipBold = "Bold", "Podebljano";
    TipItalic = "Italic", "Kurziv";
    TipTextColor = "Text colour", "Boja teksta";
    TipAlignLeft = "Align left", "Poravnaj lijevo";
    TipAlignCenter = "Centre", "Centriraj";
    TipAlignRight = "Align right", "Poravnaj desno";
    TipMoreProps = "Author, subject, defaults", "Autor, predmet, zadane postavke";
    Author = "Author", "Autor";
    Subject = "Subject", "Predmet";
    AuthorSetting = "Your name on new comments", "Vaše ime na novim komentarima";
    SectionAnnotations = "Comments and markup", "Komentari i oznake";
    AuthorName = "Author name", "Ime autora";
    // {0}: the Windows user's name.
    AuthorHint = "Empty: your Windows name ({0}).", "Prazno: vaše ime u sustavu Windows ({0}).";
    MakeDefault = "Make these the defaults", "Postavi kao zadano";
    TipMakeDefault = "New annotations of this kind get these properties", "Novi komentari ove vrste dobivaju ova svojstva";
    ResetDefault = "Back to the built-in properties", "Vrati ugrađena svojstva";
    MarkSearchResults = "Mark all results", "Označi sve rezultate";
    TipMarkSearchResults = "Mark every search result for redaction", "Označi svaki rezultat pretraživanja za zacrnjenje";
    // {0}: a number, {1}: a unit ("1 mm = 1 m").
    ScaleLabel = "1 mm = {0} {1}", "1 mm = {0} {1}";
    TipScale = "Measuring scale", "Mjerilo";
    ScaleTitle = "Scale of the drawing", "Mjerilo crteža";
    ScalePaper = "1 mm on paper =", "1 mm na papiru =";
    ScaleOneToOne = "1:1", "1:1";
    Apply = "Apply", "Primijeni";

    // The link dialog.
    LinkTitle = "New link", "Nova poveznica";
    LinkToPage = "Go to a page", "Idi na stranicu";
    // {0}: the number of pages.
    LinkOfPages = "of {0}", "od {0}";
    LinkToUrl = "Open a web address", "Otvori web-adresu";
    LinkCreate = "Create link", "Stvori poveznicu";

    // Stamps (the labels they show).
    StampApproved = "Approved", "Odobreno";
    StampDraft = "Draft", "Nacrt";
    StampConfidential = "Confidential", "Povjerljivo";
    StampFinal = "Final", "Konačno";
    StampNotApproved = "Not approved", "Nije odobreno";
    StampExpired = "Expired", "Isteklo";
    StampForComment = "For comment", "Za komentiranje";
    StampForPublicRelease = "For public release", "Za javnu objavu";
    StampNotForPublicRelease = "Not for public release", "Nije za javnu objavu";
    StampExperimental = "Experimental", "Eksperimentalno";
    StampAsIs = "As is", "Bez jamstva";
    StampSold = "Sold", "Prodano";
    StampDepartmental = "Departmental", "Interno";
    StampTopSecret = "Top secret", "Strogo povjerljivo";
    StampDynamic = "With name, date and time", "S imenom, datumom i vremenom";
    TipStampDynamic = "The stamp shows your name and when it was placed", "Pečat prikazuje vaše ime i vrijeme postavljanja";
    StampDynamicShort = "dated", "s datumom";
    StampImage = "Image stamp", "Pečat od slike";
    StampPdf = "Stamp from a PDF page", "Pečat od PDF stranice";
    StampFromImage = "From an image…", "Iz slike…";
    StampFromPdf = "From a PDF page…", "Iz PDF stranice…";
    PickImageTitle = "Choose an image for the stamp", "Odaberite sliku za pečat";
    PickPdfTitle = "Choose a PDF (its first page is the stamp)", "Odaberite PDF (prva stranica postaje pečat)";
    PickSignatureTitle = "Choose an image of your signature", "Odaberite sliku svog potpisa";
    ImageFiles = "Images (PNG, JPEG)", "Slike (PNG, JPEG)";
    FileUnreadable = "The file could not be read", "Datoteku nije moguće pročitati";
    ImageUnreadable = "The image could not be read", "Sliku nije moguće pročitati";
    NotAPdf = "This is not a PDF document.", "Ovo nije PDF dokument.";

    // Signatures.
    SigPadTitle = "Draw your signature", "Nacrtajte svoj potpis";
    SigPadHint = "With the mouse, a pen or a finger.", "Mišem, olovkom ili prstom.";
    SigClear = "Clear", "Očisti";
    SigFromImage = "Use an image…", "Upotrijebi sliku…";
    SigSave = "Save and place", "Spremi i postavi";
    SigNotKept = "History is off: signatures are not kept after you close the program.", "Povijest je isključena: potpisi se ne čuvaju nakon zatvaranja programa.";
    SigImage = "Image signature", "Potpis od slike";
    SigNone = "No saved signatures yet.", "Još nema spremljenih potpisa.";
    SigDrawNew = "Draw a new signature…", "Nacrtaj novi potpis…";
    TipSigPlace = "Click on the page to place it", "Kliknite na stranicu za postavljanje";
    TipSigForget = "Forget this signature", "Zaboravi ovaj potpis";

    // The page's menu.
    CmCopy = "Copy", "Kopiraj";
    CmHighlight = "Highlight", "Istakni";
    CmUnderline = "Underline", "Podcrtaj";
    CmStrikeOut = "Strike out", "Precrtaj";
    CmSquiggly = "Squiggly underline", "Valovito podcrtaj";
    CmRedact = "Mark for redaction", "Označi za zacrnjenje";
    CmAddNote = "Add a note", "Dodaj bilješku";
    CmProperties = "Properties", "Svojstva";
    CmReply = "Reply", "Odgovori";
    CmSetState = "Set state", "Postavi stanje";
    CmCut = "Cut", "Izreži";
    CmDuplicate = "Duplicate", "Udvostruči";
    CmFront = "Bring to front", "Postavi naprijed";
    CmBack = "Send to back", "Postavi straga";
    CmLock = "Lock", "Zaključaj";
    CmUnlock = "Unlock", "Otključaj";
    CmDelete = "Delete", "Izbriši";
    CmOpenLink = "Open link", "Otvori poveznicu";
    CmCopyLink = "Copy link address", "Kopiraj adresu poveznice";
    CmPaste = "Paste", "Zalijepi";
    CmNoteHere = "Add a note here", "Dodaj bilješku ovdje";
    CmSelectTool = "Select tool", "Alat za odabir";
    CmHandTool = "Hand tool", "Alat ruka";
    CmRotate = "Rotate view", "Zakreni prikaz";
    CmPrint = "Print…", "Ispis…";
    CmRecognizePage = "Recognize text on this page", "Prepoznaj tekst na ovoj stranici";
    CmCopyReadingOrder = "Copy page text in reading order", "Kopiraj tekst stranice redoslijedom čitanja";
    StateAccepted = "Accepted", "Prihvaćeno";
    StateRejected = "Rejected", "Odbijeno";
    StateCancelled = "Cancelled", "Otkazano";
    StateCompleted = "Completed", "Dovršeno";
    StateNone = "None", "Bez stanja";

    // The Comments panel.
    TabComments = "Comments", "Komentari";
    TabCommentsTip = "Every comment of the document", "Svi komentari dokumenta";
    CommentsLoading = "Reading the comments…", "Čitanje komentara…";
    CommentsNone = "No comments", "Nema komentara";
    CommentsNoneHint = "Comments you add appear here.", "Ovdje se prikazuju komentari koje dodate.";
    CommentsNoMatch = "No comment matches the filter.", "Nijedan komentar ne odgovara filtru.";
    FilterHint = "Search comments", "Pretraži komentare";
    FilterAllAuthors = "All authors", "Svi autori";
    FilterAllTypes = "All types", "Sve vrste";
    FilterAllStates = "All states", "Sva stanja";
    KindNotes = "Notes", "Bilješke";
    KindTextMarkup = "Text markup", "Oznake teksta";
    KindDrawings = "Drawings", "Crteži";
    KindText = "Text", "Tekst";
    KindStamps = "Stamps", "Pečati";
    SortPage = "By page", "Po stranici";
    SortDate = "Newest first", "Najnoviji prvi";
    SortAuthor = "By author", "Po autoru";
    SortType = "By type", "Po vrsti";
    NoAuthor = "(no author)", "(bez autora)";
    // {0}: a page number.
    PageHeading = "Page {0}", "Stranica {0}";
    PageShort = "p. {0}", "str. {0}";
    Reply = "Reply", "Odgovori";
    ReplyHint = "Write a reply", "Napišite odgovor";
    EditText = "Edit", "Uredi";
    Delete = "Delete", "Izbriši";
} }

/// The name of a tool.
pub fn tool_name(t: Tool) -> &'static str {
    match t {
        Tool::None => T::ToolPointer.get(),
        Tool::Highlight => T::ToolHighlight.get(),
        Tool::Underline => T::ToolUnderline.get(),
        Tool::StrikeOut => T::ToolStrikeOut.get(),
        Tool::Squiggly => T::ToolSquiggly.get(),
        Tool::Caret => T::ToolCaret.get(),
        Tool::Replace => T::ToolReplace.get(),
        Tool::Note => T::ToolNote.get(),
        Tool::TextBox => T::ToolTextBox.get(),
        Tool::Typewriter => T::ToolTypewriter.get(),
        Tool::Callout => T::ToolCallout.get(),
        Tool::Ink => T::ToolInk.get(),
        Tool::Line => T::ToolLine.get(),
        Tool::Arrow => T::ToolArrow.get(),
        Tool::Rect => T::ToolRect.get(),
        Tool::Ellipse => T::ToolEllipse.get(),
        Tool::Polygon => T::ToolPolygon.get(),
        Tool::Polyline => T::ToolPolyline.get(),
        Tool::Cloud => T::ToolCloud.get(),
        Tool::Stamp => T::ToolStamp.get(),
        Tool::Signature => T::ToolSignature.get(),
        Tool::Redact => T::ToolRedact.get(),
        Tool::Link => T::ToolLink.get(),
        Tool::Distance => T::ToolDistance.get(),
        Tool::Perimeter => T::ToolPerimeter.get(),
        Tool::Area => T::ToolArea.get(),
    }
}

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_has_both_languages_and_every_tool_a_name() {
        check_texts();
        for t in crate::annot_tools::TOOLS {
            assert!(!tool_name(t).is_empty());
            assert_ne!(tool_name(t), T::ToolPointer.get());
        }
    }
}
