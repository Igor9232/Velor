//! Text search across the document, on a background thread.
//!
//! The thread extracts the text of one page after the other (starting at the
//! page in view and wrapping around, so the nearest occurrences come first),
//! looks for the search text and sends the occurrences of each page as soon
//! as it has them. A new search text (or document) abandons the running
//! search between two pages. The thread keeps only the compared form of each
//! page's text (a few KB per page), which lets later searches skip pages
//! that cannot contain the text; character positions are extracted again
//! for the pages that do. The compared form depends on the search options
//! (case, diacritics: `Normalization`), so the cache is kept per form, for
//! the last few forms used.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_core::kurbo::Rect;
use pdfrust_core::PageSource;
use pdfrust_scene::{Document, Normalization, Query, QueryError, SearchOptions, Snippet};

/// Occurrences kept for one search; beyond that the search stops.
pub const MAX_HITS: usize = 20_000;

/// Characters of context on either side of a match in the results list.
const SNIPPET_CONTEXT: usize = 36;

/// Normalized page texts kept for this many search forms.
const CACHED_FORMS: usize = 2;

/// One occurrence of the search text.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub page: u32,
    /// Rectangles in page space (points, y down), one per line.
    pub rects: Vec<[f32; 4]>,
    /// The text around it, for the list of results.
    pub snippet: Option<Snippet>,
}

impl Hit {
    /// First rectangle of the occurrence, page space.
    pub fn first_rect(&self) -> Option<Rect> {
        self.rects.first().map(|r| Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64))
    }
}

enum Cmd {
    Document(Option<Arc<Document>>),
    Query { generation: u64, query: Query, start: usize },
    /// The text of these pages changed (text recognition, `ocr_text.rs`):
    /// search them again for the last search text.
    Refresh(Vec<usize>),
}

enum Event {
    /// The occurrences of `page` (replacing those it had: a page searched
    /// again after its text changed).
    Hits { generation: u64, page: u32, hits: Vec<Hit> },
    Done { generation: u64, truncated: bool },
}

/// What the interface shows about the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    pub count: usize,
    /// Index of the current occurrence in document order.
    pub current: Option<usize>,
    /// The search is still going through the pages.
    pub running: bool,
    /// Stopped at [`MAX_HITS`].
    pub truncated: bool,
    /// A search text is set.
    pub active: bool,
    /// The search text is a regular expression that does not compile
    /// ([`Search::error`] says why).
    pub invalid: bool,
}

/// What [`Search::poll`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Polled {
    /// Something shown changed.
    pub changed: bool,
    /// The first occurrence of this search arrived (and is the current one).
    pub first: bool,
}

pub struct Search {
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    generation: u64,
    /// In document order (page, then text order).
    hits: Vec<Hit>,
    current: Option<usize>,
    running: bool,
    truncated: bool,
    active: bool,
    /// Why the search text cannot be searched for (an invalid expression).
    error: Option<String>,
    /// Bumped whenever the hits or the current one change.
    change: u64,
}

/// Put the occurrences of `page` into `hits` (sorted by page), keeping
/// `current` on the occurrence it pointed at. Returns the index of the first
/// one inserted.
#[cfg_attr(not(test), allow(dead_code))] // (the search uses `replace_page`)
pub fn merge(hits: &mut Vec<Hit>, current: &mut Option<usize>, page: u32, batch: Vec<Hit>) -> usize {
    let at = hits.partition_point(|h| h.page < page);
    let n = batch.len();
    hits.splice(at..at, batch);
    if let Some(c) = current {
        if *c >= at {
            *c += n;
        }
    }
    at
}

/// Put the occurrences of `page` into `hits` in place of those it had
/// (sorted by page), keeping `current` on the occurrence it pointed at (or
/// on the same page, when that page's occurrences were replaced). Returns
/// the index of the first one inserted.
pub fn replace_page(hits: &mut Vec<Hit>, current: &mut Option<usize>, page: u32, batch: Vec<Hit>) -> usize {
    let at = hits.partition_point(|h| h.page < page);
    let end = hits.partition_point(|h| h.page <= page);
    let (old, n) = (end - at, batch.len());
    hits.splice(at..end, batch);
    if let Some(c) = *current {
        *current = if c >= end {
            Some(c - old + n)
        } else if c >= at {
            if n > 0 {
                Some(at + (c - at).min(n - 1))
            } else if hits.is_empty() {
                None
            } else {
                Some(at.min(hits.len() - 1))
            }
        } else {
            Some(c)
        };
    }
    at
}

