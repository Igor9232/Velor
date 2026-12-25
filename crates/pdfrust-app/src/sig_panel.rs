//! The "Signatures" tab of the side panel: every signature and document
//! time-stamp of the shown document in the order they were applied, then
//! its empty signature fields.
//!
//! Each entry says who signed, a one-line verdict, the signing time and
//! where it comes from (a trusted time-stamp, or the signer's own clock: a
//! claim), the PAdES level, long-term validation, what changed after
//! signing, the trust source and what the EU trusted lists say (or only
//! what the certificate claims). "Details" lists the individual checks and
//! the revocation status of each certificate. Verified facts and claims are
//! worded apart; green only for a signature whose checks all passed.
//!
//! The tab is there while the document has signature fields (the check of
//! `signatures.rs` found any).

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use egui::{Color32, CornerRadius, RichText, Sense, Stroke, Vec2};
use pdfrust_sign::policy::{CheckResult, Indication, PadesLevel, SignatureFormat, SignatureValidation, SubIndication, TrustSource};
use pdfrust_sign::revocation::{CertRevocation, EvidenceKind, RevocationSource, RevocationStatus};
use pdfrust_sign::{Kind, Signature, Status, TimeSource, Trust};

use crate::l10n::{texts, Text};
use crate::signatures::{date, flat_button, status_icon, text as st, time, SigUi, Signatures};
use crate::theme::{ACCENT, ACCENT_FILL, CARD_BG, CARD_EDGE, CHROME_EDGE, DANGER, GOOD, ON_ACCENT_FILL, RADIUS, TEXT, TEXT_DIM, WARN};
use crate::viewport::Viewport;

