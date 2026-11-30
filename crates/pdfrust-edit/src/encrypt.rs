//! Writing encrypted files: the standard security handler of ISO 32000
//! (7.6.4), as AES-256 (`/V 5 /R 6`, ISO 32000-2, the hardened hash of
//! Algorithm 2.B; the default), AES-128 (`/V 4 /R 4`, crypt filter
//! `/AESV2`) and RC4-128 (`/V 2 /R 3`) for older readers.
//!
//! What is encrypted (7.6.2): every string and every stream of every
//! object, each with the key of its own object (revisions 2 to 4; revision
//! 6 uses the file key itself). What is not: the cross-reference stream,
//! the encryption dictionary, the trailer's `/ID`, the `/Contents` of a
//! signature dictionary, metadata streams when `/EncryptMetadata` is false,
//! and the objects inside an object stream (the object stream itself is
//! encrypted as a whole, so they are not encrypted a second time). File
//! identifiers, AES initialization vectors, the file key of revision 6 and
//! its salts come from the operating system's random generator.
//!
//! Passwords:
//!
//! - AES-256: [`prepare_password`], a reduced SASLprep (RFC 4013): spaces
//!   of other scripts (RFC 3454 table C.1.2) become U+0020, the characters
//!   of table B.1 ("commonly mapped to nothing": soft hyphen, zero-width
//!   joiners, variation selectors, the byte order mark) are removed, then
//!   NFKC; control characters, private-use characters, non-characters and
//!   bidirectional or tagging format characters are refused. The bidi rule
//!   of RFC 3454 section 6 is not checked. The result is UTF-8, cut to 127
//!   bytes. A password that NFKC leaves unchanged (any password typed on a
//!   keyboard, in NFC) gives the same bytes readers that do no SASLprep
//!   use.
//! - AES-128 and RC4 (revisions 3 and 4): ISO 32000 asks for
//!   PDFDocEncoding, which Acrobat and pdf.js use; readers that hand the
//!   password on as UTF-8 (hayro-syntax, so this crate's own [`Doc`]) only
//!   open such a file when the password is ASCII. A password that is not
//!   ASCII is therefore refused for these revisions
//!   ([`EncryptError::LegacyNonAscii`]) unless
//!   [`Encryption::legacy_encoding`] says which encoding to use.
//!
//! [`Doc`]: crate::Doc

use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use pdfrust_annot::crypto_primitives as cp;

use crate::security::Security;
use crate::source::Doc;
use crate::{EditError, Options, Outcome, Output, ProcessError, Progress};

/// Which cipher, and so which revision of the security handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Algorithm {
    /// AES-256, `/V 5 /R 6` (PDF 2.0; Acrobat X and later, every current
    /// reader).
    #[default]
    Aes256,
    /// AES-128, `/V 4 /R 4`, crypt filter `/AESV2` (PDF 1.6).
    Aes128,
    /// RC4 with a 128-bit key, `/V 2 /R 3` (PDF 1.4). Weak; only for
    /// readers that know nothing else.
    Rc4_128,
}

impl Algorithm {
    pub fn revision(self) -> u8 {
        match self {
            Algorithm::Aes256 => 6,
            Algorithm::Aes128 => 4,
            Algorithm::Rc4_128 => 3,
        }
    }
}

/// The permissions of `/P` (ISO 32000-2 Table 22). They bind readers that
/// honour them, for whoever opens the file with the user password; the
/// owner password grants everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    /// Print (bit 3).
    pub print: bool,
    /// Print at full quality (bit 12); without it, but with `print`, only a
    /// low-resolution rendering may be printed.
    pub print_high_quality: bool,
    /// Change the document other than below (bit 4).
    pub modify: bool,
    /// Copy or extract text and graphics (bit 5).
    pub copy: bool,
    /// Add or change annotations, fill in forms (bit 6).
    pub annotate: bool,
    /// Fill in form fields, even without `annotate` (bit 9).
    pub fill_forms: bool,
    /// Extract text and graphics for accessibility (bit 10).
    pub accessibility: bool,
    /// Insert, delete and rotate pages, bookmarks, thumbnails (bit 11).
    pub assemble: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Self::ALL
    }
}

impl Permissions {
    pub const ALL: Permissions = Permissions {
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
    };
    pub const NONE: Permissions = Permissions {
        print: false,
        print_high_quality: false,
        modify: false,
        copy: false,
        annotate: false,
        fill_forms: false,
        accessibility: false,
        assemble: false,
    };

    /// `/P`: the bits above, the reserved bits 7, 8 and 13 to 32 set, bits 1
    /// and 2 clear.
    pub fn to_p(&self) -> i32 {
        let mut p: u32 = 0xFFFF_F0C0;
        let mut set = |on: bool, bit: u32| {
            if on {
                p |= 1 << (bit - 1);
            }
        };
        set(self.print, 3);
        set(self.modify, 4);
        set(self.copy, 5);
        set(self.annotate, 6);
        set(self.fill_forms, 9);
        set(self.accessibility, 10);
        set(self.assemble, 11);
        set(self.print && self.print_high_quality, 12);
        p as i32
    }

    /// The permissions of a `/P` value (revision 3 and later meanings).
    pub fn from_p(p: u32) -> Self {
        let bit = |b: u32| p & (1 << (b - 1)) != 0;
        Permissions {
            print: bit(3),
            print_high_quality: bit(3) && bit(12),
            modify: bit(4),
            copy: bit(5),
            annotate: bit(6),
            fill_forms: bit(9),
            accessibility: bit(10),
            assemble: bit(11),
        }
    }

    pub fn is_all(&self) -> bool {
        *self == Self::ALL
    }
}

/// How passwords of revisions 3 and 4 are turned into bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyPasswordEncoding {
    /// PDFDocEncoding, as ISO 32000 says (Acrobat, pdf.js); characters it
    /// does not have are refused.
    PdfDoc,
    /// UTF-8 (readers that pass the typed password on unchanged, such as
    /// hayro-syntax).
    Utf8,
}