impl Search {
    /// Start the search thread. `notify` is called (from that thread) when
    /// results are waiting for [`Search::poll`].
    pub fn start(notify: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (tx, cmd_rx) = mpsc::channel();
        let (out_tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdfrust-search".into())
            .spawn(move || run(cmd_rx, out_tx, notify))
            .map_err(|e| log::warn!("text search is unavailable: {e}"))
            .ok()?;
        Some(Self {
            tx,
            rx,
            generation: 0,
            hits: Vec::new(),
            current: None,
            running: false,
            truncated: false,
            active: false,
            error: None,
            change: 0,
        })
    }

    /// A new document is shown (or none): the search is cleared.
    pub fn set_document(&mut self, doc: Option<Arc<Document>>) {
        self.clear();
        let _ = self.tx.send(Cmd::Document(doc));
    }

    /// Look for `text` from page `start` on, with the default options.
    #[allow(dead_code)] // the app searches with `query_with`
    pub fn query(&mut self, text: &str, start: usize) {
        self.query_with(text, SearchOptions::default(), start);
    }

    /// Look for `text` compared as `options` say, from page `start` on. An
    /// empty text clears the search; an invalid regular expression too, and
    /// [`Search::error`] says what is wrong with it.
    pub fn query_with(&mut self, text: &str, options: SearchOptions, start: usize) {
        self.clear();
        let query = match Query::new(text, options) {
            Ok(q) => q,
            Err(QueryError::Empty) => return,
            Err(QueryError::Regex(e)) => {
                self.error = Some(e);
                self.change += 1;
                return;
            }
        };
        self.active = true;
        self.running = true;
        let _ = self.tx.send(Cmd::Query { generation: self.generation, query, start });
    }

    /// The text of `pages` changed (text recognition): the cached compared
    /// forms are dropped and, while a search is set, its occurrences on
    /// those pages are found again.
    pub fn refresh_pages(&mut self, pages: &[usize]) {
        if !pages.is_empty() {
            let _ = self.tx.send(Cmd::Refresh(pages.to_vec()));
        }
    }

    /// Why the last search text could not be searched for.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Make occurrence `i` (document order) the current one.
    pub fn select(&mut self, i: usize) -> Option<&Hit> {
        if i >= self.hits.len() {
            return None;
        }
        self.current = Some(i);
        self.change += 1;
        self.hits.get(i)
    }

    /// Forget the occurrences and abandon a running search.
    pub fn clear(&mut self) {
        // Results of the abandoned search are recognised by their generation.
        self.generation += 1;
        if self.active || !self.hits.is_empty() || self.error.is_some() {
            self.change += 1;
        }
        self.error = None;
        self.hits.clear();
        self.current = None;
        self.running = false;
        self.truncated = false;
        self.active = false;
    }

    /// Take what the thread has found since the last call.
    pub fn poll(&mut self) -> Polled {
        let mut out = Polled::default();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Hits { generation, page, hits } if generation == self.generation => {
                    let found = !hits.is_empty();
                    let at = replace_page(&mut self.hits, &mut self.current, page, hits);
                    if self.current.is_none() && found {
                        // The search starts at the page in view: its first
                        // result is the nearest occurrence.
                        self.current = Some(at);
                        out.first = true;
                    }
                    out.changed = true;
                }
                Event::Done { generation, truncated } if generation == self.generation => {
                    self.running = false;
                    self.truncated = truncated;
                    out.changed = true;
                }
                _ => {}
            }
        }
        if out.changed {
            self.change += 1;
        }
        out
    }

    /// Make the next (`forward`) or previous occurrence the current one,
    /// wrapping around.
    pub fn step(&mut self, forward: bool) -> Option<&Hit> {
        let n = self.hits.len();
        if n == 0 {
            return None;
        }
        let c = match (self.current, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(c), true) => (c + 1) % n,
            (Some(c), false) => (c + n - 1) % n,
        };
        self.current = Some(c);
        self.change += 1;
        self.hits.get(c)
    }

    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn current_hit(&self) -> Option<&Hit> {
        self.current.and_then(|c| self.hits.get(c))
    }

    pub fn change(&self) -> u64 {
        self.change
    }

    pub fn status(&self) -> Status {
        Status {
            count: self.hits.len(),
            current: self.current,
            running: self.running,
            truncated: self.truncated,
            active: self.active,
            invalid: self.error.is_some(),
        }
    }
}

/// The normalized page texts of the last few search forms (most recent
/// first); a form not used for a while is dropped with its texts.
struct Cache {
    pages: usize,
    forms: VecDeque<(Normalization, Vec<Option<Box<str>>>)>,
}

