//! Signing: the "Sign document" dialog (five steps: what signing implies,
//! the signer's certificate, the appearance, the options, the new file),
//! "Add document time-stamp…" and "Add long-term validation data…" for a
//! signed document, saving the version a signature covers, and the trust
//! settings dialog (`trust_settings.rs`).
//!
//! - Every operation writes a NEW file chosen in a Save dialog (never the
//!   shown file) and opens it in a new tab with its signatures in the side
//!   panel. A tab with unsaved changes has to be saved first.
//! - The key: a certificate of the Windows store (smart cards, eID cards and
//!   tokens included: their provider asks for the PIN in its own dialog,
//!   parented to the window), or a PKCS #12 file whose password lives in a
//!   `Secret` only until the file is opened (`pkcs12::open` wipes it).
//! - Signing, the certificate list and the system picker run on threads of
//!   their own; the window stays responsive.
//! - Online steps (a time-stamp, validation data) are opt-in per operation,
//!   say so on their controls, and name the hosts they contact.
//!
//! Requests come from the menu and the side panel through [`request`]
//! (both run on the interface thread); [`Signing::show`] takes them.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use egui::{Align, Button, Color32, CornerRadius, Frame, Id, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, TextEdit, Vec2};
use pdfrust_sign::signer::{MdpPermission, Preflight, SignError, SignOptions, SubFilter};
use pdfrust_sign::sigfield::appearance::{Labels, Layout as Look, VisibleSignature};
use pdfrust_sign::policy::Credentials;
use pdfrust_sign::tsa::TsaConfig;
use pdfrust_sign::DigestAlg;

use crate::l10n::{texts, Text};
use crate::password::Secret;
use crate::theme::{ACCENT, DANGER, POPUP_EDGE, TEXT, TEXT_DIM, WARN};
use crate::ui::UiAction;

texts! { pub enum T {
    Menu = "Digital signatures", "Digitalni potpisi";
    MenuSign = "Sign…", "Potpiši…";
    MenuTimestamp = "Add document time-stamp…", "Dodaj vremenski žig dokumenta…";
    MenuLtv = "Add long-term validation data…", "Dodaj podatke za dugoročnu provjeru…";
    MenuPanel = "Show signature panel", "Prikaži ploču s potpisima";
    MenuTrust = "Trust and validation settings…", "Postavke pouzdanosti i provjere…";
    Title = "Sign the document", "Potpisivanje dokumenta";
    // `{0}`, `{1}`: step numbers, `{2}`: the step's name.
    StepOf = "Step {0} of {1}: {2}", "Korak {0} od {1}: {2}";
    StepCheck = "What signing means here", "Što potpisivanje ovdje znači";
    StepIdentity = "Certificate", "Certifikat";
    StepLook = "Appearance", "Izgled";
    StepOptions = "Options", "Mogućnosti";
    StepSave = "New file", "Nova datoteka";
    Back = "Back", "Natrag";
    Next = "Next", "Dalje";
    Cancel = "Cancel", "Odustani";
    Close = "Close", "Zatvori";
    Checking = "Checking the document…", "Provjera dokumenta…";
    CanSign = "The document can be signed.", "Dokument se može potpisati.";
    CannotSign = "The document cannot be signed:", "Dokument se ne može potpisati:";
    Notes = "Good to know:", "Dobro je znati:";
    // `{0}`: signatures, `{1}`: document time-stamps.
    Existing = "Signatures so far: {0}; document time-stamps: {1}.", "Dosadašnji potpisi: {0}; vremenski žigovi dokumenta: {1}.";
    IntoField = "The signature goes into the field {0}.", "Potpis se stavlja u polje {0}.";
    NewField = "A new signature field is added.", "Dodaje se novo polje za potpis.";
    NewFile = "The signed document is saved as a new file; the open file stays as it is.", "Potpisani dokument sprema se kao nova datoteka; otvorena datoteka ostaje nepromijenjena.";
    SaveFirstTitle = "Save your changes first", "Najprije spremite promjene";
    SaveFirstBody = "Signing works on the saved file. Save (or undo) the changes of this document, then try again.", "Potpisivanje radi sa spremljenom datotekom. Spremite (ili poništite) promjene ovog dokumenta pa pokušajte ponovno.";
    // Identity.
    LoadingCerts = "Reading your certificates…", "Čitanje vaših certifikata…";
    NoCerts = "No certificate that can sign was found in your Windows certificate store. Insert your smart card or token, or use a file.", "U spremištu certifikata sustava Windows nije pronađen certifikat kojim se može potpisivati. Umetnite pametnu karticu ili token, ili koristite datoteku.";
    CertsFailed = "The certificate store could not be read: {0}", "Spremište certifikata nije moguće pročitati: {0}";
    IssuedBy = "Issued by {0}", "Izdavatelj: {0}";
    ValidUntil = "valid until {0}", "vrijedi do {0}";
    QualifiedClaim = "qualified certificate, as the certificate states", "kvalificirani certifikat, prema navodu certifikata";
    NotForDocuments = "not meant for signing documents", "nije namijenjen potpisivanju dokumenata";
    Picker = "Use Windows certificate picker…", "Odaberi u dijalogu sustava Windows…";
    PickerTitle = "Choose a certificate to sign with", "Odaberite certifikat za potpisivanje";
    PickerText = "The certificate whose key signs the document.", "Certifikat čijim se ključem potpisuje dokument.";
    PickedOther = "Certificate chosen in the Windows dialog", "Certifikat odabran u dijalogu sustava Windows";
    FromFile = "From file (.pfx/.p12)…", "Iz datoteke (.pfx/.p12)…";
    FileFilter = "Certificate with key", "Certifikat s ključem";
    FilePassword = "Password of the file", "Lozinka datoteke";
    FilePasswordHint = "used once, not stored", "koristi se jednom, ne sprema se";
    PinNote = "A smart card or token asks for its PIN in its own window when the document is signed.", "Pametna kartica ili token traži PIN u svom prozoru kad se dokument potpisuje.";
    // Appearance.
    Invisible = "Invisible signature", "Nevidljivi potpis";
    Visible = "Visible signature on a page", "Vidljivi potpis na stranici";
    FieldHasNoPlace = "The field has no place on a page: the signature is invisible.", "Polje nema mjesto na stranici: potpis je nevidljiv.";
    FieldPlace = "The signature is shown in the field's own place.", "Potpis se prikazuje na mjestu samog polja.";
    Page = "Page", "Stranica";
    Position = "Position", "Položaj";
    TopLeft = "Top left", "Gore lijevo";
    TopRight = "Top right", "Gore desno";
    BottomLeft = "Bottom left", "Dolje lijevo";
    BottomRight = "Bottom right", "Dolje desno";
    Size = "Size (mm)", "Veličina (mm)";
    DrawOnPage = "Draw on page…", "Nacrtaj na stranici…";
    // `{0}`: a page number, `{1}` x `{2}`: millimetres.
    DrawnPlace = "Drawn on page {0}, {1} × {2} mm", "Nacrtano na stranici {0}, {1} × {2} mm";
    // `{0}`: a page number.
    DrawBar = "Drag a rectangle for the signature on page {0} (scroll to use another page).", "Povucite pravokutnik za potpis na stranici {0} (pomaknite prikaz za drugu stranicu).";
    DrawDone = "Use this place", "Upotrijebi ovo mjesto";
    SavedSignatures = "Saved signatures", "Spremljeni potpisi";
    // `{0}`: its number.
    SavedSignature = "Saved signature {0}", "Spremljeni potpis {0}";
    LayoutLabel = "Shows", "Prikazuje";
    LayoutText = "Text", "Tekst";
    LayoutImage = "Image", "Sliku";
    LayoutBoth = "Image and text", "Sliku i tekst";
    ChooseImage = "Choose image…", "Odaberi sliku…";
    ImageFilter = "Images", "Slike";
    ImageBad = "The file is not a PNG or JPEG image (or is larger than 10 MB).", "Datoteka nije PNG ni JPEG slika (ili je veća od 10 MB).";
    NoImage = "No image", "Bez slike";
    Include = "Include", "Uključi";
    IncLabel = "label", "natpis";
    IncName = "name", "ime";
    IncDate = "date", "datum";
    IncReason = "reason", "razlog";
    IncLocation = "location", "mjesto";
    Reason = "Reason", "Razlog";
    Location = "Location", "Mjesto";
    Contact = "Contact", "Kontakt";
    Optional = "optional", "nije obavezno";
    Preview = "Preview (approximate)", "Pregled (približan)";
    // `{0}`: the characters.
    Unprintable = "These characters will print as \u{201C}?\u{201D}: {0}", "Ovi će se znakovi ispisati kao „?“: {0}";
    LabelSignedBy = "Digitally signed by", "Digitalno potpisao";
    LabelDate = "Date:", "Datum:";
    LabelReason = "Reason:", "Razlog:";
    LabelLocation = "Location:", "Mjesto:";
    SampleName = "Signer's name", "Ime potpisnika";
    // Options.
    Format = "Signature format", "Format potpisa";
    FormatPades = "PAdES (CAdES)", "PAdES (CAdES)";
    FormatLegacy = "PKCS #7 (older)", "PKCS #7 (stariji)";
    Digest = "Digest", "Sažetak";
    Certify = "Certify the document", "Certificiraj dokument";
    CertifyNone = "No", "Ne";
    CertifyNoChanges = "No changes allowed", "Bez dopuštenih izmjena";
    CertifyForms = "Form filling", "Popunjavanje obrazaca";
    CertifyComments = "Form filling and comments", "Popunjavanje obrazaca i komentari";
    CertifyOnlyFirst = "Only the first signature of a document can certify it.", "Samo prvi potpis dokumenta može ga certificirati.";
    Lock = "Lock the form fields after signing", "Zaključaj polja obrasca nakon potpisivanja";
    // `{0}`: a host name.
    Timestamp = "Add a trusted time-stamp (goes online: contacts {0})", "Dodaj pouzdani vremenski žig (spaja se na mrežu: kontaktira {0})";
    TimestampNone = "Add a trusted time-stamp (set a time-stamping authority in the trust settings first)", "Dodaj pouzdani vremenski žig (najprije postavite izdavatelja vremenskog žiga u postavkama pouzdanosti)";
    TsaPassword = "Password for the time-stamping authority", "Lozinka za izdavatelja vremenskog žiga";
    TsaPasswordHint = "used for this request only", "koristi se samo za ovaj zahtjev";
    Ltv = "Include validation data for long-term validation (goes online)", "Uključi podatke za dugoročnu provjeru (spaja se na mrežu)";
    // `{0}`: host names.
    LtvHosts = "Contacts the revocation servers named in the certificates: {0}, and those their issuers' certificates name.", "Kontaktira poslužitelje za opoziv navedene u certifikatima: {0} te one koje navode certifikati njihovih izdavatelja.";
    LtvHostsUnknown = "Contacts the revocation servers (OCSP, CRL) named in the certificates.", "Kontaktira poslužitelje za opoziv (OCSP, CRL) navedene u certifikatima.";
    TrustSettings = "Trust settings…", "Postavke pouzdanosti…";
    // Output.
    SaveAs = "Save as…", "Spremi kao…";
    SaveAsOnline = "Save as… (then goes online)", "Spremi kao… (zatim se spaja na mrežu)";
    SaveTitle = "Save the signed document", "Spremanje potpisanog dokumenta";
    PdfFilter = "PDF documents", "PDF dokumenti";
    SameFile = "Choose another name: the open document is not overwritten.", "Odaberite drugi naziv: otvoreni dokument se ne prepisuje.";
    Signing = "Signing…", "Potpisivanje…";
    SigningPin = "If your card or token asks for its PIN, enter it in its window.", "Ako kartica ili token traži PIN, unesite ga u njegovu prozoru.";
    Working = "Working…", "U tijeku…";
    Failed = "Not signed: {0}", "Nije potpisano: {0}";
    FailedOther = "Did not succeed: {0}", "Nije uspjelo: {0}";
    // `{0}`: the error.
    SignedButLtv = "The document was signed, but the validation data could not be added: {0}", "Dokument je potpisan, ali podatke za provjeru nije bilo moguće dodati: {0}";
    HintPassword = "The password of the file is not correct.", "Lozinka datoteke nije ispravna.";
    HintKey = "The card, token or key provider refused. Check that the card is inserted and try again.", "Kartica, token ili pružatelj ključa odbili su zahtjev. Provjerite je li kartica umetnuta i pokušajte ponovno.";
    HintNetwork = "Check the network connection and the address in the trust settings.", "Provjerite mrežnu vezu i adresu u postavkama pouzdanosti.";
    HintPermitted = "The document's existing signatures do not allow this.", "Postojeći potpisi dokumenta to ne dopuštaju.";
    HintCertificate = "Choose another certificate.", "Odaberite drugi certifikat.";
    HintUnsupported = "This document cannot be signed here.", "Ovaj dokument ovdje se ne može potpisati.";
    Prompt = "Signing {0}", "Potpisivanje dokumenta {0}";
    // Time-stamp and LTV of a signed document.
    TsTitle = "Add a document time-stamp", "Dodavanje vremenskog žiga dokumenta";
    TsIntro = "A document time-stamp proves the document existed in this form at this time; it is added as a new revision of a new file.", "Vremenski žig dokumenta dokazuje da je dokument u ovom obliku postojao u ovom trenutku; dodaje se kao nova revizija u novoj datoteci.";
    // `{0}`: host.
    TsHost = "Velor contacts the time-stamping authority {0}.", "Velor kontaktira izdavatelja vremenskog žiga {0}.";
    TsNone = "No time-stamping authority is set. Set one in the trust settings.", "Izdavatelj vremenskog žiga nije postavljen. Postavite ga u postavkama pouzdanosti.";
    LtvTitle = "Add long-term validation data", "Dodavanje podataka za dugoročnu provjeru";
    LtvIntro = "The revocation data (OCSP responses, CRLs) and certificates needed to check the signatures later are downloaded and added to a new file (PAdES B-LT).", "Podaci o opozivu (OCSP odgovori, CRL-ovi) i certifikati potrebni za kasniju provjeru potpisa preuzimaju se i dodaju u novu datoteku (PAdES B-LT).";
    // `{0}`: hosts.
    LtvContacts = "Velor contacts: {0}, and the servers those certificates name.", "Velor kontaktira: {0} te poslužitelje koje ti certifikati navode.";
    RevTitle = "Save the signed version", "Spremanje potpisane verzije";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

// ------------------------------------------------------------------ requests

/// What the menu and the side panel ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// The sign dialog (into an existing empty field, or a new one).
    Sign { field: Option<String> },
    Timestamp,
    Ltv,
    Trust,
    /// Save the revision a signature covers (`end`: its end in the file).
    SaveRevision { field: String, end: u64 },
}

thread_local! {
    static REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) };
}

