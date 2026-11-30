//! A TrueType font without outlines for the invisible text layer: every
//! character code maps (through `/CIDToGIDMap`) to one empty glyph 500
//! units wide. Text in render mode 3 is never drawn, so no outlines are
//! needed, and one tiny embedded font covers every character (Croatian
//! diacritics included); `/ToUnicode` gives the text. The same idea as
//! Tesseract's "GlyphLessFont".

/// Units per em, and the advance of the glyph.
pub(crate) const UNITS: u16 = 1000;
pub(crate) const ADVANCE: u16 = 500;
pub(crate) const ASCENT: i16 = 800;
pub(crate) const DESCENT: i16 = -220;
pub(crate) const NAME: &str = "GlyphLessFont";

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in data.chunks(4) {
        let mut w = [0u8; 4];
        w[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(w));
    }
    sum
}

fn head() -> Vec<u8> {
    let mut t = Vec::new();
    be32(&mut t, 0x0001_0000); // version
    be32(&mut t, 0x0001_0000); // fontRevision
    be32(&mut t, 0); // checkSumAdjustment (set later)
    be32(&mut t, 0x5F0F_3CF5); // magic
    be16(&mut t, 0x000B); // flags: baseline at 0, lsb at 0, integer scaling
    be16(&mut t, UNITS);
    t.extend_from_slice(&[0; 16]); // created, modified
    be16(&mut t, 0); // xMin
    be16(&mut t, DESCENT as u16); // yMin
    be16(&mut t, ADVANCE); // xMax
    be16(&mut t, ASCENT as u16); // yMax
    be16(&mut t, 0); // macStyle
    be16(&mut t, 8); // lowestRecPPEM
    be16(&mut t, 2); // fontDirectionHint
    be16(&mut t, 0); // indexToLocFormat: short
    be16(&mut t, 0); // glyphDataFormat
    t
}

fn hhea() -> Vec<u8> {
    let mut t = Vec::new();
    be32(&mut t, 0x0001_0000);
    be16(&mut t, ASCENT as u16);
    be16(&mut t, DESCENT as u16);
    be16(&mut t, 0); // lineGap
    be16(&mut t, ADVANCE); // advanceWidthMax
    be16(&mut t, 0); // minLeftSideBearing
    be16(&mut t, 0); // minRightSideBearing
    be16(&mut t, 0); // xMaxExtent
    be16(&mut t, 1); // caretSlopeRise
    be16(&mut t, 0); // caretSlopeRun
    be16(&mut t, 0); // caretOffset
    t.extend_from_slice(&[0; 8]); // reserved
    be16(&mut t, 0); // metricDataFormat
    be16(&mut t, 2); // numberOfHMetrics
    t
}

fn maxp() -> Vec<u8> {
    let mut t = Vec::new();
    be32(&mut t, 0x0001_0000);
    be16(&mut t, 2); // numGlyphs
    for v in [0u16, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut t, v);
    }
    t
}

fn hmtx() -> Vec<u8> {
    let mut t = Vec::new();
    for _ in 0..2 {
        be16(&mut t, ADVANCE);
        be16(&mut t, 0);
    }
    t
}

fn cmap() -> Vec<u8> {
    // One format 4 subtable holding only the closing segment: the PDF maps
    // codes to glyphs itself (`/CIDToGIDMap`).
    let mut t = Vec::new();
    be16(&mut t, 0);
    be16(&mut t, 1);
    be16(&mut t, 3); // Windows
    be16(&mut t, 1); // Unicode BMP
    be32(&mut t, 12);
    be16(&mut t, 4); // format
    be16(&mut t, 24); // length
    be16(&mut t, 0); // language
    be16(&mut t, 2); // segCountX2
    be16(&mut t, 2); // searchRange
    be16(&mut t, 0); // entrySelector
    be16(&mut t, 0); // rangeShift
    be16(&mut t, 0xFFFF); // endCode
    be16(&mut t, 0); // reservedPad
    be16(&mut t, 0xFFFF); // startCode
    be16(&mut t, 1); // idDelta
    be16(&mut t, 0); // idRangeOffset
    t
}

fn post() -> Vec<u8> {
    let mut t = Vec::new();
    be32(&mut t, 0x0003_0000);
    be32(&mut t, 0); // italicAngle
    be16(&mut t, (-100i16) as u16);
    be16(&mut t, 50);
    be32(&mut t, 1); // isFixedPitch
    t.extend_from_slice(&[0; 16]);
    t
}

