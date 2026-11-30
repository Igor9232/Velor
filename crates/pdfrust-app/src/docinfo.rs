//! What the document properties show beyond the file: the PDF version,
//! encryption and the permissions (`/P`), whether the file is tagged or
//! linearized. Read once when a document is shown, from the catalog and the
//! last trailer (no page is interpreted).

use pdfrust_annot::obj::Obj;
use pdfrust_annot::permission_bits as perm;
use pdfrust_scene::Document;

use crate::l10n::{texts, Text};

texts! { pub enum T {
    PropVersion = "PDF version", "Verzija PDF-a";
    PropEncryption = "Encryption", "Šifriranje";
    NotEncrypted = "None", "Nema";
    Encrypted = "Encrypted", "Šifriran";
    EncryptedOwner = "Encrypted (opened with the owner password)", "Šifriran (otvoren lozinkom vlasnika)";
    PropPermissions = "Permissions", "Dozvole";
    // `{0}`: a list of the permissions below.
    PermAllowed = "Allowed: {0}", "Dopušteno: {0}";
    PermDenied = "Not allowed: {0}", "Nije dopušteno: {0}";
    PermEverything = "Everything allowed", "Sve je dopušteno";
    PermPrint = "printing", "ispis";
    PermCopy = "copying text", "kopiranje teksta";
    PermModify = "changing the document", "mijenjanje dokumenta";
    PermAnnotate = "comments", "komentari";
    PermFill = "filling in forms", "ispunjavanje obrazaca";
    PermAssemble = "assembling pages", "slaganje stranica";
    PropTagged = "Tagged (accessible)", "Označen (pristupačan)";
    PropLinearized = "Fast web view", "Brzi web-prikaz";
    PropUserUnit = "User unit", "Korisnička jedinica";
    // `{0}`: points per user space unit (`/UserUnit`).
    UserUnitValue = "1 unit = {0} pt", "1 jedinica = {0} pt";
    Yes = "Yes", "Da";
    No = "No", "Ne";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// The encryption of a document and what its `/P` allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Security {
    pub encrypted: bool,
    /// Opened with the owner password (which allows everything); `None`
    /// when it could not be told (an editing session would say).
    pub owner: Option<bool>,
    /// `/P` (bits as in PDF 32000 Table 22).
    pub p: u32,
    /// `/R` of the security handler.
    pub revision: i64,
}

impl Security {
    fn allows(&self, bit: u32) -> bool {
        !self.encrypted || self.owner == Some(true) || self.p & bit != 0
    }

    pub fn print(&self) -> bool {
        self.allows(perm::PRINT)
    }

    pub fn copy(&self) -> bool {
        self.allows(perm::COPY)
    }

    pub fn modify(&self) -> bool {
        self.allows(perm::MODIFY)
    }

    pub fn annotate(&self) -> bool {
        self.allows(perm::ANNOTATE)
    }

    pub fn fill_forms(&self) -> bool {
        self.annotate() || (self.revision >= 3 && self.allows(perm::FILL_FORMS))
    }

    pub fn assemble(&self) -> bool {
        self.modify() || (self.revision >= 3 && self.allows(perm::ASSEMBLE))
    }

    /// Copying text is forbidden, and the document is known to have been
    /// opened without its owner password (only then is it enforced).
    pub fn copy_denied(&self) -> bool {
        self.encrypted && self.owner == Some(false) && self.p & perm::COPY == 0
    }

    /// The permissions as the properties show them.
    pub fn summary(&self) -> String {
        if !self.encrypted || self.owner == Some(true) {
            return T::PermEverything.get().to_owned();
        }
        let all = [
            (self.print(), T::PermPrint),
            (self.copy(), T::PermCopy),
            (self.modify(), T::PermModify),
            (self.annotate(), T::PermAnnotate),
            (self.fill_forms(), T::PermFill),
            (self.assemble(), T::PermAssemble),
        ];
        let list = |on: bool| all.iter().filter(|(a, _)| *a == on).map(|(_, t)| t.get()).collect::<Vec<_>>().join(", ");
        let (yes, no) = (list(true), list(false));
        match (yes.is_empty(), no.is_empty()) {
            (_, true) => T::PermEverything.get().to_owned(),
            (true, false) => T::PermDenied.fill(&[&no]),
            (false, false) => format!("{}\n{}", T::PermAllowed.fill(&[&yes]), T::PermDenied.fill(&[&no])),
        }
    }

    pub fn encryption_text(&self) -> &'static str {
        match (self.encrypted, self.owner) {
            (false, _) => T::NotEncrypted.get(),
            (true, Some(true)) => T::EncryptedOwner.get(),
            (true, _) => T::Encrypted.get(),
        }
    }
}

/// Facts about the shown document for its properties.
#[derive(Debug, Clone, Default)]
pub struct DocProps {
    /// "1.7".
    pub version: String,
    pub linearized: bool,
    pub tagged: bool,
    pub security: Security,
}

/// `PdfVersion`'s `Debug` ("Pdf17") as a version number ("1.7").
fn version_text(debug: &str) -> String {
    let d: String = debug.chars().filter(char::is_ascii_digit).collect();
    match d.len() {
        2 => format!("{}.{}", &d[..1], &d[1..]),
        _ => debug.to_owned(),
    }
}