texts! { pub enum T {
    Tab = "Signatures", "Potpisi";
    TabTip = "Digital signatures of the document", "Digitalni potpisi dokumenta";
    Checking = "Checking the signatures…", "Provjera potpisa…";
    NoSignatures = "Not signed yet.", "Još nije potpisan.";
    TimeStamp = "Document time-stamp", "Vremenski žig dokumenta";
    // Verdicts.
    VerdictValid = "Valid: every check passed.", "Valjan: sve provjere su prošle.";
    // `{0}`: the sub-indication (ETSI name).
    VerdictIncomplete = "The signature verifies, but its validation is not complete ({0}).", "Potpis je ispravan, ali provjera nije potpuna ({0}).";
    // Times.
    SignedProven = "Signed {0}, proven by a trusted time-stamp", "Potpisano {0}, dokazano pouzdanim vremenskim žigom";
    SignedClaimed = "Signed {0}, as the signer's computer claims (not verified)", "Potpisano {0}, prema navodu računala potpisnika (nije provjereno)";
    StampedAt = "Time-stamped {0}", "Vremenski žig: {0}";
    StampedClaimed = "Time-stamped {0} (the authority is not trusted: not verified)", "Vremenski žig: {0} (izdavatelj nije pouzdan: nije provjereno)";
    // Level, LTV.
    Level = "PAdES {0}", "PAdES {0}";
    LevelLegacy = "{0} (not a PAdES baseline signature)", "{0} (nije osnovni PAdES potpis)";
    LtvYes = "LTV enabled", "LTV omogućen";
    LtvNo = "Not LTV enabled: {0}", "LTV nije omogućen: {0}";
    LtvNoReason = "Not LTV enabled", "LTV nije omogućen";
    // Trust.
    SourceSystem = "Trusted through the Windows certificate store", "Pouzdan preko spremišta certifikata sustava Windows";
    SourceOwn = "Trusted through your root certificates", "Pouzdan preko vaših korijenskih certifikata";
    SourceAatl = "Trusted through the Adobe Approved Trust List", "Pouzdan preko Adobeova popisa odobrenih pouzdanih certifikata";
    SourceEu = "Trusted through the EU Trusted Lists", "Pouzdan preko pouzdanih popisa EU-a";
    NotTrusted = "Not trusted", "Nije pouzdan";
    // `{0}`: territory, `{1}`: date.
    EuConfirmed = "Qualified status confirmed by the EU Trusted List ({0}, as of {1})", "Kvalificirani status potvrđen pouzdanim popisom EU-a ({0}, stanje {1})";
    EuNotGranted = "Not granted in the EU Trusted List ({0}, as of {1})", "Nije odobren u pouzdanom popisu EU-a ({0}, stanje {1})";
    EuEsig = "qualified for electronic signatures", "kvalificiran za elektroničke potpise";
    EuEseal = "qualified for electronic seals", "kvalificiran za elektroničke pečate";
    EuNotQualified = "not qualified", "nije kvalificiran";
    EuQscd = "key on a qualified creation device", "ključ na kvalificiranom sredstvu za izradu";
    EuPinned = "the list was pinned by its hash; its signature was not verified", "popis je potvrđen sažetkom; njegov potpis nije provjeren";
    // Details.
    Details = "Details", "Pojedinosti";
    HideDetails = "Hide details", "Sakrij pojedinosti";
    Checks = "Checks", "Provjere";
    Revocation = "Revocation", "Opoziv";
    TsRevocation = "Revocation (time-stamp)", "Opoziv (vremenski žig)";
    NoRevocation = "No revocation data was checked.", "Podaci o opozivu nisu provjereni.";
    Passed = "passed", "prošlo";
    Failed = "failed", "nije prošlo";
    Indeterminate = "indeterminate", "neodređeno";
    Skipped = "not applicable", "nije primjenjivo";
    Downloaded = "Downloaded: {0}", "Preuzeto: {0}";
    // `{0}`: certificate, `{1}`: status, `{2}`: source.
    RevLine = "{0}: {1} ({2})", "{0}: {1} ({2})";
    RevGood = "not revoked", "nije opozvan";
    RevRevoked = "revoked {0}", "opozvan {0}";
    RevUnknown = "status unknown", "status nepoznat";
    RevNoCheck = "no check needed (OCSP responder)", "provjera nije potrebna (OCSP poslužitelj)";
    // `{0}`: kind (CRL/OCSP), `{1}`: date.
    RevFromDss = "{0} in the document, issued {1}", "{0} u dokumentu, izdan {1}";
    RevFromSignature = "{0} in the signature, issued {1}", "{0} u potpisu, izdan {1}";
    RevFromOnline = "{0} downloaded, issued {1}", "{0} preuzet, izdan {1}";
    RevFromSystem = "Windows", "Windows";
    RevNoSource = "no data", "nema podataka";
    // Actions.
    ShowCert = "Certificate", "Certifikat";
    Copy = "Copy details", "Kopiraj pojedinosti";
    GoTo = "Go to field", "Idi na polje";
    SignedVersion = "Signed version…", "Potpisana verzija…";
    SignedVersionTip = "Save the document as it was when this signature was applied, and open it", "Spremi dokument kakav je bio kad je ovaj potpis stavljen i otvori ga";
    EmptyField = "Empty signature field", "Prazno polje za potpis";
    // `{0}`: page number.
    OnPage = "page {0}", "stranica {0}";
    Invisible = "invisible", "nevidljivo";
    Locked = "locked by an earlier signature", "zaključano ranijim potpisom";
    Sign = "Sign…", "Potpiši…";
    AddTimestamp = "Add document time-stamp…", "Dodaj vremenski žig dokumenta…";
    AddLtv = "Add long-term validation data…", "Dodaj podatke za dugoročnu provjeru…";
    Settings = "Trust settings…", "Postavke pouzdanosti…";
    Open = "Open in a window", "Otvori u prozoru";
    // Check names (`pdfrust_sign` check ids).
    CkFormat = "Format", "Format";
    CkSigningCert = "Signing certificate", "Certifikat potpisnika";
    CkDigest = "Signed content unchanged", "Potpisani sadržaj nepromijenjen";
    CkValue = "Signature value", "Vrijednost potpisa";
    CkChanges = "Changes after signing", "Izmjene nakon potpisivanja";
    CkCrypto = "Algorithm strength", "Jačina algoritama";
    CkRevocation = "Revocation", "Opoziv";
    CkCertValidity = "Certificate validity and trust", "Valjanost i pouzdanost certifikata";
    CkTimestamp = "Signature time-stamp", "Vremenski žig potpisa";
    CkTsDigest = "Time-stamp covers the signature", "Vremenski žig obuhvaća potpis";
    CkValidationData = "Validation data", "Podaci za provjeru";
    CkEu = "EU Trusted List", "Pouzdani popis EU-a";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// What the tab remembers (in `SigUi`).
#[derive(Debug, Default)]
pub struct PanelState {
    /// The report the expanded rows belong to.
    report: Option<u64>,
    /// Signatures whose details are open.
    expanded: Vec<usize>,
}

thread_local! {
    /// A document whose panel is to be shown once it is the shown one
    /// (after signing, the signed file opens in a new tab).
    static SHOW: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

thread_local! {
    /// The menu asked for the panel of the shown document.
    static SHOW_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Show the panel for `path` once that document is shown.
pub fn request_show(path: PathBuf) {
    SHOW.with(|s| *s.borrow_mut() = Some(path));
}

thread_local! {
    /// "Go to field": its page and rectangle (default user space), taken by
    /// the application (which scrolls to it and outlines it).
    static GOTO: std::cell::Cell<Option<(usize, [f64; 4])>> = const { std::cell::Cell::new(None) };
}

/// Show field `f` (scrolled into view, outlined for a moment): the page at
/// once, the place once the application takes [`take_goto`].
fn go_to_field(vp: &mut Viewport, page: usize, rect: [f64; 4]) {
    vp.go_to_page(page);
    if rect.iter().any(|&x| x != 0.0) {
        GOTO.with(|g| g.set(Some((page, rect))));
    }
}

/// The field "Go to field" asked for (once).
pub fn take_goto() -> Option<(usize, [f64; 4])> {
    GOTO.with(|g| g.take())
}

/// Show the panel of the shown document.
pub fn request_show_now() {
    SHOW_NOW.with(|s| s.set(true));
}

/// Whether the panel should be opened now (asked for the shown document);
/// the request is then forgotten.
pub fn take_show_request(shown: Option<&Path>, sigs: &Signatures) -> bool {
    if SHOW_NOW.with(|s| s.replace(false)) && sigs.report().is_some() {
        return true;
    }
    SHOW.with(|s| {
        let mut s = s.borrow_mut();
        let hit = match (s.as_deref(), shown) {
            (Some(want), Some(have)) => crate::recent::normalize(want) == crate::recent::normalize(have) && sigs.report().is_some(),
            _ => false,
        };
        if hit {
            *s = None;
        }
        hit
    })
}

/// The tab is offered: the document has signature fields.
pub fn wanted(sigs: &Signatures) -> bool {
    sigs.report().is_some()
}

thread_local! {
    /// Whether the side panel being drawn offers the tab (set by the panel
    /// for `nav::side_tabs`, which draws the tab strip).
    static TAB: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The side panel offers the tab in this run (before its tabs are drawn).
pub fn set_tab_shown(on: bool) {
    TAB.with(|t| t.set(on));
}

pub fn tab_shown() -> bool {
    TAB.with(|t| t.get())
}

pub fn tab_label() -> &'static str {
    T::Tab.get()
}

pub fn tab_tip() -> &'static str {
    T::TabTip.get()
}

// ------------------------------------------------------------------ wording

/// How a verdict is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Tone::Good => *GOOD,
            Tone::Warn => *WARN,
            Tone::Bad => *DANGER,
        }
    }

    /// The icon's status (a check mark only for good).
    fn icon(self) -> Status {
        match self {
            Tone::Good => Status::Valid,
            Tone::Warn => Status::TrustUnknown,
            Tone::Bad => Status::Invalid,
        }
    }
}