fn name() -> Vec<u8> {
    let records: [(u16, &str); 4] = [(1, NAME), (2, "Regular"), (4, NAME), (6, NAME)];
    let mut strings = Vec::new();
    let mut t = Vec::new();
    be16(&mut t, 0);
    be16(&mut t, records.len() as u16);
    be16(&mut t, 6 + 12 * records.len() as u16);
    for (id, s) in records {
        let utf16: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        be16(&mut t, 3);
        be16(&mut t, 1);
        be16(&mut t, 0x0409);
        be16(&mut t, id);
        be16(&mut t, utf16.len() as u16);
        be16(&mut t, strings.len() as u16);
        strings.extend_from_slice(&utf16);
    }
    t.extend_from_slice(&strings);
    t
}

fn os2() -> Vec<u8> {
    let mut t = Vec::new();
    be16(&mut t, 1); // version
    be16(&mut t, ADVANCE); // xAvgCharWidth
    be16(&mut t, 400); // usWeightClass
    be16(&mut t, 5); // usWidthClass
    be16(&mut t, 0); // fsType: installable
    for v in [650u16, 600, 0, 75, 650, 600, 0, 350, 50, 260] {
        be16(&mut t, v); // sub/superscript sizes, strikeout
    }
    be16(&mut t, 0); // sFamilyClass
    t.extend_from_slice(&[0; 10]); // panose
    t.extend_from_slice(&[0; 16]); // ulUnicodeRange1-4
    t.extend_from_slice(b"PDFR"); // achVendID
    be16(&mut t, 0x0040); // fsSelection: regular
    be16(&mut t, 0x0020); // usFirstCharIndex
    be16(&mut t, 0xFFFF); // usLastCharIndex
    be16(&mut t, ASCENT as u16); // sTypoAscender
    be16(&mut t, DESCENT as u16); // sTypoDescender
    be16(&mut t, 0); // sTypoLineGap
    be16(&mut t, ASCENT as u16); // usWinAscent
    be16(&mut t, (-DESCENT) as u16); // usWinDescent
    be32(&mut t, 1); // ulCodePageRange1: Latin 1
    be32(&mut t, 0);
    t
}

/// The font program (a complete, valid TrueType file of two empty glyphs).
pub(crate) fn font_program() -> Vec<u8> {
    let tables: [(&[u8; 4], Vec<u8>); 10] = [
        (b"OS/2", os2()),
        (b"cmap", cmap()),
        // Both glyphs are empty (equal `loca` offsets); four bytes of
        // padding so the table is not empty.
        (b"glyf", vec![0; 4]),
        (b"head", head()),
        (b"hhea", hhea()),
        (b"hmtx", hmtx()),
        (b"loca", vec![0; 6]),
        (b"maxp", maxp()),
        (b"name", name()),
        (b"post", post()),
    ];
    let n = tables.len() as u16;
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, n);
    let pow = 1u16 << (15 - n.leading_zeros() as u16);
    be16(&mut out, pow * 16); // searchRange
    be16(&mut out, pow.trailing_zeros() as u16); // entrySelector
    be16(&mut out, n * 16 - pow * 16); // rangeShift
    let mut offset = 12 + 16 * n as u32;
    let mut body = Vec::new();
    let mut head_at = 0;
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        be32(&mut out, checksum(data));
        be32(&mut out, offset);
        be32(&mut out, data.len() as u32);
        if *tag == b"head" {
            head_at = 12 + 16 * n as usize + body.len();
        }
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * n as u32 + body.len() as u32;
    }
    out.extend_from_slice(&body);
    let adjust = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out[head_at + 8..head_at + 12].copy_from_slice(&adjust.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_is_valid_truetype() {
        let data = font_program();
        assert!(data.len() < 1024, "{}", data.len());
        let face = ttf_parser::Face::parse(&data, 0).expect("parses");
        assert_eq!(face.number_of_glyphs(), 2);
        assert_eq!(face.units_per_em(), UNITS);
        assert_eq!(face.glyph_hor_advance(ttf_parser::GlyphId(1)), Some(ADVANCE));
        assert_eq!(face.ascender(), ASCENT);
        assert_eq!(face.descender(), DESCENT);
        assert!(face.outline_glyph(ttf_parser::GlyphId(1), &mut Nop).is_none());
        // The whole file sums to the magic number.
        assert_eq!(checksum(&data), 0xB1B0_AFBA);
        let names: Vec<String> = face.names().into_iter().filter_map(|n| n.to_string()).collect();
        assert!(names.iter().any(|n| n == NAME), "{names:?}");
    }

    struct Nop;
    impl ttf_parser::OutlineBuilder for Nop {
        fn move_to(&mut self, _: f32, _: f32) {}
        fn line_to(&mut self, _: f32, _: f32) {}
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        fn close(&mut self) {}
    }
}