/// Encryption to apply to a new file.
#[derive(Clone, PartialEq, Eq)]
pub struct Encryption {
    pub algorithm: Algorithm,
    /// Needed to open the file (may be empty: anyone opens it, the
    /// permissions apply).
    pub user_password: String,
    /// Lifts the permissions. Empty: the same as the user password, which
    /// is only allowed when every permission is granted.
    pub owner_password: String,
    pub permissions: Permissions,
    /// Whether the XMP metadata streams are encrypted too (`false` lets
    /// search engines and catalogues read them; AES only).
    pub encrypt_metadata: bool,
    /// Revisions 3 and 4 only: the encoding of passwords that are not ASCII
    /// (`None` refuses them, see the module documentation).
    pub legacy_encoding: Option<LegacyPasswordEncoding>,
}

impl Default for Encryption {
    fn default() -> Self {
        Self::new(Algorithm::Aes256, "", "")
    }
}

impl fmt::Debug for Encryption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encryption")
            .field("algorithm", &self.algorithm)
            .field("user_password", &(!self.user_password.is_empty()).then_some(".."))
            .field("owner_password", &(!self.owner_password.is_empty()).then_some(".."))
            .field("permissions", &self.permissions)
            .field("encrypt_metadata", &self.encrypt_metadata)
            .field("legacy_encoding", &self.legacy_encoding)
            .finish()
    }
}

impl Encryption {
    /// Every permission granted, metadata encrypted.
    pub fn new(algorithm: Algorithm, user_password: &str, owner_password: &str) -> Self {
        Self {
            algorithm,
            user_password: user_password.to_owned(),
            owner_password: owner_password.to_owned(),
            permissions: Permissions::ALL,
            encrypt_metadata: true,
            legacy_encoding: None,
        }
    }

    /// Whether these settings can be written (passwords encodable, owner
    /// password where the permissions need one).
    pub fn check(&self) -> Result<(), EncryptError> {
        self.passwords().map(|_| ())
    }

    /// The user and owner password as the handler takes them.
    fn passwords(&self) -> Result<(Vec<u8>, Vec<u8>), EncryptError> {
        let restricted = !self.permissions.is_all();
        if restricted && self.owner_password.is_empty() {
            return Err(EncryptError::OwnerPasswordNeeded);
        }
        if restricted && self.owner_password == self.user_password {
            return Err(EncryptError::SamePasswords);
        }
        if self.algorithm == Algorithm::Rc4_128 && !self.encrypt_metadata {
            return Err(EncryptError::Unsupported("unencrypted metadata needs AES".into()));
        }
        let owner = if self.owner_password.is_empty() { &self.user_password } else { &self.owner_password };
        let enc = |pw: &str| -> Result<Vec<u8>, EncryptError> {
            match self.algorithm {
                Algorithm::Aes256 => prepare_password(pw),
                _ => legacy_password(pw, self.legacy_encoding),
            }
        };
        Ok((enc(&self.user_password)?, enc(owner)?))
    }
}

/// Why a file cannot be encrypted (or its encryption kept or removed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncryptError {
    /// Permissions are restricted but there is no owner password (anyone
    /// could lift them).
    OwnerPasswordNeeded,
    /// Permissions are restricted and the owner password is the user
    /// password (opening the file would lift them).
    SamePasswords,
    /// A password holds a character SASLprep refuses (control, private use,
    /// non-character, bidi or tagging format).
    ProhibitedCharacter(char),
    /// AES-128 or RC4 with a password that is not ASCII and no
    /// [`Encryption::legacy_encoding`].
    LegacyNonAscii,
    /// A character PDFDocEncoding does not have.
    NotEncodable(char),
    /// The operating system's random generator failed.
    Random,
    /// The input's encryption cannot be written again (another security
    /// handler, an unknown crypt filter, ...).
    Unsupported(String),
    /// The password given opens the file but is not its owner password,
    /// and its permissions do not allow this (changing or removing the
    /// security needs the owner password; removing it, or the user password
    /// of a file that allows changes).
    NotOwner,
    /// The password given does not open the file.
    WrongPassword,
}

impl fmt::Display for EncryptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncryptError::OwnerPasswordNeeded => f.write_str("Restricted permissions need an owner password."),
            EncryptError::SamePasswords => f.write_str("The owner password must differ from the user password when permissions are restricted."),
            EncryptError::ProhibitedCharacter(c) => write!(f, "Passwords cannot contain the character U+{:04X}.", *c as u32),
            EncryptError::LegacyNonAscii => {
                f.write_str("Older encryption (AES-128, RC4) only takes passwords of ASCII characters; use AES-256.")
            }
            EncryptError::NotEncodable(c) => write!(f, "The character {c} cannot be used in a password for older encryption."),
            EncryptError::Random => f.write_str("The system's random number generator failed."),
            EncryptError::Unsupported(s) => write!(f, "The encryption cannot be written: {s}."),
            EncryptError::NotOwner => f.write_str("The owner password of the document is needed for this."),
            EncryptError::WrongPassword => f.write_str("The password is not right."),
        }
    }
}

impl std::error::Error for EncryptError {}

/// What becomes of the encryption of the new file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OutputSecurity {
    /// Not encrypted (encrypted inputs are decrypted): what the page tools
    /// have always done.
    #[default]
    Decrypt,
    /// Encrypted as the input is (the first encrypted input that has pages
    /// in the new file): the same handler, passwords and permissions. The
    /// input must have been opened with a password (or none) that unlocks
    /// it; inputs that are not encrypted give an unencrypted file.
    Keep,
    /// Encrypted with these settings.
    Encrypt(Encryption),
}

/// The encryption of a document, as far as it matters to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityInfo {
    /// `/Filter` ("Standard" for passwords).
    pub handler: String,
    pub version: i64,
    pub revision: i64,
    /// "AES-256", "AES-128", "RC4-128", "RC4-40" or the method's name.
    pub cipher: String,
    pub key_bits: usize,
    pub permissions: Permissions,
    /// `/P` as written.
    pub p: u32,
    pub encrypt_metadata: bool,
    /// Whether this crate can write the encryption again ([`OutputSecurity::Keep`]).
    pub can_keep: bool,
}

