//! Recognized text (OCR) as part of the page text the reader searches,
//! selects and copies.
//!
//! The one place the reader gets a page's text for search (`search.rs`) and
//! for selection and copy (`textsel.rs`) is [`page_text`]: the text the PDF
//! itself has, merged with what OCR recognized on that page
//! (`PageText::merged_with_ocr`: recognized words that lie over text the
//! page already has are left out). The recognized pages live in one
//! process-wide [`Overlay`], keyed by the document's content
//! ([`DocKey`]), so every view of a document (reading mode, layers, another
//! tab of the same file) sees them, and nothing in the document changes.
//!
//! Until something has been recognized, [`page_text`] is the document's own
//! text with one atomic load more.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use pdfrust_core::{PageSource, SourceError};
use pdfrust_ocr::{DocKey, OcrCache, OcrPage};
use pdfrust_scene::{Document, PageText};

/// Documents whose key is remembered (by `PageSource::id`); beyond that the
/// memo starts again (a key is cheap to compute again).
const MAX_KEYS: usize = 256;

/// The recognized pages of every document, for the session.
#[derive(Default)]
pub struct Overlay {
    /// The recognized pages themselves (export, text layer, hOCR).
    cache: OcrCache,
    /// The same pages as page texts (search, selection).
    texts: RwLock<HashMap<(DocKey, usize), Arc<PageText>>>,
    /// `PageSource::id` of a document to its key.
    keys: RwLock<HashMap<u64, DocKey>>,
    /// Anything recognized at all (the fast path of [`page_text`]).
    any: AtomicBool,
    /// Bumped whenever a page is added or removed.
    revision: AtomicU64,
}

/// The overlay of this process.
pub fn overlay() -> &'static Overlay {
    static O: OnceLock<Overlay> = OnceLock::new();
    O.get_or_init(Overlay::default)
}

/// Page `page` of `doc` as search and selection see it: its own text with
/// the recognized words it does not have (see the module).
pub fn page_text(doc: &Document, page: usize) -> Result<PageText, SourceError> {
    overlay().page_text(doc, page)
}

/// The page text of a recognized page (characters with one box each).
pub fn ocr_page_text(page: &OcrPage) -> PageText {
    let (chars, boxes) = page.char_boxes();
    PageText::from_parts(chars, boxes)
}

