//! An input document: the memory-mapped file parsed by hayro-syntax, plus
//! what the writer needs to know about its page tree.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::object::{Dict, ObjectIdentifier};
use hayro_syntax::{LoadPdfError, Pdf};
use rustc_hash::FxHashSet;

use crate::EditError;

/// An opened input PDF.
pub struct Doc {
    path: PathBuf,
    pdf: Pdf,
    encrypted: bool,
    /// Encrypted, and its permissions do not allow changing the pages (and
    /// the owner password was not given).
    restricted: bool,
    /// Digitally signed (or with usage rights): a rewrite invalidates that.
    signed: bool,
    /// Object of every page (`None` for a page dictionary that is not an
    /// indirect object of its own).
    page_ids: Vec<Option<ObjectIdentifier>>,
    /// Every page object, and every node of the page tree above them.
    page_set: FxHashSet<ObjectIdentifier>,
    tree_nodes: FxHashSet<ObjectIdentifier>,
}

impl Doc {
    /// Open a PDF file. The file is memory-mapped, never read into memory as
    /// a whole; encrypted files (that open without a password) are decrypted
    /// as they are read.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EditError> {
        Self::open_with(path, None)
    }

    /// [`Doc::open`] with the password of an encrypted file (the user or
    /// the owner password; tried after the empty one). The owner password
    /// lifts the restrictions of the file's permissions.
    pub fn open_with(path: impl AsRef<Path>, password: Option<&str>) -> Result<Self, EditError> {
        let path = path.as_ref().to_path_buf();
        let fail = |reason: String| EditError::Open { path: path.clone(), reason };
        let file = std::fs::File::open(&path).map_err(|e| fail(e.to_string()))?;
        // SAFETY: read-only mapping; as with every memory-mapped reader the
        // file must not be truncated by another process while it is open.
        let map = Arc::new(unsafe { memmap2::Mmap::map(&file) }.map_err(|e| fail(e.to_string()))?);
        let encrypted = has_encrypt_entry(&map[..]);
        let password = password.filter(|p| !p.is_empty());
        let load = |pw: &str| match catch_unwind(AssertUnwindSafe(|| Pdf::new_with_password(map.clone(), pw))) {
            Ok(Ok(pdf)) => Ok(pdf),
            Ok(Err(LoadPdfError::Decryption(_))) => Err(None),
            Ok(Err(LoadPdfError::Invalid)) => Err(Some("not a readable PDF file")),
            Err(_) => Err(Some("the file could not be parsed")),
        };
        // The empty password first: with it the file opens for anyone (and
        // a password given is then the owner password, if it opens it too).
        let (pdf, with_password) = match load("") {
            Ok(pdf) => (pdf, false),
            Err(Some(reason)) => return Err(fail(reason.into())),
            Err(None) => match password.map(load) {
                Some(Ok(pdf)) => (pdf, true),
                Some(Err(Some(reason))) => return Err(fail(reason.into())),
                _ => return Err(EditError::Password(path)),
            },
        };
        let (page_ids, page_set, tree_nodes) =
            catch_unwind(AssertUnwindSafe(|| page_tree(&pdf))).map_err(|_| fail("the page tree could not be read".into()))?;
        if page_ids.is_empty() {
            return Err(fail("the document has no pages".into()));
        }
        let restricted = encrypted && {
            let sec = crate::security::read(&map[..]);
            let allowed = sec.as_ref().is_none_or(|s| s.allows_assembly());
            let owner = match (password, with_password) {
                (None, _) => false,
                // The user password is empty: a password that opens the
                // file is the owner password.
                (Some(pw), false) => load(pw).is_ok(),
                // Opened with a password: the owner's unless it is the
                // user password (revisions 5 and 6 cannot be told apart
                // here, so their permissions stay).
                (Some(pw), true) => sec.as_ref().and_then(|s| s.is_user_password(pw.as_bytes())) == Some(false),
            };
            !allowed && !owner
        };
        let signed = catch_unwind(AssertUnwindSafe(|| is_signed(&pdf))).unwrap_or(false);
        Ok(Self { path, pdf, encrypted, restricted, signed, page_ids, page_set, tree_nodes })
    }

    /// The file is encrypted and its permissions do not allow changing its
    /// pages (the owner password was not given): the tools refuse it.
    pub fn is_restricted(&self) -> bool {
        self.restricted
    }

    /// The file is digitally signed (or carries usage rights): whatever is
    /// written from it does not keep the signatures valid, so they are
    /// removed (see [`crate::Outcome::signatures_removed`]).
    pub fn is_signed(&self) -> bool {
        self.signed
    }

    /// What the caller should tell the user before writing from this file.
    pub fn notices(&self) -> crate::Notices {
        crate::Notices { encrypted: self.encrypted, signed: self.signed, restricted: self.restricted }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn page_count(&self) -> usize {
        self.page_ids.len()
    }

    /// Whether the file is encrypted (it is decrypted on reading; whatever
    /// is written from it is not encrypted).
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    /// Size of page `index` as shown (crop box, after its /Rotate), in user
    /// space units: not scaled by `/UserUnit` (a `/UserUnit 2` page with a
    /// MediaBox of 100 x 200 gives (100, 200); its physical size is twice
    /// that, see `pdfrust_scene::Document::page_size`). The boxes written
    /// to output files are copied as they are.
    pub fn page_size(&self, index: usize) -> Option<(f32, f32)> {
        self.pdf.pages().get(index).map(|p| p.render_dimensions())
    }

    /// The page's /Rotate, 0, 90, 180 or 270.
    pub fn page_rotation(&self, index: usize) -> Option<i32> {
        self.pdf.pages().get(index).map(|p| rotation_degrees(p.rotation()))
    }

    pub(crate) fn pdf(&self) -> &Pdf {
        &self.pdf
    }

    pub(crate) fn page_id(&self, index: usize) -> Option<ObjectIdentifier> {
        self.page_ids.get(index).copied().flatten()
    }

    /// `id` is a page of this document.
    pub(crate) fn is_page(&self, id: &ObjectIdentifier) -> bool {
        self.page_set.contains(id)
    }

    /// `id` is a node of the page tree (not a page).
    pub(crate) fn is_tree_node(&self, id: &ObjectIdentifier) -> bool {
        self.tree_nodes.contains(id)
    }

    pub(crate) fn catalog(&self) -> Option<Dict<'_>> {
        let xref = self.pdf.xref();
        xref.get::<Dict<'_>>(xref.root_id())
    }
}

