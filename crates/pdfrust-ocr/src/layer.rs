//! The in-memory text layer: recognized pages in page space, as characters
//! with boxes for search, selection and copy; a session cache; and a
//! compact serialization for keeping results on disk.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pdfrust_scene::Document;

use crate::error::{OcrError, Result};
use crate::geom::{lerp, quad_bbox, Line, Quad, Word};

/// The recognized text of one page, in page space (points, y down,
/// `/UserUnit` applied, after `/Rotate`: the space of
/// `pdfrust_scene::PageText`). Lines are in reading order.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrPage {
    /// 0-based page index.
    pub page: usize,
    /// The page size in page space (points).
    pub size: [f32; 2],
    /// The resolution the page was recognized at.
    pub dpi: f32,
    /// The language tag recognized with.
    pub language: String,
    /// The engine's text angle (degrees clockwise) before deskewing.
    pub text_angle: Option<f32>,
    pub lines: Vec<Line>,
}

/// Relative width of a character, for placing characters inside a word box
/// (narrow letters and punctuation, wide capitals).
fn char_weight(c: char) -> f32 {
    match c {
        'i' | 'l' | 'j' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' | 'í' | 'ì' | 'ı' => 0.45,
        'f' | 't' | 'r' | '(' | ')' | '[' | ']' | '-' | '"' | '/' | '\\' | 'ť' => 0.65,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | 'Æ' | 'æ' | 'Œ' | 'œ' => 1.45,
        c if c.is_uppercase() => 1.2,
        c if c.is_whitespace() => 0.5,
        _ => 1.0,
    }
}

/// The quads of the characters of `word`: its quad cut across the baseline,
/// each character's share by its relative width.
pub fn char_quads(word: &Word) -> Vec<Quad> {
    let chars: Vec<char> = word.text.chars().collect();
    let total: f32 = chars.iter().map(|&c| char_weight(c)).sum();
    if chars.is_empty() || !(total > 0.0) {
        return Vec::new();
    }
    let [tl, tr, br, bl] = word.quad;
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0.0;
    for &c in &chars {
        let t0 = at / total;
        at += char_weight(c);
        let t1 = at / total;
        out.push([lerp(tl, tr, t0), lerp(tl, tr, t1), lerp(bl, br, t1), lerp(bl, br, t0)]);
    }
    out
}

impl OcrPage {
    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|l| l.words.len()).sum()
    }

    /// The text: words separated by spaces, lines by line breaks.
    pub fn text(&self) -> String {
        self.lines.iter().map(Line::text).collect::<Vec<_>>().join("\n")
    }

    /// The characters of [`OcrPage::text`] and one box per character
    /// (`[x0, y0, x1, y1]`, page space), laid out as
    /// `pdfrust_scene::PageText` holds its text: the spaces between words
    /// and the line breaks get an empty box (`[0; 4]`).
    pub fn char_boxes(&self) -> (Vec<char>, Vec<[f32; 4]>) {
        let mut chars = Vec::new();
        let mut boxes = Vec::new();
        for (li, line) in self.lines.iter().enumerate() {
            if li > 0 {
                chars.push('\n');
                boxes.push([0.0; 4]);
            }
            for (wi, w) in line.words.iter().enumerate() {
                if wi > 0 {
                    chars.push(' ');
                    boxes.push([0.0; 4]);
                }
                for (c, q) in w.text.chars().zip(char_quads(w)) {
                    chars.push(c);
                    boxes.push(quad_bbox(&q));
                }
            }
        }
        (chars, boxes)
    }

    /// Compact binary form (see [`OcrPage::from_bytes`]).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer(Vec::with_capacity(64 + self.word_count() * 48));
        w.0.extend_from_slice(PAGE_MAGIC);
        w.u32(self.page as u32);
        w.f32(self.size[0]);
        w.f32(self.size[1]);
        w.f32(self.dpi);
        w.f32(self.text_angle.unwrap_or(f32::NAN));
        w.str(&self.language);
        w.u32(self.lines.len() as u32);
        for l in &self.lines {
            w.u32(l.words.len() as u32);
            for word in &l.words {
                w.str(&word.text);
                for p in &word.quad {
                    w.f32(p[0]);
                    w.f32(p[1]);
                }
            }
        }
        w.0
    }

    /// Read what [`OcrPage::to_bytes`] wrote.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        let mut r = Reader(data);
        let page = read_page(&mut r)?;
        if !r.0.is_empty() {
            return Err(OcrError::Format("trailing bytes".into()));
        }
        Ok(page)
    }
}

const PAGE_MAGIC: &[u8; 6] = b"POCR\x01\x00";
const DOC_MAGIC: &[u8; 6] = b"POCD\x01\x00";

struct Writer(Vec<u8>);

impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(OcrError::Format("truncated".into()));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn str(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| OcrError::Format("text is not UTF-8".into()))
    }
    /// A count of items of at least `min` bytes each (bounded by what is left).
    fn count(&mut self, min: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.0.len() {
            return Err(OcrError::Format("count exceeds the data".into()));
        }
        Ok(n)
    }
}

fn read_page(r: &mut Reader<'_>) -> Result<OcrPage> {
    if r.take(PAGE_MAGIC.len())? != PAGE_MAGIC {
        return Err(OcrError::Format("not an OCR page (or another version)".into()));
    }
    let page = r.u32()? as usize;
    let size = [r.f32()?, r.f32()?];
    let dpi = r.f32()?;
    let angle = r.f32()?;
    let language = r.str()?;
    let nlines = r.count(4)?;
    let mut lines = Vec::with_capacity(nlines);
    for _ in 0..nlines {
        let nwords = r.count(4 + 32)?;
        let mut words = Vec::with_capacity(nwords);
        for _ in 0..nwords {
            let text = r.str()?;
            let mut quad = [[0.0f32; 2]; 4];
            for p in &mut quad {
                *p = [r.f32()?, r.f32()?];
            }
            words.push(Word { text, quad });
        }
        lines.push(Line::new(words));
    }
    Ok(OcrPage { page, size, dpi, language, text_angle: (!angle.is_nan()).then_some(angle), lines })
}

/// The identity of a document's content for the cache: its length and a
/// hash (FNV-1a) of its first and last 256 KiB and of 64 samples of 4 KiB
/// in between (a whole large file is not read). The app may combine it
/// with the file's path and modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocKey {
    pub len: u64,
    pub hash: u64,
}

impl DocKey {
    pub fn of_bytes(data: &[u8]) -> Self {
        const EDGE: usize = 256 << 10;
        const SAMPLE: usize = 4 << 10;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        let n = data.len();
        if n <= 2 * EDGE + 64 * SAMPLE {
            feed(data);
        } else {
            feed(&data[..EDGE]);
            let span = n - 2 * EDGE - SAMPLE;
            for i in 0..64 {
                let at = EDGE + span * i / 63;
                feed(&data[at..at + SAMPLE]);
            }
            feed(&data[n - EDGE..]);
        }
        Self { len: n as u64, hash: h }
    }

    pub fn of_document(doc: &Document) -> Self {
        Self::of_bytes(doc.pdf().data().as_ref())
    }
}

/// Recognized pages for the session, by document and page. Thread-safe.
#[derive(Debug, Default)]
pub struct OcrCache {
    pages: Mutex<HashMap<(DocKey, usize), Arc<OcrPage>>>,
}

