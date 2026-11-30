//! Selecting text with the mouse and copying it.
//!
//! The text of the pages in view (characters with their boxes, see
//! `pdfrust_scene::PageText`) is extracted on a background thread and kept
//! for a handful of pages. A selection is a pair of positions (page,
//! character) in the order the document draws its text; everything between
//! them is selected, across pages. Copying is done by the same thread, which
//! extracts whatever pages of the selection are not at hand, so a selection
//! of the whole document never stalls the interface.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::Point;
use pdfrust_core::PageSource;
use pdfrust_scene::{Document, PageText};

/// Pages whose text is kept.
const MAX_PAGES: usize = 16;
/// Pages asked for at once (the rest are asked for when these arrive).
const MAX_PENDING: usize = 8;

/// A place in the document's text: page and character index on it.
pub type Pos = (u32, usize);

enum Cmd {
    Document(Option<Arc<Document>>),
    Page { generation: u64, page: u32 },
    Copy { generation: u64, from: Pos, to: Pos },
}

enum Event {
    Page { generation: u64, page: u32, text: Arc<PageText> },
    Copied { generation: u64, text: String },
}

pub struct TextSel {
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    generation: u64,
    pages: HashMap<u32, Arc<PageText>>,
    /// Pages in `pages`, oldest first.
    order: VecDeque<u32>,
    pending: HashSet<u32>,
    /// Anchor (where the selection started) and focus (where it ends now).
    sel: Option<(Pos, Pos)>,
    dragging: bool,
    /// Rectangles of the selection on the pages at hand, page space.
    rects: HashMap<u32, Vec<[f32; 4]>>,
    rects_stale: bool,
    /// Text ready for the clipboard.
    copied: Option<String>,
    /// Bumped whenever the selection changes.
    change: u64,
}

/// Characters of `page` (which has `len` of them) inside the selection
/// `from..=to` (ordered).
pub fn page_range(from: Pos, to: Pos, page: u32, len: usize) -> Range<usize> {
    if page < from.0 || page > to.0 {
        return 0..0;
    }
    let start = if page == from.0 { from.1.min(len) } else { 0 };
    let end = if page == to.0 { to.1.saturating_add(1).min(len) } else { len };
    start..end.max(start)
}

impl TextSel {
    /// Start the text thread. `notify` is called when something is waiting
    /// for [`TextSel::poll`].
    pub fn start(notify: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, cmd_rx) = mpsc::channel();
        let (out_tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-text".into())
            .spawn(move || run(cmd_rx, out_tx, notify))
            .map_err(|e| log::warn!("text selection is unavailable: {e}"))
            .ok()?;
        Some(Self {
            tx,
            rx,
            generation: 0,
            pages: HashMap::new(),
            order: VecDeque::new(),
            pending: HashSet::new(),
            sel: None,
            dragging: false,
            rects: HashMap::new(),
            rects_stale: false,
            copied: None,
            change: 0,
        })
    }

    /// A new document is shown (or none).
    pub fn set_document(&mut self, doc: Option<Arc<Document>>) {
        self.generation += 1;
        self.pages.clear();
        self.order.clear();
        self.pending.clear();
        self.copied = None;
        self.clear();
        let _ = self.tx.send(Cmd::Document(doc));
    }

    /// The text of `pages` changed (text recognition, `ocr_text.rs`): it is
    /// asked for again (with [`TextSel::want`]); a selection on one of them
    /// goes (its character positions no longer mean the same).
    pub fn invalidate_pages(&mut self, pages: &[usize]) {
        let mut touched = false;
        for &p in pages {
            let p = p as u32;
            if self.pages.remove(&p).is_some() {
                self.order.retain(|&o| o != p);
                self.rects.remove(&p);
                touched = true;
            }
            if self.pending.contains(&p) {
                // An answer under way has the old text: it is dropped.
                self.generation += 1;
                self.pending.clear();
            }
            if self.ordered().is_some_and(|(from, to)| from.0 <= p && p <= to.0) {
                self.clear();
            }
        }
        if touched {
            self.rects_stale = true;
            self.change += 1;
        }
    }

    /// Ask for the text of `pages` that is not at hand yet.
    pub fn want(&mut self, pages: Range<usize>) {
        for p in pages {
            let p = p as u32;
            if self.pending.len() >= MAX_PENDING {
                break;
            }
            if !self.pages.contains_key(&p) && self.pending.insert(p) {
                let _ = self.tx.send(Cmd::Page { generation: self.generation, page: p });
            }
        }
    }

