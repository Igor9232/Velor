//! Deterministic input mutation, shared by the cargo-fuzz targets (as
//! extra structure-aware seeds) and the always-on mutation tests in
//! `crates/*/tests/fuzz_*.rs`.
//!
//! No dependencies: a xorshift64* generator, byte-level mutators (bit flips,
//! truncation, deletion, duplication, splicing), token-level mutators that
//! know a little about PDF (dictionary tokens, numbers after length-like
//! keys, nesting) and DER (tag / length tampering).
//!
//! Everything is a pure function of the seed: a failing case is reproduced
//! from the `(seed, iteration)` pair the harness prints.

#![allow(dead_code)]

/// xorshift64* (Vigna). Never seeded with 0.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // splitmix64 of the seed, so that neighbouring seeds diverge at once.
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        Rng(if z == 0 { 0x2545_F491_4F6C_DD1D } else { z })
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `0..n` (`n > 0`; 0 for `n == 0`).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, num: u32, den: u32) -> bool {
        (self.next_u64() % den as u64) < num as u64
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }
}

/// FNV-1a, to turn a test name into a seed component.
pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// PDF syntax and content-stream tokens (the same list as
/// `fuzz/dict/pdf.dict` for libFuzzer).
pub const PDF_TOKENS: &[&[u8]] = &[
    b"obj",
    b"endobj",
    b"stream\n",
    b"\nendstream",
    b"xref",
    b"trailer",
    b"startxref",
    b"%%EOF",
    b"%PDF-1.7",
    b"<<",
    b">>",
    b"[",
    b"]",
    b"(",
    b")",
    b"<",
    b">",
    b"{",
    b"}",
    b"/",
    b"R",
    b"0 R",
    b"1 0 R",
    b"null",
    b"true",
    b"false",
    b"/Type",
    b"/Catalog",
    b"/Pages",
    b"/Page",
    b"/Kids",
    b"/Count",
    b"/Parent",
    b"/MediaBox",
    b"/CropBox",
    b"/Rotate",
    b"/Resources",
    b"/Contents",
    b"/Length",
    b"/Filter",
    b"/FlateDecode",
    b"/LZWDecode",
    b"/ASCII85Decode",
    b"/ASCIIHexDecode",
    b"/RunLengthDecode",
    b"/DCTDecode",
    b"/JPXDecode",
    b"/JBIG2Decode",
    b"/CCITTFaxDecode",
    b"/Crypt",
    b"/DecodeParms",
    b"/Predictor",
    b"/Colors",
    b"/Columns",
    b"/BitsPerComponent",
    b"/EarlyChange",
    b"/XRef",
    b"/W",
    b"/Index",
    b"/Size",
    b"/Prev",
    b"/Root",
    b"/Info",
    b"/ID",
    b"/Encrypt",
    b"/ObjStm",
    b"/N",
    b"/First",
    b"/Extends",
    b"/XObject",
    b"/Image",
    b"/Form",
    b"/Subtype",
    b"/Width",
    b"/Height",
    b"/SMask",
    b"/Mask",
    b"/Decode",
    b"/ImageMask",
    b"/ColorSpace",
    b"/DeviceRGB",
    b"/DeviceGray",
    b"/DeviceCMYK",
    b"/ICCBased",
    b"/Indexed",
    b"/Separation",
    b"/DeviceN",
    b"/Pattern",
    b"/Shading",
    b"/ShadingType",
    b"/Function",
    b"/FunctionType",
    b"/Domain",
    b"/Range",
    b"/Font",
    b"/Type1",
    b"/TrueType",
    b"/Type0",
    b"/Type3",
    b"/CIDFontType2",
    b"/FontDescriptor",
    b"/FontFile2",
    b"/Encoding",
    b"/Differences",
    b"/ToUnicode",
    b"/Widths",
    b"/FirstChar",
    b"/ExtGState",
    b"/BBox",
    b"/Matrix",
    b"/Group",
    b"/Annots",
    b"/Annot",
    b"/Widget",
    b"/Link",
    b"/Rect",
    b"/AP",
    b"/AS",
    b"/V",
    b"/T",
    b"/FT",
    b"/Tx",
    b"/Btn",
    b"/Ch",
    b"/Sig",
    b"/Ff",
    b"/DA",
    b"/DR",
    b"/AcroForm",
    b"/Fields",
    b"/Outlines",
    b"/Next",
    b"/Prev",
    b"/First",
    b"/Last",
    b"/Dest",
    b"/Names",
    b"/Dests",
    b"/Limits",
    b"/OpenAction",
    b"/ByteRange",
    b"/SubFilter",
    b"/adbe.pkcs7.detached",
    b"/Perms",
    b"/DocMDP",
    b"/Reference",
    b"/OCProperties",
    b"/UserUnit",
    // content stream operators
    b" q ",
    b" Q ",
    b" cm ",
    b" BT ",
    b" ET ",
    b" Tf ",
    b" Tj ",
    b" TJ ",
    b" ' ",
    b" \" ",
    b" Td ",
    b" TD ",
    b" Tm ",
    b" T* ",
    b" Tc ",
    b" Tw ",
    b" Tz ",
    b" TL ",
    b" Tr ",
    b" Ts ",
    b" re ",
    b" m ",
    b" l ",
    b" c ",
    b" v ",
    b" y ",
    b" h ",
    b" f ",
    b" F ",
    b" f* ",
    b" S ",
    b" s ",
    b" B ",
    b" b ",
    b" n ",
    b" W ",
    b" W* ",
    b" Do ",
    b" sh ",
    b" BI ",
    b" ID ",
    b" EI ",
    b" gs ",
    b" g ",
    b" G ",
    b" rg ",
    b" RG ",
    b" k ",
    b" K ",
    b" cs ",
    b" CS ",
    b" sc ",
    b" SC ",
    b" scn ",
    b" SCN ",
    b" w ",
    b" J ",
    b" j ",
    b" M ",
    b" d ",
    b" ri ",
    b" i ",
    b" BMC ",
    b" BDC ",
    b" EMC ",
    b" MP ",
    b" DP ",
    b" BX ",
    b" EX ",
    b" d0 ",
    b" d1 ",
];