/// Ask for a dialog (taken by [`Signing::show`] in the same run).
pub fn request(r: Request) {
    REQUESTS.with(|q| q.borrow_mut().push(r));
}

fn take_requests() -> Vec<Request> {
    REQUESTS.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// The "Digital signatures" submenu of the main menu.
pub fn menu(ui: &mut egui::Ui, has_doc: bool, sigs: &crate::signatures::Signatures) {
    crate::ui::submenu(ui, T::Menu.get(), |ui| {
        ui.set_min_width(230.0);
        let signed = sigs.any();
        for (label, enabled, r) in [
            (T::MenuSign.get(), has_doc, Request::Sign { field: None }),
            (T::MenuTimestamp.get(), has_doc && signed, Request::Timestamp),
            (T::MenuLtv.get(), has_doc && signed, Request::Ltv),
        ] {
            if ui.add_enabled(enabled, Button::new(label)).clicked() {
                request(r);
                ui.close();
            }
        }
        if ui.add_enabled(has_doc && crate::sig_panel::wanted(sigs), Button::new(T::MenuPanel.get())).clicked() {
            crate::sig_panel::request_show_now();
            ui.close();
        }
        ui.separator();
        if ui.button(T::MenuTrust.get()).clicked() {
            request(Request::Trust);
            ui.close();
        }
    });
}

/// The shown document, as signing sees it.
pub struct SignCtx<'a> {
    pub path: &'a Path,
    pub doc: &'a Arc<pdfrust_scene::Document>,
    /// 0-based page in view.
    pub page: usize,
    /// There are unsaved changes.
    pub dirty: bool,
    /// The window (parent of the provider's PIN dialog).
    pub hwnd: isize,
    pub checked: Option<&'a crate::signatures::Checked>,
    /// Page `page` on screen and the page area (egui points), the view's
    /// turn: for drawing the signature's place on the page.
    pub page_rect: Option<Rect>,
    pub viewport: Option<Rect>,
    pub rotation: u32,
    /// The password the tab's document was opened with (an encrypted one).
    pub password: Option<&'a Secret>,
}

