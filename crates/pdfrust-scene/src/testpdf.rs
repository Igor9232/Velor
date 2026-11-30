//! Small PDFs written by hand, for tests and test data: a minimal object
//! writer that can also encrypt (standard security handler, revision 3,
//! RC4 with a 128-bit key), since no pure-Rust PDF writer at hand encrypts.
//!
//! Not used by the reader itself.

use std::fmt::Write as _;

/// A PDF value.
#[derive(Debug, Clone)]
pub enum V {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    /// A string (encrypted when the document is).
    Str(Vec<u8>),
    Ref(u32),
    Arr(Vec<V>),
    Dict(Vec<(String, V)>),
}

impl V {
    pub fn name(s: &str) -> V {
        V::Name(s.to_owned())
    }
    pub fn str(s: &str) -> V {
        V::Str(s.as_bytes().to_vec())
    }
    /// A text string in UTF-16BE (for titles outside ASCII).
    pub fn text(s: &str) -> V {
        let mut b = vec![0xFE, 0xFF];
        for u in s.encode_utf16() {
            b.extend_from_slice(&u.to_be_bytes());
        }
        V::Str(b)
    }
    pub fn dict(entries: &[(&str, V)]) -> V {
        V::Dict(entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }
    pub fn rect(r: [f64; 4]) -> V {
        V::Arr(r.iter().map(|&v| V::Real(v)).collect())
    }
}

enum Body {
    Value(V),
    Stream(Vec<(String, V)>, Vec<u8>),
}

struct Crypt {
    key: Vec<u8>,
    o: Vec<u8>,
    u: Vec<u8>,
    p: i32,
    id: Vec<u8>,
}

/// A PDF under construction.
#[derive(Default)]
pub struct Builder {
    objects: Vec<(u32, Body)>,
    crypt: Option<Crypt>,
}

const PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6,
    0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

fn pad(password: &[u8]) -> [u8; 32] {
    let mut out = PADDING;
    let n = password.len().min(32);
    out[..n].copy_from_slice(&password[..n]);
    out[n..].copy_from_slice(&PADDING[..32 - n]);
    out
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, id: u32, v: V) {
        self.objects.push((id, Body::Value(v)));
    }