impl OcrCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<(DocKey, usize), Arc<OcrPage>>> {
        self.pages.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, doc: DocKey, page: usize) -> Option<Arc<OcrPage>> {
        self.map().get(&(doc, page)).cloned()
    }

    /// Keep `page` (under its own page index).
    pub fn insert(&self, doc: DocKey, page: OcrPage) -> Arc<OcrPage> {
        let page = Arc::new(page);
        self.map().insert((doc, page.page), page.clone());
        page
    }

    /// The pages of `doc` that are cached, by page index.
    pub fn pages_of(&self, doc: DocKey) -> Vec<Arc<OcrPage>> {
        let mut v: Vec<_> = self.map().iter().filter(|((d, _), _)| *d == doc).map(|(_, p)| p.clone()).collect();
        v.sort_by_key(|p| p.page);
        v
    }

    pub fn remove_document(&self, doc: DocKey) {
        self.map().retain(|(d, _), _| *d != doc);
    }

    pub fn clear(&self) {
        self.map().clear();
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The cached pages of `doc` as one blob (for a file the app keeps).
    pub fn export(&self, doc: DocKey) -> Vec<u8> {
        let pages = self.pages_of(doc);
        let mut w = Writer(Vec::new());
        w.0.extend_from_slice(DOC_MAGIC);
        w.u64(doc.len);
        w.u64(doc.hash);
        w.u32(pages.len() as u32);
        for p in pages {
            let b = p.to_bytes();
            w.u32(b.len() as u32);
            w.0.extend_from_slice(&b);
        }
        w.0
    }

    /// Add the pages of a blob [`OcrCache::export`] wrote; returns its
    /// document and how many pages it held.
    pub fn import(&self, data: &[u8]) -> Result<(DocKey, usize)> {
        let mut r = Reader(data);
        if r.take(DOC_MAGIC.len())? != DOC_MAGIC {
            return Err(OcrError::Format("not an OCR cache (or another version)".into()));
        }
        let key = DocKey { len: r.u64()?, hash: r.u64()? };
        let n = r.count(4)?;
        let mut pages = Vec::with_capacity(n);
        for _ in 0..n {
            let len = r.u32()? as usize;
            pages.push(OcrPage::from_bytes(r.take(len)?)?);
        }
        if !r.0.is_empty() {
            return Err(OcrError::Format("trailing bytes".into()));
        }
        for p in pages {
            self.insert(key, p);
        }
        Ok((key, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::rect_quad;

    pub(crate) fn sample_page() -> OcrPage {
        OcrPage {
            page: 3,
            size: [595.0, 842.0],
            dpi: 300.0,
            language: "hr-HR".into(),
            text_angle: Some(1.5),
            lines: vec![
                Line::new(vec![Word::new("Čađa", [72.0, 100.0, 120.0, 114.0]), Word::new("žeđ", [126.0, 100.0, 150.0, 114.0])]),
                Line::new(vec![Word::new("mil", [72.0, 120.0, 100.0, 134.0])]),
            ],
        }
    }

    #[test]
    fn text_and_char_boxes() {
        let p = sample_page();
        assert_eq!(p.text(), "Čađa žeđ\nmil");
        assert_eq!(p.word_count(), 3);
        let (chars, boxes) = p.char_boxes();
        assert_eq!(chars.iter().collect::<String>(), p.text());
        assert_eq!(chars.len(), boxes.len());
        // Separators carry empty boxes.
        assert_eq!(boxes[4], [0.0; 4]);
        assert_eq!(boxes[8], [0.0; 4]);
        // The characters of a word tile its box from left to right.
        assert_eq!(boxes[0][0], 72.0);
        assert!((boxes[3][2] - 120.0).abs() < 1e-4);
        for i in 0..3 {
            assert!((boxes[i][2] - boxes[i + 1][0]).abs() < 1e-4);
            assert_eq!((boxes[i][1], boxes[i][3]), (100.0, 114.0));
        }
        // "m" is wider than "i".
        let (m, i) = (boxes[9], boxes[10]);
        assert!(m[2] - m[0] > 2.0 * (i[2] - i[0]));
    }

    #[test]
    fn char_quads_follow_turned_words() {
        let mut w = Word::new("ab", [0.0, 0.0, 20.0, 10.0]);
        w.quad = crate::geom::map_quad(&w.quad, hayro_interpret::kurbo::Affine::rotate(std::f64::consts::FRAC_PI_2));
        let q = char_quads(&w);
        assert_eq!(q.len(), 2);
        // Turned 90° clockwise: the second character lies below the first.
        assert!(quad_bbox(&q[1])[1] > quad_bbox(&q[0])[1] + 5.0);
        assert!(char_quads(&Word { text: String::new(), quad: rect_quad([0.0; 4]) }).is_empty());
    }

    #[test]
    fn serialization_round_trip() {
        let p = sample_page();
        let b = p.to_bytes();
        assert_eq!(OcrPage::from_bytes(&b).unwrap(), p);
        let none = OcrPage { text_angle: None, ..p.clone() };
        assert_eq!(OcrPage::from_bytes(&none.to_bytes()).unwrap().text_angle, None);
        // Damaged data is refused, never a panic or a huge allocation.
        for n in 0..b.len() {
            assert!(OcrPage::from_bytes(&b[..n]).is_err(), "{n}");
        }
        let mut bad = b.clone();
        bad[0] = b'X';
        assert!(OcrPage::from_bytes(&bad).is_err());
        let mut huge = b.clone();
        let at = PAGE_MAGIC.len() + 4 * 5 + 4 + "hr-HR".len();
        huge[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(OcrPage::from_bytes(&huge).is_err());
        let mut longer = b;
        longer.push(0);
        assert!(OcrPage::from_bytes(&longer).is_err());
    }

    #[test]
    fn cache_keys_export_import() {
        let a = DocKey::of_bytes(b"%PDF-1.7 one");
        let b = DocKey::of_bytes(b"%PDF-1.7 two");
        assert_ne!(a, b);
        assert_eq!(a, DocKey::of_bytes(b"%PDF-1.7 one"));
        // Large data: sampled, still sensitive to the end and the middle.
        let mut big = vec![7u8; 3 << 20];
        let k = DocKey::of_bytes(&big);
        *big.last_mut().unwrap() = 8;
        assert_ne!(k, DocKey::of_bytes(&big));
        let cache = OcrCache::new();
        cache.insert(a, sample_page());
        cache.insert(a, OcrPage { page: 1, ..sample_page() });
        cache.insert(b, sample_page());
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(a, 3).unwrap().text(), "Čađa žeđ\nmil");
        assert!(cache.get(a, 2).is_none());
        let blob = cache.export(a);
        let other = OcrCache::new();
        assert_eq!(other.import(&blob).unwrap(), (a, 2));
        assert_eq!(other.pages_of(a).iter().map(|p| p.page).collect::<Vec<_>>(), vec![1, 3]);
        assert!(other.import(&blob[..blob.len() - 1]).is_err());
        cache.remove_document(a);
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert!(cache.is_empty());
    }
}
