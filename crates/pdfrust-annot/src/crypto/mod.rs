//! Encrypting the objects of an incremental update with the document's own
//! standard security handler (RC4 40-128 bit, AES-128, AES-256; PDF 32000
//! 7.6), so changes to an encrypted document can be saved.
//!
//! The key derivation follows hayro-syntax's (which decrypts the file for
//! reading; it does not expose its keys, so they are derived again here
//! from the encryption dictionary and the password). The block ciphers and
//! hashes are copies of hayro-syntax's (from pdf.js). As there: these are
//! for reading and amending documents that are already encrypted, not an
//! audited implementation for protecting new ones.

mod aes;
mod md5;
mod rc4;
mod sha256;
mod sha384;
mod sha512;

use std::sync::atomic::{AtomicU64, Ordering};

use aes::{AES128Cipher, AES256Cipher};
use rc4::Rc4;

use crate::obj::{Dict, Id, Obj};

const PASSWORD_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68,
    0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Permission bits of `/P` (PDF 32000 Table 22).
pub mod perm {
    pub const PRINT: u32 = 1 << 2;
    pub const MODIFY: u32 = 1 << 3;
    pub const COPY: u32 = 1 << 4;
    /// Add or change annotations, fill in form fields.
    pub const ANNOTATE: u32 = 1 << 5;
    /// Fill in form fields (even without `ANNOTATE`), revision 3 and later.
    pub const FILL_FORMS: u32 = 1 << 8;
    pub const ASSEMBLE: u32 = 1 << 10;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Identity,
    Rc4,
    Aes128,
    Aes256,
}

/// Why the document's security handler cannot be used for writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityError {
    /// Not the standard handler, or a version this does not know.
    Unsupported(String),
    /// The password given (or the empty one) opens neither as user nor as
    /// owner password.
    Password,
    Invalid,
}

impl std::fmt::Display for SecurityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecurityError::Unsupported(s) => write!(f, "its encryption ({s}) is not supported for saving"),
            SecurityError::Password => write!(f, "the password it was opened with is needed to save changes"),
            SecurityError::Invalid => write!(f, "its encryption dictionary is damaged"),
        }
    }
}

/// The document's security handler, ready to encrypt.
#[derive(Debug, Clone)]
pub struct Security {
    key: Vec<u8>,
    strings: Method,
    streams: Method,
    /// `/P`, as an unsigned 32-bit value.
    pub permissions: u32,
    /// Opened with the owner password: every permission.
    pub owner: bool,
    pub revision: u8,
    encrypt_metadata: bool,
}

fn int(d: &Dict, k: &str) -> Option<i64> {
    d.get(k).and_then(Obj::as_f64).map(|v| v as i64)
}

fn bytes<'a>(d: &'a Dict, k: &str) -> Option<&'a [u8]> {
    match d.get(k)? {
        Obj::Str(s) => Some(s),
        _ => None,
    }
}

fn method_of(name: &[u8]) -> Option<Method> {
    match name {
        b"None" | b"Identity" => Some(Method::Identity),
        b"V2" => Some(Method::Rc4),
        b"AESV2" => Some(Method::Aes128),
        b"AESV3" => Some(Method::Aes256),
        _ => None,
    }
}

