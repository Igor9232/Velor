//! Print production tools in the reader: page boxes, measuring, output
//! preview (separations, overprint, ink coverage) and a document
//! information dialog for print shops. Reached through the main menu
//! ("Print production"); while a tool is on, a slim panel floats in the top
//! left corner of the page area.
//!
//! Everything is off by default and costs nothing then: no work per frame
//! beyond a few `bool` checks, no thread, no GPU resource. Box outlines and
//! the measuring rectangle are overlay quads (`overlay.rs`), the measuring
//! line and the output preview image are drawn by `gpu.rs`, all inside the
//! main render pass without egui. The output preview renders on its own
//! thread (`worker.rs`), only for the pages in view, once the view rests.

mod fixups;
mod gpu;
mod inspect;
pub mod measure;
mod preflight;
mod prefs;
mod proof;
mod rulers;
mod worker;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::Ordering;
use std::time::Instant;

use egui::{Align, Align2, Color32, CornerRadius, Frame, Id, Layout, Margin, RichText, Sense, Stroke, Vec2};
use pdfrust_core::kurbo::{Affine, Point, Rect};
use pdfrust_core::{DocLayout, Rotation, ViewState, wgpu};
use pdfrust_scene::Document;
use pdfrust_scene::prepress::{
    BoxKind, HitObject, MarkOptions, MeasureContext, Notes, PageBoxes, PreflightProfile, PrintInfo, ProofIntent, SepRequest, Separations,
    Severity, SnapIndex, SnapKind, LOW_PPI,
};

use crate::overlay::Quad;
use crate::l10n::{texts, Text};
use crate::theme::{ACCENT, DANGER, GOOD, POPUP_BG, POPUP_EDGE, TEXT, TEXT_DIM, WARN};
use fixups::FixKind;
use inspect::InspectWorker;
use measure::{Measurement, Mode, PointPath};
use preflight::{PreflightJob, Subject};
use prefs::RulerUnit;
use proof::{ProofState, Source};
use rulers::{AxisMap, Guide};
use worker::{InfoJob, Look, Outcome, SepWorker, Wake};

// ------------------------------------------------------------------ strings
// Every text the tools show, in one place, in English and Croatian.
texts! { pub enum T {
    Menu = "Print production", "Priprema za tisak";
    Boxes = "Page boxes", "Okviri stranice";
    Measure = "Measure", "Mjerenje";
    Preview = "Output preview", "Pregled izlaza";
    Info = "Print production info…", "Podaci za tisak…";
    CloseTools = "Close print production tools", "Zatvori alate pripreme za tisak";
    Close = "Close", "Zatvori";
    BoxMedia = "Media", "Media (format medija)";
    BoxCrop = "Crop", "Crop (vidljivo)";
    BoxBleed = "Bleed", "Bleed (napust)";
    BoxTrim = "Trim (final size)", "Trim (gotovi format)";
    BoxArt = "Art", "Art (sadržaj)";
    FinalSize = "Final size (Trim)", "Gotovi format (Trim)";
    Bleed = "Bleed", "Bleed (napust)";
    // {0}..{3}: left, top, right, bottom in millimetres.
    BleedSides = "left {0} · top {1} · right {2} · bottom {3} mm", "lijevo {0} · gore {1} · desno {2} · dolje {3} mm";
    NoBleed = "none", "nema";
    NoBleedHint = "No bleed: colour running to the edge can leave a white line after trimming.", "Nema napusta: boja do ruba nakon rezanja može ostaviti bijelu crtu.";
    TrimUnset = "No TrimBox: the final size is the CropBox.", "Nema TrimBoxa: gotovi format je CropBox.";
    BleedUnset = "No BleedBox: the bleed is the CropBox.", "Nema BleedBoxa: napust je CropBox.";
    IChecks = "Checks", "Provjera";
    IDocument = "Document", "Dokument";
    IAllGood = "No problems found", "Nisu pronađeni problemi";
    IGeometry = "Final size and bleed", "Gotovi format i napust";
    // {0}: page number.
    IPageOne = "page {0}", "stranica {0}";
    // {0}, {1}: first and last page.
    IPageRange = "pages {0}–{1}", "stranice {0}–{1}";
    // {0} × {1}: final size, {2}: the bleed.
    IGeoRow = "{0} × {1} mm, bleed {2}", "{0} × {1} mm, napust {2}";
    // {0}: number of pages.
    WNoBleed = "Pages without bleed: {0}", "Stranica bez napusta: {0}";
    WTrimUnset = "Pages without a TrimBox: {0}", "Stranica bez TrimBoxa: {0}";
    WNoIntent = "No PDF/X output intent (not PDF/X)", "Nema izlazne namjene PDF/X (nije PDF/X)";
    // {0}: the colour spaces.
    WGroupRgb = "Transparency blends in RGB: {0}", "Prozirnost se stapa u RGB-u: {0}";
    IGroupSpaces = "Transparency blending spaces", "Prostori stapanja prozirnosti";
    WFonts = "Fonts not embedded: {0}", "Neugrađenih fontova: {0}";
    // {0}: images, {1}: the limit.
    WLowRes = "Images below {1} ppi: {0}", "Slika ispod {1} ppi: {0}";
    WRgb = "RGB colour is used (convert to CMYK for print)", "Korištene su RGB boje (za tisak pretvoriti u CMYK)";
    // {0}, {1}: width and height.
    BoxSize = "{0} × {1} mm", "{0} × {1} mm";
    BoxDefault = "not set, same as CropBox", "nije zadan, jednak vidljivom okviru (CropBox)";
    MediaDefault = "not set, same as MediaBox", "nije zadan, jednak formatu medija (MediaBox)";
    BoxOutside = "partly outside the shown page (CropBox)", "djelomično izvan prikazane stranice (CropBox)";
    UserUnit = "UserUnit {0}: sizes are scaled", "UserUnit {0}: veličine su skalirane";
    Line = "Line", "Linija";
    Rect = "Rectangle", "Pravokutnik";
    Snap = "Snap to page boxes", "Prianjaj uz okvire stranice";
    MeasureHint = "Drag on the page to measure.", "Za mjerenje povucite po stranici.";
    Length = "Length", "Duljina";
    Width = "Width", "Širina";
    Height = "Height", "Visina";
    Angle = "Angle", "Kut";
    Clear = "Clear", "Očisti";
    Mm = "{0} mm", "{0} mm";
    PtIn = "{0} pt   {1} in", "{0} pt   {1} in";
    Deg = "{0}°", "{0}°";
    Plates = "Plates", "Separacije";
    Gray = "Single plate in black", "Pojedinačna separacija u crnoj";
    Tac = "Mark ink coverage above", "Označi pokrivenost bojom iznad";
    Percent = "%", "%";
    Rendering = "Rendering…", "Iscrtavam…";
    Pointer = "Under the pointer", "Ispod pokazivača";
    Total = "Total", "Ukupno";
    MaxTac = "Highest coverage in view: {0} %", "Najveća pokrivenost u prikazu: {0} %";
    // {0}: percent, {1}: page number.
    MaxTacPage = "Highest coverage, page {1}: {0} %", "Najveća pokrivenost, stranica {1}: {0} %";
    // {0}: the reason.
    RenderFailed = "The preview could not be rendered: {0}", "Pregled nije moguće iscrtati: {0}";
    Retry = "Try again", "Pokušaj ponovno";
    ProcessSpot = "spot", "spot boja";
    Cyan = "Cyan", "Cijan";
    Magenta = "Magenta", "Magenta";
    Yellow = "Yellow", "Žuta";
    Black = "Black", "Crna";
    NoImmediates = "This graphics adapter cannot show the preview.", "Ovaj grafički adapter ne može prikazati pregled.";
    Approx = "Approximations:", "Prikazano približno:";
    NRgb = "RGB and Lab colours converted to CMYK by a generic formula (no usable output intent profile)", "RGB i Lab boje pretvorene su u CMYK općom formulom (nema upotrebljivog profila izlazne namjene)";
    NRgbProfile = "RGB and Lab colours converted to CMYK with the output intent profile", "RGB i Lab boje pretvorene su u CMYK profilom izlazne namjene";
    NKnockout = "knockout groups composited as normal groups", "grupe s izbijanjem (knockout) stopljene su kao obične grupe";
    NSoftmask = "deeply nested soft masks ignored", "duboko ugniježđene meke maske su zanemarene";
    NBlend = "Hue, Saturation, Color and Luminosity blend modes drawn as Normal", "načini stapanja Hue, Saturation, Color i Luminosity iscrtani su kao Normal";
    NReduced = "large images at reduced resolution", "velike slike prikazane su u smanjenoj razlučivosti";
    NMissing = "some images could not be read", "neke slike nije moguće pročitati";
    NTiling = "pattern drawn only in part", "uzorak je iscrtan samo djelomično";
    NStencil = "pattern-filled image masks not shown", "maske slika ispunjene uzorkom nisu prikazane";
    ITitle = "Print production info", "Podaci za tisak";
    IWait = "Reading the document…", "Čitam dokument…";
    IGathering = "Reading page {0} of {1}…", "Čitam stranicu {0} od {1}…";
    IVersion = "PDF version", "Verzija PDF-a";
    IPdfx = "PDF/X", "PDF/X";
    INotPdfx = "not PDF/X", "nije PDF/X";
    ITrapped = "Trapped", "Trapping";
    IIntents = "Output intents", "Izlazne namjene";
    INone = "none", "nema";
    IProfile = "ICC profile", "ICC profil";
    INoProfile = "no embedded profile", "nema ugrađenog profila";
    IFonts = "Fonts", "Fontovi";
    // {0}: fonts, {1}: of them not embedded.
    IFontsSummary = "{0} in total, {1} not embedded", "ukupno {0}, neugrađenih: {1}";
    IEmbedded = "embedded", "ugrađen";
    IEmbeddedSubset = "embedded subset", "ugrađen podskup";
    INotEmbedded = "not embedded", "nije ugrađen";
    IImages = "Images", "Slike";
    // {0}: images, {1}: of them below {2} ppi.
    IImagesSummary = "{0} placed, {1} below {2} ppi", "postavljenih: {0}, ispod {2} ppi: {1}";
    // {0}: page, {1} × {2}: pixels, {3} × {4}: millimetres.
    IImageRow = "page {0}: {1} × {2} px, {3} × {4} mm", "stranica {0}: {1} × {2} px, {3} × {4} mm";
    IPpi = "{0} ppi", "{0} ppi";
    IMore = "(more not listed)", "(ostale nisu navedene)";
    ISpaces = "Colour spaces", "Prostori boja";
    ISpots = "Spot colours", "Spot boje";
    IPreflightLink = "The checks for print are in Preflight.", "Provjere za tisak nalaze se u alatu Provjera.";
    IOpenPreflight = "Open preflight", "Otvori provjeru";
    // ---- menu
    Inspect = "Inspect objects", "Pregled objekata";
    Rulers = "Rulers and guides", "Ravnala i vodilice";
    Preflight = "Preflight and fixups", "Provjera i ispravci";
    // ---- soft proof
    Simulate = "Simulate", "Simuliraj";
    SimOff = "Off (plates only)", "Isključeno (samo separacije)";
    SimIntent = "Output intent", "Izlazna namjena";
    SimFile = "Profile file…", "Datoteka profila…";
    SimSuggested = "Profiles on this computer", "Profili na ovom računalu";
    SimRecent = "Recent profiles", "Nedavni profili";
    SimLoading = "Reading the profile…", "Čitam profil…";
    SimNoIntent = "The document has no usable output intent profile.", "Dokument nema upotrebljiv profil izlazne namjene.";
    // {0}: the reason.
    SimError = "The profile cannot be used: {0}", "Profil nije moguće koristiti: {0}";
    ProofTitle = "Choose a CMYK output profile", "Odaberite CMYK izlazni profil";
    IccFilter = "ICC profiles", "ICC profili";
    RenderIntent = "Rendering intent", "Namjera prikaza";
    IntentPerceptual = "Perceptual", "Perceptivna";
    IntentRelative = "Relative colorimetric", "Relativna kolorimetrijska";
    IntentSaturation = "Saturation", "Zasićenje";
    IntentAbsolute = "Absolute colorimetric", "Apsolutna kolorimetrijska";
    Bpc = "Black point compensation", "Kompenzacija crne točke";
    PaperWhite = "Simulate paper white", "Simuliraj bjelinu papira";
    BlackInk = "Simulate black ink", "Simuliraj crnu boju";
    GamutWarn = "Mark colours out of gamut", "Označi boje izvan gamuta";
    SpotOog = "out of gamut", "izvan gamuta";
    // ---- inspector
    InspectHint = "Click on the page to list what is painted there (or hold Shift and point).", "Kliknite na stranicu za popis onoga što je ondje iscrtano (ili držite Shift i pokažite).";
    InspectNothing = "Nothing is painted here.", "Ovdje ništa nije iscrtano.";
    InspectReading = "Reading the page…", "Čitam stranicu…";
    // {0}: the reason.
    InspectFailed = "The page could not be read: {0}", "Stranicu nije moguće pročitati: {0}";
    // {0}: page, {1}, {2}: position in millimetres.
    InspectAt = "Page {0} at {1}, {2} mm", "Stranica {0}, položaj {1}, {2} mm";
    KText = "Text", "Tekst";
    KFill = "Fill", "Ispuna";
    KStroke = "Stroke", "Obrub";
    KImage = "Image", "Slika";
    KImageMask = "Image mask", "Maska slike";
    KShading = "Shading", "Preljev";
    KPattern = "Pattern", "Uzorak";
    KForm = "Group", "Grupa";
    KAnnotation = "Annotation", "Bilješka";
    DText = "Text", "Tekst";
    DFill = "Fill", "Ispuna";
    DStroke = "Stroke", "Obrub";
    DLineWidth = "Line width", "Debljina linije";
    DOverprint = "Overprint", "Pretisak";
    DOn = "on", "uključen";
    DOff = "off", "isključen";
    DEffective = "effective", "djeluje";
    DNoEffect = "no effect", "bez učinka";
    DBlend = "Blending", "Stapanje";
    DSoftMask = "Soft mask", "Meka maska";
    DYes = "yes", "da";
    DFont = "Font", "Font";
    DImage = "Image", "Slika";
    // {0} × {1}: pixels.
    DPixels = "{0} × {1} px", "{0} × {1} px";
    DPpi = "Effective resolution", "Efektivna razlučivost";
    DLayer = "Layer", "Sloj";
    DGroup = "Group", "Grupa";
    DIsolated = "isolated", "izolirana";
    DKnockout = "knockout", "izbijanje";
    // {0}: the colour space.
    DShading = "shading in {0}", "preljev u {0}";
    DTiling = "tiling pattern", "popločani uzorak";
    DBounds = "Bounds", "Okvir";
    // {0}, {1}: position, {2} × {3}: size, millimetres.
    DBox = "{0}, {1} mm, {2} × {3} mm", "{0}, {1} mm, {2} × {3} mm";
    DApprox = "approximate", "približno";
    CopyDetails = "Copy details", "Kopiraj pojedinosti";
    // ---- measuring
    Perimeter = "Path", "Putanja";
    AreaTool = "Area", "Površina";
    AngleTool = "Angle", "Kut";
    PathLength = "Length", "Duljina";
    PathArea = "Area", "Površina";
    PolyHint = "Click the points; double-click or Enter finishes, Esc cancels.", "Kliknite točke; dvoklik ili Enter završava, Esc odustaje.";
    AngleHint = "Click three points, the vertex second.", "Kliknite tri točke; druga je vrh kuta.";
    Finish = "Finish", "Završi";
    SnapGeometry = "Snap to objects", "Prianjaj uz objekte";
    // {0}: the scale of the drawing (as the file states it).
    Calibrated = "Calibrated: {0}", "Kalibrirano: {0}";
    // {0}: the value in the drawing's units.
    InDrawing = "In the drawing: {0}", "U crtežu: {0}";
    Copy = "Copy", "Kopiraj";
    // {0}: number of points.
    Points = "Points: {0}", "Točaka: {0}";
    Mm2 = "{0} mm²", "{0} mm²";
    SEnd = "Snapped to an end point", "Prianja uz krajnju točku";
    SMid = "Snapped to a midpoint", "Prianja uz polovište";
    SInter = "Snapped to an intersection", "Prianja uz sjecište";
    // {0}: the box.
    SCorner = "Snapped to a corner of {0}", "Prianja uz kut okvira {0}";
    SEdge = "Snapped to the edge of {0}", "Prianja uz rub okvira {0}";
    SPath = "Snapped to a path", "Prianja uz putanju";
    SGuide = "Snapped to a guide", "Prianja uz vodilicu";
    // ---- rulers
    RulerUnit = "Unit", "Jedinica";
    GuidesHint = "Drag from a ruler to add a guide; drag a guide back onto a ruler to remove it.", "Povucite s ravnala za novu vodilicu; vodilicu vratite na ravnalo da je uklonite.";
    ClearGuides = "Remove guides", "Ukloni vodilice";
    // {0}: number of guides.
    GuidesCount = "Guides: {0}", "Vodilica: {0}";
    // ---- preflight
    PfProfile = "Profile", "Profil";
    PfLoad = "Load…", "Učitaj…";
    PfSave = "Save…", "Spremi…";
    PfRun = "Run preflight", "Pokreni provjeru";
    PfCancel = "Cancel", "Odustani";
    // {0}: page, {1}: pages.
    PfProgress = "Checking page {0} of {1}…", "Provjeravam stranicu {0} od {1}…";
    PfPassed = "Passed: no errors", "Prošlo: nema pogrešaka";
    PfNotPassed = "Not passed", "Nije prošlo";
    // {0} errors, {1} warnings, {2} notes.
    PfSummary = "{0} errors · {1} warnings · {2} notes", "pogrešaka {0} · upozorenja {1} · napomena {2}";
    // {0} of {1} pages.
    PfCancelled = "Cancelled after {0} of {1} pages", "Prekinuto nakon {0} od {1} stranica";
    PfCopy = "Copy report", "Kopiraj izvješće";
    PfSaveReport = "Save report…", "Spremi izvješće…";
    PfDocument = "document", "dokument";
    // {0}: page number.
    PfPage = "p. {0}", "str. {0}";
    // {0}: file name.
    PfResultOf = "Result for {0}", "Rezultat za {0}";
    // {0}: the reason.
    PfFileFailed = "The file could not be used: {0}", "Datoteku nije moguće koristiti: {0}";
    PfFilter = "Preflight profiles", "Profili provjere";
    PfReportFilter = "Text", "Tekst";
    PfSaveTitle = "Save the preflight", "Spremi provjeru";
    PfLoadTitle = "Load a preflight profile", "Učitaj profil provjere";
    SevError = "Errors", "Pogreške";
    SevWarning = "Warnings", "Upozorenja";
    SevInfo = "Notes", "Napomene";
    CImageResolution = "Image resolution", "Razlučivost slika";
    CColorSpace = "Colour space", "Prostor boja";
    CIccBased = "ICC-based colour", "ICC boje";
    CSpotCount = "Number of spot colours", "Broj spot boja";
    CSpotNames = "Spot colour names", "Nazivi spot boja";
    CTotalInk = "Total ink coverage", "Ukupna pokrivenost bojom";
    CWhiteOverprint = "White overprint", "Bijeli pretisak";
    CBlackTextOverprint = "Black text overprint", "Pretisak crnog teksta";
    CRichBlackText = "Rich black text", "Tekst u višebojnoj crnoj";
    CHairline = "Hairlines", "Pretanke linije";
    CFontNotEmbedded = "Fonts not embedded", "Neugrađeni fontovi";
    CType3Font = "Type 3 fonts", "Fontovi tipa 3";
    CTransparency = "Transparency", "Prozirnost";
    CTrimBox = "TrimBox", "TrimBox (gotovi format)";
    CBleed = "Bleed", "Napust";
    CTrimOutsideMedia = "TrimBox outside the MediaBox", "TrimBox izvan MediaBoxa";
    COutputIntent = "Output intent", "Izlazna namjena";
    CAnnotations = "Annotations", "Bilješke";
    CFormFields = "Form fields", "Polja obrasca";
    CJavaScript = "JavaScript", "JavaScript";
    CEmbeddedFiles = "Embedded files", "Ugrađene datoteke";
    CLayers = "Layers", "Slojevi";
    CPageSize = "Page size", "Veličina stranice";
    // ---- fixups
    FxHeading = "Fixups", "Ispravci";
    FxRgb = "Convert RGB to CMYK", "Pretvori RGB u CMYK";
    FxSpot = "Spot colours to process", "Spot boje u procesne";
    FxBlack = "Overprint black text", "Pretisak crnog teksta";
    FxWhite = "Remove white overprint", "Ukloni bijeli pretisak";
    FxMarks = "Add crop and bleed marks", "Dodaj oznake reza i napusta";
    FxWith = "Convert with", "Pretvori s";
    FxWithIntent = "Output intent (or generic)", "Izlazna namjena (ili općenito)";
    // {0}: the profile.
    FxWithProof = "Simulated profile: {0}", "Simulirani profil: {0}";
    FxSpots = "Spot colours to convert", "Spot boje za pretvorbu";
    FxNoSpots = "No spot colours were found.", "Nisu pronađene spot boje.";
    FxReadingSpots = "Looking for spot colours…", "Tražim spot boje…";
    FxCrop = "Crop marks", "Oznake reza";
    FxBleedMarks = "Bleed marks", "Oznake napusta";
    FxLength = "Length", "Duljina";
    FxOffset = "Offset", "Odmak";
    FxLine = "Line width", "Debljina linije";
    FxApply = "Write a fixed copy…", "Spremi ispravljenu kopiju…";
    FxNeedFile = "Fixups need the document saved as a file.", "Za ispravke dokument mora biti spremljen kao datoteka.";
    // {0} changes, {1} pages, {2} forms, {3} patterns, {4} appearances.
    FxChanges = "{0} changes: {1} pages, {2} forms, {3} patterns, {4} appearances", "promjena {0}: stranica {1}, obrazaca {2}, uzoraka {3}, izgleda bilješki {4}";
    FxNoChanges = "Nothing needed changing.", "Ništa nije trebalo mijenjati.";
    FxPreflightOfResult = "The result is checked with the chosen preflight profile.", "Rezultat se provjerava odabranim profilom provjere.";
} }

