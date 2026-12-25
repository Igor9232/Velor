//! Digital signatures of the shown document: checked by `pdfrust_sign` on a
//! background thread after the document opens (a document without
//! signature fields costs a few dictionary lookups there and nothing on
//! the UI thread), then shown as a slim bar under the toolbar, a details
//! dialog (also from the menu), a side panel tab (`sig_panel.rs`), and a
//! line in the document properties.
//!
//! The check is `pdfrust_sign::validate` under the policy of the trust
//! settings (`trust_settings.rs`: offline and soft-fail unless the user
//! chose otherwise); a change of those settings checks the document again.
//!
//! All user-visible text of the feature is in the `text` module below.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{Align, Color32, CornerRadius, Frame, Id, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use pdfrust_sign::signer::FieldLocation;
use pdfrust_sign::{Change, Coverage, Integrity, Kind, Report, Scheme, Signature, Status, TimeSource, Trust, TrustProblem, Validation, Validity};

use crate::l10n::Text;
use crate::theme::{ACCENT, CHROME_BG, CHROME_EDGE, DANGER, GOOD, HOVER, PRESSED, RADIUS, TEXT, TEXT_DIM, WARN};
use text::T;

const BAR_H: f32 = 30.0;

/// What the check found: the detailed validation (its `report` is what the
/// bar and the dialog show) and where the signature fields are.
#[derive(Debug)]
pub struct Checked {
    pub validation: Validation,
    pub fields: Vec<FieldLocation>,
}

/// The check of the shown document's signatures.
pub struct Signatures {
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Bumped for every document; a check of an older one is dropped.
    generation: Arc<AtomicU64>,
    /// A check is running.
    running: Arc<AtomicBool>,
    /// A finished check's report waits in `slot`.
    pending: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<(u64, Arc<Checked>)>>>,
    report: Option<Arc<Checked>>,
    /// The generation `report` was checked for: a stable id of the report
    /// (an address could be reused by the next one).
    report_id: Option<u64>,
    /// The document checked (to check it again when the trust settings change).
    doc: Option<Arc<pdfrust_scene::Document>>,
    /// `trust_settings::generation` of the last check started.
    settings: u64,
}

impl Signatures {
    pub fn new() -> Self {
        Self {
            wake: None,
            generation: Arc::new(AtomicU64::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(AtomicBool::new(false)),
            slot: Arc::new(Mutex::new(None)),
            report: None,
            report_id: None,
            doc: None,
            settings: 0,
        }
    }

    /// How a finished check wakes the event loop.
    pub fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
    }

    /// Another document is coming: forget this one's signatures.
    pub fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.running.store(false, Ordering::Release);
        self.pending.store(false, Ordering::Release);
        self.report = None;
        self.report_id = None;
        self.doc = None;
    }

    /// Check the signatures of the document just shown, in the background.
    pub fn start(&mut self, doc: Arc<pdfrust_scene::Document>) {
        self.clear();
        self.run(doc);
    }

    /// The trust settings changed: check the same document again (what is
    /// shown stays until the new result arrives).
    fn recheck(&mut self) {
        let Some(doc) = self.doc.clone() else { return };
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.pending.store(false, Ordering::Release);
        self.run(doc);
    }

    fn run(&mut self, doc: Arc<pdfrust_scene::Document>) {
        self.doc = Some(doc.clone());
        self.settings = crate::trust_settings::generation();
        let gen = self.generation.load(Ordering::Acquire);
        let (generation, running, pending, slot, wake) =
            (self.generation.clone(), self.running.clone(), self.pending.clone(), self.slot.clone(), self.wake.clone());
        running.store(true, Ordering::Release);
        let spawned = std::thread::Builder::new().name("pdfrust-signatures".into()).spawn(move || {
            let t0 = Instant::now();
            let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let pdf = doc.raw_pdf();
                if !pdfrust_sign::has_signature_fields(pdf) {
                    return None;
                }
                let validation = pdfrust_sign::validate(pdf, &crate::trust_settings::policy())?;
                let fields = pdfrust_sign::signer::signature_field_locations(pdf.data().as_ref());
                Some(Checked { validation, fields })
            }))
            .unwrap_or_else(|_| {
                log::warn!("signatures: the check panicked");
                None
            });
            drop(doc);
            if generation.load(Ordering::Acquire) != gen {
                return;
            }
            match report {
                Some(r) => {
                    log::info!(
                        "signatures: {} ({:?}) checked in {:.1} ms",
                        r.validation.report.signatures.len(),
                        r.validation.report.status(),
                        t0.elapsed().as_secs_f64() * 1000.0
                    );
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((gen, Arc::new(r)));
                    pending.store(true, Ordering::Release);
                    running.store(false, Ordering::Release);
                    if let Some(w) = wake {
                        w();
                    }
                }
                None => running.store(false, Ordering::Release),
            }
        });
        if spawned.is_err() {
            self.running.store(false, Ordering::Release);
        }
    }

    /// Take a finished check's result; true if what is shown changed.
    pub fn poll(&mut self) -> bool {
        if self.doc.is_some() && self.settings != crate::trust_settings::generation() {
            self.recheck();
        }
        if !self.pending.swap(false, Ordering::AcqRel) {
            return false;
        }
        let gen = self.generation.load(Ordering::Acquire);
        match self.slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some((g, r)) if g == gen => {
                self.report = Some(r);
                self.report_id = Some(g);
                true
            }
            _ => false,
        }
    }

    /// A check is running or its result has not been taken yet.
    pub fn busy(&self) -> bool {
        self.running.load(Ordering::Acquire) || self.pending.load(Ordering::Acquire)
    }

    /// The report, once checked, if the document has signature fields.
    pub fn report(&self) -> Option<&Report> {
        self.report.as_deref().map(|c| &c.validation.report)
    }

    /// The detailed validation and the fields' places, once checked.
    pub fn checked(&self) -> Option<&Checked> {
        self.report.as_deref()
    }

    /// A stable id of the current report (unique per check).
    pub fn report_id(&self) -> Option<u64> {
        self.report.as_ref().and(self.report_id)
    }

    /// The document has at least one signature.
    pub fn any(&self) -> bool {
        self.report().is_some_and(|r| !r.signatures.is_empty())
    }
}