impl Security {
    /// The handler of encryption dictionary `dict` (as written in the file,
    /// strings undecrypted) for a document whose `/ID` starts with `id0`,
    /// unlocked with `password` (user or owner; empty for documents that
    /// open without one).
    pub fn new(dict: &Dict, id0: &[u8], password: &[u8]) -> Result<Self, SecurityError> {
        let filter = dict.name("Filter").unwrap_or_default();
        if filter != b"Standard" {
            return Err(SecurityError::Unsupported(format!("security handler {}", String::from_utf8_lossy(filter))));
        }
        let v = int(dict, "V").unwrap_or(0);
        let r = int(dict, "R").ok_or(SecurityError::Invalid)? as u8;
        let length_bits = match v {
            1 => 40,
            2 => int(dict, "Length").unwrap_or(40),
            4 => int(dict, "Length").unwrap_or(128),
            5 => 256,
            _ => return Err(SecurityError::Unsupported(format!("version {v}"))),
        };
        let byte_length = (length_bits / 8).clamp(5, 32) as usize;
        let encrypt_metadata = !matches!(dict.get("EncryptMetadata"), Some(Obj::Bool(false)));
        let (strings, streams) = match v {
            1 | 2 => (Method::Rc4, Method::Rc4),
            _ => {
                let cf = match dict.get("CF") {
                    Some(Obj::Dict(cf)) => cf.clone(),
                    _ => Dict::new(),
                };
                let lookup = |key: &str| -> Result<Method, SecurityError> {
                    let Some(name) = dict.name(key) else { return Ok(Method::Identity) };
                    if name == b"Identity" {
                        return Ok(Method::Identity);
                    }
                    let Some(Obj::Dict(f)) = cf.get(std::str::from_utf8(name).unwrap_or("")) else { return Err(SecurityError::Invalid) };
                    let cfm = f.name("CFM").unwrap_or(b"None");
                    method_of(cfm).ok_or_else(|| SecurityError::Unsupported(format!("crypt filter {}", String::from_utf8_lossy(cfm))))
                };
                (lookup("StrF")?, lookup("StmF")?)
            }
        };
        let o = bytes(dict, "O").ok_or(SecurityError::Invalid)?;
        let u = bytes(dict, "U").ok_or(SecurityError::Invalid)?;
        let p = int(dict, "P").ok_or(SecurityError::Invalid)? as i32 as u32;
        let (mut key, owner) = if r <= 4 {
            let user = |pw: &[u8]| -> Result<Vec<u8>, SecurityError> {
                let key = key_rev234(pw, encrypt_metadata, r, byte_length, o, p, id0);
                let check = match r {
                    2 => user_hash_rev2(&key),
                    3 | 4 => user_hash_rev34(&key, id0),
                    _ => return Err(SecurityError::Unsupported(format!("revision {r}"))),
                };
                let n = if r == 2 { 32 } else { 16 };
                if check.get(..n) == u.get(..n) {
                    Ok(key)
                } else {
                    Err(SecurityError::Password)
                }
            };
            match user(password) {
                Ok(k) => (k, false),
                Err(SecurityError::Password) => {
                    // The owner password gives the user password (Algorithm 7).
                    let up = user_password_from_owner(password, r, byte_length, o);
                    (user(&up)?, true)
                }
                Err(e) => return Err(e),
            }
        } else {
            key_rev56(dict, r, password, o, u)?
        };
        if v == 4 && key.len() < 16 {
            key.resize(16, 0);
        }
        Ok(Security { key, strings, streams, permissions: p, owner, revision: r, encrypt_metadata })
    }

    /// Whether `bit` (see [`perm`]) is granted.
    pub fn allows(&self, bit: u32) -> bool {
        self.owner || self.permissions & bit != 0
    }

    /// Form fields may be filled in (`ANNOTATE`, or `FILL_FORMS` from
    /// revision 3 on).
    pub fn allows_form_filling(&self) -> bool {
        self.allows(perm::ANNOTATE) || (self.revision >= 3 && self.allows(perm::FILL_FORMS))
    }

    fn object_key(&self, id: Id, aes: bool) -> Vec<u8> {
        let mut k = self.key.clone();
        k.extend_from_slice(&id.0.to_le_bytes()[..3]);
        k.extend_from_slice(&(id.1 as u32).to_le_bytes()[..2]);
        if aes {
            k.extend_from_slice(b"sAlT");
        }
        let h = md5::calculate(&k);
        h[..(self.key.len() + 5).min(16)].to_vec()
    }

    fn apply(&self, method: Method, id: Id, data: &[u8]) -> Vec<u8> {
        match method {
            Method::Identity => data.to_vec(),
            Method::Rc4 => Rc4::new(&self.object_key(id, false)).encrypt(data),
            Method::Aes128 => {
                let iv = fresh_iv(id, data);
                let Some(c) = AES128Cipher::new(&self.object_key(id, true)) else { return data.to_vec() };
                [iv.to_vec(), c.encrypt_cbc(data, &iv)].concat()
            }
            Method::Aes256 => {
                let iv = fresh_iv(id, data);
                let Some(c) = AES256Cipher::new(&self.key) else { return data.to_vec() };
                [iv.to_vec(), c.encrypt_cbc(data, &iv)].concat()
            }
        }
    }