/// The encryption of `doc`, `None` if it is not encrypted.
pub fn security_info(doc: &Doc) -> Option<SecurityInfo> {
    if !doc.is_encrypted() {
        return None;
    }
    let s = crate::security::read(doc.pdf().data().as_ref())?;
    let cipher = match (&s.stream_method[..], s.key_len) {
        (b"AESV3", _) => "AES-256".to_owned(),
        (b"AESV2", _) => "AES-128".to_owned(),
        (b"V2", n) => format!("RC4-{}", n * 8),
        (m, _) => String::from_utf8_lossy(m).into_owned(),
    };
    let key_bits = match &s.stream_method[..] {
        b"AESV3" => 256,
        b"AESV2" => 128,
        _ => s.key_len * 8,
    };
    Some(SecurityInfo {
        handler: String::from_utf8_lossy(&s.filter).into_owned(),
        version: s.v,
        revision: s.revision,
        cipher,
        key_bits,
        permissions: Permissions::from_p(s.permissions),
        p: s.permissions,
        encrypt_metadata: s.encrypt_metadata,
        can_keep: s.dict.is_some() && Handler::methods(&s).is_ok(),
    })
}

// ------------------------------------------------------------ operations

/// Write `doc` encrypted with `enc` into `out` (every page, the whole
/// catalog: a rewrite as [`crate::rotate_doc`] does with no pages turned).
/// An encrypted `doc` gets new passwords and permissions this way; that
/// needs its owner password in `opts.password` (or a document whose
/// permissions are all granted).
pub fn protect(doc: Doc, out: &Path, enc: &Encryption, opts: &Options, progress: &Progress) -> Result<Outcome, ProcessError> {
    enc.check().map_err(ProcessError::Encryption)?;
    if doc.is_encrypted() {
        let auth = authority(&doc, opts)?;
        if !auth.owner && !auth.permissions.is_all() {
            return Err(ProcessError::Encryption(EncryptError::NotOwner));
        }
    }
    let output = Output { security: OutputSecurity::Encrypt(enc.clone()), ..Output::default() };
    crate::rewrite_doc(doc, out, opts, &output, progress)
}

/// Write `doc` without its encryption into `out`. Needs the owner
/// password, or the user password of a file whose permissions allow
/// changing it (`modify`).
pub fn unprotect(doc: Doc, out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, ProcessError> {
    if doc.is_encrypted() {
        let auth = authority(&doc, opts)?;
        if !auth.owner && !auth.permissions.modify {
            return Err(ProcessError::Encryption(EncryptError::NotOwner));
        }
    }
    crate::rewrite_doc(doc, out, opts, &Output::default(), progress)
}

/// Who the password of `opts` (or the empty one) makes the user of `doc`.
pub(crate) struct Authority {
    pub owner: bool,
    pub permissions: Permissions,
}

pub(crate) fn authority(doc: &Doc, opts: &Options) -> Result<Authority, ProcessError> {
    let sec = crate::security::read(doc.pdf().data().as_ref())
        .ok_or_else(|| ProcessError::Encryption(EncryptError::Unsupported("the encryption dictionary cannot be read".into())))?;
    let h = Handler::unlock(&sec, opts.password()).map_err(ProcessError::Encryption)?;
    Ok(Authority { owner: h.owner, permissions: Permissions::from_p(sec.permissions) })
}

/// The encryptor for the new file of a tool, `None` for an unencrypted one.
/// `base`: the documents with pages in the new file, the one whose
/// encryption [`OutputSecurity::Keep`] keeps first.
pub(crate) fn encryptor(security: &OutputSecurity, base: &[&Doc], opts: &Options) -> Result<Option<Arc<Encryptor>>, EncryptError> {
    match security {
        OutputSecurity::Decrypt => Ok(None),
        OutputSecurity::Encrypt(e) => Encryptor::new(e).map(|e| Some(Arc::new(e))),
        OutputSecurity::Keep => match base.iter().find(|d| d.is_encrypted()) {
            None => Ok(None),
            Some(d) => Encryptor::keep(d, opts.password()).map(|e| Some(Arc::new(e))),
        },
    }
}

/// What [`OutputSecurity`] does with these inputs (for asking the user
/// before writing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityOutcome {
    /// No input is encrypted and no encryption is asked for.
    Unencrypted,
    /// An input is encrypted; the new file will not be.
    Decrypted,
    /// The new file is encrypted as this input is.
    Kept(SecurityInfo),
    /// The new file is encrypted with the settings given.
    Encrypted(Algorithm),
    /// [`OutputSecurity::Keep`] cannot keep the input's encryption (the
    /// tool will fail rather than write the file unencrypted).
    CannotKeep(EncryptError),
    /// [`OutputSecurity::Encrypt`] settings that cannot be written.
    Invalid(EncryptError),
}

/// What writing from `paths` with `security` does to the encryption (on
/// top of [`crate::inspect`]'s notices).
pub fn inspect_security(paths: &[std::path::PathBuf], opts: &Options, security: &OutputSecurity) -> Result<SecurityOutcome, EditError> {
    let mut docs = Vec::new();
    for p in paths {
        docs.push(Doc::open_with(p, opts.password())?);
    }
    let refs: Vec<&Doc> = docs.iter().collect();
    Ok(security_outcome(&refs, opts, security))
}

pub(crate) fn security_outcome(docs: &[&Doc], opts: &Options, security: &OutputSecurity) -> SecurityOutcome {
    let encrypted = docs.iter().find(|d| d.is_encrypted());
    match security {
        OutputSecurity::Decrypt => {
            if encrypted.is_some() {
                SecurityOutcome::Decrypted
            } else {
                SecurityOutcome::Unencrypted
            }
        }
        OutputSecurity::Encrypt(e) => match e.check() {
            Ok(()) => SecurityOutcome::Encrypted(e.algorithm),
            Err(err) => SecurityOutcome::Invalid(err),
        },
        OutputSecurity::Keep => match encrypted {
            None => SecurityOutcome::Unencrypted,
            Some(d) => match Encryptor::keep(d, opts.password()) {
                Ok(_) => security_info(d).map_or(SecurityOutcome::Decrypted, SecurityOutcome::Kept),
                Err(e) => SecurityOutcome::CannotKeep(e),
            },
        },
    }
}