/// What the interface keeps about the signatures (in `ui::Ui`).
#[derive(Debug, Default)]
pub struct SigUi {
    /// The details dialog is open.
    pub open: bool,
    /// The bar was closed for the report with this id.
    dismissed: Option<u64>,
    /// The id of the report the dialog showed last.
    shown: Option<u64>,
    /// The side panel tab (`sig_panel.rs`).
    pub panel: crate::sig_panel::PanelState,
}

// ---------------------------------------------------------------------- text

/// Every string of the feature.
pub mod text {
    use super::*;
    use crate::l10n::{plurals, texts, Plural, Text};

    texts! { pub enum T {
        Menu = "Signatures…", "Potpisi…";
        Details = "Details", "Pojedinosti";
        Hide = "Hide", "Sakrij";
        Title = "Signatures", "Potpisi";
        Close = "Close", "Zatvori";
        ShowCert = "Show certificate", "Prikaži certifikat";
        ShowCertTip = "Open the certificate in the Windows certificate viewer", "Otvori certifikat u pregledniku certifikata sustava Windows";
        CertWindow = "Signer's certificate", "Certifikat potpisnika";
        None = "This document has no digital signatures.", "Ovaj dokument nema digitalnih potpisa.";
        Properties = "Signatures", "Potpisi";
        UnknownSigner = "an unknown signer", "nepoznat potpisnik";
        TimeStampedBy = "Time-stamped by {0}.", "Vremenski žig: {0}.";
        AndMore = "{0} and {1} more", "{0} i još {1}";
        Valid = "The signature is valid.", "Potpis je valjan.";
        Changed = "The document was changed after signing.", "Dokument je izmijenjen nakon potpisivanja.";
        Invalid = "The signature is invalid.", "Potpis nije valjan.";
        Untrusted = "The signer's certificate is not trusted.", "Certifikat potpisnika nije pouzdan.";
        NotValidAtSigning = "The signer's certificate is expired or was not valid at the signing time.", "Certifikat potpisnika je istekao ili nije bio valjan u trenutku potpisivanja.";
        WeakAlgorithm = "The signature uses a weak algorithm (SHA-1).", "Potpis koristi slab algoritam (SHA-1).";
        TrustUnknown = "The signer's certificate could not be checked.", "Certifikat potpisnika nije bilo moguće provjeriti.";
        ShortValid = "valid", "valjan";
        ShortChanged = "changed after signing", "izmijenjen nakon potpisivanja";
        ShortInvalid = "invalid", "nije valjan";
        ShortUntrusted = "certificate not trusted", "certifikat nije pouzdan";
        ShortNotValidAtSigning = "certificate expired or not valid at signing", "certifikat istekao ili nije bio valjan pri potpisivanju";
        ShortWeakAlgorithm = "weak algorithm", "slab algoritam";
        ShortTrustUnknown = "certificate not checked", "certifikat nije provjeren";
        HeadingSignature = "Signature {0} of {1}", "Potpis {0} od {1}";
        HeadingTimeStamp = "Document time-stamp {0} of {1}", "Vremenski žig dokumenta {0} od {1}";
        LSigner = "Signer", "Potpisnik";
        LTsa = "Time-stamping authority", "Izdavatelj vremenskog žiga";
        LOrgId = "Organisation ID", "Identifikator organizacije";
        LIssuer = "Issued by", "Izdavatelj";
        LCertValid = "Certificate valid", "Valjanost certifikata";
        LSigned = "Signed", "Potpisano";
        LTimestamp = "Time-stamp", "Vremenski žig";
        LReason = "Reason", "Razlog";
        LLocation = "Location", "Mjesto";
        LContact = "Contact", "Kontakt";
        LIntegrity = "Integrity", "Cjelovitost";
        LCoverage = "Coverage", "Obuhvat";
        LAtSigning = "Certificate at signing", "Certifikat pri potpisivanju";
        LCheckedNow = "Certificate now", "Certifikat sada";
        LTrust = "Trust", "Pouzdanost";
        LRevocation = "Revocation", "Opoziv";
        LQualified = "Qualified", "Kvalificirani";
        LAlgorithm = "Algorithm", "Algoritam";
        LFormat = "Format", "Format";
        LField = "Field", "Polje";
        LLtv = "Long-term validation", "Dugoročna provjera";
        LEuList = "EU Trusted List", "Pouzdani popis EU-a";
        NotChecked = "Not checked", "Nije provjereno";
        Unknown = "Unknown", "Nepoznato";
        Qualified = "Qualified certificate (eIDAS)", "Kvalificirani certifikat (eIDAS)";
        QcESign = "Qualified certificate for electronic signatures (eIDAS)", "Kvalificirani certifikat za elektronički potpis (eIDAS)";
        QcESeal = "Qualified certificate for electronic seals (eIDAS)", "Kvalificirani certifikat za elektronički pečat (eIDAS)";
        QcWeb = "Qualified certificate for website authentication (eIDAS)", "Kvalificirani certifikat za autentikaciju mrežnih stranica (eIDAS)";
        QcQscd = "{0}, key on a qualified creation device", "{0}, ključ na kvalificiranom sredstvu za izradu";
        QcClaim = "{0}, as the certificate states (not checked against the EU trusted lists)", "{0}, prema navodu certifikata (nije provjereno u pouzdanim popisima EU-a)";
        QualifiedUntrusted = "Not established: the certificate is not trusted", "Nije utvrđeno: certifikat nije pouzdan";
        NotQualified = "No", "Ne";
        ValidRange = "{0} to {1}", "od {0} do {1}";
        FromTimestamp = "{0} (from a time-stamp)", "{0} (prema vremenskom žigu)";
        FromClock = "{0} (the signer's computer clock)", "{0} (prema satu računala potpisnika)";
        FromNow = "{0} (no signing time; checked for now)", "{0} (bez vremena potpisivanja; provjereno za sadašnji trenutak)";
        Claimed = "{0} (claimed by the signer's computer clock, not verified)", "{0} (prema satu računala potpisnika, nije provjereno)";
        TimestampOk = "{0}, by {1} (verified)", "{0}, izdavatelj {1} (provjereno)";
        TimestampUntrusted = "{0}, by {1} (verifies, but the authority is not trusted: its time is not relied on)", "{0}, izdavatelj {1} (ispravan, ali izdavatelj nije pouzdan: njegovo vrijeme se ne uzima u obzir)";
        TimestampBad = "{0}, by {1} (does not verify)", "{0}, izdavatelj {1} (provjera nije uspjela)";
        IntValid = "The signed content is unchanged and the signature verifies.", "Potpisani sadržaj nije mijenjan i potpis je ispravan.";
        IntDigest = "The signed content was changed.", "Potpisani sadržaj je izmijenjen.";
        IntBadSignature = "The signature value does not verify with the signer's certificate.", "Vrijednost potpisa ne odgovara certifikatu potpisnika.";
        IntBadByteRange = "The signature does not cover the document correctly.", "Potpis ne obuhvaća dokument ispravno.";
        IntCertMismatch = "The certificate named in the signature is not the signer's.", "Certifikat naveden u potpisu nije certifikat potpisnika.";
        IntSignerNotFound = "The signer's certificate is missing from the signature.", "U potpisu nedostaje certifikat potpisnika.";
        IntUnsupported = "Not supported: {0}", "Nije podržano: {0}";
        IntMalformed = "The signature cannot be read ({0}).", "Potpis nije moguće pročitati ({0}).";
        CovWhole = "The signature covers the whole document.", "Potpis obuhvaća cijeli dokument.";
        CovNothing = "They do not change the document.", "Dodani podaci ne mijenjaju dokument.";
        CovLaterSignatures = "They add further signatures; the signed content is unchanged.", "Dodani podaci sadrže nove potpise; potpisani sadržaj nije mijenjan.";
        CovSignatures = "They add signatures or validation data; the signed content is unchanged.", "Dodani podaci sadrže potpise ili podatke za provjeru; potpisani sadržaj nije mijenjan.";
        CovAnnotations = "They change comments or form fields; the page content is unchanged.", "Dodani podaci mijenjaju komentare ili polja obrasca; sadržaj stranica nije mijenjan.";
        CovContent = "They change the content of the document.", "Dodani podaci mijenjaju sadržaj dokumenta.";
        CovUnknown = "They cannot be read as document updates.", "Dodane podatke nije moguće pročitati kao ažuriranja dokumenta.";
        ValValid = "Valid at {0}", "Valjan u trenutku {0}";
        ValExpired = "Expired at {0}", "Istekao u trenutku {0}";
        ValNotYet = "Not yet valid at {0}", "Još nije bio valjan u trenutku {0}";
        TrustTrusted = "The certificate chain reaches a trusted root.", "Lanac certifikata završava pouzdanim korijenskim certifikatom.";
        TrustUntrustedRoot = "The chain ends in a root certificate that is not trusted.", "Lanac završava korijenskim certifikatom koji nije pouzdan.";
        TrustIncomplete = "An issuer certificate is missing; the chain does not reach a trusted root.", "Nedostaje certifikat izdavatelja; lanac ne doseže pouzdani korijenski certifikat.";
        TrustNotTimeValid = "A certificate of the chain was not valid at the signing time.", "Jedan certifikat u lancu nije bio valjan u trenutku potpisivanja.";
        TrustBadChain = "A certificate of the chain is not properly signed by its issuer.", "Jedan certifikat u lancu njegov izdavatelj nije ispravno potpisao.";
        TrustRevoked = "A certificate of the chain is revoked.", "Jedan certifikat u lancu je opozvan.";
        TrustNotForSigning = "The certificate is not meant for signatures.", "Certifikat nije namijenjen potpisivanju.";
        TrustConstraints = "A certificate of the chain breaks its constraints (an issuer that is not a CA, a path length, or an extension that is not checked).", "Jedan certifikat u lancu krši svoja ograničenja (izdavatelj koji nije CA, duljina lanca ili proširenje koje se ne provjerava).";
        TrustOther = "Not trusted (error {0}).", "Nije pouzdan (pogreška {0}).";
        TrustCheckFailed = "Could not be checked ({0}).", "Nije bilo moguće provjeriti ({0}).";
    } }