    /// Decrypt (the inverse of [`Security::encrypt_obj`] for one string or
    /// stream; for tests).
    #[allow(dead_code)]
    pub fn decrypt(&self, id: Id, data: &[u8], stream: bool) -> Option<Vec<u8>> {
        let method = if stream { self.streams } else { self.strings };
        match method {
            Method::Identity => Some(data.to_vec()),
            Method::Rc4 => Some(Rc4::new(&self.object_key(id, false)).decrypt(data)),
            Method::Aes128 | Method::Aes256 => {
                let (iv, rest) = (data.get(..16)?, data.get(16..)?);
                let iv: [u8; 16] = iv.try_into().ok()?;
                if method == Method::Aes128 {
                    Some(AES128Cipher::new(&self.object_key(id, true))?.decrypt_cbc(rest, &iv, true))
                } else {
                    Some(AES256Cipher::new(&self.key)?.decrypt_cbc(rest, &iv, true))
                }
            }
        }
    }

    /// String `s` of indirect object `id`, encrypted (for writers with an
    /// object model of their own).
    pub fn encrypt_string(&self, id: Id, s: &[u8]) -> Vec<u8> {
        self.apply(self.strings, id, s)
    }

    /// The data of stream `id` (as written, after its filters), encrypted;
    /// `metadata`: a `/Type /Metadata` stream, left as it is when the
    /// handler does not encrypt metadata.
    pub fn encrypt_stream(&self, id: Id, data: &[u8], metadata: bool) -> Vec<u8> {
        if metadata && !self.encrypt_metadata { data.to_vec() } else { self.apply(self.streams, id, data) }
    }

    /// `o` (indirect object `id`) with its strings and stream data
    /// encrypted.
    pub fn encrypt_obj(&self, id: Id, o: &Obj) -> Obj {
        match o {
            Obj::Str(s) => Obj::Str(self.apply(self.strings, id, s)),
            Obj::Array(a) => Obj::Array(a.iter().map(|v| self.encrypt_obj(id, v)).collect()),
            Obj::Dict(d) => Obj::Dict(self.encrypt_dict(id, d)),
            Obj::Stream(d, data) => {
                let metadata = d.name("Type") == Some(b"Metadata");
                let data = if metadata && !self.encrypt_metadata { data.clone() } else { self.apply(self.streams, id, data) };
                Obj::Stream(self.encrypt_dict(id, d), data)
            }
            o => o.clone(),
        }
    }

    fn encrypt_dict(&self, id: Id, d: &Dict) -> Dict {
        Dict(d.0.iter().map(|(k, v)| (k.clone(), self.encrypt_obj(id, v))).collect())
    }
}

/// 16 bytes that differ for every string (the AES initialization vector).
fn fresh_iv(id: Id, data: &[u8]) -> [u8; 16] {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut seed = Vec::with_capacity(64);
    seed.extend_from_slice(&t.to_le_bytes());
    seed.extend_from_slice(&n.to_le_bytes());
    seed.extend_from_slice(&id.0.to_le_bytes());
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    seed.extend_from_slice(&data[..data.len().min(32)]);
    md5::calculate(&seed)
}

fn pad_password(pw: &[u8]) -> [u8; 32] {
    let mut p = [0u8; 32];
    let n = pw.len().min(32);
    p[..n].copy_from_slice(&pw[..n]);
    p[n..].copy_from_slice(&PASSWORD_PADDING[..32 - n]);
    p
}

/// Algorithm 2: the file key (revisions 2-4).
fn key_rev234(pw: &[u8], encrypt_metadata: bool, r: u8, n: usize, o: &[u8], p: u32, id0: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(32 + o.len() + 4 + id0.len() + 4);
    input.extend_from_slice(&pad_password(pw));
    input.extend_from_slice(o);
    input.extend_from_slice(&p.to_le_bytes());
    input.extend_from_slice(id0);
    if !encrypt_metadata && r >= 4 {
        input.extend_from_slice(&[0xff; 4]);
    }
    let mut h = md5::calculate(&input);
    let n = if r == 2 { 5 } else { n.min(16) };
    if r >= 3 {
        for _ in 0..50 {
            h = md5::calculate(&h[..n]);
        }
    }
    h[..n].to_vec()
}

/// Algorithm 4: `/U` for revision 2.
fn user_hash_rev2(key: &[u8]) -> Vec<u8> {
    Rc4::new(key).encrypt(&PASSWORD_PADDING)
}

/// Algorithm 5: `/U` (its first 16 bytes) for revisions 3 and 4.
fn user_hash_rev34(key: &[u8], id0: &[u8]) -> Vec<u8> {
    let mut input = PASSWORD_PADDING.to_vec();
    input.extend_from_slice(id0);
    let h = md5::calculate(&input);
    let mut e = Rc4::new(key).encrypt(&h);
    for i in 1..=19u8 {
        let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
        e = Rc4::new(&k).encrypt(&e);
    }
    e
}

