//! A baseline TIFF 6.0 writer: one or more pages (a chain of image file
//! directories), bilevel, 8-bit gray or RGB, uncompressed, PackBits,
//! Deflate (Adobe, with horizontal differencing for 8-bit samples) or, for
//! bilevel pages, CCITT Group 4; the resolution in dots per inch. Little
//! endian, one strip per page.

use crate::ccitt_enc::encode_g4_packed;

/// Samples of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TiffPixels {
    /// One bit per pixel, rows padded to bytes, MSB first, a set bit black
    /// (written as WhiteIsZero).
    Bilevel,
    /// One byte per pixel, 0 black.
    Gray,
    /// Three bytes per pixel.
    Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TiffCompression {
    None,
    PackBits,
    #[default]
    Deflate,
    /// CCITT Group 4 for bilevel pages (Deflate for the others).
    Group4,
}

/// One page of a TIFF file.
#[derive(Debug, Clone, Copy)]
pub struct TiffPage<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: TiffPixels,
    pub data: &'a [u8],
    /// Dots per inch, horizontally and vertically.
    pub dpi: (f64, f64),
}

impl TiffPage<'_> {
    fn row_bytes(&self) -> usize {
        let w = self.width as usize;
        match self.pixels {
            TiffPixels::Bilevel => w.div_ceil(8),
            TiffPixels::Gray => w,
            TiffPixels::Rgb => w * 3,
        }
    }
}

/// PackBits (TIFF 6.0 section 9) of `data`, row by row (runs never cross
/// rows, as the specification asks).
pub(crate) fn packbits(data: &[u8], row: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 64 + 8);
    for r in data.chunks(row.max(1)) {
        let mut i = 0;
        while i < r.len() {
            // A run of at least 3 equal bytes (2 at the end of a row).
            let mut run = 1;
            while i + run < r.len() && run < 128 && r[i + run] == r[i] {
                run += 1;
            }
            if run >= 3 || (run == 2 && i + run == r.len()) {
                out.push((257 - run) as u8);
                out.push(r[i]);
                i += run;
                continue;
            }
            // Literals up to the next run of 3.
            let start = i;
            while i < r.len() && i - start < 128 {
                if i + 2 < r.len() && r[i] == r[i + 1] && r[i] == r[i + 2] {
                    break;
                }
                i += 1;
            }
            out.push((i - start - 1) as u8);
            out.extend_from_slice(&r[start..i]);
        }
    }
    out
}

/// Horizontal differencing (Predictor 2) of 8-bit samples, `n` per pixel.
fn difference(data: &[u8], row: usize, n: usize) -> Vec<u8> {
    let mut out = data.to_vec();
    for r in out.chunks_mut(row.max(1)) {
        for i in (n..r.len()).rev() {
            r[i] = r[i].wrapping_sub(r[i - n]);
        }
    }
    out
}

/// A rational of a resolution.
fn rational(v: f64) -> (u32, u32) {
    let v = if v.is_finite() && v > 0.0 { v } else { 72.0 };
    if (v - v.round()).abs() < 1e-6 && v <= u32::MAX as f64 {
        (v.round() as u32, 1)
    } else {
        ((v * 1000.0).round().min(u32::MAX as f64) as u32, 1000)
    }
}

struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    /// Little-endian bytes of the value(s).
    bytes: Vec<u8>,
}

fn short(tag: u16, v: &[u16]) -> Entry {
    Entry { tag, kind: 3, count: v.len() as u32, bytes: v.iter().flat_map(|x| x.to_le_bytes()).collect() }
}

fn long(tag: u16, v: u32) -> Entry {
    Entry { tag, kind: 4, count: 1, bytes: v.to_le_bytes().to_vec() }
}