// ------------------------------------------------------------- passwords

/// The bytes an AES-256 handler takes for `password`: the reduced SASLprep
/// described in the module documentation, UTF-8, at most 127 bytes. Use it
/// to open files this crate encrypted with a password that is not in NFKC.
pub fn prepare_password(password: &str) -> Result<Vec<u8>, EncryptError> {
    let mut mapped = String::with_capacity(password.len());
    for c in password.chars() {
        let u = c as u32;
        // Table B.1: commonly mapped to nothing.
        if matches!(u, 0xAD | 0x34F | 0x1806 | 0x180B..=0x180D | 0x200B..=0x200D | 0x2060 | 0xFE00..=0xFE0F | 0xFEFF) {
            continue;
        }
        // Table C.1.2: non-ASCII spaces.
        if matches!(u, 0xA0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000) {
            mapped.push(' ');
            continue;
        }
        mapped.push(c);
    }
    let normalized = icu_normalizer::ComposingNormalizerBorrowed::new_nfkc().normalize(&mapped).into_owned();
    for c in normalized.chars() {
        let u = c as u32;
        let prohibited = u < 0x20
            || (0x7F..=0x9F).contains(&u)
            || matches!(u, 0x6DD | 0x70F | 0x180E | 0x200E | 0x200F | 0x2028 | 0x2029 | 0x202A..=0x202E | 0x2061..=0x2063 | 0x206A..=0x206F)
            || (0xFFF9..=0xFFFC).contains(&u)
            || (0x1D173..=0x1D17A).contains(&u)
            || (0xE000..=0xF8FF).contains(&u)
            || u >= 0xF0000
            || (0xFDD0..=0xFDEF).contains(&u)
            || (u & 0xFFFE) == 0xFFFE
            || (0xE0001..=0xE007F).contains(&u)
            || (0x2FF0..=0x2FFB).contains(&u)
            || matches!(u, 0x340 | 0x341 | 0xFFFD);
        if prohibited {
            return Err(EncryptError::ProhibitedCharacter(c));
        }
    }
    let mut b = normalized.into_bytes();
    b.truncate(127);
    Ok(b)
}

fn legacy_password(pw: &str, encoding: Option<LegacyPasswordEncoding>) -> Result<Vec<u8>, EncryptError> {
    if pw.is_ascii() {
        return Ok(pw.as_bytes().to_vec());
    }
    match encoding {
        None => Err(EncryptError::LegacyNonAscii),
        Some(LegacyPasswordEncoding::Utf8) => Ok(pw.as_bytes().to_vec()),
        Some(LegacyPasswordEncoding::PdfDoc) => pw.chars().map(|c| pdfdoc_byte(c).ok_or(EncryptError::NotEncodable(c))).collect(),
    }
}

/// The PDFDocEncoding byte of `c` (ISO 32000-2 Annex D).
pub(crate) fn pdfdoc_byte(c: char) -> Option<u8> {
    const HIGH: [u32; 33] = [
        0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, 0x2039, 0x203A, 0x2212, 0x2030, 0x201E, 0x201C, 0x201D, 0x2018,
        0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160, 0x0178, 0x017D, 0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0,
        0x20AC,
    ];
    const LOW: [u32; 8] = [0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC];
    let u = c as u32;
    match u {
        0x09 | 0x0A | 0x0D | 0x20..=0x7E => Some(u as u8),
        0xA1..=0xFF if u != 0xAD => Some(u as u8),
        _ => {
            if let Some(i) = HIGH.iter().position(|&h| h == u && h != 0) {
                return Some(0x80 + i as u8);
            }
            LOW.iter().position(|&h| h == u).map(|i| 0x18 + i as u8)
        }
    }
}

/// `n` random bytes from the operating system.
pub(crate) fn random<const N: usize>() -> Result<[u8; N], EncryptError> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|_| EncryptError::Random)?;
    Ok(b)
}

// --------------------------------------------------------------- handler

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68,
    0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

fn padded(pw: &[u8]) -> [u8; 32] {
    let mut p = PAD;
    let n = pw.len().min(32);
    p[..n].copy_from_slice(&pw[..n]);
    p[n..].copy_from_slice(&PAD[..32 - n]);
    p
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Identity,
    Rc4,
    Aes128,
    Aes256,
}

/// An unlocked standard security handler: the file key and the methods.
struct Handler {
    key: Vec<u8>,
    strings: Method,
    streams: Method,
    owner: bool,
}

impl Handler {
    fn methods(s: &Security) -> Result<(Method, Method), EncryptError> {
        if s.filter != b"Standard" {
            return Err(EncryptError::Unsupported(format!("security handler {}", String::from_utf8_lossy(&s.filter))));
        }
        let m = |name: &[u8]| match name {
            b"V2" => Ok(Method::Rc4),
            b"AESV2" => Ok(Method::Aes128),
            b"AESV3" => Ok(Method::Aes256),
            b"Identity" | b"None" => Ok(Method::Identity),
            other => Err(EncryptError::Unsupported(format!("crypt filter {}", String::from_utf8_lossy(other)))),
        };
        if !matches!(s.v, 1 | 2 | 4 | 5) {
            return Err(EncryptError::Unsupported(format!("version {}", s.v)));
        }
        Ok((m(&s.string_method)?, m(&s.stream_method)?))
    }

