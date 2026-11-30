//! The security of the files the tools write, in words and widgets shared
//! by the page tools (`pagetools.rs`, `toolkit.rs`) and the document
//! dialogs (`protect_dialog.rs`, `optimize_dialog.rs`, `pdfa_dialog.rs`):
//! what becomes of an encrypted input's protection (kept, removed, cannot
//! be kept and why: `pdfrust_edit::inspect_security`), the library's
//! encryption errors in the interface language, the "Fast web view" box,
//! and opening an input with a typed password the way an AES-256 handler
//! takes it (`pdfrust_edit::prepare_password`).
//!
//! Passwords pass through here only as arguments: nothing is logged, kept
//! or shown.

use std::path::Path;

use egui::RichText;
use pdfrust_edit::{Doc, EditError, EncryptError, ProcessError, SecurityOutcome};

use crate::l10n::Text;
use crate::theme::{TEXT, TEXT_DIM, WARN};
use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Keep = "Keep the document's password protection", "Zadrži zaštitu dokumenta lozinkom";
        // {0}: the cipher ("AES-256").
        WillKeep = "The new file is protected as the original is ({0}, the same passwords and permissions).", "Nova datoteka zaštićena je kao izvornik ({0}, iste lozinke i dozvole).";
        WillRemove = "The original is password-protected; the new file will not be.", "Izvornik je zaštićen lozinkom; nova datoteka neće biti.";
        // {0}: why (a sentence).
        CannotKeep = "The protection cannot be kept: {0} The new file can only be written without it.", "Zaštitu nije moguće zadržati: {0} Nova datoteka može se zapisati samo bez nje.";
        Kept = "The new file keeps the original's password protection.", "Nova datoteka zadržava zaštitu izvornika lozinkom.";
        FastWebView = "Optimize for fast web view", "Optimiziraj za brzi prikaz na webu";
        FastWebViewTip = "Linearized: a browser shows the first pages while the rest is still loading.", "Linearizirano: preglednik prikazuje prve stranice dok se ostatak još učitava.";
        // Errors of `pdfrust_edit::EncryptError`.
        ErrOwnerNeeded = "Restricted permissions need a permissions password; otherwise anyone could lift them.", "Ograničene dozvole trebaju lozinku za dozvole; inače bi ih svatko mogao ukloniti.";
        ErrSame = "The permissions password must differ from the open password when permissions are restricted.", "Lozinka za dozvole mora se razlikovati od lozinke za otvaranje kad su dozvole ograničene.";
        // {0}: a code point ("U+0007").
        ErrProhibited = "Passwords cannot contain the character {0}.", "Lozinke ne mogu sadržavati znak {0}.";
        ErrLegacyNonAscii = "AES-128 and RC4 take only passwords of plain ASCII letters, digits and signs (no č, ć, đ, š, ž). Use AES-256, or choose how such characters are written.", "AES-128 i RC4 primaju samo lozinke od običnih ASCII slova, znamenaka i znakova (bez č, ć, đ, š, ž). Koristite AES-256 ili odaberite kako se takvi znakovi zapisuju.";
        // {0}: a character.
        ErrNotEncodable = "The character {0} does not exist in the encoding of older readers (PDFDocEncoding).", "Znak {0} ne postoji u kodiranju starijih čitača (PDFDocEncoding).";
        ErrRandom = "The system's random number generator failed.", "Sistemski generator slučajnih brojeva nije uspio.";
        // {0}: the library's reason (English).
        ErrUnsupported = "This encryption cannot be written again ({0}).", "Ovo šifriranje nije moguće ponovno zapisati ({0}).";
        ErrNotOwner = "The document's permissions password (or an open password that allows changes) is needed for this.", "Za to je potrebna lozinka za dozvole dokumenta (ili lozinka za otvaranje koja dopušta promjene).";
        ErrWrongPassword = "The password is not right.", "Lozinka nije ispravna.";
    } }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// A library encryption error in words of the interface language.
pub fn encrypt_error(e: &EncryptError) -> String {
    match e {
        EncryptError::OwnerPasswordNeeded => T::ErrOwnerNeeded.get().to_owned(),
        EncryptError::SamePasswords => T::ErrSame.get().to_owned(),
        EncryptError::ProhibitedCharacter(c) => T::ErrProhibited.fill(&[&format!("U+{:04X}", *c as u32)]),
        EncryptError::LegacyNonAscii => T::ErrLegacyNonAscii.get().to_owned(),
        EncryptError::NotEncodable(c) => T::ErrNotEncodable.fill(&[c]),
        EncryptError::Random => T::ErrRandom.get().to_owned(),
        EncryptError::Unsupported(s) => T::ErrUnsupported.fill(&[s]),
        EncryptError::NotOwner => T::ErrNotOwner.get().to_owned(),
        EncryptError::WrongPassword => T::ErrWrongPassword.get().to_owned(),
    }
}

/// A tool's error (`pdfrust_edit::ProcessError`) in words of the interface
/// language.
pub fn process_error(e: &ProcessError) -> String {
    match e {
        ProcessError::Edit(e) => crate::pagetools::text::edit_error(e),
        ProcessError::Encryption(e) => encrypt_error(e),
    }
}