    plurals! { pub enum N {
        // `{0}`: number of signers, `{1}`: their names.
        SignedBy = ["Signed by {1}.", "Signed by {1}."], ["Potpisnik: {1}.", "Potpisnici: {1}.", "Potpisnici: {1}."];
        EmptyFields = ["{0} signature field is not signed.", "{0} signature fields are not signed."],
            ["{0} polje za potpis nije potpisano.", "{0} polja za potpis nisu potpisana.", "{0} polja za potpis nije potpisano."];
        Bytes = ["{0} bytes", "{0} bytes"], ["{0} bajt", "{0} bajta", "{0} bajtova"];
        // `{0}`: later updates, `{1}`: their size ("10 bytes").
        Updates = ["{1} in {0} later update follow the signature.", "{1} in {0} later updates follow the signature."],
            ["Nakon potpisa slijedi {1} u {0} kasnijem ažuriranju.", "Nakon potpisa slijedi {1} u {0} kasnija ažuriranja.", "Nakon potpisa slijedi {1} u {0} kasnijih ažuriranja."];
        // `{0}`: key length, `{1}`: digest.
        RsaPkcs1 = ["RSA {0} bits, PKCS #1 v1.5, {1}", "RSA {0} bits, PKCS #1 v1.5, {1}"],
            ["RSA {0} bit, PKCS #1 v1.5, {1}", "RSA {0} bita, PKCS #1 v1.5, {1}", "RSA {0} bitova, PKCS #1 v1.5, {1}"];
        RsaPss = ["RSA {0} bits, PSS, {1}", "RSA {0} bits, PSS, {1}"], ["RSA {0} bit, PSS, {1}", "RSA {0} bita, PSS, {1}", "RSA {0} bitova, PSS, {1}"];
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
        crate::l10n::tests::check_plurals::<N>();
        // The other signature modules' tables.
        crate::sig_panel::check_texts();
        crate::trust_settings::check_texts();
        crate::sign_dialog::check_texts();
    }

    pub fn empty_fields(n: usize) -> String {
        N::EmptyFields.count(n as u64, &[])
    }

    pub fn signed_by(names: &str, count: usize) -> String {
        N::SignedBy.count(count as u64, &[&names])
    }

    pub fn time_stamped_by(names: &str) -> String {
        T::TimeStampedBy.fill(&[&names])
    }

    pub fn and_more(names: &str, more: usize) -> String {
        T::AndMore.fill(&[&names, &more])
    }

    pub fn status(s: Status) -> &'static str {
        match s {
            Status::Valid => T::Valid,
            Status::Changed => T::Changed,
            Status::Invalid => T::Invalid,
            Status::Untrusted => T::Untrusted,
            Status::NotValidAtSigning => T::NotValidAtSigning,
            Status::WeakAlgorithm => T::WeakAlgorithm,
            Status::TrustUnknown => T::TrustUnknown,
        }
        .get()
    }

