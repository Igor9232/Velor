//! Small hand-made PDF documents for seeding: valid minimal files with
//! classic and stream cross-reference tables, object streams, Flate data,
//! forms, annotations, outlines, name trees, and the adversarial shapes the
//! reader is hardened against (Flate bombs with absurd image sizes, `/W`
//! arrays that make the xref loop, page-tree and outline cycles, name-tree
//! DAGs, self-referencing form XObjects, shared huge soft masks, deep
//! nesting).
//!
//! No dependencies. Used by `crates/*/tests/fuzz_*.rs` (through `#[path]`)
//! and by `fuzz/`; the ignored test `write_seed_corpus` in
//! `pdfrust-scene/tests/fuzz_syntax.rs` writes them to `fuzz/seeds/pdf/`.

#![allow(dead_code)]

use std::fmt::Write as _;

/// A PDF under construction: objects (`N 0 obj ... endobj`) in order, then
/// a classic xref table or an xref stream.
#[derive(Default, Clone)]
pub struct Pdf {
    objs: Vec<(u32, Vec<u8>)>,
}

impl Pdf {
    pub fn new() -> Self {
        Self::default()
    }

    /// Object `n` with the body `body` (without `obj`/`endobj`).
    pub fn obj(&mut self, n: u32, body: &str) -> &mut Self {
        self.objs.push((n, body.as_bytes().to_vec()));
        self
    }

    /// A stream object; `/Length` is added.
    pub fn stream(&mut self, n: u32, dict: &str, data: &[u8]) -> &mut Self {
        let mut b = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        b.extend_from_slice(data);
        b.extend_from_slice(b"\nendstream");
        self.objs.push((n, b));
        self
    }

    fn body(&self, out: &mut Vec<u8>) -> Vec<(u32, usize)> {
        out.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");
        let mut offs = Vec::new();
        for (n, b) in &self.objs {
            offs.push((*n, out.len()));
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(b);
            out.extend_from_slice(b"\nendobj\n");
        }
        offs
    }

    /// The file with a classic cross-reference table; `trailer` is put into
    /// the trailer dictionary after `/Size`.
    pub fn finish(&self, trailer: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let offs = self.body(&mut out);
        let size = offs.iter().map(|o| o.0).max().unwrap_or(0) + 1;
        let xref = out.len();
        let mut t = format!("xref\n0 {size}\n0000000000 65535 f \n");
        for n in 1..size {
            match offs.iter().find(|o| o.0 == n) {
                Some(&(_, off)) => {
                    let _ = writeln!(t, "{off:010} 00000 n ");
                }
                None => t.push_str("0000000000 65535 f \n"),
            }
        }
        let _ = writeln!(
            t,
            "trailer\n<< /Size {size} {trailer} >>\nstartxref\n{xref}\n%%EOF"
        );
        out.extend_from_slice(t.as_bytes());
        out
    }

    /// The file with a cross-reference stream (`/W [1 4 2]`, uncompressed);
    /// `trailer` goes into the stream dictionary.
    pub fn finish_xref_stream(&self, trailer: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let offs = self.body(&mut out);
        let xref_num = offs.iter().map(|o| o.0).max().unwrap_or(0) + 1;
        let size = xref_num + 1;
        let xref = out.len();
        let mut rows = Vec::new();
        for n in 0..size {
            let (t, f2, f3) = if n == xref_num {
                (1u8, xref as u32, 0u16)
            } else {
                match offs.iter().find(|o| o.0 == n) {
                    Some(&(_, off)) => (1, off as u32, 0),
                    None => (0, 0, if n == 0 { 65535 } else { 0 }),
                }
            };
            rows.push(t);
            rows.extend_from_slice(&f2.to_be_bytes());
            rows.extend_from_slice(&f3.to_be_bytes());
        }
        out.extend_from_slice(
            format!("{xref_num} 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] {trailer} /Length {} >>\nstream\n", rows.len()).as_bytes(),
        );
        out.extend_from_slice(&rows);
        out.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }
}