impl Cache {
    fn new(pages: usize) -> Self {
        Self { pages, forms: VecDeque::new() }
    }

    /// The texts of form `n` (made the most recent one).
    fn texts(&mut self, n: Normalization) -> &mut Vec<Option<Box<str>>> {
        match self.forms.iter().position(|(k, _)| *k == n) {
            Some(0) => {}
            Some(i) => {
                let f = self.forms.remove(i).expect("a cached form");
                self.forms.push_front(f);
            }
            None => {
                self.forms.push_front((n, vec![None; self.pages]));
                self.forms.truncate(CACHED_FORMS);
            }
        }
        &mut self.forms[0].1
    }

    /// The text of `pages` changed: their compared forms go.
    fn forget(&mut self, pages: &[usize]) {
        for (_, texts) in &mut self.forms {
            for &p in pages {
                if let Some(t) = texts.get_mut(p) {
                    *t = None;
                }
            }
        }
    }
}

/// The occurrences of `query` on `page` (`None`: the page cannot hold one,
/// or its text cannot be read). `folded` is the page's compared form,
/// filled in when it was not known. The text includes what text
/// recognition read on the page (`ocr_text.rs`).
pub(crate) fn page_hits(doc: &Document, page: usize, query: &Query, folded: &mut Option<Box<str>>) -> Option<Vec<Hit>> {
    if folded.as_deref().is_some_and(|f| !query.is_in(f)) {
        return None;
    }
    let text = crate::ocr_text::page_text(doc, page).ok()?;
    if folded.is_none() {
        *folded = Some(text.normalized(query.normalization()).into_boxed_str());
    }
    Some(
        text.search(query)
            .into_iter()
            .map(|m| Hit {
                page: page as u32,
                rects: m.rects.iter().map(|r| [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32]).collect(),
                snippet: Some(text.snippet(m.range.clone(), SNIPPET_CONTEXT)),
            })
            .filter(|h| !h.rects.is_empty())
            .collect(),
    )
}