/// `pages` as one TIFF file.
pub fn write_tiff(pages: &[TiffPage<'_>], compression: TiffCompression) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("no pages".into());
    }
    let mut out: Vec<u8> = b"II*\0\0\0\0\0".to_vec();
    // Where the offset of the next directory goes.
    let mut link = 4usize;
    let total = pages.len() as u16;
    for (i, p) in pages.iter().enumerate() {
        if p.width == 0 || p.height == 0 {
            return Err("an empty page".into());
        }
        let row = p.row_bytes();
        let len = row * p.height as usize;
        let samples = p.data.get(..len).ok_or("fewer samples than the page size says")?;
        let bilevel = p.pixels == TiffPixels::Bilevel;
        let (code, predictor, data): (u16, bool, Vec<u8>) = match compression {
            TiffCompression::None => (1, false, samples.to_vec()),
            TiffCompression::PackBits => (32773, false, packbits(samples, row)),
            TiffCompression::Group4 if bilevel => (4, false, encode_g4_packed(samples, p.width as usize, p.height as usize, true)),
            TiffCompression::Deflate | TiffCompression::Group4 => {
                if bilevel {
                    (8, false, crate::optimize::model::deflate_level(samples, 9))
                } else {
                    let n = if p.pixels == TiffPixels::Rgb { 3 } else { 1 };
                    (8, true, crate::optimize::model::deflate_level(&difference(samples, row, n), 9))
                }
            }
        };
        let strip = out.len() as u32;
        out.extend_from_slice(&data);
        if out.len() % 2 == 1 {
            out.push(0);
        }
        let (spp, bits, photometric): (u16, &[u16], u16) = match p.pixels {
            TiffPixels::Bilevel => (1, &[1], 0),
            TiffPixels::Gray => (1, &[8], 1),
            TiffPixels::Rgb => (3, &[8, 8, 8], 2),
        };
        let (xn, xd) = rational(p.dpi.0);
        let (yn, yd) = rational(p.dpi.1);
        let mut e = Vec::new();
        if total > 1 {
            e.push(long(254, 2));
        }
        e.push(long(256, p.width));
        e.push(long(257, p.height));
        e.push(short(258, bits));
        e.push(short(259, &[code]));
        e.push(short(262, &[photometric]));
        e.push(long(273, strip));
        e.push(short(277, &[spp]));
        e.push(long(278, p.height));
        e.push(long(279, data.len() as u32));
        e.push(Entry { tag: 282, kind: 5, count: 1, bytes: [xn.to_le_bytes(), xd.to_le_bytes()].concat() });
        e.push(Entry { tag: 283, kind: 5, count: 1, bytes: [yn.to_le_bytes(), yd.to_le_bytes()].concat() });
        e.push(short(284, &[1]));
        e.push(short(296, &[2]));
        if total > 1 {
            e.push(short(297, &[i as u16, total]));
        }
        e.push(Entry { tag: 305, kind: 2, count: 6, bytes: b"Velor\0".to_vec() });
        if predictor {
            e.push(short(317, &[2]));
        }
        // Values longer than four bytes, then the directory.
        let mut values: Vec<Option<u32>> = Vec::new();
        for en in &e {
            if en.bytes.len() > 4 {
                values.push(Some(out.len() as u32));
                out.extend_from_slice(&en.bytes);
                if out.len() % 2 == 1 {
                    out.push(0);
                }
            } else {
                values.push(None);
            }
        }
        let ifd = out.len() as u32;
        out[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
        out.extend_from_slice(&(e.len() as u16).to_le_bytes());
        for (en, off) in e.iter().zip(&values) {
            out.extend_from_slice(&en.tag.to_le_bytes());
            out.extend_from_slice(&en.kind.to_le_bytes());
            out.extend_from_slice(&en.count.to_le_bytes());
            match off {
                Some(o) => out.extend_from_slice(&o.to_le_bytes()),
                None => {
                    let mut v = en.bytes.clone();
                    v.resize(4, 0);
                    out.extend_from_slice(&v);
                }
            }
        }
        link = out.len();
        out.extend_from_slice(&[0; 4]);
        if out.len() > u32::MAX as usize {
            return Err("larger than 4 GB, the most a TIFF file can hold".into());
        }
    }
    Ok(out)
}

/// RGBA pixels (premultiplied over white or opaque) as 8-bit gray, by the
/// Rec. 601 luma weights.
pub fn rgba_to_gray(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).map(|p| ((u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114 + 500) / 1000) as u8).collect()
}

