//! CCITT Group 4 (ITU-T T.6, "MMR") encoding of bilevel images, for TIFF
//! (`Compression` 4) and PDF (`/CCITTFaxDecode` with `/K -1`): each row
//! coded against the previous one (the first against an imaginary white
//! row) in pass, vertical and horizontal modes, no EOLs, the block ended
//! with EOFB, rows not byte-aligned. The run-length code tables are those
//! of T.4 Tables 2 and 3 (the same values the vendored decoder reads).

const WHITE_TERMINATING: [(u8, u16); 64] = [
    (8, 0x35), (6, 0x7), (4, 0x7), (4, 0x8), (4, 0xb), (4, 0xc), (4, 0xe), (4, 0xf), (5, 0x13), (5, 0x14), (5, 0x7), (5, 0x8), (6, 0x8),
    (6, 0x3), (6, 0x34), (6, 0x35), (6, 0x2a), (6, 0x2b), (7, 0x27), (7, 0xc), (7, 0x8), (7, 0x17), (7, 0x3), (7, 0x4), (7, 0x28), (7, 0x2b),
    (7, 0x13), (7, 0x24), (7, 0x18), (8, 0x2), (8, 0x3), (8, 0x1a), (8, 0x1b), (8, 0x12), (8, 0x13), (8, 0x14), (8, 0x15), (8, 0x16),
    (8, 0x17), (8, 0x28), (8, 0x29), (8, 0x2a), (8, 0x2b), (8, 0x2c), (8, 0x2d), (8, 0x4), (8, 0x5), (8, 0xa), (8, 0xb), (8, 0x52), (8, 0x53),
    (8, 0x54), (8, 0x55), (8, 0x24), (8, 0x25), (8, 0x58), (8, 0x59), (8, 0x5a), (8, 0x5b), (8, 0x4a), (8, 0x4b), (8, 0x32), (8, 0x33),
    (8, 0x34),
];
/// 64, 128, ... 1728.
const WHITE_MAKEUP: [(u8, u16); 27] = [
    (5, 0x1b), (5, 0x12), (6, 0x17), (7, 0x37), (8, 0x36), (8, 0x37), (8, 0x64), (8, 0x65), (8, 0x68), (8, 0x67), (9, 0xcc), (9, 0xcd),
    (9, 0xd2), (9, 0xd3), (9, 0xd4), (9, 0xd5), (9, 0xd6), (9, 0xd7), (9, 0xd8), (9, 0xd9), (9, 0xda), (9, 0xdb), (9, 0x98), (9, 0x99),
    (9, 0x9a), (6, 0x18), (9, 0x9b),
];
const BLACK_TERMINATING: [(u8, u16); 64] = [
    (10, 0x37), (3, 0x2), (2, 0x3), (2, 0x2), (3, 0x3), (4, 0x3), (4, 0x2), (5, 0x3), (6, 0x5), (6, 0x4), (7, 0x4), (7, 0x5), (7, 0x7),
    (8, 0x4), (8, 0x7), (9, 0x18), (10, 0x17), (10, 0x18), (10, 0x8), (11, 0x67), (11, 0x68), (11, 0x6c), (11, 0x37), (11, 0x28), (11, 0x17),
    (11, 0x18), (12, 0xca), (12, 0xcb), (12, 0xcc), (12, 0xcd), (12, 0x68), (12, 0x69), (12, 0x6a), (12, 0x6b), (12, 0xd2), (12, 0xd3),
    (12, 0xd4), (12, 0xd5), (12, 0xd6), (12, 0xd7), (12, 0x6c), (12, 0x6d), (12, 0xda), (12, 0xdb), (12, 0x54), (12, 0x55), (12, 0x56),
    (12, 0x57), (12, 0x64), (12, 0x65), (12, 0x52), (12, 0x53), (12, 0x24), (12, 0x37), (12, 0x38), (12, 0x27), (12, 0x28), (12, 0x58),
    (12, 0x59), (12, 0x2b), (12, 0x2c), (12, 0x5a), (12, 0x66), (12, 0x67),
];
const BLACK_MAKEUP: [(u8, u16); 27] = [
    (10, 0xf), (12, 0xc8), (12, 0xc9), (12, 0x5b), (12, 0x33), (12, 0x34), (12, 0x35), (13, 0x6c), (13, 0x6d), (13, 0x4a), (13, 0x4b),
    (13, 0x4c), (13, 0x4d), (13, 0x72), (13, 0x73), (13, 0x74), (13, 0x75), (13, 0x76), (13, 0x77), (13, 0x52), (13, 0x53), (13, 0x54),
    (13, 0x55), (13, 0x5a), (13, 0x5b), (13, 0x64), (13, 0x65),
];
/// 1792, 1856, ... 2560 (both colours).
const COMMON_MAKEUP: [(u8, u16); 13] = [
    (11, 0x8), (11, 0xc), (11, 0xd), (12, 0x12), (12, 0x13), (12, 0x14), (12, 0x15), (12, 0x16), (12, 0x17), (12, 0x1c), (12, 0x1d),
    (12, 0x1e), (12, 0x1f),
];