    /// Unlock `s` with the empty password, then `password` (as user, then
    /// as owner password; encoded every way a reader may have).
    fn unlock(s: &Security, password: Option<&str>) -> Result<Handler, EncryptError> {
        let (strings, streams) = Self::methods(s)?;
        let mut candidates: Vec<Vec<u8>> = vec![Vec::new()];
        if let Some(pw) = password.filter(|p| !p.is_empty()) {
            candidates.push(pw.as_bytes().to_vec());
            if s.revision >= 5 {
                if let Ok(p) = prepare_password(pw) {
                    candidates.push(p);
                }
            } else if let Ok(p) = legacy_password(pw, Some(LegacyPasswordEncoding::PdfDoc)) {
                candidates.push(p);
            }
        }
        // A password that opens the file as owner wins over the empty user
        // password (the owner password is what lifts the permissions).
        let mut found: Option<Handler> = None;
        for pw in candidates.iter().rev() {
            if let Some((key, owner)) = file_key(s, pw) {
                if owner {
                    return Ok(Handler { key, strings, streams, owner: true });
                }
                if found.is_none() {
                    found = Some(Handler { key, strings, streams, owner: false });
                }
            }
        }
        found.ok_or(EncryptError::WrongPassword)
    }
}

/// The file key `pw` unlocks, and whether it is the owner password.
fn file_key(s: &Security, pw: &[u8]) -> Option<(Vec<u8>, bool)> {
    let r = s.revision as u8;
    if r >= 5 {
        let (o, u) = (s.o.get(..48)?, s.u.get(..48)?);
        let pw = &pw[..pw.len().min(127)];
        let unwrap = |k: [u8; 32], wrapped: &[u8]| -> Option<Vec<u8>> {
            let w = wrapped.get(..32)?;
            if r == 5 && wrapped.is_empty() {
                return None;
            }
            cp::aes_cbc_decrypt(&k, &[0; 16], w, false)
        };
        if cp::hash_r56(pw, &o[32..40], Some(u), r)?[..] == o[..32] {
            let k = cp::hash_r56(pw, &o[40..48], Some(u), r)?;
            return Some((unwrap(k, &s.oe)?, true));
        }
        if cp::hash_r56(pw, &u[32..40], None, r)?[..] == u[..32] {
            let k = cp::hash_r56(pw, &u[40..48], None, r)?;
            return Some((unwrap(k, &s.ue)?, false));
        }
        return None;
    }
    let n = if r == 2 { 5 } else { s.key_len.clamp(5, 16) };
    let user = |upw: &[u8]| -> Option<Vec<u8>> {
        let key = key_r234(upw, &s.o, s.permissions, &s.id0, r, n, s.encrypt_metadata);
        let ok = match r {
            2 => s.u.len() >= 32 && cp::rc4(&key, &PAD)[..] == s.u[..32],
            3 | 4 => s.u.len() >= 16 && u_r34(&key, &s.id0)[..16] == s.u[..16],
            _ => false,
        };
        ok.then_some(key)
    };
    if let Some(k) = user(pw) {
        return Some((k, false));
    }
    // Algorithm 7: the owner password decrypts /O into the user password.
    let rc4_key = owner_rc4_key(pw, r, n);
    let mut data = s.o.get(..32)?.to_vec();
    if r == 2 {
        data = cp::rc4(&rc4_key, &data);
    } else {
        for i in (0..=19u8).rev() {
            let k: Vec<u8> = rc4_key.iter().map(|b| b ^ i).collect();
            data = cp::rc4(&k, &data);
        }
    }
    user(&data).map(|k| (k, true))
}

/// Algorithm 2: the file key of revisions 2 to 4.
fn key_r234(pw: &[u8], o: &[u8], p: u32, id0: &[u8], r: u8, n: usize, encrypt_metadata: bool) -> Vec<u8> {
    let mut m = padded(pw).to_vec();
    m.extend_from_slice(&o[..o.len().min(32)]);
    m.extend_from_slice(&p.to_le_bytes());
    m.extend_from_slice(id0);
    if r >= 4 && !encrypt_metadata {
        m.extend_from_slice(&[0xFF; 4]);
    }
    let mut h = cp::md5(&m);
    if r >= 3 {
        for _ in 0..50 {
            h = cp::md5(&h[..n]);
        }
    }
    h[..n].to_vec()
}

/// Algorithm 5: `/U` (its first 16 bytes) of revisions 3 and 4.
fn u_r34(key: &[u8], id0: &[u8]) -> Vec<u8> {
    let mut m = PAD.to_vec();
    m.extend_from_slice(id0);
    let mut x = cp::rc4(key, &cp::md5(&m));
    for i in 1..=19u8 {
        let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
        x = cp::rc4(&k, &x);
    }
    x
}

/// Algorithm 3, steps a to d: the RC4 key made from the owner password.
fn owner_rc4_key(owner: &[u8], r: u8, n: usize) -> Vec<u8> {
    let mut h = cp::md5(&padded(owner));
    if r >= 3 {
        for _ in 0..50 {
            h = cp::md5(&h[..n]);
        }
    }
    h[..n].to_vec()
}

// ------------------------------------------------------------- encryptor

/// Encrypts the objects of one new file.
pub(crate) struct Encryptor {
    key: Vec<u8>,
    strings: Method,
    streams: Method,
    revision: u8,
    encrypt_metadata: bool,
    /// The encryption dictionary, written as it is.
    dict: Vec<u8>,
    id0: Vec<u8>,
    id1: Vec<u8>,
    /// A password hayro-syntax opens the new file with (it passes the
    /// password on as UTF-8), if one is known.
    open_password: Option<String>,
}

impl fmt::Debug for Encryptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encryptor").field("revision", &self.revision).field("strings", &self.strings).finish_non_exhaustive()
    }
}