/// DER/BER tags and length forms (the same list as `fuzz/dict/asn1.dict`).
pub const ASN1_TOKENS: &[&[u8]] = &[
    &[0x30, 0x80],
    &[0x31, 0x80],
    &[0x00, 0x00],
    &[0x02, 0x01, 0x00],
    &[0x02, 0x00],
    &[0x05, 0x00],
    &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
    ], // signedData
    &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01,
    ], // data
    &[
        0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
    ], // sha256
    &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b,
    ], // sha256WithRSA
    &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02], // ecdsa-with-SHA256
    &[0x06, 0x00],
    &[0x06, 0x01, 0x80],
    &[0x03, 0x01, 0x00],
    &[0x03, 0x02, 0x07, 0x80],
    &[0x04, 0x00],
    &[0x0c, 0x00],
    &[0x13, 0x00],
    &[0x17, 0x0d],
    &[0x18, 0x0f],
    &[0xa0, 0x80],
    &[0xa0, 0x00],
    &[0xa3, 0x00],
    &[0x81],
    &[0x82, 0xff, 0xff],
    &[0x84, 0xff, 0xff, 0xff, 0xff],
    &[0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
    &[0x1f, 0xff, 0xff, 0xff, 0x7f],
    &[0xff],
];

/// Numbers that break careless arithmetic.
pub const EVIL_NUMBERS: &[&[u8]] = &[
    b"0",
    b"-1",
    b"1",
    b"2",
    b"255",
    b"256",
    b"65535",
    b"65536",
    b"2147483647",
    b"2147483648",
    b"-2147483648",
    b"4294967295",
    b"4294967296",
    b"9223372036854775807",
    b"9223372036854775808",
    b"18446744073709551616",
    b"99999999999999999999999999999",
    b"-0",
    b"0.0000001",
    b"1e308",
    b"3.4e38",
    b"-3.4e38",
    b".",
    b"-.",
    b"--1",
    b"1.5",
    b"100000000",
    b"1000000",
    b"16777216",
    b"536870912",
];