/// Vertical mode codes by `b1 - a1 + 3`: VR3, VR2, VR1, V0, VL1, VL2, VL3.
const VERTICAL: [(u8, u16); 7] = [(7, 0x03), (6, 0x03), (3, 0x03), (1, 0x1), (3, 0x2), (6, 0x02), (7, 0x02)];
const PASS: (u8, u16) = (4, 0x1);
const HORIZONTAL: (u8, u16) = (3, 0x1);
const EOL: (u8, u16) = (12, 0x1);

struct Writer {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Writer {
    fn put(&mut self, (len, code): (u8, u16)) {
        let len = u32::from(len);
        self.acc = (self.acc << len) | u32::from(code);
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
        self.acc &= (1u32 << self.n) - 1;
    }

    /// A run of `len` pixels of one colour: make-up codes, then a
    /// terminating code.
    fn run(&mut self, mut len: usize, black: bool) {
        let (term, makeup) = if black { (&BLACK_TERMINATING, &BLACK_MAKEUP) } else { (&WHITE_TERMINATING, &WHITE_MAKEUP) };
        while len >= 2560 {
            self.put(COMMON_MAKEUP[12]);
            len -= 2560;
        }
        if len >= 64 {
            let m = len / 64;
            if m <= 27 {
                self.put(makeup[m - 1]);
            } else {
                self.put(COMMON_MAKEUP[m - 28]);
            }
            len -= m * 64;
        }
        self.put(term[len]);
    }
}

/// The colour of pixel `x` of a row (true: black); beyond the row, white.
#[inline]
fn px(row: &[bool], x: usize) -> bool {
    row.get(x).copied().unwrap_or(false)
}

/// The first position at or after `from` whose colour is not `color`
/// (`row.len()` if none).
#[inline]
fn find_diff(row: &[bool], from: usize, color: bool) -> usize {
    let mut x = from;
    while x < row.len() && row[x] == color {
        x += 1;
    }
    x.max(from).min(row.len())
}

/// Rows of `width` pixels, `black(row, x)` telling the colour of each,
/// coded as Group 4 data.
pub fn encode_g4(width: usize, height: usize, black: impl Fn(usize, usize) -> bool) -> Vec<u8> {
    let mut w = Writer { out: Vec::with_capacity(width * height / 32 + 16), acc: 0, n: 0 };
    let mut reference = vec![false; width];
    let mut line = vec![false; width];
    for y in 0..height {
        for (x, p) in line.iter_mut().enumerate() {
            *p = black(y, x);
        }
        encode_row(&mut w, &line, &reference);
        std::mem::swap(&mut line, &mut reference);
    }
    // EOFB.
    w.put(EOL);
    w.put(EOL);
    if w.n > 0 {
        let pad = 8 - w.n;
        w.put((pad as u8, 0));
    }
    w.out
}

/// Packed rows (MSB first, rows padded to bytes), a set bit black when
/// `one_is_black` (TIFF WhiteIsZero, PDF `/BlackIs1 true`) and white
/// otherwise (PDF DeviceGray samples and image masks), as Group 4 data.
pub fn encode_g4_packed(data: &[u8], width: usize, height: usize, one_is_black: bool) -> Vec<u8> {
    let stride = width.div_ceil(8);
    encode_g4(width, height, |y, x| {
        let bit = data.get(y * stride + x / 8).is_some_and(|b| b & (0x80 >> (x % 8)) != 0);
        bit == one_is_black
    })
}

fn encode_row(w: &mut Writer, line: &[bool], reference: &[bool]) {
    let width = line.len();
    // a0 starts on an imaginary white pixel before the row.
    let mut a0 = 0usize;
    let mut color = false;
    let mut start = true;
    let mut a1 = if px(line, 0) { 0 } else { find_diff(line, 0, false) };
    let mut b1 = if px(reference, 0) { 0 } else { find_diff(reference, 0, false) };
    loop {
        let b2 = if b1 < width { find_diff(reference, b1, px(reference, b1)) } else { width };
        if b2 < a1 {
            // Pass mode: a0 moves under b2, the colour stays.
            w.put(PASS);
            a0 = b2;
        } else {
            let d = b1 as isize - a1 as isize;
            if (-3..=3).contains(&d) {
                w.put(VERTICAL[(d + 3) as usize]);
                a0 = a1;
                color = !color;
            } else {
                let a2 = if a1 < width { find_diff(line, a1, px(line, a1)) } else { width };
                w.put(HORIZONTAL);
                let first = if start { a1 } else { a1 - a0 };
                w.run(first, color);
                w.run(a2 - a1, !color);
                a0 = a2;
            }
        }
        start = false;
        if a0 >= width {
            break;
        }
        a1 = find_diff(line, a0, color);
        // b1: the first change on the reference row to the right of a0
        // to the opposite colour of a0.
        let c = find_diff(reference, a0, !color);
        b1 = find_diff(reference, c, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_enc::check::decode;

    /// Decoded by the vendored decoder (hayro-ccitt through hayro-syntax):
    /// one byte per pixel, 0 black, 255 white.
    fn decoded(g4: &[u8], w: usize, h: usize) -> Vec<u8> {
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} >>"
        );
        decode(&dict, g4, w as u32, h as u32, 1).expect("the vendored decoder reads it")
    }

    fn check(w: usize, h: usize, black: impl Fn(usize, usize) -> bool) -> usize {
        let g4 = encode_g4(w, h, &black);
        let back = decoded(&g4, w, h);
        assert!(back.len() >= w * h, "{w}x{h}: {} samples", back.len());
        for y in 0..h {
            for x in 0..w {
                assert_eq!(back[y * w + x] == 0, black(y, x), "{w}x{h}: pixel {x},{y}");
            }
        }
        g4.len()
    }

    #[test]
    fn patterns_round_trip() {
        check(1, 1, |_, _| true);
        check(1, 1, |_, _| false);
        check(8, 3, |y, x| (x + y) % 2 == 0);
        check(17, 9, |y, x| (x * 7 + y * 3) % 5 == 0);
        check(100, 40, |y, x| (x / 10 + y / 10) % 2 == 0);
        check(64, 64, |y, x| (x as i32 - 32).pow(2) + (y as i32 - 32).pow(2) < 400);
        // Long runs: make-up codes, extended make-up codes, more than 2560.
        check(5000, 4, |y, x| match y {
            0 => x >= 3000,
            1 => x < 1800 || x == 4999,
            2 => (2600..2700).contains(&x),
            _ => true,
        });
        // Every vertical offset and pass modes.
        check(40, 8, |y, x| x >= 10 + y && x < 20 + 2 * y % 7);
        let mut s = 7u32;
        let noise: Vec<bool> = (0..97 * 61)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (s >> 16) % 3 == 0
            })
            .collect();
        check(97, 61, |y, x| noise[y * 97 + x]);
    }

    #[test]
    fn text_like_pages_compress_well() {
        // Lines of "glyphs" on white: far smaller than the packed bits.
        let (w, h) = (1700, 220);
        let n = check(w, h, |y, x| (y % 40 > 10 && y % 40 < 30) && (x % 23 < 3 || (y % 40 == 20 && x % 23 < 12)) && x > 100 && x < 1600);
        assert!(n * 8 < w.div_ceil(8) * h, "{n} bytes");
    }

    #[test]
    fn packed_rows_follow_the_polarity() {
        let data = [0b1010_0000u8, 0b0101_0000];
        let a = encode_g4_packed(&data, 4, 2, true);
        let b = encode_g4(4, 2, |y, x| (x + y) % 2 == 0);
        assert_eq!(a, b);
        let c = encode_g4_packed(&data, 4, 2, false);
        assert_eq!(c, encode_g4(4, 2, |y, x| (x + y) % 2 == 1));
    }
}