/// Algorithm 7 (steps a, b): the padded user password the owner password
/// of a revision 2-4 handler unlocks.
fn user_password_from_owner(owner: &[u8], r: u8, n: usize, o: &[u8]) -> Vec<u8> {
    let mut h = md5::calculate(&pad_password(owner));
    let len = if r == 2 { 5 } else { n.min(16) };
    if r >= 3 {
        for _ in 0..50 {
            h = md5::calculate(&h[..len]);
        }
    }
    let key = &h[..len];
    if r == 2 {
        return Rc4::new(key).decrypt(o);
    }
    let mut data = o.to_vec();
    for i in (0..=19u8).rev() {
        let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
        data = Rc4::new(&k).decrypt(&data);
    }
    data
}

/// Algorithm 2.B: the hash of revision 6 (revision 5: plain SHA-256).
fn hash_rev56(pw: &[u8], salt: &[u8], u: Option<&[u8]>, r: u8) -> Option<[u8; 32]> {
    let mut input = pw.to_vec();
    input.extend_from_slice(salt);
    if let Some(u) = u {
        input.extend_from_slice(u);
    }
    let first = sha256::calculate(&input);
    if r == 5 {
        return Some(first);
    }
    let mut k = first.to_vec();
    let mut round: u32 = 0;
    loop {
        let mut one = pw.to_vec();
        one.extend_from_slice(&k);
        if let Some(u) = u {
            one.extend_from_slice(u);
        }
        let k1 = one.repeat(64);
        let aes = AES128Cipher::new(&k[..16])?;
        let iv: [u8; 16] = k[16..32].try_into().ok()?;
        let mut e = aes.encrypt_cbc(&k1, &iv);
        e.truncate(k1.len());
        let m = u128::from_be_bytes(e[..16].try_into().ok()?) % 3;
        k = match m {
            0 => sha256::calculate(&e).to_vec(),
            1 => sha384::calculate(&e).to_vec(),
            _ => sha512::calculate(&e).to_vec(),
        };
        round += 1;
        if round > 63 && (*e.last()? as u32) <= round - 32 {
            break;
        }
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&k[..32]);
    Some(out)
}

/// Algorithm 2.A: the file key (revisions 5 and 6), and whether the
/// password is the owner password.
fn key_rev56(dict: &Dict, r: u8, pw: &[u8], o: &[u8], u: &[u8]) -> Result<(Vec<u8>, bool), SecurityError> {
    let pw = &pw[..pw.len().min(127)];
    let (o, u) = (o.get(..48).ok_or(SecurityError::Invalid)?, u.get(..48).ok_or(SecurityError::Invalid)?);
    let zero = [0u8; 16];
    let unwrap = |key: [u8; 32], wrapped: &str| -> Result<Vec<u8>, SecurityError> {
        let w = bytes(dict, wrapped).filter(|w| w.len() == 32).ok_or(SecurityError::Invalid)?;
        Ok(AES256Cipher::new(&key).ok_or(SecurityError::Invalid)?.decrypt_cbc(w, &zero, false))
    };
    if hash_rev56(pw, &o[32..40], Some(u), r).ok_or(SecurityError::Invalid)? == o[..32] {
        let k = hash_rev56(pw, &o[40..48], Some(u), r).ok_or(SecurityError::Invalid)?;
        return Ok((unwrap(k, "OE")?, true));
    }
    if hash_rev56(pw, &u[32..40], None, r).ok_or(SecurityError::Invalid)? == u[..32] {
        let k = hash_rev56(pw, &u[40..48], None, r).ok_or(SecurityError::Invalid)?;
        return Ok((unwrap(k, "UE")?, false));
    }
    Err(SecurityError::Password)
}

/// The ciphers, hashes and the revision 6 password hash of this module, for
/// other crates that write encrypted files (pdfrust-edit encrypts whole
/// documents with them, so that the workspace has one copy of each). Thin
/// wrappers; nothing here keeps keys around.
pub mod primitives {
    pub fn md5(data: &[u8]) -> [u8; 16] {
        super::md5::calculate(data)
    }

    pub fn sha256(data: &[u8]) -> [u8; 32] {
        super::sha256::calculate(data)
    }