/// The window's HWND (0 when unavailable): the parent of the key
/// provider's PIN dialog and of the certificate picker.
pub fn window_handle(window: &winit::window::Window) -> isize {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

// ------------------------------------------------------------------ pure parts

/// Where on the (shown, rotated) page a new visible signature goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// The rectangle in unrotated default user space (what `VisibleSignature`
/// wants) of a `w` x `h` box `margin` from `corner` of the page as shown:
/// `crop` is its crop box `[x0 y0 x1 y1]`, `rotate` its `/Rotate`.
pub fn place(crop: [f64; 4], rotate: u32, corner: Corner, w: f64, h: f64, margin: f64) -> [f64; 4] {
    let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
    let r = rotate % 360;
    let (dw, dh) = if r % 180 == 90 { (ch, cw) } else { (cw, ch) };
    let (w, h) = (w.min(dw), h.min(dh));
    let margin = margin.min((dw - w) / 2.0).min((dh - h) / 2.0).max(0.0);
    // Shown coordinates: origin bottom left, y up.
    let (dx, dy) = match corner {
        Corner::TopLeft => (margin, dh - margin - h),
        Corner::TopRight => (dw - margin - w, dh - margin - h),
        Corner::BottomLeft => (margin, margin),
        Corner::BottomRight => (dw - margin - w, margin),
    };
    let (ax, ay) = shown_to_user(crop, r, dx, dy);
    let (bx, by) = shown_to_user(crop, r, dx + w, dy + h);
    [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
}

/// A point of the page as shown (origin bottom left, y up, points) in
/// unrotated default user space.
fn shown_to_user(crop: [f64; 4], rotate: u32, x: f64, y: f64) -> (f64, f64) {
    let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
    match rotate % 360 {
        90 => (crop[0] + cw - y, crop[1] + x),
        180 => (crop[2] - x, crop[3] - y),
        270 => (crop[0] + y, crop[1] + ch - x),
        _ => (crop[0] + x, crop[1] + y),
    }
}

/// [`shown_to_user`] backwards.
fn user_to_shown(crop: [f64; 4], rotate: u32, ux: f64, uy: f64) -> (f64, f64) {
    let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
    match rotate % 360 {
        90 => (uy - crop[1], crop[0] + cw - ux),
        180 => (crop[2] - ux, crop[3] - uy),
        270 => (crop[1] + ch - uy, ux - crop[0]),
        _ => (ux - crop[0], uy - crop[1]),
    }
}

/// The page's size as shown (its crop box turned by `/Rotate`).
fn shown_size(crop: [f64; 4], rotate: u32) -> (f64, f64) {
    let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
    if rotate % 180 == 90 { (ch, cw) } else { (cw, ch) }
}

/// A rectangle drawn on the page (0..1 of the page as shown, y down: what
/// `page_boxes::rect_overlay` edits) in unrotated default user space.
pub fn fraction_to_user(crop: [f64; 4], rotate: u32, f: [f32; 4]) -> [f64; 4] {
    let (dw, dh) = shown_size(crop, rotate);
    let (ax, ay) = shown_to_user(crop, rotate, f64::from(f[0]) * dw, (1.0 - f64::from(f[1])) * dh);
    let (bx, by) = shown_to_user(crop, rotate, f64::from(f[2]) * dw, (1.0 - f64::from(f[3])) * dh);
    [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
}

/// [`fraction_to_user`] backwards (clamped to the page).
pub fn user_to_fraction(crop: [f64; 4], rotate: u32, r: [f64; 4]) -> [f32; 4] {
    let (dw, dh) = shown_size(crop, rotate);
    let (dw, dh) = (dw.max(1e-6), dh.max(1e-6));
    let (ax, ay) = user_to_shown(crop, rotate, r[0], r[1]);
    let (bx, by) = user_to_shown(crop, rotate, r[2], r[3]);
    let c = |v: f64| v.clamp(0.0, 1.0) as f32;
    let (x0, x1) = (ax.min(bx) / dw, ax.max(bx) / dw);
    let (y0, y1) = (1.0 - ay.max(by) / dh, 1.0 - ay.min(by) / dh);
    [c(x0), c(y0), c(x1), c(y1)]
}

pub fn mm_to_pt(mm: f64) -> f64 {
    mm * 72.0 / 25.4
}

/// The text lines of a visible signature, as `pdfrust_sign` lays them out:
/// (text, bold, size relative to the base size).
pub fn appearance_lines(v: &VisibleSignature, name: &str, date: &str, reason: &str, location: &str) -> Vec<(String, bool, f32)> {
    let mut lines = Vec::new();
    let labelled = |label: &str, value: &str| if label.trim().is_empty() { value.to_owned() } else { format!("{} {value}", label.trim_end()) };
    if v.show_label && !v.labels.signed_by.trim().is_empty() {
        lines.push((v.labels.signed_by.clone(), false, 0.8));
    }
    if v.show_name && !name.trim().is_empty() {
        lines.push((name.to_owned(), true, 1.3));
    }
    if v.show_date && !date.is_empty() {
        lines.push((labelled(&v.labels.date, date), false, 0.8));
    }
    if v.show_reason && !reason.trim().is_empty() {
        lines.push((labelled(&v.labels.reason, reason), false, 0.8));
    }
    if v.show_location && !location.trim().is_empty() {
        lines.push((labelled(&v.labels.location, location), false, 0.8));
    }
    lines
}

/// The image and text areas `[x, y, w, h]` of a `bw` x `bh` box (as
/// `pdfrust_sign` divides it; y from the bottom).
pub fn areas(bw: f32, bh: f32, image: bool, text: bool, look: Look) -> (Option<[f32; 4]>, Option<[f32; 4]>) {
    let image = image && matches!(look, Look::ImageOnly | Look::ImageAndText);
    let text = text && (!image || look == Look::ImageAndText);
    match (image, text) {
        (true, true) if bw >= bh => (Some([0.0, 0.0, bw * 0.4, bh]), Some([bw * 0.4, 0.0, bw - bw * 0.4, bh])),
        (true, true) => (Some([0.0, bh * 0.5, bw, bh * 0.5]), Some([0.0, 0.0, bw, bh * 0.5])),
        (true, false) => (Some([0.0, 0.0, bw, bh]), None),
        (false, true) => (None, Some([0.0, 0.0, bw, bh])),
        (false, false) => (None, None),
    }
}

/// The characters of `texts` the visible signature cannot show (with the
/// font `pdfrust_sign` picks for them: Helvetica, else an embedded system
/// font, as `pdfrust_annot::fonts` decides).
pub fn unprintable(texts: &[&str]) -> String {
    use pdfrust_annot::fonts::{FontStyle, TextFont};
    let font = TextFont::for_texts(texts, FontStyle::default());
    let mut out: Vec<char> = Vec::new();
    for c in texts.iter().flat_map(|t| t.chars()) {
        if !c.is_whitespace() && !out.contains(&c) && !font.shows_all(c.encode_utf8(&mut [0; 4])) {
            out.push(c);
        }
    }
    out.into_iter().map(String::from).collect::<Vec<_>>().join(" ")
}

/// The http(s) addresses in a certificate (its AIA, CRL distribution points,
/// OCSP responders: `uniformResourceIdentifier` names, `[6] IA5String`).
pub fn cert_urls(der: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < der.len() {
        if der[i] == 0x86 && der[i + 1] < 0x80 {
            let l = der[i + 1] as usize;
            if let Some(v) = der.get(i + 2..i + 2 + l) {
                if (v.starts_with(b"http://") || v.starts_with(b"https://")) && v.iter().all(|b| b.is_ascii_graphic()) {
                    let s = String::from_utf8_lossy(v).into_owned();
                    if !out.contains(&s) {
                        out.push(s);
                    }
                    i += 2 + l;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// The hosts `certs` would make validation data come from.
pub fn hosts_of(certs: &[Vec<u8>]) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for u in certs.iter().flat_map(|c| cert_urls(c)) {
        if let Some(h) = crate::net::host_of(&u) {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    }
    hosts
}

/// `pdfrust_sign`'s preflight messages in the interface language (others
/// stay as they are).
pub fn lib_message(m: &str) -> String {
    if crate::l10n::lang() != crate::l10n::Lang::Hr {
        return m.to_owned();
    }
    const KNOWN: &[(&str, &str)] = &[
        (
            "not permitted: the document's permissions do not allow signing (filling in forms); its owner password does",
            "nije dopušteno: dopuštenja dokumenta ne dopuštaju potpisivanje (popunjavanje obrazaca); njegova vlasnička lozinka dopušta",
        ),
        ("not supported: signing documents with this encryption", "nije podržano: potpisivanje dokumenata s ovom vrstom šifriranja"),
        ("the password is not correct", "lozinka nije ispravna"),
        (
            "the document is certified with no changes allowed: a new signature would invalidate the certification",
            "dokument je certificiran bez dopuštenih izmjena: novi potpis poništio bi certifikaciju",
        ),
        ("the document is certified: only form filling and signing are allowed", "dokument je certificiran: dopušteni su samo popunjavanje obrazaca i potpisivanje"),
        ("the document is certified: form filling, signing and comments are allowed", "dokument je certificiran: dopušteni su popunjavanje obrazaca, potpisivanje i komentari"),
        ("a certification signature must be the document's first signature", "certifikacijski potpis mora biti prvi potpis dokumenta"),
        (
            "some characters of the visible signature's text have no font on this computer and appear as '?'",
            "za neke znakove teksta vidljivog potpisa na ovom računalu nema fonta pa se pojavljuju kao „?“",
        ),
        (
            "the document is already signed: the new signature is appended as an incremental update and leaves the earlier signatures valid",
            "dokument je već potpisan: novi potpis dodaje se kao inkrementalno ažuriranje i raniji potpisi ostaju valjani",
        ),
        ("the document has usage rights, which some viewers no longer honour after it is changed", "dokument ima prava korištenja koja neki preglednici nakon izmjene više ne poštuju"),
        ("the certificate has expired", "certifikat je istekao"),
        ("the certificate is not valid yet", "certifikat još nije valjan"),
        ("the certificate's key usage does not allow signatures", "namjena ključa certifikata ne dopušta potpisivanje"),
        ("the certificate's extended key usage is not meant for signing documents", "proširena namjena certifikata nije potpisivanje dokumenata"),
    ];
    KNOWN.iter().find(|(en, _)| *en == m).map_or_else(|| m.to_owned(), |(_, hr)| (*hr).to_owned())
}

/// A plain-language hint for an error.
pub fn error_hint(e: &SignError) -> Option<&'static str> {
    Some(match e {
        SignError::WrongPassword => T::HintPassword.get(),
        SignError::Key(_) => T::HintKey.get(),
        SignError::Network(_) | SignError::Timestamp(_) => T::HintNetwork.get(),
        SignError::NotPermitted(_) => T::HintPermitted.get(),
        SignError::Certificate(_) => T::HintCertificate.get(),
        SignError::Unsupported(_) | SignError::Document(_) => T::HintUnsupported.get(),
        _ => return None,
    })
}

/// The name a new file is offered under: "Report-signed.pdf".
pub fn suggested_name(path: &Path, suffix: &str) -> String {
    let stem = path.file_stem().map_or_else(|| "document".to_owned(), |s| s.to_string_lossy().into_owned());
    format!("{stem}-{suffix}.pdf")
}

fn same_file(a: &Path, b: &Path) -> bool {
    crate::recent::normalize(a) == crate::recent::normalize(b)
}

/// A copy of `s` for an API that takes a `String` (sized so it is not
/// reallocated; the caller wipes it with [`wipe_string`]).
fn secret_string(s: &Secret) -> String {
    let mut out = String::with_capacity(s.as_str().len());
    out.push_str(s.as_str());
    out
}

fn wipe_string(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8; the string is cleared after.
    unsafe {
        for b in s.as_mut_vec().iter_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

fn wipe_bytes(v: &mut [u8]) {
    for b in v.iter_mut() {
        // SAFETY: a valid, exclusively borrowed byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

/// Write `data` to `out` through a temporary file next to it.
fn write_new(out: &Path, data: &[u8]) -> Result<(), SignError> {
    use std::io::Write as _;
    let name = out.file_name().map_or_else(|| "document.pdf".into(), |n| n.to_string_lossy().into_owned());
    let tmp = out.with_file_name(format!(".{name}.{}.pdfrust-tmp", std::process::id()));
    let io = |e: std::io::Error| SignError::Io(format!("{}: {e}", out.display()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(io)?;
    let r = f.write_all(data).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    if out.exists() {
        let _ = std::fs::remove_file(out);
    }
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })
}

fn doc_bytes(doc: &pdfrust_scene::Document) -> Vec<u8> {
    doc.raw_pdf().data().as_ref().to_vec()
}

/// The page's crop box and `/Rotate`.
fn page_geometry(doc: &pdfrust_scene::Document, page: usize) -> Option<([f64; 4], u32)> {
    use hayro::hayro_syntax::page::Rotation;
    let p = doc.raw_pdf().pages().get(page)?;
    let c = p.intersected_crop_box();
    let r = match p.rotation() {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    };
    Some(([c.x0, c.y0, c.x1, c.y1], r))
}

type Wake = Arc<dyn Fn() + Send + Sync>;

fn spawn<R: Send + 'static>(wake: &Wake, f: impl FnOnce() -> R + Send + 'static) -> Option<Receiver<R>> {
    let (tx, rx) = channel();
    let w = wake.clone();
    std::thread::Builder::new()
        .name("pdfrust-signing".into())
        .spawn(move || {
            let _ = tx.send(f());
            w();
        })
        .ok()?;
    Some(rx)
}

/// A finished receiver's value (and the receiver dropped).
fn take<R>(rx: &mut Option<Receiver<R>>) -> Option<R> {
    match rx.as_ref()?.try_recv() {
        Ok(v) => {
            *rx = None;
            Some(v)
        }
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            *rx = None;
            None
        }
    }
}

fn save_dialog(wake: &Wake, title: &'static str, dir: Option<PathBuf>, name: String) -> Option<Receiver<Option<PathBuf>>> {
    spawn(wake, move || {
        let mut d = rfd::FileDialog::new().set_title(title).add_filter(T::PdfFilter.get(), &["pdf"]).set_file_name(name);
        if let Some(dir) = dir {
            d = d.set_directory(dir);
        }
        d.save_file().map(|p| if p.extension().is_none() { p.with_extension("pdf") } else { p })
    })
}

/// The dialogs' frame: the one every modal of Velor has.
fn modal_frame(ctx: &egui::Context) -> Frame {
    crate::toolkit::dialog_frame(ctx)
}

fn title(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(crate::theme::semibold(crate::theme::TITLE)).color(*crate::theme::TEXT_STRONG)).selectable(false));
    crate::a11y::dialog_title(ui, text);
}

fn body(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
}

/// The main button of a step, styled like `toolkit::primary` (a builder,
/// so that it can be added disabled).
fn primary(text: &str) -> Button<'static> {
    Button::new(RichText::new(text.to_owned()).font(crate::theme::semibold(crate::theme::BODY)).color(*crate::theme::ON_ACCENT_FILL))
        .fill(*crate::theme::ACCENT_FILL)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(crate::theme::RADIUS))
        .min_size(Vec2::new(72.0, 30.0))
}

fn buttons_row<R>(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), f).inner
}

fn password_field(ui: &mut egui::Ui, id: Id, s: &mut Secret, hint_text: &str) {
    ui.add(TextEdit::singleline(s.text_mut()).id(id).password(true).hint_text(hint_text).desired_width(260.0));
    // No undo history of the password.
    if let Some(mut st) = TextEdit::load_state(ui.ctx(), id) {
        st.clear_undoer();
        st.store(ui.ctx(), id);
    }
}

fn forget_field(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
}

// ------------------------------------------------------------------ jobs

/// Which key signs.
enum IdSpec {
    Store(Vec<u8>),
    File { pfx: PathBuf, password: Secret },
}

/// A finished signing.
struct Done {
    path: PathBuf,
    warning: Option<String>,
}

#[cfg(windows)]
fn open_identity(spec: IdSpec, hwnd: isize, prompt: &str) -> Result<pdfrust_sign::cng::CngIdentity, SignError> {
    let mut id = match spec {
        IdSpec::Store(t) => pdfrust_sign::cng::CngIdentity::from_store(&t)?,
        IdSpec::File { pfx, mut password } => {
            let mut data = std::fs::read(&pfx).map_err(|e| SignError::Io(format!("{}: {e}", pfx.display())))?;
            let r = pdfrust_sign::pkcs12::open(&data, password.text_mut());
            wipe_bytes(&mut data);
            drop(password);
            r?
        }
    };
    id.set_window(hwnd);
    id.set_prompt(prompt);
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
fn sign_job(doc: Arc<pdfrust_scene::Document>, out: PathBuf, spec: IdSpec, mut opts: SignOptions, ltv: bool, hwnd: isize, prompt: String) -> Result<Done, SignError> {
    let data = doc_bytes(&doc);
    drop(doc);
    #[cfg(windows)]
    let result = (|| -> Result<Done, SignError> {
        let id = open_identity(spec, hwnd, &prompt)?;
        let pf = pdfrust_sign::signer::preflight(&data, Some(&id), &opts);
        if !pf.can_sign {
            return Err(SignError::NotPermitted(pf.blockers.join("; ")));
        }
        let online = opts.timestamp.is_some();
        let net = crate::net::WinHttp;
        let fetch: Option<&dyn pdfrust_sign::policy::Fetch> = online.then_some(&net as &dyn pdfrust_sign::policy::Fetch);
        let signed = pdfrust_sign::signer::sign_with_report(&data, &id, &opts, fetch);
        if let Some(t) = opts.timestamp.as_mut() {
            t.wipe_credentials();
        }
        let report = signed?;
        drop(id);
        write_new(&out, &report.signed)?;
        let mut warning = None;
        if ltv {
            // Validation data for the new signature only.
            let fields = [report.field.clone()];
            match pdfrust_sign::signer::make_ltv_with_password(&report.signed, &fields, &net, None, opts.password.as_deref()).and_then(|b| write_new(&out, &b)) {
                Ok(()) => {}
                Err(e) => warning = Some(T::SignedButLtv.fill(&[&lib_message(&e.to_string())])),
            }
        }
        Ok(Done { path: out, warning })
    })();
    if let Some(t) = opts.timestamp.as_mut() {
        t.wipe_credentials();
    }
    if let Some(p) = opts.password.as_mut() {
        wipe_string(p);
    }
    #[cfg(not(windows))]
    let result = {
        let _ = (spec, &mut opts, ltv, hwnd, prompt, out, data);
        Err(SignError::Unsupported("signing needs Windows".into()))
    };
    result
}

// ------------------------------------------------------------------ the wizard

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Check,
    Identity,
    Look,
    Options,
    Save,
}

impl Step {
    const ALL: [Step; 5] = [Step::Check, Step::Identity, Step::Look, Step::Options, Step::Save];

    fn name(self) -> &'static str {
        match self {
            Step::Check => T::StepCheck.get(),
            Step::Identity => T::StepIdentity.get(),
            Step::Look => T::StepLook.get(),
            Step::Options => T::StepOptions.get(),
            Step::Save => T::StepSave.get(),
        }
    }

    fn index(self) -> usize {
        Step::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Chosen {
    None,
    Store(Vec<u8>),
    File(PathBuf),
}

#[cfg(windows)]
type StoreCerts = Result<Vec<pdfrust_sign::cng::StoreCertificate>, String>;
#[cfg(not(windows))]
type StoreCerts = Result<Vec<()>, String>;

/// The signature's place being drawn on a page.
struct Drawing {
    page: usize,
    /// 0..1 of the page as shown, y down.
    rect: [f32; 4],
    drag: Option<crate::page_boxes::RectDrag>,
}

struct Wizard {
    step: Step,
    path: PathBuf,
    doc: Arc<pdfrust_scene::Document>,
    pages: usize,
    hwnd: isize,
    field: Option<String>,
    /// The existing field's page and rectangle.
    field_place: Option<(Option<usize>, [f64; 4])>,
    preflight: Option<Preflight>,
    preflight_rx: Option<Receiver<Preflight>>,
    certs: Option<StoreCerts>,
    certs_rx: Option<Receiver<StoreCerts>>,
    pick_rx: Option<Receiver<Result<Option<Vec<u8>>, String>>>,
    file_rx: Option<Receiver<Option<PathBuf>>>,
    chosen: Chosen,
    password: Secret,
    /// The document's own password (an encrypted document), from its tab.
    doc_password: Option<Secret>,
    visible: bool,
    look: Look,
    image: Option<(String, Vec<u8>)>,
    image_rx: Option<Receiver<Option<Result<(String, Vec<u8>), ()>>>>,
    image_error: bool,
    show_label: bool,
    show_name: bool,
    show_date: bool,
    show_reason: bool,
    show_location: bool,
    reason: String,
    location: String,
    contact: String,
    page: usize,
    corner: Corner,
    width_mm: f64,
    height_mm: f64,
    /// The place drawn on a page (page, rectangle in user space): it wins
    /// over the corner and size.
    drawn: Option<(usize, [f64; 4])>,
    /// Drawing it: the dialog has stepped aside.
    drawing: Option<Drawing>,
    /// The saved Fill & Sign signatures (image choices) and the one used.
    saved: Vec<pdfrust_annot::SignatureBlob>,
    saved_pick: Option<usize>,
    sub_filter: SubFilter,
    digest: DigestAlg,
    certify: Option<MdpPermission>,
    lock: bool,
    timestamp: bool,
    ltv: bool,
    tsa_password: Secret,
    save_rx: Option<Receiver<Option<PathBuf>>>,
    running: Option<Receiver<Result<Done, SignError>>>,
    error: Option<String>,
}

impl Wizard {
    fn new(cx: &SignCtx<'_>, field: Option<String>, wake: &Wake) -> Self {
        let field_place = field.as_ref().and_then(|f| cx.checked?.fields.iter().find(|x| &x.name == f).map(|x| (x.page, x.rect)));
        let bytes_doc = cx.doc.clone();
        let doc_password = cx.password.filter(|p| !p.is_empty()).map(Secret::duplicate);
        let mut opts = SignOptions { field: field.clone(), password: doc_password.as_ref().map(secret_string), ..Default::default() };
        let preflight_rx = spawn(wake, move || {
            let p = pdfrust_sign::signer::preflight(&doc_bytes(&bytes_doc), None, &opts);
            if let Some(pw) = opts.password.as_mut() {
                wipe_string(pw);
            }
            p
        });
        #[cfg(windows)]
        let certs_rx = spawn(wake, || pdfrust_sign::cng::signing_certificates().map_err(|e| e.to_string()));
        #[cfg(not(windows))]
        let certs_rx: Option<Receiver<StoreCerts>> = spawn(wake, || Err("not available on this system".to_owned()));
        let visible_field = field_place.is_some_and(|(_, r)| r.iter().any(|&x| x != 0.0));
        Wizard {
            step: Step::Check,
            path: cx.path.to_path_buf(),
            doc: cx.doc.clone(),
            pages: cx.doc.raw_pdf().pages().len(),
            hwnd: cx.hwnd,
            field,
            field_place,
            preflight: None,
            preflight_rx,
            certs: None,
            certs_rx,
            pick_rx: None,
            file_rx: None,
            chosen: Chosen::None,
            password: Secret::new(),
            doc_password,
            visible: visible_field,
            look: Look::TextOnly,
            image: None,
            image_rx: None,
            image_error: false,
            show_label: true,
            show_name: true,
            show_date: true,
            show_reason: true,
            show_location: true,
            reason: String::new(),
            location: String::new(),
            contact: String::new(),
            page: cx.page,
            corner: Corner::BottomRight,
            width_mm: 70.0,
            height_mm: 25.0,
            drawn: None,
            drawing: None,
            saved: crate::stamps::saved(),
            saved_pick: None,
            sub_filter: SubFilter::CadesDetached,
            digest: DigestAlg::Sha256,
            certify: None,
            lock: false,
            timestamp: false,
            ltv: false,
            tsa_password: Secret::new(),
            save_rx: None,
            running: None,
            error: None,
        }
    }

    fn busy(&self) -> bool {
        self.running.is_some() || self.save_rx.is_some() || self.pick_rx.is_some() || self.file_rx.is_some() || self.image_rx.is_some()
    }

    fn existing_field(&self) -> bool {
        self.field_place.is_some()
    }

    fn field_visible(&self) -> bool {
        self.field_place.is_some_and(|(_, r)| r.iter().any(|&x| x != 0.0))
    }

    /// The signer's name as the appearance shows it (when known).
    fn signer_name(&self) -> String {
        #[cfg(windows)]
        if let (Chosen::Store(t), Some(Ok(list))) = (&self.chosen, &self.certs) {
            if let Some(c) = list.iter().find(|c| &c.thumbprint == t) {
                return c.info.subject.display();
            }
        }
        T::SampleName.get().into()
    }

    fn chosen_der(&self) -> Option<Vec<u8>> {
        #[cfg(windows)]
        if let (Chosen::Store(t), Some(Ok(list))) = (&self.chosen, &self.certs) {
            return list.iter().find(|c| &c.thumbprint == t).map(|c| c.der.clone());
        }
        None
    }

    fn labels() -> Labels {
        Labels {
            signed_by: T::LabelSignedBy.get().into(),
            date: T::LabelDate.get().into(),
            reason: T::LabelReason.get().into(),
            location: T::LabelLocation.get().into(),
        }
    }

    /// Where a new visible signature goes: the drawn place, else the
    /// corner and size on the chosen page.
    fn placement(&self) -> (usize, [f64; 4]) {
        if let Some(d) = self.drawn {
            return d;
        }
        let rect = match page_geometry(&self.doc, self.page) {
            Some((crop, rot)) => place(crop, rot, self.corner, mm_to_pt(self.width_mm), mm_to_pt(self.height_mm), mm_to_pt(12.0)),
            None => [36.0, 36.0, 36.0 + mm_to_pt(self.width_mm), 36.0 + mm_to_pt(self.height_mm)],
        };
        (self.page, rect)
    }

    /// Step aside to draw the place on `page` (the page in view), starting
    /// from the place chosen so far.
    fn start_drawing(&mut self, page: usize) {
        let page = page.min(self.pages.saturating_sub(1));
        let (p, rect) = self.placement();
        let start = match page_geometry(&self.doc, page) {
            Some((crop, rot)) if p == page => user_to_fraction(crop, rot, rect),
            Some((crop, rot)) => {
                let r = place(crop, rot, self.corner, mm_to_pt(self.width_mm), mm_to_pt(self.height_mm), mm_to_pt(12.0));
                user_to_fraction(crop, rot, r)
            }
            None => [0.6, 0.85, 0.95, 0.95],
        };
        self.drawing = Some(Drawing { page, rect: start, drag: None });
    }

    /// The drawn place taken.
    fn finish_drawing(&mut self) {
        let Some(d) = self.drawing.take() else { return };
        if let Some((crop, rot)) = page_geometry(&self.doc, d.page) {
            let r = fraction_to_user(crop, rot, d.rect);
            self.drawn = Some((d.page, r));
            self.page = d.page;
            // The size fields follow (for a later corner choice).
            let (w, h) = (r[2] - r[0], r[3] - r[1]);
            let (w, h) = if rot % 180 == 90 { (h, w) } else { (w, h) };
            self.width_mm = (w * 25.4 / 72.0).clamp(15.0, 200.0);
            self.height_mm = (h * 25.4 / 72.0).clamp(8.0, 120.0);
        }
    }

    fn visible_signature(&self) -> Option<VisibleSignature> {
        if !self.visible || (self.existing_field() && !self.field_visible()) {
            return None;
        }
        let (page, rect) = self.placement();
        Some(VisibleSignature {
            page,
            rect,
            layout: if self.image.is_some() { self.look } else { Look::TextOnly },
            image: self.image.as_ref().map(|(_, b)| b.clone()),
            labels: Self::labels(),
            show_label: self.show_label,
            show_name: self.show_name,
            show_date: self.show_date,
            show_reason: self.show_reason,
            show_location: self.show_location,
            name: None,
            date_text: None,
        })
    }

    fn options(&self) -> SignOptions {
        let cfg = crate::trust_settings::config();
        let text = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        let timestamp = (self.timestamp && crate::trust_settings::tsa_url_ok(&cfg.tsa_url)).then(|| {
            let mut t = TsaConfig::new(cfg.tsa_url.trim());
            if !cfg.tsa_user.trim().is_empty() {
                t.credentials = Some(Credentials::new(cfg.tsa_user.trim(), self.tsa_password.as_str()));
            }
            t
        });
        SignOptions {
            field: self.field.clone(),
            sub_filter: self.sub_filter,
            digest: self.digest,
            reason: text(&self.reason),
            location: text(&self.location),
            contact_info: text(&self.contact),
            visible: self.visible_signature(),
            timestamp,
            certify: self.certify,
            lock: self.lock.then_some(pdfrust_sign::sigfield::FieldLock::All),
            password: self.doc_password.as_ref().map(secret_string),
            ..Default::default()
        }
    }

    fn poll(&mut self) {
        if let Some(p) = take(&mut self.preflight_rx) {
            self.preflight = Some(p);
        }
        if let Some(c) = take(&mut self.certs_rx) {
            #[cfg(windows)]
            if let (Ok(list), true) = (&c, self.chosen == Chosen::None) {
                if let Some(first) = list.first() {
                    self.chosen = Chosen::Store(first.thumbprint.clone());
                }
            }
            self.certs = Some(c);
        }
        if let Some(r) = take(&mut self.pick_rx) {
            match r {
                Ok(Some(t)) => self.chosen = Chosen::Store(t),
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(Some(f)) = take(&mut self.file_rx) {
            self.chosen = Chosen::File(f);
        }
        if let Some(r) = take(&mut self.image_rx) {
            match r {
                Some(Ok(img)) => {
                    self.image = Some(img);
                    self.image_error = false;
                    if self.look == Look::TextOnly {
                        self.look = Look::ImageAndText;
                    }
                }
                Some(Err(())) => self.image_error = true,
                None => {}
            }
        }
    }
}

// ------------------------------------------------------------------ extend

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtKind {
    Timestamp,
    Ltv,
}

struct Extend {
    kind: ExtKind,
    path: PathBuf,
    doc: Arc<pdfrust_scene::Document>,
    hosts: Vec<String>,
    /// The time-stamping authority's password.
    password: Secret,
    /// The document's own password (an encrypted document), from its tab.
    doc_password: Option<Secret>,
    save_rx: Option<Receiver<Option<PathBuf>>>,
    running: Option<Receiver<Result<PathBuf, SignError>>>,
    error: Option<String>,
}

fn extend_job(kind: ExtKind, doc: Arc<pdfrust_scene::Document>, out: PathBuf, mut tsa: Option<TsaConfig>, password: Option<Secret>) -> Result<PathBuf, SignError> {
    let data = doc_bytes(&doc);
    drop(doc);
    let net = crate::net::WinHttp;
    let pw = password.as_ref().map(Secret::as_str);
    let r = match (kind, &tsa) {
        (ExtKind::Timestamp, Some(cfg)) => pdfrust_sign::signer::timestamp_document_with_password(&data, cfg, &net, None, pw),
        (ExtKind::Timestamp, None) => Err(SignError::Options(T::TsNone.get().into())),
        (ExtKind::Ltv, _) => pdfrust_sign::signer::make_ltv_with_password(&data, &[], &net, None, pw),
    };
    if let Some(t) = tsa.as_mut() {
        t.wipe_credentials();
    }
    drop(password);
    write_new(&out, &r?)?;
    Ok(out)
}

// ------------------------------------------------------------------ Signing

/// Every signing dialog (owned by the application, like the page tools).
pub struct Signing {
    wake: Wake,
    trust: crate::trust_settings::TrustDialog,
    wizard: Option<Wizard>,
    extend: Option<Extend>,
    revision: Option<Receiver<Result<Option<PathBuf>, String>>>,
    /// A message with an OK button (save first, a failed revision).
    notice: Option<(String, String)>,
}

impl Signing {
    pub fn new() -> Self {
        Self { wake: Arc::new(|| {}), trust: Default::default(), wizard: None, extend: None, revision: None, notice: None }
    }

    /// How a finished background step wakes the event loop (from any thread).
    pub fn set_wake(&mut self, wake: Wake) {
        self.wake = wake;
    }

    /// A dialog has the window (not while the signature's place is drawn
    /// on the page: the view scrolls and zooms meanwhile).
    pub fn is_open(&self) -> bool {
        self.wizard.as_ref().is_some_and(|w| w.drawing.is_none()) || self.extend.is_some() || self.notice.is_some() || self.trust.is_open()
    }

    /// The signature's place is being drawn on the page in view.
    pub fn drawing(&self) -> bool {
        self.wizard.as_ref().is_some_and(|w| w.drawing.is_some())
    }

    fn take_request(&mut self, r: Request, cx: Option<&SignCtx<'_>>) {
        if let Request::Trust = r {
            self.trust.open();
            return;
        }
        let Some(cx) = cx else { return };
        if self.wizard.is_some() || self.extend.is_some() {
            return;
        }
        let is_timestamp = r == Request::Timestamp;
        if cx.dirty && !matches!(r, Request::SaveRevision { .. }) {
            self.notice = Some((T::SaveFirstTitle.get().into(), T::SaveFirstBody.get().into()));
            return;
        }
        match r {
            Request::Sign { field } => self.wizard = Some(Wizard::new(cx, field, &self.wake)),
            Request::Timestamp | Request::Ltv => {
                let kind = if is_timestamp { ExtKind::Timestamp } else { ExtKind::Ltv };
                let hosts = match kind {
                    ExtKind::Timestamp => crate::net::host_of(&crate::trust_settings::config().tsa_url).into_iter().collect(),
                    ExtKind::Ltv => {
                        let mut certs: Vec<Vec<u8>> = Vec::new();
                        if let Some(c) = cx.checked {
                            for v in &c.validation.signatures {
                                certs.extend(v.chain_der.iter().cloned());
                            }
                            for s in &c.validation.report.signatures {
                                certs.extend(s.certificates.iter().cloned());
                            }
                        }
                        hosts_of(&certs)
                    }
                };
                self.extend = Some(Extend {
                    kind,
                    path: cx.path.to_path_buf(),
                    doc: cx.doc.clone(),
                    hosts,
                    password: Secret::new(),
                    doc_password: cx.password.filter(|p| !p.is_empty()).map(Secret::duplicate),
                    save_rx: None,
                    running: None,
                    error: None,
                });
            }
            Request::SaveRevision { field, end } => {
                let doc = cx.doc.clone();
                let dir = cx.path.parent().map(Path::to_path_buf);
                let name = suggested_name(cx.path, &format!("signed-version-{}", field.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_")));
                let shown = cx.path.to_path_buf();
                self.revision = spawn(&self.wake, move || -> Result<Option<PathBuf>, String> {
                    let mut d = rfd::FileDialog::new().set_title(T::RevTitle.get()).add_filter(T::PdfFilter.get(), &["pdf"]).set_file_name(name);
                    if let Some(dir) = dir {
                        d = d.set_directory(dir);
                    }
                    let Some(out) = d.save_file() else { return Ok(None) };
                    if same_file(&out, &shown) {
                        return Err(T::SameFile.get().to_owned());
                    }
                    let data = doc.raw_pdf().data().as_ref();
                    let end = usize::try_from(end).map_err(|e| e.to_string())?;
                    let part = data.get(..end).ok_or("the signature's byte range is outside the file")?;
                    write_new(&out, part).map_err(|e| e.to_string())?;
                    Ok(Some(out))
                });
            }
            Request::Trust => {}
        }
    }

    /// The dialogs, if any is open; `cx` is the shown document.
    pub fn show(&mut self, ctx: &egui::Context, cx: Option<SignCtx<'_>>, actions: &mut Vec<UiAction>) {
        for r in take_requests() {
            self.take_request(r, cx.as_ref());
        }
        self.trust.show(ctx, &self.wake);
        if let Some(r) = take(&mut self.revision) {
            match r {
                Ok(Some(p)) => {
                    crate::sig_panel::request_show(p.clone());
                    actions.push(UiAction::OpenPath(p));
                }
                Ok(None) => {}
                Err(e) => self.notice = Some((T::RevTitle.get().into(), T::FailedOther.fill(&[&e]))),
            }
        } else if self.revision.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        if let Some((t, b)) = &self.notice {
            let (t, b) = (t.clone(), b.clone());
            let r = egui::Modal::new(Id::unique("pdfrust-sign-notice")).frame(modal_frame(ctx)).show(ctx, |ui| {
                ui.set_width(crate::toolkit::dialog_width(ctx, 380.0));
                title(ui, &t);
                ui.add_space(6.0);
                body(ui, &b, *TEXT_DIM);
                ui.add_space(12.0);
                buttons_row(ui, |ui| ui.add(primary(T::Close.get())).clicked())
            });
            if r.inner || r.should_close() {
                self.notice = None;
            }
        }
        self.show_extend(ctx, actions);
        let view = cx.as_ref().map(|c| (c.page, c.page_rect, c.viewport, c.rotation));
        self.show_wizard(ctx, view, actions);
        // Asked for by these dialogs (e.g. "Trust settings…"): taken on the next run.
        if REQUESTS.with(|q| !q.borrow().is_empty()) {
            ctx.request_repaint();
        }
    }

    // -------------------------------------------------------------- extend

    fn show_extend(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        let Some(x) = &mut self.extend else { return };
        let wake = self.wake.clone();
        let pw_id = Id::unique("pdfrust-tsa-password-extend");
        if let Some(Some(out)) = take(&mut x.save_rx) {
            if same_file(&out, &x.path) {
                x.error = Some(T::SameFile.get().into());
            } else {
                let cfg = crate::trust_settings::config();
                let tsa = (x.kind == ExtKind::Timestamp && crate::trust_settings::tsa_url_ok(&cfg.tsa_url)).then(|| {
                    let mut t = TsaConfig::new(cfg.tsa_url.trim());
                    if !cfg.tsa_user.trim().is_empty() {
                        t.credentials = Some(Credentials::new(cfg.tsa_user.trim(), x.password.as_str()));
                    }
                    t
                });
                x.password = Secret::new();
                forget_field(ctx, pw_id);
                let (kind, doc, pw) = (x.kind, x.doc.clone(), x.doc_password.as_ref().map(Secret::duplicate));
                x.error = None;
                x.running = spawn(&wake, move || extend_job(kind, doc, out, tsa, pw));
            }
        }
        let mut close = false;
        if let Some(r) = take(&mut x.running) {
            match r {
                Ok(p) => {
                    crate::sig_panel::request_show(p.clone());
                    actions.push(UiAction::OpenPath(p));
                    close = true;
                }
                Err(SignError::Cancelled) => close = true,
                Err(e) => {
                    let hint = error_hint(&e).map(|h| format!(" {h}")).unwrap_or_default();
                    x.error = Some(format!("{}{hint}", T::FailedOther.fill(&[&lib_message(&e.to_string())])));
                }
            }
        }
        let busy = x.running.is_some() || x.save_rx.is_some();
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let cfg = crate::trust_settings::config();
        let r = egui::Modal::new(Id::unique("pdfrust-sign-extend")).frame(modal_frame(ctx)).show(ctx, |ui| {
            ui.set_width(crate::toolkit::dialog_width(ctx, 460.0));
            ui.spacing_mut().item_spacing.y = 6.0;
            let (t, intro) = match x.kind {
                ExtKind::Timestamp => (T::TsTitle, T::TsIntro),
                ExtKind::Ltv => (T::LtvTitle, T::LtvIntro),
            };
            title(ui, t.get());
            ui.add_space(4.0);
            body(ui, intro.get(), *TEXT_DIM);
            ui.add_space(4.0);
            let ready = match x.kind {
                ExtKind::Timestamp => match crate::net::host_of(&cfg.tsa_url) {
                    Some(h) if crate::trust_settings::tsa_url_ok(&cfg.tsa_url) => {
                        body(ui, &T::TsHost.fill(&[&h]), *TEXT);
                        if !cfg.tsa_user.trim().is_empty() {
                            ui.label(RichText::new(T::TsaPassword.get()).color(TEXT));
                            password_field(ui, pw_id, &mut x.password, T::TsaPasswordHint.get());
                        }
                        true
                    }
                    _ => {
                        body(ui, T::TsNone.get(), *WARN);
                        if ui.button(T::TrustSettings.get()).clicked() {
                            request(Request::Trust);
                        }
                        false
                    }
                },
                ExtKind::Ltv => {
                    if x.hosts.is_empty() {
                        body(ui, T::LtvHostsUnknown.get(), *TEXT);
                    } else {
                        body(ui, &T::LtvContacts.fill(&[&x.hosts.join(", ")]), *TEXT);
                    }
                    true
                }
            };
            body(ui, T::NewFile.get(), *TEXT_DIM);
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(T::Working.get()).color(TEXT_DIM));
                });
            }
            if let Some(e) = &x.error {
                body(ui, e, *DANGER);
            }
            ui.add_space(10.0);
            buttons_row(ui, |ui| {
                if ui.add_enabled(ready && !busy, primary(T::SaveAsOnline.get())).clicked() {
                    let suffix = if x.kind == ExtKind::Timestamp { "timestamped" } else { "ltv" };
                    x.save_rx = save_dialog(&wake, T::SaveTitle.get(), x.path.parent().map(Path::to_path_buf), suggested_name(&x.path, suffix));
                }
                if ui.add_enabled(!busy, Button::new(T::Cancel.get())).clicked() {
                    close = true;
                }
            });
        });
        if close || (r.should_close() && !busy) {
            forget_field(ctx, pw_id);
            self.extend = None;
        }
    }

    // -------------------------------------------------------------- wizard

    /// The dialog stepped aside: a slim bar over the page area and the
    /// rectangle on the page in view (`view`: its number, rectangle on
    /// screen, the page area, the view's turn).
    fn show_drawing(ctx: &egui::Context, w: &mut Wizard, view: Option<(usize, Option<Rect>, Option<Rect>, u32)>) {
        let Some((page, page_rect, viewport, rot)) = view else {
            w.drawing = None;
            return;
        };
        let pages = w.pages;
        let Some(d) = w.drawing.as_mut() else { return };
        // Another page scrolled into view: the rectangle goes there.
        if d.drag.is_none() && page != d.page && page < pages {
            d.page = page;
        }
        if let Some(pr) = page_rect.filter(|_| d.page == page) {
            crate::page_boxes::rect_overlay(ctx, "pdfrust-sign-place", pr, viewport, rot, &mut d.rect, &mut d.drag, &[], true);
        }
        let (done, cancel) = ctx.input_mut(|i| (i.consume_key(egui::Modifiers::NONE, egui::Key::Enter), i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)));
        let at = viewport.map_or(Pos2::new(ctx.content_rect().center().x, 60.0), |v| Pos2::new(v.center().x, v.top() + 10.0));
        let n = d.page + 1;
        let mut answer = if done { Some(true) } else if cancel { Some(false) } else { None };
        egui::Area::new(Id::unique("pdfrust-sign-place-bar")).order(egui::Order::Foreground).pivot(egui::Align2::CENTER_TOP).fixed_pos(at).show(ctx, |ui| {
            crate::toolkit::floating_frame(ctx).show(ui, |ui| {
                ui.set_max_width(620.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(T::DrawBar.fill(&[&n])).color(TEXT)).wrap());
                    if ui.add(primary(T::DrawDone.get())).clicked() {
                        answer = Some(true);
                    }
                    if ui.button(T::Cancel.get()).clicked() {
                        answer = Some(false);
                    }
                });
            });
        });
        match answer {
            Some(true) => w.finish_drawing(),
            Some(false) => w.drawing = None,
            None => {}
        }
    }

    fn show_wizard(&mut self, ctx: &egui::Context, view: Option<(usize, Option<Rect>, Option<Rect>, u32)>, actions: &mut Vec<UiAction>) {
        let Some(w) = &mut self.wizard else { return };
        if w.drawing.is_some() {
            Self::show_drawing(ctx, w, view);
            return;
        }
        let current_page = view.map(|v| v.0);
        let wake = self.wake.clone();
        let pw_id = Id::unique("pdfrust-pfx-password");
        let tsa_id = Id::unique("pdfrust-tsa-password");
        w.poll();
        if let Some(Some(out)) = take(&mut w.save_rx) {
            if same_file(&out, &w.path) {
                w.error = Some(T::SameFile.get().into());
            } else {
                let spec = match &w.chosen {
                    Chosen::Store(t) => Some(IdSpec::Store(t.clone())),
                    Chosen::File(p) => Some(IdSpec::File { pfx: p.clone(), password: std::mem::replace(&mut w.password, Secret::new()) }),
                    Chosen::None => None,
                };
                if let Some(spec) = spec {
                    let opts = w.options();
                    w.tsa_password = Secret::new();
                    forget_field(ctx, pw_id);
                    forget_field(ctx, tsa_id);
                    let name = w.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    let prompt = T::Prompt.fill(&[&name]);
                    let (doc, ltv, hwnd) = (w.doc.clone(), w.ltv, w.hwnd);
                    w.error = None;
                    w.running = spawn(&wake, move || sign_job(doc, out, spec, opts, ltv, hwnd, prompt));
                }
            }
        }
        let mut close = false;
        if let Some(r) = take(&mut w.running) {
            match r {
                Ok(done) => {
                    crate::sig_panel::request_show(done.path.clone());
                    actions.push(UiAction::OpenPath(done.path));
                    if let Some(warn) = done.warning {
                        self.notice = Some((T::Title.get().into(), warn));
                    }
                    close = true;
                }
                // The user cancelled the PIN dialog: nothing to say.
                Err(SignError::Cancelled) => close = true,
                Err(e) => {
                    // A wrong password: the file is asked for again.
                    let hint = error_hint(&e).map(|h| format!(" {h}")).unwrap_or_default();
                    w.error = Some(format!("{}{hint}", T::Failed.fill(&[&lib_message(&e.to_string())])));
                }
            }
        }
        if close {
            forget_field(ctx, pw_id);
            forget_field(ctx, tsa_id);
            self.wizard = None;
            return;
        }
        let w = self.wizard.as_mut().expect("open");
        if w.busy() || w.preflight_rx.is_some() || w.certs_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        // Each step scrolls in a viewport that grows back with its
        // content (a raw scroll area in a modal only gets last frame's
        // height, so a tall step after a short one would stay squeezed).
        let max_h = (ctx.content_rect().height() - 260.0).clamp(180.0, 500.0);
        let r = egui::Modal::new(Id::unique("pdfrust-sign-dialog")).frame(modal_frame(ctx)).show(ctx, |ui| {
            ui.set_width(crate::toolkit::dialog_width(ctx, 540.0));
            ui.spacing_mut().item_spacing.y = 6.0;
            title(ui, T::Title.get());
            let n = Step::ALL.len();
            ui.label(RichText::new(T::StepOf.fill(&[&(w.step.index() + 1), &n, &w.step.name()])).size(crate::theme::CAPTION).color(TEXT_DIM));
            ui.add_space(6.0);
            crate::toolkit::scroll(ui, ("pdfrust-sign-step", w.step.index()), max_h, |ui| match w.step {
                Step::Check => step_check(ui, w),
                Step::Identity => step_identity(ui, w, &wake, pw_id),
                Step::Look => step_look(ui, w, &wake, current_page),
                Step::Options => step_options(ui, w, tsa_id),
                Step::Save => step_save(ui, w),
            });
            if let Some(e) = &w.error {
                ui.add_space(4.0);
                body(ui, e, *DANGER);
            }
            ui.add_space(12.0);
            buttons_row(ui, |ui| {
                let busy = w.busy();
                let can_next = !busy
                    && match w.step {
                        Step::Check => w.preflight.as_ref().is_some_and(|p| p.can_sign),
                        Step::Identity => w.chosen != Chosen::None,
                        _ => true,
                    };
                if w.step == Step::Save {
                    let online = w.timestamp || w.ltv;
                    let label = if online { T::SaveAsOnline } else { T::SaveAs };
                    if ui.add_enabled(!busy, primary(label.get())).clicked() {
                        w.error = None;
                        w.save_rx = save_dialog(&wake, T::SaveTitle.get(), w.path.parent().map(Path::to_path_buf), suggested_name(&w.path, "signed"));
                    }
                } else if ui.add_enabled(can_next, primary(T::Next.get())).clicked() {
                    w.error = None;
                    w.step = Step::ALL[(w.step.index() + 1).min(n - 1)];
                }
                if w.step != Step::Check && ui.add_enabled(!busy, Button::new(T::Back.get())).clicked() {
                    w.error = None;
                    w.step = Step::ALL[w.step.index().saturating_sub(1)];
                }
                if ui.add_enabled(!busy, Button::new(T::Cancel.get())).clicked() {
                    close = true;
                }
            });
        });
        if close || (r.should_close() && !w.busy()) {
            forget_field(ctx, pw_id);
            forget_field(ctx, tsa_id);
            self.wizard = None;
        }
    }
}