/// A number as Rust prints it, with the decimal separator of the interface
/// language.
fn decimal(s: String) -> String {
    if crate::l10n::lang() == crate::l10n::Lang::Hr { s.replace('.', ",") } else { s }
}

/// Names of the page boxes (Media, Crop, Bleed, Trim, Art) in the interface
/// language; the PDF names are the tooltips.
const BOX_TEXTS: [T; 5] = [T::BoxMedia, T::BoxCrop, T::BoxBleed, T::BoxTrim, T::BoxArt];
const BOX_PDF_NAMES: [&str; 5] = ["MediaBox", "CropBox", "BleedBox", "TrimBox", "ArtBox"];
/// Cyan, Magenta, Yellow, Black.
const PROCESS_TEXTS: [T; 4] = [T::Cyan, T::Magenta, T::Yellow, T::Black];

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// What the main menu shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MenuState {
    pub boxes: bool,
    pub measure: bool,
    pub preview: bool,
    pub inspect: bool,
    pub rulers: bool,
    pub preflight: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ToggleBoxes,
    ToggleMeasure,
    TogglePreview,
    OpenInfo,
    ToggleInspect,
    ToggleRulers,
    TogglePreflight,
}

fn menu_item(ui: &mut egui::Ui, label: &str, checked: bool) -> bool {
    crate::ui::menu_item(ui, label, "", checked)
}

/// The "Print production" submenu.
pub fn menu(ui: &mut egui::Ui, state: &MenuState, actions: &mut Vec<crate::ui::UiAction>) {
    ui.set_min_width(220.0);
    if menu_item(ui, T::Boxes.get(), state.boxes) {
        actions.push(crate::ui::UiAction::Prepress(Action::ToggleBoxes));
    }
    if menu_item(ui, T::Measure.get(), state.measure) {
        actions.push(crate::ui::UiAction::Prepress(Action::ToggleMeasure));
    }
    if menu_item(ui, T::Preview.get(), state.preview) {
        actions.push(crate::ui::UiAction::Prepress(Action::TogglePreview));
    }
    if menu_item(ui, T::Inspect.get(), state.inspect) {
        actions.push(crate::ui::UiAction::Prepress(Action::ToggleInspect));
    }
    if menu_item(ui, T::Rulers.get(), state.rulers) {
        actions.push(crate::ui::UiAction::Prepress(Action::ToggleRulers));
    }
    if menu_item(ui, T::Preflight.get(), state.preflight) {
        actions.push(crate::ui::UiAction::Prepress(Action::TogglePreflight));
    }
    ui.separator();
    if menu_item(ui, T::Info.get(), false) {
        actions.push(crate::ui::UiAction::Prepress(Action::OpenInfo));
    }
}

/// Outline colours of the boxes (Media, Crop, Bleed, Trim, Art).
const BOX_COLORS: [Color32; 5] = [
    Color32::from_rgb(160, 160, 168),
    Color32::from_rgb(245, 158, 11),
    Color32::from_rgb(59, 130, 246),
    Color32::from_rgb(34, 197, 94),
    Color32::from_rgb(239, 68, 68),
];
const MEASURE_COLOR: Color32 = Color32::from_rgb(236, 72, 153);
const GUIDE_COLOR: Color32 = Color32::from_rgb(6, 182, 212);
const SNAP_COLOR: Color32 = Color32::from_rgb(250, 204, 21);
const INSPECT_COLOR: Color32 = Color32::from_rgb(99, 102, 241);
const FINDING_COLOR: Color32 = Color32::from_rgb(239, 68, 68);

/// Coordinate `axis` (0: x, 1: y) of `p`.
fn coord(p: Point, axis: usize) -> f64 {
    if axis == 0 { p.x } else { p.y }
}

/// A line of the measure tools (target pixels): drawn by `gpu.rs`, or,
/// without immediates, as a dotted line of overlay quads inside `clip`.
#[allow(clippy::too_many_arguments)]
fn push_line(lines: &mut Vec<gpu::Line>, quads: &mut Vec<Quad>, a: Point, b: Point, color: [f32; 4], width: f32, dots: bool, clip: Rect) {
    if !dots {
        lines.push(gpu::Line { a: [a.x as f32, a.y as f32], b: [b.x as f32, b.y as f32], color, width });
        return;
    }
    let w = (width as f64).max(1.0);
    let len = (b - a).hypot();
    let n = ((len / (2.0 * w)).ceil() as usize).clamp(1, 4000);
    for i in 0..=n {
        let p = a.lerp(b, i as f64 / n as f64);
        if clip.contains(p) {
            let h = w * 0.5;
            quads.push(Quad { rect: [(p.x - h) as f32, (p.y - h) as f32, (p.x + h) as f32, (p.y + h) as f32], color, radius: 0.0 });
        }
    }
}
/// Pixels of a preview render at most.
const PREVIEW_MAX_PIXELS: u64 = 4 << 20;
/// The tools panel's distance from the page area's edges, and its inner
/// margin (points).
const PANEL_GAP: f32 = 12.0;
const PANEL_MARGIN: f32 = 14.0;

/// The tools panel's content width and the most its scrolled body may be
/// tall, in page `area` (`inset`: the rulers). `wide`: inspector or
/// preflight, whose rows are long. The panel keeps [`PANEL_GAP`] to the
/// area's edges unless the area is very small.
fn panel_size(area: egui::Rect, inset: f32, wide: bool) -> (f32, f32) {
    let chrome = 2.0 * (PANEL_GAP + PANEL_MARGIN);
    let width: f32 = if wide { 440.0 } else { 380.0 };
    let width = width.min((area.width() - inset - chrome).max(280.0));
    // The header row: the close button (22) and the spacing below it.
    let body = (area.height() - inset - chrome - 22.0 - 6.0).max(200.0);
    (width, body)
}
/// Default ink coverage limit, percent.
const DEFAULT_TAC: f32 = 300.0;

fn premul(c: Color32) -> [f32; 4] {
    crate::overlay::color(c)
}

/// The preview of one page in view.
struct PageView {
    seps: Arc<Separations>,
    look: Look,
    /// The conversion it was rendered with (another needs a new render).
    output: pdfrust_scene::prepress::OutputSettings,
    rgba: Option<Vec<u8>>,
    image: Option<gpu::Image>,
}

/// A render or compose in flight.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pending {
    id: u64,
    page: usize,
    region: Rect,
    scale: f64,
    compose: bool,
}

pub struct Prepress {
    doc: Option<Arc<Document>>,
    doc_gen: u64,
    wake: Option<Wake>,
    /// Bumped whenever the panel shows something else (for the UI cache).
    change: u64,

    boxes_on: bool,
    box_shown: [bool; 5],
    boxes: HashMap<usize, Option<PageBoxes>>,

    measure_on: bool,
    mode: Mode,
    snap: bool,
    measurement: Option<Measurement>,
    dragging: bool,
    /// A measurement from the command line, applied once the document is in.
    cli_measure: Option<(usize, [f64; 4], Mode)>,

    preview_on: bool,
    shown: Vec<bool>,
    gray: bool,
    tac_on: bool,
    tac_limit: f32,
    tac_text: String,
    /// Show only the plate of this name once the plates are known (CLI).
    solo: Option<String>,
    worker: Option<SepWorker>,
    views: HashMap<usize, PageView>,
    pending: Option<Pending>,
    /// The last render failed: page, region, scale and why (not asked for
    /// again until the view needs another region, or Try again).
    failed: Option<(usize, Rect, f64, String)>,
    /// `max_texture_dimension_2d` of the device (the preview's sides stay
    /// below it).
    max_texture: u32,
    next_id: u64,
    min_id: u64,
    /// Something in view still needs a render.
    outstanding: bool,
    /// The view moves; another frame should look again once it rests.
    want_frame: bool,
    readout: Option<(usize, Vec<f32>)>,
    plates: Vec<pdfrust_scene::prepress::PlateInfo>,
    notes: Notes,

    info_open: bool,
    info: Option<InfoJob>,
    info_seen: usize,

    painters: Option<Option<gpu::Painters>>,
    display_lut: Option<(u32, Vec<u8>)>,
    display_lut_dirty: bool,
    frame_images: Vec<(usize, gpu::ImageDraw)>,
    frame_lines: Vec<gpu::Line>,
    clip: [u32; 4],
    panel_px: Option<[f64; 4]>,
    /// The page in view nearest to its centre (whose boxes the legend lists).
    focus_page: usize,

    // Measuring through points, calibrated, with snapping.
    path: Option<PointPath>,
    /// How to measure where the measurement started (page, context).
    measure_ctx: Option<(usize, MeasureContext)>,
    snap_geometry: bool,
    snap_indices: HashMap<usize, Arc<SnapIndex>>,
    snap_asked: HashSet<usize>,
    /// The last snap: page, point and what it snapped to.
    snap_mark: Option<(usize, Point, SnapLabel)>,
    last_press: Option<(Instant, Point)>,
    /// The view as of the last frame: zoom, pixels per point, document to
    /// screen (physical pixels), the page area (physical pixels).
    zoom: f64,
    ppp: f64,
    to_screen: Affine,
    viewport_px: Rect,

    // The inspector.
    inspect_on: bool,
    iworker: Option<InspectWorker>,
    hit_id: u64,
    hit_pending: Option<u64>,
    hits: Option<(usize, Point, Result<Vec<HitObject>, String>)>,
    selected: Option<usize>,
    /// Shift is held (egui's last modifiers): pointing inspects.
    shift: bool,
    hover_asked: Option<(usize, Point)>,

    // Rulers and guides.
    rulers_on: bool,
    unit: RulerUnit,
    guides: Vec<Guide>,
    guides_by_file: HashMap<PathBuf, Vec<Guide>>,
    guide_drag: Option<GuideDrag>,
    ruler_view: Option<RulerView>,

    // Preflight and fixups.
    preflight_on: bool,
    pf_loaded: Vec<PreflightProfile>,
    pf_choice: usize,
    pf_chosen: bool,
    pf_job: Option<PreflightJob>,
    pf_seen: usize,
    pf_highlight: Option<(usize, Rect)>,
    pf_task: Option<crate::toolkit::Task<PfFile>>,
    pf_message: Option<String>,
    fix: FixUi,

    // Soft proof.
    proof: ProofState,
    plates_oog: Vec<bool>,

    /// The shown file and its password (fixups write from it).
    file: Option<PathBuf>,
    password: Option<crate::password::Secret>,
    goto: Option<usize>,
}

/// What a snap went to (for the marker and the panel).
#[derive(Debug, Clone, Copy, PartialEq)]
enum SnapLabel {
    Kind(SnapKind),
    Guide,
    Boxes,
}

/// A guide being dragged: a new one out of a ruler (`horizontal`: a
/// horizontal line, from the top ruler), or guide `index` on the pages.
#[derive(Debug, Clone, Copy, PartialEq)]
enum GuideDrag {
    New { horizontal: bool, at: Option<egui::Pos2> },
    Move { index: usize, page: usize, remove: bool },
}

/// The rulers' view of the focus page.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RulerView {
    page: usize,
    x: AxisMap,
    y: AxisMap,
    /// The page's ruler origin (TrimBox corner), page space.
    origin: Point,
}

/// A profile or report file read or written from the panel.
enum PfFile {
    Loaded(Result<PreflightProfile, String>),
    Saved(Result<(), String>),
    Cancelled,
}

/// The fixups part of the panel.
struct FixUi {
    open: bool,
    kind: FixKind,
    with_proof: bool,
    intent: ProofIntent,
    spots: Vec<(String, bool)>,
    spots_job: Option<InfoJob>,
    marks: MarkOptions,
    mark_texts: [String; 3],
    flow: Option<crate::toolkit::WriteFlow>,
    report: Arc<Mutex<Option<pdfrust_edit::fixups::FixupReport>>>,
    done: Option<(crate::toolkit::Done, Option<pdfrust_edit::fixups::FixupReport>)>,
}

impl Default for FixUi {
    fn default() -> Self {
        let m = MarkOptions::default();
        let t = |v: f64| crate::toolkit::show_num(v * measure::MM_PER_PT);
        Self {
            open: false,
            kind: FixKind::default(),
            with_proof: false,
            intent: ProofIntent::RelativeColorimetric,
            spots: Vec::new(),
            spots_job: None,
            marks: m,
            mark_texts: [t(m.length), t(m.offset), t(m.line_width)],
            flow: None,
            report: Arc::new(Mutex::new(None)),
            done: None,
        }
    }
}

impl Default for Prepress {
    fn default() -> Self {
        Self::new()
    }
}

impl Prepress {
    pub fn new() -> Self {
        Self {
            doc: None,
            doc_gen: 0,
            wake: None,
            change: 0,
            boxes_on: false,
            box_shown: [true; 5],
            boxes: HashMap::new(),
            measure_on: false,
            mode: Mode::Line,
            snap: true,
            measurement: None,
            dragging: false,
            cli_measure: None,
            preview_on: false,
            shown: Vec::new(),
            gray: true,
            tac_on: false,
            tac_limit: DEFAULT_TAC,
            tac_text: format!("{DEFAULT_TAC:.0}"),
            solo: None,
            worker: None,
            views: HashMap::new(),
            pending: None,
            failed: None,
            max_texture: 8192,
            next_id: 1,
            min_id: 0,
            outstanding: false,
            want_frame: false,
            readout: None,
            plates: Vec::new(),
            notes: Notes::default(),
            info_open: false,
            info: None,
            info_seen: usize::MAX,
            painters: None,
            display_lut: None,
            display_lut_dirty: false,
            frame_images: Vec::new(),
            frame_lines: Vec::new(),
            clip: [0; 4],
            panel_px: None,
            focus_page: 0,
            path: None,
            measure_ctx: None,
            snap_geometry: true,
            snap_indices: HashMap::new(),
            snap_asked: HashSet::new(),
            snap_mark: None,
            last_press: None,
            zoom: 1.0,
            ppp: 1.0,
            to_screen: Affine::IDENTITY,
            viewport_px: Rect::ZERO,
            inspect_on: false,
            iworker: None,
            hit_id: 0,
            hit_pending: None,
            hits: None,
            selected: None,
            shift: false,
            hover_asked: None,
            rulers_on: false,
            // (Read when the rulers are first shown: the settings are
            // read after this is made.)
            unit: RulerUnit::default(),
            guides: Vec::new(),
            guides_by_file: HashMap::new(),
            guide_drag: None,
            ruler_view: None,
            preflight_on: false,
            pf_loaded: Vec::new(),
            pf_choice: 0,
            pf_chosen: false,
            pf_job: None,
            pf_seen: usize::MAX,
            pf_highlight: None,
            pf_task: None,
            pf_message: None,
            fix: FixUi::default(),
            proof: ProofState::default(),
            plates_oog: Vec::new(),
            file: None,
            password: None,
            goto: None,
        }
    }

