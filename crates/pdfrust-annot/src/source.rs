//! The edited document as the render engine sees it.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pdfrust_core::kurbo::Size;
use pdfrust_core::{PageContent, PageSource, SourceError};
use pdfrust_scene::Document;

/// Ids of edited sources: far from those of documents and turned sources.
static NEXT_ID: AtomicU64 = AtomicU64::new(1 << 61);

/// Pages without changes come from the document as it was opened (so their
/// drafts refine through a document that stays alive), changed pages from
/// the edited version, interpreted completely in one go: such a page is
/// never a draft that would need its (soon replaced) edited document later.
/// The engine keeps the previous content of a changed page until the new
/// one is there ([`EditedSource::keep_until_loaded`]), so the images it
/// decoded are still in the document's image registry and are not decoded
/// again.
pub struct EditedSource {
    id: u64,
    base: Arc<Document>,
    edited: Arc<Document>,
    changed: Vec<bool>,
    keep: Mutex<HashMap<usize, Vec<Arc<dyn PageContent>>>>,
}

impl EditedSource {
    pub(crate) fn new(base: Arc<Document>, edited: Arc<Document>, changed: &BTreeSet<usize>) -> Arc<Self> {
        let mut flags = vec![false; base.page_count()];
        for &p in changed {
            if let Some(f) = flags.get_mut(p) {
                *f = true;
            }
        }
        Arc::new(Self { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), base, edited, changed: flags, keep: Mutex::default() })
    }

    pub fn edited(&self) -> &Arc<Document> {
        &self.edited
    }

    pub fn base(&self) -> &Arc<Document> {
        &self.base
    }

    pub fn is_changed(&self, page: usize) -> bool {
        self.changed.get(page).copied().unwrap_or(false)
    }

    /// Hold `content` (what the engine showed for `page` before the change)
    /// until the page has been loaded again.
    pub fn keep_until_loaded(&self, page: usize, content: Arc<dyn PageContent>) {
        if let Ok(mut k) = self.keep.lock() {
            k.entry(page).or_default().push(content);
        }
    }

    pub fn kept(&self) -> usize {
        self.keep.lock().map_or(0, |k| k.values().map(Vec::len).sum())
    }
}

impl PageSource for EditedSource {
    fn id(&self) -> u64 {
        self.id
    }

    fn page_count(&self) -> usize {
        self.base.page_count()
    }

    fn page_size(&self, index: usize) -> Size {
        self.base.page_size(index)
    }

    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError> {
        if !self.is_changed(index) {
            return self.base.load_page(index);
        }
        let page = self.edited.load_page_list(index);
        let old = self.keep.lock().ok().and_then(|mut k| k.remove(&index));
        drop(old);
        Ok(page? as Arc<dyn PageContent>)
    }
}
