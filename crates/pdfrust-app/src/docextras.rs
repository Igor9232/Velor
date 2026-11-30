//! What a document says about itself beyond its pages: attachments and an
//! e-invoice, the document properties, named destinations, the structure
//! tree (tags), page labels, typed link actions and how it asks to be
//! opened. One `DocExtras` per document tab (`app/tabs.rs` parks it with the
//! tab); the application's side is `app/extras.rs`.
//!
//! Nothing here keeps the document alive: it holds a `Weak` reference (the
//! reader lets go of a document everywhere before replacing its file), and
//! every read that may take a while runs on a short-lived background thread
//! of its own, started on first use. Nothing a document contains is ever
//! executed here: actions are typed data (`pdfrust_scene::Action`) that the
//! application maps to its own commands or refuses.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, Weak};

use pdfrust_scene::{
    Attachment, AttachmentId, Document, DocumentInfo, EInvoice, FontList, LinkInfo, NamedDest, OpenSettings, PageLabels, RemoteDest,
    StructTree,
};

pub use crate::docextras_text::T;
use crate::l10n::Text;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Fonts: dictionaries visited at most (`Document::fonts`).
pub const FONT_BUDGET: usize = 200_000;
/// Pages whose link actions are kept.
const MAX_LINK_PAGES: usize = 64;

// ------------------------------------------------------------ lazy results

/// A result computed on a background thread on first use.
#[derive(Default)]
pub enum Lazy<T> {
    #[default]
    NotAsked,
    Loading(Receiver<T>),
    Ready(T),
    /// The thread could not start or ended without an answer.
    Failed,
}

impl<T> Lazy<T> {
    pub fn get(&self) -> Option<&T> {
        match self {
            Lazy::Ready(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Lazy::Loading(_))
    }

    pub fn not_asked(&self) -> bool {
        matches!(self, Lazy::NotAsked)
    }

    /// Take the answer if it came; returns whether the state changed.
    fn poll(&mut self) -> bool {
        let Lazy::Loading(rx) = self else { return false };
        match rx.try_recv() {
            Ok(v) => {
                *self = Lazy::Ready(v);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                *self = Lazy::Failed;
                true
            }
        }
    }
}

/// Wakes the frame loop and marks that something changed.
#[derive(Clone)]
struct Notify {
    wake: Wake,
    change: Arc<AtomicU64>,
}

impl Notify {
    fn fire(&self) {
        self.change.fetch_add(1, Ordering::AcqRel);
        (self.wake)();
    }
}

/// Run `f` on a thread of its own; its answer arrives through the result.
fn spawn<T: Send + 'static>(name: &str, notify: &Notify, f: impl FnOnce() -> T + Send + 'static) -> Lazy<T> {
    let (tx, rx) = mpsc::channel();
    let n = notify.clone();
    let started = std::thread::Builder::new().name(format!("pdfrust-{name}")).spawn(move || {
        let v = f();
        let _ = tx.send(v);
        n.fire();
    });
    match started {
        Ok(_) => Lazy::Loading(rx),
        Err(e) => {
            log::warn!("{name}: cannot start a thread: {e}");
            Lazy::Failed
        }
    }
}

// --------------------------------------------------------------- the state

/// The document information read when it is shown (in the background).
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub info: DocumentInfo,
    pub attachments: Vec<Attachment>,
}

/// A dialog of these features.
#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
    /// Go to → Named destination…
    Destinations,
    /// A read-only text (the e-invoice XML).
    Text { title: String, text: String, note: Option<String> },
}

/// A question or a message (a modal of its own, next to the link prompt
/// of `nav.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum Prompt {
    /// Something was not done (a script, a program, an unsupported action)
    /// or went wrong.
    Notice { title: String, body: String, detail: Option<String> },
    /// Open another PDF file (a `GoToR` link) in a new tab.
    OpenFile { path: PathBuf, dest: Option<RemoteDest> },
}