/// The one-line verdict: green only when the signature is valid and every
/// check of the detailed validation passed.
pub fn verdict(status: Status, indication: Option<(Indication, Option<SubIndication>)>) -> (Tone, String) {
    match (status, indication) {
        (Status::Valid, None | Some((Indication::TotalPassed, _))) => (Tone::Good, T::VerdictValid.get().into()),
        (Status::Valid, Some((_, sub))) => {
            let why = sub.map_or_else(|| "INDETERMINATE".to_owned(), |s| s.name().to_owned());
            (Tone::Warn, T::VerdictIncomplete.fill(&[&why]))
        }
        (Status::Invalid, _) => (Tone::Bad, st::status(status).into()),
        (s, _) => (Tone::Warn, st::status(s).into()),
    }
}

/// When it was signed, and whether that is proven or claimed.
pub fn time_line(s: &Signature) -> Option<String> {
    let proven = matches!(s.checked_at, Some((_, TimeSource::Timestamp)));
    if s.kind == Kind::DocTimeStamp {
        let t = s.timestamp.as_ref().and_then(|t| t.time)?;
        let trusted = s.timestamp.as_ref().is_some_and(|t| t.integrity.is_valid() && t.trust == Trust::Trusted);
        return Some(if trusted { T::StampedAt } else { T::StampedClaimed }.fill(&[&time(t)]));
    }
    match s.checked_at {
        Some((t, TimeSource::Timestamp)) if proven => Some(T::SignedProven.fill(&[&time(t)])),
        _ => s.signing_time.or(s.m).map(|t| T::SignedClaimed.fill(&[&time(t)])),
    }
}