pub(crate) fn rotation_degrees(r: hayro_syntax::page::Rotation) -> i32 {
    use hayro_syntax::page::Rotation;
    match r {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    }
}

/// The page objects in document order, the set of them, and the nodes of the
/// page tree above them (found through /Parent links and the catalog).
type PageTree = (Vec<Option<ObjectIdentifier>>, FxHashSet<ObjectIdentifier>, FxHashSet<ObjectIdentifier>);

fn page_tree(pdf: &Pdf) -> PageTree {
    let xref = pdf.xref();
    let mut nodes = FxHashSet::default();
    if let Some(r) = xref.get::<Dict<'_>>(xref.root_id()).and_then(|c| c.get_ref(b"Pages")) {
        nodes.insert(r.into());
    }
    let pages = pdf.pages();
    for page in pages.iter() {
        let mut parent = page.raw().get_ref(b"Parent");
        let mut depth = 0;
        while let Some(r) = parent {
            let id: ObjectIdentifier = r.into();
            if !nodes.insert(id) || depth > 64 {
                break;
            }
            depth += 1;
            parent = xref.get::<Dict<'_>>(id).and_then(|d| d.get_ref(b"Parent"));
        }
    }
    let mut seen = FxHashSet::default();
    let ids: Vec<Option<ObjectIdentifier>> = pages
        .iter()
        .map(|p| {
            // A page dictionary written directly into its parent's /Kids
            // reports its parent's object.
            p.raw().obj_id().filter(|id| !nodes.contains(id) && seen.insert(*id))
        })
        .collect();
    let set = ids.iter().flatten().copied().collect();
    (ids, set, nodes)
}

/// Whether the document is signed: /AcroForm /SigFlags says so, a signature
/// field has a value, or the catalog has /Perms (DocMDP, usage rights).
fn is_signed(pdf: &Pdf) -> bool {
    use hayro_syntax::object::{Array, Name, Object};
    let xref = pdf.xref();
    let Some(cat) = xref.get::<Dict<'_>>(xref.root_id()) else { return false };
    if cat.contains_key(b"Perms") {
        return true;
    }
    let Some(form) = cat.get::<Dict<'_>>(b"AcroForm") else { return false };
    if form.get::<Object<'_>>(b"SigFlags").and_then(|o| o.into_number()).is_some_and(|n| n.as_i64() & 1 != 0) {
        return true;
    }
    // Every field, with the field type it inherits.
    let mut stack: Vec<(Dict<'_>, bool, u32)> =
        form.get::<Array<'_>>(b"Fields").map(|a| a.iter::<Dict<'_>>().map(|d| (d, false, 0)).collect()).unwrap_or_default();
    let mut seen = 0usize;
    let mut visit = TreeVisit::new();
    while let Some((field, parent_sig, depth)) = stack.pop() {
        seen += 1;
        if seen > 100_000 || depth > 32 {
            break;
        }
        let sig = match field.get::<Name<'_>>(b"FT") {
            Some(ft) => &*ft == b"Sig",
            None => parent_sig,
        };
        if sig && field.contains_key(b"V") {
            return true;
        }
        stack.extend(tree_kids_of(pdf, &field, &mut visit).into_iter().map(|k| (k, sig, depth + 1)));
    }
    false
}