/// What the interface asks for (through `UiAction::Extras`).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Save attachment `i` (index into the list) under a name chosen.
    SaveAttachment(usize),
    /// Save every embedded attachment into a folder chosen.
    SaveAll,
    /// Open PDF attachment `i` in a new tab (from a temporary copy).
    OpenAttachment(usize),
    /// Go to a page (0-based).
    GoToPage(usize),
    SaveInvoiceXml,
    ViewInvoiceXml,
    OpenDestinations,
    /// Go to a named destination.
    GoToNamed(String),
    CloseDialog,
    /// Expand or collapse structure element `i`.
    ToggleTag(usize),
    /// Copy the current page's text in reading order.
    CopyReadingOrder,
    /// The prompt's "Open".
    ConfirmPrompt,
    DismissPrompt,
}

/// What the application does after `poll` (things this module cannot do
/// itself).
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Open this PDF in a new tab, at `dest` if given.
    OpenPdf(PathBuf, Option<RemoteDest>),
    /// Put this text on the clipboard.
    Copy(String),
    /// The attachments list arrived; the document asked for its panel.
    ShowAttachments,
}

/// A file operation's outcome.
enum OpResult {
    Done(Option<String>),
    Failed(String),
    Effect(Effect),
    Dialog(Dialog),
}

/// Want flags (set from the interface, which has only `&DocExtras`).
const WANT_FONTS: u32 = 1;
const WANT_TREE: u32 = 2;
const WANT_DESTS: u32 = 4;

pub struct DocExtras {
    doc: Weak<Document>,
    path: Option<PathBuf>,
    notify: Notify,
    seen: u64,
    /// Read when the document is shown (objects only, quick).
    labels: Option<Arc<PageLabels>>,
    open: Option<OpenSettings>,
    pub summary: Lazy<Summary>,
    pub invoice: Lazy<Option<EInvoice>>,
    pub fonts: Lazy<FontList>,
    pub tree: Lazy<Option<Arc<StructTree>>>,
    pub dests: Lazy<Vec<NamedDest>>,
    links: HashMap<usize, Lazy<Arc<Vec<LinkInfo>>>>,
    link_order: Vec<usize>,
    /// Expanded structure elements.
    pub tag_open: HashSet<usize>,
    pub dialog: Option<Dialog>,
    pub prompt: Option<Prompt>,
    wants: AtomicU32,
    ops: Vec<Receiver<OpResult>>,
    /// The document asked for the attachments panel (`/PageMode`): shown
    /// once the list is known to be non-empty.
    pub show_attachments_when_ready: bool,
    /// The press on a link: its page and rectangle (`nav.rs` keeps only
    /// its target).
    pub pressed_link: Option<(u32, [f32; 4])>,
    /// The title the window shows instead of the file name
    /// (`/DisplayDocTitle`).
    pub display_title: Option<String>,
    /// The file shown last in this tab (the open behaviour applies once
    /// per file, not again on a reload).
    pub last_opened: Option<PathBuf>,
    /// The page layout before the document's own was applied (put back for
    /// the next document of the tab).
    pub layout_before: Option<crate::ui::PageMode>,
    /// The temporary copy of an attachment this tab shows (deleted with it).
    temp: Option<PathBuf>,
    /// Bumped on every change the interface shows.
    change: u64,
}