    /// Short form for the document properties.
    pub fn status_short(s: Status) -> &'static str {
        match s {
            Status::Valid => T::ShortValid,
            Status::Changed => T::ShortChanged,
            Status::Invalid => T::ShortInvalid,
            Status::Untrusted => T::ShortUntrusted,
            Status::NotValidAtSigning => T::ShortNotValidAtSigning,
            Status::WeakAlgorithm => T::ShortWeakAlgorithm,
            Status::TrustUnknown => T::ShortTrustUnknown,
        }
        .get()
    }

    pub fn properties_value(count: usize, status: &str) -> String {
        format!("{count} ({status})")
    }

    pub fn heading(i: usize, n: usize, kind: Kind) -> String {
        match kind {
            Kind::Signature => T::HeadingSignature.fill(&[&i, &n]),
            Kind::DocTimeStamp => T::HeadingTimeStamp.fill(&[&i, &n]),
        }
    }

    pub fn valid_range(from: &str, to: &str) -> String {
        T::ValidRange.fill(&[&from, &to])
    }

    pub fn time_source(t: &str, s: TimeSource) -> String {
        match s {
            TimeSource::Timestamp => T::FromTimestamp,
            TimeSource::SigningTime | TimeSource::Dictionary => T::FromClock,
            TimeSource::Now => T::FromNow,
        }
        .fill(&[&t])
    }

    pub fn claimed_time(t: &str) -> String {
        T::Claimed.fill(&[&t])
    }

    /// A signature time-stamp: `ok` it verifies, `trusted` its authority is trusted.
    pub fn timestamp(t: &str, tsa: &str, ok: bool, trusted: bool) -> String {
        match (ok, trusted) {
            (false, _) => T::TimestampBad,
            (true, true) => T::TimestampOk,
            (true, false) => T::TimestampUntrusted,
        }
        .fill(&[&t, &tsa])
    }

    /// What a certificate says about being qualified; only stated when its
    /// chain is trusted (anyone can write the statements into their own).
    pub fn qualified(c: &pdfrust_sign::CertInfo, trusted: bool) -> String {
        use pdfrust_sign::QcType;
        if !c.qualified {
            return T::NotQualified.get().into();
        }
        if !trusted {
            return T::QualifiedUntrusted.get().into();
        }
        let ty = c.qc_types.first();
        let base = match ty {
            Some(QcType::ESign) => T::QcESign,
            Some(QcType::ESeal) => T::QcESeal,
            Some(QcType::Web) => T::QcWeb,
            None => T::Qualified,
        }
        .get();
        let what = if c.qscd && ty != Some(&QcType::Web) { T::QcQscd.fill(&[&base]) } else { base.to_owned() };
        T::QcClaim.fill(&[&what])
    }

    pub fn integrity(i: &Integrity) -> String {
        match i {
            Integrity::Valid => T::IntValid.get().into(),
            Integrity::DigestMismatch => T::IntDigest.get().into(),
            Integrity::BadSignature => T::IntBadSignature.get().into(),
            Integrity::BadByteRange => T::IntBadByteRange.get().into(),
            Integrity::CertificateMismatch => T::IntCertMismatch.get().into(),
            Integrity::SignerNotFound => T::IntSignerNotFound.get().into(),
            Integrity::Unsupported(what) => T::IntUnsupported.fill(&[what]),
            Integrity::Malformed(what) => T::IntMalformed.fill(&[what]),
        }
    }

    pub fn coverage(c: &Coverage) -> String {
        match c {
            Coverage::Whole => T::CovWhole.get().into(),
            Coverage::Appended { bytes, updates, later_signatures, change } => {
                let size = N::Bytes.count(*bytes as u64, &[]);
                let first = N::Updates.count(*updates as u64, &[&size]);
                let what = match change {
                    Change::Nothing => T::CovNothing,
                    Change::Signatures if *later_signatures > 0 => T::CovLaterSignatures,
                    Change::Signatures => T::CovSignatures,
                    Change::Annotations => T::CovAnnotations,
                    Change::Content => T::CovContent,
                    Change::Unknown => T::CovUnknown,
                };
                format!("{first} {}", what.get())
            }
        }
    }

    pub fn validity(v: Validity, at: &str) -> String {
        match v {
            Validity::Valid => T::ValValid.fill(&[&at]),
            Validity::Expired => T::ValExpired.fill(&[&at]),
            Validity::NotYetValid => T::ValNotYet.fill(&[&at]),
            Validity::Unknown => T::Unknown.get().into(),
        }
    }

    pub fn trust(t: &Trust) -> String {
        match t {
            Trust::Trusted => T::TrustTrusted.get().into(),
            Trust::Untrusted(p) => match p {
                TrustProblem::UntrustedRoot => T::TrustUntrustedRoot.get().into(),
                TrustProblem::Incomplete => T::TrustIncomplete.get().into(),
                TrustProblem::NotTimeValid => T::TrustNotTimeValid.get().into(),
                TrustProblem::BadChainSignature => T::TrustBadChain.get().into(),
                TrustProblem::Revoked => T::TrustRevoked.get().into(),
                TrustProblem::NotForSigning => T::TrustNotForSigning.get().into(),
                TrustProblem::ChainConstraints => T::TrustConstraints.get().into(),
                TrustProblem::Other(code) => T::TrustOther.fill(&[&format!("0x{code:08X}")]),
            },
            Trust::Unknown(why) => T::TrustCheckFailed.fill(&[why]),
        }
    }

    pub fn algorithm(a: &pdfrust_sign::Algorithm) -> String {
        let d = a.digest.name();
        match a.scheme {
            Scheme::RsaPkcs1 => N::RsaPkcs1.count(a.key_bits as u64, &[&d]),
            Scheme::RsaPss => N::RsaPss.count(a.key_bits as u64, &[&d]),
            Scheme::EcdsaP256 => format!("ECDSA P-256, {d}"),
            Scheme::EcdsaP384 => format!("ECDSA P-384, {d}"),
        }
    }
}