fn step_check(ui: &mut egui::Ui, w: &Wizard) {
    let Some(p) = &w.preflight else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(T::Checking.get()).color(TEXT_DIM));
        });
        return;
    };
    if p.can_sign {
        body(ui, T::CanSign.get(), *TEXT);
    } else {
        body(ui, T::CannotSign.get(), *DANGER);
        for b in &p.blockers {
            body(ui, &format!("• {}", lib_message(b)), *DANGER);
        }
    }
    if !p.warnings.is_empty() {
        ui.add_space(4.0);
        body(ui, T::Notes.get(), *TEXT);
        for m in &p.warnings {
            body(ui, &format!("• {}", lib_message(m)), *WARN);
        }
    }
    ui.add_space(4.0);
    hint(ui, &T::Existing.fill(&[&p.signatures, &p.doc_timestamps]));
    match &w.field {
        Some(f) => hint(ui, &T::IntoField.fill(&[f])),
        None => hint(ui, T::NewField.get()),
    }
    hint(ui, T::NewFile.get());
}

fn step_identity(ui: &mut egui::Ui, w: &mut Wizard, wake: &Wake, pw_id: Id) {
    match &w.certs {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(T::LoadingCerts.get()).color(TEXT_DIM));
            });
        }
        Some(Err(e)) => body(ui, &T::CertsFailed.fill(&[e]), *WARN),
        Some(Ok(list)) if list.is_empty() => body(ui, T::NoCerts.get(), *TEXT_DIM),
        #[cfg(windows)]
        Some(Ok(list)) => {
            let mut pick = None;
            for c in list {
                let on = w.chosen == Chosen::Store(c.thumbprint.clone());
                let fill = if on { *crate::theme::ACCENT_SOFT } else { Color32::TRANSPARENT };
                let resp = Frame::new()
                    .fill(fill)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(c.info.subject.display()).color(TEXT).strong()).selectable(false));
                        let mut facts = vec![T::IssuedBy.fill(&[&c.info.issuer.display()])];
                        if let Some(t) = c.info.not_after {
                            facts.push(T::ValidUntil.fill(&[&crate::signatures::date(t)]));
                        }
                        ui.add(egui::Label::new(RichText::new(facts.join(" · ")).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false).wrap());
                        let mut notes = Vec::new();
                        if c.info.qualified {
                            notes.push(T::QualifiedClaim.get().to_owned());
                        }
                        if !c.for_documents {
                            notes.push(T::NotForDocuments.get().to_owned());
                        }
                        if let Some(p) = &c.provider {
                            notes.push(p.clone());
                        }
                        if !notes.is_empty() {
                            ui.add(egui::Label::new(RichText::new(notes.join(" · ")).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false).wrap());
                        }
                    })
                    .response;
                if ui.interact(resp.rect, Id::unique(("sign-cert", c.thumbprint.as_slice())), Sense::click()).clicked() {
                    pick = Some(c.thumbprint.clone());
                }
            }
            if let Some(t) = pick {
                w.chosen = Chosen::Store(t);
            }
        }
        #[cfg(not(windows))]
        Some(Ok(_)) => {}
    }
    if let Chosen::Store(t) = &w.chosen {
        if !listed(&w.certs, t) {
            body(ui, T::PickedOther.get(), *TEXT);
        }
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(w.pick_rx.is_none() && cfg!(windows), Button::new(T::Picker.get())).clicked() {
            let hwnd = w.hwnd;
            #[cfg(windows)]
            {
                w.pick_rx = spawn(wake, move || pdfrust_sign::cng::pick_certificate(hwnd, T::PickerTitle.get(), T::PickerText.get()).map_err(|e| e.to_string()));
            }
            #[cfg(not(windows))]
            let _ = hwnd;
        }
        if ui.add_enabled(w.file_rx.is_none(), Button::new(T::FromFile.get())).clicked() {
            w.file_rx = spawn(wake, || rfd::FileDialog::new().set_title(T::FromFile.get()).add_filter(T::FileFilter.get(), &["pfx", "p12"]).pick_file());
        }
    });
    if let Chosen::File(p) = &w.chosen {
        let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        ui.add_space(4.0);
        ui.label(RichText::new(name).color(TEXT).strong());
        ui.label(RichText::new(T::FilePassword.get()).color(TEXT));
        password_field(ui, pw_id, &mut w.password, T::FilePasswordHint.get());
    }
    ui.add_space(4.0);
    hint(ui, T::PinNote.get());
}