impl Default for DocExtras {
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl DocExtras {
    pub fn new(wake: Wake) -> Self {
        Self {
            doc: Weak::new(),
            path: None,
            notify: Notify { wake, change: Arc::new(AtomicU64::new(0)) },
            seen: 0,
            labels: None,
            open: None,
            summary: Lazy::NotAsked,
            invoice: Lazy::NotAsked,
            fonts: Lazy::NotAsked,
            tree: Lazy::NotAsked,
            dests: Lazy::NotAsked,
            links: HashMap::new(),
            link_order: Vec::new(),
            tag_open: HashSet::new(),
            dialog: None,
            prompt: None,
            wants: AtomicU32::new(0),
            ops: Vec::new(),
            show_attachments_when_ready: false,
            pressed_link: None,
            display_title: None,
            last_opened: None,
            layout_before: None,
            temp: None,
            change: 0,
        }
    }

    pub fn set_wake(&mut self, wake: Wake) {
        self.notify.wake = wake;
    }

    /// A document is shown (or none). The quick parts are read now, the
    /// summary (information, attachments) in the background.
    pub fn set_document(&mut self, doc: Option<&Arc<Document>>, path: Option<&Path>) {
        self.doc = doc.map_or_else(Weak::new, Arc::downgrade);
        self.path = path.map(Path::to_path_buf);
        // A temporary copy shown here is deleted once the tab shows another
        // file (not while it is only being reopened).
        if let Some(p) = path {
            if let Some(old) = self.temp.take().filter(|t| t.as_path() != p) {
                crate::attachments_panel::release_temp(&old);
            }
            if crate::attachments_panel::is_temp(p) {
                self.temp = Some(p.to_path_buf());
            }
        }
        self.labels = None;
        self.open = None;
        self.summary = Lazy::NotAsked;
        self.invoice = Lazy::NotAsked;
        self.fonts = Lazy::NotAsked;
        self.tree = Lazy::NotAsked;
        self.dests = Lazy::NotAsked;
        self.links.clear();
        self.link_order.clear();
        self.tag_open.clear();
        self.dialog = None;
        self.prompt = None;
        self.wants.store(0, Ordering::Relaxed);
        self.show_attachments_when_ready = false;
        self.pressed_link = None;
        self.display_title = None;
        self.change += 1;
        let Some(doc) = doc else { return };
        // Objects only and kept by the document: cheap enough here, and
        // needed by the first frame (the page box, the initial view).
        let labels = doc.page_labels();
        if !labels.is_empty() {
            self.labels = Some(Arc::new(labels.clone()));
        }
        self.open = Some(doc.open_settings());
        let d = doc.clone();
        self.summary = spawn("docinfo", &self.notify, move || Summary { info: d.document_info(), attachments: d.attachments() });
    }

    pub fn document(&self) -> Option<Arc<Document>> {
        self.doc.upgrade()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn open_settings(&self) -> Option<&OpenSettings> {
        self.open.as_ref()
    }

    /// The page labels, if the document defines any.
    pub fn labels(&self) -> Option<&PageLabels> {
        self.labels.as_deref()
    }

    /// The label of `page` (its 1-based number without labels).
    pub fn page_label(&self, page: usize) -> String {
        self.labels().map_or_else(|| (page + 1).to_string(), |l| l.label(page))
    }

    /// The page a typed label or number stands for.
    pub fn find_page(&self, typed: &str, page_count: usize) -> Option<usize> {
        match self.labels() {
            Some(l) => l.find(typed),
            None => {
                let n: usize = typed.trim().parse().ok()?;
                (n >= 1).then(|| n.min(page_count.max(1)) - 1)
            }
        }
    }

    pub fn info(&self) -> Option<&DocumentInfo> {
        self.summary.get().map(|s| &s.info)
    }

    pub fn attachments(&self) -> &[Attachment] {
        self.summary.get().map_or(&[], |s| s.attachments.as_slice())
    }

    pub fn has_attachments(&self) -> bool {
        !self.attachments().is_empty()
    }

    /// The document has a structure tree (the Tags tab is offered).
    pub fn is_tagged(&self) -> bool {
        self.info().is_some_and(|i| i.has_structure_tree)
    }

    pub fn change(&self) -> u64 {
        self.change
    }

    /// A dialog or prompt of this module is open (it takes the keyboard).
    pub fn modal_open(&self) -> bool {
        self.dialog.is_some() || self.prompt.is_some()
    }

    pub fn want_fonts(&self) {
        self.wants.fetch_or(WANT_FONTS, Ordering::Relaxed);
    }

    pub fn want_tree(&self) {
        self.wants.fetch_or(WANT_TREE, Ordering::Relaxed);
    }

    pub fn want_dests(&self) {
        self.wants.fetch_or(WANT_DESTS, Ordering::Relaxed);
    }

    /// The link actions of `page`, if they were read (see `want_links`).
    pub fn link_infos(&self, page: usize) -> Option<&Arc<Vec<LinkInfo>>> {
        self.links.get(&page)?.get()
    }

    /// Read the link actions of `page` in the background (once).
    pub fn want_links(&mut self, page: usize) {
        if self.links.contains_key(&page) {
            return;
        }
        let Some(doc) = self.document() else { return };
        self.links.insert(page, spawn("links", &self.notify, move || Arc::new(doc.page_link_infos(page))));
        self.link_order.push(page);
        while self.link_order.len() > MAX_LINK_PAGES {
            let old = self.link_order.remove(0);
            self.links.remove(&old);
        }
    }

    /// The link actions of `page` now (read here if they are not at hand:
    /// objects only, bounded).
    pub fn link_infos_now(&mut self, page: usize) -> Option<Arc<Vec<LinkInfo>>> {
        if let Some(l) = self.link_infos(page) {
            return Some(l.clone());
        }
        let doc = self.document()?;
        let infos = Arc::new(doc.page_link_infos(page));
        self.links.insert(page, Lazy::Ready(infos.clone()));
        self.link_order.push(page);
        Some(infos)
    }

    /// Take what the background threads produced and start what the
    /// interface asked for. Returns what the application has to do; the
    /// interface should run again when `change()` moved.
    pub fn poll(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let gen = self.notify.change.load(Ordering::Acquire);
        if gen != self.seen {
            self.seen = gen;
            self.change += 1;
            if self.summary.poll() && self.summary.get().is_some() {
                if self.show_attachments_when_ready && self.has_attachments() {
                    effects.push(Effect::ShowAttachments);
                }
                self.show_attachments_when_ready = false;
                // An e-invoice can only be among the XML attachments.
                if self.attachments().iter().any(crate::attachments_panel::may_be_invoice) {
                    if let Some(d) = self.document() {
                        self.invoice = spawn("einvoice", &self.notify, move || d.e_invoice());
                    }
                } else {
                    self.invoice = Lazy::Ready(None);
                }
            }
            self.invoice.poll();
            self.fonts.poll();
            self.tree.poll();
            self.dests.poll();
            for l in self.links.values_mut() {
                l.poll();
            }
            let mut i = 0;
            while i < self.ops.len() {
                match self.ops[i].try_recv() {
                    Ok(r) => {
                        self.ops.remove(i);
                        match r {
                            OpResult::Done(None) => {}
                            OpResult::Done(Some(msg)) => {
                                self.prompt = Some(Prompt::Notice { title: T::DoneTitle.get().into(), body: msg, detail: None });
                            }
                            OpResult::Failed(why) => {
                                self.prompt = Some(Prompt::Notice { title: T::FailedTitle.get().into(), body: why, detail: None });
                            }
                            OpResult::Effect(e) => effects.push(e),
                            OpResult::Dialog(d) => self.dialog = Some(d),
                        }
                    }
                    Err(TryRecvError::Empty) => i += 1,
                    Err(TryRecvError::Disconnected) => {
                        self.ops.remove(i);
                    }
                }
            }
        }
        let wants = self.wants.swap(0, Ordering::Relaxed);
        if wants != 0 {
            if let Some(doc) = self.document() {
                if wants & WANT_FONTS != 0 && self.fonts.not_asked() {
                    let d = doc.clone();
                    self.fonts = spawn("fonts", &self.notify, move || d.fonts(FONT_BUDGET));
                }
                if wants & WANT_TREE != 0 && self.tree.not_asked() {
                    let d = doc.clone();
                    self.tree = spawn("tags", &self.notify, move || d.structure_tree());
                }
                if wants & WANT_DESTS != 0 && self.dests.not_asked() {
                    let d = doc.clone();
                    self.dests = spawn("dests", &self.notify, move || d.named_destinations());
                }
                self.change += 1;
            }
        }
        effects
    }

    /// Run a file operation (dialog, reading, writing) on a thread; its
    /// outcome is shown when it comes.
    fn operation(&mut self, name: &str, f: impl FnOnce() -> OpResult + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let n = self.notify.clone();
        let ok = std::thread::Builder::new().name(format!("pdfrust-{name}")).spawn(move || {
            let r = f();
            let _ = tx.send(r);
            n.fire();
        });
        match ok {
            Ok(_) => self.ops.push(rx),
            Err(e) => self.prompt = Some(Prompt::Notice { title: T::FailedTitle.get().into(), body: e.to_string(), detail: None }),
        }
    }

    /// Save attachment `i` under a name the user chooses.
    pub fn save_attachment(&mut self, i: usize) {
        let (Some(doc), Some(a)) = (self.document(), self.attachments().get(i).cloned()) else { return };
        let Some(id) = a.id else {
            self.notice(T::FailedTitle.get(), T::NotEmbedded.get());
            return;
        };
        let dir = self.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf);
        self.operation("save-attachment", move || {
            let name = pdfrust_scene::sanitize_file_name(&a.file_name);
            let mut dialog = rfd::FileDialog::new().set_title(T::SaveAttachmentTitle.get()).set_file_name(&name);
            if let Some(d) = dir {
                dialog = dialog.set_directory(d);
            }
            let Some(to) = dialog.save_file() else { return OpResult::Done(None) };
            match crate::attachments_panel::write_attachment(&doc, id, &to) {
                Ok(()) => OpResult::Done(None),
                Err(e) => OpResult::Failed(e),
            }
        });
    }

    /// Save every embedded attachment into a folder.
    pub fn save_all(&mut self) {
        let Some(doc) = self.document() else { return };
        let list: Vec<(AttachmentId, String)> = self.attachments().iter().filter_map(|a| Some((a.id?, a.file_name.clone()))).collect();
        if list.is_empty() {
            return;
        }
        let dir = self.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf);
        self.operation("save-attachments", move || {
            let mut dialog = rfd::FileDialog::new().set_title(T::SaveAllTitle.get());
            if let Some(d) = dir {
                dialog = dialog.set_directory(d);
            }
            let Some(folder) = dialog.pick_folder() else { return OpResult::Done(None) };
            match crate::attachments_panel::save_all_into(&doc, &list, &folder) {
                Ok((n, failed)) if failed.is_empty() => OpResult::Done(Some(T::SavedAll.fill(&[&n, &folder.display()]))),
                Ok((n, failed)) => OpResult::Failed(format!("{}\n{}", T::SavedSome.fill(&[&n, &failed.len()]), failed.join("\n"))),
                Err(e) => OpResult::Failed(e),
            }
        });
    }