    pub fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
        self.poll_info();
    }

    /// The shown document changed (`None` while another one opens).
    pub fn set_document(&mut self, doc: Option<Arc<Document>>) {
        self.doc = doc;
        self.doc_gen += 1;
        self.boxes.clear();
        self.measurement = None;
        self.dragging = false;
        self.views.clear();
        self.pending = None;
        self.min_id = self.next_id;
        self.readout = None;
        self.plates.clear();
        self.notes = Notes::default();
        self.info = None;
        self.failed = None;
        if let Some(w) = &self.worker {
            w.cancel();
        }
        self.forget_pages();
        self.path = None;
        self.measure_ctx = None;
        self.plates_oog.clear();
        self.proof.document_changed();
        self.pf_job = None;
        self.pf_highlight = None;
        self.fix.spots.clear();
        self.fix.spots_job = None;
        self.poll_info();
        if let Some((page, r, mode)) = self.cli_measure.filter(|_| self.doc.is_some()) {
            self.cli_measure = None;
            self.measurement = Some(Measurement { page, a: Point::new(r[0], r[1]), b: Point::new(r[2], r[3]), mode });
            self.mode = mode;
        }
        self.change += 1;
    }

    /// The shown document with unsaved edits (annotations, form fields;
    /// `edit_app.rs`): the same pages and boxes, so measurements stay; the
    /// previews and the document information are made again from it.
    pub fn set_edited_document(&mut self, doc: Arc<Document>) {
        if self.doc.is_none() {
            return;
        }
        self.doc = Some(doc);
        self.doc_gen += 1;
        self.views.clear();
        self.pending = None;
        self.min_id = self.next_id;
        self.readout = None;
        self.info = None;
        self.failed = None;
        if let Some(w) = &self.worker {
            w.cancel();
        }
        // What is painted may have changed (annotations are objects too).
        self.forget_pages();
        if self.pf_job.as_ref().is_some_and(|j| j.file.is_none()) {
            self.pf_job = None;
        }
        self.poll_info();
        self.change += 1;
    }

    /// What was found on the pages of the previous document (or before an
    /// edit): objects under the pointer, snap indices.
    fn forget_pages(&mut self) {
        self.hits = None;
        self.hit_pending = None;
        self.selected = None;
        self.hover_asked = None;
        self.snap_indices.clear();
        self.snap_asked.clear();
        self.snap_mark = None;
    }

    /// The shown file and its password (each frame; fixups write from
    /// them). Guides are kept per file for the session.
    pub fn set_file(&mut self, path: Option<&Path>, password: Option<&crate::password::Secret>) {
        if self.file.as_deref() != path {
            let old = std::mem::take(&mut self.guides);
            if let Some(f) = self.file.take() {
                if !old.is_empty() {
                    self.guides_by_file.insert(f, old);
                }
            }
            self.file = path.map(Path::to_path_buf);
            if let Some(f) = &self.file {
                self.guides = self.guides_by_file.remove(f).unwrap_or_default();
            }
            self.guide_drag = None;
            self.fix.flow = None;
            self.fix.done = None;
            self.change += 1;
        }
        if self.password.as_ref().map(|p| p.as_str()) != password.map(|p| p.as_str()) {
            self.password = password.map(|p| p.duplicate());
        }
    }

    /// A page to show (a preflight finding was chosen).
    pub fn take_goto(&mut self) -> Option<usize> {
        self.goto.take()
    }

    /// Apply the command-line options.
    pub fn apply_args(&mut self, a: &crate::args::Args) {
        self.boxes_on = a.boxes;
        if let Some((r, rect)) = a.measure {
            self.measure_on = true;
            let page = a.page.unwrap_or(1).saturating_sub(1);
            self.cli_measure = Some((page, r, if rect { Mode::Rect } else { Mode::Line }));
        }
        if let Some(p) = &a.output_preview {
            self.preview_on = true;
            match p.as_str() {
                "composite" => {}
                "tac" => self.tac_on = true,
                name => self.solo = Some(name.to_owned()),
            }
        }
        if let Some(t) = a.tac_limit {
            self.tac_limit = t;
            self.tac_text = format!("{t:.0}");
            self.tac_on = true;
        }
        if a.dialog.as_deref() == Some("print-info") {
            self.info_open = true;
        }
    }

    pub fn menu_state(&self) -> MenuState {
        MenuState {
            boxes: self.boxes_on,
            measure: self.measure_on,
            preview: self.preview_on,
            inspect: self.inspect_on,
            rulers: self.rulers_on,
            preflight: self.preflight_on,
        }
    }

    pub fn apply(&mut self, a: Action) {
        match a {
            Action::ToggleBoxes => self.boxes_on = !self.boxes_on,
            Action::ToggleMeasure => {
                self.measure_on = !self.measure_on;
                if !self.measure_on {
                    self.measurement = None;
                    self.path = None;
                    self.snap_mark = None;
                    self.dragging = false;
                }
            }
            Action::ToggleInspect => {
                self.inspect_on = !self.inspect_on;
                if !self.inspect_on {
                    self.hits = None;
                    self.hit_pending = None;
                    self.selected = None;
                }
            }
            Action::ToggleRulers => {
                self.rulers_on = !self.rulers_on;
                if self.rulers_on {
                    self.unit = prefs::get().ruler_unit;
                }
                self.guide_drag = None;
            }
            Action::TogglePreflight => {
                self.preflight_on = !self.preflight_on;
                if !self.preflight_on {
                    self.pf_highlight = None;
                }
            }
            Action::TogglePreview => {
                self.preview_on = !self.preview_on;
                if !self.preview_on {
                    self.stop_preview();
                }
            }
            Action::OpenInfo => {
                self.info_open = true;
                // Started here, not in `frame` (which may not run).
                self.poll_info();
            }
        }
        self.change += 1;
    }

    fn stop_preview(&mut self) {
        self.views.clear();
        self.pending = None;
        self.failed = None;
        self.readout = None;
        self.outstanding = false;
        // The thread ends (and its image cache goes) with its channel.
        if let Some(w) = self.worker.take() {
            w.cancel();
        }
        self.min_id = self.next_id;
    }

    fn any_tool(&self) -> bool {
        self.boxes_on || self.measure_on || self.preview_on || self.inspect_on || self.rulers_on || self.preflight_on
    }

    /// For the UI cache: changes whenever the panel or dialog shows
    /// something else. 0 while nothing is on.
    pub fn ui_key(&self) -> u64 {
        // The info dialog's progress counts without `frame` noticing it,
        // so do preflight's and a fixup's.
        let info = if self.info_open { self.info.as_ref().map_or(0, |i| i.progress() as u64) } else { 0 };
        let pf = self.pf_job.as_ref().map_or(0, |j| j.progress() as u64);
        // (A fixup's progress: `show` asks egui to repaint while it runs.)
        let spots = self.fix.spots_job.as_ref().map_or(0, |j| j.progress() as u64);
        if self.any_tool() || self.info_open {
            self.change.wrapping_add(1).wrapping_add(info << 32).wrapping_add(pf << 40).wrapping_add(spots << 52)
        } else {
            0
        }
    }

    /// The left button and the pointer over the pages go to the tools
    /// first: measuring, inspecting, moving guides (a press elsewhere is
    /// not taken, see [`Self::press`]).
    pub fn measuring(&self) -> bool {
        (self.measure_on || self.inspect_on || (self.rulers_on && !self.guides.is_empty())) && self.doc.is_some()
    }

    /// A render is pending or the info dialog is still gathering (for
    /// screenshots).
    pub fn busy(&self) -> bool {
        (self.preview_on && self.doc.is_some() && (self.pending.is_some() || self.outstanding || self.views.values().any(|v| v.rgba.is_some())))
            || (self.info_open && self.doc.is_some() && self.info.as_ref().is_none_or(|i| !i.finished.load(Ordering::Acquire)))
            || (self.inspect_on && self.hit_pending.is_some())
            || self.pf_job.as_ref().is_some_and(|j| !j.is_finished())
            || self.proof.loading()
    }

    /// Another frame should follow (the view is about to rest and a render
    /// may be due then).
    pub fn wants_frame(&self) -> bool {
        self.want_frame
    }

    /// Escape: drop a guide being dragged, the measurement (through points
    /// or dragged), the inspected objects, the finding shown. `true` if
    /// something happened.
    pub fn escape(&mut self) -> bool {
        if self.guide_drag.take().is_some() {
            self.change += 1;
            return true;
        }
        if self.path.take().is_some() || self.measurement.is_some() {
            self.measurement = None;
            self.dragging = false;
            self.snap_mark = None;
            self.change += 1;
            return true;
        }
        if self.hits.take().is_some() {
            self.selected = None;
            self.hit_pending = None;
            self.change += 1;
            return true;
        }
        if self.pf_highlight.take().is_some() {
            self.change += 1;
            return true;
        }
        false
    }

    /// Enter, a double click, "Finish": the measurement through points is
    /// done.
    fn finish_path(&mut self) -> bool {
        let done = self.path.as_mut().is_some_and(|p| !p.done && p.finish());
        if done {
            self.snap_mark = None;
            self.change += 1;
        }
        done
    }

    /// The ruler origin of `page`: the top left corner of its TrimBox.
    fn ruler_origin(&mut self, page: usize) -> Point {
        self.boxes_of(page).map_or(Point::ZERO, |b| b.get(BoxKind::Trim).rect.origin())
    }

    /// The guide within `tol` page units of `p` on `page`.
    fn guide_at(&mut self, page: usize, p: Point, tol: f64) -> Option<usize> {
        let o = self.ruler_origin(page);
        self.guides.iter().position(|g| (coord(p, g.axis) - coord(o, g.axis) - g.pos).abs() <= tol)
    }

    fn ensure_inspector(&mut self) -> bool {
        if self.iworker.as_ref().is_some_and(|w| w.is_dead()) {
            self.iworker = None;
            self.hit_pending = None;
            self.snap_asked.clear();
        }
        if self.iworker.is_none() {
            if let Some(w) = &self.wake {
                self.iworker = InspectWorker::start(w.clone());
            }
        }
        self.iworker.is_some()
    }

    /// Ask for the objects under `p` (the newest question wins).
    fn ask_hit(&mut self, page: usize, p: Point, tolerance: f64) {
        let Some(doc) = self.doc.clone() else { return };
        if !self.ensure_inspector() {
            return;
        }
        self.hit_id += 1;
        let id = self.hit_id;
        self.iworker.as_ref().unwrap().hit(self.doc_gen, doc, page, p, tolerance, id);
        self.hit_pending = Some(id);
        self.change += 1;
    }

    /// Ask for the snap index of `page` (once).
    fn ask_snap(&mut self, page: usize) {
        if !self.snap_geometry || self.snap_indices.contains_key(&page) || self.snap_asked.contains(&page) {
            return;
        }
        let Some(doc) = self.doc.clone() else { return };
        if !self.ensure_inspector() {
            return;
        }
        self.snap_asked.insert(page);
        self.iworker.as_ref().unwrap().snap(self.doc_gen, doc, page);
    }

    pub fn panel_contains(&self, c: Point) -> bool {
        self.panel_px.is_some_and(|r| c.x >= r[0] && c.y >= r[1] && c.x < r[2] && c.y < r[3])
    }

    fn boxes_of(&mut self, page: usize) -> Option<PageBoxes> {
        let doc = self.doc.as_ref()?;
        self.boxes.entry(page).or_insert_with(|| doc.page_boxes(page)).clone()
    }

    /// Page and inner page-space point of document point `d` on `page`
    /// (clamped to the page).
    fn inner_on(layout: &DocLayout, rot: Rotation, page: usize, d: Point) -> Point {
        let r = layout.page_rect(page);
        let p = Point::new((d.x - r.x0).clamp(0.0, r.width()), (d.y - r.y0).clamp(0.0, r.height()));
        rot.unmap_point(rot.inner_size(r.size()), p)
    }

    /// `p` snapped (`tol` page units): to the objects' geometry once its
    /// index is made ("Snap to objects", which includes the box corners
    /// and edges), else to guides (with the rulers on), else to the page
    /// boxes ("Snap to page boxes"). Records what it snapped to.
    fn snapped(&mut self, page: usize, p: Point, tol: f64) -> Point {
        self.snap_mark = None;
        if self.snap_geometry {
            if let Some(s) = self.snap_indices.get(&page).and_then(|idx| idx.snap(p, tol)) {
                self.snap_mark = Some((page, s.point, SnapLabel::Kind(s.kind)));
                return s.point;
            }
        }
        if self.rulers_on && !self.guides.is_empty() {
            let o = self.ruler_origin(page);
            let (q, moved) = rulers::snap_to_guides(p, &self.guides, o, tol);
            if moved {
                self.snap_mark = Some((page, q, SnapLabel::Guide));
                return q;
            }
        }
        if !self.snap {
            return p;
        }
        match self.boxes_of(page) {
            Some(b) => {
                let q = measure::snap(p, &b, tol);
                if q != p {
                    self.snap_mark = Some((page, q, SnapLabel::Boxes));
                }
                q
            }
            None => p,
        }
    }

    /// Left button pressed at document point `d` with a pointer tool on:
    /// a guide under it moves, the inspector lists what is there, the
    /// measure tool starts (or adds a point). `snap_px` is the snapping
    /// distance in physical pixels. `false`: not taken.
    pub fn press(&mut self, d: Point, layout: &DocLayout, rot: Rotation, zoom: f64, snap_px: f64) -> bool {
        if !self.measuring() {
            return false;
        }
        let Some((page, _)) = layout.doc_to_page(d) else { return false };
        let raw = Self::inner_on(layout, rot, page, d);
        let tol = snap_px / zoom.max(1e-9);
        if self.rulers_on {
            if let Some(index) = self.guide_at(page, raw, tol * 0.6) {
                self.guide_drag = Some(GuideDrag::Move { index, page, remove: false });
                self.change += 1;
                return true;
            }
        }
        if self.inspect_on && !self.measure_on {
            self.ask_hit(page, raw, tol * 0.5);
            return true;
        }
        if !self.measure_on {
            return false;
        }
        let now = Instant::now();
        let double = self.last_press.is_some_and(|(t, q)| now.duration_since(t).as_secs_f64() < 0.4 && (q - d).hypot() * zoom < snap_px);
        self.last_press = Some((now, d));
        self.ask_snap(page);
        let p = self.snapped(page, raw, tol);
        let ctx = self.doc.as_ref().map(|doc| (page, doc.measure_at(page, p)));
        if self.mode.multi() {
            match &mut self.path {
                Some(path) if !path.done && path.page == page => {
                    if double {
                        path.finish();
                    } else {
                        path.add(p);
                    }
                }
                _ => {
                    self.path = Some(PointPath::new(page, self.mode, p));
                    self.measurement = None;
                    self.measure_ctx = ctx;
                }
            }
            self.change += 1;
            return true;
        }
        self.measurement = Some(Measurement { page, a: p, b: p, mode: self.mode });
        self.path = None;
        self.measure_ctx = ctx;
        self.dragging = true;
        self.change += 1;
        true
    }

    /// The pointer moved to document point `d` (while dragging).
    pub fn drag(&mut self, d: Point, layout: &DocLayout, rot: Rotation, zoom: f64, snap_px: f64) -> bool {
        if let Some(GuideDrag::Move { index, page, .. }) = self.guide_drag {
            let p = Self::inner_on(layout, rot, page, d);
            let o = self.ruler_origin(page);
            // Back onto a ruler (or out of the page area): removed on release.
            let s = self.to_screen * d;
            let band = rulers::RULER_PT as f64 * self.ppp;
            let v = self.viewport_px;
            let remove = !v.contains(s) || s.x < v.x0 + band || s.y < v.y0 + band;
            if let Some(g) = self.guides.get_mut(index) {
                g.pos = coord(p, g.axis) - coord(o, g.axis);
            }
            self.guide_drag = Some(GuideDrag::Move { index, page, remove });
            self.change += 1;
            return true;
        }
        if !self.dragging {
            return false;
        }
        let Some(m) = self.measurement else { return false };
        let p = Self::inner_on(layout, rot, m.page, d);
        let p = self.snapped(m.page, p, snap_px / zoom.max(1e-9));
        if p != m.b {
            self.measurement = Some(Measurement { b: p, ..m });
            self.change += 1;
        }
        true
    }

    pub fn release(&mut self) -> bool {
        if let Some(GuideDrag::Move { index, remove, .. }) = self.guide_drag {
            self.guide_drag = None;
            if remove && index < self.guides.len() {
                self.guides.remove(index);
            }
            self.change += 1;
            return true;
        }
        std::mem::replace(&mut self.dragging, false)
    }

    /// The pointer is over document point `d` (`None`: not over a page):
    /// the next point of a measurement through points (and the snap
    /// marker), inspecting while Shift is held, the ink readout of the
    /// output preview. `true` if something shown changed.
    pub fn pointer(&mut self, d: Option<Point>, layout: &DocLayout, rot: Rotation) -> bool {
        let mut changed = false;
        let at = d.and_then(|d| {
            let (page, _) = layout.doc_to_page(d)?;
            Some((page, Self::inner_on(layout, rot, page, d)))
        });
        if self.measure_on && self.doc.is_some() {
            let before = self.snap_mark;
            let tol = 8.0 * self.ppp / self.zoom.max(1e-9);
            if let Some((page, p)) = at {
                self.ask_snap(page);
                let q = self.snapped(page, p, tol);
                if let Some(path) = self.path.as_mut().filter(|path| !path.done && path.page == page) {
                    if path.hover != Some(q) {
                        path.hover = Some(q);
                        changed = true;
                    }
                }
            } else {
                self.snap_mark = None;
            }
            changed |= before != self.snap_mark;
        }
        if self.inspect_on && self.shift && self.doc.is_some() {
            if let Some((page, p)) = at {
                let moved = self.hover_asked.is_none_or(|(pg, q)| pg != page || (q - p).hypot() * self.zoom > 3.0 * self.ppp);
                if moved {
                    self.hover_asked = Some((page, p));
                    self.ask_hit(page, p, 4.0 * self.ppp / self.zoom.max(1e-9));
                    changed = true;
                }
            }
        }
        if self.preview_on {
            changed |= self.readout_at(d, layout, rot);
        }
        changed
    }

    fn readout_at(&mut self, d: Option<Point>, layout: &DocLayout, rot: Rotation) -> bool {
        let r = d.and_then(|d| {
            let (page, _) = layout.doc_to_page(d)?;
            let p = Self::inner_on(layout, rot, page, d);
            let v = self.views.get(&page)?.seps.values_at(p)?;
            Some((page, v))
        });
        // Changes below 0.5 % do not count.
        let same = match (&r, &self.readout) {
            (Some((pa, a)), Some((pb, b))) => pa == pb && a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.005),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.readout = r;
            self.change += 1;
        }
        !same
    }

    fn look(&self) -> Look {
        Look { shown: self.shown.clone(), gray: self.gray, tac_limit: self.tac_on.then_some(self.tac_limit), proof: self.proof.look() }
    }

    fn ensure_worker(&mut self) -> bool {
        if self.worker.is_none() {
            if let Some(w) = &self.wake {
                self.worker = SepWorker::start(w.clone());
            }
        }
        self.worker.is_some()
    }

    /// Per frame: results, render requests, overlay quads.
    pub fn frame(&mut self, view: &ViewState, layout: &DocLayout, rot: Rotation, ppp: f32, quads: &mut Vec<Quad>) {
        if !self.any_tool() && !self.info_open {
            return; // all off: nothing to do
        }
        self.want_frame = false;
        self.frame_images.clear();
        self.frame_lines.clear();
        let (ox, oy) = (view.viewport_origin_px.0 as f64, view.viewport_origin_px.1 as f64);
        let (vw, vh) = (view.viewport_px.0 as f64, view.viewport_px.1 as f64);
        self.clip = [view.viewport_origin_px.0, view.viewport_origin_px.1, (ox + vw) as u32, (oy + vh) as u32];
        let to_screen = Affine::translate((ox, oy)) * Affine::scale(view.zoom) * Affine::translate((-view.scroll.x, -view.scroll.y));
        let viewport = Rect::new(ox, oy, ox + vw, oy + vh);
        self.zoom = view.zoom;
        self.ppp = ppp as f64;
        self.to_screen = to_screen;
        self.viewport_px = viewport;
        self.poll_info();
        self.poll_tools();
        if self.doc.is_none() {
            return;
        }
        let pages = {
            let r = view.visible_doc_rect();
            layout.pages_in(r)
        };
        let centre = view.visible_doc_rect().center();
        let focus = pages.clone().min_by(|a, b| {
            let da = (layout.page_rect(*a).center() - centre).hypot();
            let db = (layout.page_rect(*b).center() - centre).hypot();
            da.total_cmp(&db)
        });
        if let Some(f) = focus {
            if f != self.focus_page {
                self.focus_page = f;
                self.change += 1;
            }
        }
        // Page -> screen for each page in view.
        let page_map = |page: usize| -> (Affine, Rect, pdfrust_core::kurbo::Size) {
            let r = layout.page_rect(page);
            let inner = rot.inner_size(r.size());
            let m = to_screen * Affine::translate(r.origin().to_vec2()) * rot.transform(inner);
            let screen = to_screen.transform_rect_bbox(r).intersect(viewport);
            (m, screen, inner)
        };

        if self.preview_on {
            self.preview_frame(view, layout, pages.clone(), &page_map);
        }

        if self.boxes_on {
            let t = (ppp as f64).max(1.0).round();
            for page in pages.clone() {
                let Some(b) = self.boxes_of(page) else { continue };
                let (m, screen, _) = page_map(page);
                for k in BoxKind::ALL {
                    if !self.box_shown[k.index()] {
                        continue;
                    }
                    let r = m.transform_rect_bbox(b.get(k).rect);
                    outline_quads(quads, r, screen, t, premul(BOX_COLORS[k.index()]));
                }
            }
        }

        // Without immediates the lines are dotted quads.
        let dots = matches!(self.painters, Some(None));
        // Guides on every page in view, from its own ruler origin.
        if self.rulers_on {
            let t = (ppp as f64).max(1.0).round();
            let color = premul(GUIDE_COLOR);
            for page in pages.clone() {
                if self.guides.is_empty() {
                    break;
                }
                let o = self.ruler_origin(page);
                let (m, screen, inner) = page_map(page);
                for g in &self.guides {
                    let v = coord(o, g.axis) + g.pos;
                    let (a, b) = if g.axis == 0 { (Point::new(v, 0.0), Point::new(v, inner.height)) } else { (Point::new(0.0, v), Point::new(inner.width, v)) };
                    let r = Rect::from_points(m * a, m * b).inflate(t * 0.5, t * 0.5).intersect(screen);
                    if r.width() > 0.0 && r.height() > 0.0 {
                        quads.push(Quad { rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], color, radius: 0.0 });
                    }
                }
            }
            // A new guide out of a ruler, across the page area.
            if let Some(GuideDrag::New { horizontal, at: Some(p) }) = self.guide_drag {
                let (x, y) = (p.x as f64 * ppp as f64, p.y as f64 * ppp as f64);
                let r = if horizontal { Rect::new(viewport.x0, y - t * 0.5, viewport.x1, y + t * 0.5) } else { Rect::new(x - t * 0.5, viewport.y0, x + t * 0.5, viewport.y1) };
                let r = r.intersect(viewport);
                if r.width() > 0.0 && r.height() > 0.0 {
                    quads.push(Quad { rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], color, radius: 0.0 });
                }
            }
            // What the rulers show (egui draws them: it runs again when
            // this changes).
            let rv = focus.map(|f| {
                let (m, _, _) = page_map(f);
                let (x, y) = rulers::axis_maps(m);
                (f, x, y)
            });
            let rv = rv.map(|(page, x, y)| RulerView { page, x, y, origin: self.ruler_origin(page) });
            if rv != self.ruler_view {
                self.ruler_view = rv;
                self.change += 1;
                self.want_frame = true;
            }
        }
        // The objects' geometry of the page in view, for snapping.
        if self.measure_on && self.snap_geometry {
            if let Some(f) = focus {
                self.ask_snap(f);
            }
        }
        // The inspected object and the preflight finding, outlined.
        let selected = match (&self.hits, self.selected) {
            (Some((page, _, Ok(v))), Some(i)) => v.get(i).map(|o| (*page, o.bbox, INSPECT_COLOR)),
            _ => None,
        };
        let finding = self.pf_highlight.map(|(page, r)| (page, r, FINDING_COLOR));
        for (page, r, c) in [selected, finding].into_iter().flatten() {
            if page >= layout.page_count() {
                continue;
            }
            let (m, screen, _) = page_map(page);
            let r = m.transform_rect_bbox(r);
            let t = (1.5 * ppp as f64).max(1.0).round();
            let color = premul(c);
            outline_quads(quads, r, screen.inflate(t, t), t, color);
            let tint = [color[0] * 0.15, color[1] * 0.15, color[2] * 0.15, 0.15];
            let ci = r.intersect(screen);
            if ci.width() > 0.0 && ci.height() > 0.0 {
                quads.push(Quad { rect: [ci.x0 as f32, ci.y0 as f32, ci.x1 as f32, ci.y1 as f32], color: tint, radius: 0.0 });
            }
        }
        // A measurement through points.
        if let Some(path) = &self.path {
            if path.page < layout.page_count() {
                let (m, screen, _) = page_map(path.page);
                let color = premul(MEASURE_COLOR);
                let pts: Vec<Point> = path.shown().iter().map(|p| m * *p).collect();
                let mut segs: Vec<(Point, Point)> = pts.windows(2).map(|w| (w[0], w[1])).collect();
                if path.closed() && pts.len() >= 3 {
                    segs.push((pts[pts.len() - 1], pts[0]));
                }
                for (a, b) in segs {
                    push_line(&mut self.frame_lines, quads, a, b, color, 1.5 * ppp, dots, screen);
                }
                let s = 3.0 * ppp as f64;
                for p in &pts {
                    if screen.contains(*p) {
                        quads.push(Quad { rect: [(p.x - s) as f32, (p.y - s) as f32, (p.x + s) as f32, (p.y + s) as f32], color, radius: s as f32 });
                    }
                }
            }
        }
        // Where the pointer snapped, by kind: a hollow square at end points
        // and corners, a dot at midpoints, a filled square at
        // intersections, a small dot on edges, paths and guides.
        if let Some((page, p, label)) = self.snap_mark.filter(|_| self.measure_on) {
            if page < layout.page_count() {
                let (m, screen, _) = page_map(page);
                let q = m * p;
                if screen.contains(q) {
                    let color = premul(SNAP_COLOR);
                    let s = 4.5 * ppp as f64;
                    let r = Rect::new(q.x - s, q.y - s, q.x + s, q.y + s);
                    let quad = |r: Rect, radius: f64| Quad { rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], color, radius: radius as f32 };
                    match label {
                        SnapLabel::Kind(SnapKind::Endpoint | SnapKind::BoxCorner(_)) => outline_quads(quads, r, screen, (1.5 * ppp as f64).max(1.0), color),
                        SnapLabel::Kind(SnapKind::Intersection) => quads.push(quad(r.inflate(-s * 0.3, -s * 0.3), 0.0)),
                        SnapLabel::Kind(SnapKind::Midpoint) => quads.push(quad(r.inflate(-s * 0.2, -s * 0.2), s * 0.8)),
                        _ => quads.push(quad(r.inflate(-s * 0.45, -s * 0.45), s * 0.55)),
                    }
                }
            }
        }

        if let Some(ms) = self.measurement {
            if ms.page < layout.page_count() {
                let (m, screen, _) = page_map(ms.page);
                let (a, b) = (m * ms.a, m * ms.b);
                let color = premul(MEASURE_COLOR);
                match ms.mode {
                    Mode::Line | Mode::Perimeter | Mode::Area | Mode::Angle => push_line(&mut self.frame_lines, quads, a, b, color, 1.5 * ppp, dots, screen),
                    Mode::Rect => {
                        let r = Rect::from_points(a, b);
                        let t = (1.5 * ppp as f64).max(1.0).round();
                        outline_quads(quads, r, screen.inflate(t, t), t, color);
                        let tint = [color[0] * 0.12, color[1] * 0.12, color[2] * 0.12, 0.12];
                        let c = r.intersect(screen);
                        if c.width() > 0.0 && c.height() > 0.0 {
                            quads.push(Quad { rect: [c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32], color: tint, radius: 0.0 });
                        }
                    }
                }
                let s = 3.0 * ppp as f64;
                for p in [a, b] {
                    if viewport.contains(p) {
                        quads.push(Quad { rect: [(p.x - s) as f32, (p.y - s) as f32, (p.x + s) as f32, (p.y + s) as f32], color, radius: s as f32 });
                    }
                }
            }
        }
    }

    fn preview_frame(
        &mut self,
        view: &ViewState,
        layout: &DocLayout,
        pages: std::ops::Range<usize>,
        page_map: &dyn Fn(usize) -> (Affine, Rect, pdfrust_core::kurbo::Size),
    ) {
        if !self.ensure_worker() {
            return;
        }
        // Results: every job ends (ready, cancelled or failed), so a pending
        // request is always cleared.
        let results = self.worker.as_ref().map(|w| w.poll()).unwrap_or_default();
        for done in results {
            let mine = self.pending.filter(|p| p.id == done.id);
            if mine.is_some() {
                self.pending = None;
                self.change += 1;
            }
            if done.id < self.min_id {
                continue;
            }
            match done.outcome {
                Outcome::Ready { seps, rgba, oog } => {
                    let page = seps.page;
                    self.plates = seps.plates.clone();
                    self.notes = seps.notes;
                    self.plates_oog = oog;
                    self.failed = None;
                    let output = done.look.output();
                    self.views.insert(page, PageView { seps, look: done.look, output, rgba: Some(rgba), image: None });
                    self.change += 1;
                }
                Outcome::Cancelled => {}
                Outcome::Failed(why) => {
                    if let Some(p) = mine {
                        self.failed = Some((p.page, p.region, p.scale, why));
                        self.change += 1;
                    }
                }
            }
        }
        // The thread is gone (it should not be): start another one next
        // frame instead of waiting for it.
        if self.worker.as_ref().is_some_and(|w| w.is_dead()) {
            self.worker = None;
            if self.pending.take().is_some() {
                self.failed.get_or_insert_with(|| (usize::MAX, Rect::ZERO, 0.0, "worker stopped".into()));
            }
            self.want_frame = true;
            self.change += 1;
            return;
        }
        // Plates found so far: new ones are shown.
        let solo = self.solo.as_ref().and_then(|name| self.plates.iter().position(|p| p.name.eq_ignore_ascii_case(name)));
        if let Some(i) = solo {
            // `--output-preview PLATE`: that plate alone, once it is known.
            self.shown = (0..self.plates.len()).map(|k| k == i).collect();
            self.solo = None;
            self.change += 1;
        } else if self.shown.len() < self.plates.len() {
            self.shown.resize(self.plates.len(), true);
        }
        let doc = self.doc.clone().unwrap();
        // The pages in view, nearest to the centre first, at most two.
        let centre = view.visible_doc_rect().center();
        let mut targets: Vec<usize> = pages.clone().collect();
        targets.sort_by(|a, b| {
            let da = (layout.page_rect(*a).center() - centre).hypot();
            let db = (layout.page_rect(*b).center() - centre).hypot();
            da.total_cmp(&db)
        });
        targets.truncate(2);
        self.views.retain(|p, _| targets.contains(p));
        let settled = !view.zooming && view.velocity.hypot() < 1.0;
        let look = self.look();
        let output = look.output();
        self.outstanding = false;
        for &page in &targets {
            let (m, screen, inner) = page_map(page);
            // The visible part of the page, in its own space.
            let vis = m.inverse().transform_rect_bbox(screen);
            let page_rect = Rect::new(0.0, 0.0, inner.width, inner.height);
            let vis = vis.intersect(page_rect);
            if vis.width() <= 0.0 || vis.height() <= 0.0 {
                continue;
            }
            let region = vis.inflate(vis.width() * 0.15, vis.height() * 0.15).intersect(page_rect);
            let area = region.width() * region.height();
            // At most `PREVIEW_MAX_PIXELS`, and neither side above the
            // device's texture limit (a 4 Mpx banner can be 40000 px wide).
            let side = (self.max_texture.max(64) - 1) as f64;
            let scale = view
                .zoom
                .min((PREVIEW_MAX_PIXELS as f64 / area.max(1e-9)).sqrt())
                .min(side / region.width().max(1e-9))
                .min(side / region.height().max(1e-9));
            let ok = self.views.get(&page).is_some_and(|v| {
                let r = v.seps.region;
                r.x0 <= vis.x0 + 0.5 && r.y0 <= vis.y0 + 0.5 && r.x1 >= vis.x1 - 0.5 && r.y1 >= vis.y1 - 0.5 && v.seps.scale >= scale * 0.85 && v.output == output
            });
            if !ok {
                self.outstanding = true;
                if !settled {
                    self.want_frame = true;
                    continue;
                }
                let same = self.pending.is_some_and(|p| {
                    !p.compose && p.page == page && (p.scale / scale - 1.0).abs() < 0.15 && p.region.contains(vis.origin()) && p.region.contains(Point::new(vis.x1, vis.y1))
                });
                if same {
                    break;
                }
                if self.pending.is_some_and(|p| p.compose) {
                    break; // a compose finishes quickly; then this page
                }
                // The same request failed: shown in the panel, not repeated
                // until the view needs something else (or `Try again`).
                let failed_same = self.failed.as_ref().is_some_and(|(fp, fr, fs, _)| {
                    *fp == page && (fs / scale - 1.0).abs() < 0.15 && fr.contains(vis.origin()) && fr.contains(Point::new(vis.x1, vis.y1))
                });
                if failed_same {
                    break;
                }
                let id = self.next_id;
                self.next_id += 1;
                let req = SepRequest { page, region, scale, max_pixels: PREVIEW_MAX_PIXELS };
                self.worker.as_ref().unwrap().render(self.doc_gen, doc.clone(), req, id, look.clone());
                self.pending = Some(Pending { id, page, region, scale, compose: false });
                self.change += 1;
                break;
            }
            // Shown with other settings: compose again.
            let v = &self.views[&page];
            if v.look != look && self.pending.is_none() {
                let id = self.next_id;
                self.next_id += 1;
                self.worker.as_ref().unwrap().compose(v.seps.clone(), id, look.clone());
                self.pending = Some(Pending { id, page, region: v.seps.region, scale: v.seps.scale, compose: true });
                self.outstanding = true;
                break;
            }
        }
        // Draws (the textures are made in `prepare`).
        for &page in &targets {
            let Some(v) = self.views.get(&page) else { continue };
            let (m, screen, _) = page_map(page);
            let s = &v.seps;
            let raster = Rect::new(s.region.x0, s.region.y0, s.region.x0 + s.width as f64 / s.scale, s.region.y0 + s.height as f64 / s.scale);
            let bounds = m.transform_rect_bbox(raster).intersect(screen);
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
                continue;
            }
            let uv = Affine::scale_non_uniform(s.scale / s.width as f64, s.scale / s.height as f64)
                * Affine::translate((-s.region.x0, -s.region.y0))
                * m.inverse();
            let c = uv.as_coeffs();
            self.frame_images.push((
                page,
                gpu::ImageDraw {
                    bounds: [bounds.x0 as f32, bounds.y0 as f32, bounds.x1 as f32, bounds.y1 as f32],
                    mx: [c[0] as f32, c[2] as f32, c[4] as f32],
                    my: [c[1] as f32, c[3] as f32, c[5] as f32],
                },
            ));
        }
    }

    fn poll_info(&mut self) {
        if !self.info_open {
            return;
        }
        if self.info.as_ref().is_some_and(|i| i.doc_gen != self.doc_gen) {
            self.info = None;
        }
        if self.info.is_none() {
            if let (Some(doc), Some(w)) = (&self.doc, &self.wake) {
                self.info = Some(InfoJob::start(self.doc_gen, doc.clone(), w.clone()));
                self.info_seen = usize::MAX;
            }
        }
        if let Some(i) = &self.info {
            let done = i.progress();
            if done != self.info_seen {
                self.info_seen = done;
                self.change += 1;
            }
        }
    }

    /// Set or clear the monitor display ICC 3D LUT for output preview and soft
    /// proofing (uploaded on the next [`Prepress::prepare`]).
    pub fn set_display_lut(&mut self, lut: Option<(u32, Vec<u8>)>) {
        self.display_lut = lut;
        self.display_lut_dirty = true;
    }

    /// Before the render pass: GPU resources and uploads.
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) {
        if self.frame_images.is_empty() && self.frame_lines.is_empty() && !self.views.values().any(|v| v.rgba.is_some()) {
            return;
        }
        let max = device.limits().max_texture_dimension_2d;
        if max != self.max_texture {
            // The next requests stay within it.
            self.max_texture = max;
        }
        let mut created = false;
        let painters = self.painters.get_or_insert_with(|| {
            created = true;
            gpu::Painters::new(device, queue, format)
        });
        let Some(p) = painters else { return };
        if created || self.display_lut_dirty {
            p.set_display_lut(device, queue, self.display_lut.as_ref().map(|(s, d)| (*s, d.as_slice())));
            self.display_lut_dirty = false;
        }
        for v in self.views.values_mut() {
            if let Some(rgba) = v.rgba.take() {
                // `None` (too large for this device): nothing is drawn and
                // the next frame asks for a render that fits.
                v.image = p.upload(device, queue, v.seps.width, v.seps.height, &rgba);
            }
        }
        if self.views.values().any(|v| v.image.is_none() && v.rgba.is_none()) {
            self.views.retain(|_, v| v.image.is_some() || v.rgba.is_some());
            self.want_frame = true;
        }
    }

    /// Inside the render pass, over the pages and under the other overlays.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, size: (u32, u32)) {
        let Some(Some(p)) = &self.painters else { return };
        let images: Vec<(&gpu::Image, gpu::ImageDraw)> =
            self.frame_images.iter().filter_map(|(page, d)| Some((self.views.get(page)?.image.as_ref()?, *d))).collect();
        p.draw(pass, size, self.clip, &images, &self.frame_lines);
    }

    /// The GPU device was lost (`app/device.rs`): the pipelines and page
    /// images made on it go; they are made again on the new device.
    pub fn gpu_lost(&mut self) {
        self.painters = None;
        self.display_lut_dirty = true;
        self.views.clear();
        self.pending = None;
        self.min_id = self.next_id;
        self.want_frame = true;
        self.change += 1;
    }

    // ----------------------------------------------------------------- egui

    /// Answers of the threads of the newer tools (inspector and snapping,
    /// profiles, preflight, file dialogs, fixups).
    fn poll_tools(&mut self) {
        if let Some(w) = &self.iworker {
            for d in w.poll() {
                match d {
                    inspect::Done::Hit { id, page, p, result } => {
                        if self.hit_pending == Some(id) {
                            self.hit_pending = None;
                            // The topmost object is selected (outlined).
                            self.selected = result.as_ref().ok().filter(|v| !v.is_empty()).map(|_| 0);
                            self.hits = Some((page, p, result));
                            self.change += 1;
                        }
                    }
                    inspect::Done::Snap { doc_gen, page, result } => {
                        if doc_gen == self.doc_gen {
                            match result {
                                Ok(s) => {
                                    self.snap_indices.insert(page, s);
                                }
                                Err(e) => log::warn!("snapping: page {} could not be read: {e}", page + 1),
                            }
                            self.change += 1;
                        }
                    }
                }
            }
        }
        if self.proof.poll() {
            self.change += 1;
        }
        if let (Some(p), Some(w)) = (self.proof.pending_file.take(), self.wake.clone()) {
            let doc = self.doc.clone();
            self.proof.choose(Source::File(p), doc.as_ref(), &w);
            self.change += 1;
        }
        if self.preview_on {
            if let (Some(doc), Some(w)) = (self.doc.clone(), self.wake.clone()) {
                self.proof.probe(&doc, &w);
            }
        }
        if let Some(j) = &self.pf_job {
            let p = j.progress();
            if p != self.pf_seen {
                self.pf_seen = p;
                self.change += 1;
            }
        }
        if let Some(t) = &mut self.pf_task {
            use crate::toolkit::Poll;
            match t.poll() {
                Poll::Pending => {}
                Poll::Done(r) => {
                    self.pf_task = None;
                    self.pf_message = None;
                    match r {
                        PfFile::Loaded(Ok(p)) => {
                            self.pf_loaded.retain(|q| q.name != p.name);
                            self.pf_loaded.push(p);
                            self.pf_choice = PreflightProfile::builtin().len() + self.pf_loaded.len() - 1;
                            self.pf_chosen = true;
                        }
                        PfFile::Loaded(Err(e)) | PfFile::Saved(Err(e)) => self.pf_message = Some(T::PfFileFailed.fill(&[&e])),
                        PfFile::Saved(Ok(())) | PfFile::Cancelled => {}
                    }
                    self.change += 1;
                }
                Poll::Lost => self.pf_task = None,
            }
        }
        if let (Some(flow), Some(w)) = (&mut self.fix.flow, &self.wake) {
            if let Some(done) = flow.poll(w) {
                let rep = self.fix.report.lock().unwrap_or_else(|e| e.into_inner()).take();
                // The result checked with the chosen profile.
                if self.pf_chosen {
                    if let Some(f) = done.files.first() {
                        let profile = preflight::profiles(&self.pf_loaded).get(self.pf_choice).cloned().unwrap_or_else(PreflightProfile::pdfx_4);
                        let password = self.password.as_ref().map(|p| p.as_str().to_owned()).filter(|p| !p.is_empty());
                        self.pf_job = Some(PreflightJob::start(self.doc_gen, Subject::File { path: f.clone(), password }, profile, w.clone()));
                        self.pf_seen = usize::MAX;
                    }
                }
                self.fix.done = Some((done, rep));
                self.change += 1;
            }
        }
        if let Some(j) = &self.fix.spots_job {
            if j.finished.load(Ordering::Acquire) {
                let spots = j.state.lock().ok().and_then(|g| g.as_ref().map(|i| i.spot_colors.clone())).unwrap_or_default();
                self.fix.spots = spots.into_iter().map(|s| (s, true)).collect();
                self.fix.spots_job = None;
                self.change += 1;
            }
        }
    }

    /// The panel (while a tool is on), the rulers and the information
    /// dialog. `actions`: opening a written file.
    pub fn show(&mut self, ctx: &egui::Context, page_area: egui::Rect, has_doc: bool, actions: &mut Vec<crate::ui::UiAction>) {
        self.panel_px = None;
        // The dialog's progress without `frame` (which needs overlay quads
        // and a layout, and may not run).
        self.poll_info();
        self.poll_tools();
        let shift = ctx.input(|i| i.modifiers.shift);
        if shift != self.shift {
            self.shift = shift;
        }
        if has_doc && self.any_tool() {
            // Enter finishes a measurement through points (unless a field
            // has the keyboard).
            if self.path.as_ref().is_some_and(|p| !p.done)
                && ctx.memory(|m| m.focused().is_none())
                && ctx.input(|i| i.key_pressed(egui::Key::Enter))
            {
                self.finish_path();
            }
            if self.rulers_on {
                self.rulers_ui(ctx, page_area);
            }
            let ppp = ctx.pixels_per_point() as f64;
            let r = self.panel(ctx, page_area, actions);
            self.panel_px = r.map(|r| [r.min.x as f64 * ppp, r.min.y as f64 * ppp, r.max.x as f64 * ppp, r.max.y as f64 * ppp]);
            let pointing = self.measure_on || self.inspect_on;
            if pointing && !self.dragging {
                if let Some(pos) = ctx.pointer_hover_pos() {
                    if page_area.contains(pos) && r.is_none_or(|r| !r.contains(pos)) {
                        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                    }
                }
            } else if self.dragging {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if matches!(self.guide_drag, Some(GuideDrag::Move { .. })) {
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        // Progress of a fixup or preflight (their threads only wake the
        // window).
        let running = self.fix.flow.as_ref().is_some_and(|f| f.busy()) || self.pf_job.as_ref().is_some_and(|j| !j.is_finished());
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        if self.info_open {
            self.info_dialog(ctx);
        }
    }

    /// The rulers along the top and left of the page area (egui draws
    /// them from the view of the last frame); dragging out of one makes a
    /// guide.
    fn rulers_ui(&mut self, ctx: &egui::Context, area: egui::Rect) {
        let Some(rv) = self.ruler_view else { return };
        let ppp = ctx.pixels_per_point() as f64;
        let r = rulers::RULER_PT;
        let top = egui::Rect::from_min_max(egui::pos2(area.left() + r, area.top()), egui::pos2(area.right(), area.top() + r));
        let left = egui::Rect::from_min_max(egui::pos2(area.left(), area.top() + r), egui::pos2(area.left() + r, area.bottom()));
        let corner = egui::Rect::from_min_size(area.min, Vec2::splat(r));
        let per_pt = self.unit.per_pt();
        let font = egui::FontId::proportional(crate::theme::CAPTION);
        let bg = *POPUP_BG;
        for (rect, along_x) in [(top, true), (left, false)] {
            let map = if along_x { rv.x } else { rv.y };
            let origin = coord(rv.origin, map.axis);
            let resp = egui::Area::new(Id::unique(("prepress-ruler", along_x)))
                .order(egui::Order::Foreground)
                .fixed_pos(rect.min)
                .show(ctx, |ui| {
                    let (rr, resp) = ui.allocate_exact_size(rect.size(), Sense::drag());
                    let p = ui.painter();
                    p.rect_filled(rr, CornerRadius::ZERO, bg);
                    let (s0, s1) = if along_x { (rr.left() as f64 * ppp, rr.right() as f64 * ppp) } else { (rr.top() as f64 * ppp, rr.bottom() as f64 * ppp) };
                    let (step, ticks) = rulers::ticks(&map, origin, per_pt, s0, s1, 56.0 * ppp);
                    let stroke = Stroke::new(1.0, *TEXT_DIM);
                    for t in ticks {
                        let s = (t.s / ppp) as f32;
                        let len = if t.major { 8.0 } else { 4.0 };
                        if along_x {
                            p.line_segment([egui::pos2(s, rr.bottom() - len), egui::pos2(s, rr.bottom())], stroke);
                            if t.major {
                                p.text(egui::pos2(s + 2.0, rr.top() + 1.0), Align2::LEFT_TOP, rulers::label(t.value, step), font.clone(), *TEXT_DIM);
                            }
                        } else {
                            p.line_segment([egui::pos2(rr.right() - len, s), egui::pos2(rr.right(), s)], stroke);
                            if t.major {
                                p.text(egui::pos2(rr.left() + 1.0, s + 1.0), Align2::LEFT_TOP, rulers::label(t.value, step), font.clone(), *TEXT_DIM);
                            }
                        }
                    }
                    let edge = if along_x {
                        [egui::pos2(rr.left(), rr.bottom() - 0.5), egui::pos2(rr.right(), rr.bottom() - 0.5)]
                    } else {
                        [egui::pos2(rr.right() - 0.5, rr.top()), egui::pos2(rr.right() - 0.5, rr.bottom())]
                    };
                    p.line_segment(edge, Stroke::new(1.0, POPUP_EDGE));
                    resp
                })
                .inner;
            if resp.drag_started() {
                // From the top ruler a horizontal guide, from the left one
                // a vertical one.
                self.guide_drag = Some(GuideDrag::New { horizontal: along_x, at: None });
                self.change += 1;
            }
            if resp.drag_stopped() {
                if let Some(GuideDrag::New { horizontal, .. }) = self.guide_drag.take() {
                    let at = ctx.input(|i| i.pointer.interact_pos());
                    if let Some(p) = at.filter(|p| area.contains(*p) && !top.contains(*p) && !left.contains(*p) && !corner.contains(*p)) {
                        let (m, s) = if horizontal { (rv.y, p.y as f64 * ppp) } else { (rv.x, p.x as f64 * ppp) };
                        self.guides.push(Guide { axis: m.axis, pos: m.page(s) - coord(rv.origin, m.axis) });
                    }
                    self.change += 1;
                }
            }
        }
        if let Some(GuideDrag::New { horizontal, at }) = self.guide_drag {
            let now = ctx.input(|i| i.pointer.interact_pos());
            if now != at {
                self.guide_drag = Some(GuideDrag::New { horizontal, at: now });
                self.change += 1;
            }
        }
        egui::Area::new(Id::unique("prepress-ruler-corner")).order(egui::Order::Foreground).fixed_pos(corner.min).show(ctx, |ui| {
            let (rr, _) = ui.allocate_exact_size(corner.size(), Sense::hover());
            ui.painter().rect_filled(rr, CornerRadius::ZERO, bg);
            ui.painter().text(rr.center(), Align2::CENTER_CENTER, self.unit.code(), font.clone(), *TEXT_DIM);
        });
    }

    fn panel(&mut self, ctx: &egui::Context, area: egui::Rect, actions: &mut Vec<crate::ui::UiAction>) -> Option<egui::Rect> {
        // The floating surface every popover of Velor has, with the
        // panel's own margin (`panel_size` counts on it).
        let frame = crate::toolkit::floating_frame(ctx).inner_margin(Margin::same(PANEL_MARGIN as i8));
        let state = |s: &Self| {
            (
                (s.box_shown, s.mode, s.snap, s.snap_geometry, s.shown.clone(), s.gray, s.tac_on, s.tac_limit),
                (s.unit, s.proof.intent, s.proof.bpc, s.proof.paper_white, s.proof.black_ink, s.proof.gamut, s.proof.gamut_color),
                (s.fix.kind, s.fix.with_proof, s.fix.intent, s.fix.marks.crop, s.fix.marks.bleed, s.fix.mark_texts.clone(), s.fix.spots.clone(), s.fix.open),
                (s.pf_choice, s.selected),
            )
        };
        let before = state(self);
        let mut close = false;
        let mut clear = false;
        // Below the rulers when they are shown.
        let inset = if self.rulers_on { rulers::RULER_PT } else { 0.0 };
        let (width, body_h) = panel_size(area, inset, self.preflight_on || self.inspect_on);
        let r = egui::Area::new(Id::unique("prepress-panel"))
            .order(egui::Order::Foreground)
            .pivot(Align2::LEFT_TOP)
            .fixed_pos(egui::pos2(area.left() + PANEL_GAP + inset, area.top() + PANEL_GAP + inset))
            .show(ctx, |ui| {
                frame.show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(T::Menu.get()).color(TEXT).strong()).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (r, resp) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(r, CornerRadius::same(crate::theme::RADIUS), crate::theme::HOVER);
                            }
                            crate::icons::paint(ui.painter(), egui::Rect::from_center_size(r.center(), Vec2::splat(12.0)), crate::icons::Icon::Close, *TEXT);
                            crate::a11y::label(&resp, egui::accesskit::Role::Button, T::CloseTools.get());
                            if resp.on_hover_text(T::CloseTools.get()).clicked() {
                                close = true;
                            }
                        });
                    });
                    // An area's content only gets the size it had last frame,
                    // so a scroll area straight in it could only shrink (to a
                    // peephole once the panel was short). Its own space lets
                    // it grow with the content up to the window, with one
                    // scroll bar for all of it (the sections have none).
                    ui.allocate_ui(Vec2::new(width, body_h), |ui| {
                        egui::ScrollArea::vertical().id_salt("prepress-panel-body").max_height(body_h).auto_shrink([false, true]).show(ui, |ui| {
                            if self.boxes_on {
                                self.boxes_section(ui);
                            }
                            if self.measure_on {
                                clear = self.measure_section(ui);
                            }
                            if self.preview_on {
                                self.preview_section(ui);
                            }
                            if self.inspect_on {
                                self.inspect_section(ui);
                            }
                            if self.rulers_on {
                                self.rulers_section(ui);
                            }
                            if self.preflight_on {
                                self.preflight_section(ui, actions);
                            }
                        });
                    });
                });
            });
        if close {
            self.boxes_on = false;
            self.measure_on = false;
            self.measurement = None;
            self.path = None;
            self.snap_mark = None;
            self.preview_on = false;
            self.inspect_on = false;
            self.hits = None;
            self.selected = None;
            self.rulers_on = false;
            self.guide_drag = None;
            self.preflight_on = false;
            self.pf_highlight = None;
            self.stop_preview();
            self.change += 1;
            return None;
        }
        if clear {
            self.measurement = None;
            self.path = None;
            self.change += 1;
        }
        if before != state(self) {
            self.change += 1;
            if self.mode.multi() {
                self.measurement = None;
                if self.path.as_ref().is_some_and(|p| p.mode != self.mode) {
                    self.path = None;
                }
            } else {
                self.path = None;
                if let Some(m) = &mut self.measurement {
                    m.mode = self.mode;
                }
            }
            if !self.snap_geometry {
                self.snap_mark = None;
            }
        }
        Some(r.response.rect)
    }

    fn heading(ui: &mut egui::Ui, text: &str) {
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(text.to_uppercase()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
    }

    fn boxes_section(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, T::Boxes.get());
        let b = self.boxes_of(self.focus_page);
        let Some(b) = b else { return };
        geometry_summary(ui, &b.geometry());
        ui.add_space(4.0);
        for k in BoxKind::ALL {
            let i = k.index();
            let x = b.get(k);
            ui.horizontal(|ui| {
                let (sw, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                ui.painter().rect_stroke(sw.shrink(2.0), CornerRadius::ZERO, Stroke::new(1.5, BOX_COLORS[i]), egui::StrokeKind::Inside);
                ui.checkbox(&mut self.box_shown[i], BOX_TEXTS[i].get()).on_hover_text(BOX_PDF_NAMES[i]);
                let (w, h) = x.size_mm(b.user_unit);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(T::BoxSize.fill(&[&crate::l10n::num(w, 1), &crate::l10n::num(h, 1)])).color(TEXT)).selectable(false));
                });
            });
            let note = if !x.explicit {
                Some(if k == BoxKind::Crop { T::MediaDefault.get() } else { T::BoxDefault.get() })
            } else if b.outside_page(x) {
                Some(T::BoxOutside.get())
            } else {
                None
            };
            if let Some(n) = note {
                ui.horizontal(|ui| {
                    ui.add_space(42.0);
                    ui.add(egui::Label::new(RichText::new(n).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
                });
            }
        }
        if b.user_unit != 1.0 {
            ui.add(egui::Label::new(RichText::new(T::UserUnit.fill(&[&decimal(b.user_unit.to_string())])).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
        }
    }

    fn measure_section(&mut self, ui: &mut egui::Ui) -> bool {
        Self::heading(ui, T::Measure.get());
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.selectable_value(&mut self.mode, Mode::Line, T::Line.get());
            ui.selectable_value(&mut self.mode, Mode::Rect, T::Rect.get());
            ui.selectable_value(&mut self.mode, Mode::Perimeter, T::Perimeter.get());
            ui.selectable_value(&mut self.mode, Mode::Area, T::AreaTool.get());
            ui.selectable_value(&mut self.mode, Mode::Angle, T::AngleTool.get());
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.snap, T::Snap.get());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if (self.measurement.is_some() || self.path.is_some()) && ui.button(T::Clear.get()).clicked() {
                    clear = true;
                }
                if self.measurement.is_some() || self.path.as_ref().is_some_and(|p| p.points.len() > 1) {
                    if ui.button(T::Copy.get()).clicked() {
                        let ctx = self.measure_ctx.as_ref().map(|c| &c.1);
                        ui.ctx().copy_text(measure_text(self.measurement.as_ref(), self.path.as_ref(), ctx));
                    }
                }
            });
        });
        ui.checkbox(&mut self.snap_geometry, T::SnapGeometry.get());
        if let Some((_, _, l)) = self.snap_mark {
            let t = match l {
                SnapLabel::Kind(k) => snap_text(k),
                SnapLabel::Guide => T::SGuide.get().to_owned(),
                SnapLabel::Boxes => T::Snap.get().to_owned(),
            };
            ui.add(egui::Label::new(RichText::new(t).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
        }
        // The drawing's own scale, where a viewport of the page sets one.
        if let Some(c) = self.measure_ctx.as_ref().map(|c| &c.1).filter(|c| c.calibrated()) {
            let scale = if c.measure.ratio.trim().is_empty() { c.viewport.as_ref().and_then(|v| v.name.clone()).unwrap_or_default() } else { c.measure.ratio.clone() };
            Frame::new().fill(ACCENT.gamma_multiply(0.18)).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(6, 2)).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(T::Calibrated.fill(&[&scale])).size(crate::theme::CAPTION).color(*TEXT)).selectable(false));
            });
        }
        if let Some(path) = self.path.clone() {
            self.path_rows(ui, &path);
            return clear;
        }
        match self.measurement {
            None => {
                let hint = match self.mode {
                    Mode::Line | Mode::Rect => T::MeasureHint,
                    Mode::Angle => T::AngleHint,
                    _ => T::PolyHint,
                };
                ui.add(egui::Label::new(RichText::new(hint.get()).color(TEXT_DIM)).wrap());
            }
            Some(m) => {
                if let Some(c) = self.measure_ctx.as_ref().map(|c| &c.1).filter(|c| c.calibrated()) {
                    let v = match m.mode {
                        Mode::Rect => {
                            let (w, h) = (c.distance(m.a, Point::new(m.b.x, m.a.y)), c.distance(m.a, Point::new(m.a.x, m.b.y)));
                            format!("{} × {}", w.text, h.text)
                        }
                        _ => c.distance(m.a, m.b).text,
                    };
                    value_row(ui, &T::InDrawing.fill(&[&v]), "");
                }
                let row = |ui: &mut egui::Ui, label: &str, pt: f64| {
                    let u = measure::units(pt);
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(label).color(TEXT_DIM)).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(T::Mm.fill(&[&crate::l10n::num(u.mm, 2)])).color(TEXT).strong()));
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(T::PtIn.fill(&[&crate::l10n::num(u.pt, 2), &crate::l10n::num(u.inch, 3)])).size(crate::theme::CAPTION).color(TEXT_DIM),
                                )
                                .selectable(false),
                            );
                        });
                    });
                };
                let (w, h) = m.size_pt();
                match m.mode {
                    Mode::Line | Mode::Perimeter | Mode::Area | Mode::Angle => {
                        row(ui, T::Length.get(), m.length_pt());
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new(T::Angle.get()).color(TEXT_DIM)).selectable(false));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(T::Deg.fill(&[&crate::l10n::num(m.angle_deg(), 1)])).color(TEXT)));
                            });
                        });
                        row(ui, T::Width.get(), w);
                        row(ui, T::Height.get(), h);
                    }
                    Mode::Rect => {
                        row(ui, T::Width.get(), w);
                        row(ui, T::Height.get(), h);
                    }
                }
            }
        }
        clear
    }

    fn preview_section(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, T::Preview.get());
        if matches!(self.painters, Some(None)) {
            ui.add(egui::Label::new(RichText::new(T::NoImmediates.get()).color(DANGER)).wrap());
            return;
        }
        self.simulate_ui(ui);
        ui.add(egui::Label::new(RichText::new(T::Plates.get()).color(TEXT_DIM)).selectable(false));
        let readout = self.readout.as_ref().map(|r| r.1.clone());
        for (i, p) in self.plates.iter().enumerate() {
            if i >= self.shown.len() {
                break;
            }
            ui.horizontal(|ui| {
                let (sw, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                ui.painter().rect_filled(sw.shrink(2.0), CornerRadius::same(2), Color32::from_rgb(p.rgb[0], p.rgb[1], p.rgb[2]));
                let label = match p.process.and_then(|k| PROCESS_TEXTS.get(k)) { Some(t) => t.get().to_owned(), None => format!("{}  ({})", p.name, T::ProcessSpot.get()) };
                ui.checkbox(&mut self.shown[i], label);
                if self.plates_oog.get(i).copied().unwrap_or(false) {
                    ui.add(egui::Label::new(RichText::new(T::SpotOog.get()).size(crate::theme::CAPTION).color(WARN)).selectable(false));
                }
                if let Some(v) = readout.as_ref().and_then(|r| r.get(i)) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(format!("{:.0} %", v * 100.0)).color(TEXT)).selectable(false));
                    });
                }
            });
        }
        ui.checkbox(&mut self.gray, T::Gray.get());
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.tac_on, T::Tac.get());
            let r = ui.add(egui::TextEdit::singleline(&mut self.tac_text).desired_width(36.0).margin(Margin::symmetric(4, 2)));
            if r.changed() {
                if let Ok(v) = self.tac_text.trim().replace(',', ".").parse::<f32>() {
                    if (1.0..=1000.0).contains(&v) {
                        self.tac_limit = v;
                    }
                }
            }
            ui.add(egui::Label::new(T::Percent.get()).selectable(false));
        });
        if let Some(r) = &readout {
            let total: f32 = r.iter().sum::<f32>() * 100.0;
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(T::Pointer.get()).color(TEXT_DIM)).selectable(false));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let over = self.tac_on && total > self.tac_limit;
                    let text = format!("{} {total:.0} %", T::Total.get());
                    ui.add(egui::Label::new(RichText::new(text).color(if over { DANGER } else { TEXT }).strong()).selectable(false));
                });
            });
        }
        for line in max_tac_lines(&self.views, self.readout.as_ref().map(|r| r.0)) {
            ui.add(egui::Label::new(RichText::new(line).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
        }
        let mut retry = false;
        if let Some((_, _, _, why)) = &self.failed {
            ui.add(egui::Label::new(RichText::new(T::RenderFailed.fill(&[why])).color(DANGER)).wrap());
            retry = ui.button(T::Retry.get()).clicked();
        } else if self.pending.is_some() || self.outstanding {
            ui.add(egui::Label::new(RichText::new(T::Rendering.get()).color(ACCENT)).selectable(false));
        }
        if retry {
            self.failed = None;
            self.want_frame = true;
            self.change += 1;
        }
        let n = self.notes;
        let notes: Vec<&str> = [
            (n.rgb_converted && !n.rgb_profile, T::NRgb.get()),
            (n.rgb_converted && n.rgb_profile, T::NRgbProfile.get()),
            (n.knockout, T::NKnockout.get()),
            (n.soft_mask, T::NSoftmask.get()),
            (n.blend_modes, T::NBlend.get()),
            (n.reduced_images, T::NReduced.get()),
            (n.missing_images, T::NMissing.get()),
            (n.tiling_capped, T::NTiling.get()),
            (n.pattern_stencil, T::NStencil.get()),
        ]
        .into_iter()
        .filter_map(|(on, t)| on.then_some(t))
        .collect();
        if !notes.is_empty() {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(T::Approx.get()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
            for t in notes {
                ui.add(egui::Label::new(RichText::new(format!("· {t}")).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
            }
        }
    }

    fn info_dialog(&mut self, ctx: &egui::Context) {
        let frame = crate::toolkit::dialog_frame(ctx);
        let info: Option<PrintInfo> = self.info.as_ref().and_then(|i| i.state.lock().unwrap().clone());
        let finished = self.info.as_ref().is_some_and(|i| i.finished.load(Ordering::Acquire));
        let mut open_preflight = false;
        let width = crate::toolkit::dialog_width(ctx, 620.0);
        let body_h = (ctx.content_rect().height() - 180.0).clamp(360.0, 620.0);
        let r = egui::Modal::new(Id::unique("pdfrust-print-info")).frame(frame).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.add(egui::Label::new(RichText::new(T::ITitle.get()).font(crate::theme::semibold(crate::theme::TITLE)).color(*crate::theme::TEXT_STRONG)).selectable(false));
            crate::a11y::dialog_title(ui, T::ITitle.get());
            ui.add_space(4.0);
            match &info {
                None => {
                    ui.add(egui::Label::new(RichText::new(T::IWait.get()).color(TEXT_DIM)).selectable(false));
                }
                Some(info) => {
                    if !finished {
                        let t = T::IGathering.fill(&[&(info.pages_done + 1).min(info.pages_total), &info.pages_total]);
                        // Still gathering: the figures are not complete yet.
                        ui.add(egui::Label::new(RichText::new(t).color(*crate::theme::WARN)).selectable(false));
                    }
                    open_preflight = crate::toolkit::scroll(ui, "pdfrust-print-info-body", body_h, |ui| info_body(ui, info));
                }
            }
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| ui.button(T::Close.get()).clicked()).inner
        });
        if open_preflight {
            self.preflight_on = true;
        }
        if r.inner || r.should_close() || open_preflight {
            self.info_open = false;
            self.change += 1;
        }
    }
}