pub fn read(doc: &Document) -> DocProps {
    use hayro::hayro_syntax::object::Dict;
    let data = doc.raw_pdf().data().as_ref();
    let linearized = fast_web_view(data);
    let xref = doc.raw_pdf().xref();
    let tagged = xref
        .get::<Dict<'_>>(xref.root_id())
        .and_then(|c| c.get::<Dict<'_>>(b"MarkInfo"))
        .and_then(|m| m.get::<bool>(b"Marked"))
        .unwrap_or(false);
    DocProps { version: version_text(&format!("{:?}", doc.raw_pdf().version())), linearized, tagged, security: security(data) }
}

/// Whether the file is linearized for Fast Web View as readers tell it
/// (ISO 32000-2 Annex F.2): a linearization dictionary in the first object
/// whose /L is the file's length. A linearized file saved again with an
/// incremental update is longer than its /L and is no longer linearized
/// (`pdfrust_edit::check_linearization` checks the whole layout, for the
/// files the tools write).
pub fn fast_web_view(data: &[u8]) -> bool {
    let head = &data[..data.len().min(1024)];
    let Some(at) = head.windows(11).position(|w| w == b"/Linearized") else { return false };
    let dict = &head[at..];
    let end = dict.windows(2).position(|w| w == b">>").unwrap_or(dict.len());
    let dict = &dict[..end];
    // "/L" followed by white space (not /Linearized itself).
    let Some(l) = (0..dict.len().saturating_sub(2)).find(|&i| dict[i] == b'/' && dict[i + 1] == b'L' && dict[i + 2].is_ascii_whitespace()) else {
        return false;
    };
    let digits: String = dict[l + 2..].iter().skip_while(|c| c.is_ascii_whitespace()).take_while(|c| c.is_ascii_digit()).map(|&c| c as char).collect();
    digits.parse::<u64>().is_ok_and(|n| n == data.len() as u64)
}

/// The encryption of the file `data`, from its last trailer.
pub fn security(data: &[u8]) -> Security {
    if !crate::loader::is_encrypted(data) {
        return Security::default();
    }
    let Ok(t) = pdfrust_annot::incr::read_trailer(data) else {
        // Encrypted, but the trailer cannot be read: nothing is known allowed
        // beyond what opened.
        return Security { encrypted: true, owner: None, p: u32::MAX, revision: 0 };
    };
    if !t.encrypted && t.encrypt.is_none() {
        return Security::default();
    }
    let dict = match &t.encrypt {
        Some(Obj::Dict(d)) => Some(d.clone()),
        Some(Obj::Ref(n, g)) => pdfrust_annot::incr::read_raw_dict(data, (*n, *g)),
        _ => None,
    };
    let num = |k: &str| dict.as_ref().and_then(|d| d.get(k)).and_then(|o| o.as_f64());
    let p = num("P").map_or(u32::MAX, |v| (v as i64) as i32 as u32);
    Security { encrypted: true, owner: None, p, revision: num("R").map_or(0, |r| r as i64) }
}

/// "Yes" / "No".
pub fn yes_no(b: bool) -> &'static str {
    if b {
        T::Yes.get()
    } else {
        T::No.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_permissions_read_naturally() {
        assert_eq!(version_text("Pdf17"), "1.7");
        assert_eq!(version_text("Pdf20"), "2.0");
        let plain = pdfrust_scene::testpdf::simple(1, &[], |_| Vec::new()).finish(1);
        assert_eq!(security(&plain), Security::default());
        assert!(!security(&plain).copy_denied());
        // Owner password only; -3904 allows neither copying nor changes.
        let mut b = pdfrust_scene::testpdf::simple(1, &[], |_| Vec::new());
        b.encrypt("", "owner", -3904);
        let s = security(&b.finish(1));
        assert!(s.encrypted && s.owner.is_none());
        assert_eq!(s.p, (-3904i32) as u32);
        assert!(!s.copy() && !s.modify());
        // Enforced only once the password is known not to be the owner's.
        assert!(!s.copy_denied());
        assert!(Security { owner: Some(false), ..s }.copy_denied());
        assert!(Security { owner: Some(true), ..s }.copy());
        assert!(s.summary().contains(T::PermCopy.get()));
    }

    /// Fast Web View is what a linearized file still is: its /L is its
    /// length (an incremental update makes it longer).
    #[test]
    fn fast_web_view_needs_the_length_to_match() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/text.pdf");
        assert!(!fast_web_view(&std::fs::read(&src).unwrap()));
        let out = crate::toolkit::temp_file("fwv-test", "pdf");
        let doc = pdfrust_edit::Doc::open(&src).unwrap();
        pdfrust_edit::linearize(doc, &out, &pdfrust_edit::Options::default(), &pdfrust_edit::Output::default(), &pdfrust_edit::Progress::new())
            .unwrap();
        let mut data = std::fs::read(&out).unwrap();
        assert!(fast_web_view(&data));
        assert!(pdfrust_edit::check_linearization(&data, "").is_ok());
        data.extend_from_slice(b"\n% an incremental update\n");
        assert!(!fast_web_view(&data));
        let _ = std::fs::remove_file(&out);
    }
}