    /// Open PDF attachment `i` in a new tab, from a temporary copy.
    pub fn open_attachment(&mut self, i: usize) {
        let Some(a) = self.attachments().get(i).cloned() else { return };
        let Some(id) = a.id else { return };
        self.open_embedded(id, &a.file_name, None);
    }

    /// Open the embedded PDF `id` in a new tab (attachments, `GoToE`).
    pub fn open_embedded(&mut self, id: AttachmentId, file_name: &str, dest: Option<RemoteDest>) {
        let Some(doc) = self.document() else { return };
        let name = pdfrust_scene::sanitize_file_name(file_name);
        self.operation("open-attachment", move || match crate::attachments_panel::temp_copy(&doc, id, &name) {
            Ok(p) => OpResult::Effect(Effect::OpenPdf(p, dest)),
            Err(e) => OpResult::Failed(e),
        });
    }

    pub fn save_invoice_xml(&mut self) {
        let (Some(doc), Some(Some(inv))) = (self.document(), self.invoice.get().cloned()) else { return };
        let dir = self.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf);
        self.operation("save-xml", move || {
            let name = pdfrust_scene::sanitize_file_name(&inv.file_name);
            let mut dialog = rfd::FileDialog::new().set_title(T::SaveXmlTitle.get()).set_file_name(&name).add_filter("XML", &["xml"]);
            if let Some(d) = dir {
                dialog = dialog.set_directory(d);
            }
            let Some(to) = dialog.save_file() else { return OpResult::Done(None) };
            match crate::attachments_panel::write_attachment(&doc, inv.attachment, &to) {
                Ok(()) => OpResult::Done(None),
                Err(e) => OpResult::Failed(e),
            }
        });
    }

    pub fn view_invoice_xml(&mut self) {
        let (Some(doc), Some(Some(inv))) = (self.document(), self.invoice.get().cloned()) else { return };
        self.operation("view-xml", move || match crate::attachments_panel::read_text(&doc, inv.attachment) {
            Ok((text, note)) => OpResult::Dialog(Dialog::Text { title: inv.file_name.clone(), text, note }),
            Err(e) => OpResult::Failed(e),
        });
    }

    /// Copy page `page`'s text in reading order (the plain page text for
    /// an untagged document).
    pub fn copy_reading_order(&mut self, page: usize) {
        let Some(doc) = self.document() else { return };
        self.operation("reading-order", move || {
            let text = match doc.reading_order_text(page) {
                Ok(Some(t)) if !t.trim().is_empty() => Ok(t),
                _ => doc.page_text(page).map(|t| t.text()).map_err(|e| e.to_string()),
            };
            match text {
                Ok(t) => OpResult::Effect(Effect::Copy(t)),
                Err(e) => OpResult::Failed(e),
            }
        });
    }

    pub fn notice(&mut self, title: &str, body: &str) {
        self.prompt = Some(Prompt::Notice { title: title.into(), body: body.into(), detail: None });
        self.change += 1;
    }

    pub fn notice_with(&mut self, title: &str, body: String, detail: Option<String>) {
        self.prompt = Some(Prompt::Notice { title: title.into(), body, detail });
        self.change += 1;
    }

    pub fn touch(&mut self) {
        self.change += 1;
    }
}