/// A label on the left, a value on the right (strong), and an optional
/// second line in small print.
fn value_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(label).color(TEXT_DIM)).wrap());
        if !value.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(value).color(TEXT).strong()));
            });
        }
    });
}

fn small(ui: &mut egui::Ui, s: &str, c: Color32) {
    ui.add(egui::Label::new(RichText::new(s).size(crate::theme::CAPTION).color(c)).wrap());
}

fn snap_text(k: SnapKind) -> String {
    let b = |k: BoxKind| BOX_PDF_NAMES[k.index()];
    match k {
        SnapKind::Endpoint => T::SEnd.get().to_owned(),
        SnapKind::Midpoint => T::SMid.get().to_owned(),
        SnapKind::Intersection => T::SInter.get().to_owned(),
        SnapKind::BoxCorner(k) => T::SCorner.fill(&[&b(k)]),
        SnapKind::BoxEdge(k) => T::SEdge.fill(&[&b(k)]),
        SnapKind::OnPath => T::SPath.get().to_owned(),
    }
}

/// "12.34 mm (34.98 pt, 0.486 in)".
fn length_text(pt: f64) -> String {
    let u = measure::units(pt);
    format!("{} mm ({} pt, {} in)", crate::l10n::num(u.mm, 2), crate::l10n::num(u.pt, 2), crate::l10n::num(u.inch, 3))
}