pub fn level_line(v: &SignatureValidation) -> Option<String> {
    let l = v.level?;
    let name = T::Level.fill(&[&level_name(l)]);
    Some(if v.baseline || v.format == SignatureFormat::CadesDetached { name } else { T::LevelLegacy.fill(&[&name]) })
}

fn level_name(l: PadesLevel) -> &'static str {
    l.name()
}

/// "LTV enabled", or why not (the library's reason, in its words where it
/// has no translation).
pub fn ltv_line(v: &SignatureValidation) -> String {
    if v.ltv {
        return T::LtvYes.get().into();
    }
    match v.ltv_note.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(n) => T::LtvNo.fill(&[&ltv_reason(n)]),
        None => T::LtvNoReason.get().into(),
    }
}

/// The reasons `pdfrust_sign` gives, in the interface language.
fn ltv_reason(n: &str) -> String {
    if crate::l10n::lang() != crate::l10n::Lang::Hr {
        return n.to_owned();
    }
    if n == "the chain is not trusted" {
        return "lanac certifikata nije pouzdan".into();
    }
    if n == "revocation information is not all in the document" {
        return "podaci o opozivu nisu svi u dokumentu".into();
    }
    if let Some(who) = n.strip_prefix("no revocation information for ").and_then(|r| r.strip_suffix(" in the document")) {
        return format!("u dokumentu nema podataka o opozivu za {who}");
    }
    if n.starts_with("no trusted time-stamp") {
        return "nema pouzdanog vremenskog žiga".into();
    }
    n.to_owned()
}

pub fn trust_line(s: &Signature, v: Option<&SignatureValidation>) -> String {
    if s.trust != Trust::Trusted {
        return match &s.trust {
            Trust::Untrusted(_) => format!("{}: {}", T::NotTrusted.get(), st::trust(&s.trust)),
            _ => st::trust(&s.trust),
        };
    }
    match v.and_then(|v| v.trust_source) {
        Some(TrustSource::System) | None => T::SourceSystem.get().into(),
        Some(TrustSource::OwnRoots) => T::SourceOwn.get().into(),
        Some(TrustSource::Aatl) => T::SourceAatl.get().into(),
        Some(TrustSource::EuTrustedList) => T::SourceEu.get().into(),
    }
}

