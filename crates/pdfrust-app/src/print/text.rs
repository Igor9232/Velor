//! Every user-visible string of printing, in one place, in English and
//! Croatian. Placeholders `{0}`, `{1}` are replaced whole; no sentence is
//! built from fragments.

use crate::l10n::{plurals, texts};

pub const SHORTCUT: &str = "Ctrl+P";

texts! { pub enum T {
    MenuPrint = "Print…", "Ispis…";

    // The options dialog shown before the system print dialog.
    DialogTitle = "Print", "Ispis";
    Scaling = "Page size", "Veličina stranice";
    ScaleFit = "Fit to page", "Prilagodi stranici";
    ScaleActual = "Actual size", "Stvarna veličina";
    ScaleShrink = "Shrink oversized pages", "Smanji prevelike stranice";
    ScaleCustom = "Custom scale", "Prilagođeno mjerilo";
    Percent = "%", "%";
    Mm = "mm", "mm";
    Pages = "Pages", "Stranice";
    SetAll = "All pages", "Sve stranice";
    SetOdd = "Odd pages only", "Samo neparne stranice";
    SetEven = "Even pages only", "Samo parne stranice";
    Reverse = "Reverse order", "Obrnutim redoslijedom";
    CurrentView = "Current view only", "Samo trenutačni prikaz";
    Layout = "Layout", "Raspored";
    LayoutSingle = "One page per sheet", "Jedna stranica po listu";
    LayoutNUp = "Several pages per sheet", "Više stranica po listu";
    LayoutBooklet = "Booklet", "Knjižica";
    LayoutPoster = "Poster over several sheets", "Plakat na više listova";
    PerSheet = "Pages per sheet", "Stranica po listu";
    Order = "Order", "Redoslijed";
    OrderHorizontal = "Across", "Vodoravno";
    OrderHorizontalReversed = "Across, from the right", "Vodoravno, zdesna";
    OrderVertical = "Down", "Okomito";
    OrderVerticalReversed = "Down, from the right", "Okomito, zdesna";
    Borders = "Page borders", "Rubovi stranica";
    SidesBoth = "Both sides", "Obje strane";
    SidesFront = "Front sides only", "Samo prednje strane";
    SidesBack = "Back sides only", "Samo stražnje strane";
    PosterScale = "Poster size", "Veličina plakata";
    Overlap = "Overlap", "Preklapanje";
    Colour = "Colour", "Boja";
    Grayscale = "Print in grayscale", "Ispis u nijansama sive";
    PureBlack = "Print black as pure black", "Crnu ispiši kao čistu crnu";
    HighQuality = "Print at the printer's full resolution", "Ispis u punoj razlučivosti pisača";
    Output = "Output", "Izlaz";
    OutputAutomatic = "Automatic (vector where possible)", "Automatski (vektorski gdje je moguće)";
    OutputImage = "Image (most compatible)", "Slika (najkompatibilnije)";
    OutputAutomaticNote = "Text and shapes are sent as drawing commands: smaller jobs, sharp output, searchable text in PDF printers. Parts that use transparency, gradients or patterns are sent as images.",
        "Tekst i oblici šalju se kao naredbe crtanja: manji ispisni poslovi, oštar ispis i pretraživ tekst kod PDF pisača. Dijelovi s prozirnošću, prijelazima boja ili uzorcima šalju se kao slike.";
    // {0}: megabytes.
    SpoolEstimate = "About {0} MB per page is sent to the printer.", "Na pisač se šalje oko {0} MB po stranici.";

    // Pages that could not be printed as vector output ({0}: page number).
    FallbackTransparency = "Page {0} uses transparency and was printed as an image.", "Stranica {0} sadrži prozirnost pa je ispisana kao slika.";
    FallbackBlend = "Page {0} uses blend modes and was printed as an image.", "Stranica {0} sadrži načine stapanja pa je ispisana kao slika.";
    FallbackMask = "Page {0} uses soft masks and was printed as an image.", "Stranica {0} sadrži meke maske pa je ispisana kao slika.";
    FallbackGradient = "Page {0} uses gradients and was printed as an image.", "Stranica {0} sadrži prijelaze boja pa je ispisana kao slika.";
    FallbackPattern = "Page {0} uses patterns and was printed as an image.", "Stranica {0} sadrži uzorke pa je ispisana kao slika.";
    FallbackImages = "Page {0} has transparent or smoothed images and was printed as an image.", "Stranica {0} sadrži prozirne ili zaglađene slike pa je ispisana kao slika.";
    FallbackSmallText = "Page {0} has text too small for the printer's resolution and was printed as an image.", "Stranica {0} sadrži tekst presitan za razlučivost pisača pa je ispisana kao slika.";
    FallbackComplex = "Page {0} is too complex for vector output and was printed as an image.", "Stranica {0} presložena je za vektorski ispis pa je ispisana kao slika.";
    FallbackParts = "Parts of page {0} (transparency, gradients, patterns or very small text) were printed as images.", "Dijelovi stranice {0} (prozirnost, prijelazi boja, uzorci ili vrlo sitan tekst) ispisani su kao slike.";
    Annots = "Comments and forms", "Komentari i obrasci";
    AnnotDoc = "Document", "Dokument";
    AnnotMarkups = "Document and markups", "Dokument i oznake";
    AnnotForms = "Form fields only", "Samo polja obrasca";
    Preview = "Preview", "Pregled";
    SheetOf = "Sheet {0} of {1}", "List {0} od {1}";
    PreviewWorking = "Preparing the preview…", "Pripremam pregled…";
    PreviewPaper = "Shown on the paper of {0}.", "Prikazano na papiru pisača {0}.";
    PreviewA4 = "Shown on A4 paper.", "Prikazano na papiru A4.";
    PreviewDefault = "Shown on the default printer's paper.", "Prikazano na papiru zadanog pisača.";
    Previous = "Previous", "Prethodni";
    Next = "Next", "Sljedeći";

    // While the system print dialog is open.
    ChooseTitle = "Choose a printer", "Odaberite pisač";
    ChooseBody = "Choose the printer, copies and pages in the Print window.", "U prozoru Ispis odaberite pisač, broj kopija i stranice.";
    ShowWindow = "Show the Print window", "Prikaži prozor Ispis";

    // Closing the window while a job runs.
    CloseTitle = "Printing is in progress", "Ispis je u tijeku";
    CloseBody = "Closing now cancels the print job.", "Zatvaranjem prozora ispis će se prekinuti.";
    KeepPrinting = "Keep printing", "Nastavi ispis";
    CancelAndClose = "Cancel printing and close", "Prekini ispis i zatvori";
    AutoRotate = "Rotate pages to match the paper", "Zakreni stranice prema papiru";
    Centre = "Centre on the paper", "Centriraj na papiru";
    Note = "Printer, copies and the page range are chosen in the next window.", "Pisač, broj kopija i raspon stranica odabiru se u sljedećem prozoru.";
    Cancel = "Cancel", "Odustani";
    Continue = "Print…", "Ispiši…";
    Close = "Close", "Zatvori";

    // Progress and outcome (the small panel while printing).
    Preparing = "Preparing to print…", "Pripremam ispis…";
    PrintingPage = "Printing page {0} of {1}…", "Ispisujem stranicu {0} od {1}…";
    Finishing = "Finishing…", "Dovršavam…";
    Cancelling = "Cancelling…", "Prekidam…";
    Cancelled = "Printing cancelled.", "Ispis je prekinut.";
    Failed = "Printing failed", "Ispis nije uspio";

    // Errors.
    ErrNoPrinter = "No printer is installed.", "Nijedan pisač nije instaliran.";
    ErrDialog = "The print dialog could not be shown (error {0}).", "Dijaloški okvir za ispis nije moguće prikazati (pogreška {0}).";
    ErrOpenPrinter = "The printer {0} could not be opened. It may be offline or its driver missing.", "Pisač {0} nije moguće otvoriti. Možda nije povezan ili nema upravljački program.";
    ErrPrinterRefused = "The printer {0} did not accept the document (error {1}). It may be offline or out of paper.", "Pisač {0} nije prihvatio dokument (pogreška {1}). Možda nije povezan ili je ostao bez papira.";
    ErrNoPaper = "The printer reports no printable area.", "Pisač ne javlja područje ispisa.";
    ErrPage = "Page {0} could not be read: {1}", "Stranicu {0} nije moguće pročitati: {1}";
    ErrNoPages = "There are no pages to print.", "Nema stranica za ispis.";
    ErrBadRange = "\u{201C}{0}\u{201D} is not a page range. Use for example 1-3, 7.", "„{0}“ nije raspon stranica. Upišite na primjer 1-3, 7.";
    ErrUnsupported = "Printing is only available on Windows.", "Ispis je dostupan samo u sustavu Windows.";
    ErrInternal = "Printing stopped because of an internal error (details are in the log).", "Ispis je zaustavljen zbog interne pogreške (pojedinosti su u zapisniku).";
    ErrDrawing = "The printer did not accept a drawing command ({0}). Try printing with Output: Image.", "Pisač nije prihvatio naredbu crtanja ({0}). Pokušajte ispis s izlazom Slika.";
} }