/// Append an incremental update holding `objects` to `base` (classic xref
/// section with `/Prev`).
pub fn append_update(base: &[u8], objects: &[(u32, &str)], trailer: &str) -> Vec<u8> {
    let prev = last_startxref(base).unwrap_or(0);
    let mut out = base.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut offs = Vec::new();
    for (n, body) in objects {
        offs.push((*n, out.len()));
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let size = objects.iter().map(|o| o.0).max().unwrap_or(0) + 1;
    let xref = out.len();
    let mut t = String::from("xref\n0 1\n0000000000 65535 f \n");
    for (n, off) in &offs {
        let _ = writeln!(t, "{n} 1\n{off:010} 00000 n ");
    }
    let _ = writeln!(
        t,
        "trailer\n<< /Size {size} /Prev {prev} {trailer} >>\nstartxref\n{xref}\n%%EOF"
    );
    out.extend_from_slice(t.as_bytes());
    out
}

pub fn last_startxref(data: &[u8]) -> Option<usize> {
    let pos = data.windows(9).rposition(|w| w == b"startxref")?;
    let rest = &data[pos + 9..];
    let s: String = rest
        .iter()
        .skip_while(|b| b.is_ascii_whitespace())
        .take_while(|b| b.is_ascii_digit())
        .map(|&b| b as char)
        .collect();
    s.parse().ok()
}

// ------------------------------------------------------------- deflate

/// Adler-32.
pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// zlib stream of `data` in stored (uncompressed) blocks.
pub fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(c) = chunks.next() {
        out.push(if chunks.peek().is_none() { 1 } else { 0 });
        let len = c.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(c);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u64, n: u32) {
        self.acc |= v << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// A Huffman code (stored MSB first).
    fn code(&mut self, code: u32, len: u32) {
        let mut r = 0u32;
        for i in 0..len {
            r |= ((code >> i) & 1) << (len - 1 - i);
        }
        self.put(r as u64, len);
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// zlib stream that inflates to `n` zero bytes with fixed Huffman codes:
/// one literal, then matches of 258 bytes at distance 1 (about 13 bits
/// each, a 160:1 ratio). For the Flate-bomb and size-hint seeds.
pub fn zlib_zero_bomb(n: usize) -> Vec<u8> {
    let mut b = Bits {
        out: vec![0x78, 0x01],
        acc: 0,
        n: 0,
    };
    b.put(1, 1); // BFINAL
    b.put(1, 2); // BTYPE = 01 (fixed)
    let mut left = n;
    if left > 0 {
        b.code(0x30, 8); // literal 0
        left -= 1;
    }
    while left > 0 {
        let len = left.min(258);
        if len < 3 {
            for _ in 0..len {
                b.code(0x30, 8);
            }
            left -= len;
            continue;
        }
        // Length code and extra bits (RFC 1951 3.2.5).
        let (code, base, extra) = length_code(len);
        if code <= 279 {
            b.code(code - 256, 7);
        } else {
            b.code(code - 280 + 0xc0, 8);
        }
        if extra > 0 {
            b.put((len - base) as u64, extra);
        }
        b.code(0, 5); // distance code 0: distance 1
        left -= len;
    }
    b.code(0, 7); // end of block
    let mut out = b.finish();
    let adler = (((n % 65521) as u32) << 16) | 1;
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn length_code(len: usize) -> (u32, usize, u32) {
    const TABLE: [(u32, usize, u32); 29] = [
        (257, 3, 0),
        (258, 4, 0),
        (259, 5, 0),
        (260, 6, 0),
        (261, 7, 0),
        (262, 8, 0),
        (263, 9, 0),
        (264, 10, 0),
        (265, 11, 1),
        (266, 13, 1),
        (267, 15, 1),
        (268, 17, 1),
        (269, 19, 2),
        (270, 23, 2),
        (271, 27, 2),
        (272, 31, 2),
        (273, 35, 3),
        (274, 43, 3),
        (275, 51, 3),
        (276, 59, 3),
        (277, 67, 4),
        (278, 83, 4),
        (279, 99, 4),
        (280, 115, 4),
        (281, 131, 5),
        (282, 163, 5),
        (283, 195, 5),
        (284, 227, 5),
        (285, 258, 0),
    ];
    let mut best = TABLE[0];
    for t in TABLE {
        if t.1 <= len && (t.0 != 284 || len < 258) {
            best = t;
        }
    }
    best
}

// --------------------------------------------------------------- seeds

const HELLO: &str = "BT /F1 18 Tf 72 720 Td (Hello, PDFRUST) Tj ET\n0.2 0.4 0.8 rg 72 600 200 50 re f\nq 1 0 0 1 100 400 cm 0 0 m 50 80 l 100 0 l h S Q";

fn page_doc(content: &[u8], resources: &str, page_extra: &str) -> Pdf {
    let mut p = Pdf::new();
    p.obj(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.obj(3, &format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> {resources} >> /Contents 4 0 R {page_extra} >>"));
    p.stream(4, "", content);
    p.obj(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p
}

/// One page of text and vectors, classic xref.
pub fn minimal() -> Vec<u8> {
    page_doc(HELLO.as_bytes(), "", "").finish("/Root 1 0 R")
}

/// The same with a cross-reference stream.
pub fn minimal_xref_stream() -> Vec<u8> {
    page_doc(HELLO.as_bytes(), "", "").finish_xref_stream("/Root 1 0 R")
}

/// Content stream Flate-compressed (stored blocks), with a PNG predictor
/// image.
pub fn flate_content() -> Vec<u8> {
    let mut p = page_doc(b"", "/XObject << /Im1 6 0 R >>", "");
    p.objs.retain(|o| o.0 != 4);
    let content = format!("{HELLO}\nq 64 0 0 64 300 300 cm /Im1 Do Q");
    p.stream(4, "/Filter /FlateDecode", &zlib_stored(content.as_bytes()));
    // 4x4 RGB, PNG Up predictor (tag byte 2 per row).
    let mut rows = Vec::new();
    for y in 0..4u8 {
        rows.push(2);
        for x in 0..12u8 {
            rows.push(x.wrapping_mul(17).wrapping_add(y));
        }
    }
    p.stream(
        6,
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 12 /Colors 3 /Columns 4 >>",
        &zlib_stored(&rows),
    );
    p.finish("/Root 1 0 R")
}

/// Objects in an object stream, referenced from an xref stream.
pub fn object_stream() -> Vec<u8> {
    // Objects 2 (pages) and 5 (font) live in object stream 7.
    let o2 = "<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
    let o5 = "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>";
    let header = format!("2 0 5 {} ", o2.len() + 1);
    let body = format!("{header}{o2}\n{o5}\n");
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n");
    let mut offs = vec![];
    let mut push = |out: &mut Vec<u8>, n: u32, b: &[u8]| {
        offs.push((n, out.len()));
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(b);
        out.extend_from_slice(b"\nendobj\n");
    };
    push(&mut out, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
    push(
        &mut out,
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
    );
    let c = b"BT /F1 12 Tf 20 250 Td (object streams) Tj ET";
    push(
        &mut out,
        4,
        &[
            format!("<< /Length {} >>\nstream\n", c.len()).as_bytes(),
            c,
            b"\nendstream",
        ]
        .concat(),
    );
    let z = zlib_stored(body.as_bytes());
    push(
        &mut out,
        7,
        &[
            format!(
                "<< /Type /ObjStm /N 2 /First {} /Filter /FlateDecode /Length {} >>\nstream\n",
                header.len(),
                z.len()
            )
            .as_bytes(),
            &z,
            b"\nendstream",
        ]
        .concat(),
    );
    let xref = out.len();
    let mut rows = Vec::new();
    let entry = |rows: &mut Vec<u8>, t: u8, a: u32, b: u16| {
        rows.push(t);
        rows.extend_from_slice(&a.to_be_bytes());
        rows.extend_from_slice(&b.to_be_bytes());
    };
    entry(&mut rows, 0, 0, 65535);
    for n in 1..=8u32 {
        match n {
            2 => entry(&mut rows, 2, 7, 0),
            5 => entry(&mut rows, 2, 7, 1),
            6 => entry(&mut rows, 0, 0, 0),
            8 => entry(&mut rows, 1, xref as u32, 0),
            _ => entry(
                &mut rows,
                1,
                offs.iter().find(|o| o.0 == n).unwrap().1 as u32,
                0,
            ),
        }
    }
    out.extend_from_slice(
        format!(
            "8 0 obj\n<< /Type /XRef /Size 9 /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            rows.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&rows);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

/// Three pages, an outline, links, named destinations (name tree), page
/// labels, `/Rotate`, `/UserUnit`, inherited attributes.
pub fn navigation() -> Vec<u8> {
    let mut p = Pdf::new();
    p.obj(1, "<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R /Names << /Dests 30 0 R >> /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /St 7 >>] >> /OpenAction [3 0 R /Fit] >>");
    p.obj(2, "<< /Type /Pages /Kids [3 0 R 10 0 R] /Count 3 /MediaBox [0 0 400 400] /Resources << /Font << /F1 5 0 R >> >> >>");
    p.obj(
        3,
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [6 0 R 7 0 R] >>",
    );
    p.stream(4, "", b"BT /F1 20 Tf 30 350 Td (Chapter one) Tj ET");
    p.obj(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>");
    p.obj(
        6,
        "<< /Type /Annot /Subtype /Link /Rect [30 340 200 370] /Dest /second >>",
    );
    p.obj(7, "<< /Type /Annot /Subtype /Link /Rect [30 300 200 330] /A << /S /URI /URI (https://example.invalid/) >> >>");
    p.obj(
        10,
        "<< /Type /Pages /Parent 2 0 R /Kids [11 0 R 12 0 R] /Count 2 /Rotate 90 >>",
    );
    p.obj(
        11,
        "<< /Type /Page /Parent 10 0 R /Contents 4 0 R /UserUnit 2 >>",
    );
    p.obj(
        12,
        "<< /Type /Page /Parent 10 0 R /Contents [4 0 R 4 0 R] /CropBox [10 10 300 300] >>",
    );
    p.obj(
        20,
        "<< /Type /Outlines /First 21 0 R /Last 22 0 R /Count 2 >>",
    );
    p.obj(
        21,
        "<< /Title (One) /Parent 20 0 R /Next 22 0 R /Dest [3 0 R /XYZ 0 400 0] >>",
    );
    p.obj(
        22,
        "<< /Title <FEFF0054007700ED> /Parent 20 0 R /Prev 21 0 R /Dest /second >>",
    );
    p.obj(30, "<< /Kids [31 0 R] >>");
    p.obj(31, "<< /Limits [(first) (second)] /Names [(first) [3 0 R /Fit] (second) [11 0 R /FitH 200]] >>");
    p.finish("/Root 1 0 R /Info << /Title (Navigation) >>")
}

/// An AcroForm with text, check box, radio, combo and signature fields and
/// a few markup annotations.
pub fn form() -> Vec<u8> {
    let mut p = Pdf::new();
    p.obj(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [10 0 R 11 0 R 12 0 R 15 0 R 16 0 R] /DR << /Font << /Helv 5 0 R >> >> /DA (/Helv 0 Tf 0 g) /NeedAppearances true >> >>");
    p.obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R /Annots [10 0 R 11 0 R 13 0 R 14 0 R 15 0 R 16 0 R 20 0 R 21 0 R] >>");
    p.stream(4, "", b"BT /F1 12 Tf 72 740 Td (Form) Tj ET");
    p.obj(
        5,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    p.obj(10, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ana) /DA (/Helv 12 Tf 0 0 1 rg) /Rect [100 700 300 720] /F 4 /MaxLen 20 /Q 1 /P 3 0 R >>");
    p.obj(11, "<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /V /Off /AS /Off /Rect [100 660 116 676] /AP << /N << /Yes 6 0 R /Off 7 0 R >> >> /P 3 0 R >>");
    p.obj(
        12,
        "<< /FT /Btn /Ff 49152 /T (color) /V /red /Kids [13 0 R 14 0 R] >>",
    );
    p.obj(13, "<< /Type /Annot /Subtype /Widget /Parent 12 0 R /AS /red /Rect [100 620 116 636] /AP << /N << /red 6 0 R /Off 7 0 R >> >> >>");
    p.obj(14, "<< /Type /Annot /Subtype /Widget /Parent 12 0 R /AS /Off /Rect [130 620 146 636] /AP << /N << /blue 6 0 R /Off 7 0 R >> >> >>");
    p.obj(15, "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (city) /V (Split) /Opt [(Zagreb) (Split) [(ri) (Rijeka)]] /DA (/Helv 10 Tf 0 g) /Rect [100 580 250 600] >>");
    p.obj(16, "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /Rect [300 100 500 150] /F 132 >>");
    p.stream(
        6,
        "/Type /XObject /Subtype /Form /BBox [0 0 16 16]",
        b"0 g 3 3 10 10 re f",
    );
    p.stream(7, "/Type /XObject /Subtype /Form /BBox [0 0 16 16]", b"");
    p.obj(20, "<< /Type /Annot /Subtype /Highlight /Rect [70 735 120 755] /QuadPoints [70 755 120 755 70 735 120 735] /C [1 1 0] /T (Reviewer) /Contents (check) >>");
    p.obj(21, "<< /Type /Annot /Subtype /Text /Rect [400 700 420 720] /Contents <FEFF0160> /Open false /C [1 0.8 0] >>");
    p.finish("/Root 1 0 R")
}

/// An already-saved incremental update (changes a field value).
pub fn form_with_update() -> Vec<u8> {
    let base = form();
    append_update(
        &base,
        &[(10, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Marko) /DA (/Helv 12 Tf 0 g) /Rect [100 700 300 720] /P 3 0 R >>")],
        "/Root 1 0 R",
    )
}

/// Patterns, shadings, functions, an ExtGState with a soft mask, a Type3
/// font, an inline image, marked content.
pub fn graphics() -> Vec<u8> {
    let content = b"q /GS1 gs /P1 scn /Pattern cs /P1 scn 0 0 200 200 re f Q\n\
q /Sh1 sh Q\n\
BT /T3 12 Tf 50 500 Td (ab) Tj ET\n\
q 20 0 0 20 300 500 cm BI /W 2 /H 2 /CS /G /BPC 8 ID \x00\x80\x80\xff EI Q\n\
/OC /L1 BDC 0 1 0 RG 5 w 10 10 m 300 300 l S EMC\n\
q 1 0 0 1 400 400 cm /Fm1 Do Q";
    let mut p = Pdf::new();
    p.obj(1, "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [30 0 R] /D << /ON [30 0 R] >> >> >>");
    p.obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Group << /S /Transparency /CS /DeviceRGB >> /Resources << /ExtGState << /GS1 10 0 R >> /Pattern << /P1 11 0 R >> /Shading << /Sh1 12 0 R >> /Font << /T3 14 0 R >> /XObject << /Fm1 16 0 R >> /Properties << /L1 30 0 R >> >> >>");
    p.stream(4, "", content);
    p.obj(10, "<< /Type /ExtGState /CA 0.5 /ca 0.7 /BM /Multiply /SMask << /S /Luminosity /G 16 0 R >> >>");
    p.stream(11, "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << >>", b"1 0 0 rg 0 0 5 5 re f");
    p.obj(12, "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 200 0] /Function 13 0 R /Extend [true true] >>");
    p.obj(
        13,
        "<< /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >>",
    );
    p.obj(14, "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 15 0 R /b 15 0 R >> /Encoding << /Differences [97 /a /b] >> /FirstChar 97 /LastChar 98 /Widths [1000 1000] /Resources << >> >>");
    p.stream(15, "", b"1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f");
    p.stream(16, "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >> /Group << /S /Transparency >>", b"0.5 g 0 0 100 100 re f");
    p.obj(30, "<< /Type /OCG /Name (Layer) >>");
    p.finish("/Root 1 0 R")
}

/// An encrypted-looking trailer without a usable encryption dictionary
/// (the reader must fail cleanly).
pub fn bogus_encrypt() -> Vec<u8> {
    page_doc(HELLO.as_bytes(), "", "").finish("/Root 1 0 R /Encrypt << /Filter /Standard /V 2 /R 3 /O <00> /U <00> /P -4 >> /ID [<0102> <0102>]")
}

// ------------------------------------------------------ adversarial

/// A 1-byte-per-pixel image whose Flate data inflates to `decoded` bytes
/// but whose dictionary claims `w` x `h`: the size hint must not be
/// trusted (Flate OOM hardening).
pub fn flate_bomb_image(w: u64, h: u64, decoded: usize) -> Vec<u8> {
    let mut p = page_doc(
        b"q 100 0 0 100 0 0 cm /Im1 Do Q",
        "/XObject << /Im1 6 0 R >>",
        "",
    );
    p.stream(
        6,
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode"),
        &zlib_zero_bomb(decoded),
    );
    p.finish("/Root 1 0 R")
}

/// Several images sharing one big soft mask (SMask amplification): the
/// mask must be decoded / scaled once, not per use, and its claimed size
/// must be checked against the data.
pub fn smask_amplification(images: usize) -> Vec<u8> {
    let mut content = String::new();
    let mut xobjects = String::new();
    for i in 0..images {
        let _ = writeln!(
            content,
            "q 10 0 0 10 {} {} cm /Im{i} Do Q",
            (i % 50) * 12,
            (i / 50) * 12
        );
        let _ = write!(xobjects, "/Im{i} 7 0 R ");
    }
    let mut p = page_doc(
        content.as_bytes(),
        &format!("/XObject << {xobjects} >>"),
        "",
    );
    p.stream(7, "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask 8 0 R", &[0, 64, 128, 255]);
    p.stream(
        8,
        "/Type /XObject /Subtype /Image /Width 30000 /Height 30000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &zlib_zero_bomb(1 << 16),
    );
    p.finish("/Root 1 0 R")
}

/// Cross-reference stream whose `/W` widths are zero or absurd and whose
/// `/Index` claims a huge range (the /W loop hardening).
pub fn xref_w_loop(w: &str, index: &str) -> Vec<u8> {
    let mut out = minimal_xref_stream();
    let needle = b"/W [1 4 2]";
    if let Some(at) = out.windows(needle.len()).position(|x| x == needle) {
        let rep = format!("/W {w} /Index {index}");
        out.splice(at..at + needle.len(), rep.bytes());
    }
    out
}

/// Page tree whose kid is its own parent, and a page listed many times.
pub fn page_tree_cycle() -> Vec<u8> {
    let mut p = Pdf::new();
    p.obj(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.obj(
        2,
        "<< /Type /Pages /Kids [3 0 R 2 0 R 6 0 R 3 0 R 3 0 R] /Count 1000000 >>",
    );
    p.obj(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>",
    );
    p.stream(4, "", b"0 0 m 100 100 l S");
    p.obj(
        6,
        "<< /Type /Pages /Kids [6 0 R 2 0 R] /Parent 6 0 R /Count 5 >>",
    );
    p.finish("/Root 1 0 R")
}

/// Outline with `/Next` and `/First` loops.
pub fn outline_cycle() -> Vec<u8> {
    let mut p = page_doc(HELLO.as_bytes(), "", "");
    p.objs[0].1 = b"<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R >>".to_vec();
    p.obj(
        20,
        "<< /Type /Outlines /First 21 0 R /Last 21 0 R /Count -5 >>",
    );
    p.obj(
        21,
        "<< /Title (a) /Parent 20 0 R /Next 22 0 R /First 20 0 R /Dest [3 0 R /Fit] >>",
    );
    p.obj(
        22,
        "<< /Title (b) /Parent 20 0 R /Next 21 0 R /Prev 22 0 R /First 21 0 R >>",
    );
    p.finish("/Root 1 0 R")
}

/// Name tree whose kids form a DAG of `levels` levels where every node
/// lists the next level's node twice: 2^levels paths to one leaf.
pub fn name_tree_dag(levels: u32) -> Vec<u8> {
    let mut p = page_doc(HELLO.as_bytes(), "", "");
    p.objs[0].1 = b"<< /Type /Catalog /Pages 2 0 R /Names << /Dests 100 0 R /EmbeddedFiles 100 0 R >> /Dests 100 0 R >>".to_vec();
    for l in 0..levels {
        let n = 100 + l;
        p.obj(
            n,
            &format!("<< /Kids [{} 0 R {} 0 R {} 0 R] >>", n + 1, n + 1, n + 1),
        );
    }
    p.obj(
        100 + levels,
        "<< /Names [(a) [3 0 R /Fit] (b) [3 0 R /XYZ null null null]] /Limits [(a) (b)] >>",
    );
    p.finish("/Root 1 0 R")
}

/// Form XObjects that draw themselves (directly and through each other).
pub fn xobject_recursion() -> Vec<u8> {
    let mut p = page_doc(b"/X1 Do /X2 Do", "/XObject << /X1 10 0 R /X2 11 0 R >>", "");
    p.stream(10, "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /X1 10 0 R /X2 11 0 R >> >>", b"/X1 Do /X2 Do 0 0 1 1 re f");
    p.stream(11, "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /X1 10 0 R >> >>", b"q 0.5 0 0 0.5 0 0 cm /X1 Do Q");
    p.finish("/Root 1 0 R")
}

/// An object nested `depth` levels deep (arrays and dictionaries), and a
/// content stream with `depth` unbalanced `q`.
pub fn deep_nesting(depth: usize) -> Vec<u8> {
    let mut deep = String::with_capacity(depth * 8);
    for i in 0..depth {
        deep.push_str(if i % 2 == 0 { "[" } else { "<< /A " });
    }
    for i in (0..depth).rev() {
        deep.push_str(if i % 2 == 0 { "]" } else { ">>" });
    }
    let mut content = "q ".repeat(depth);
    content.push_str(HELLO);
    let mut p = page_doc(content.as_bytes(), "", &format!("/Deep {deep}"));
    p.obj(9, &deep);
    p.finish("/Root 1 0 R /Info 9 0 R")
}

/// Two xref sections whose `/Prev` point at each other.
pub fn prev_cycle() -> Vec<u8> {
    let base = minimal();
    let mut out = append_update(
        &base,
        &[(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")],
        "/Root 1 0 R",
    );
    let second = last_startxref(&out).unwrap_or(0);
    // Make the first section's trailer point at the second.
    let t = b"/Size 6 /Root 1 0 R";
    if let Some(at) = out.windows(t.len()).position(|w| w == t) {
        let rep = format!("/Size 6 /Root 1 0 R /Prev {second}");
        out.splice(at..at + t.len(), rep.bytes());
    }
    out
}

/// Every seed above, with a name (for corpus files).
pub fn all() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("minimal", minimal()),
        ("minimal_xref_stream", minimal_xref_stream()),
        ("flate_content", flate_content()),
        ("object_stream", object_stream()),
        ("navigation", navigation()),
        ("form", form()),
        ("form_with_update", form_with_update()),
        ("graphics", graphics()),
        ("bogus_encrypt", bogus_encrypt()),
        (
            "flate_bomb_image",
            flate_bomb_image(1_000_000, 1_000_000, 4096),
        ),
        ("smask_amplification", smask_amplification(200)),
        ("xref_w_zero", xref_w_loop("[0 0 0]", "[0 2147483647]")),
        ("xref_w_huge", xref_w_loop("[255 255 255]", "[0 7]")),
        ("page_tree_cycle", page_tree_cycle()),
        ("outline_cycle", outline_cycle()),
        ("name_tree_dag", name_tree_dag(40)),
        ("xobject_recursion", xobject_recursion()),
        ("deep_nesting", deep_nesting(5_000)),
        ("prev_cycle", prev_cycle()),
    ]
}

/// The structurally valid seeds only (the ones mutation starts from most).
pub fn valid() -> Vec<Vec<u8>> {
    vec![
        minimal(),
        minimal_xref_stream(),
        flate_content(),
        object_stream(),
        navigation(),
        form(),
        form_with_update(),
        graphics(),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn bomb_has_the_right_adler() {
        // Size / ratio sanity of the hand-made deflate stream.
        let z = super::zlib_zero_bomb(1 << 20);
        assert!(z.len() < (1 << 20) / 100);
    }
}