/// Names of the signers for the bar: at most three, then "and N more".
fn names(report: &Report) -> (String, bool, usize) {
    let signers: Vec<&Signature> = report.signers().collect();
    let (list, stamped) = if signers.is_empty() { (report.signatures.iter().collect::<Vec<_>>(), true) } else { (signers, false) };
    let mut v: Vec<String> = Vec::new();
    for s in list {
        let n = s.signer_name().unwrap_or_else(|| T::UnknownSigner.get().into());
        if !v.contains(&n) {
            v.push(n);
        }
    }
    let shown = v.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let joined = if v.len() > 3 { text::and_more(&shown, v.len() - 3) } else { shown };
    (joined, stamped, v.len())
}

/// The bar's sentence for a report.
pub fn bar_message(report: &Report) -> String {
    let (n, stamped, count) = names(report);
    let who = if stamped { text::time_stamped_by(&n) } else { text::signed_by(&n, count) };
    format!("{who} {}", text::status(report.status()))
}

pub(crate) fn status_color(s: Status) -> Color32 {
    match s {
        Status::Valid => *GOOD,
        Status::Invalid => *DANGER,
        _ => *WARN,
    }
}

/// `CHROME_BG` tinted a little towards `c`.
fn tint(c: Color32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * 0.09).round() as u8;
    Color32::from_rgb(mix(CHROME_BG.r(), c.r()), mix(CHROME_BG.g(), c.g()), mix(CHROME_BG.b(), c.b()))
}

/// A check mark in a circle (valid) or an exclamation mark in a triangle.
pub(crate) fn status_icon(p: &egui::Painter, rect: Rect, status: Status) {
    let c = status_color(status);
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - Vec2::splat(8.0 * s);
    let at = |x: f32, y: f32| Pos2::new(o.x + x * s, o.y + y * s);
    let stroke = Stroke::new(1.5 * s.max(0.75), c);
    if status == Status::Valid {
        p.circle_stroke(at(8.0, 8.0), 6.6 * s, stroke);
        p.line(vec![at(4.9, 8.3), at(7.1, 10.5), at(11.2, 5.9)], stroke);
    } else {
        p.line(vec![at(8.0, 1.8), at(14.6, 13.8), at(1.4, 13.8), at(8.0, 1.8)], stroke);
        p.line(vec![at(8.0, 6.0), at(8.0, 9.6)], stroke);
        p.circle_filled(at(8.0, 11.7), 0.95 * s, c);
    }
}

/// A flat text button as in the toolbar.
pub(crate) fn flat_button(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.to_owned(), egui::FontId::proportional(crate::theme::LABEL), color);
    let size = Vec2::new(galley.size().x + 18.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.is_pointer_button_down_on() {
            *PRESSED
        } else if resp.hovered() {
            *HOVER
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), bg);
        }
        ui.painter().galley(rect.center() - galley.size() * 0.5, galley, color);
    }
    resp
}

