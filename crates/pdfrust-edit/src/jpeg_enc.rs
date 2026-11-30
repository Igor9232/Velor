//! A baseline JPEG encoder (ITU-T T.81, JFIF 1.01): 8-bit grayscale and
//! YCbCr (4:4:4 or 4:2:0) from RGB, quality 1 to 100 by the IJG scaling of
//! the standard quantization tables (Annex K.1), the standard Huffman
//! tables (Annex K.3), a JFIF header with the resolution. The forward DCT
//! is the integer AAN algorithm (as libjpeg's `jfdctfst`, with 13-bit
//! constants and two extra bits of precision through the passes); its
//! scale factors are folded into the quantization divisors.
//!
//! CMYK is not encoded (Adobe's inverted CMYK conventions differ between
//! decoders): callers convert CMYK to RGB first or keep such images as
//! they are.

/// What the samples are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegColor {
    /// One 8-bit sample per pixel.
    Gray,
    /// Three 8-bit samples per pixel (R, G, B), stored as YCbCr.
    Rgb,
}

/// Chroma subsampling of colour images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Subsampling {
    /// Full-resolution chroma.
    S444,
    /// Chroma at half the width and height (the usual for photographs).
    #[default]
    S420,
}

/// How [`encode_jpeg`] encodes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JpegOptions {
    /// 1 (smallest) to 100 (best); values outside are clamped.
    pub quality: u8,
    pub subsampling: Subsampling,
    /// Resolution in dots per inch written into the JFIF header (`None`:
    /// an aspect ratio of 1:1 without a unit).
    pub dpi: Option<(u16, u16)>,
}

impl Default for JpegOptions {
    fn default() -> Self {
        Self { quality: 85, subsampling: Subsampling::S420, dpi: None }
    }
}

/// Annex K.1, Table K.1 (luminance), in natural (row-major) order.
const STD_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22,
    37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Annex K.1, Table K.2 (chrominance), natural order.
const STD_CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Zigzag position k -> natural index.
pub(crate) const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57,
    50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Annex K.3: the standard Huffman tables (code length counts 1..16, values).
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1,
    0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
    0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85,
    0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa,
    0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6,
    0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9,
    0xfa,
];
const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42,
    0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19,
    0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55,
    0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83,
    0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8,
    0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4,
    0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9,
    0xfa,
];

/// The standard table `base` scaled to `quality` as libjpeg does
/// (`jpeg_quality_scaling`), limited to baseline values (1..=255).
pub(crate) fn scaled_table(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut t = [0u16; 64];
    for (o, &b) in t.iter_mut().zip(base) {
        *o = ((u32::from(b) * scale + 50) / 100).clamp(1, 255) as u16;
    }
    t
}

/// Code and length of every symbol of a Huffman table (Annex C).
struct Huffman {
    code: [u16; 256],
    size: [u8; 256],
}