/// The measured values as text, one per line (Copy), with the drawing's
/// calibrated values when its viewport has a measure.
fn measure_text(m: Option<&Measurement>, path: Option<&PointPath>, ctx: Option<&MeasureContext>) -> String {
    let mut lines: Vec<String> = Vec::new();
    let cal = ctx.filter(|c| c.calibrated());
    if let Some(c) = cal {
        lines.push(T::Calibrated.fill(&[&c.measure.ratio]));
    }
    // (No "-0.0" for a level line.)
    let deg = |v: f64| T::Deg.fill(&[&crate::l10n::num(if v.abs() < 0.05 { 0.0 } else { v }, 1)]);
    if let Some(p) = path {
        let pts = p.shown();
        match p.mode {
            Mode::Angle => {
                if let Some(a) = p.angle_deg() {
                    lines.push(format!("{}: {}", T::AngleTool.get(), deg(a)));
                }
            }
            Mode::Area => {
                let mm2 = p.area_pt2() * measure::MM_PER_PT * measure::MM_PER_PT;
                lines.push(format!("{}: {}", T::PathArea.get(), T::Mm2.fill(&[&crate::l10n::num(mm2, 2)])));
                lines.push(format!("{}: {}", T::Perimeter.get(), length_text(p.length_pt())));
                if let Some(c) = cal {
                    lines.push(T::InDrawing.fill(&[&format!("{}, {}", c.area(&pts).text, c.perimeter(&pts, true).text)]));
                }
            }
            _ => {
                lines.push(format!("{}: {}", T::PathLength.get(), length_text(p.length_pt())));
                if let Some(c) = cal {
                    lines.push(T::InDrawing.fill(&[&c.perimeter(&pts, false).text]));
                }
            }
        }
        lines.push(T::Points.fill(&[&pts.len()]));
    } else if let Some(m) = m {
        let (w, h) = m.size_pt();
        if m.mode != Mode::Rect {
            lines.push(format!("{}: {}", T::Length.get(), length_text(m.length_pt())));
            lines.push(format!("{}: {}", T::Angle.get(), deg(m.angle_deg())));
        }
        lines.push(format!("{}: {}", T::Width.get(), length_text(w)));
        lines.push(format!("{}: {}", T::Height.get(), length_text(h)));
        if let Some(c) = cal {
            lines.push(T::InDrawing.fill(&[&c.distance(m.a, m.b).text]));
        }
    }
    lines.join("\n")
}