/// The certificate `t` is one of the list shown.
fn listed(certs: &Option<StoreCerts>, t: &[u8]) -> bool {
    #[cfg(windows)]
    {
        matches!(certs, Some(Ok(l)) if l.iter().any(|c| c.thumbprint == t))
    }
    #[cfg(not(windows))]
    {
        let _ = (certs, t);
        false
    }
}

fn step_look(ui: &mut egui::Ui, w: &mut Wizard, wake: &Wake, current_page: Option<usize>) {
    if w.existing_field() && !w.field_visible() {
        body(ui, T::FieldHasNoPlace.get(), *TEXT_DIM);
        w.visible = false;
        return;
    }
    ui.radio_value(&mut w.visible, false, T::Invisible.get());
    ui.radio_value(&mut w.visible, true, T::Visible.get());
    if !w.visible {
        return;
    }
    ui.add_space(4.0);
    egui::Grid::new("sign-look").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
        if w.existing_field() {
            ui.label("");
            hint(ui, T::FieldPlace.get());
            ui.end_row();
        } else {
            if w.drawn.is_none() {
                ui.label(RichText::new(T::Page.get()).color(TEXT));
                let mut p = w.page + 1;
                ui.add(egui::DragValue::new(&mut p).range(1..=w.pages.max(1)));
                w.page = p.saturating_sub(1).min(w.pages.saturating_sub(1));
                ui.end_row();
            }
            ui.label(RichText::new(T::Position.get()).color(TEXT));
            ui.horizontal_wrapped(|ui| {
                for (c, t) in [(Corner::TopLeft, T::TopLeft), (Corner::TopRight, T::TopRight), (Corner::BottomLeft, T::BottomLeft), (Corner::BottomRight, T::BottomRight)] {
                    if ui.add(Button::selectable(w.drawn.is_none() && w.corner == c, t.get())).clicked() {
                        w.corner = c;
                        w.drawn = None;
                    }
                }
                if ui.add(Button::selectable(w.drawn.is_some(), T::DrawOnPage.get())).clicked() {
                    w.start_drawing(current_page.unwrap_or(w.page));
                }
            });
            ui.end_row();
            if let Some((page, r)) = w.drawn {
                ui.label("");
                let mm = |v: f64| format!("{:.0}", v * 25.4 / 72.0);
                hint(ui, &T::DrawnPlace.fill(&[&(page + 1), &mm(r[2] - r[0]), &mm(r[3] - r[1])]));
                ui.end_row();
            } else {
                ui.label(RichText::new(T::Size.get()).color(TEXT));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut w.width_mm).range(15.0..=200.0).speed(0.5));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut w.height_mm).range(8.0..=120.0).speed(0.5));
                });
                ui.end_row();
            }
        }
        ui.label(RichText::new(T::LayoutLabel.get()).color(TEXT));
        ui.horizontal_wrapped(|ui| {
            for (l, t) in [(Look::TextOnly, T::LayoutText), (Look::ImageOnly, T::LayoutImage), (Look::ImageAndText, T::LayoutBoth)] {
                if ui.add(Button::selectable(w.look == l, t.get())).clicked() {
                    w.look = l;
                }
            }
        });
        ui.end_row();
        if w.look != Look::TextOnly {
            ui.label("");
            ui.horizontal(|ui| {
                if ui.add_enabled(w.image_rx.is_none(), Button::new(T::ChooseImage.get())).clicked() {
                    w.image_rx = spawn(wake, || -> Option<Result<(String, Vec<u8>), ()>> {
                        let f = rfd::FileDialog::new().set_title(T::ChooseImage.get()).add_filter(T::ImageFilter.get(), &["png", "jpg", "jpeg"]).pick_file()?;
                        let ok = std::fs::metadata(&f).is_ok_and(|m| m.len() <= 10 << 20);
                        let b = if ok { std::fs::read(&f).ok() } else { None };
                        Some(match b {
                            Some(b) if b.starts_with(b"\x89PNG\r\n\x1a\n") || b.starts_with(&[0xFF, 0xD8, 0xFF]) => {
                                Ok((f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), b))
                            }
                            _ => Err(()),
                        })
                    });
                }
                match &w.image {
                    Some((name, _)) => {
                        ui.label(RichText::new(name).color(TEXT_DIM));
                    }
                    None => {
                        ui.label(RichText::new(T::NoImage.get()).color(TEXT_DIM));
                    }
                }
            });
            ui.end_row();
            // The signatures saved with Fill & Sign, as images.
            if !w.saved.is_empty() {
                ui.label(RichText::new(T::SavedSignatures.get()).color(TEXT));
                ui.horizontal_wrapped(|ui| {
                    for i in 0..w.saved.len() {
                        let on = w.saved_pick == Some(i) && w.image.is_some();
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(84.0, 34.0), Sense::click());
                        let p = ui.painter();
                        p.rect_filled(rect, CornerRadius::same(4), Color32::WHITE);
                        let edge = if on { Stroke::new(2.0, *ACCENT) } else { Stroke::new(1.0, POPUP_EDGE) };
                        p.rect_stroke(rect, CornerRadius::same(4), edge, egui::StrokeKind::Inside);
                        crate::stamps::paint_signature(p, rect.shrink(4.0), &w.saved[i], Color32::from_gray(20));
                        let label = T::SavedSignature.fill(&[&(i + 1)]);
                        if resp.on_hover_text(&label).clicked() {
                            if let Some(png) = crate::stamps::signature_image(&w.saved[i], 240) {
                                w.image = Some((label, png));
                                w.image_error = false;
                                w.saved_pick = Some(i);
                            }
                        }
                    }
                });
                ui.end_row();
            }
        }
        ui.label(RichText::new(T::Include.get()).color(TEXT));
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut w.show_label, T::IncLabel.get());
            ui.checkbox(&mut w.show_name, T::IncName.get());
            ui.checkbox(&mut w.show_date, T::IncDate.get());
            ui.checkbox(&mut w.show_reason, T::IncReason.get());
            ui.checkbox(&mut w.show_location, T::IncLocation.get());
        });
        ui.end_row();
        for (label, s) in [(T::Reason, &mut w.reason), (T::Location, &mut w.location), (T::Contact, &mut w.contact)] {
            ui.label(RichText::new(label.get()).color(TEXT));
            ui.add(TextEdit::singleline(s).hint_text(T::Optional.get()).desired_width(300.0));
            ui.end_row();
        }
    });
    if w.image_error {
        body(ui, T::ImageBad.get(), *DANGER);
    }
    let name = w.signer_name();
    let labels = Wizard::labels();
    let bad = unprintable(&[&name, &w.reason, &w.location, &labels.signed_by, &labels.date, &labels.reason, &labels.location]);
    if !bad.is_empty() {
        body(ui, &T::Unprintable.fill(&[&bad]), *WARN);
    }
    ui.add_space(6.0);
    hint(ui, T::Preview.get());
    preview(ui, w, &name);
}