/// Keys whose value is a count, length, size or offset.
pub const NUMERIC_KEYS: &[&[u8]] = &[
    b"/Length",
    b"/Size",
    b"/Count",
    b"/Prev",
    b"/First",
    b"/N",
    b"/Width",
    b"/Height",
    b"/BitsPerComponent",
    b"/Columns",
    b"/Colors",
    b"/Predictor",
    b"/Rows",
    b"/K",
    b"/W",
    b"/Index",
    b"/FirstChar",
    b"/LastChar",
    b"/Rotate",
    b"/Ff",
    b"/MaxLen",
    b"/Q",
    b"/TI",
    b"/UserUnit",
    b"/ShadingType",
    b"/FunctionType",
    b"/Length1",
    b"/Length2",
    b"/Length3",
    b"/P",
    b"/R",
    b"/V",
    b"/ByteRange",
    b"startxref",
    b"/Extends",
    b"/StructParents",
];

fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return Vec::new();
    }
    (0..=hay.len() - needle.len())
        .filter(|&i| &hay[i..i + needle.len()] == needle)
        .collect()
}

/// Span `[start, end)` of the number token at or after `from` (skipping
/// white space and an opening `[`), if there is one.
fn number_after(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < data.len() && (data[i].is_ascii_whitespace() || data[i] == b'[') {
        i += 1;
    }
    let start = i;
    while i < data.len() && (data[i].is_ascii_digit() || b"+-.".contains(&data[i])) {
        i += 1;
    }
    (i > start).then_some((start, i))
}

/// Which mutations to favour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// PDF files and content streams.
    Pdf,
    /// DER / BER structures.
    Der,
    /// Short text (page ranges, /DA strings).
    Text,
}

/// Apply 1 to `max_ops` random mutations to `data`. `others` are other
/// seeds to splice from; `limit` caps the output size.
pub fn mutate(
    rng: &mut Rng,
    data: &mut Vec<u8>,
    others: &[Vec<u8>],
    flavor: Flavor,
    max_ops: usize,
    limit: usize,
) {
    let ops = 1 + rng.below(max_ops.max(1));
    for _ in 0..ops {
        mutate_once(rng, data, others, flavor);
        if data.len() > limit {
            data.truncate(limit);
        }
    }
}

fn tokens(flavor: Flavor) -> &'static [&'static [u8]] {
    match flavor {
        Flavor::Pdf | Flavor::Text => PDF_TOKENS,
        Flavor::Der => ASN1_TOKENS,
    }
}