fn run(rx: Receiver<Cmd>, tx: Sender<Event>, notify: Arc<dyn Fn() + Send + Sync>) {
    let mut doc: Option<Arc<Document>> = None;
    // Compared form of each page's text, once it has been extracted.
    let mut cache = Cache::new(0);
    let mut pending: Option<Cmd> = None;
    // The last search (pages whose text changed are searched again for it).
    let mut last: Option<(u64, Query)> = None;
    // The recognized text the cache was made with (`ocr_text::Overlay::revision`).
    let mut seen_ocr = crate::ocr_text::overlay().revision();
    // Search `pages` again for the last search; their occurrences replace
    // those they had (also when there are none now).
    let research = |doc: &Document, cache: &mut Cache, last: &Option<(u64, Query)>, pages: &[usize]| -> bool {
        let Some((generation, query)) = last else { return true };
        let n = doc.page_count();
        for &page in pages.iter().filter(|&&p| p < n) {
            let folded = &mut cache.texts(query.normalization())[page];
            let hits = page_hits(doc, page, query, folded).unwrap_or_default();
            if tx.send(Event::Hits { generation: *generation, page: page as u32, hits }).is_err() {
                return false;
            }
        }
        notify();
        true
    };
    loop {
        let cmd = match pending.take() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            },
        };
        match cmd {
            Cmd::Document(d) => {
                cache = Cache::new(d.as_ref().map_or(0, |d| d.page_count()));
                doc = d;
                last = None;
                seen_ocr = crate::ocr_text::overlay().revision();
            }
            Cmd::Refresh(pages) => {
                cache.forget(&pages);
                if let Some(d) = &doc {
                    if !research(d, &mut cache, &last, &pages) {
                        return;
                    }
                }
            }
            Cmd::Query { generation, query, start } => {
                let mut truncated = false;
                // Pages recognized since the cache was made (in another
                // tab, say) are compared anew.
                let rev = crate::ocr_text::overlay().revision();
                if rev != seen_ocr {
                    seen_ocr = rev;
                    if let Some(d) = &doc {
                        cache.forget(&crate::ocr_text::overlay().pages_for_doc(d));
                    }
                }
                last = Some((generation, query.clone()));
                // Pages whose text changed during the search.
                let mut refreshed: Vec<usize> = Vec::new();
                if let Some(doc) = &doc {
                    let n = doc.page_count();
                    let form = query.normalization();
                    let mut total = 0;
                    for k in 0..n {
                        // Something newer to do: this search is abandoned
                        // (a changed page text is not: it is searched again
                        // at the end).
                        while let Ok(c) = rx.try_recv() {
                            match c {
                                Cmd::Refresh(p) => {
                                    cache.forget(&p);
                                    refreshed.extend(p);
                                }
                                c => {
                                    pending = Some(c);
                                    break;
                                }
                            }
                        }
                        if pending.is_some() {
                            break;
                        }
                        let page = (start + k) % n;
                        let folded = &mut cache.texts(form)[page];
                        let Some(hits) = page_hits(doc, page, &query, folded) else { continue };
                        if hits.is_empty() {
                            continue;
                        }
                        total += hits.len();
                        if tx.send(Event::Hits { generation, page: page as u32, hits }).is_err() {
                            return;
                        }
                        notify();
                        if total >= MAX_HITS {
                            truncated = true;
                            break;
                        }
                    }
                    if pending.is_none() && !refreshed.is_empty() {
                        refreshed.sort_unstable();
                        refreshed.dedup();
                        if !research(doc, &mut cache, &last, &refreshed) {
                            return;
                        }
                    }
                }
                if pending.is_none() {
                    if tx.send(Event::Done { generation, truncated }).is_err() {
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

    fn hit(page: u32, x: f32) -> Hit {
        Hit { page, rects: vec![[x, 0.0, x + 1.0, 1.0]], snippet: None }
    }

    #[test]
    fn options_change_what_is_found_and_bad_expressions_say_why() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/long.pdf");
        let doc = Document::open(path).expect("testdata/long.pdf");
        let mut s = Search::start(Arc::new(|| {})).unwrap();
        s.set_document(Some(doc));
        let opts = |case: bool, word: bool, regex: bool| SearchOptions { case_sensitive: case, whole_word: word, regex, ..SearchOptions::default() };
        // Case: "page 15" matches "Page 15" only without match case.
        s.query_with("page 15", opts(true, false, false), 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.status().count, 0);
        // Whole word: "Page 15" no longer finds "Page 150".
        s.query_with("Page 15", opts(true, true, false), 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.hits().iter().map(|h| h.page + 1).collect::<Vec<_>>(), [15]);
        let snip = s.hits()[0].snippet.clone().expect("a snippet");
        let hl: String = snip.text.chars().skip(snip.highlight.start).take(snip.highlight.len()).collect();
        assert_eq!(hl, "Page 15");
        // A regular expression, and one that does not compile.
        s.query_with(r"Page 1\d\b", opts(false, false, true), 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.hits().iter().map(|h| h.page + 1).collect::<Vec<_>>(), (10..20).collect::<Vec<_>>());
        s.query_with("Page (", opts(false, false, true), 0);
        assert!(s.status().invalid && !s.status().active && s.error().is_some());
        s.query_with("Page", opts(false, false, false), 0);
        assert!(!s.status().invalid);
    }

    #[test]
    fn merge_keeps_document_order_and_the_current_occurrence() {
        let mut hits = Vec::new();
        let mut current = None;
        // The search starts on page 5 and wraps around.
        assert_eq!(merge(&mut hits, &mut current, 5, vec![hit(5, 1.0), hit(5, 2.0)]), 0);
        current = Some(1); // the second one on page 5
        assert_eq!(merge(&mut hits, &mut current, 8, vec![hit(8, 1.0)]), 2);
        assert_eq!(current, Some(1), "later pages do not move it");
        assert_eq!(merge(&mut hits, &mut current, 2, vec![hit(2, 1.0), hit(2, 2.0), hit(2, 3.0)]), 0);
        assert_eq!(current, Some(4), "earlier pages shift it");
        assert_eq!(hits[4], hit(5, 2.0));
        assert_eq!(hits.iter().map(|h| h.page).collect::<Vec<_>>(), [2, 2, 2, 5, 5, 8]);
    }

    #[test]
    fn a_page_searched_again_replaces_its_occurrences() {
        let mut hits = vec![hit(1, 1.0), hit(3, 1.0), hit(3, 2.0), hit(5, 1.0)];
        // The current one after the page: shifted by the difference.
        let mut current = Some(3);
        assert_eq!(replace_page(&mut hits, &mut current, 3, vec![hit(3, 9.0)]), 1);
        assert_eq!(hits.iter().map(|h| h.page).collect::<Vec<_>>(), [1, 3, 5]);
        assert_eq!(current, Some(2));
        // On the page: stays on it.
        let mut current = Some(1);
        replace_page(&mut hits, &mut current, 3, vec![hit(3, 4.0), hit(3, 5.0)]);
        assert_eq!((hits.len(), current), (4, Some(1)));
        // The page has none now: the next one.
        let mut current = Some(2);
        replace_page(&mut hits, &mut current, 3, Vec::new());
        assert_eq!(hits.iter().map(|h| h.page).collect::<Vec<_>>(), [1, 5]);
        assert_eq!(current, Some(1));
        // A page that had none: an insertion.
        let mut current = Some(0);
        assert_eq!(replace_page(&mut hits, &mut current, 4, vec![hit(4, 1.0)]), 1);
        assert_eq!((hits.len(), current), (3, Some(0)));
        let mut none = vec![hit(2, 1.0)];
        let mut current = Some(0);
        replace_page(&mut none, &mut current, 2, Vec::new());
        assert_eq!(current, None);
    }

    #[test]
    fn recognized_text_is_found_and_an_open_search_updates() {
        let doc = crate::ocr_text::tests::scan_document(31);
        let key = crate::ocr_text::overlay().key_of(&doc);
        let mut s = Search::start(Arc::new(|| {})).unwrap();
        s.set_document(Some(doc.clone()));
        s.query("faktura", 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.status().count, 0);
        // The scan is recognized while the search is open.
        crate::ocr_text::overlay().insert(key, crate::ocr_text::tests::ocr(0, &[&[("Faktura", [1.0, 2.0, 20.0, 6.0]), ("faktura", [21.0, 2.0, 29.0, 6.0])]]));
        s.refresh_pages(&[0]);
        wait(&mut s, |s| s.status().count == 2);
        assert_eq!(s.current(), Some(0));
        let r = s.hits()[1].rects[0];
        assert!((r[0] - 21.0).abs() < 0.01 && (r[2] - 29.0).abs() < 0.01, "{r:?}");
        // Refreshed again: not doubled.
        s.refresh_pages(&[0]);
        std::thread::sleep(Duration::from_millis(50));
        s.poll();
        assert_eq!(s.status().count, 2);
        // A new search finds it from the start (the cache was renewed).
        s.query("FAKTURA", 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.status().count, 2);
        crate::ocr_text::overlay().remove_document(key);
    }

    fn wait(search: &mut Search, until: impl Fn(&Search) -> bool) {
        let t0 = Instant::now();
        while !until(search) {
            assert!(t0.elapsed() < Duration::from_secs(20), "search did not finish: {:?}", search.status());
            std::thread::sleep(Duration::from_millis(2));
            search.poll();
        }
    }

    #[test]
    fn finds_text_in_a_real_document_starting_at_the_page_in_view() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/long.pdf");
        let doc = Document::open(path).expect("testdata/long.pdf");
        let mut s = Search::start(Arc::new(|| {})).unwrap();
        s.set_document(Some(doc));
        assert!(!s.status().active);

        // Every page has the heading "Page N".
        s.query("page 15", 1200);
        assert!(s.status().active && s.status().running);
        wait(&mut s, |s| !s.status().running);
        let pages: Vec<u32> = s.hits().iter().map(|h| h.page + 1).collect();
        // 15, 150..159, 1500..1599.
        assert_eq!(pages.len(), 111, "{pages:?}");
        assert!(pages.windows(2).all(|w| w[0] <= w[1]), "document order");
        assert_eq!(pages[0], 15);
        // The current occurrence is the first at or after the page in view.
        assert_eq!(s.current_hit().map(|h| h.page + 1), Some(1500));
        let r = s.current_hit().unwrap().first_rect().unwrap();
        assert!(r.width() > 20.0 && r.height() > 5.0 && r.x0 > 0.0 && r.y0 > 0.0, "{r:?}");

        // Stepping wraps around in both directions.
        let c = s.current().unwrap();
        assert_eq!(s.step(false).map(|h| h.page + 1), Some(159));
        assert_eq!(s.current(), Some(c - 1));
        for _ in 0..c {
            s.step(false);
        }
        assert_eq!(s.current_hit().map(|h| h.page + 1), Some(1599));
        assert_eq!(s.step(true).map(|h| h.page + 1), Some(15));

        // A text that is nowhere; then an empty one clears the search.
        let before = s.change();
        s.query("no such words", 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.status().count, 0);
        assert!(s.status().active && s.change() > before);
        s.query("   ", 0);
        assert!(!s.status().active && !s.status().running);

        // A newer search replaces a running one; stale results are dropped.
        s.query("page", 0);
        s.query("Page 2000", 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.hits().iter().map(|h| h.page + 1).collect::<Vec<_>>(), [2000]);

        // Another document clears it.
        s.set_document(None);
        assert_eq!(s.status(), Status::default());
        s.query("page", 0);
        wait(&mut s, |s| !s.status().running);
        assert_eq!(s.status().count, 0);
    }
}