/// What writing does to the protection, as a sentence, and whether it is a
/// warning: `keep` is the user's choice (only asked when the input is
/// encrypted).
pub fn outcome_text(o: &SecurityOutcome, keep: bool) -> (String, bool) {
    match o {
        SecurityOutcome::Kept(info) if keep => (T::WillKeep.fill(&[&info.cipher]), false),
        SecurityOutcome::CannotKeep(e) => (T::CannotKeep.fill(&[&encrypt_error(e)]), true),
        SecurityOutcome::Invalid(e) => (encrypt_error(e), true),
        SecurityOutcome::Unencrypted | SecurityOutcome::Encrypted(_) => (String::new(), false),
        _ => (T::WillRemove.get().to_owned(), true),
    }
}

/// Whether the protection of an input with this outcome can be kept.
pub fn can_keep(o: &SecurityOutcome) -> bool {
    matches!(o, SecurityOutcome::Kept(_))
}

/// The "Keep the protection" box and what it means (below a tool's fields,
/// before writing from an encrypted input).
pub fn keep_ui(ui: &mut egui::Ui, keep: &mut bool, outcome: &SecurityOutcome) {
    let possible = can_keep(outcome);
    if !possible {
        *keep = false;
    }
    ui.add_enabled(possible, egui::Checkbox::new(keep, T::Keep.get()));
    let (s, warn) = outcome_text(outcome, *keep);
    if !s.is_empty() {
        ui.add(egui::Label::new(RichText::new(s).color(if warn { WARN } else { TEXT_DIM })).wrap());
    }
}

/// The "Fast web view" box.
pub fn web_view_ui(ui: &mut egui::Ui, on: &mut bool) {
    ui.checkbox(on, T::FastWebView.get()).on_hover_text(T::FastWebViewTip.get());
}

/// The report's line for a file that kept the protection.
pub fn kept_ui(ui: &mut egui::Ui) {
    ui.add(egui::Label::new(RichText::new(T::Kept.get()).color(TEXT)).wrap());
}

/// The password to open `path` with: `typed` as it is, else (an AES-256
/// file written with the password normalized, ISO 32000-2 7.6.4.3.3) its
/// SASLprep form when that differs and opens the file. `Ok(None)`: the
/// typed password (or none) is right as it is.
pub fn open_doc(path: &Path, typed: Option<&str>) -> Result<(Doc, Option<String>), EditError> {
    match Doc::open_with(path, typed) {
        Err(EditError::Password(p)) => {
            let prepared = typed.and_then(prepared_variant);
            match prepared {
                Some(pw) => Doc::open_with(path, Some(&pw)).map(|d| (d, Some(pw))).map_err(|_| EditError::Password(p)),
                None => Err(EditError::Password(p)),
            }
        }
        r => r.map(|d| (d, None)),
    }
}

/// `typed` as `prepare_password` gives it, when that is other text.
pub fn prepared_variant(typed: &str) -> Option<String> {
    let b = pdfrust_edit::prepare_password(typed).ok()?;
    let s = String::from_utf8(b).ok()?;
    (s != typed).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_edit::{Algorithm, Encryption, Options, Progress};

    #[test]
    fn outcomes_and_errors_read_naturally() {
        text::check_texts();
        let (s, warn) = outcome_text(&SecurityOutcome::Decrypted, false);
        assert!(warn && s.contains("will not be"));
        let (s, warn) = outcome_text(&SecurityOutcome::CannotKeep(EncryptError::Unsupported("RC4-40".into())), true);
        assert!(warn && s.contains("RC4-40"), "{s}");
        assert!(!can_keep(&SecurityOutcome::Decrypted));
        assert!(encrypt_error(&EncryptError::ProhibitedCharacter('\u{7}')).contains("U+0007"));
        assert!(encrypt_error(&EncryptError::LegacyNonAscii).contains("AES-256"));
    }

    #[test]
    fn a_password_in_another_normal_form_opens_the_file() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        let out = crate::toolkit::temp_file("nfkc-test", "pdf");
        // "Å" written as A + combining ring: NFKC composes it.
        let typed = "A\u{30a}ngstrom";
        assert_eq!(prepared_variant(typed).as_deref(), Some("\u{c5}ngstrom"));
        assert!(prepared_variant("plain").is_none());
        let e = Encryption::new(Algorithm::Aes256, typed, "owner-pw");
        pdfrust_edit::protect(Doc::open(&src).unwrap(), &out, &e, &Options::default(), &Progress::new()).unwrap();
        let (doc, used) = open_doc(&out, Some(typed)).unwrap();
        assert!(doc.is_encrypted());
        // Either form opens it; when only the prepared one does, it is said.
        if let Some(u) = used {
            assert_eq!(u, "\u{c5}ngstrom");
        }
        assert!(matches!(open_doc(&out, Some("wrong")), Err(EditError::Password(_))));
        drop(doc);
        let _ = std::fs::remove_file(&out);
    }
}