impl Drop for Encryptor {
    fn drop(&mut self) {
        // The key is not left behind in freed memory.
        for b in &mut self.key {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

impl Encryptor {
    /// New encryption with these settings: a random file identifier (and,
    /// for AES-256, a random file key and salts).
    pub(crate) fn new(e: &Encryption) -> Result<Self, EncryptError> {
        let (user, owner) = e.passwords()?;
        let p = e.permissions.to_p();
        let id0 = random::<16>()?.to_vec();
        let id1 = id0.clone();
        let meta = if e.encrypt_metadata { "" } else { " /EncryptMetadata false" };
        match e.algorithm {
            Algorithm::Aes256 => {
                let key = random::<32>()?;
                let salts = random::<32>()?;
                let (uvs, uks, ovs, oks) = (&salts[0..8], &salts[8..16], &salts[16..24], &salts[24..32]);
                let fail = || EncryptError::Unsupported("AES-256 key derivation failed".into());
                let mut u = cp::hash_r56(&user, uvs, None, 6).ok_or_else(fail)?.to_vec();
                u.extend_from_slice(uvs);
                u.extend_from_slice(uks);
                let mut ue = cp::aes_cbc_encrypt(&cp::hash_r56(&user, uks, None, 6).ok_or_else(fail)?, &[0; 16], &key).ok_or_else(fail)?;
                ue.truncate(32);
                let mut o = cp::hash_r56(&owner, ovs, Some(&u), 6).ok_or_else(fail)?.to_vec();
                o.extend_from_slice(ovs);
                o.extend_from_slice(oks);
                let mut oe =
                    cp::aes_cbc_encrypt(&cp::hash_r56(&owner, oks, Some(&u), 6).ok_or_else(fail)?, &[0; 16], &key).ok_or_else(fail)?;
                oe.truncate(32);
                let mut perms = [0u8; 16];
                perms[..4].copy_from_slice(&(p as u32).to_le_bytes());
                perms[4..8].copy_from_slice(&[0xFF; 4]);
                perms[8] = if e.encrypt_metadata { b'T' } else { b'F' };
                perms[9..12].copy_from_slice(b"adb");
                perms[12..].copy_from_slice(&random::<4>()?);
                let perms = cp::aes256_encrypt_block(&key, &perms).ok_or_else(fail)?;
                let dict = format!(
                    "<< /Filter /Standard /V 5 /R 6 /Length 256 /CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF /O <{}> /U <{}> /OE <{}> /UE <{}> /Perms <{}> /P {p}{meta} >>",
                    hex(&o),
                    hex(&u),
                    hex(&oe),
                    hex(&ue),
                    hex(&perms)
                );
                Ok(Self {
                    key: key.to_vec(),
                    strings: Method::Aes256,
                    streams: Method::Aes256,
                    revision: 6,
                    encrypt_metadata: e.encrypt_metadata,
                    dict: dict.into_bytes(),
                    id0,
                    id1,
                    open_password: String::from_utf8(user).ok(),
                })
            }
            Algorithm::Aes128 | Algorithm::Rc4_128 => {
                let r = e.algorithm.revision();
                // Algorithm 3: /O.
                let k = owner_rc4_key(&owner, r, 16);
                let mut o = cp::rc4(&k, &padded(&user));
                for i in 1..=19u8 {
                    let ki: Vec<u8> = k.iter().map(|b| b ^ i).collect();
                    o = cp::rc4(&ki, &o);
                }
                let key = key_r234(&user, &o, p as u32, &id0, r, 16, e.encrypt_metadata);
                // Algorithm 5: /U, 16 bytes and 16 arbitrary ones.
                let mut u = u_r34(&key, &id0);
                u.extend_from_slice(&random::<16>()?);
                let dict = if e.algorithm == Algorithm::Aes128 {
                    format!(
                        "<< /Filter /Standard /V 4 /R 4 /Length 128 /CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV2 /Length 16 >> >> /StmF /StdCF /StrF /StdCF /O <{}> /U <{}> /P {p}{meta} >>",
                        hex(&o),
                        hex(&u)
                    )
                } else {
                    format!("<< /Filter /Standard /V 2 /R 3 /Length 128 /O <{}> /U <{}> /P {p} >>", hex(&o), hex(&u))
                };
                let m = if e.algorithm == Algorithm::Aes128 { Method::Aes128 } else { Method::Rc4 };
                let open_password = (e.user_password.is_ascii() || e.legacy_encoding == Some(LegacyPasswordEncoding::Utf8))
                    .then(|| e.user_password.clone());
                Ok(Self {
                    key,
                    strings: m,
                    streams: m,
                    revision: r,
                    encrypt_metadata: e.encrypt_metadata,
                    dict: dict.into_bytes(),
                    id0,
                    id1,
                    open_password,
                })
            }
        }
    }

    /// The encryption of `doc` (opened with `password`, or none) again: the
    /// same dictionary, file key and first file identifier.
    pub(crate) fn keep(doc: &Doc, password: Option<&str>) -> Result<Self, EncryptError> {
        let s = crate::security::read(doc.pdf().data().as_ref())
            .ok_or_else(|| EncryptError::Unsupported("the encryption dictionary cannot be read".into()))?;
        let dict = s.dict.clone().ok_or_else(|| EncryptError::Unsupported("the encryption dictionary holds references".into()))?;
        let h = Handler::unlock(&s, password)?;
        if s.revision < 5 && s.id0.is_empty() {
            return Err(EncryptError::Unsupported("the file has no identifier".into()));
        }
        let mut id1 = random::<16>()?.to_vec();
        if s.id0.is_empty() {
            id1 = random::<16>()?.to_vec();
        }
        let id0 = if s.id0.is_empty() { id1.clone() } else { s.id0.clone() };
        Ok(Self {
            key: h.key.clone(),
            strings: h.strings,
            streams: h.streams,
            revision: s.revision as u8,
            encrypt_metadata: s.encrypt_metadata,
            dict,
            id0,
            id1,
            open_password: Some(password.unwrap_or("").to_owned()),
        })
    }

    pub(crate) fn open_password(&self) -> Option<&str> {
        self.open_password.as_deref()
    }

    /// Lowest PDF version (`1.x` as x, 2.0 as 20) the handler needs.
    pub(crate) fn min_version(&self) -> u32 {
        match self.revision {
            5 | 6 => 7,
            4 => 6,
            3 => 4,
            _ => 3,
        }
    }

    pub(crate) fn dict(&self) -> &[u8] {
        &self.dict
    }

    /// The trailer's `/ID` value.
    pub(crate) fn id(&self) -> String {
        format!("[<{}> <{}>]", hex(&self.id0), hex(&self.id1))
    }

    pub(crate) fn encrypts_metadata(&self) -> bool {
        self.encrypt_metadata
    }

    fn object_key(&self, num: u32, aes: bool) -> Vec<u8> {
        let mut k = self.key.clone();
        k.extend_from_slice(&num.to_le_bytes()[..3]);
        k.extend_from_slice(&[0, 0]);
        if aes {
            k.extend_from_slice(b"sAlT");
        }
        let h = cp::md5(&k);
        h[..(self.key.len() + 5).min(16)].to_vec()
    }

    fn apply(&self, m: Method, num: u32, data: &[u8]) -> Vec<u8> {
        match m {
            Method::Identity => data.to_vec(),
            Method::Rc4 => cp::rc4(&self.object_key(num, false), data),
            Method::Aes128 | Method::Aes256 => {
                let iv = match random::<16>() {
                    Ok(iv) => iv,
                    // Never written unencrypted: a fresh IV from a hash
                    // of the time and the data if the generator fails.
                    Err(_) => fallback_iv(num, data),
                };
                let key = if m == Method::Aes128 { self.object_key(num, true) } else { self.key.clone() };
                let mut out = iv.to_vec();
                out.extend_from_slice(&cp::aes_cbc_encrypt(&key, &iv, data).unwrap_or_default());
                out
            }
        }
    }

    /// A string of object `num`, encrypted.
    pub(crate) fn string(&self, num: u32, data: &[u8]) -> Vec<u8> {
        self.apply(self.strings, num, data)
    }

    /// The data of stream `num`, encrypted.
    pub(crate) fn stream(&self, num: u32, data: &[u8]) -> Vec<u8> {
        self.apply(self.streams, num, data)
    }

    /// Serialized object `num` (or a stream's dictionary) with its strings
    /// encrypted (written as hexadecimal strings). The `/Contents` string
    /// of a signature dictionary (one with `/ByteRange`) stays as it is.
    pub(crate) fn body(&self, num: u32, body: &[u8]) -> Vec<u8> {
        if !body.iter().any(|&c| c == b'(' || c == b'<') {
            return body.to_vec();
        }
        let signature = find(body, b"/ByteRange").is_some();
        let mut out = Vec::with_capacity(body.len() + body.len() / 4 + 32);
        let mut i = 0;
        let mut after_contents = false;
        while i < body.len() {
            let c = body[i];
            match c {
                b'(' => {
                    let (s, end) = literal(body, i);
                    if signature && after_contents {
                        out.extend_from_slice(&body[i..end]);
                    } else {
                        hex_string(&mut out, &self.string(num, &s));
                    }
                    i = end;
                    after_contents = false;
                }
                b'<' if body.get(i + 1) == Some(&b'<') => {
                    out.extend_from_slice(b"<<");
                    i += 2;
                    after_contents = false;
                }
                b'<' => {
                    let (s, end) = hexadecimal(body, i);
                    if signature && after_contents {
                        out.extend_from_slice(&body[i..end]);
                    } else {
                        hex_string(&mut out, &self.string(num, &s));
                    }
                    i = end;
                    after_contents = false;
                }
                b'/' => {
                    let start = i;
                    i += 1;
                    while i < body.len() && is_regular(body[i]) {
                        i += 1;
                    }
                    after_contents = &body[start..i] == b"/Contents";
                    out.extend_from_slice(&body[start..i]);
                }
                b'%' => {
                    while i < body.len() && body[i] != b'\n' && body[i] != b'\r' {
                        out.push(body[i]);
                        i += 1;
                    }
                }
                c if is_white(c) => {
                    out.push(c);
                    i += 1;
                }
                _ => {
                    out.push(c);
                    i += 1;
                    after_contents = false;
                }
            }
        }
        out
    }
}

/// Whether serialized dictionary `dict` has the entry `key value` (both
/// names, as `/Type /Metadata`).
pub(crate) fn find_name_pair(dict: &[u8], key: &[u8], value: &[u8]) -> bool {
    let mut from = 0;
    while let Some(p) = find(&dict[from..], key) {
        let mut i = from + p + key.len();
        from = i;
        if dict.get(i).is_some_and(|&c| is_regular(c)) {
            continue;
        }
        while dict.get(i).is_some_and(|&c| is_white(c)) {
            i += 1;
        }
        if dict[i..].starts_with(value) && !dict.get(i + value.len()).is_some_and(|&c| is_regular(c)) {
            return true;
        }
    }
    false
}

/// `dict` (serialized, its /Length last of all lengths) with /Length `n`.
pub(crate) fn set_length(dict: &[u8], n: usize) -> Vec<u8> {
    let Some(at) = (0..dict.len().saturating_sub(6))
        .rev()
        .find(|&i| dict[i..].starts_with(b"/Length") && !dict.get(i + 7).is_some_and(|&c| is_regular(c)))
    else {
        return dict.to_vec();
    };
    let mut i = at + 7;
    while dict.get(i).is_some_and(|&c| is_white(c)) {
        i += 1;
    }
    let start = i;
    while dict.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    if start == i {
        return dict.to_vec();
    }
    let mut out = dict[..start].to_vec();
    let _ = write!(out, "{n}");
    out.extend_from_slice(&dict[i..]);
    out
}

fn fallback_iv(num: u32, data: &[u8]) -> [u8; 16] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut seed = Vec::new();
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let _ = write!(seed, "{t}-{}-{num}-{}", N.fetch_add(1, Ordering::Relaxed), std::process::id());
    seed.extend_from_slice(&data[..data.len().min(64)]);
    cp::md5(&seed)
}

fn is_white(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | b'\x0C' | b'\0')
}

fn is_regular(c: u8) -> bool {
    !is_white(c) && !b"()<>[]{}/%".contains(&c)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub(crate) fn hex_string(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'<');
    for b in s {
        let _ = write!(out, "{b:02X}");
    }
    out.push(b'>');
}

/// The literal string starting at `b[at]` (`(`): its bytes and the offset
/// after its `)`.
fn literal(b: &[u8], at: usize) -> (Vec<u8>, usize) {
    let mut s = Vec::new();
    let mut depth = 0usize;
    let mut i = at + 1;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\\' => {
                i += 1;
                let Some(&e) = b.get(i) else { break };
                match e {
                    b'n' => s.push(b'\n'),
                    b'r' => s.push(b'\r'),
                    b't' => s.push(b'\t'),
                    b'b' => s.push(8),
                    b'f' => s.push(12),
                    b'0'..=b'7' => {
                        let mut v: u32 = 0;
                        let mut k = 0;
                        while k < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                            v = v * 8 + u32::from(b[i] - b'0');
                            i += 1;
                            k += 1;
                        }
                        s.push(v as u8);
                        continue;
                    }
                    b'\r' => {
                        if b.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    b'\n' => {}
                    other => s.push(other),
                }
                i += 1;
            }
            b'(' => {
                depth += 1;
                s.push(c);
                i += 1;
            }
            b')' => {
                if depth == 0 {
                    return (s, i + 1);
                }
                depth -= 1;
                s.push(c);
                i += 1;
            }
            b'\r' => {
                s.push(b'\n');
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                i += 1;
            }
            _ => {
                s.push(c);
                i += 1;
            }
        }
    }
    (s, b.len())
}