impl Overlay {
    fn texts_r(&self) -> std::sync::RwLockReadGuard<'_, HashMap<(DocKey, usize), Arc<PageText>>> {
        self.texts.read().unwrap_or_else(|e| e.into_inner())
    }

    fn texts_w(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<(DocKey, usize), Arc<PageText>>> {
        self.texts.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether anything has been recognized (in any document).
    pub fn is_empty(&self) -> bool {
        !self.any.load(Ordering::Acquire)
    }

    /// Bumped by every change.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Remember that `doc` has `key` (saves computing it again).
    pub fn register(&self, doc: &Document, key: DocKey) {
        let mut k = self.keys.write().unwrap_or_else(|e| e.into_inner());
        if k.len() >= MAX_KEYS {
            k.clear();
        }
        k.insert(doc.id(), key);
    }

    /// The key of `doc` (computed once per document object).
    pub fn key_of(&self, doc: &Document) -> DocKey {
        if let Some(k) = self.keys.read().unwrap_or_else(|e| e.into_inner()).get(&doc.id()) {
            return *k;
        }
        let key = DocKey::of_document(doc);
        self.register(doc, key);
        key
    }

    /// Keep a recognized page (replacing what that page had).
    pub fn insert(&self, key: DocKey, page: OcrPage) -> Arc<OcrPage> {
        let text = Arc::new(ocr_page_text(&page));
        let index = page.page;
        let page = self.cache.insert(key, page);
        self.texts_w().insert((key, index), text);
        self.any.store(true, Ordering::Release);
        self.changed();
        page
    }

    /// Add the pages of a blob [`Overlay::export`] wrote (a stored result);
    /// returns its document and how many pages it held.
    pub fn import(&self, blob: &[u8]) -> pdfrust_ocr::Result<(DocKey, usize)> {
        let tmp = OcrCache::new();
        let (key, n) = tmp.import(blob)?;
        for p in tmp.pages_of(key) {
            self.insert(key, (*p).clone());
        }
        Ok((key, n))
    }

    /// The recognized pages of `key` as one blob (see `OcrCache::export`).
    pub fn export(&self, key: DocKey) -> Vec<u8> {
        self.cache.export(key)
    }

    /// The recognized page `page` of `key`.
    pub fn page(&self, key: DocKey, page: usize) -> Option<Arc<OcrPage>> {
        self.cache.get(key, page)
    }

    /// The recognized pages of `key`, by page index.
    pub fn pages(&self, key: DocKey) -> Vec<Arc<OcrPage>> {
        self.cache.pages_of(key)
    }

    /// The indices of the recognized pages of `key`, ascending.
    pub fn page_numbers(&self, key: DocKey) -> Vec<usize> {
        let mut v: Vec<usize> = self.texts_r().keys().filter(|(k, _)| *k == key).map(|(_, p)| *p).collect();
        v.sort_unstable();
        v
    }

    /// How many pages of `key` are recognized.
    pub fn count(&self, key: DocKey) -> usize {
        self.texts_r().keys().filter(|(k, _)| *k == key).count()
    }

    /// The recognized pages of `doc` (none without computing its key when
    /// nothing is recognized anywhere).
    pub fn pages_for_doc(&self, doc: &Document) -> Vec<usize> {
        if self.is_empty() {
            return Vec::new();
        }
        self.page_numbers(self.key_of(doc))
    }

    /// The recognized text of page `page` of `key`.
    pub fn text(&self, key: DocKey, page: usize) -> Option<Arc<PageText>> {
        self.texts_r().get(&(key, page)).cloned()
    }

    /// Forget what was recognized in `key`.
    pub fn remove_document(&self, key: DocKey) {
        self.cache.remove_document(key);
        self.texts_w().retain(|(k, _), _| *k != key);
        self.changed();
    }

    /// See [`page_text`].
    pub fn page_text(&self, doc: &Document, page: usize) -> Result<PageText, SourceError> {
        let own = doc.page_text(page)?;
        if self.is_empty() {
            return Ok(own);
        }
        let key = self.key_of(doc);
        Ok(match self.text(key, page) {
            Some(ocr) => merge(&own, &ocr),
            None => own,
        })
    }
}

/// The page text of a page whose own text is `own` and of which OCR read
/// `ocr`: `own` first, then the recognized words it does not have.
pub fn merge(own: &PageText, ocr: &PageText) -> PageText {
    own.merged_with_ocr(ocr)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pdfrust_ocr::{Line, Word};

    /// A recognized page with lines of words (`[x0, y0, x1, y1]` boxes).
    pub(crate) fn ocr(page: usize, lines: &[&[(&str, [f32; 4])]]) -> OcrPage {
        OcrPage {
            page,
            size: [300.0, 400.0],
            dpi: 300.0,
            language: "hr-HR".into(),
            text_angle: None,
            lines: lines.iter().map(|l| Line::new(l.iter().map(|(t, b)| Word::new(*t, *b)).collect())).collect(),
        }
    }

    /// A "scan" (an image over the page, no text) and a page with text.
    pub(crate) fn scan_document(tag: u8) -> Arc<Document> {
        let img = pdfrust_ocr::GrayImage::new(40, 40, tag);
        pdfrust_ocr::testdoc::document(&[
            pdfrust_ocr::testdoc::Page { width: 30.0, height: 40.0, image: Some((img, [0.0, 0.0, 30.0, 40.0])), ..Default::default() },
            pdfrust_ocr::testdoc::Page { width: 300.0, height: 400.0, text: Some("Hello there, this is ordinary page text."), ..Default::default() },
        ])
    }

    #[test]
    fn recognized_words_join_the_page_text_and_search_finds_them() {
        let doc = scan_document(11);
        let o = Overlay::default();
        // Nothing recognized: the document's own text.
        assert_eq!(o.page_text(&doc, 0).unwrap().text(), "");
        let key = o.key_of(&doc);
        o.insert(key, ocr(0, &[&[("Račun", [2.0, 3.0, 12.0, 6.0]), ("broj", [13.0, 3.0, 20.0, 6.0])], &[("2026", [2.0, 8.0, 10.0, 11.0])]]));
        let t = o.page_text(&doc, 0).unwrap();
        assert_eq!(t.text(), "Račun broj\n2026");
        let hits = t.search_str("broj", Default::default()).unwrap();
        assert_eq!(hits.len(), 1);
        // The highlight follows the word's box.
        let r = hits[0].rects[0];
        assert!((r.x0 - 13.0).abs() < 0.01 && (r.x1 - 20.0).abs() < 0.01 && (r.y0 - 3.0).abs() < 0.01, "{r:?}");
        // Double click: the word.
        let i = t.index_at(pdfrust_core::kurbo::Point::new(15.0, 4.5)).unwrap();
        assert_eq!(t.substring(t.word_at(i)), "broj");
        // Another view of the same file has the same key and sees it too.
        let bytes: &[u8] = doc.pdf().data().as_ref();
        let again = Document::from_bytes(Arc::new(bytes.to_vec())).unwrap();
        assert_ne!(again.id(), doc.id());
        assert_eq!(o.page_text(&again, 0).unwrap().text(), "Račun broj\n2026");
        assert_eq!(o.page_numbers(key), vec![0]);
        assert_eq!(o.pages_for_doc(&again), vec![0]);
    }

    #[test]
    fn words_over_the_pages_own_text_are_not_doubled() {
        let doc = scan_document(12);
        let o = Overlay::default();
        let own = doc.page_text(1).unwrap();
        // A recognized word over the first extracted word, and one elsewhere.
        let b = own.char_box(0);
        let over = [b.x0 as f32, b.y0 as f32, b.x1 as f32 + 20.0, b.y1 as f32];
        let key = o.key_of(&doc);
        o.insert(key, ocr(1, &[&[("Hello", over)], &[("Stamp", [200.0, 300.0, 240.0, 312.0])]]));
        let t = o.page_text(&doc, 1).unwrap();
        assert!(t.text().starts_with("Hello there"), "{:?}", t.text());
        assert_eq!(t.text().matches("Hello").count(), 1, "{:?}", t.text());
        assert!(t.text().ends_with("\nStamp"), "{:?}", t.text());
    }

    #[test]
    fn export_import_and_forget() {
        let doc = scan_document(13);
        let o = Overlay::default();
        let key = o.key_of(&doc);
        let r0 = o.revision();
        o.insert(key, ocr(0, &[&[("a", [1.0, 1.0, 2.0, 2.0])]]));
        assert!(o.revision() > r0 && !o.is_empty());
        let blob = o.export(key);
        let other = Overlay::default();
        assert_eq!(other.import(&blob).unwrap(), (key, 1));
        assert_eq!(other.page_text(&doc, 0).unwrap().text(), "a");
        assert_eq!(other.count(key), 1);
        other.remove_document(key);
        assert_eq!(other.count(key), 0);
        assert_eq!(other.page_text(&doc, 0).unwrap().text(), "");
        assert!(other.import(b"junk").is_err());
    }
}