plurals! { pub enum N {
    // {0}: sheets, {1}: printer.
    Done = ["Sent {0} page to {1}.", "Sent {0} pages to {1}."],
        ["Na pisač {1} poslana je {0} stranica.", "Na pisač {1} poslane su {0} stranice.", "Na pisač {1} poslano je {0} stranica."];
    // {0}: the document's page count, {1}: the page asked for.
    NoSuchPage = ["There is no page {1}; the document has {0} page.", "There is no page {1}; the document has {0} pages."],
        ["Stranica {1} ne postoji; dokument ima {0} stranicu.", "Stranica {1} ne postoji; dokument ima {0} stranice.", "Stranica {1} ne postoji; dokument ima {0} stranica."];
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
    crate::l10n::tests::check_plurals::<N>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::l10n::{set_lang, Lang, Plural, Text};

    #[test]
    fn counted_sentences_read_naturally() {
        check_texts();
        assert_eq!(N::Done.count(1, &[&"HP"]), "Sent 1 page to HP.");
        assert_eq!(N::Done.count(3, &[&"HP"]), "Sent 3 pages to HP.");
        set_lang(Lang::Hr);
        assert_eq!(N::Done.count(3, &[&"HP"]), "Na pisač HP poslane su 3 stranice.");
        assert_eq!(N::Done.count(5, &[&"HP"]), "Na pisač HP poslano je 5 stranica.");
        assert_eq!(N::NoSuchPage.count(21, &[&30]), "Stranica 30 ne postoji; dokument ima 21 stranicu.");
        assert_eq!(T::ErrBadRange.fill(&[&"x"]), "„x“ nije raspon stranica. Upišite na primjer 1-3, 7.");
        set_lang(Lang::En);
    }
}