    /// Take what the thread has produced. Returns whether a page arrived.
    pub fn poll(&mut self) -> bool {
        let mut arrived = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Page { generation, page, text } if generation == self.generation => {
                    self.pending.remove(&page);
                    if self.pages.insert(page, text).is_none() {
                        self.order.push_back(page);
                    }
                    while self.order.len() > MAX_PAGES {
                        if let Some(old) = self.order.pop_front() {
                            self.pages.remove(&old);
                            self.rects.remove(&old);
                        }
                    }
                    self.rects_stale = true;
                    arrived = true;
                }
                Event::Copied { generation, text } if generation == self.generation => self.copied = Some(text),
                _ => {}
            }
        }
        arrived
    }

    pub fn text(&self, page: u32) -> Option<&PageText> {
        self.pages.get(&page).map(|t| &**t)
    }

    /// Whether there is text under `p` (page space) of `page`.
    pub fn is_text_at(&self, page: u32, p: Point) -> bool {
        self.text(page).is_some_and(|t| t.index_at(p).is_some())
    }

    fn set(&mut self, sel: Option<(Pos, Pos)>) {
        if self.sel != sel {
            self.sel = sel;
            self.rects_stale = true;
            self.change += 1;
        }
    }

    /// The mouse button went down at `p` of `page`. Starts a selection if
    /// there is text there (with `extend`, moves the end of the current
    /// one) and returns whether it did.
    pub fn press(&mut self, page: u32, p: Point, extend: bool) -> bool {
        let Some(text) = self.text(page) else { return false };
        if let (true, Some((anchor, _))) = (extend, self.sel) {
            let Some(i) = text.nearest_index(p) else { return false };
            self.set(Some((anchor, (page, i))));
            self.dragging = true;
            return true;
        }
        let Some(i) = text.index_at(p) else { return false };
        self.set(Some(((page, i), (page, i))));
        self.dragging = true;
        true
    }

    /// The mouse moved to `p` of `page` while selecting.
    pub fn drag(&mut self, page: u32, p: Point) {
        let (true, Some((anchor, _))) = (self.dragging, self.sel) else { return };
        if let Some(i) = self.text(page).and_then(|t| t.nearest_index(p)) {
            self.set(Some((anchor, (page, i))));
        }
    }

    pub fn release(&mut self) {
        self.dragging = false;
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// Select the word at `p` of `page` (a double click). Returns whether
    /// there was one.
    pub fn select_word(&mut self, page: u32, p: Point) -> bool {
        let Some(text) = self.text(page) else { return false };
        let Some(i) = text.index_at(p) else { return false };
        let w = text.word_at(i);
        if w.is_empty() {
            return false;
        }
        self.dragging = false;
        self.set(Some(((page, w.start), (page, w.end - 1))));
        true
    }

    /// Select everything in a document of `page_count` pages.
    pub fn select_all(&mut self, page_count: usize) {
        if page_count == 0 {
            return;
        }
        self.dragging = false;
        self.set(Some(((0, 0), (page_count as u32 - 1, usize::MAX))));
    }

    pub fn clear(&mut self) {
        self.dragging = false;
        self.set(None);
    }

    pub fn has_selection(&self) -> bool {
        self.sel.is_some()
    }

    pub fn change(&self) -> u64 {
        self.change
    }

    /// The selection with its ends in document order.
    pub fn ordered(&self) -> Option<(Pos, Pos)> {
        self.sel.map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    /// Rectangles of the selection on `page` (page space), if its text is
    /// at hand.
    pub fn rects(&mut self, page: u32) -> &[[f32; 4]] {
        if self.rects_stale {
            self.rects_stale = false;
            self.rects.clear();
            if let Some((from, to)) = self.ordered() {
                for (&p, text) in &self.pages {
                    let range = page_range(from, to, p, text.len());
                    if range.is_empty() {
                        continue;
                    }
                    let rects: Vec<[f32; 4]> =
                        text.range_rects(range).iter().map(|r| [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32]).collect();
                    self.rects.insert(p, rects);
                }
            }
        }
        self.rects.get(&page).map_or(&[], |r| r.as_slice())
    }

    /// Start copying the selection; the text arrives through
    /// [`TextSel::take_copied`]. Returns whether there is a selection.
    pub fn copy(&mut self) -> bool {
        let Some((from, to)) = self.ordered() else { return false };
        let _ = self.tx.send(Cmd::Copy { generation: self.generation, from, to });
        true
    }

    /// Text that is ready to be put on the clipboard.
    pub fn take_copied(&mut self) -> Option<String> {
        self.copied.take()
    }
}

/// The text between `from` and `to` (inclusive, ordered), pages separated
/// by a line break.
fn selected_text(doc: &Document, from: Pos, to: Pos, mut stop: impl FnMut() -> bool) -> Option<String> {
    let mut out = String::new();
    let last = (to.0 as usize).min(doc.page_count().saturating_sub(1));
    for page in from.0 as usize..=last {
        if stop() {
            return None;
        }
        let Ok(text) = crate::ocr_text::page_text(doc, page) else { continue };
        let part = text.substring(page_range(from, to, page as u32, text.len()));
        if !out.is_empty() && !part.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&part);
    }
    Some(out)
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>, notify: Arc<dyn Fn() + Send + Sync>) {
    let mut doc: Option<Arc<Document>> = None;
    let mut queue: VecDeque<Cmd> = VecDeque::new();
    loop {
        let cmd = match queue.pop_front() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            },
        };
        match cmd {
            Cmd::Document(d) => doc = d,
            Cmd::Page { generation, page } => {
                let Some(doc) = &doc else { continue };
                // With what text recognition read on the page (`ocr_text.rs`).
                let text = crate::ocr_text::page_text(doc, page as usize).unwrap_or_default();
                if tx.send(Event::Page { generation, page, text: Arc::new(text) }).is_err() {
                    return;
                }
                notify();
            }
            Cmd::Copy { generation, from, to } => {
                let Some(doc) = &doc else { continue };
                // A long copy is abandoned for a newer document or copy; page
                // requests that come in meanwhile are kept for afterwards.
                let superseded = std::cell::Cell::new(false);
                let stop = || {
                    while let Ok(c) = rx.try_recv() {
                        if matches!(c, Cmd::Document(_) | Cmd::Copy { .. }) {
                            superseded.set(true);
                        }
                        queue.push_back(c);
                    }
                    superseded.get()
                };
                if let Some(text) = selected_text(doc, from, to, stop) {
                    if tx.send(Event::Copied { generation, text }).is_err() {
                        return;
                    }
                    notify();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn page_range_covers_the_selection_on_each_page() {
        let (from, to) = ((2, 10), (4, 5));
        assert_eq!(page_range(from, to, 1, 100), 0..0);
        assert_eq!(page_range(from, to, 2, 100), 10..100);
        assert_eq!(page_range(from, to, 3, 100), 0..100);
        assert_eq!(page_range(from, to, 4, 100), 0..6);
        assert_eq!(page_range(from, to, 5, 100), 0..0);
        // One page; ends beyond the text; select all.
        assert_eq!(page_range((7, 3), (7, 3), 7, 50), 3..4);
        assert_eq!(page_range((7, 60), (7, 70), 7, 50), 50..50);
        assert_eq!(page_range((0, 0), (9, usize::MAX), 9, 50), 0..50);
    }

    fn wait(sel: &mut TextSel, mut until: impl FnMut(&mut TextSel) -> bool) {
        let t0 = Instant::now();
        loop {
            sel.poll();
            if until(sel) {
                return;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "the text thread did not answer");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn recognized_text_is_selected_and_copied() {
        let doc = crate::ocr_text::tests::scan_document(41);
        let key = crate::ocr_text::overlay().key_of(&doc);
        let mut sel = TextSel::start(Arc::new(|| {})).unwrap();
        sel.set_document(Some(doc));
        sel.want(0..1);
        wait(&mut sel, |s| s.text(0).is_some());
        assert!(sel.text(0).unwrap().is_empty(), "a scan has no text of its own");
        let word = Point::new(5.0, 4.0);
        assert!(!sel.select_word(0, word));
        crate::ocr_text::overlay().insert(
            key,
            crate::ocr_text::tests::ocr(0, &[&[("Ugovor", [2.0, 2.0, 12.0, 6.0]), ("br.", [13.0, 2.0, 18.0, 6.0])], &[("7", [2.0, 8.0, 4.0, 12.0])]]),
        );
        sel.invalidate_pages(&[0]);
        assert!(sel.text(0).is_none());
        sel.want(0..1);
        wait(&mut sel, |s| s.text(0).is_some());
        // Double click on the word; its highlight is its box.
        assert!(sel.select_word(0, word));
        let r = sel.rects(0).to_vec();
        assert_eq!(r.len(), 1);
        assert!((r[0][0] - 2.0).abs() < 0.01 && (r[0][2] - 12.0).abs() < 0.01 && (r[0][1] - 2.0).abs() < 0.01, "{r:?}");
        assert!(sel.copy());
        wait(&mut sel, |s| s.copied.is_some());
        assert_eq!(sel.take_copied().as_deref(), Some("Ugovor"));
        // Everything on the page, in reading order.
        sel.select_all(1);
        assert!(sel.copy());
        wait(&mut sel, |s| s.copied.is_some());
        assert_eq!(sel.take_copied().as_deref(), Some("Ugovor br.\n7"));
        // A selection on a page whose text changes goes.
        sel.invalidate_pages(&[0]);
        assert!(!sel.has_selection());
        crate::ocr_text::overlay().remove_document(key);
    }

    #[test]
    fn selects_and_copies_text_of_a_real_document() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/long.pdf");
        let doc = Document::open(path).expect("testdata/long.pdf");
        let mut sel = TextSel::start(Arc::new(|| {})).unwrap();
        sel.set_document(Some(doc));
        sel.want(9..11);
        wait(&mut sel, |s| s.text(9).is_some() && s.text(10).is_some());
        let text = sel.text(9).unwrap().clone();
        assert!(text.text().starts_with("Page 10\n"), "{:?}", &text.text()[..20]);

        // Press on the "P" of the heading, drag to the "1".
        let p_box = text.char_box(0);
        let one_box = text.char_box(5);
        assert!(sel.is_text_at(9, p_box.center()));
        assert!(!sel.is_text_at(9, Point::new(1.0, 1.0)));
        assert!(!sel.press(9, Point::new(1.0, 1.0), false), "no text there: not a selection");
        assert!(!sel.has_selection());
        assert!(sel.press(9, p_box.center(), false));
        sel.drag(9, one_box.center());
        sel.release();
        assert_eq!(sel.ordered(), Some(((9, 0), (9, 5))));
        let rects = sel.rects(9).to_vec();
        assert_eq!(rects.len(), 1);
        assert!((rects[0][0] - p_box.x0 as f32).abs() < 0.01 && (rects[0][2] - one_box.x1 as f32).abs() < 0.01);
        assert!(sel.copy());
        wait(&mut sel, |s| s.copied.is_some());
        assert_eq!(sel.take_copied().as_deref(), Some("Page 1"));

        // Backwards and across pages: from the heading of page 11 up to the
        // "g" of page 10's heading.
        let next = sel.text(10).unwrap().clone();
        assert!(sel.press(10, next.char_box(3).center(), false));
        sel.drag(9, text.char_box(2).center());
        sel.release();
        assert_eq!(sel.ordered(), Some(((9, 2), (10, 3))));
        assert!(!sel.rects(9).is_empty() && !sel.rects(10).is_empty());
        assert!(sel.copy());
        wait(&mut sel, |s| s.copied.is_some());
        let copied = sel.take_copied().unwrap();
        assert!(copied.starts_with("ge 10\n") && copied.ends_with("\nPage"), "{copied:?}");

        // Shift+click extends from the anchor; a double click takes a word.
        assert!(sel.press(10, next.char_box(6).center(), true));
        sel.release();
        assert_eq!(sel.ordered(), Some(((10, 3), (10, 6))));
        assert!(sel.select_word(9, text.char_box(1).center()));
        assert_eq!(sel.ordered(), Some(((9, 0), (9, 3))));
        let before = sel.change();
        sel.clear();
        assert!(!sel.has_selection() && sel.change() > before && sel.rects(9).is_empty());
        assert!(!sel.copy());

        // Everything: 2000 pages, copied without having them at hand.
        sel.select_all(2000);
        assert!(sel.copy());
        wait(&mut sel, |s| s.copied.is_some());
        let all = sel.take_copied().unwrap();
        assert!(all.starts_with("Page 1\n") && all.contains("\nPage 2000\n"), "{} chars", all.len());
        assert!(all.len() > 800_000);

        // Only a few pages are kept.
        for start in (0..40).step_by(8) {
            sel.want(start..start + 8);
            wait(&mut sel, |s| s.pending.is_empty());
        }
        assert!(sel.pages.len() <= MAX_PAGES);
        assert!(sel.text(39).is_some() && sel.text(9).is_none());
    }
}