impl Drop for DocExtras {
    fn drop(&mut self) {
        // A tab showing a temporary copy of an attachment closed.
        if let Some(p) = self.temp.take() {
            crate::attachments_panel::release_temp(&p);
        }
    }
}

// ------------------------------------------------- destinations of new tabs

/// Where documents being opened in a new tab (a `GoToR` or `GoToE` link)
/// are to be shown, by path.
static PENDING_DEST: Mutex<Vec<(PathBuf, RemoteDest)>> = Mutex::new(Vec::new());

pub fn set_pending_dest(path: &Path, dest: RemoteDest) {
    let mut g = PENDING_DEST.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(p, _)| p != path);
    g.push((path.to_path_buf(), dest));
    if g.len() > 16 {
        g.remove(0);
    }
}

pub fn take_pending_dest(path: &Path) -> Option<RemoteDest> {
    let mut g = PENDING_DEST.lock().unwrap_or_else(|e| e.into_inner());
    let i = g.iter().position(|(p, _)| crate::recent::normalize(p) == crate::recent::normalize(path))?;
    Some(g.remove(i).1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_is_read_without_being_kept() {
        use pdfrust_scene::testpdf::{simple, V};
        let b = simple(3, &[("PageLabels", V::dict(&[("Nums", V::Arr(vec![V::Int(0), V::dict(&[("S", V::name("r"))]), V::Int(2), V::dict(&[("S", V::name("D"))])]))]))], |_| Vec::new());
        let doc = Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let mut x = DocExtras::default();
        x.set_document(Some(&doc), Some(Path::new("C:/x.pdf")));
        assert_eq!(x.page_label(0), "i");
        assert_eq!(x.page_label(2), "1");
        assert_eq!(x.find_page("ii", 3), Some(1));
        assert_eq!(x.find_page("3", 3), Some(2), "a page number when no label matches");
        let t0 = std::time::Instant::now();
        while x.summary.is_loading() {
            x.poll();
            assert!(t0.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(x.info().map(|i| i.page_count), Some(3));
        assert!(!x.has_attachments());
        drop(doc);
        assert!(x.document().is_none(), "only a weak reference is kept");
        let mut plain = DocExtras::default();
        assert_eq!(plain.find_page("7", 5), Some(4), "clamped to the last page");
        assert_eq!(plain.find_page("x", 5), None);
        plain.set_document(None, None);
        assert!(plain.poll().is_empty());
    }

    #[test]
    fn pending_destinations_are_taken_once() {
        let p = Path::new("C:/docs/b.pdf");
        set_pending_dest(p, RemoteDest::Named("x".into()));
        assert_eq!(take_pending_dest(p), Some(RemoteDest::Named("x".into())));
        assert_eq!(take_pending_dest(p), None);
    }
}