pub fn mutate_once(rng: &mut Rng, data: &mut Vec<u8>, others: &[Vec<u8>], flavor: Flavor) {
    let n = data.len();
    let kind = rng.below(14);
    match kind {
        // Bit flip.
        0 if n > 0 => {
            let i = rng.below(n);
            data[i] ^= 1 << rng.below(8);
        }
        // Interesting byte.
        1 if n > 0 => {
            let i = rng.below(n);
            data[i] = *rng.pick(&[
                0x00, 0x01, 0x7f, 0x80, 0xff, b' ', b'\n', b'\r', b'%', b'(', b')', b'<', b'>',
                b'/', b'[', b']',
            ]);
        }
        // Truncate.
        2 if n > 0 => {
            let at = rng.below(n);
            data.truncate(at);
        }
        // Delete a range.
        3 if n > 1 => {
            let a = rng.below(n);
            let len = 1 + rng.below((n - a).min(256));
            data.drain(a..a + len);
        }
        // Duplicate a range in place.
        4 if n > 1 => {
            let a = rng.below(n);
            let len = 1 + rng.below((n - a).min(512));
            let chunk = data[a..a + len].to_vec();
            let at = rng.below(n + 1);
            data.splice(at..at, chunk);
        }
        // Splice from another seed.
        5 if !others.is_empty() => {
            let o = rng.pick(others);
            if !o.is_empty() {
                let a = rng.below(o.len());
                let len = 1 + rng.below((o.len() - a).min(1024));
                let at = rng.below(n + 1);
                if rng.chance(1, 2) {
                    let end = (at + len).min(n);
                    data.splice(at..end, o[a..a + len].iter().copied());
                } else {
                    data.splice(at..at, o[a..a + len].iter().copied());
                }
            }
        }
        // Insert a dictionary token.
        6 => {
            let t = *rng.pick(tokens(flavor));
            let at = rng.below(n + 1);
            let mut ins = Vec::with_capacity(t.len() + 2);
            if flavor != Flavor::Der {
                ins.push(b' ');
            }
            ins.extend_from_slice(t);
            if flavor != Flavor::Der {
                ins.push(b' ');
            }
            data.splice(at..at, ins);
        }
        // Replace the number after a length-like key.
        7 if flavor != Flavor::Der => {
            let key = *rng.pick(NUMERIC_KEYS);
            let hits = find_all(data, key);
            if let Some(&k) = (!hits.is_empty()).then(|| rng.pick(&hits)) {
                if let Some((s, e)) = number_after(data, k + key.len()) {
                    let v = *rng.pick(EVIL_NUMBERS);
                    data.splice(s..e, v.iter().copied());
                }
            }
        }
        // Tamper with a DER length.
        7 => tamper_der_length(rng, data),
        // Replace any number with an evil one.
        8 if n > 0 && flavor != Flavor::Der => {
            let start = rng.below(n);
            if let Some(off) = data[start..].iter().position(|b| b.is_ascii_digit()) {
                let s = start + off;
                let mut e = s;
                while e < n && (data[e].is_ascii_digit() || data[e] == b'.') {
                    e += 1;
                }
                let v = *rng.pick(EVIL_NUMBERS);
                data.splice(s..e, v.iter().copied());
            }
        }
        // Deep nesting.
        9 => {
            let depth = *rng.pick(&[64usize, 300, 600, 2_000, 20_000]);
            let at = rng.below(n + 1);
            let (open, close): (&[u8], &[u8]) = match flavor {
                Flavor::Der => (&[0x30, 0x80], &[0x00, 0x00]),
                _ => *rng.pick(&[
                    (&b"["[..], &b"]"[..]),
                    (b"<<", b">>"),
                    (b" q", b" Q"),
                    (b"<</A ", b">>"),
                    (b"(", b")"),
                ]),
            };
            let mut ins = Vec::with_capacity(depth * (open.len() + close.len()));
            for _ in 0..depth {
                ins.extend_from_slice(open);
            }
            if rng.chance(1, 2) {
                for _ in 0..depth {
                    ins.extend_from_slice(close);
                }
            }
            data.splice(at..at, ins);
        }
        // Random bytes.
        10 => {
            let at = rng.below(n + 1);
            let len = 1 + rng.below(16);
            let ins: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            data.splice(at..at, ins);
        }
        // Swap two ranges' contents (keeps the length; breaks offsets).
        11 if n > 8 => {
            let len = 1 + rng.below((n / 4).min(64));
            let a = rng.below(n - len);
            let b = rng.below(n - len);
            for k in 0..len {
                data.swap(a + k, b + k);
            }
        }
        // Retarget an object reference ("N G R") to another number.
        12 if flavor == Flavor::Pdf => {
            let hits = find_all(data, b" 0 R");
            if let Some(&h) = (!hits.is_empty()).then(|| rng.pick(&hits)) {
                let mut s = h;
                while s > 0 && data[s - 1].is_ascii_digit() {
                    s -= 1;
                }
                let v = format!("{}", rng.below(40));
                data.splice(s..h, v.bytes());
            }
        }
        // Repeat a token many times (operand stack floods, long arrays).
        13 => {
            let t = *rng.pick(tokens(flavor));
            let times = *rng.pick(&[8usize, 40, 500, 5_000]);
            let at = rng.below(n + 1);
            let mut ins = Vec::with_capacity(times * (t.len() + 1));
            for _ in 0..times {
                ins.extend_from_slice(t);
                if flavor != Flavor::Der {
                    ins.push(b' ');
                }
            }
            data.splice(at..at, ins);
        }
        _ => {
            if n > 0 {
                let i = rng.below(n);
                data[i] = rng.byte();
            } else {
                data.push(rng.byte());
            }
        }
    }
}

