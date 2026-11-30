//! Every string of the document information features (`docextras.rs`,
//! attachments, properties, destinations, tags, link actions), in English
//! and Croatian.

use crate::l10n::texts;

texts! { pub enum T {
    // Messages.
    DoneTitle = "Done", "Gotovo";
    FailedTitle = "Not done", "Nije učinjeno";
    Reading = "Reading…", "Čitanje…";
    Close = "Close", "Zatvori";
    Cancel = "Cancel", "Odustani";
    Open = "Open", "Otvori";
    CopyText = "Copy", "Kopiraj";
    WriteFailed = "Could not write {0}: {1}", "Nije moguće zapisati {0}: {1}";
    // Attachments.
    TabAttachments = "Attachments", "Privici";
    TabAttachmentsTip = "Files attached to the document", "Datoteke priložene dokumentu";
    NoAttachments = "No attachments", "Nema privitaka";
    MoreAttachments = "…and {0} more", "…i još {0}";
    SaveAs = "Save as…", "Spremi kao…";
    SaveAll = "Save all…", "Spremi sve…";
    SaveAllTip = "Save every attachment into a folder", "Spremi sve privitke u mapu";
    OpenPdf = "Open", "Otvori";
    OpenPdfTip = "Open this PDF in a new tab", "Otvori ovaj PDF u novoj kartici";
    SaveAttachmentTitle = "Save attachment", "Spremanje privitka";
    SaveAllTitle = "Save attachments into", "Spremanje privitaka u mapu";
    SaveXmlTitle = "Save e-invoice XML", "Spremanje XML-a e-računa";
    SavedAll = "{0} attachment(s) saved in {1}.", "Spremljeno privitaka: {0}, u {1}.";
    SavedSome = "{0} attachment(s) saved, {1} not:", "Spremljeno privitaka: {0}; nije spremljeno: {1}:";
    NotEmbedded = "The document names this file but does not contain it.", "Dokument navodi ovu datoteku, ali je ne sadrži.";
    TooLarge = "The file is too large ({0}; at most {1}).", "Datoteka je prevelika ({0}; najviše {1}).";
    CannotDecrypt = "The file cannot be decrypted.", "Datoteku nije moguće dešifrirati.";
    Damaged = "The file's data is damaged.", "Podaci datoteke su oštećeni.";
    NotPdf = "The attachment is not a PDF document.", "Privitak nije PDF dokument.";
    Relationship = "Relationship: {0}", "Odnos: {0}";
    RelSource = "Source", "Izvor";
    RelData = "Data", "Podaci";
    RelAlternative = "Alternative", "Alternativa";
    RelSupplement = "Supplement", "Dodatak";
    RelUnspecified = "Unspecified", "Nije navedeno";
    SourceDocument = "Document", "Dokument";
    SourcePage = "Page {0}", "Stranica {0}";
    GoToPageTip = "Go to the page", "Idi na stranicu";
    EInvoice = "E-invoice", "E-račun";
    SaveXml = "Save XML", "Spremi XML";
    ViewXml = "View XML", "Prikaži XML";
    // `{0}` characters shown of `{1}`.
    TextCut = "Only the first {0} of {1} characters are shown.", "Prikazano je samo prvih {0} od {1} znakova.";
    // Properties.
    TabDescription = "Description", "Opis";
    TabAdvanced = "Advanced", "Napredno";
    TabCustom = "Custom", "Prilagođeno";
    TabSecurity = "Security", "Sigurnost";
    TabFonts = "Fonts", "Fontovi";
    PropTitle = "Title", "Naslov";
    PropAuthor = "Author", "Autor";
    PropSubject = "Subject", "Tema";
    PropKeywords = "Keywords", "Ključne riječi";
    PropCreated = "Created", "Stvoren";
    PropModified = "Modified", "Izmijenjen";
    PropApplication = "Application", "Aplikacija";
    PropProducer = "PDF producer", "PDF proizvođač";
    NoDescription = "The document does not describe itself.", "Dokument nema opisnih podataka.";
    PropLocation = "Location", "Lokacija";
    ShowInFolder = "Show in folder", "Prikaži u mapi";
    // `{0}`, `{1}`: width and height in mm; `{2}`: the page's label.
    PageSizeValue = "{0} × {1} mm (page {2})", "{0} × {1} mm (stranica {2})";
    PropLanguage = "Language", "Jezik";
    PropStandards = "Standards", "Standardi";
    // `{0}`: "PDF/A-3B, PDF/UA-1".
    Claims = "Claims {0} (not verified)", "Navodi {0} (nije provjereno)";
    TagsSuspect = "may be unreliable", "možda nepouzdano";
    PropForm = "Form fields", "Polja obrasca";
    PropScripts = "Scripts", "Skripte";
    ScriptsNotRun = "Present (never run)", "Prisutne (nikad se ne pokreću)";
    PropLabels = "Page labels", "Oznake stranica";
    PropMethod = "Method", "Metoda";
    PropRevision = "Security handler revision", "Revizija sigurnosnog rukovatelja";
    PropMetadataEncrypted = "Metadata encrypted", "Metapodaci šifrirani";
    PropPrintQuality = "Print quality", "Kvaliteta ispisa";
    LowQualityOnly = "Low resolution only", "Samo niska razlučivost";
    PropAccessibility = "Text for accessibility", "Tekst za pristupačnost";
    CopyAll = "Copy all", "Kopiraj sve";
    CopyAllTip = "Copy every property as text", "Kopiraj sva svojstva kao tekst";
    ReadingFonts = "Reading the fonts…", "Čitanje fontova…";
    FontsFailed = "The fonts could not be read.", "Fontove nije moguće pročitati.";
    FontsIncomplete = "The list may be incomplete (the document is too large to read every page).", "Popis možda nije potpun (dokument je prevelik da bi se pročitala svaka stranica).";
    NoFonts = "No fonts", "Nema fontova";
    FontName = "Name", "Naziv";
    FontType = "Type", "Vrsta";
    FontEmbedding = "Embedded", "Ugrađen";
    FontEncoding = "Encoding", "Kodiranje";
    Embedded = "Embedded", "Ugrađen";
    EmbeddedSubset = "Embedded subset", "Ugrađen podskup";
    NotEmbeddedFont = "Not embedded", "Nije ugrađen";
    BuiltIn = "Built-in", "Ugrađeno u font";
    // Named destinations.
    MenuDestinations = "Named destination…", "Imenovano odredište…";
    DestsTitle = "Named destinations", "Imenovana odredišta";
    DestsFilter = "Filter by name", "Filtriraj po nazivu";
    DestsNone = "This document has no named destinations.", "Ovaj dokument nema imenovanih odredišta.";
    // `{0}` shown of `{1}`.
    DestsCount = "{0} of {1}", "{0} od {1}";
    // Tags and reading order.
    TabTags = "Tags", "Oznake";
    TabTagsTip = "Structure of the tagged document", "Struktura označenog dokumenta";
    TagsNone = "No structure", "Nema strukture";
    TagsTruncated = "The structure is large; only part of it is shown.", "Struktura je velika; prikazan je samo dio.";
    TagAlt = "Alt: {0}", "Alt: {0}";
    MenuReadingOrder = "Copy page text in reading order", "Kopiraj tekst stranice redom čitanja";
    MenuReadingOrderTip = "The text of the current page in the order the document's tags give", "Tekst trenutačne stranice redom koji daju oznake dokumenta";
    // Links.
    TipGoToPage = "Go to page {0}", "Idi na stranicu {0}";
    TipOpenFile = "Open file: {0}", "Otvori datoteku: {0}";
    TipOpenEmbedded = "Open embedded file: {0}", "Otvori ugrađenu datoteku: {0}";
    TipLaunch = "Wants to run: {0} (not allowed)", "Želi pokrenuti: {0} (nije dopušteno)";
    TipScript = "Runs a script (not allowed)", "Pokreće skriptu (nije dopušteno)";
    TipMissing = "Destination not found", "Odredište nije pronađeno";
    TipUnsupported = "Action {0} (not supported)", "Radnja {0} (nije podržana)";
    CmdNext = "Next page", "Sljedeća stranica";
    CmdPrev = "Previous page", "Prethodna stranica";
    CmdFirst = "First page", "Prva stranica";
    CmdLast = "Last page", "Zadnja stranica";
    CmdBack = "Back", "Natrag";
    CmdForward = "Forward", "Naprijed";
    CmdPrint = "Print…", "Ispis…";
    CmdFind = "Find", "Traži";
    CmdGoToPage = "Go to page…", "Idi na stranicu…";
    LinkNotFollowed = "Link not followed", "Poveznica nije slijeđena";
    RefusedLaunch = "This link wants to start a program or open a file with another program. Velor never does that.", "Ova poveznica želi pokrenuti program ili otvoriti datoteku drugim programom. Velor to nikad ne čini.";
    RefusedScript = "This link wants to run a script. Velor never runs scripts of documents.", "Ova poveznica želi pokrenuti skriptu. Velor nikad ne pokreće skripte dokumenata.";
    RefusedFile = "This link points to a file that is not a PDF next to this document, and is not opened.", "Ova poveznica vodi na datoteku koja nije PDF pokraj ovog dokumenta i neće se otvoriti.";
    RefusedMissing = "The destination of this link does not exist in the document.", "Odredište ove poveznice ne postoji u dokumentu.";
    RefusedUnsupported = "This link asks for an action Velor does not perform ({0}).", "Ova poveznica traži radnju koju Velor ne izvodi ({0}).";
    FileMissing = "The file does not exist:", "Datoteka ne postoji:";
    OpenFileTitle = "Open another document", "Otvaranje drugog dokumenta";
    OpenFileQuestion = "Open this PDF document in a new tab?", "Otvoriti ovaj PDF dokument u novoj kartici?";
    // Settings.
    HonourView = "Honour the document's initial view", "Poštuj početni prikaz dokumenta";
    HonourViewHint = "Its first page, zoom, page layout and side panel (the page a document was left on still wins).", "Njegova prva stranica, zumiranje, raspored stranica i bočna ploča (stranica na kojoj je dokument zatvoren i dalje ima prednost).";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}
