//! What the writer needs to know about an encrypted input: its permissions
//! (`/P`) and whether the password given is the owner password.
//!
//! hayro-syntax decrypts transparently and does not expose the trailer, so
//! the trailer and the encryption dictionary are read here from the file
//! data (as written: their strings must not be decrypted).

use hayro_syntax::object::{Array, Dict, FromBytes, Name, Object, ObjectIdentifier};

/// The standard security handler's parameters, as far as they matter here.
#[derive(Debug, Clone, Default)]
pub(crate) struct Security {
    pub revision: i64,
    /// Key length in bytes.
    pub key_len: usize,
    pub permissions: u32,
    pub o: Vec<u8>,
    pub u: Vec<u8>,
    pub encrypt_metadata: bool,
    /// First element of the trailer's /ID.
    pub id0: Vec<u8>,
    /// `/Filter` (the security handler's name; "Standard" for the one this
    /// crate knows) and `/V`.
    pub filter: Vec<u8>,
    pub v: i64,
    /// Revisions 5 and 6: the wrapped file keys and the encrypted `/P`.
    pub oe: Vec<u8>,
    pub ue: Vec<u8>,
    #[allow(dead_code)]
    pub perms: Vec<u8>,
    /// The crypt filter methods of strings and streams (`/CFM` of `/StrF`
    /// and `/StmF`: "V2", "AESV2", "AESV3", "Identity"; "V2" for `/V` 1
    /// and 2). Empty when a filter is named that `/CF` does not define.
    pub string_method: Vec<u8>,
    pub stream_method: Vec<u8>,
    /// The encryption dictionary written out again (as in the file: its
    /// strings are never encrypted); `None` if it holds something that
    /// cannot be copied on its own (a reference).
    pub dict: Option<Vec<u8>>,
}

impl Security {
    /// `/P` allows inserting, deleting and turning pages: bit 4 (modify) or,
    /// from revision 3, bit 11 (assemble).
    pub fn allows_assembly(&self) -> bool {
        self.permissions & (1 << 3) != 0 || (self.revision >= 3 && self.permissions & (1 << 10) != 0)
    }

    /// Whether `password` is the user password (algorithms 2, 4 and 5 of
    /// ISO 32000-1; revisions 2 to 4). `None` for revisions this cannot check.
    pub fn is_user_password(&self, password: &[u8]) -> Option<bool> {
        if matches!(self.revision, 5 | 6) {
            // Algorithm 11 of ISO 32000-2: the user validation hash.
            let u = self.u.get(..48)?;
            let h = pdfrust_annot::crypto_primitives::hash_r56(password, &u[32..40], None, self.revision as u8)?;
            return Some(h[..] == u[..32]);
        }
        if !(2..=4).contains(&self.revision) || self.o.len() < 32 || self.u.len() < 16 {
            return None;
        }
        let n = if self.revision == 2 { 5 } else { self.key_len.clamp(5, 16) };
        let mut m = padded(password).to_vec();
        m.extend_from_slice(&self.o[..32]);
        m.extend_from_slice(&self.permissions.to_le_bytes());
        m.extend_from_slice(&self.id0);
        if self.revision >= 4 && !self.encrypt_metadata {
            m.extend_from_slice(&[0xFF; 4]);
        }
        let mut key = md5(&m);
        if self.revision >= 3 {
            for _ in 0..50 {
                key = md5(&key[..n]);
            }
        }
        let key = &key[..n];
        if self.revision == 2 {
            return Some(self.u.len() >= 32 && rc4(key, &PAD) == self.u[..32]);
        }
        let mut m = PAD.to_vec();
        m.extend_from_slice(&self.id0);
        let mut x = rc4(key, &md5(&m));
        for i in 1..=19u8 {
            let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
            x = rc4(&k, &x);
        }
        Some(x[..16] == self.u[..16])
    }
}