impl Prepress {
    /// "Simulate": the profile the preview proofs with, and how.
    fn simulate_ui(&mut self, ui: &mut egui::Ui) {
        let label = |s: &Source| match s {
            Source::Off => T::SimOff.get().to_owned(),
            Source::Intent => T::SimIntent.get().to_owned(),
            Source::File(p) => proof::file_label(p),
        };
        let mut choice: Option<Source> = None;
        let mut pick = false;
        let recent = prefs::get().recent_profiles;
        let current = self.proof.source.clone();
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(T::Simulate.get()).color(TEXT_DIM)).selectable(false));
            egui::ComboBox::from_id_salt("prepress-simulate").width(200.0).selected_text(label(&current)).show_ui(ui, |ui| {
                for s in [Source::Off, Source::Intent] {
                    if ui.selectable_label(current == s, label(&s)).clicked() {
                        choice = Some(s);
                    }
                }
                if !recent.is_empty() {
                    ui.separator();
                    ui.add(egui::Label::new(RichText::new(T::SimRecent.get()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
                    for p in &recent {
                        let s = Source::File(p.clone());
                        if ui.selectable_label(current == s, label(&s)).on_hover_text(p.display().to_string()).clicked() {
                            choice = Some(s);
                        }
                    }
                }
                let system: Vec<PathBuf> = self.proof.system_profiles().iter().filter(|p| !recent.contains(p)).cloned().collect();
                if !system.is_empty() {
                    ui.separator();
                    ui.add(egui::Label::new(RichText::new(T::SimSuggested.get()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
                    for p in system {
                        let s = Source::File(p.clone());
                        if ui.selectable_label(current == s, label(&s)).on_hover_text(p.display().to_string()).clicked() {
                            choice = Some(s);
                        }
                    }
                }
                ui.separator();
                if ui.selectable_label(false, T::SimFile.get()).clicked() {
                    pick = true;
                }
            });
        });
        if let Some(w) = self.wake.clone() {
            if let Some(s) = choice {
                let doc = self.doc.clone();
                self.proof.choose(s, doc.as_ref(), &w);
                self.change += 1;
            }
            if pick {
                self.proof.pick_file(&w);
            }
        }
        if self.proof.loading() {
            small(ui, T::SimLoading.get(), *ACCENT);
        }
        if let Some(e) = &self.proof.error {
            small(ui, e, *DANGER);
        }
        if self.proof.source == Source::Off {
            return;
        }
        if let Some(p) = &self.proof.profile {
            small(ui, &p.description(), *TEXT_DIM);
        }
        intent_combo(ui, "prepress-proof-intent", &mut self.proof.intent);
        ui.add_enabled(self.proof.intent == ProofIntent::RelativeColorimetric, egui::Checkbox::new(&mut self.proof.bpc, T::Bpc.get()));
        ui.checkbox(&mut self.proof.paper_white, T::PaperWhite.get());
        ui.add_enabled(!self.proof.paper_white, egui::Checkbox::new(&mut self.proof.black_ink, T::BlackInk.get()));
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.proof.gamut, T::GamutWarn.get());
            ui.color_edit_button_srgb(&mut self.proof.gamut_color);
        });
    }

    /// The values of a measurement through points.
    fn path_rows(&mut self, ui: &mut egui::Ui, path: &PointPath) {
        let ctx = self.measure_ctx.as_ref().filter(|c| c.0 == path.page).map(|c| &c.1).filter(|c| c.calibrated());
        let pts = path.shown();
        let mm = |pt: f64| T::Mm.fill(&[&crate::l10n::num(measure::units(pt).mm, 2)]);
        match path.mode {
            Mode::Angle => {
                let a = path.angle_deg().map_or_else(|| "–".to_owned(), |a| T::Deg.fill(&[&crate::l10n::num(a, 1)]));
                value_row(ui, T::AngleTool.get(), &a);
            }
            Mode::Area => {
                let mm2 = path.area_pt2() * measure::MM_PER_PT * measure::MM_PER_PT;
                value_row(ui, T::PathArea.get(), &T::Mm2.fill(&[&crate::l10n::num(mm2, 2)]));
                value_row(ui, T::Perimeter.get(), &mm(path.length_pt()));
                if let Some(c) = ctx.filter(|_| pts.len() >= 3) {
                    small(ui, &T::InDrawing.fill(&[&format!("{}, {}", c.area(&pts).text, c.perimeter(&pts, true).text)]), *TEXT);
                }
            }
            _ => {
                value_row(ui, T::PathLength.get(), &mm(path.length_pt()));
                let u = measure::units(path.length_pt());
                small(ui, &T::PtIn.fill(&[&crate::l10n::num(u.pt, 2), &crate::l10n::num(u.inch, 3)]), *TEXT_DIM);
                if let Some(c) = ctx.filter(|_| pts.len() >= 2) {
                    small(ui, &T::InDrawing.fill(&[&c.perimeter(&pts, false).text]), *TEXT);
                }
            }
        }
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(T::Points.fill(&[&path.points.len()])).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
            if !path.done {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(path.can_finish(), egui::Button::new(T::Finish.get())).clicked() {
                        self.finish_path();
                    }
                });
            }
        });
        if !path.done {
            let hint = if path.mode == Mode::Angle { T::AngleHint } else { T::PolyHint };
            small(ui, hint.get(), *TEXT_DIM);
        }
    }

    fn inspect_section(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, T::Inspect.get());
        let mut select = None;
        let mut copy = None;
        match &self.hits {
            None => small(ui, T::InspectHint.get(), *TEXT_DIM),
            Some((_, _, Err(e))) => small(ui, &T::InspectFailed.fill(&[e]), *DANGER),
            Some((page, p, Ok(v))) => {
                let mm = |x: f64| crate::l10n::num(x * measure::MM_PER_PT, 1);
                small(ui, &T::InspectAt.fill(&[&(page + 1), &mm(p.x), &mm(p.y)]), *TEXT_DIM);
                if v.is_empty() {
                    small(ui, T::InspectNothing.get(), *TEXT);
                }
                // No scroll area of its own: the panel's body scrolls (one
                // nested in another collapses to a few lines).
                for (i, o) in v.iter().enumerate() {
                    let on = self.selected == Some(i);
                    ui.horizontal(|ui| {
                        let (sw, _) = ui.allocate_exact_size(Vec2::new(12.0, 12.0), Sense::hover());
                        match inspect::swatch(o.fill.as_ref().or(o.stroke.as_ref())) {
                            Some(c) => {
                                ui.painter().rect_filled(sw.shrink(1.0), CornerRadius::same(2), Color32::from_rgb(c[0], c[1], c[2]));
                            }
                            None => {
                                ui.painter().rect_stroke(sw.shrink(1.5), CornerRadius::same(2), Stroke::new(1.0, *TEXT_DIM), egui::StrokeKind::Inside);
                            }
                        }
                        if ui.selectable_label(on, inspect::summary(o)).clicked() {
                            select = Some(if on { None } else { Some(i) });
                        }
                    });
                    if on {
                        egui::Grid::new(("prepress-inspect-rows", i)).num_columns(2).spacing([10.0, 3.0]).show(ui, |ui| {
                            for r in inspect::rows(o, LOW_PPI) {
                                ui.add(egui::Label::new(RichText::new(r.key).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
                                ui.add(egui::Label::new(RichText::new(r.value).size(crate::theme::CAPTION).color(if r.warn { *WARN } else { *TEXT })).wrap());
                                ui.end_row();
                            }
                        });
                        if ui.button(T::CopyDetails.get()).clicked() {
                            copy = Some(inspect::details_text(o, LOW_PPI));
                        }
                    }
                }
            }
        }
        if self.hit_pending.is_some() {
            small(ui, T::InspectReading.get(), *ACCENT);
        }
        if let Some(s) = select {
            self.selected = s;
            self.change += 1;
        }
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
        }
    }

    fn rulers_section(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, T::Rulers.get());
        let before = self.unit;
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(T::RulerUnit.get()).color(TEXT_DIM)).selectable(false));
            for u in RulerUnit::ALL {
                ui.selectable_value(&mut self.unit, u, u.code());
            }
        });
        if self.unit != before {
            let u = self.unit;
            prefs::update(|p| p.ruler_unit = u);
        }
        small(ui, T::GuidesHint.get(), *TEXT_DIM);
        if !self.guides.is_empty() {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(T::GuidesCount.fill(&[&self.guides.len()])).color(TEXT)).selectable(false));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(T::ClearGuides.get()).clicked() {
                        self.guides.clear();
                        self.change += 1;
                    }
                });
            });
        }
    }

    fn preflight_section(&mut self, ui: &mut egui::Ui, actions: &mut Vec<crate::ui::UiAction>) {
        Self::heading(ui, T::Preflight.get());
        let profiles = preflight::profiles(&self.pf_loaded);
        self.pf_choice = self.pf_choice.min(profiles.len().saturating_sub(1));
        let running = self.pf_job.as_ref().is_some_and(|j| !j.is_finished());
        let wake = self.wake.clone();
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(T::PfProfile.get()).color(TEXT_DIM)).selectable(false));
            egui::ComboBox::from_id_salt("prepress-pf-profile").width(180.0).selected_text(profiles[self.pf_choice].name.clone()).show_ui(ui, |ui| {
                for (i, p) in profiles.iter().enumerate() {
                    if ui.selectable_label(i == self.pf_choice, &p.name).clicked() {
                        self.pf_choice = i;
                        self.pf_chosen = true;
                    }
                }
            });
            let idle = self.pf_task.is_none();
            if ui.add_enabled(idle, egui::Button::new(T::PfLoad.get())).clicked() {
                if let Some(w) = &wake {
                    self.pf_task = crate::toolkit::Task::spawn(w, "pdfrust-preflight-file", |_| {
                        let Some(path) = crate::toolkit::open_dialog(T::PfLoadTitle.get(), T::PfFilter.get(), &["txt", "preflight"], None) else {
                            return PfFile::Cancelled;
                        };
                        PfFile::Loaded(std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| PreflightProfile::from_text(&t)))
                    });
                }
            }
            if ui.add_enabled(idle, egui::Button::new(T::PfSave.get())).clicked() {
                if let Some(w) = &wake {
                    let p = profiles[self.pf_choice].clone();
                    self.pf_task = crate::toolkit::Task::spawn(w, "pdfrust-preflight-file", move |_| {
                        let name = format!("{}.txt", p.name.replace(['/', '\\', ':'], "-"));
                        let Some(path) = crate::toolkit::save_dialog(T::PfSaveTitle.get(), T::PfFilter.get(), &["txt"], None, &name) else {
                            return PfFile::Cancelled;
                        };
                        PfFile::Saved(std::fs::write(&path, p.to_text()).map_err(|e| e.to_string()))
                    });
                }
            }
        });
        if let Some(m) = &self.pf_message {
            small(ui, m, *DANGER);
        }
        ui.horizontal(|ui| {
            if running {
                if ui.button(T::PfCancel.get()).clicked() {
                    if let Some(j) = &self.pf_job {
                        j.cancel();
                    }
                }
            } else if crate::toolkit::primary(ui, T::PfRun.get()).clicked() {
                if let (Some(doc), Some(w)) = (self.doc.clone(), wake.clone()) {
                    self.pf_job = Some(PreflightJob::start(self.doc_gen, Subject::Shown(doc), profiles[self.pf_choice].clone(), w));
                    self.pf_seen = usize::MAX;
                    self.pf_chosen = true;
                    self.pf_highlight = None;
                }
            }
        });
        self.preflight_report(ui);
        self.fixups_section(ui, actions);
    }

    fn preflight_report(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.pf_job else { return };
        let report = job.snapshot();
        let finished = job.is_finished();
        let file = job.file.clone();
        // Findings lead to pages of the shown document only.
        let shown = file.is_none() && job.doc_gen == self.doc_gen;
        if let Some(e) = job.error.lock().ok().and_then(|g| g.clone()) {
            small(ui, &T::PfFileFailed.fill(&[&e]), *DANGER);
            return;
        }
        if let Some(f) = &file {
            small(ui, &T::PfResultOf.fill(&[&crate::toolkit::file_name(f)]), *TEXT_DIM);
        }
        let Some(r) = report else {
            small(ui, T::IWait.get(), *ACCENT);
            return;
        };
        if !finished {
            small(ui, &T::PfProgress.fill(&[&(r.pages_checked + 1).min(r.pages_total.max(1)), &r.pages_total]), *ACCENT);
        } else if r.cancelled {
            small(ui, &T::PfCancelled.fill(&[&r.pages_checked, &r.pages_total]), *WARN);
        }
        if finished {
            let (t, c) = if r.passed() { (T::PfPassed.get(), *GOOD) } else { (T::PfNotPassed.get(), *DANGER) };
            ui.add(egui::Label::new(RichText::new(t).color(c).strong()).selectable(false));
        }
        small(ui, &T::PfSummary.fill(&[&r.count(Severity::Error), &r.count(Severity::Warning), &r.count(Severity::Info)]), *TEXT);
        let mut chosen: Option<(usize, Option<Rect>)> = None;
        let groups = preflight::groups(&r);
        let few = groups.len() <= 4;
        // No scroll area of its own: the panel's body scrolls (one nested
        // in another collapses to a few lines).
        ui.add_space(2.0);
        for g in &groups {
            let color = match g.severity {
                Severity::Error => *DANGER,
                Severity::Warning => *WARN,
                Severity::Info => *TEXT_DIM,
            };
            let title = RichText::new(format!("{} · {} ({})", preflight::severity_text(g.severity), preflight::check_text(g.check), g.findings.len())).color(color);
            egui::CollapsingHeader::new(title).id_salt(("prepress-pf-group", g.severity as u8, g.check.name())).default_open(few && g.severity == Severity::Error).show(ui, |ui| {
                for &i in g.findings.iter().take(200) {
                    let f = &r.findings[i];
                    let at = f.page.map_or_else(|| T::PfDocument.get().to_owned(), |p| T::PfPage.fill(&[&(p + 1)]));
                    let text = RichText::new(format!("{at} · {}", f.message)).size(crate::theme::CAPTION).color(*TEXT);
                    let go = shown && f.page.is_some();
                    let on = go && self.pf_highlight.is_some_and(|(p, b)| Some(p) == f.page && Some(b) == f.bbox);
                    let resp = ui.add_enabled(go, egui::Button::selectable(on, text).wrap());
                    if resp.clicked() {
                        chosen = f.page.map(|p| (p, f.bbox));
                    }
                }
                if g.findings.len() > 200 {
                    small(ui, T::IMore.get(), *TEXT_DIM);
                }
            });
        }
        if let Some((page, bbox)) = chosen {
            self.goto = Some(page);
            self.pf_highlight = bbox.map(|b| (page, b));
            self.change += 1;
        }
        if finished {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(T::PfCopy.get()).clicked() {
                    ui.ctx().copy_text(r.to_text());
                }
                if ui.add_enabled(self.pf_task.is_none(), egui::Button::new(T::PfSaveReport.get())).clicked() {
                    if let Some(w) = &self.wake {
                        let text = r.to_text();
                        let dir = self.file.as_ref().and_then(|f| f.parent().map(Path::to_path_buf));
                        let stem = file.as_ref().or(self.file.as_ref()).map_or_else(|| "document".to_owned(), |f| crate::toolkit::stem(f));
                        self.pf_task = crate::toolkit::Task::spawn(w, "pdfrust-preflight-file", move |_| {
                            let name = format!("{stem}-preflight.txt");
                            let Some(path) = crate::toolkit::save_dialog(T::PfSaveTitle.get(), T::PfReportFilter.get(), &["txt"], dir, &name) else {
                                return PfFile::Cancelled;
                            };
                            PfFile::Saved(std::fs::write(&path, text).map_err(|e| e.to_string()))
                        });
                    }
                }
            });
        }
    }

    fn fixups_section(&mut self, ui: &mut egui::Ui, actions: &mut Vec<crate::ui::UiAction>) {
        ui.add_space(4.0);
        let resp = egui::CollapsingHeader::new(RichText::new(T::FxHeading.get().to_uppercase()).size(crate::theme::CAPTION).color(*TEXT_DIM))
            .id_salt("prepress-fixups")
            .default_open(self.fix.open)
            .show(ui, |ui| self.fixups_body(ui, actions));
        self.fix.open = resp.body_returned.is_some();
    }

    fn fixups_body(&mut self, ui: &mut egui::Ui, actions: &mut Vec<crate::ui::UiAction>) {
        let Some(wake) = self.wake.clone() else { return };
        if let Some((d, rep)) = &self.fix.done {
            let line = match rep {
                Some(r) if r.changes == 0 => T::FxNoChanges.get().to_owned(),
                Some(r) => T::FxChanges.fill(&[&r.changes, &r.pages_changed, &r.forms, &r.patterns, &r.appearances]),
                None => String::new(),
            };
            if !line.is_empty() {
                small(ui, &line, *TEXT);
            }
            let d = d.clone();
            if crate::toolkit::done_ui(ui, &d, actions) {
                self.fix.done = None;
                self.fix.flow = None;
            }
            return;
        }
        let busy = self.fix.flow.as_ref().is_some_and(|f| !f.idle());
        ui.add_enabled_ui(!busy, |ui| {
            for k in FixKind::ALL {
                let label = match k {
                    FixKind::RgbToCmyk => T::FxRgb,
                    FixKind::SpotToProcess => T::FxSpot,
                    FixKind::BlackOverprint => T::FxBlack,
                    FixKind::WhiteOverprint => T::FxWhite,
                    FixKind::Marks => T::FxMarks,
                };
                ui.radio_value(&mut self.fix.kind, k, label.get());
            }
            ui.add_space(2.0);
            if self.fix.kind.converts() {
                let proof = self.proof.profile.clone().filter(|_| self.proof.source != Source::Off);
                if proof.is_none() {
                    self.fix.with_proof = false;
                }
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(T::FxWith.get()).color(TEXT_DIM)).selectable(false));
                    egui::ComboBox::from_id_salt("prepress-fx-with")
                        .width(190.0)
                        .selected_text(match (&proof, self.fix.with_proof) {
                            (Some(p), true) => T::FxWithProof.fill(&[&p.description()]),
                            _ => T::FxWithIntent.get().to_owned(),
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.fix.with_proof, false, T::FxWithIntent.get());
                            if let Some(p) = &proof {
                                ui.selectable_value(&mut self.fix.with_proof, true, T::FxWithProof.fill(&[&p.description()]));
                            }
                        });
                });
                intent_combo(ui, "prepress-fx-intent", &mut self.fix.intent);
            }
            if self.fix.kind == FixKind::SpotToProcess {
                if self.fix.spots.is_empty() && self.fix.spots_job.is_none() {
                    if let Some(doc) = self.doc.clone() {
                        self.fix.spots_job = Some(InfoJob::start(self.doc_gen, doc, wake.clone()));
                    }
                }
                small(ui, T::FxSpots.get(), *TEXT_DIM);
                if self.fix.spots_job.is_some() {
                    small(ui, T::FxReadingSpots.get(), *ACCENT);
                } else if self.fix.spots.is_empty() {
                    small(ui, T::FxNoSpots.get(), *TEXT);
                }
                for (name, on) in &mut self.fix.spots {
                    ui.checkbox(on, name.as_str());
                }
            }
            if self.fix.kind == FixKind::Marks {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.fix.marks.crop, T::FxCrop.get());
                    ui.checkbox(&mut self.fix.marks.bleed, T::FxBleedMarks.get());
                });
                let labels = [T::FxLength, T::FxOffset, T::FxLine];
                for (i, l) in labels.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(l.get()).color(TEXT_DIM)).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(egui::Label::new("mm").selectable(false));
                            let mut v = 0.0;
                            if crate::toolkit::num_field(ui, &mut v, &mut self.fix.mark_texts[i], 52.0) && v > 0.0 {
                                let pt = v / measure::MM_PER_PT;
                                match i {
                                    0 => self.fix.marks.length = pt,
                                    1 => self.fix.marks.offset = pt,
                                    _ => self.fix.marks.line_width = pt,
                                }
                            }
                        });
                    });
                }
            }
        });
        if self.file.is_none() {
            small(ui, T::FxNeedFile.get(), *TEXT_DIM);
            return;
        }
        if let Some(flow) = &mut self.fix.flow {
            flow.status_ui(ui);
        }
        let drew = match &mut self.fix.flow {
            Some(flow) => {
                let mut drew = false;
                ui.horizontal(|ui| drew = flow.buttons(ui, &wake));
                drew
            }
            None => false,
        };
        if !drew && !busy {
            let ok = self.fix.kind != FixKind::SpotToProcess || self.fix.spots.iter().any(|s| s.1);
            if ui.add_enabled(ok, egui::Button::new(T::FxApply.get())).clicked() {
                self.start_fixup(&wake);
            }
        }
        if self.pf_chosen {
            small(ui, T::FxPreflightOfResult.get(), *TEXT_DIM);
        }
    }

    fn start_fixup(&mut self, wake: &Wake) {
        let (Some(src), Some(doc)) = (self.file.clone(), self.doc.clone()) else { return };
        let kind = self.fix.kind;
        let spots = (kind == FixKind::SpotToProcess).then(|| self.fix.spots.iter().filter(|s| s.1).map(|s| s.0.clone()).collect());
        let profile = if self.fix.with_proof && self.proof.source != Source::Off { self.proof.profile.clone() } else { None };
        let plan = fixups::Plan { kind, src: src.clone(), doc, profile, intent: self.fix.intent, bpc: self.proof.bpc, spots, marks: self.fix.marks };
        *self.fix.report.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let password = self.password.as_ref().map(|p| p.as_str()).filter(|p| !p.is_empty());
        let mut flow = crate::toolkit::WriteFlow::new(password);
        let target = crate::toolkit::Target::AskFile { dir: src.parent().map(Path::to_path_buf), name: fixups::fixed_name(&src) };
        flow.start_out(wake, vec![src], target, plan.job(self.fix.report.clone()));
        self.fix.flow = Some(flow);
        self.change += 1;
    }
}