impl Huffman {
    fn new(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut h = Huffman { code: [0; 256], size: [0; 256] };
        let mut code = 0u16;
        let mut k = 0usize;
        for (len, &n) in bits.iter().enumerate() {
            for _ in 0..n {
                let v = vals[k] as usize;
                h.code[v] = code;
                h.size[v] = len as u8 + 1;
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        h
    }
}

/// Entropy-coded data with 0xFF bytes stuffed.
struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    #[inline]
    fn put(&mut self, code: u32, len: u32) {
        debug_assert!(len <= 16);
        self.acc = (self.acc << len) | (code & ((1u32 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            let b = (self.acc >> self.n) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0);
            }
        }
        self.acc &= (1u32 << self.n).wrapping_sub(1);
    }

    fn flush(&mut self) {
        if self.n > 0 {
            // Pad with ones (F.1.2.3).
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
    }
}

/// Number of bits of |v| (the magnitude category).
#[inline]
fn category(v: i32) -> u32 {
    32 - v.unsigned_abs().leading_zeros()
}

const CONST_BITS: i32 = 13;
const PASS_BITS: i32 = 2;
const C0_382683433: i32 = 3135; // round(0.382683433 * 8192)
const C0_541196100: i32 = 4433;
const C0_707106781: i32 = 5793;
const C1_306562965: i32 = 10703;

#[inline]
fn mul(x: i32, c: i32) -> i32 {
    (x * c + (1 << (CONST_BITS - 1))) >> CONST_BITS
}

/// One 1-D AAN pass over eight values `d[o + s * i]`.
#[inline]
fn aan(d: &mut [i32; 64], o: usize, s: usize) {
    let g = |i: usize| d[o + s * i];
    let (tmp0, tmp7) = (g(0) + g(7), g(0) - g(7));
    let (tmp1, tmp6) = (g(1) + g(6), g(1) - g(6));
    let (tmp2, tmp5) = (g(2) + g(5), g(2) - g(5));
    let (tmp3, tmp4) = (g(3) + g(4), g(3) - g(4));
    // Even part.
    let (tmp10, tmp13) = (tmp0 + tmp3, tmp0 - tmp3);
    let (tmp11, tmp12) = (tmp1 + tmp2, tmp1 - tmp2);
    d[o] = tmp10 + tmp11;
    d[o + 4 * s] = tmp10 - tmp11;
    let z1 = mul(tmp12 + tmp13, C0_707106781);
    d[o + 2 * s] = tmp13 + z1;
    d[o + 6 * s] = tmp13 - z1;
    // Odd part.
    let tmp10 = tmp4 + tmp5;
    let tmp11 = tmp5 + tmp6;
    let tmp12 = tmp6 + tmp7;
    let z5 = mul(tmp10 - tmp12, C0_382683433);
    let z2 = mul(tmp10, C0_541196100) + z5;
    let z4 = mul(tmp12, C1_306562965) + z5;
    let z3 = mul(tmp11, C0_707106781);
    let z11 = tmp7 + z3;
    let z13 = tmp7 - z3;
    d[o + 5 * s] = z13 + z2;
    d[o + 3 * s] = z13 - z2;
    d[o + s] = z11 + z4;
    d[o + 7 * s] = z11 - z4;
}

/// Forward DCT of a block of level-shifted samples (natural order): the
/// coefficients scaled by `8 * aan[u] * aan[v] * 2^PASS_BITS`.
fn fdct(block: &mut [i32; 64]) {
    for v in block.iter_mut() {
        *v <<= PASS_BITS;
    }
    for r in 0..8 {
        aan(block, r * 8, 1);
    }
    for c in 0..8 {
        aan(block, c, 8);
    }
}

/// Reciprocals of the quantization divisors of `table`, natural order,
/// with the AAN scale factors folded in.
fn reciprocals(table: &[u16; 64]) -> [f32; 64] {
    let mut aan = [1.0f64; 8];
    for (k, a) in aan.iter_mut().enumerate().skip(1) {
        *a = (k as f64 * std::f64::consts::PI / 16.0).cos() * std::f64::consts::SQRT_2;
    }
    let mut r = [0f32; 64];
    for i in 0..64 {
        let (row, col) = (i / 8, i % 8);
        let d = f64::from(table[i]) * aan[row] * aan[col] * 8.0 * f64::from(1 << PASS_BITS);
        r[i] = (1.0 / d) as f32;
    }
    r
}

struct Component {
    /// Huffman tables and quantization reciprocals of the component.
    dc: Huffman,
    ac: Huffman,
    recip: [f32; 64],
    pred: i32,
}

impl Component {
    fn encode(&mut self, bits: &mut Bits, block: &mut [i32; 64]) {
        fdct(block);
        let mut q = [0i32; 64];
        for (k, &n) in ZIGZAG.iter().enumerate() {
            q[k] = (block[n] as f32 * self.recip[n]).round() as i32;
        }
        // Baseline limits (Table F.1, F.2): DC differences of category 11 at
        // most, AC values of category 10; rounding never needs more.
        q[0] = q[0].clamp(-1024, 1023);
        for v in &mut q[1..] {
            *v = (*v).clamp(-1023, 1023);
        }
        let diff = q[0] - self.pred;
        self.pred = q[0];
        let s = category(diff);
        bits.put(u32::from(self.dc.code[s as usize]), u32::from(self.dc.size[s as usize]));
        if s > 0 {
            let v = if diff < 0 { diff - 1 } else { diff };
            bits.put(v as u32, s);
        }
        let mut run = 0u32;
        for &v in &q[1..] {
            if v == 0 {
                run += 1;
                continue;
            }
            while run >= 16 {
                bits.put(u32::from(self.ac.code[0xF0]), u32::from(self.ac.size[0xF0]));
                run -= 16;
            }
            let s = category(v);
            let sym = ((run << 4) | s) as usize;
            bits.put(u32::from(self.ac.code[sym]), u32::from(self.ac.size[sym]));
            let vb = if v < 0 { v - 1 } else { v };
            bits.put(vb as u32, s);
            run = 0;
        }
        if run > 0 {
            bits.put(u32::from(self.ac.code[0]), u32::from(self.ac.size[0]));
        }
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

fn dht(body: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
    body.push(class_id);
    body.extend_from_slice(bits);
    body.extend_from_slice(vals);
}

/// `pixels` (`width * height` pixels of `color`, rows top to bottom) as a
/// baseline JFIF file.
pub fn encode_jpeg(pixels: &[u8], width: u32, height: u32, color: JpegColor, opts: &JpegOptions) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("an empty image".into());
    }
    if width > 65535 || height > 65535 {
        return Err("larger than 65535 pixels, the most a JPEG can hold".into());
    }
    let channels = match color {
        JpegColor::Gray => 1,
        JpegColor::Rgb => 3,
    };
    let (w, h) = (width as usize, height as usize);
    if pixels.len() < w * h * channels {
        return Err("fewer samples than the size says".into());
    }
    let quality = opts.quality.clamp(1, 100);
    let luma = scaled_table(&STD_LUMA, quality);
    let chroma = scaled_table(&STD_CHROMA, quality);

    let mut out = Vec::with_capacity(w * h / 4 + 1024);
    out.extend_from_slice(&[0xFF, 0xD8]);
    // APP0 JFIF 1.01.
    let (units, dx, dy) = match opts.dpi {
        Some((x, y)) if x > 0 && y > 0 => (1u8, x, y),
        _ => (0u8, 1, 1),
    };
    let mut app0 = b"JFIF\0\x01\x01".to_vec();
    app0.push(units);
    app0.extend_from_slice(&dx.to_be_bytes());
    app0.extend_from_slice(&dy.to_be_bytes());
    app0.extend_from_slice(&[0, 0]);
    segment(&mut out, 0xE0, &app0);
    // DQT: the tables in zigzag order, 8-bit precision.
    let mut dqt = Vec::new();
    let tables: &[&[u16; 64]] = if channels == 1 { &[&luma] } else { &[&luma, &chroma] };
    for (id, t) in tables.iter().enumerate() {
        dqt.push(id as u8);
        dqt.extend(ZIGZAG.iter().map(|&n| t[n] as u8));
    }
    segment(&mut out, 0xDB, &dqt);
    // SOF0.
    let sub = matches!(color, JpegColor::Rgb) && opts.subsampling == Subsampling::S420;
    let mut sof = vec![8];
    sof.extend_from_slice(&(height as u16).to_be_bytes());
    sof.extend_from_slice(&(width as u16).to_be_bytes());
    sof.push(channels as u8);
    for c in 0..channels {
        let hv = if c == 0 && sub { 0x22 } else { 0x11 };
        sof.extend_from_slice(&[c as u8 + 1, hv, u8::from(c > 0)]);
    }
    segment(&mut out, 0xC0, &sof);
    // DHT.
    let mut dh = Vec::new();
    dht(&mut dh, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    dht(&mut dh, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    if channels == 3 {
        dht(&mut dh, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
        dht(&mut dh, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);
    }
    segment(&mut out, 0xC4, &dh);
    // SOS.
    let mut sos = vec![channels as u8];
    for c in 0..channels {
        sos.extend_from_slice(&[c as u8 + 1, if c == 0 { 0x00 } else { 0x11 }]);
    }
    sos.extend_from_slice(&[0, 63, 0]);
    segment(&mut out, 0xDA, &sos);

    let mut bits = Bits { out, acc: 0, n: 0 };
    let mut comps: Vec<Component> = (0..channels)
        .map(|c| {
            let chroma_c = c > 0;
            Component {
                dc: if chroma_c { Huffman::new(&DC_CHROMA_BITS, &DC_CHROMA_VALS) } else { Huffman::new(&DC_LUMA_BITS, &DC_LUMA_VALS) },
                ac: if chroma_c { Huffman::new(&AC_CHROMA_BITS, &AC_CHROMA_VALS) } else { Huffman::new(&AC_LUMA_BITS, &AC_LUMA_VALS) },
                recip: reciprocals(if chroma_c { &chroma } else { &luma }),
                pred: 0,
            }
        })
        .collect();

    // Planes (level-shifted later), as i16: Y (or gray), Cb, Cr.
    let planes: Vec<Vec<u8>> = match color {
        JpegColor::Gray => vec![pixels[..w * h].to_vec()],
        JpegColor::Rgb => {
            let (mut y, mut cb, mut cr) = (vec![0u8; w * h], vec![0u8; w * h], vec![0u8; w * h]);
            for (i, p) in pixels[..w * h * 3].chunks_exact(3).enumerate() {
                let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
                // JFIF conversion, 16-bit fixed point.
                y[i] = ((19595 * r + 38470 * g + 7471 * b + 32768) >> 16).clamp(0, 255) as u8;
                cb[i] = ((-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 32768) >> 16).clamp(0, 255) as u8;
                cr[i] = ((32768 * r - 27439 * g - 5329 * b + (128 << 16) + 32768) >> 16).clamp(0, 255) as u8;
            }
            vec![y, cb, cr]
        }
    };
    // A sample with coordinates clamped into the image (edge replication).
    let at = |p: &[u8], x: usize, y: usize| -> i32 { i32::from(p[y.min(h - 1) * w + x.min(w - 1)]) };
    let mut block = [0i32; 64];
    if sub {
        let (mw, mh) = (w.div_ceil(16), h.div_ceil(16));
        for my in 0..mh {
            for mx in 0..mw {
                for (bx, by) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                    for (i, v) in block.iter_mut().enumerate() {
                        *v = at(&planes[0], mx * 16 + bx + i % 8, my * 16 + by + i / 8) - 128;
                    }
                    comps[0].encode(&mut bits, &mut block);
                }
                for c in 1..3 {
                    for (i, v) in block.iter_mut().enumerate() {
                        let (x, y) = (mx * 16 + 2 * (i % 8), my * 16 + 2 * (i / 8));
                        let p = &planes[c];
                        let s = at(p, x, y) + at(p, x + 1, y) + at(p, x, y + 1) + at(p, x + 1, y + 1);
                        *v = ((s + 2) >> 2) - 128;
                    }
                    comps[c].encode(&mut bits, &mut block);
                }
            }
        }
    } else {
        let (bw, bh) = (w.div_ceil(8), h.div_ceil(8));
        for by in 0..bh {
            for bx in 0..bw {
                for (c, comp) in comps.iter_mut().enumerate() {
                    for (i, v) in block.iter_mut().enumerate() {
                        *v = at(&planes[c], bx * 8 + i % 8, by * 8 + i / 8) - 128;
                    }
                    comp.encode(&mut bits, &mut block);
                }
            }
        }
    }
    bits.flush();
    let mut out = bits.out;
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

/// The quality (1..=100, as [`scaled_table`] would give) that the first
/// (luminance) quantization table of a JPEG file comes closest to, by the
/// average ratio to the standard table; `None` if the file has no 8-bit
/// table of 64 values before its first scan.
pub fn jpeg_quality(data: &[u8]) -> Option<u8> {
    let table = first_table(data)?;
    // The scaled standard table closest to it (relative differences, so
    // that small divisors count as much as large ones).
    let mut best = (f64::INFINITY, 100u8);
    for q in 1..=100u8 {
        let t = scaled_table(&STD_LUMA, q);
        let d: f64 = ZIGZAG.iter().enumerate().map(|(k, &n)| (f64::from(table[k]).ln() - f64::from(t[n]).ln()).abs()).sum();
        if d < best.0 {
            best = (d, q);
        }
    }
    Some(best.1)
}

/// The first quantization table of a JPEG (zigzag order).
fn first_table(d: &[u8]) -> Option<[u16; 64]> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if m == 0xFF || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = usize::from(u16::from_be_bytes([d[i + 2], d[i + 3]]));
        let seg = d.get(i + 4..i + 2 + len)?;
        match m {
            0xDB => {
                let pq = seg.first()? >> 4;
                let mut t = [0u16; 64];
                for (k, v) in t.iter_mut().enumerate() {
                    *v = if pq == 0 { u16::from(*seg.get(1 + k)?) } else { u16::from_be_bytes([*seg.get(1 + 2 * k)?, *seg.get(2 + 2 * k)?]) };
                }
                return t.iter().all(|&v| v > 0).then_some(t);
            }
            0xDA => return None,
            _ => {}
        }
        i += 2 + len;
    }
    None
}

#[cfg(test)]
pub(crate) mod check {
    //! Decoding through hayro-syntax (zune-jpeg for DCT, hayro-ccitt for
    //! fax data): an independent decoder for the encoders of this crate.
    use hayro_syntax::object::stream::ImageDecodeParams;
    use hayro_syntax::object::{ObjectIdentifier, Stream};
    use hayro_syntax::Pdf;

    /// A file with one stream object (`dict`: its entries without
    /// /Length) and `data`.
    pub(crate) fn pdf_with_stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut f = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        offsets.push(f.len());
        f.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets.push(f.len());
        f.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
        offsets.push(f.len());
        f.extend_from_slice(format!("3 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes());
        f.extend_from_slice(data);
        f.extend_from_slice(b"\nendstream\nendobj\n");
        let xref = f.len();
        f.extend_from_slice(b"xref\n0 4\n0000000000 65535 f\r\n");
        for o in offsets {
            f.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        f.extend_from_slice(format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        f
    }

    /// The decoded data of an image stream with `dict` and `data`
    /// (`w x h`, `n` components).
    pub(crate) fn decode(dict: &str, data: &[u8], w: u32, h: u32, n: u8) -> Option<Vec<u8>> {
        let pdf = Pdf::new(pdf_with_stream(dict, data)).ok()?;
        let s = pdf.xref().get::<Stream<'_>>(ObjectIdentifier::new(3, 0))?;
        let params = ImageDecodeParams { width: w, height: h, bpc: Some(8), num_components: Some(n), ..Default::default() };
        s.decoded_image(&params).ok().map(|c| c.data.into_owned())
    }

    /// A JPEG decoded: its samples.
    pub(crate) fn decode_jpeg(jpeg: &[u8], w: u32, h: u32, components: u32) -> Option<Vec<u8>> {
        let cs = if components == 1 { "/DeviceGray" } else { "/DeviceRGB" };
        let dict = format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {cs} /BitsPerComponent 8 /Filter /DCTDecode");
        decode(&dict, jpeg, w, h, components as u8)
    }

    pub(crate) fn psnr(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let se: f64 = a.iter().zip(b).map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2)).sum();
        let mse = se / a.len() as f64;
        if mse == 0.0 {
            return 99.0;
        }
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::check::{decode_jpeg, psnr};
    use super::*;

    /// A smooth test picture with an edge and some texture.
    fn picture(w: usize, h: usize) -> Vec<u8> {
        let mut p = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f64 / w.max(1) as f64;
                let fy = y as f64 / h.max(1) as f64;
                let r = 255.0 * fx;
                let g = 128.0 + 100.0 * (fx * 6.0 + fy * 3.0).sin();
                let b = if x > w / 2 { 200.0 } else { 40.0 + 150.0 * fy };
                p.extend_from_slice(&[r as u8, g.clamp(0.0, 255.0) as u8, b as u8]);
            }
        }
        p
    }

    fn gray(rgb: &[u8]) -> Vec<u8> {
        rgb.chunks_exact(3).map(|c| ((u32::from(c[0]) * 3 + u32::from(c[1]) * 6 + u32::from(c[2])) / 10) as u8).collect()
    }

    fn roundtrip(w: usize, h: usize, color: JpegColor, q: u8, sub: Subsampling) -> f64 {
        let rgb = picture(w, h);
        let px = if color == JpegColor::Gray { gray(&rgb) } else { rgb };
        roundtrip_px(&px, w, h, color, q, sub)
    }

    fn roundtrip_px(px: &[u8], w: usize, h: usize, color: JpegColor, q: u8, sub: Subsampling) -> f64 {
        let opts = JpegOptions { quality: q, subsampling: sub, dpi: Some((150, 150)) };
        let jpeg = encode_jpeg(px, w as u32, h as u32, color, &opts).unwrap();
        let n = if color == JpegColor::Gray { 1 } else { 3 };
        let back = decode_jpeg(&jpeg, w as u32, h as u32, n).expect("the vendored decoder reads it");
        assert_eq!(back.len(), px.len(), "{w}x{h} {color:?} q{q}");
        psnr(px, &back)
    }

    #[test]
    fn decodes_with_good_quality() {
        for (q, min) in [(10u8, 24.0), (50, 30.0), (75, 33.0), (90, 36.0), (100, 42.0)] {
            let g = roundtrip(64, 48, JpegColor::Gray, q, Subsampling::S444);
            assert!(g > min, "gray q{q}: {g:.1} dB");
            let c = roundtrip(64, 48, JpegColor::Rgb, q, Subsampling::S444);
            assert!(c > min - 1.0, "rgb 4:4:4 q{q}: {c:.1} dB");
            let s = roundtrip(64, 48, JpegColor::Rgb, q, Subsampling::S420);
            assert!(s > (min - 4.0).min(30.0), "rgb 4:2:0 q{q}: {s:.1} dB");
        }
    }

    #[test]
    fn odd_sizes_and_extreme_qualities() {
        for (w, h) in [(1, 1), (7, 3), (9, 17), (17, 9), (33, 1), (1, 40), (100, 75)] {
            for q in [1u8, 100] {
                for (c, s) in [(JpegColor::Gray, Subsampling::S444), (JpegColor::Rgb, Subsampling::S444), (JpegColor::Rgb, Subsampling::S420)] {
                    // Subsampled chroma loses the colour detail of a few
                    // pixels by design: there the colours are flat (gray
                    // pixels as RGB) and only the edge handling is tested.
                    let p = if s == Subsampling::S420 {
                        let g: Vec<u8> = gray(&picture(w, h)).iter().flat_map(|&v| [v, v, v]).collect();
                        roundtrip_px(&g, w, h, c, q, s)
                    } else {
                        roundtrip(w, h, c, q, s)
                    };
                    // Quality 1 is very lossy, but the result must decode
                    // to an image of the right size and resemble it.
                    let min = if q == 1 { 10.0 } else { 30.0 };
                    assert!(p > min, "{w}x{h} {c:?} {s:?} q{q}: {p:.1} dB");
                }
            }
        }
    }

    #[test]
    fn flat_images_are_exact_and_small() {
        let px = vec![200u8; 64 * 64 * 3];
        let jpeg = encode_jpeg(&px, 64, 64, JpegColor::Rgb, &JpegOptions::default()).unwrap();
        assert!(jpeg.len() < 800, "{}", jpeg.len());
        let back = decode_jpeg(&jpeg, 64, 64, 3).unwrap();
        assert!(back.iter().all(|&v| v.abs_diff(200) <= 1));
    }

    #[test]
    fn headers_say_size_resolution_and_quality() {
        let px = vec![10u8; 30 * 20];
        let jpeg = encode_jpeg(&px, 30, 20, JpegColor::Gray, &JpegOptions { quality: 60, dpi: Some((300, 200)), ..Default::default() }).unwrap();
        assert_eq!(&jpeg[6..11], b"JFIF\0");
        assert_eq!(jpeg[13], 1);
        assert_eq!(u16::from_be_bytes([jpeg[14], jpeg[15]]), 300);
        assert_eq!(u16::from_be_bytes([jpeg[16], jpeg[17]]), 200);
        for q in [5u8, 30, 50, 60, 85, 95, 100] {
            let j = encode_jpeg(&px, 30, 20, JpegColor::Gray, &JpegOptions { quality: q, ..Default::default() }).unwrap();
            let e = jpeg_quality(&j).unwrap();
            assert!(e.abs_diff(q) <= 2, "q{q} estimated {e}");
        }
        assert!(encode_jpeg(&px, 0, 20, JpegColor::Gray, &JpegOptions::default()).is_err());
        assert!(encode_jpeg(&px[..10], 30, 20, JpegColor::Gray, &JpegOptions::default()).is_err());
    }

    #[test]
    fn noise_survives_at_high_quality() {
        // Worst case for the entropy coder (long codes, 0xFF stuffing).
        let mut s = 12345u32;
        let px: Vec<u8> = (0..40 * 40 * 3)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (s >> 16) as u8
            })
            .collect();
        let jpeg = encode_jpeg(&px, 40, 40, JpegColor::Rgb, &JpegOptions { quality: 100, subsampling: Subsampling::S444, dpi: None }).unwrap();
        let back = decode_jpeg(&jpeg, 40, 40, 3).unwrap();
        let p = psnr(&px, &back);
        assert!(p > 38.0, "{p:.1} dB");
    }

    /// Encoding speed, printed with `cargo test -p pdfrust-edit --release
    /// jpeg_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn jpeg_speed() {
        let (w, h) = (3000usize, 2000usize);
        let px = picture(w, h);
        for sub in [Subsampling::S420, Subsampling::S444] {
            let t0 = std::time::Instant::now();
            let j = encode_jpeg(&px, w as u32, h as u32, JpegColor::Rgb, &JpegOptions { quality: 85, subsampling: sub, dpi: None }).unwrap();
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            println!("{w}x{h} {sub:?} q85: {} bytes in {ms:.0} ms ({:.1} Mpx/s)", j.len(), (w * h) as f64 / ms / 1e3);
        }
        for q in [10u8, 50, 75, 90, 100] {
            let rgb = picture(256, 256);
            let j = encode_jpeg(&rgb, 256, 256, JpegColor::Rgb, &JpegOptions { quality: q, subsampling: Subsampling::S444, dpi: None }).unwrap();
            let back = decode_jpeg(&j, 256, 256, 3).unwrap();
            println!("q{q}: {} bytes, {:.1} dB", j.len(), psnr(&rgb, &back));
        }
    }
}