/// A sketch of the visible signature (paper white, the fonts approximate).
fn preview(ui: &mut egui::Ui, w: &Wizard, name: &str) {
    let (bw, bh) = match (w.field_place, w.drawn) {
        (Some((_, r)), _) if w.field_visible() => ((r[2] - r[0]) as f32, (r[3] - r[1]) as f32),
        (_, Some((_, r))) => ((r[2] - r[0]) as f32, (r[3] - r[1]) as f32),
        _ => (mm_to_pt(w.width_mm) as f32, mm_to_pt(w.height_mm) as f32),
    };
    let scale = (320.0 / bw.max(1.0)).min(130.0 / bh.max(1.0)).min(3.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(bw * scale, bh * scale), Sense::hover());
    let p = ui.painter_at(rect.expand(1.0));
    p.rect_filled(rect, CornerRadius::ZERO, Color32::WHITE);
    p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, Color32::from_gray(170)), egui::StrokeKind::Outside);
    let v = VisibleSignature {
        labels: Wizard::labels(),
        show_label: w.show_label,
        show_name: w.show_name,
        show_date: w.show_date,
        show_reason: w.show_reason,
        show_location: w.show_location,
        ..Default::default()
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let date = pdfrust_sign::signer::pdf_date(now);
    let date = date.get(2..10).map(|d| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8])).unwrap_or_default();
    let lines = appearance_lines(&v, name, &date, &w.reason, &w.location);
    let look = if w.image.is_some() { w.look } else { Look::TextOnly };
    let (img, text) = areas(bw, bh, w.image.is_some(), !lines.is_empty(), look);
    // [x, y-from-bottom, w, h] in points -> screen.
    let to_screen = |a: [f32; 4]| Rect::from_min_size(Pos2::new(rect.left() + a[0] * scale, rect.bottom() - (a[1] + a[3]) * scale), Vec2::new(a[2] * scale, a[3] * scale));
    if let Some(a) = img {
        let r = to_screen(a).shrink(4.0);
        p.rect_filled(r, CornerRadius::same(2), Color32::from_gray(232));
        let s = Stroke::new(1.0, Color32::from_gray(160));
        p.line_segment([r.left_top(), r.right_bottom()], s);
        p.line_segment([r.right_top(), r.left_bottom()], s);
    }
    if let Some(a) = text {
        let r = to_screen(a).shrink(3.0 * scale.min(1.5));
        let total: f32 = lines.iter().map(|l| l.2 * 1.2).sum();
        let longest = lines.iter().map(|l| l.0.chars().count() as f32 * 0.52 * l.2).fold(1.0, f32::max);
        let size = (r.height() / total.max(0.1)).min(r.width() / longest).clamp(3.0, 14.0 * scale);
        let mut y = r.center().y - total * size / 2.0;
        for (t, bold, s) in &lines {
            let font = crate::theme::page_font(size * s);
            let color = if *bold { Color32::BLACK } else { Color32::from_gray(40) };
            p.text(Pos2::new(r.left(), y), egui::Align2::LEFT_TOP, t, font, color);
            y += size * s * 1.2;
        }
    }
}