/// A rendering intent chooser.
fn intent_combo(ui: &mut egui::Ui, id: &str, intent: &mut ProofIntent) {
    let text = |i: ProofIntent| match i {
        ProofIntent::Perceptual => T::IntentPerceptual.get(),
        ProofIntent::RelativeColorimetric => T::IntentRelative.get(),
        ProofIntent::Saturation => T::IntentSaturation.get(),
        ProofIntent::AbsoluteColorimetric => T::IntentAbsolute.get(),
    };
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(T::RenderIntent.get()).color(TEXT_DIM)).selectable(false));
        egui::ComboBox::from_id_salt(id).width(160.0).selected_text(text(*intent)).show_ui(ui, |ui| {
            for i in ProofIntent::ALL {
                ui.selectable_value(intent, i, text(i));
            }
        });
    });
}

fn kv(ui: &mut egui::Ui, k: &str, v: String) {
    ui.add(egui::Label::new(RichText::new(k).color(TEXT_DIM)).selectable(false));
    ui.add(egui::Label::new(RichText::new(v).color(TEXT)).wrap());
    ui.end_row();
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.add(egui::Label::new(RichText::new(title.to_uppercase()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
}

/// The bleed in words: one number, the four sides, or "none".
fn bleed_text(g: &pdfrust_scene::prepress::Geometry) -> String {
    let n = |v: f64| crate::l10n::num(v, 1);
    match g.uniform_bleed() {
        Some(b) if b < pdfrust_scene::prepress::Geometry::EPS_MM => T::NoBleed.get().to_owned(),
        Some(b) => T::Mm.fill(&[&n(b)]),
        None => {
            let [l, t, r, bo] = g.bleed_mm;
            T::BleedSides.fill(&[&n(l), &n(t), &n(r), &n(bo)])
        }
    }
}

/// Final size and bleed at the top of the page box section.
fn geometry_summary(ui: &mut egui::Ui, g: &pdfrust_scene::prepress::Geometry) {
    let row = |ui: &mut egui::Ui, k: &str, v: String, color: egui::Color32| {
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(k).color(TEXT_DIM)).selectable(false));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(v).color(color).strong()).wrap());
            });
        });
    };
    let size = T::BoxSize.fill(&[&crate::l10n::num(g.trim_mm.0, 1), &crate::l10n::num(g.trim_mm.1, 1)]);
    row(ui, T::FinalSize.get(), size, *TEXT);
    row(ui, T::Bleed.get(), bleed_text(g), if g.lacks_bleed() { *DANGER } else { *TEXT });
    let note = |ui: &mut egui::Ui, t: &str, c: egui::Color32| {
        ui.add(egui::Label::new(RichText::new(t).size(crate::theme::CAPTION).color(c)).wrap());
    };
    if g.lacks_bleed() {
        note(ui, T::NoBleedHint.get(), *WARN);
    } else if !g.bleed_set {
        note(ui, T::BleedUnset.get(), *TEXT_DIM);
    }
    if !g.trim_set {
        note(ui, T::TrimUnset.get(), *TEXT_DIM);
    }
}