/// The hexadecimal string starting at `b[at]` (`<`).
fn hexadecimal(b: &[u8], at: usize) -> (Vec<u8>, usize) {
    let mut s = Vec::new();
    let mut half: Option<u8> = None;
    let mut i = at + 1;
    while i < b.len() {
        let c = b[i];
        i += 1;
        let v = match c {
            b'>' => break,
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => continue,
        };
        match half.take() {
            Some(h) => s.push(h << 4 | v),
            None => half = Some(v),
        }
    }
    if let Some(h) = half {
        s.push(h << 4);
    }
    (s, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_bits() {
        assert_eq!(Permissions::ALL.to_p(), -4);
        assert_eq!(Permissions::NONE.to_p() as u32, 0xFFFF_F0C0);
        let p = Permissions { print: true, print_high_quality: false, ..Permissions::NONE };
        assert_eq!(p.to_p() as u32, 0xFFFF_F0C4);
        for bits in [Permissions::ALL, Permissions::NONE, p] {
            assert_eq!(Permissions::from_p(bits.to_p() as u32), bits);
        }
    }

    #[test]
    fn passwords_are_prepared() {
        assert_eq!(prepare_password("abc").unwrap(), b"abc");
        // NFKC: a ligature, full-width letters; a no-break space; soft hyphen.
        assert_eq!(prepare_password("\u{FB01}x\u{FF21}").unwrap(), "fixA".as_bytes());
        assert_eq!(prepare_password("a\u{00A0}b\u{00AD}c").unwrap(), b"a bc");
        assert_eq!(prepare_password("Čakovec").unwrap(), "Čakovec".as_bytes());
        // Decomposed input composes.
        assert_eq!(prepare_password("C\u{030C}").unwrap(), "Č".as_bytes());
        assert_eq!(prepare_password("a\u{0007}"), Err(EncryptError::ProhibitedCharacter('\u{7}')));
        assert_eq!(prepare_password("\u{E000}"), Err(EncryptError::ProhibitedCharacter('\u{E000}')));
        assert_eq!(prepare_password(&"x".repeat(200)).unwrap().len(), 127);
        assert_eq!(legacy_password("Šuma", None), Err(EncryptError::LegacyNonAscii));
        assert_eq!(legacy_password("Šuma€", Some(LegacyPasswordEncoding::PdfDoc)).unwrap(), b"\x97uma\xA0");
        assert_eq!(legacy_password("Čuma", Some(LegacyPasswordEncoding::PdfDoc)), Err(EncryptError::NotEncodable('Č')));
    }

    #[test]
    fn settings_are_checked() {
        let mut e = Encryption::new(Algorithm::Aes256, "u", "");
        assert!(e.check().is_ok());
        e.permissions.copy = false;
        assert_eq!(e.check(), Err(EncryptError::OwnerPasswordNeeded));
        e.owner_password = "u".into();
        assert_eq!(e.check(), Err(EncryptError::SamePasswords));
        e.owner_password = "o".into();
        assert!(e.check().is_ok());
    }

    #[test]
    fn strings_in_bodies_are_found() {
        let (s, end) = literal(b"(a\\(b\\)c (n) \\101\\\nz\r\n)x", 0);
        assert_eq!(s, b"a(b)c (n) Az\n");
        assert_eq!(end, 23);
        let (s, end) = hexadecimal(b"<48 65 6c6>", 0);
        assert_eq!(s, b"Hel`");
        assert_eq!(end, 11);
    }

    #[test]
    fn handlers_written_here_unlock_again() {
        for alg in [Algorithm::Aes256, Algorithm::Aes128, Algorithm::Rc4_128] {
            let mut e = Encryption::new(alg, "user", "owner");
            e.permissions.modify = false;
            let enc = Encryptor::new(&e).unwrap();
            let data = format!(
                "xref
trailer
<< /Size 1 /ID [<{}> <{}>] /Encrypt {} >>
startxref
0
%%EOF
",
                hex(&enc.id0),
                hex(&enc.id1),
                String::from_utf8_lossy(enc.dict())
            );
            let sec = crate::security::read(data.as_bytes()).unwrap();
            assert!(sec.dict.is_some());
            assert_eq!(sec.revision, i64::from(alg.revision()));
            let user = Handler::unlock(&sec, Some("user")).unwrap();
            let owner = Handler::unlock(&sec, Some("owner")).unwrap();
            assert!(!user.owner && owner.owner, "{alg:?}");
            assert_eq!(user.key, enc.key);
            assert_eq!(owner.key, enc.key);
            assert!(Handler::unlock(&sec, Some("wrong")).is_err());
            assert_eq!(sec.is_user_password(b"user"), Some(true), "{alg:?}");
            assert_eq!(sec.is_user_password(b"owner"), Some(false), "{alg:?}");
        }
    }
}