    pub fn sha384(data: &[u8]) -> [u8; 48] {
        super::sha384::calculate(data)
    }

    pub fn sha512(data: &[u8]) -> [u8; 64] {
        super::sha512::calculate(data)
    }

    /// RC4 of `data` with `key` (encrypting and decrypting are the same).
    pub fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
        if key.is_empty() {
            return data.to_vec();
        }
        super::Rc4::new(key).encrypt(data)
    }

    /// AES-CBC with PKCS#7 padding: `key` of 16 (AES-128) or 32 bytes
    /// (AES-256); `None` for another key length.
    pub fn aes_cbc_encrypt(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
        match key.len() {
            16 => Some(super::AES128Cipher::new(key)?.encrypt_cbc(data, iv)),
            32 => Some(super::AES256Cipher::new(key)?.encrypt_cbc(data, iv)),
            _ => None,
        }
    }

    /// AES-CBC decryption; `unpad` removes PKCS#7 padding.
    pub fn aes_cbc_decrypt(key: &[u8], iv: &[u8; 16], data: &[u8], unpad: bool) -> Option<Vec<u8>> {
        match key.len() {
            16 => Some(super::AES128Cipher::new(key)?.decrypt_cbc(data, iv, unpad)),
            32 => Some(super::AES256Cipher::new(key)?.decrypt_cbc(data, iv, unpad)),
            _ => None,
        }
    }

    /// One AES-256 block (ECB), as for `/Perms`.
    pub fn aes256_encrypt_block(key: &[u8; 32], block: &[u8; 16]) -> Option<[u8; 16]> {
        Some(super::AES256Cipher::new(key)?.encrypt_block(block))
    }

    pub fn aes256_decrypt_block(key: &[u8; 32], block: &[u8; 16]) -> Option<[u8; 16]> {
        Some(super::AES256Cipher::new(key)?.decrypt_block(block))
    }

    /// Algorithm 2.B of ISO 32000-2 (revision 6; revision 5: SHA-256 of
    /// password, salt and `u`): the hash of `password` (UTF-8, at most 127
    /// bytes) with an 8-byte `salt`, and the 48-byte `/U` value when
    /// computing or checking the owner hash.
    pub fn hash_r56(password: &[u8], salt: &[u8], u: Option<&[u8]>, revision: u8) -> Option<[u8; 32]> {
        super::hash_rev56(&password[..password.len().min(127)], salt, u, revision)
    }
}