/// The highest ink coverage of the rendered pages (cached on each render,
/// not scanned per frame): the page under the pointer if it has a preview,
/// else every page shown, in page order.
fn max_tac_lines(views: &HashMap<usize, PageView>, pointer_page: Option<usize>) -> Vec<String> {
    let mut pages: Vec<usize> = match pointer_page.filter(|p| views.contains_key(p)) {
        Some(p) => vec![p],
        None => views.keys().copied().collect(),
    };
    pages.sort_unstable();
    let pct = |p: usize| format!("{:.0}", views[&p].seps.max_tac());
    match pages.as_slice() {
        [] => Vec::new(),
        [p] if views.len() == 1 => vec![T::MaxTac.fill(&[&pct(*p)])],
        _ => pages.iter().map(|&p| T::MaxTacPage.fill(&[&pct(p), &(p + 1)])).collect(),
    }
}

/// The checks the information dialog still makes itself: those preflight
/// does not (bleed, TrimBox, output intent, fonts, image resolution and RGB
/// colour are preflight checks now, see `preflight.rs`).
fn checks(info: &PrintInfo) -> Vec<String> {
    let mut out = Vec::new();
    let rgb_groups: Vec<&str> = info.group_spaces.iter().filter(|s| s.contains("RGB")).map(String::as_str).collect();
    if !rgb_groups.is_empty() {
        out.push(T::WGroupRgb.fill(&[&rgb_groups.join(", ")]));
    }
    out
}

/// The dialog's content; `true` when "Open preflight" was clicked.
fn info_body(ui: &mut egui::Ui, info: &PrintInfo) -> bool {
    section(ui, T::IChecks.get());
    let mut open = false;
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(RichText::new(T::IPreflightLink.get()).color(TEXT)).wrap());
        open = ui.link(T::IOpenPreflight.get()).clicked();
    });
    for w in &checks(info) {
        ui.add(egui::Label::new(RichText::new(format!("•  {w}")).color(WARN)).wrap());
    }
    section(ui, T::IGeometry.get());
    let mut i = 0;
    while i < info.geometry.len() {
        let g = info.geometry[i];
        let mut j = i + 1;
        while j < info.geometry.len() && info.geometry[j].same_as(&g) {
            j += 1;
        }
        let pages = if j - i == 1 { T::IPageOne.fill(&[&(i + 1)]) } else { T::IPageRange.fill(&[&(i + 1), &j]) };
        let row = T::IGeoRow.fill(&[&crate::l10n::num(g.trim_mm.0, 1), &crate::l10n::num(g.trim_mm.1, 1), &bleed_text(&g)]);
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(pages).color(TEXT_DIM)).selectable(false));
            ui.add(egui::Label::new(RichText::new(row).color(if g.lacks_bleed() { DANGER } else { TEXT })).wrap());
        });
        i = j;
    }
    section(ui, T::IDocument.get());
    egui::Grid::new("print-info-doc").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
        kv(ui, T::IVersion.get(), info.pdf_version.clone());
        let x = match (&info.pdfx_version, &info.pdfx_conformance) {
            (Some(v), Some(c)) if c != v => format!("{v} ({c})"),
            (Some(v), _) => v.clone(),
            (None, _) => T::INotPdfx.get().to_owned(),
        };
        kv(ui, T::IPdfx.get(), x);
        if let Some(t) = &info.trapped {
            kv(ui, T::ITrapped.get(), t.clone());
        }
    });
    section(ui, T::IIntents.get());
    if info.output_intents.is_empty() {
        ui.add(egui::Label::new(RichText::new(T::INone.get()).color(TEXT)).selectable(false));
    }
    for oi in &info.output_intents {
        let mut parts: Vec<String> = vec![oi.subtype.clone()];
        parts.extend(oi.condition_identifier.clone());
        parts.extend(oi.condition.clone());
        parts.extend(oi.info.clone().filter(|i| Some(i) != oi.condition.as_ref()));
        ui.add(egui::Label::new(RichText::new(parts.join(" · ")).color(TEXT)).wrap());
        let p = match &oi.profile {
            Some(p) => format!("{}: {} ({}, ICC {})", T::IProfile.get(), p.description.clone().unwrap_or_default(), p.color_space, p.version),
            None => T::INoProfile.get().to_owned(),
        };
        ui.add(egui::Label::new(RichText::new(p).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
    }
    section(ui, T::IFonts.get());
    let fs = T::IFontsSummary.fill(&[&info.fonts.len(), &info.unembedded_fonts()]);
    ui.add(egui::Label::new(RichText::new(fs).color(if info.unembedded_fonts() > 0 { DANGER } else { TEXT })).selectable(false));
    for f in &info.fonts {
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(&f.name).color(TEXT)));
            ui.add(egui::Label::new(RichText::new(&f.subtype).color(TEXT_DIM)).selectable(false));
            let (t, c) = match (f.embedded, f.subset) {
                (true, true) => (T::IEmbeddedSubset.get(), TEXT_DIM),
                (true, false) => (T::IEmbedded.get(), TEXT_DIM),
                (false, _) => (T::INotEmbedded.get(), DANGER),
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(t).color(c)).selectable(false));
            });
        });
    }
    section(ui, T::IImages.get());
    let is = T::IImagesSummary.fill(&[&info.images.len(), &info.low_res_images(), &format!("{LOW_PPI:.0}")]);
    ui.add(egui::Label::new(RichText::new(is).color(if info.low_res_images() > 0 { DANGER } else { TEXT })).selectable(false));
    for im in &info.images {
        ui.horizontal(|ui| {
            let row = T::IImageRow.fill(&[
                &(im.page + 1),
                &im.pixels.0,
                &im.pixels.1,
                &crate::l10n::num(im.size_mm.0, 1),
                &crate::l10n::num(im.size_mm.1, 1),
            ]);
            ui.add(egui::Label::new(RichText::new(row).color(TEXT)).selectable(false));
            ui.add(egui::Label::new(RichText::new(&im.color_space).color(TEXT_DIM)).selectable(false));
            let ppi = T::IPpi.fill(&[&format!("{:.0}", im.min_ppi())]);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(ppi).color(if im.low_res() { DANGER } else { TEXT })).selectable(false));
            });
        });
    }
    if info.images_truncated {
        ui.add(egui::Label::new(RichText::new(T::IMore.get()).color(TEXT_DIM)).selectable(false));
    }
    section(ui, T::ISpaces.get());
    let spaces: Vec<String> = info.color_spaces.iter().map(|(n, c)| format!("{n} ({c})")).collect();
    ui.add(egui::Label::new(RichText::new(if spaces.is_empty() { T::INone.get().to_owned() } else { spaces.join(", ") }).color(TEXT)).wrap());
    if !info.group_spaces.is_empty() {
        section(ui, T::IGroupSpaces.get());
        ui.add(egui::Label::new(RichText::new(info.group_spaces.join(", ")).color(TEXT)).wrap());
    }
    section(ui, T::ISpots.get());
    ui.add(egui::Label::new(RichText::new(if info.spot_colors.is_empty() { T::INone.get().to_owned() } else { info.spot_colors.join(", ") }).color(TEXT)).wrap());
    open
}

/// Four thin quads along the edges of `r` (target pixels), the parts inside
/// `clip`.
fn outline_quads(out: &mut Vec<Quad>, r: Rect, clip: Rect, t: f64, color: [f32; 4]) {
    let h = t * 0.5;
    let edges = [
        Rect::new(r.x0 - h, r.y0 - h, r.x1 + h, r.y0 + h),
        Rect::new(r.x0 - h, r.y1 - h, r.x1 + h, r.y1 + h),
        Rect::new(r.x0 - h, r.y0 + h, r.x0 + h, r.y1 - h),
        Rect::new(r.x1 - h, r.y0 + h, r.x1 + h, r.y1 - h),
    ];
    for e in edges {
        let c = e.intersect(clip);
        if c.width() > 0.05 && c.height() > 0.05 {
            out.push(Quad { rect: [c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32], color, radius: 0.0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_is_clipped_to_the_page() {
        let mut q = Vec::new();
        // A box larger than the page on the left: its left edge is not drawn.
        outline_quads(&mut q, Rect::new(-10.0, 10.0, 50.0, 60.0), Rect::new(0.0, 0.0, 100.0, 100.0), 2.0, [1.0; 4]);
        assert_eq!(q.len(), 3);
        assert!(q.iter().all(|e| e.rect[0] >= 0.0));
        q.clear();
        outline_quads(&mut q, Rect::new(10.0, 10.0, 50.0, 60.0), Rect::new(0.0, 0.0, 100.0, 100.0), 2.0, [1.0; 4]);
        assert_eq!(q.len(), 4);
        assert_eq!(q[2].rect, [9.0, 11.0, 11.0, 59.0]);
    }

    #[test]
    fn command_line_options() {
        let parse = |s: &str| crate::args::Args::parse(s.split_whitespace().map(String::from));
        let a = parse("a.pdf --boxes --measure-rect 1,2,3.5,4 --output-preview Cyan --tac-limit 280% --dialog print-info").unwrap();
        assert!(a.boxes);
        assert_eq!(a.measure, Some(([1.0, 2.0, 3.5, 4.0], true)));
        assert_eq!(a.output_preview.as_deref(), Some("Cyan"));
        assert_eq!(a.tac_limit, Some(280.0));
        let mut p = Prepress::new();
        p.apply_args(&a);
        assert_eq!(p.menu_state(), MenuState { boxes: true, measure: true, preview: true, ..Default::default() });
        assert!(p.info_open && p.tac_on && p.tac_limit == 280.0);
        assert!(parse("--measure 1,2,3").is_err());
        assert_eq!(parse("--measure 0,0,10,0").unwrap().measure, Some(([0.0, 0.0, 10.0, 0.0], false)));
        // Off by default, and nothing to do then.
        let p = Prepress::new();
        assert_eq!(p.ui_key(), 0);
        assert!(!p.busy() && !p.wants_frame() && !p.measuring());
    }

    /// The dialog keeps only what preflight does not check (the output
    /// intent, bleed, fonts, ... are preflight's now) and flags RGB
    /// blending.
    #[test]
    fn checks_leave_preflight_checks_to_preflight_and_flag_rgb_blending() {
        use pdfrust_scene::prepress::OutputIntent;
        let intent = |s: &str| OutputIntent { subtype: s.into(), ..Default::default() };
        let mut info = PrintInfo { output_intents: vec![intent("GTS_PDFA1")], ..Default::default() };
        assert!(checks(&info).is_empty(), "the output intent is preflight's check");
        info.group_spaces = vec!["DeviceCMYK".into(), "ICCBased RGB".into()];
        assert!(checks(&info).iter().any(|c| c.contains("ICCBased RGB") && !c.contains("CMYK")));
    }

    /// The measured values as copied: plain and calibrated (a viewport
    /// with a 1:100 measure in metres).
    #[test]
    fn measured_values_as_text() {
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let m = Measurement { page: 0, a: Point::new(0.0, 0.0), b: Point::new(72.0, 0.0), mode: Mode::Line };
        let t = measure_text(Some(&m), None, None);
        assert!(t.starts_with("Length: 25.40 mm (72.00 pt, 1.000 in)"), "{t}");
        assert!(t.contains("Angle: 0.0°"));
        let mut p = PointPath::new(0, Mode::Area, Point::new(0.0, 0.0));
        for q in [Point::new(72.0, 0.0), Point::new(72.0, 72.0), Point::new(0.0, 72.0)] {
            p.add(q);
        }
        p.finish();
        let t = measure_text(None, Some(&p), None);
        assert!(t.contains("Area: 645.16 mm²") && t.contains("Points: 4"), "{t}");
        // A calibrated page: 1 pt of the page is 1/72 in = 2.54 m in the
        // drawing (1:100 in metres, the scale stated as text).
        let vp = "/VP [<< /Type /Viewport /BBox [0 0 200 200] /Measure << /Type /Measure /Subtype /RL /R (1 in = 100 in) \
                  /X [<< /Type /NumberFormat /U (m) /C 0.0352778 /D 100 >>] >> >>]";
        let bytes = crate::print::raster::one_page_pdf_with("", 200, 200, vp);
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let c = doc.measure_at(0, Point::new(10.0, 10.0));
        assert!(c.calibrated());
        let t = measure_text(Some(&m), None, Some(&c));
        assert!(t.starts_with("Calibrated: 1 in = 100 in"), "{t}");
        assert!(t.contains("In the drawing: 2.54 m"), "{t}");
    }

    /// Guides follow the pointer when dragged and go when dropped onto a
    /// ruler; points snap to them.
    #[test]
    fn guides_move_snap_and_are_removed_on_a_ruler() {
        let bytes = crate::print::raster::one_page_pdf_with("", 200, 200, "");
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let mut p = Prepress::new();
        p.set_document(Some(doc));
        p.rulers_on = true;
        p.measure_on = true;
        p.snap = false;
        p.snap_geometry = false;
        p.guides.push(Guide { axis: 0, pos: 50.0 });
        // Unturned layout: the document is the page.
        let layout = DocLayout::vertical([pdfrust_core::kurbo::Size::new(200.0, 200.0)], 0.0, 0.0);
        p.zoom = 1.0;
        p.ppp = 1.0;
        p.to_screen = Affine::translate((100.0, 100.0));
        p.viewport_px = Rect::new(100.0, 100.0, 600.0, 600.0);
        assert!(p.measuring());
        // Pressing on the guide grabs it; dragging moves it.
        assert!(p.press(Point::new(51.0, 80.0), &layout, Rotation::None, 1.0, 8.0));
        assert!(p.drag(Point::new(70.0, 80.0), &layout, Rotation::None, 1.0, 8.0));
        assert!((p.guides[0].pos - 70.0).abs() < 1e-9);
        assert!(p.release());
        assert_eq!(p.guides.len(), 1);
        // A measurement snaps to it.
        assert!(p.press(Point::new(76.0, 10.0), &layout, Rotation::None, 1.0, 8.0));
        assert_eq!(p.measurement.unwrap().a, Point::new(70.0, 10.0));
        assert!(matches!(p.snap_mark, Some((0, _, SnapLabel::Guide))));
        p.release();
        // Dropped on the top ruler (screen y 105 < 100 + 18): removed.
        assert!(p.press(Point::new(70.0, 150.0), &layout, Rotation::None, 1.0, 8.0));
        assert!(p.drag(Point::new(70.0, 5.0), &layout, Rotation::None, 1.0, 8.0));
        assert!(p.release());
        assert!(p.guides.is_empty());
        // A measurement through points: clicks add points, a double click
        // ends it.
        p.mode = Mode::Perimeter;
        p.last_press = None;
        assert!(p.press(Point::new(10.0, 10.0), &layout, Rotation::None, 1.0, 8.0));
        p.last_press = None;
        assert!(p.press(Point::new(110.0, 10.0), &layout, Rotation::None, 1.0, 8.0));
        assert!(p.press(Point::new(110.0, 10.0), &layout, Rotation::None, 1.0, 8.0));
        let path = p.path.clone().unwrap();
        assert!(path.done && path.points.len() == 2 && (path.length_pt() - 100.0).abs() < 1e-9);
        assert!(p.escape() && p.path.is_none());
    }

    /// The tools panel is laid out as the room allows: narrower than the
    /// page area, its body no taller than the area.
    #[test]
    fn panel_fits_the_page_area() {
        let area = |w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(0.0, 44.0), egui::vec2(w, h));
        assert_eq!(panel_size(area(1280.0, 756.0), 0.0, true).0, 440.0);
        assert_eq!(panel_size(area(1280.0, 756.0), 0.0, false).0, 380.0);
        let (w, h) = panel_size(area(400.0, 500.0), rulers::RULER_PT, true);
        assert!(w + 2.0 * (PANEL_GAP + PANEL_MARGIN) + rulers::RULER_PT <= 400.0, "{w}");
        assert!(h + 2.0 * (PANEL_GAP + PANEL_MARGIN) + rulers::RULER_PT + 28.0 <= 500.0, "{h}");
        // A tiny area: still usable.
        assert_eq!(panel_size(area(200.0, 150.0), 0.0, true), (280.0, 200.0));
    }

    /// With a preflight report the panel is wide enough for its rows and
    /// grows to show the findings. It once stayed as short as it was
    /// before the run (an area only offers its content last frame's size),
    /// a peephole of two lines behind a scroll bar.
    #[test]
    fn panel_grows_to_show_a_preflight_report() {
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let bytes = crate::print::raster::one_page_pdf_with("", 200, 200, "");
        let doc = Document::from_bytes(Arc::new(bytes)).unwrap();
        let wake: Wake = Arc::new(|| {});
        let mut p = Prepress::new();
        p.set_wake(wake.clone());
        p.set_document(Some(doc.clone()));
        p.preflight_on = true;
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let area = egui::Rect::from_min_max(egui::pos2(0.0, 44.0), egui::pos2(1280.0, 800.0));
        let frames = |p: &mut Prepress, n: usize| {
            for _ in 0..n {
                let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| p.show(ui.ctx(), area, true, &mut Vec::new()));
                out.textures_delta.clear();
            }
            let r = p.panel_px.expect("the panel is shown");
            egui::Rect::from_min_max(egui::pos2(r[0] as f32, r[1] as f32), egui::pos2(r[2] as f32, r[3] as f32))
        };
        let before = frames(&mut p, 4);
        // A bare page fails PDF/X-4 (no output intent, no bleed ...).
        let job = PreflightJob::start(p.doc_gen, Subject::Shown(doc), PreflightProfile::pdfx_4(), wake);
        let t = Instant::now();
        while !job.is_finished() {
            assert!(t.elapsed().as_secs() < 60, "preflight finishes");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let findings = job.snapshot().map_or(0, |r| r.findings.len());
        assert!(findings > 0, "the bare page has findings");
        p.pf_job = Some(job);
        let after = frames(&mut p, 5);
        assert!(after.width() >= 400.0, "wide: {after:?}");
        assert!(after.height() >= 220.0 && after.height() > before.height() + 60.0, "grew from {before:?} to {after:?}");
        assert!(area.contains_rect(after), "inside the page area: {after:?}");
    }

    #[test]
    fn templates_fill() {
        assert_eq!(T::BoxSize.fill(&[&crate::l10n::num(210.0, 1), &crate::l10n::num(297.0, 1)]), "210.0 × 297.0 mm");
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(T::Mm.fill(&[&crate::l10n::num(12.5, 2)]), "12,50 mm");
        assert_eq!(PROCESS_TEXTS[2].get(), "Žuta");
        crate::l10n::set_lang(crate::l10n::Lang::En);
        check_texts();
    }
}