/// The bar under the toolbar, while the shown document has signatures.
pub fn bar(ui: &mut egui::Ui, sigs: &Signatures, st: &mut SigUi) {
    let Some(report) = sigs.report().filter(|r| !r.signatures.is_empty()) else { return };
    let key = sigs.report_id();
    if key.is_some() && st.dismissed == key {
        return;
    }
    let status = report.status();
    let message = bar_message(report);
    let r = egui::Panel::top("signatures-bar")
        .exact_size(BAR_H)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(tint(status_color(status))).inner_margin(Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if flat_button(ui, T::Hide.get(), *TEXT_DIM).clicked() {
                    st.dismissed = key;
                }
                if flat_button(ui, T::Details.get(), *ACCENT).clicked() {
                    st.open = true;
                }
                let left = rect.left();
                let room = Rect::from_min_max(Pos2::new(left, rect.top()), Pos2::new(ui.min_rect().left() - 8.0, rect.bottom()));
                let p = ui.painter().with_clip_rect(room);
                status_icon(&p, Rect::from_center_size(Pos2::new(left + 8.0, rect.center().y), Vec2::splat(16.0)), status);
                // One line, cut short with an ellipsis in a narrow window;
                // the whole message as a tooltip and for screen readers.
                let mut job = egui::text::LayoutJob::single_section(message.clone(), egui::TextFormat::simple(egui::FontId::proportional(crate::theme::BODY), *TEXT));
                job.wrap = egui::text::TextWrapping::truncate_at_width((room.right() - left - 24.0).max(1.0));
                let galley = p.layout_job(job);
                let cut = galley.elided;
                let text_rect = Rect::from_min_size(Pos2::new(left + 24.0, rect.center().y - galley.size().y * 0.5), galley.size());
                p.galley(text_rect.min, galley, *TEXT);
                let resp = ui.interact(room, Id::unique("signatures-bar-message"), Sense::hover());
                crate::a11y::label(&resp, egui::accesskit::Role::Label, &message);
                if cut {
                    resp.on_hover_text(message.as_str());
                }
            });
        });
    let b = r.response.rect;
    ui.painter().line_segment([b.left_bottom(), b.right_bottom()], Stroke::new(1.0, CHROME_EDGE));
}

/// "2 (valid)" for the document properties; `None` without signatures.
pub fn properties_value(sigs: &Signatures) -> Option<String> {
    let r = sigs.report().filter(|r| !r.signatures.is_empty())?;
    Some(text::properties_value(r.signatures.len(), text::status_short(r.status())))
}

pub fn properties_label() -> &'static str {
    T::Properties.get()
}

pub fn menu_label() -> &'static str {
    T::Menu.get()
}

/// A moment in the computer's time zone: "2026-11-21 15:30:05 (UTC+01:00)",
/// in Croatian "21.11.2026. 15:30:05 (UTC+01:00)".
pub(crate) fn time(t: i64) -> String {
    match crate::l10n::lang() {
        crate::l10n::Lang::En => pdfrust_sign::time::format_local(t),
        crate::l10n::Lang::Hr => {
            let offset = pdfrust_sign::time::local_offset(t);
            time_hr(t, offset)
        }
    }
}

fn time_hr(t: i64, offset: i64) -> String {
    let (y, mo, d, h, mi, s) = pdfrust_sign::time::to_civil(t + offset);
    let sign = if offset < 0 { '-' } else { '+' };
    let o = offset.abs();
    let day = crate::l10n::date_in(crate::l10n::Lang::Hr, y as i32, mo, d);
    format!("{day} {h:02}:{mi:02}:{s:02} (UTC{sign}{:02}:{:02})", o / 3600, o % 3600 / 60)
}

/// A calendar date in the computer's time zone ("2026-11-21" / "21.11.2026.").
pub(crate) fn date(t: i64) -> String {
    let (y, mo, d, _, _, _) = pdfrust_sign::time::to_civil(t + pdfrust_sign::time::local_offset(t));
    crate::l10n::date_in(crate::l10n::lang(), y as i32, mo, d)
}

pub(crate) fn name_line(n: &pdfrust_sign::NameInfo) -> String {
    match (&n.organization, n.display()) {
        (Some(o), d) if *o != d => format!("{d}, {o}"),
        (_, d) => d,
    }
}

/// The details dialog.
pub fn dialog(ctx: &egui::Context, sigs: &Signatures, st: &mut SigUi) {
    if !st.open {
        return;
    }
    // Opened before the check is done (`--dialog signatures`): wait for it
    // (a document without signatures sends no wake-up, so look again soon).
    if sigs.report().is_none() && sigs.busy() {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        return;
    }
    // New content changes the dialog's size: lay it out again at once, so
    // it is centred for its new size.
    let content = sigs.report_id();
    if st.shown != content {
        st.shown = content;
        ctx.request_discard("signature dialog content");
    }
    let max_h = (ctx.content_rect().height() - 180.0).clamp(160.0, 640.0);
    let width = crate::toolkit::dialog_width(ctx, 600.0);
    let r = egui::Modal::new(Id::unique("pdfrust-signatures-dialog")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.add(egui::Label::new(RichText::new(T::Title.get()).font(crate::theme::semibold(crate::theme::TITLE)).color(*crate::theme::TEXT_STRONG)).selectable(false));
        crate::a11y::dialog_title(ui, T::Title.get());
        ui.add_space(6.0);
        match sigs.report() {
            Some(r) if !r.signatures.is_empty() => {
                crate::toolkit::scroll(ui, "pdfrust-signatures-dialog-list", max_h, |ui| {
                    let n = r.signatures.len();
                    for (i, s) in r.signatures.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(6.0);
                        }
                        let v = sigs.checked().and_then(|c| c.validation.signatures.get(i)).filter(|v| v.field == s.field);
                        signature_details(ui, i + 1, n, s, v);
                    }
                    if r.empty_fields > 0 {
                        ui.add_space(8.0);
                        ui.label(RichText::new(text::empty_fields(r.empty_fields)).color(TEXT_DIM));
                    }
                });
            }
            _ => {
                ui.label(RichText::new(T::None.get()).color(TEXT_DIM));
            }
        }
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
            ui.button(T::Close.get()).clicked()
        })
        .inner
    });
    if r.inner || r.should_close() {
        st.open = false;
    }
}