/// Making encrypted test documents (the writer side of the algorithms
/// above, for tests in this crate).
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The encryption dictionary (and the handler) of an RC4 (`aes` false,
    /// revision 3) or AES-128 (revision 4) document with an empty user
    /// password, owner password `owner`, permissions `p`.
    pub fn standard_v2_v4(owner: &[u8], p: i32, id0: &[u8], aes: bool) -> (Dict, Security) {
        let r: u8 = if aes { 4 } else { 3 };
        // Algorithm 3: /O.
        let mut h = md5::calculate(&pad_password(owner));
        for _ in 0..50 {
            h = md5::calculate(&h[..16]);
        }
        let mut o = Rc4::new(&h[..16]).encrypt(&pad_password(b""));
        for i in 1..=19u8 {
            let k: Vec<u8> = h[..16].iter().map(|b| b ^ i).collect();
            o = Rc4::new(&k).encrypt(&o);
        }
        let key = key_rev234(b"", true, r, 16, &o, p as u32, id0);
        let mut u = user_hash_rev34(&key, id0);
        u.resize(32, 0);
        let mut d = Dict::new()
            .with("Filter", Obj::name("Standard"))
            .with("V", Obj::Int(if aes { 4 } else { 2 }))
            .with("R", Obj::Int(r as i64))
            .with("Length", Obj::Int(128))
            .with("O", Obj::Str(o))
            .with("U", Obj::Str(u))
            .with("P", Obj::Int(p as i64));
        if aes {
            d.set(
                "CF",
                Obj::Dict(Dict::new().with(
                    "StdCF",
                    Obj::Dict(Dict::new().with("CFM", Obj::name("AESV2")).with("Length", Obj::Int(16)).with("AuthEvent", Obj::name("DocOpen"))),
                )),
            );
            d.set("StmF", Obj::name("StdCF"));
            d.set("StrF", Obj::name("StdCF"));
        }
        let sec = Security::new(&d, id0, b"").expect("the empty user password opens it");
        (d, sec)
    }

    /// The same for AES-256 (revision 6), user password empty.
    pub fn standard_v5(owner: &[u8], p: i32) -> (Dict, Security) {
        let file_key: Vec<u8> = (0..32u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let (uvs, uks, ovs, oks) = ([1u8; 8], [2u8; 8], [3u8; 8], [4u8; 8]);
        let zero = [0u8; 16];
        let aes = |k: [u8; 32]| AES256Cipher::new(&k).unwrap();
        let mut u = hash_rev56(b"", &uvs, None, 6).unwrap().to_vec();
        u.extend_from_slice(&uvs);
        u.extend_from_slice(&uks);
        let mut ue = aes(hash_rev56(b"", &uks, None, 6).unwrap()).encrypt_cbc(&file_key, &zero);
        ue.truncate(32);
        let mut o = hash_rev56(owner, &ovs, Some(&u), 6).unwrap().to_vec();
        o.extend_from_slice(&ovs);
        o.extend_from_slice(&oks);
        let mut oe = aes(hash_rev56(owner, &oks, Some(&u), 6).unwrap()).encrypt_cbc(&file_key, &zero);
        oe.truncate(32);
        let mut perms = [0u8; 16];
        perms[..4].copy_from_slice(&(p as u32).to_le_bytes());
        perms[4..8].copy_from_slice(&[0xff; 4]);
        perms[8] = b'T';
        perms[9..12].copy_from_slice(b"adb");
        let perms = aes(file_key.clone().try_into().unwrap()).encrypt_block(&perms).to_vec();
        let d = Dict::new()
            .with("Filter", Obj::name("Standard"))
            .with("V", Obj::Int(5))
            .with("R", Obj::Int(6))
            .with("Length", Obj::Int(256))
            .with(
                "CF",
                Obj::Dict(Dict::new().with("StdCF", Obj::Dict(Dict::new().with("CFM", Obj::name("AESV3")).with("Length", Obj::Int(32))))),
            )
            .with("StmF", Obj::name("StdCF"))
            .with("StrF", Obj::name("StdCF"))
            .with("O", Obj::Str(o))
            .with("U", Obj::Str(u))
            .with("OE", Obj::Str(oe))
            .with("UE", Obj::Str(ue))
            .with("Perms", Obj::Str(perms))
            .with("P", Obj::Int(p as i64));
        let sec = Security::new(&d, b"", b"").expect("the empty user password opens it");
        assert_eq!(sec.key, file_key);
        (d, sec)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn keys_are_derived_for_user_and_owner_passwords() {
        let id0 = b"0123456789abcdef";
        for aes in [false, true] {
            let (d, user) = standard_v2_v4(b"owner", -3900, id0, aes);
            assert!(!user.owner);
            assert!(!user.allows(perm::MODIFY));
            let owner = Security::new(&d, id0, b"owner").unwrap();
            assert!(owner.owner && owner.allows(perm::MODIFY));
            assert_eq!(owner.key, user.key);
            assert_eq!(Security::new(&d, b"another id......", b"wrong"), Err(SecurityError::Password));
            let s = user.encrypt_obj((12, 0), &Obj::Str("Čakovec".as_bytes().to_vec()));
            let Obj::Str(enc) = s else { panic!() };
            assert_ne!(enc, "Čakovec".as_bytes());
            assert_eq!(user.decrypt((12, 0), &enc, false).unwrap(), "Čakovec".as_bytes());
            assert_ne!(user.decrypt((13, 0), &enc, false).unwrap(), "Čakovec".as_bytes(), "the key depends on the object");
        }
        let (d, user) = standard_v5(b"owner", -1);
        let owner = Security::new(&d, b"", b"owner").unwrap();
        assert!(owner.owner && !user.owner);
        assert_eq!(owner.key, user.key);
    }

    #[test]
    fn permissions() {
        // -3900 = 0xFFFFF0C4: print; no modify, no annotate, no fill.
        let (_, s) = standard_v2_v4(b"o", -3900 + 256, b"id", false);
        assert!(s.allows(perm::PRINT) && !s.allows(perm::ANNOTATE));
        assert!(s.allows_form_filling(), "bit 9 alone allows filling in forms");
        let (_, s) = standard_v2_v4(b"o", -3900, b"id", false);
        assert!(!s.allows_form_filling());
    }

    impl PartialEq for Security {
        fn eq(&self, o: &Self) -> bool {
            self.key == o.key
        }
    }
}