    pub fn stream(&mut self, id: u32, dict: &[(&str, V)], data: &[u8]) {
        self.objects.push((id, Body::Stream(dict.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), data.to_vec())));
    }

    /// Encrypt the document: `user` opens it, `owner` too (and lifts the
    /// restrictions); `permissions` is the `/P` value.
    pub fn encrypt(&mut self, user: &str, owner: &str, permissions: i32) {
        let id: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let n = 16;
        // Algorithm 3: the O entry.
        let owner_pw = if owner.is_empty() { user } else { owner };
        let mut h = md5(&pad(owner_pw.as_bytes()));
        for _ in 0..50 {
            h = md5(&h[..n]);
        }
        let okey = h[..n].to_vec();
        let mut o = rc4(&okey, &pad(user.as_bytes()));
        for i in 1..=19u8 {
            let k: Vec<u8> = okey.iter().map(|b| b ^ i).collect();
            o = rc4(&k, &o);
        }
        // Algorithm 2: the file key.
        let mut input = pad(user.as_bytes()).to_vec();
        input.extend_from_slice(&o);
        input.extend_from_slice(&permissions.to_le_bytes());
        input.extend_from_slice(&id);
        let mut h = md5(&input);
        for _ in 0..50 {
            h = md5(&h[..n]);
        }
        let key = h[..n].to_vec();
        // Algorithm 5: the U entry.
        let mut input = PADDING.to_vec();
        input.extend_from_slice(&id);
        let mut u = rc4(&key, &md5(&input));
        for i in 1..=19u8 {
            let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
            u = rc4(&k, &u);
        }
        u.extend_from_slice(&[0u8; 16]);
        self.crypt = Some(Crypt { key, o, u, p: permissions, id });
    }

    fn object_key(&self, id: u32) -> Option<Vec<u8>> {
        let c = self.crypt.as_ref()?;
        let mut k = c.key.clone();
        k.extend_from_slice(&id.to_le_bytes()[..3]);
        k.extend_from_slice(&[0, 0]);
        let h = md5(&k);
        Some(h[..(c.key.len() + 5).min(16)].to_vec())
    }

    /// The file, with object `root` as the catalog.
    pub fn finish(&self, root: u32) -> Vec<u8> {
        let mut out: Vec<u8> = b"%PDF-1.6\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets: Vec<(u32, usize)> = Vec::new();
        let mut max_id = 0;
        for (id, body) in &self.objects {
            max_id = max_id.max(*id);
            offsets.push((*id, out.len()));
            let key = self.object_key(*id);
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            match body {
                Body::Value(v) => write_value(&mut out, v, key.as_deref()),
                Body::Stream(dict, data) => {
                    let data = match &key {
                        Some(k) => rc4(k, data),
                        None => data.clone(),
                    };
                    let mut d = dict.clone();
                    d.push(("Length".into(), V::Int(data.len() as i64)));
                    write_value(&mut out, &V::Dict(d), key.as_deref());
                    out.extend_from_slice(b"\nstream\n");
                    out.extend_from_slice(&data);
                    out.extend_from_slice(b"\nendstream");
                }
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let mut trailer = vec![("Root".to_string(), V::Ref(root))];
        if let Some(c) = &self.crypt {
            let enc = max_id + 1;
            max_id = enc;
            offsets.push((enc, out.len()));
            out.extend_from_slice(format!("{enc} 0 obj\n").as_bytes());
            let dict = V::dict(&[
                ("Filter", V::name("Standard")),
                ("V", V::Int(2)),
                ("R", V::Int(3)),
                ("Length", V::Int(128)),
                ("O", V::Str(c.o.clone())),
                ("U", V::Str(c.u.clone())),
                ("P", V::Int(c.p as i64)),
            ]);
            write_value(&mut out, &dict, None);
            out.extend_from_slice(b"\nendobj\n");
            trailer.push(("Encrypt".into(), V::Ref(enc)));
            trailer.push(("ID".into(), V::Arr(vec![V::Str(c.id.clone()), V::Str(c.id.clone())])));
        }
        offsets.sort();
        let xref_at = out.len();
        let mut x = String::new();
        let _ = writeln!(x, "xref\n0 {}", max_id + 1);
        x.push_str("0000000000 65535 f \n");
        let mut next = 1;
        for (id, off) in &offsets {
            while next < *id {
                x.push_str("0000000000 65535 f \n");
                next += 1;
            }
            let _ = writeln!(x, "{off:010} 00000 n ");
            next = id + 1;
        }
        out.extend_from_slice(x.as_bytes());
        trailer.push(("Size".into(), V::Int(max_id as i64 + 1)));
        out.extend_from_slice(b"trailer\n");
        write_value(&mut out, &V::Dict(trailer), None);
        out.extend_from_slice(format!("\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
        out
    }
}

fn write_value(out: &mut Vec<u8>, v: &V, key: Option<&[u8]>) {
    match v {
        V::Null => out.extend_from_slice(b"null"),
        V::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        V::Int(i) => out.extend_from_slice(i.to_string().as_bytes()),
        V::Real(r) => out.extend_from_slice(format!("{r:.4}").as_bytes()),
        V::Name(n) => {
            out.push(b'/');
            for &b in n.as_bytes() {
                if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                    out.push(b);
                } else {
                    out.extend_from_slice(format!("#{b:02X}").as_bytes());
                }
            }
        }
        V::Str(s) => {
            let data = match key {
                Some(k) => rc4(k, s),
                None => s.clone(),
            };
            out.push(b'<');
            for b in data {
                out.extend_from_slice(format!("{b:02X}").as_bytes());
            }
            out.push(b'>');
        }
        V::Ref(r) => out.extend_from_slice(format!("{r} 0 R").as_bytes()),
        V::Arr(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_value(out, item, key);
            }
            out.push(b']');
        }
        V::Dict(entries) => {
            out.extend_from_slice(b"<<");
            for (k, v) in entries {
                write_value(out, &V::Name(k.clone()), None);
                out.push(b' ');
                write_value(out, v, key);
                out.push(b' ');
            }
            out.extend_from_slice(b">>");
        }
    }
}

/// A simple document: `pages` pages of 400 x 600 pt, each with a heading
/// "Page N" in Helvetica and a grey bar; object ids: 1 catalog, 2 pages,
/// 10 + 2i page i, 11 + 2i its content, 5 the font. `catalog_extra` and
/// `page_extra(i)` add entries to the catalog and to the pages.
pub fn simple(pages: usize, catalog_extra: &[(&str, V)], mut page_extra: impl FnMut(usize) -> Vec<(String, V)>) -> Builder {
    let mut b = Builder::new();
    let mut cat = vec![("Type".to_string(), V::name("Catalog")), ("Pages".to_string(), V::Ref(2))];
    cat.extend(catalog_extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
    b.add(1, V::Dict(cat));
    let kids: Vec<V> = (0..pages).map(|i| V::Ref(10 + 2 * i as u32)).collect();
    b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(kids)), ("Count", V::Int(pages as i64))]));
    b.add(5, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
    for i in 0..pages {
        let id = 10 + 2 * i as u32;
        let mut d = vec![
            ("Type".to_string(), V::name("Page")),
            ("Parent".to_string(), V::Ref(2)),
            ("MediaBox".to_string(), V::rect([0.0, 0.0, 400.0, 600.0])),
            ("Contents".to_string(), V::Ref(id + 1)),
            ("Resources".to_string(), V::dict(&[("Font", V::dict(&[("F1", V::Ref(5))]))])),
        ];
        d.extend(page_extra(i));
        b.add(id, V::Dict(d));
        let content = format!("0.8 g 40 480 320 20 re f 0 g BT /F1 28 Tf 40 530 Td (Page {}) Tj ET", i + 1);
        b.stream(id + 1, &[], content.as_bytes());
    }
    b
}

// ------------------------------------------------------------------- MD5, RC4

pub(crate) fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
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

/// MD5 (RFC 1321).
pub(crate) fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4,
        11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: [u32; 64] = std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32);
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = input.to_vec();
    let bits = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let m: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap()));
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
    fn md5_and_rc4_match_their_references() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"The quick brown fox jumps over the lazy dog")), "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(hex(&md5(b"message digest")), "f96b697d7cb7938d525a2f31aaf161d0");
        // RFC 6229 / Wikipedia test vector.
        assert_eq!(hex(&rc4(b"Key", b"Plaintext")), "bbf316e8d940af0ad3");
    }
}