fn signature_details(ui: &mut egui::Ui, i: usize, n: usize, s: &Signature, v: Option<&pdfrust_sign::policy::SignatureValidation>) {
    let status = s.status();
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
        status_icon(ui.painter(), rect, status);
        let who = s.signer_name().unwrap_or_else(|| T::UnknownSigner.get().into());
        ui.add(egui::Label::new(RichText::new(who).size(crate::theme::SUBTITLE).color(TEXT).strong()).selectable(true));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let (Some(idx), true) = (s.signer_index, cfg!(windows)) {
                if flat_button(ui, T::ShowCert.get(), *ACCENT).on_hover_text(T::ShowCertTip.get()).clicked() {
                    show_certificate(s.certificates.clone(), idx);
                }
                ui.add_space(6.0);
            }
            ui.add(egui::Label::new(RichText::new(text::heading(i, n, s.kind)).color(TEXT_DIM).size(crate::theme::CAPTION)).selectable(false));
        });
    });
    ui.add(egui::Label::new(RichText::new(text::status(status)).color(status_color(status))).selectable(false));
    ui.add_space(4.0);

    let mut rows: Vec<(&str, String)> = Vec::new();
    let signer_label = if s.kind == Kind::DocTimeStamp { T::LTsa.get() } else { T::LSigner.get() };
    if let Some(c) = &s.signer {
        rows.push((signer_label, name_line(&c.subject)));
        if let Some(id) = c.subject.organization_id.as_ref().or(c.subject.serial_number.as_ref()) {
            rows.push((T::LOrgId.get(), id.clone()));
        }
        rows.push((T::LIssuer.get(), name_line(&c.issuer)));
        if let (Some(a), Some(b)) = (c.not_before, c.not_after) {
            rows.push((T::LCertValid.get(), text::valid_range(&time(a), &time(b))));
        }
    } else if let Some(name) = &s.name {
        rows.push((signer_label, name.clone()));
    }
    // The signing time: proven only by a trusted time-stamp; otherwise what
    // the signature claims, marked as such (the certificate was then
    // checked now).
    let proven = matches!(s.checked_at, Some((_, TimeSource::Timestamp)));
    if let (true, Some((t, src))) = (proven, s.checked_at) {
        rows.push((T::LSigned.get(), text::time_source(&time(t), src)));
    } else {
        let doc_ts = if s.kind == Kind::DocTimeStamp { s.timestamp.as_ref().and_then(|t| t.time) } else { None };
        if let Some(t) = s.signing_time.or(s.m).or(doc_ts) {
            rows.push((T::LSigned.get(), text::claimed_time(&time(t))));
        }
    }
    if s.kind == Kind::Signature {
        if let Some(ts) = &s.timestamp {
            let tsa = ts.tsa.as_ref().map(|c| c.subject.display()).unwrap_or_else(|| T::Unknown.get().into());
            let when = ts.time.map(time).unwrap_or_else(|| T::Unknown.get().into());
            rows.push((T::LTimestamp.get(), text::timestamp(&when, &tsa, ts.integrity.is_valid(), ts.trust == Trust::Trusted)));
        }
    }
    for (label, v) in [(T::LReason.get(), &s.reason), (T::LLocation.get(), &s.location), (T::LContact.get(), &s.contact)] {
        if let Some(v) = v {
            rows.push((label, v.clone()));
        }
    }
    rows.push((T::LIntegrity.get(), text::integrity(&s.integrity)));
    if s.integrity != Integrity::BadByteRange {
        rows.push((T::LCoverage.get(), text::coverage(&s.coverage)));
    }
    if s.signer.is_some() {
        let at = s.checked_at.map(|(t, _)| time(t)).unwrap_or_default();
        let label = if proven { T::LAtSigning } else { T::LCheckedNow };
        rows.push((label.get(), text::validity(s.validity, &at)));
        rows.push((T::LTrust.get(), text::trust(&s.trust)));
        let revocation = match v {
            Some(v) => crate::sig_panel::revocation_summary(v),
            None => T::NotChecked.get().into(),
        };
        rows.push((T::LRevocation.get(), revocation));
        if let Some(v) = v {
            if let Some(l) = crate::sig_panel::level_line(v) {
                rows.push((T::LFormat.get(), l));
            }
            if s.kind == Kind::Signature {
                rows.push((T::LLtv.get(), crate::sig_panel::ltv_line(v)));
            }
            if let Some(q) = crate::sig_panel::qualification_line(s, Some(v)).filter(|_| v.eu_trusted_list.is_some()) {
                rows.push((T::LEuList.get(), q));
            }
        }
        if let Some(c) = &s.signer {
            rows.push((T::LQualified.get(), text::qualified(c, s.trust == Trust::Trusted)));
        }
    }
    if let Some(a) = &s.algorithm {
        rows.push((T::LAlgorithm.get(), text::algorithm(a)));
    }
    if !s.sub_filter.is_empty() {
        rows.push((T::LFormat.get(), s.sub_filter.clone()));
    }
    if !s.field.is_empty() {
        rows.push((T::LField.get(), s.field.clone()));
    }
    // Label column of fixed width, values wrapped beside it (laid out in one
    // pass, unlike a grid, which needs a frame to learn its row heights).
    const LABEL_W: f32 = 168.0;
    for (k, v) in rows {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(Vec2::new(LABEL_W, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(LABEL_W);
                ui.add(egui::Label::new(RichText::new(k).color(TEXT_DIM)).selectable(false));
            });
            ui.add(egui::Label::new(RichText::new(v).color(TEXT)).wrap());
        });
    }
}