/// What the EU trusted lists confirm, else what the certificate claims.
pub fn qualification_line(s: &Signature, v: Option<&SignatureValidation>) -> Option<String> {
    if let Some(e) = v.and_then(|v| v.eu_trusted_list.as_ref()) {
        let when = e.list_issued.map(date).unwrap_or_else(|| "?".into());
        if !e.granted {
            return Some(T::EuNotGranted.fill(&[&e.territory, &when]));
        }
        let mut parts = vec![T::EuConfirmed.fill(&[&e.territory, &when])];
        let what = match (e.qualified_esig, e.qualified_eseal) {
            (true, _) => T::EuEsig.get(),
            (false, true) => T::EuEseal.get(),
            _ => T::EuNotQualified.get(),
        };
        parts.push(what.into());
        if e.qscd {
            parts.push(T::EuQscd.get().into());
        }
        if !e.list_signature_verified {
            parts.push(T::EuPinned.get().into());
        }
        return Some(parts.join("; "));
    }
    let c = s.signer.as_ref()?;
    c.qualified.then(|| st::qualified(c, s.trust == Trust::Trusted))
}

pub fn check_label(id: &str) -> String {
    let t = match id {
        "format" => T::CkFormat,
        "signing-certificate" => T::CkSigningCert,
        "message-digest" => T::CkDigest,
        "signature-value" => T::CkValue,
        "document-changes" => T::CkChanges,
        "cryptographic-constraints" => T::CkCrypto,
        "revocation" => T::CkRevocation,
        "certificate-validity" => T::CkCertValidity,
        "signature-timestamp" => T::CkTimestamp,
        "timestamp-digest" => T::CkTsDigest,
        "validation-data" => T::CkValidationData,
        "eu-trusted-list" => T::CkEu,
        other => return other.to_owned(),
    };
    t.get().into()
}

pub fn result_word(r: CheckResult) -> (&'static str, Color32) {
    match r {
        CheckResult::Passed => (T::Passed.get(), *GOOD),
        CheckResult::Failed => (T::Failed.get(), *DANGER),
        CheckResult::Indeterminate => (T::Indeterminate.get(), *WARN),
        CheckResult::Skipped => (T::Skipped.get(), *TEXT_DIM),
    }
}

pub fn revocation_line(r: &CertRevocation) -> String {
    let status = if r.no_check {
        T::RevNoCheck.get().to_owned()
    } else {
        match r.status {
            RevocationStatus::Good => T::RevGood.get().to_owned(),
            RevocationStatus::Revoked { at, .. } => T::RevRevoked.fill(&[&time(at)]),
            RevocationStatus::Unknown => T::RevUnknown.get().to_owned(),
        }
    };
    let kind = match r.kind {
        Some(EvidenceKind::Crl) => "CRL",
        Some(EvidenceKind::Ocsp) => "OCSP",
        Some(EvidenceKind::System) | None => "",
    };
    let issued = r.issued.map(date).unwrap_or_else(|| "?".into());
    let source = match r.source {
        Some(RevocationSource::Dss) => T::RevFromDss.fill(&[&kind, &issued]),
        Some(RevocationSource::SignedAttribute | RevocationSource::SignedData) => T::RevFromSignature.fill(&[&kind, &issued]),
        Some(RevocationSource::Online) => T::RevFromOnline.fill(&[&kind, &issued]),
        Some(RevocationSource::System) => T::RevFromSystem.get().into(),
        None => T::RevNoSource.get().into(),
    };
    T::RevLine.fill(&[&r.subject, &status, &source])
}

/// Where the signed revision ends: everything before it is the document
/// as it was signed (the signature value included).
pub fn revision_end(s: &Signature) -> Option<u64> {
    s.byte_range.iter().map(|&(o, l)| o.checked_add(l)).collect::<Option<Vec<u64>>>()?.into_iter().max()
}

/// `name`'s field: its page and rectangle.
fn field_page(sigs: &Signatures, name: &str) -> Option<(usize, [f64; 4])> {
    let f = sigs.checked()?.fields.iter().find(|f| f.name == name)?;
    Some((f.page?, f.rect))
}

// ------------------------------------------------------------------ the tab

fn small(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) {
    ui.add(egui::Label::new(RichText::new(text.into()).size(crate::theme::CAPTION).color(color)).wrap());
}

/// One signature (or empty field) as a card.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(*CARD_BG)
        .stroke(Stroke::new(1.0, *CARD_EDGE))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// The tab's main action: "Sign…" as a filled accent button.