/// RGBA pixels as RGB (alpha dropped).
pub fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect()
}

/// Gray samples as packed bilevel rows: a pixel darker than `threshold`
/// (0..=255) is black (a set bit).
pub fn threshold_bits(gray: &[u8], width: usize, height: usize, threshold: u8) -> Vec<u8> {
    let stride = width.div_ceil(8);
    let mut out = vec![0u8; stride * height];
    for y in 0..height {
        for x in 0..width {
            if gray.get(y * width + x).is_some_and(|&g| g < threshold) {
                out[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod read {
    //! A minimal TIFF reader for the tests: the pages, their tags and
    //! their decoded samples.
    use std::collections::BTreeMap;

    pub(crate) struct Page {
        pub tags: BTreeMap<u16, Vec<u32>>,
        pub samples: Vec<u8>,
    }

    fn u16le(d: &[u8], o: usize) -> u16 {
        u16::from_le_bytes([d[o], d[o + 1]])
    }
    fn u32le(d: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
    }

    fn unpackbits(d: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < d.len() {
            let n = d[i] as i8;
            i += 1;
            if n >= 0 {
                out.extend_from_slice(&d[i..i + n as usize + 1]);
                i += n as usize + 1;
            } else if n != -128 {
                out.extend(std::iter::repeat_n(d[i], (1 - n as isize) as usize));
                i += 1;
            }
        }
        out
    }

    pub(crate) fn pages(d: &[u8]) -> Vec<Page> {
        assert_eq!(&d[..4], b"II*\0");
        let mut out = Vec::new();
        let mut ifd = u32le(d, 4) as usize;
        while ifd != 0 {
            assert_eq!(ifd % 2, 0, "directories start on a word boundary");
            let n = u16le(d, ifd) as usize;
            let mut tags = BTreeMap::new();
            let mut last = 0;
            for k in 0..n {
                let e = ifd + 2 + k * 12;
                let (tag, kind, count) = (u16le(d, e), u16le(d, e + 2), u32le(d, e + 4) as usize);
                assert!(tag > last, "tags in ascending order");
                last = tag;
                let size = match kind {
                    2 => 1,
                    3 => 2,
                    4 => 4,
                    5 => 8,
                    _ => panic!("type {kind}"),
                } * count;
                let at = if size <= 4 { e + 8 } else { u32le(d, e + 8) as usize };
                let vals: Vec<u32> = match kind {
                    2 => d[at..at + count].iter().map(|&b| u32::from(b)).collect(),
                    3 => (0..count).map(|i| u32::from(u16le(d, at + 2 * i))).collect(),
                    4 => (0..count).map(|i| u32le(d, at + 4 * i)).collect(),
                    _ => (0..count * 2).map(|i| u32le(d, at + 4 * i)).collect(),
                };
                tags.insert(tag, vals);
            }
            let (off, len) = (tags[&273][0] as usize, tags[&279][0] as usize);
            let raw = &d[off..off + len];
            let (w, h) = (tags[&256][0], tags[&257][0]);
            let spp = tags[&277][0] as usize;
            let bits = tags[&258][0];
            let mut samples = match tags[&259][0] {
                1 => raw.to_vec(),
                32773 => unpackbits(raw),
                8 => crate::optimize::model::inflate(raw).unwrap(),
                4 => {
                    // The vendored CCITT decoder, through hayro-syntax; it
                    // gives one byte per pixel, 0 black.
                    let dict = format!(
                        "/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} >>"
                    );
                    let luma = crate::jpeg_enc::check::decode(&dict, raw, w, h, 1).unwrap();
                    super::threshold_bits(&luma, w as usize, h as usize, 128)
                }
                c => panic!("compression {c}"),
            };
            if tags.get(&317) == Some(&vec![2]) {
                let row = w as usize * spp;
                for r in samples.chunks_mut(row) {
                    for i in spp..r.len() {
                        r[i] = r[i].wrapping_add(r[i - spp]);
                    }
                }
            }
            let row = if bits == 1 { (w as usize).div_ceil(8) } else { w as usize * spp };
            assert_eq!(samples.len(), row * h as usize);
            out.push(Page { tags, samples });
            let next = ifd + 2 + n * 12;
            ifd = u32le(d, next) as usize;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(w: usize, h: usize) -> Vec<u8> {
        (0..w * h).flat_map(|i| [(i % w * 255 / w.max(1)) as u8, (i / w * 7) as u8, if i % 5 == 0 { 255 } else { 3 }]).collect()
    }

    #[test]
    fn every_kind_and_compression_reads_back() {
        let (w, h) = (37usize, 23usize);
        let color = rgb(w, h);
        let gray: Vec<u8> = color.chunks(3).map(|c| c[0] / 2 + c[1] / 2).collect();
        let bits = threshold_bits(&gray, w, h, 100);
        for c in [TiffCompression::None, TiffCompression::PackBits, TiffCompression::Deflate, TiffCompression::Group4] {
            let pages = [
                TiffPage { width: w as u32, height: h as u32, pixels: TiffPixels::Rgb, data: &color, dpi: (300.0, 300.0) },
                TiffPage { width: w as u32, height: h as u32, pixels: TiffPixels::Gray, data: &gray, dpi: (150.0, 75.5) },
                TiffPage { width: w as u32, height: h as u32, pixels: TiffPixels::Bilevel, data: &bits, dpi: (200.0, 200.0) },
            ];
            let file = write_tiff(&pages, c).unwrap();
            let back = read::pages(&file);
            assert_eq!(back.len(), 3, "{c:?}");
            assert_eq!(back[0].samples, color, "{c:?}");
            assert_eq!(back[1].samples, gray, "{c:?}");
            assert_eq!(back[2].samples, bits, "{c:?}");
            assert_eq!(back[0].tags[&262], vec![2]);
            assert_eq!(back[2].tags[&262], vec![0]);
            assert_eq!(back[0].tags[&282], vec![300, 1]);
            assert_eq!(back[1].tags[&283], vec![75500, 1000]);
            assert_eq!(back[1].tags[&297], vec![1, 3]);
            assert_eq!(back[2].tags[&259], vec![if c == TiffCompression::Group4 { 4 } else { [1, 32773, 8, 8][c as usize] }]);
        }
    }

    #[test]
    fn single_pages_have_no_page_numbers() {
        let g = vec![7u8; 4];
        let file = write_tiff(&[TiffPage { width: 2, height: 2, pixels: TiffPixels::Gray, data: &g, dpi: (72.0, 72.0) }], TiffCompression::None).unwrap();
        let p = read::pages(&file);
        assert_eq!(p.len(), 1);
        assert!(!p[0].tags.contains_key(&297) && !p[0].tags.contains_key(&254));
        assert!(write_tiff(&[], TiffCompression::None).is_err());
    }

    #[test]
    fn packbits_matches_the_specification_example() {
        // TIFF 6.0, section 9.
        let data = [0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0x22, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA];
        let p = packbits(&data, data.len());
        assert_eq!(p, [0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A, 0xFD, 0xAA, 0x03, 0x80, 0x00, 0x2A, 0x22, 0xF7, 0xAA]);
        let long: Vec<u8> = (0..300).map(|i| if i < 200 { 5 } else { i as u8 }).collect();
        let back = super::read::pages(
            &write_tiff(&[TiffPage { width: 300, height: 1, pixels: TiffPixels::Gray, data: &long, dpi: (72.0, 72.0) }], TiffCompression::PackBits).unwrap(),
        );
        assert_eq!(back[0].samples, long);
    }
}