/// The system's certificate dialog for `certs[idx]`, on a thread of its own
/// (the dialog is modal and blocks the thread that shows it).
pub(crate) fn show_certificate(certs: Vec<Vec<u8>>, idx: usize) {
    let _ = std::thread::Builder::new().name("pdfrust-certificate".into()).spawn(move || {
        if let Some(der) = certs.get(idx) {
            if !pdfrust_sign::show_certificate(der, &certs, T::CertWindow.get()) {
                log::warn!("the certificate viewer is not available");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(status: Status, name: &str) -> Signature {
        Signature {
            kind: Kind::Signature,
            field: "Signature1".into(),
            filter: String::new(),
            sub_filter: "adbe.pkcs7.detached".into(),
            name: Some(name.into()),
            reason: None,
            location: None,
            contact: None,
            m: None,
            byte_range: vec![],
            integrity: if status == Status::Invalid { Integrity::BadSignature } else { Integrity::Valid },
            coverage: if status == Status::Changed {
                Coverage::Appended { bytes: 10, updates: 1, later_signatures: 0, change: Change::Content }
            } else {
                Coverage::Whole
            },
            signer: None,
            certificates: vec![],
            signer_index: None,
            signing_time: None,
            timestamp: None,
            checked_at: None,
            validity: Validity::Valid,
            trust: if status == Status::Untrusted { Trust::Untrusted(TrustProblem::UntrustedRoot) } else { Trust::Trusted },
            algorithm: None,
        }
    }

    #[test]
    fn the_bar_says_who_and_how() {
        let r = |sigs: Vec<Signature>| Report { signatures: sigs, empty_fields: 0, file_len: 0 };
        assert_eq!(bar_message(&r(vec![sig(Status::Valid, "Ivana Horvat")])), "Signed by Ivana Horvat. The signature is valid.");
        assert_eq!(
            bar_message(&r(vec![sig(Status::Valid, "A"), sig(Status::Changed, "B")])),
            "Signed by A, B. The document was changed after signing."
        );
        assert_eq!(
            bar_message(&r(vec![sig(Status::Untrusted, "A"), sig(Status::Invalid, "A")])),
            "Signed by A. The signature is invalid."
        );
        assert_eq!(bar_message(&r(vec![sig(Status::Untrusted, "A")])), "Signed by A. The signer's certificate is not trusted.");
        let many = (0..5).map(|i| sig(Status::Valid, &format!("S{i}"))).collect();
        assert_eq!(bar_message(&r(many)), "Signed by S0, S1, S2 and 2 more. The signature is valid.");
        let mut ts = sig(Status::Valid, "TSA");
        ts.kind = Kind::DocTimeStamp;
        assert_eq!(bar_message(&r(vec![ts])), "Time-stamped by TSA. The signature is valid.");
    }

    #[test]
    fn croatian_texts_count_and_date_correctly() {
        let r = |sigs: Vec<Signature>| Report { signatures: sigs, empty_fields: 0, file_len: 0 };
        crate::l10n::set_lang(crate::l10n::Lang::Hr);
        assert_eq!(bar_message(&r(vec![sig(Status::Valid, "Ivana Horvat")])), "Potpisnik: Ivana Horvat. Potpis je valjan.");
        assert_eq!(bar_message(&r(vec![sig(Status::Valid, "A"), sig(Status::Valid, "B")])), "Potpisnici: A, B. Potpis je valjan.");
        assert_eq!(text::empty_fields(1), "1 polje za potpis nije potpisano.");
        assert_eq!(text::empty_fields(3), "3 polja za potpis nisu potpisana.");
        assert_eq!(text::empty_fields(5), "5 polja za potpis nije potpisano.");
        let c = Coverage::Appended { bytes: 10, updates: 2, later_signatures: 0, change: Change::Content };
        assert_eq!(text::coverage(&c), "Nakon potpisa slijedi 10 bajtova u 2 kasnija ažuriranja. Dodani podaci mijenjaju sadržaj dokumenta.");
        assert_eq!(time_hr(1_795_271_405, 3600), "21.11.2026. 15:30:05 (UTC+01:00)");
        crate::l10n::set_lang(crate::l10n::Lang::En);
        let c = Coverage::Appended { bytes: 10, updates: 1, later_signatures: 0, change: Change::Nothing };
        assert_eq!(text::coverage(&c), "10 bytes in 1 later update follow the signature. They do not change the document.");
    }

    #[test]
    fn qualified_is_a_claim_shown_only_for_trusted_certificates() {
        let mut c = pdfrust_sign::CertInfo { qualified: true, qscd: true, ..Default::default() };
        assert_eq!(text::qualified(&c, false), "Not established: the certificate is not trusted");
        assert_eq!(text::qualified(&c, true), "Qualified certificate (eIDAS), key on a qualified creation device, as the certificate states (not checked against the EU trusted lists)");
        c.qc_types = vec![pdfrust_sign::QcType::ESeal];
        assert!(text::qualified(&c, true).starts_with("Qualified certificate for electronic seals (eIDAS), key on"));
        c.qc_types = vec![pdfrust_sign::QcType::Web];
        assert!(text::qualified(&c, true).starts_with("Qualified certificate for website authentication (eIDAS), as"));
        c.qualified = false;
        assert_eq!(text::qualified(&c, true), "No");
        // An untrusted time-stamp is not presented as verified.
        assert!(text::timestamp("t", "TSA", true, false).contains("not trusted"));
        assert!(text::timestamp("t", "TSA", true, true).ends_with("(verified)"));
        assert!(text::claimed_time("t").contains("not verified"));
    }

    #[test]
    fn a_document_without_signatures_shows_nothing() {
        let s = Signatures::new();
        assert!(!s.busy());
        assert!(!s.any());
        assert!(properties_value(&s).is_none());
    }
}