fn sign_button(ui: &mut egui::Ui) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(T::Sign.get()).font(crate::theme::semibold(crate::theme::LABEL)).color(*ON_ACCENT_FILL))
            .fill(*ACCENT_FILL)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(RADIUS))
            .min_size(Vec2::new(64.0, 26.0)),
    )
}

/// The tab's content.
pub fn panel(ui: &mut egui::Ui, sigs: &Signatures, st_ui: &mut SigUi, vp: &mut Viewport) {
    let Some(report) = sigs.report() else {
        ui.add_space(12.0);
        ui.vertical_centered(|ui| small(ui, T::Checking.get(), *TEXT_DIM));
        if sigs.busy() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        return;
    };
    let validations = sigs.checked().map(|c| &c.validation.signatures[..]).unwrap_or(&[]);
    let id = sigs.report_id();
    let state = &mut st_ui.panel;
    if state.report != id {
        state.report = id;
        state.expanded.clear();
    }
    let file_len = report.file_len;
    let mut open_dialog = false;
    // The tab's actions, pinned above the list (never buried below a long
    // scroll): Sign first, as the one filled button.
    egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 8, top: 6, bottom: 6 }).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 4.0);
            if sign_button(ui).clicked() {
                crate::sign_dialog::request(crate::sign_dialog::Request::Sign { field: None });
            }
            ui.add_space(4.0);
            if !report.signatures.is_empty() {
                if flat_button(ui, T::AddTimestamp.get(), *ACCENT).clicked() {
                    crate::sign_dialog::request(crate::sign_dialog::Request::Timestamp);
                }
                if flat_button(ui, T::AddLtv.get(), *ACCENT).clicked() {
                    crate::sign_dialog::request(crate::sign_dialog::Request::Ltv);
                }
                if flat_button(ui, T::Open.get(), *ACCENT).clicked() {
                    open_dialog = true;
                }
            }
            if flat_button(ui, T::Settings.get(), *ACCENT).clicked() {
                crate::sign_dialog::request(crate::sign_dialog::Request::Trust);
            }
        });
    });
    let line = ui.available_rect_before_wrap();
    ui.painter().hline(line.x_range(), line.top(), Stroke::new(1.0, *CHROME_EDGE));
    egui::ScrollArea::vertical().id_salt("signature-panel").auto_shrink(false).show(ui, |ui| {
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 0)).show(ui, |ui| {
            if report.signatures.is_empty() {
                small(ui, T::NoSignatures.get(), *TEXT_DIM);
            }
            for (i, s) in report.signatures.iter().enumerate() {
                if i > 0 {
                    ui.add_space(6.0);
                }
                let v = validations.get(i).filter(|v| v.field == s.field);
                card(ui, |ui| entry(ui, i, s, v, state, sigs, vp, file_len));
            }
            if let Some(c) = sigs.checked() {
                let empty: Vec<_> = c.fields.iter().filter(|f| !f.signed).collect();
                for f in empty {
                    ui.add_space(6.0);
                    card(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(T::EmptyField.get()).size(crate::theme::LABEL).color(TEXT).strong()).wrap());
                        small(ui, &f.name, *TEXT_DIM);
                        let place = match f.page {
                            Some(p) if f.rect.iter().any(|&x| x != 0.0) => T::OnPage.fill(&[&(p + 1)]),
                            Some(p) => format!("{}, {}", T::OnPage.fill(&[&(p + 1)]), T::Invisible.get()),
                            None => T::Invisible.get().into(),
                        };
                        small(ui, place, *TEXT_DIM);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if flat_button(ui, T::Sign.get(), *ACCENT).clicked() {
                                crate::sign_dialog::request(crate::sign_dialog::Request::Sign { field: Some(f.name.clone()) });
                            }
                            if let Some(p) = f.page {
                                if flat_button(ui, T::GoTo.get(), *ACCENT).clicked() {
                                    go_to_field(vp, p, f.rect);
                                }
                            }
                        });
                    });
                }
            }
            ui.add_space(8.0);
        });
    });
    if open_dialog {
        st_ui.open = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn entry(ui: &mut egui::Ui, i: usize, s: &Signature, v: Option<&SignatureValidation>, state: &mut PanelState, sigs: &Signatures, vp: &mut Viewport, file_len: u64) {
    let (tone, words) = verdict(s.status(), v.map(|v| (v.indication, v.sub_indication)));
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
        status_icon(ui.painter(), rect, tone.icon());
        let who = s.signer_name().unwrap_or_else(|| st::T::UnknownSigner.get().into());
        ui.add(egui::Label::new(RichText::new(who).size(crate::theme::LABEL).color(TEXT).strong()).wrap());
    });
    if s.kind == Kind::DocTimeStamp {
        small(ui, T::TimeStamp.get(), *TEXT_DIM);
    }
    small(ui, words, tone.color());
    if let Some(t) = time_line(s) {
        small(ui, t, *TEXT_DIM);
    }
    if let Some(v) = v {
        let mut parts = Vec::new();
        if let Some(l) = level_line(v) {
            parts.push(l);
        }
        if s.kind == Kind::Signature {
            parts.push(ltv_line(v));
        }
        if !parts.is_empty() {
            small(ui, parts.join(" · "), *TEXT_DIM);
        }
    }
    if s.integrity != pdfrust_sign::Integrity::BadByteRange {
        let cov = st::coverage(&s.coverage);
        small(ui, cov, if s.coverage.changed() { *WARN } else { *TEXT_DIM });
    }
    if s.signer.is_some() {
        small(ui, trust_line(s, v), *TEXT_DIM);
    }
    if let Some(q) = qualification_line(s, v) {
        small(ui, q, *TEXT_DIM);
    }
    let open = state.expanded.contains(&i);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if flat_button(ui, if open { T::HideDetails.get() } else { T::Details.get() }, *ACCENT).clicked() {
            if open {
                state.expanded.retain(|&x| x != i);
            } else {
                state.expanded.push(i);
            }
        }
        if cfg!(windows) {
            let certs = match v {
                Some(v) if !v.chain_der.is_empty() => Some((v.chain_der.clone(), 0)),
                _ => s.signer_index.map(|idx| (s.certificates.clone(), idx)),
            };
            if let Some((certs, idx)) = certs {
                if flat_button(ui, T::ShowCert.get(), *ACCENT).on_hover_text(st::T::ShowCertTip.get()).clicked() {
                    crate::signatures::show_certificate(certs, idx);
                }
            }
        }
        if let Some((p, rect)) = field_page(sigs, &s.field) {
            if flat_button(ui, T::GoTo.get(), *ACCENT).clicked() {
                go_to_field(vp, p, rect);
            }
        }
    });
    if !open {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if let Some(v) = v {
            if flat_button(ui, T::Copy.get(), *ACCENT).clicked() {
                ui.ctx().copy_text(v.to_text());
            }
        }
        if let Some(end) = revision_end(s).filter(|&e| e < file_len) {
            if flat_button(ui, T::SignedVersion.get(), *ACCENT).on_hover_text(T::SignedVersionTip.get()).clicked() {
                crate::sign_dialog::request(crate::sign_dialog::Request::SaveRevision { field: s.field.clone(), end });
            }
        }
    });
    let Some(v) = v else { return };
    small(ui, T::Checks.get(), *TEXT);
    for c in &v.checks {
        let (word, color) = result_word(c.result);
        let line = format!("{}: {word}", check_label(c.id));
        ui.add(egui::Label::new(RichText::new(line).size(crate::theme::CAPTION).color(color)).wrap()).on_hover_text(&c.detail);
        if c.result != CheckResult::Passed && c.result != CheckResult::Skipped && !c.detail.is_empty() {
            ui.horizontal_top(|ui| {
                ui.add_space(12.0);
                small(ui, &c.detail, *TEXT_DIM);
            });
        }
    }
    for (title, list) in [(T::Revocation, &v.revocation), (T::TsRevocation, &v.timestamp_revocation)] {
        if list.is_empty() {
            if title == T::Revocation {
                small(ui, T::NoRevocation.get(), *TEXT_DIM);
            }
            continue;
        }
        small(ui, title.get(), *TEXT);
        for r in list {
            small(ui, revocation_line(r), if matches!(r.status, RevocationStatus::Revoked { .. }) { *DANGER } else { *TEXT_DIM });
        }
    }
    for d in &v.downloads {
        small(ui, T::Downloaded.fill(&[&crate::net::redact(d)]), *TEXT_DIM);
    }
}