fn step_options(ui: &mut egui::Ui, w: &mut Wizard, tsa_id: Id) {
    let first = w.preflight.as_ref().is_some_and(|p| p.signatures == 0);
    egui::Grid::new("sign-options").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
        ui.label(RichText::new(T::Format.get()).color(TEXT));
        ui.horizontal(|ui| {
            for (f, t) in [(SubFilter::CadesDetached, T::FormatPades), (SubFilter::Pkcs7Detached, T::FormatLegacy)] {
                if ui.add(Button::selectable(w.sub_filter == f, t.get())).clicked() {
                    w.sub_filter = f;
                }
            }
        });
        ui.end_row();
        ui.label(RichText::new(T::Digest.get()).color(TEXT));
        ui.horizontal(|ui| {
            for d in [DigestAlg::Sha256, DigestAlg::Sha384, DigestAlg::Sha512] {
                if ui.add(Button::selectable(w.digest == d, d.name())).clicked() {
                    w.digest = d;
                }
            }
        });
        ui.end_row();
        ui.label(RichText::new(T::Certify.get()).color(TEXT));
        ui.add_enabled_ui(first, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (c, t) in [
                    (None, T::CertifyNone),
                    (Some(MdpPermission::NoChanges), T::CertifyNoChanges),
                    (Some(MdpPermission::FormFilling), T::CertifyForms),
                    (Some(MdpPermission::Annotations), T::CertifyComments),
                ] {
                    if ui.add(Button::selectable(w.certify == c, t.get())).clicked() {
                        w.certify = c;
                    }
                }
            });
        });
        ui.end_row();
    });
    if !first {
        w.certify = None;
        hint(ui, T::CertifyOnlyFirst.get());
    }
    ui.checkbox(&mut w.lock, T::Lock.get());
    ui.add_space(4.0);
    let cfg = crate::trust_settings::config();
    match crate::net::host_of(&cfg.tsa_url).filter(|_| crate::trust_settings::tsa_url_ok(&cfg.tsa_url)) {
        Some(host) => {
            ui.checkbox(&mut w.timestamp, T::Timestamp.fill(&[&host]));
            if w.timestamp && !cfg.tsa_user.trim().is_empty() {
                ui.indent("tsa-pw", |ui| {
                    ui.label(RichText::new(T::TsaPassword.get()).color(TEXT));
                    password_field(ui, tsa_id, &mut w.tsa_password, T::TsaPasswordHint.get());
                });
            }
        }
        None => {
            w.timestamp = false;
            ui.add_enabled(false, egui::Checkbox::new(&mut false, T::TimestampNone.get()));
            if ui.small_button(T::TrustSettings.get()).clicked() {
                request(Request::Trust);
            }
        }
    }
    ui.checkbox(&mut w.ltv, T::Ltv.get());
    if w.ltv {
        let hosts = w.chosen_der().map(|d| hosts_of(&[d])).unwrap_or_default();
        ui.indent("ltv-hosts", |ui| {
            if hosts.is_empty() {
                hint(ui, T::LtvHostsUnknown.get());
            } else {
                hint(ui, &T::LtvHosts.fill(&[&hosts.join(", ")]));
            }
        });
    }
}