/// Positions in `data` that look like the start of a DER TLV (a known
/// universal / context tag followed by a length byte).
fn der_headers(data: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, &t) in data.iter().enumerate().take(data.len().saturating_sub(1)) {
        if matches!(
            t,
            0x02..=0x06 | 0x0c | 0x13 | 0x16 | 0x17 | 0x18 | 0x30 | 0x31
        ) || (0xa0..=0xa3).contains(&t)
        {
            out.push(i);
        }
    }
    out
}

fn tamper_der_length(rng: &mut Rng, data: &mut Vec<u8>) {
    let heads = der_headers(data);
    if heads.is_empty() {
        return;
    }
    let h = *rng.pick(&heads);
    let len_at = h + 1;
    // Span of the existing length field.
    let first = data[len_at];
    let old_len = if first & 0x80 != 0 {
        1 + (first & 0x7f) as usize
    } else {
        1
    };
    let end = (len_at + old_len).min(data.len());
    let new: Vec<u8> = match rng.below(8) {
        0 => vec![0x80],                         // indefinite
        1 => vec![0x84, 0xff, 0xff, 0xff, 0xff], // 4 GiB
        2 => vec![0x88, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        3 => vec![0x00],
        4 => vec![0x81, rng.byte()], // long form of a short length
        5 => vec![0x8f],             // more length bytes than exist
        6 => vec![first.wrapping_add(1)],
        _ => vec![first.wrapping_sub(1)],
    };
    data.splice(len_at..end, new);
}

/// Random text from an alphabet that matters to page-range and /DA parsers.
pub fn random_text(rng: &mut Rng, max: usize) -> String {
    const PIECES: &[&str] = &[
        "1",
        "2",
        "3",
        "9",
        "0",
        "-",
        ",",
        ";",
        " ",
        "all",
        "ALL",
        "10-",
        "-5",
        "5-3",
        "99999999999999999999",
        "18446744073709551615",
        "/",
        "Helv",
        "Tf",
        "g",
        "rg",
        "k",
        "G",
        "12",
        "0.5",
        "-0",
        "#20",
        "#",
        "(",
        ")",
        "<",
        ">",
        "[",
        "]",
        "%",
        "\u{a0}",
        "\u{2013}",
        "\u{ff11}",
        "e",
        "\0",
        "\n",
        "Ž",
        "1e9",
        ".",
        "+",
    ];
    let n = rng.below(max + 1);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(rng.pick(PIECES));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic() {
        let mut a = Rng::new(7);
        let mut b = Rng::new(7);
        let mut x = b"<< /Length 10 >> stream\nabc\nendstream".to_vec();
        let mut y = x.clone();
        for _ in 0..100 {
            mutate(&mut a, &mut x, &[], Flavor::Pdf, 4, 1 << 20);
            mutate(&mut b, &mut y, &[], Flavor::Pdf, 4, 1 << 20);
        }
        assert_eq!(x, y);
    }
}