/// The encryption parameters of `data` (the last trailer's /Encrypt), if it
/// has any that can be read.
pub(crate) fn read(data: &[u8]) -> Option<Security> {
    let trailer_at = last_trailer(data)?;
    let trailer = Dict::from_bytes(&data[trailer_at..])?;
    let id0 = trailer
        .get::<Array<'_>>(b"ID")
        .and_then(|a| a.iter::<hayro_syntax::object::String<'_>>().next())
        .map(|s| s.as_bytes().to_vec())
        .unwrap_or_default();
    let owned;
    let enc: Dict<'_> = match trailer.get_ref(b"Encrypt") {
        Some(r) => {
            owned = raw_object(data, r.into())?;
            Dict::from_bytes(owned)?
        }
        None => trailer.get::<Dict<'_>>(b"Encrypt")?,
    };
    let int = |k: &[u8]| match enc.get::<Object<'_>>(k) {
        Some(Object::Number(n)) => Some(n.as_i64()),
        _ => None,
    };
    let bytes = |k: &[u8]| enc.get::<hayro_syntax::object::String<'_>>(k).map(|s| s.as_bytes().to_vec()).unwrap_or_default();
    let v = int(b"V").unwrap_or(0);
    let key_len = match v {
        1 => 5,
        _ => (int(b"Length").unwrap_or(if v >= 4 { 128 } else { 40 }) / 8).max(5) as usize,
    };
    let p = int(b"P").unwrap_or(-1);
    let method = |key: &[u8]| -> Vec<u8> {
        if v < 4 {
            return b"V2".to_vec();
        }
        let Some(name) = enc.get::<Name<'_>>(key) else { return b"Identity".to_vec() };
        if &*name == b"Identity" {
            return b"Identity".to_vec();
        }
        enc.get::<Dict<'_>>(b"CF")
            .and_then(|cf| cf.get::<Dict<'_>>(&*name))
            .map(|f| f.get::<Name<'_>>(b"CFM").map_or_else(|| b"None".to_vec(), |m| m.to_vec()))
            .unwrap_or_default()
    };
    let mut dict = Vec::new();
    let copyable = serialize(&mut dict, &Object::Dict(enc.clone()), 0);
    Some(Security {
        revision: int(b"R").unwrap_or(0),
        key_len,
        permissions: (p as i32) as u32,
        o: bytes(b"O"),
        u: bytes(b"U"),
        encrypt_metadata: enc.get::<bool>(b"EncryptMetadata").unwrap_or(true),
        id0,
        filter: enc.get::<Name<'_>>(b"Filter").map(|n| n.to_vec()).unwrap_or_default(),
        v,
        oe: bytes(b"OE"),
        ue: bytes(b"UE"),
        perms: bytes(b"Perms"),
        string_method: method(b"StrF"),
        stream_method: method(b"StmF"),
        dict: copyable.then_some(dict),
    })
}

/// `o` written as PDF (strings as they are); false if it holds a reference.
fn serialize(buf: &mut Vec<u8>, o: &Object<'_>, depth: u32) -> bool {
    use crate::writer::{name, number, string};
    if depth > 16 {
        return false;
    }
    match o {
        Object::Null(_) => buf.extend_from_slice(b"null"),
        Object::Boolean(b) => buf.extend_from_slice(if *b { b"true" } else { b"false" }),
        Object::Number(n) => number(buf, n),
        Object::String(s) => string(buf, s.as_bytes()),
        Object::Name(n) => name(buf, n),
        Object::Dict(d) => {
            buf.extend_from_slice(b"<<");
            for (k, v) in d.entries() {
                buf.push(b' ');
                name(buf, &k);
                buf.push(b' ');
                match v {
                    hayro_syntax::object::MaybeRef::NotRef(o) => {
                        if !serialize(buf, &o, depth + 1) {
                            return false;
                        }
                    }
                    hayro_syntax::object::MaybeRef::Ref(_) => return false,
                }
            }
            buf.extend_from_slice(b" >>");
        }
        Object::Array(a) => {
            buf.push(b'[');
            for (i, v) in a.raw_iter().enumerate() {
                if i > 0 {
                    buf.push(b' ');
                }
                match v {
                    hayro_syntax::object::MaybeRef::NotRef(o) => {
                        if !serialize(buf, &o, depth + 1) {
                            return false;
                        }
                    }
                    hayro_syntax::object::MaybeRef::Ref(_) => return false,
                }
            }
            buf.push(b']');
        }
        Object::Stream(_) => return false,
    }
    true
}

/// Offset of the dictionary of the last trailer (of a cross-reference table)
/// or of the last cross-reference stream.
fn last_trailer(data: &[u8]) -> Option<usize> {
    let pos = rfind(data, b"startxref")?;
    let digits: Vec<u8> =
        data[pos + 9..].iter().copied().skip_while(|b| b.is_ascii_whitespace()).take_while(|b| b.is_ascii_digit()).collect();
    let offset: usize = std::str::from_utf8(&digits).ok()?.parse().ok()?;
    let tail = data.get(offset..)?;
    if tail.starts_with(b"xref") {
        let t = find(tail, b"trailer")?;
        return Some(offset + t + 7 + skip_ws(&tail[t + 7..]));
    }
    // "N G obj << ... >> stream"
    let o = find(&tail[..tail.len().min(64)], b"obj")?;
    Some(offset + o + 3 + skip_ws(&tail[o + 3..]))
}

/// The bytes after `N G obj` of object `id`, read from the file as written
/// (its last definition).
fn raw_object(data: &[u8], id: ObjectIdentifier) -> Option<&[u8]> {
    let tag = format!("{} {} obj", id.obj_number, id.gen_number);
    let mut end = data.len();
    loop {
        let at = data[..end].windows(tag.len()).rposition(|w| w == tag.as_bytes())?;
        if at == 0 || !data[at - 1].is_ascii_digit() {
            let body = at + tag.len();
            return Some(&data[body + skip_ws(&data[body..])..]);
        }
        end = at;
    }
}

fn skip_ws(b: &[u8]) -> usize {
    b.iter().take_while(|c| c.is_ascii_whitespace()).count()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let start = hay.len().saturating_sub(64 << 10);
    hay[start..]
        .windows(needle.len())
        .rposition(|w| w == needle)
        .map(|p| p + start)
        .or_else(|| hay.windows(needle.len()).rposition(|w| w == needle))
}

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68,
    0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

fn padded(password: &[u8]) -> [u8; 32] {
    let mut p = PAD;
    let n = password.len().min(32);
    p[..n].copy_from_slice(&password[..n]);
    p[n..].copy_from_slice(&PAD[..32 - n]);
    p
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: [u32; 64] = std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32);
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((input.len() as u64) * 8).to_le_bytes());
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_right() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
        assert_eq!(hex(&md5(b"")), "D41D8CD98F00B204E9800998ECF8427E");
        assert_eq!(hex(&rc4(b"Key", b"Plaintext")), "BBF316E8D940AF0AD3");
        assert_eq!(padded(b"ab")[..4], [b'a', b'b', 0x28, 0xBF]);
    }

    #[test]
    fn permissions_bits() {
        let s = |revision, p: i64| Security { revision, permissions: (p as i32) as u32, ..Default::default() };
        assert!(s(3, -4).allows_assembly());
        // Modify (bit 4) and assemble (bit 11) both clear.
        assert!(!s(3, -4 & !(1 << 3) & !(1 << 10)).allows_assembly());
        // Assemble alone, from revision 3.
        assert!(s(3, -4 & !(1 << 3)).allows_assembly());
        assert!(!s(2, -4 & !(1 << 3)).allows_assembly());
    }
}