fn step_save(ui: &mut egui::Ui, w: &Wizard) {
    body(ui, T::NewFile.get(), *TEXT);
    if w.running.is_some() {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(T::Signing.get()).color(TEXT));
        });
        hint(ui, T::SigningPin.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawn_place_maps_to_user_space_on_rotated_pages() {
        let crop = [0.0, 0.0, 600.0, 800.0];
        for rot in [0, 90, 180, 270] {
            // A place from the corners round trips.
            let r = place(crop, rot, Corner::BottomRight, 100.0, 50.0, 10.0);
            let f = user_to_fraction(crop, rot, r);
            let back = fraction_to_user(crop, rot, f);
            for k in 0..4 {
                assert!((back[k] - r[k]).abs() < 0.05, "{rot}: {back:?} vs {r:?}");
            }
            // Bottom right as shown is bottom right of the drawn fractions (y down).
            assert!(f[2] > 0.9 && f[3] > 0.9 && f[0] > 0.5 && f[1] > 0.5, "{rot}: {f:?}");
        }
        // The whole page is the crop box, whatever the turn.
        assert_eq!(fraction_to_user([10.0, 20.0, 110.0, 220.0], 90, [0.0, 0.0, 1.0, 1.0]), [10.0, 20.0, 110.0, 220.0]);
        // On a page turned 90° (clockwise), the top left as shown is the
        // user space's origin; the shown width runs up the user space.
        let r = fraction_to_user(crop, 90, [0.0, 0.0, 0.1, 0.1]);
        assert!(r[0].abs() < 1e-6 && r[1].abs() < 1e-6 && (r[2] - 60.0).abs() < 1e-3 && (r[3] - 80.0).abs() < 1e-3, "{r:?}");
    }

    #[test]
    fn placement_follows_the_shown_page() {
        let crop = [0.0, 0.0, 600.0, 800.0];
        // Unrotated: bottom right is near (600, 0).
        assert_eq!(place(crop, 0, Corner::BottomRight, 100.0, 50.0, 10.0), [490.0, 10.0, 590.0, 60.0]);
        assert_eq!(place(crop, 0, Corner::TopLeft, 100.0, 50.0, 10.0), [10.0, 740.0, 110.0, 790.0]);
        // Turned 90° clockwise: the shown page is 800 x 600; its bottom right
        // corner is the user space's top right... (x1, y1) of the crop box.
        let r = place(crop, 90, Corner::BottomRight, 100.0, 50.0, 10.0);
        assert_eq!(r, [540.0, 690.0, 590.0, 790.0]);
        // 180°: bottom right shown is the user space's top left.
        assert_eq!(place(crop, 180, Corner::BottomRight, 100.0, 50.0, 10.0), [10.0, 740.0, 110.0, 790.0]);
        // 270°: bottom right shown is the user space's bottom left.
        assert_eq!(place(crop, 270, Corner::BottomRight, 100.0, 50.0, 10.0), [10.0, 10.0, 60.0, 110.0]);
        // A crop box away from the origin; a box larger than the page shrinks.
        let r = place([100.0, 100.0, 200.0, 150.0], 0, Corner::BottomLeft, 300.0, 300.0, 10.0);
        assert_eq!(r, [100.0, 100.0, 200.0, 150.0]);
        assert!((mm_to_pt(25.4) - 72.0).abs() < 1e-9);
    }

    #[test]
    fn the_preview_lays_out_as_the_signature() {
        let v = VisibleSignature::default();
        let lines = appearance_lines(&v, "Ana Horvat", "2026-11-22", "", "Zagreb");
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1], ("Ana Horvat".to_owned(), true, 1.3));
        assert_eq!(lines[3].0, "Location: Zagreb");
        assert_eq!(areas(200.0, 50.0, true, true, Look::ImageAndText), (Some([0.0, 0.0, 80.0, 50.0]), Some([80.0, 0.0, 120.0, 50.0])));
        assert_eq!(areas(50.0, 200.0, true, true, Look::ImageAndText).0, Some([0.0, 100.0, 50.0, 100.0]));
        assert_eq!(areas(200.0, 50.0, true, true, Look::ImageOnly), (Some([0.0, 0.0, 200.0, 50.0]), None));
        assert_eq!(areas(200.0, 50.0, false, true, Look::ImageOnly), (None, Some([0.0, 0.0, 200.0, 50.0])));
        assert_eq!(unprintable(&["Čačić Đurđa", "Zagreb"]), "");
        // A private-use character no font has.
        assert_eq!(unprintable(&["a\u{10FFFD}"]), "\u{10FFFD}");
    }

    #[test]
    fn urls_and_hosts_come_from_certificates() {
        let mut der = vec![0x30, 0x10];
        let url = b"http://ocsp.example.hr/";
        der.push(0x86);
        der.push(url.len() as u8);
        der.extend_from_slice(url);
        der.extend_from_slice(&[0x86, 0x05]);
        der.extend_from_slice(b"ldap:");
        let url2 = b"https://crl.example.hr/ca.crl";
        der.push(0x86);
        der.push(url2.len() as u8);
        der.extend_from_slice(url2);
        assert_eq!(cert_urls(&der), vec!["http://ocsp.example.hr/".to_owned(), "https://crl.example.hr/ca.crl".to_owned()]);
        assert_eq!(hosts_of(&[der.clone(), der]), vec!["ocsp.example.hr".to_owned(), "crl.example.hr".to_owned()]);
    }

    #[test]
    fn names_messages_and_hints() {
        assert_eq!(suggested_name(Path::new("C:/d/Ugovor.pdf"), "signed"), "Ugovor-signed.pdf");
        assert!(same_file(Path::new("C:/d/a.pdf"), Path::new("C:/d/a.pdf")));
        assert_eq!(error_hint(&SignError::Cancelled), None);
        assert!(error_hint(&SignError::WrongPassword).is_some());
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(lib_message("the certificate has expired"), "certifikat je istekao");
        assert_eq!(lib_message("something else"), "something else");
        crate::l10n::set_lang(crate::l10n::Lang::En);
        assert_eq!(lib_message("the certificate has expired"), "the certificate has expired");
        // A request queue on the interface thread.
        request(Request::Ltv);
        assert_eq!(take_requests(), vec![Request::Ltv]);
        assert!(take_requests().is_empty());
    }

    #[test]
    fn nothing_goes_online_unless_asked() {
        let w_opts = SignOptions::default();
        assert!(w_opts.timestamp.is_none());
        let mut s = String::from("secret");
        wipe_string(&mut s);
        assert!(s.is_empty());
    }
}