/// One line about revocation for the details dialog.
pub fn revocation_summary(v: &SignatureValidation) -> String {
    if v.revocation.is_empty() {
        return T::NoRevocation.get().into();
    }
    v.revocation.iter().map(revocation_line).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_sign::{Coverage, Integrity, Validity};

    fn sig() -> Signature {
        Signature {
            kind: Kind::Signature,
            field: "Signature1".into(),
            filter: String::new(),
            sub_filter: "ETSI.CAdES.detached".into(),
            name: Some("Ana".into()),
            reason: None,
            location: None,
            contact: None,
            m: Some(1_795_255_200),
            byte_range: vec![(0, 100), (300, 50)],
            integrity: Integrity::Valid,
            coverage: Coverage::Whole,
            signer: None,
            certificates: vec![],
            signer_index: None,
            signing_time: None,
            timestamp: None,
            checked_at: Some((1_795_255_200, TimeSource::Now)),
            validity: Validity::Valid,
            trust: Trust::Trusted,
            algorithm: None,
        }
    }

    #[test]
    fn green_only_when_everything_passed() {
        assert_eq!(verdict(Status::Valid, Some((Indication::TotalPassed, None))).0, Tone::Good);
        let (t, w) = verdict(Status::Valid, Some((Indication::Indeterminate, Some(SubIndication::TryLater))));
        assert_eq!(t, Tone::Warn);
        assert!(w.contains("TRY_LATER"));
        assert_eq!(verdict(Status::Invalid, None).0, Tone::Bad);
        assert_eq!(verdict(Status::Untrusted, Some((Indication::TotalPassed, None))).0, Tone::Warn);
        assert_eq!(verdict(Status::Changed, None).0, Tone::Warn);
    }

    #[test]
    fn times_say_whether_they_are_proven() {
        let mut s = sig();
        assert!(time_line(&s).unwrap().contains("not verified"), "the signer's clock is a claim");
        s.checked_at = Some((1_795_255_200, TimeSource::Timestamp));
        assert!(time_line(&s).unwrap().contains("proven by a trusted time-stamp"));
        s.checked_at = None;
        s.m = None;
        assert!(time_line(&s).is_none());
    }

    #[test]
    fn revisions_end_after_the_byte_range() {
        assert_eq!(revision_end(&sig()), Some(350));
        let mut s = sig();
        s.byte_range = vec![(1, u64::MAX), (1, 1)];
        assert_eq!(revision_end(&s), None);
    }

    #[test]
    fn checks_and_ltv_reasons_are_worded() {
        assert_eq!(check_label("revocation"), "Revocation");
        assert_eq!(check_label("something-new"), "something-new");
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(ltv_reason("no revocation information for Ana in the document"), "u dokumentu nema podataka o opozivu za Ana");
        assert_eq!(ltv_reason("no trusted time-stamp (x)"), "nema pouzdanog vremenskog žiga");
        assert_eq!(ltv_reason("other"), "other");
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let r = CertRevocation {
            subject: "Ana".into(),
            serial: "01".into(),
            at: 0,
            status: RevocationStatus::Good,
            source: Some(RevocationSource::Dss),
            kind: Some(EvidenceKind::Ocsp),
            issued: Some(1_795_255_200),
            next_update: None,
            revoked_later: None,
            no_check: false,
            note: None,
            offset: None,
        };
        let line = revocation_line(&r);
        assert!(line.starts_with("Ana: not revoked (OCSP in the document, issued 2026-11-2"), "{line}");
    }
}