/// Whether the last trailer of `data` has an /Encrypt entry (hayro decrypts
/// transparently and does not say).
fn has_encrypt_entry(data: &[u8]) -> bool {
    let Some(pos) = rfind(data, b"startxref") else { return false };
    let digits: Vec<u8> =
        data[pos + 9..].iter().copied().skip_while(|b| b.is_ascii_whitespace()).take_while(|b| b.is_ascii_digit()).collect();
    let Some(offset) = std::str::from_utf8(&digits).ok().and_then(|s| s.parse::<usize>().ok()) else {
        return find(data, b"/Encrypt").is_some();
    };
    if offset >= data.len() {
        return find(data, b"/Encrypt").is_some();
    }
    let tail = &data[offset..];
    // A cross-reference table: the trailer after it. A cross-reference
    // stream: its dictionary, before the stream data.
    let region = if tail.starts_with(b"xref") {
        match find(tail, b"trailer") {
            Some(t) => &tail[t..],
            None => tail,
        }
    } else {
        match find(tail, b"stream") {
            Some(s) => &tail[..s],
            None => tail,
        }
    };
    let region = &region[..region.len().min(64 << 10)];
    find(region, b"/Encrypt").is_some()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let start = hay.len().saturating_sub(64 << 10);
    hay[start..].windows(needle.len()).rposition(|w| w == needle).map(|p| p + start).or_else(|| hay.windows(needle.len()).rposition(|w| w == needle))
}

/// Nodes of a tree walk (name tree, number tree, field tree) already
/// visited, and how many more may be: each node object is visited once, so
/// a tree whose nodes are shared (a DAG: a node listing the next one three
/// times, twelve levels deep, is 3^12 paths to one leaf) or that loops costs
/// one visit per object, and a hostile tree at most `TREE_NODE_BUDGET`
/// visits in all.
pub(crate) struct TreeVisit {
    seen: FxHashSet<ObjectIdentifier>,
    left: usize,
}

/// Tree nodes visited at most by one walk.
pub(crate) const TREE_NODE_BUDGET: usize = 200_000;

impl TreeVisit {
    pub(crate) fn new() -> Self {
        Self { seen: FxHashSet::default(), left: TREE_NODE_BUDGET }
    }

    /// Whether to visit a node: `id` is its object (`None`: a direct
    /// dictionary, visited where it stands).
    pub(crate) fn enter(&mut self, id: Option<ObjectIdentifier>) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        id.is_none_or(|id| self.seen.insert(id))
    }

    /// [`TreeVisit::enter`] for a node of a model whose references are
    /// object numbers.
    pub(crate) fn enter_num(&mut self, num: Option<u32>) -> bool {
        self.enter(num.map(|n| ObjectIdentifier::new(n, 0)))
    }
}

/// The `/Kids` of tree node `node` not visited yet (see [`TreeVisit`]),
/// resolved, in order.
pub(crate) fn tree_kids<'a>(doc: &'a Doc, node: &Dict<'a>, visit: &mut TreeVisit) -> Vec<Dict<'a>> {
    tree_kids_of(doc.pdf(), node, visit)
}

fn tree_kids_of<'a>(pdf: &'a Pdf, node: &Dict<'a>, visit: &mut TreeVisit) -> Vec<Dict<'a>> {
    use hayro_syntax::object::{Array, MaybeRef};
    let Some(kids) = node.get::<Array<'a>>(b"Kids") else { return Vec::new() };
    let mut out = Vec::new();
    for k in kids.raw_iter() {
        let (id, d) = match k {
            MaybeRef::Ref(r) => {
                let id: ObjectIdentifier = r.into();
                (Some(id), pdf.xref().get::<Dict<'a>>(id))
            }
            MaybeRef::NotRef(o) => (None, o.into_dict()),
        };
        let Some(d) = d else { continue };
        if !visit.enter(id) {
            continue;
        }
        out.push(d);
    }
    out
}
