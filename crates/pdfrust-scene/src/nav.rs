//! Navigation data of a document: destinations, the outline (bookmarks) and
//! link annotations.
//!
//! Everything here reads the document's objects through hayro-syntax only
//! (no page is interpreted) and is done on demand: the outline when it is
//! first asked for, the links of a page when that page's links are asked
//! for. Positions are in the page's own space, as `PageText` gives them: the
//! page as shown (after its `/Rotate`), origin at the top left, y down, in
//! points. The view's own rotation is applied by the caller.

use std::collections::HashMap;
use std::sync::OnceLock;

use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::xref::XRef;
use hayro_interpret::hayro_syntax::Pdf;
use pdfrust_core::kurbo::{Affine, Point, Rect};

/// Outline items read at most (a damaged or hostile outline cannot make
/// the reader allocate without bound).
const MAX_OUTLINE_ITEMS: usize = 50_000;
/// Deepest outline nesting followed.
const MAX_OUTLINE_DEPTH: usize = 64;
/// Link annotations read per page at most.
const MAX_PAGE_LINKS: usize = 5_000;
/// Name tree levels followed at most.
const MAX_TREE_DEPTH: usize = 32;
/// Name tree nodes visited at most per lookup.
const MAX_TREE_NODES: usize = 100_000;
/// Characters kept of an outline title.
const MAX_TITLE_CHARS: usize = 500;

/// A place in the document.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dest {
    /// Page index (0-based).
    pub page: usize,
    /// Point of the page's own space to bring to the top left of the view;
    /// `None`: the page as a whole.
    pub at: Option<Point>,
    /// Whether `at` gives a horizontal position too (otherwise only its
    /// vertical one counts).
    pub has_x: bool,
}

/// What a link or an outline item leads to.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A place in this document.
    Dest(Dest),
    /// An address (`/URI` action), as written in the document.
    Uri(String),
    /// Something the reader never performs: a script, launching a program,
    /// another file, ... (`kind` is a short lower-case word: "javascript",
    /// "launch", "file", or the action's own name).
    Action(String),
}

/// A link annotation of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    /// The active area, page space: `[x0, y0, x1, y1]`.
    pub rect: [f32; 4],
    pub target: Target,
}

impl Link {
    pub fn contains(&self, p: Point) -> bool {
        let r = &self.rect;
        p.x >= r[0] as f64 && p.x <= r[2] as f64 && p.y >= r[1] as f64 && p.y <= r[3] as f64
    }
}

/// One entry of the outline.
#[derive(Debug, Clone, PartialEq)]
pub struct OutlineItem {
    pub title: String,
    /// `None`: the item leads nowhere (or somewhere that does not exist).
    pub target: Option<Target>,
    /// Shown expanded at first (`/Count` > 0).
    pub open: bool,
    pub children: Vec<OutlineItem>,
}

/// How a destination asks for its page to be shown. Coordinates are the
/// page's user space as written (`None`: keep the view's current value, as
/// `null` in the destination means); see [`Dest`] for the place in page
/// space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewFit {
    /// `/XYZ left top zoom`; `zoom` is a factor (1.0 = 100 %), `None` for 0
    /// or `null` (keep the current zoom).
    Xyz { left: Option<f64>, top: Option<f64>, zoom: Option<f64> },
    /// The whole page in the window.
    Fit,
    /// The page's width in the window, `top` at the top.
    FitH { top: Option<f64> },
    /// The page's height in the window, `left` at the left.
    FitV { left: Option<f64> },
    /// The rectangle in the window.
    FitR { left: Option<f64>, bottom: Option<f64>, right: Option<f64>, top: Option<f64> },
    /// The page's bounding box of content in the window (read as `Fit`).
    FitB,
    FitBH { top: Option<f64> },
    FitBV { left: Option<f64> },
}

/// A destination with its view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DestView {
    pub dest: Dest,
    pub fit: ViewFit,
}

impl DestView {
    /// The zoom asked for (1.0 = 100 %): only `/XYZ` with a zoom gives one;
    /// the `Fit*` kinds are fits the viewer computes.
    pub fn zoom(&self) -> Option<f64> {
        match self.fit {
            ViewFit::Xyz { zoom, .. } => zoom,
            _ => None,
        }
    }
}

/// A destination in another document (`GoToR`, `GoToE`): the page is not
/// checked against anything.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteDest {
    Page { page: usize, fit: ViewFit },
    Named(String),
}

/// `/Win` of a Launch action (Windows specific).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WinLaunch {
    pub file: String,
    pub dir: Option<String>,
    /// `open` or `print`.
    pub operation: Option<String>,
    pub params: Option<String>,
}

/// An annotation of a target page (`/A` of an embedded go-to target).
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationRef {
    /// Index into the page's `/Annots`.
    Index(usize),
    /// The annotation's `/NM`.
    Name(String),
}

/// The target dictionary of a `GoToE` action: one step from the current
/// document to its parent or to an embedded child, then on (`next`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmbeddedTarget {
    /// `/R /P`: the parent of the current document; otherwise a child.
    pub to_parent: bool,
    /// `/N`: the child's name in the `/EmbeddedFiles` name tree.
    pub name: Option<String>,
    /// The child's file, when this is the first step and it is in this
    /// document (named in its `/EmbeddedFiles`, or the file of the file
    /// attachment annotation given by `page` / `annotation`).
    pub attachment: Option<crate::attachments::AttachmentId>,
    /// `/P` as a page index of this document (first step only).
    pub page: Option<usize>,
    /// `/P` as a named destination (for later steps: not resolved).
    pub page_name: Option<String>,
    pub annotation: Option<AnnotationRef>,
    pub next: Option<Box<EmbeddedTarget>>,
}

/// One action of a link, an outline item, a page or the document, as
/// written. Nothing here is ever performed: the caller decides what is safe
/// (a script, a program or another file need the user's say).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Action {
    /// A place in this document; `view` is `None` if the destination does
    /// not exist. `name`: the named destination it was given by.
    GoTo { view: Option<DestView>, name: Option<String> },
    /// A place in another file.
    GoToR { file: Option<crate::attachments::FileSpec>, dest: Option<RemoteDest>, new_window: Option<bool> },
    /// A place in an embedded (or the parent) document.
    GoToE {
        file: Option<crate::attachments::FileSpec>,
        dest: Option<RemoteDest>,
        target: Option<EmbeddedTarget>,
        new_window: Option<bool>,
    },
    /// Open or run a file or program.
    Launch { file: Option<crate::attachments::FileSpec>, windows: Option<WinLaunch>, new_window: Option<bool> },
    /// An address: `uri` resolved against the document's `/URI /Base`,
    /// `raw` as written.
    Uri { uri: String, raw: String, is_map: bool },
    /// `NextPage`, `PrevPage`, `FirstPage`, `LastPage` (with the page they
    /// lead to, when known) or a viewer-specific name (`page` `None`).
    Named { name: String, page: Option<usize> },
    /// A script (cut at [`MAX_SCRIPT_CHARS`] characters).
    JavaScript { script: String },
    SubmitForm { url: Option<String> },
    ResetForm,
    ImportData,
    Hide,
    SetOcgState,
    /// Any other kind (`/S` as written; empty if missing).
    Other(String),
}

/// Characters of a script kept by [`Action::JavaScript`].
pub const MAX_SCRIPT_CHARS: usize = 64 * 1024;
/// Actions of one chain (`/Next`) read at most.
const MAX_ACTIONS: usize = 64;
/// Depth of `/Next` chains and `GoToE` targets followed at most.
const MAX_ACTION_DEPTH: usize = 16;
/// Entries of an additional-actions dictionary read at most.
const MAX_TRIGGERS: usize = 32;

/// When an additional action (`/AA`) runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Trigger {
    /// Page `/O`, `/C`.
    PageOpen,
    PageClose,
    /// Annotation `/E`, `/X`, `/D`, `/U`, `/Fo`, `/Bl`, `/PO`, `/PC`, `/PV`, `/PI`.
    CursorEnter,
    CursorExit,
    MouseDown,
    MouseUp,
    FocusIn,
    FocusOut,
    PageOpened,
    PageClosed,
    PageVisible,
    PageInvisible,
    /// Form field `/K`, `/F`, `/V`, `/C`.
    Keystroke,
    Format,
    Validate,
    Calculate,
    /// Document `/WC`, `/WS`, `/DS`, `/WP`, `/DP`.
    WillClose,
    WillSave,
    DidSave,
    WillPrint,
    DidPrint,
    /// A key not defined for its owner.
    Other(String),
}

#[derive(Clone, Copy)]
enum TriggerOwner {
    Page,
    Annotation,
    Document,
}

impl Trigger {
    fn from_key(owner: TriggerOwner, key: &[u8]) -> Self {
        match (owner, key) {
            (TriggerOwner::Page, b"O") => Self::PageOpen,
            (TriggerOwner::Page, b"C") => Self::PageClose,
            (TriggerOwner::Annotation, b"E") => Self::CursorEnter,
            (TriggerOwner::Annotation, b"X") => Self::CursorExit,
            (TriggerOwner::Annotation, b"D") => Self::MouseDown,
            (TriggerOwner::Annotation, b"U") => Self::MouseUp,
            (TriggerOwner::Annotation, b"Fo") => Self::FocusIn,
            (TriggerOwner::Annotation, b"Bl") => Self::FocusOut,
            (TriggerOwner::Annotation, b"PO") => Self::PageOpened,
            (TriggerOwner::Annotation, b"PC") => Self::PageClosed,
            (TriggerOwner::Annotation, b"PV") => Self::PageVisible,
            (TriggerOwner::Annotation, b"PI") => Self::PageInvisible,
            (TriggerOwner::Annotation, b"K") => Self::Keystroke,
            (TriggerOwner::Annotation, b"F") => Self::Format,
            (TriggerOwner::Annotation, b"V") => Self::Validate,
            (TriggerOwner::Annotation, b"C") => Self::Calculate,
            (TriggerOwner::Document, b"WC") => Self::WillClose,
            (TriggerOwner::Document, b"WS") => Self::WillSave,
            (TriggerOwner::Document, b"DS") => Self::DidSave,
            (TriggerOwner::Document, b"WP") => Self::WillPrint,
            (TriggerOwner::Document, b"DP") => Self::DidPrint,
            (_, k) => Self::Other(String::from_utf8_lossy(k).into_owned()),
        }
    }
}

/// An additional action: when it runs and what it does.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggeredAction {
    pub trigger: Trigger,
    /// The action and the ones chained to it (`/Next`), in order.
    pub actions: Vec<Action>,
}

/// A link annotation with everything it does.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkInfo {
    /// The active area, page space: `[x0, y0, x1, y1]` (as [`Link::rect`]).
    pub rect: [f32; 4],
    /// `/Dest` (as a `GoTo`) or `/A` with its chain, in order.
    pub actions: Vec<Action>,
    /// `/AA`.
    pub triggers: Vec<TriggeredAction>,
    /// `/Contents` (an alternate description).
    pub contents: Option<String>,
}

/// An outline item with its actions and style.
#[derive(Debug, Clone, PartialEq)]
pub struct OutlineNode {
    pub title: String,
    /// `/Dest` (as a `GoTo`) or `/A` with its chain.
    pub actions: Vec<Action>,
    pub open: bool,
    /// `/C`: the title's colour (RGB, 0..1).
    pub color: Option<[f32; 3]>,
    /// `/F` bit 1 / bit 2.
    pub italic: bool,
    pub bold: bool,
    pub children: Vec<OutlineNode>,
}

/// One named destination.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedDest {
    pub name: String,
    /// `None`: it leads nowhere (no such page, damaged).
    pub view: Option<DestView>,
}

/// Named destinations listed at most.
const MAX_NAMED_DESTS: usize = 100_000;

/// Per-document state of this module, built on first use.
#[derive(Default)]
pub(crate) struct NavCache {
    /// Page object id → page index.
    pages: OnceLock<HashMap<ObjectIdentifier, usize>>,
    /// `/PageLabels` (`labels.rs`).
    pub(crate) labels: OnceLock<crate::labels::PageLabels>,
    /// `/StructTreeRoot` (`structure.rs`).
    pub(crate) structure: OnceLock<Option<std::sync::Arc<crate::structure::StructTree>>>,
}

/// Read access to what navigation needs of a document.
pub(crate) struct Nav<'a> {
    pdf: &'a Pdf,
    cache: &'a NavCache,
    catalog: Option<Dict<'a>>,
}

impl<'a> Nav<'a> {
    pub(crate) fn new(pdf: &'a Pdf, cache: &'a NavCache) -> Self {
        let xref = pdf.xref();
        let catalog = xref.get::<Dict<'a>>(xref.root_id());
        Self { pdf, cache, catalog }
    }

    pub(crate) fn xref(&self) -> &'a XRef {
        self.pdf.xref()
    }

    pub(crate) fn catalog(&self) -> Option<&Dict<'a>> {
        self.catalog.as_ref()
    }

    pub(crate) fn page_index(&self, id: ObjectIdentifier) -> Option<usize> {
        let map = self.cache.pages.get_or_init(|| {
            let pages = self.pdf.pages();
            let mut m = HashMap::with_capacity(pages.len());
            for (i, p) in pages.iter().enumerate() {
                if let Some(id) = p.raw().obj_id() {
                    m.entry(id).or_insert(i);
                }
            }
            m
        });
        map.get(&id).copied()
    }

    fn page(&self, index: usize) -> Option<&Page<'a>> {
        self.pdf.pages().get(index)
    }

    /// The transform from the user space of page `index` to its own space.
    fn page_transform(&self, index: usize) -> Option<(Affine, Rect)> {
        let page = self.page(index)?;
        let crop = page.intersected_crop_box();
        Some((crate::page_transform(page), Rect::new(crop.x0, crop.y0, crop.x1, crop.y1)))
    }

    /// A user-space rectangle of page `index` in its page space (clipped
    /// to the page; `None` if nothing of it is on the page).
    pub(crate) fn page_rect_of(&self, index: usize, r: hayro_interpret::hayro_syntax::object::Rect) -> Option<[f32; 4]> {
        let (t, _) = self.page_transform(index)?;
        let (w, h) = page_size(self.page(index)?);
        let r = t.transform_rect_bbox(Rect::new(r.x0, r.y0, r.x1, r.y1)).intersect(Rect::new(0.0, 0.0, w, h));
        (r.width() > 0.0 && r.height() > 0.0).then(|| [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32])
    }

    // --------------------------------------------------------- destinations

    /// A destination object: an explicit array, a name or string of a named
    /// destination, or a dictionary with `/D`.
    fn dest(&self, obj: Object<'a>, depth: usize) -> Option<Dest> {
        self.dest_view(obj, depth).map(|v| v.dest)
    }

    /// [`Nav::dest`] with the view the destination asks for.
    pub(crate) fn dest_view(&self, obj: Object<'a>, depth: usize) -> Option<DestView> {
        if depth > 4 {
            return None;
        }
        match obj {
            Object::Array(a) => self.explicit_view(&a),
            Object::Dict(d) => self.dest_view(d.get::<Object<'a>>(b"D")?, depth + 1),
            Object::Name(n) => self.dest_view(self.named_dest(&n)?, depth + 1),
            Object::String(s) => self.dest_view(self.named_dest(&s)?, depth + 1),
            _ => None,
        }
    }

    /// `[page /XYZ left top zoom]`, `[page /FitH top]`, ...
    fn explicit_view(&self, a: &Array<'a>) -> Option<DestView> {
        let mut items = a.raw_iter();
        let page = match items.next()? {
            MaybeRef::Ref(r) => self.page_index(r.into())?,
            // Some producers write a page number (as remote destinations do).
            MaybeRef::NotRef(Object::Number(n)) => {
                let i = n.as_i64();
                (0..self.pdf.pages().len() as i64).contains(&i).then_some(i as usize)?
            }
            MaybeRef::NotRef(Object::Dict(d)) => d.obj_id().and_then(|id| self.page_index(id))?,
            _ => return None,
        };
        let fit = view_fit(items);
        let (left, top) = match fit {
            ViewFit::Xyz { left, top, .. } => (left, top),
            ViewFit::FitH { top } | ViewFit::FitBH { top } => (None, top),
            ViewFit::FitV { left } | ViewFit::FitBV { left } => (left, None),
            ViewFit::FitR { left, top, .. } => (left, top),
            ViewFit::Fit | ViewFit::FitB => (None, None),
        };
        Some(DestView { dest: self.place(page, left, top), fit })
    }

    /// A destination on `page` at user-space `left` / `top` (either may be
    /// missing).
    fn place(&self, page: usize, left: Option<f64>, top: Option<f64>) -> Dest {
        if left.is_none() && top.is_none() {
            return Dest { page, at: None, has_x: false };
        }
        let Some((t, crop)) = self.page_transform(page) else { return Dest { page, at: None, has_x: false } };
        // The missing coordinate is taken from the page's top left corner.
        let user = Point::new(left.unwrap_or(crop.x0), top.unwrap_or(crop.y1));
        let p = t * user;
        // Clamp into the page (producers write positions off the page).
        let size = self.page(page).map(page_size).unwrap_or((0.0, 0.0));
        let at = Point::new(p.x.clamp(0.0, size.0), p.y.clamp(0.0, size.1));
        // Only a vertical position: the view keeps its x (a turned page
        // turns the meaning of the coordinates, then both count).
        let upright = t.as_coeffs()[1].abs() < 1e-9 && t.as_coeffs()[2].abs() < 1e-9;
        let has_x = left.is_some() || !upright;
        if top.is_none() && upright {
            // Only a left edge: the top of the page.
            return Dest { page, at: Some(Point::new(at.x, 0.0)), has_x };
        }
        Dest { page, at: Some(at), has_x }
    }

    /// Look up a named destination: the catalog's `/Dests` dictionary
    /// (PDF 1.1) and the `/Dests` name tree of `/Names`.
    fn named_dest(&self, name: &[u8]) -> Option<Object<'a>> {
        let catalog = self.catalog.as_ref()?;
        if let Some(tree) = catalog.get::<Dict<'a>>(b"Names").and_then(|n| n.get::<Dict<'a>>(b"Dests")) {
            if let Some(v) = name_tree_get(self.pdf.xref(), &tree, name, 0) {
                return Some(v);
            }
        }
        catalog.get::<Dict<'a>>(b"Dests")?.get::<Object<'a>>(name)
    }

    // -------------------------------------------------------------- actions

    /// The target of an action dictionary.
    fn action(&self, a: &Dict<'a>, from_page: Option<usize>) -> Option<Target> {
        let kind = a.get::<Name<'a>>(b"S")?;
        match kind.as_ref() {
            b"GoTo" => self.dest(a.get::<Object<'a>>(b"D")?, 0).map(Target::Dest),
            b"URI" => {
                let uri = a.get::<hayro_interpret::hayro_syntax::object::String<'a>>(b"URI")?;
                let s = String::from_utf8_lossy(&uri).trim().to_owned();
                (!s.is_empty()).then(|| Target::Uri(resolve_uri(self.uri_base().as_deref(), &s)))
            }
            b"Named" => {
                let n = self.pdf.pages().len();
                let page = match a.get::<Name<'a>>(b"N")?.as_ref() {
                    b"FirstPage" => Some(0),
                    b"LastPage" => n.checked_sub(1),
                    b"NextPage" => from_page.map(|p| p + 1).filter(|&p| p < n),
                    b"PrevPage" => from_page.and_then(|p| p.checked_sub(1)),
                    _ => None,
                };
                page.map(|page| Target::Dest(Dest { page, at: None, has_x: false }))
            }
            b"JavaScript" => Some(Target::Action("javascript".into())),
            b"Launch" => Some(Target::Action("launch".into())),
            b"GoToR" | b"GoToE" => Some(Target::Action("file".into())),
            other => Some(Target::Action(String::from_utf8_lossy(other).to_lowercase())),
        }
    }

    /// The target of a link annotation or outline item: `/Dest` or `/A`.
    fn target_of(&self, d: &Dict<'a>, from_page: Option<usize>) -> Option<Target> {
        if let Some(dest) = d.get::<Object<'a>>(b"Dest") {
            return self.dest(dest, 0).map(Target::Dest);
        }
        self.action(&d.get::<Dict<'a>>(b"A")?, from_page)
    }

    // -------------------------------------------------------- typed actions

    /// `/URI /Base` of the catalog.
    pub(crate) fn uri_base(&self) -> Option<String> {
        let base = self.catalog.as_ref()?.get::<Dict<'a>>(b"URI")?.get::<PdfString<'a>>(b"Base")?;
        let s = String::from_utf8_lossy(&base).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }

    /// What `d` does: its `/Dest` as a `GoTo`, or its `/A` with the chain.
    fn actions_of(&self, d: &Dict<'a>, from_page: Option<usize>) -> Vec<Action> {
        if let Some(dest) = d.get::<Object<'a>>(b"Dest") {
            let name = dest_name(&dest);
            return vec![Action::GoTo { view: self.dest_view(dest, 0), name }];
        }
        d.get::<Dict<'a>>(b"A").map(|a| self.actions(&a, from_page)).unwrap_or_default()
    }

    /// Action `a` and those chained to it by `/Next`, depth first.
    pub(crate) fn actions(&self, a: &Dict<'a>, from_page: Option<usize>) -> Vec<Action> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.action_chain(a, None, from_page, &mut out, &mut seen, 0);
        out
    }

    /// `id`: the object `a` was reached through (a reference); direct
    /// dictionaries report the id of the object holding them, so only
    /// references are remembered.
    fn action_chain(
        &self,
        a: &Dict<'a>,
        id: Option<ObjectIdentifier>,
        from_page: Option<usize>,
        out: &mut Vec<Action>,
        seen: &mut std::collections::HashSet<ObjectIdentifier>,
        depth: usize,
    ) {
        if depth > MAX_ACTION_DEPTH || out.len() >= MAX_ACTIONS {
            return;
        }
        if let Some(id) = id {
            if !seen.insert(id) {
                return;
            }
        }
        out.push(self.typed_action(a, from_page));
        match a.get::<Object<'a>>(b"Next") {
            Some(Object::Dict(d)) => {
                let id = a.get_ref(b"Next").map(Into::into);
                self.action_chain(&d, id, from_page, out, seen, depth + 1)
            }
            Some(Object::Array(arr)) => {
                for item in arr.raw_iter() {
                    if out.len() >= MAX_ACTIONS {
                        break;
                    }
                    let (d, id) = match item {
                        MaybeRef::Ref(r) => (self.pdf.xref().get::<Dict<'a>>(r.into()), Some(r.into())),
                        MaybeRef::NotRef(Object::Dict(d)) => (Some(d), None),
                        MaybeRef::NotRef(_) => (None, None),
                    };
                    if let Some(d) = d {
                        self.action_chain(&d, id, from_page, out, seen, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn typed_action(&self, a: &Dict<'a>, from_page: Option<usize>) -> Action {
        let Some(kind) = a.get::<Name<'a>>(b"S") else { return Action::Other(String::new()) };
        let new_window = a.get::<bool>(b"NewWindow");
        let file = || a.get::<Object<'a>>(b"F").and_then(|f| crate::attachments::read_file_spec(&f));
        let remote = || a.get::<Object<'a>>(b"D").and_then(|d| remote_dest(&d));
        match kind.as_ref() {
            b"GoTo" => {
                let d = a.get::<Object<'a>>(b"D");
                let name = d.as_ref().and_then(dest_name);
                Action::GoTo { view: d.and_then(|d| self.dest_view(d, 0)), name }
            }
            b"GoToR" => Action::GoToR { file: file(), dest: remote(), new_window },
            b"GoToE" => Action::GoToE {
                file: file(),
                dest: remote(),
                target: a.get::<Dict<'a>>(b"T").map(|t| self.embedded_target(&t, 0)),
                new_window,
            },
            b"Launch" => Action::Launch { file: file(), windows: a.get::<Dict<'a>>(b"Win").map(|w| win_launch(&w)), new_window },
            b"URI" => {
                let raw = a.get::<PdfString<'a>>(b"URI").map(|u| String::from_utf8_lossy(&u).trim().to_owned()).unwrap_or_default();
                let uri = if raw.is_empty() { raw.clone() } else { resolve_uri(self.uri_base().as_deref(), &raw) };
                Action::Uri { uri, raw, is_map: a.get::<bool>(b"IsMap").unwrap_or(false) }
            }
            b"Named" => {
                let name = a.get::<Name<'a>>(b"N").map(|n| n.as_str().to_owned()).unwrap_or_default();
                let n = self.pdf.pages().len();
                let page = match name.as_str() {
                    "FirstPage" => (n > 0).then_some(0),
                    "LastPage" => n.checked_sub(1),
                    "NextPage" => from_page.map(|p| p + 1).filter(|&p| p < n),
                    "PrevPage" => from_page.and_then(|p| p.checked_sub(1)),
                    _ => None,
                };
                Action::Named { name, page }
            }
            b"JavaScript" => Action::JavaScript { script: a.get::<Object<'a>>(b"JS").map(|js| script_text(&js)).unwrap_or_default() },
            b"SubmitForm" => Action::SubmitForm { url: file().map(|f| f.name) },
            b"ResetForm" => Action::ResetForm,
            b"ImportData" => Action::ImportData,
            b"Hide" => Action::Hide,
            b"SetOCGState" => Action::SetOcgState,
            other => Action::Other(String::from_utf8_lossy(other).into_owned()),
        }
    }

    /// A `GoToE` target dictionary; `depth` 0 is the step from this document.
    fn embedded_target(&self, t: &Dict<'a>, depth: usize) -> EmbeddedTarget {
        let mut out = EmbeddedTarget {
            to_parent: t.get::<Name<'a>>(b"R").is_some_and(|r| r.as_ref() == b"P"),
            name: t.get::<PdfString<'a>>(b"N").map(|s| text_string(&s)),
            ..Default::default()
        };
        match t.get::<Object<'a>>(b"P") {
            Some(Object::Number(n)) => {
                let i = n.as_i64();
                if depth == 0 {
                    out.page = (0..self.pdf.pages().len() as i64).contains(&i).then_some(i as usize);
                } else if i >= 0 {
                    out.page = Some(i as usize);
                }
            }
            Some(Object::String(s)) => {
                if depth == 0 {
                    out.page = self.dest(Object::String(s.clone()), 0).map(|d| d.page);
                }
                out.page_name = Some(text_string(&s));
            }
            _ => {}
        }
        out.annotation = match t.get::<Object<'a>>(b"A") {
            Some(Object::Number(n)) if n.as_i64() >= 0 => Some(AnnotationRef::Index(n.as_i64() as usize)),
            Some(Object::String(s)) => Some(AnnotationRef::Name(text_string(&s))),
            _ => None,
        };
        if depth == 0 && !out.to_parent {
            out.attachment = match (&out.name, out.page, &out.annotation) {
                (Some(_), _, _) => t.get::<PdfString<'a>>(b"N").and_then(|n| {
                    let tree = self.catalog.as_ref()?.get::<Dict<'a>>(b"Names")?.get::<Dict<'a>>(b"EmbeddedFiles")?;
                    let spec = name_tree_get(self.pdf.xref(), &tree, &n, 0)?;
                    crate::attachments::embedded_id(&spec)
                }),
                (None, Some(page), Some(annot)) => self.attachment_annotation(page, annot),
                _ => None,
            };
        }
        if depth < MAX_ACTION_DEPTH {
            out.next = t.get::<Dict<'a>>(b"T").map(|n| Box::new(self.embedded_target(&n, depth + 1)));
        }
        out
    }

    /// The embedded file of a file attachment annotation of page `page`.
    fn attachment_annotation(&self, page: usize, annot: &AnnotationRef) -> Option<crate::attachments::AttachmentId> {
        let annots = self.page(page)?.raw().get::<Array<'a>>(b"Annots")?;
        let a = match annot {
            AnnotationRef::Index(i) => annots.iter::<Dict<'a>>().nth(*i)?,
            AnnotationRef::Name(name) => annots
                .iter::<Dict<'a>>()
                .take(MAX_PAGE_LINKS)
                .find(|a| a.get::<PdfString<'a>>(b"NM").is_some_and(|nm| text_string(&nm) == *name))?,
        };
        crate::attachments::embedded_id(&a.get::<Object<'a>>(b"FS")?)
    }

    /// The additional actions (`/AA`) of `owner`.
    fn triggers(&self, owner: &Dict<'a>, kind: TriggerOwner, from_page: Option<usize>) -> Vec<TriggeredAction> {
        let Some(aa) = owner.get::<Dict<'a>>(b"AA") else { return Vec::new() };
        let mut out = Vec::new();
        for key in aa.keys().take(MAX_TRIGGERS) {
            if let Some(a) = aa.get::<Dict<'a>>(key.as_ref()) {
                out.push(TriggeredAction { trigger: Trigger::from_key(kind, key.as_ref()), actions: self.actions(&a, from_page) });
            }
        }
        out
    }

    pub(crate) fn page_triggers(&self, index: usize) -> Vec<TriggeredAction> {
        match self.page(index) {
            Some(p) => self.triggers(p.raw(), TriggerOwner::Page, Some(index)),
            None => Vec::new(),
        }
    }

    pub(crate) fn document_triggers(&self) -> Vec<TriggeredAction> {
        match self.catalog.as_ref() {
            Some(c) => self.triggers(c, TriggerOwner::Document, None),
            None => Vec::new(),
        }
    }

    /// The catalog's `/OpenAction`: a destination (as a `GoTo`) or actions.
    pub(crate) fn open_action(&self) -> Vec<Action> {
        let Some(c) = self.catalog.as_ref() else { return Vec::new() };
        match c.get::<Object<'a>>(b"OpenAction") {
            Some(Object::Dict(d)) if d.contains_key(b"S") => self.actions(&d, None),
            Some(o) => {
                let name = dest_name(&o);
                vec![Action::GoTo { view: self.dest_view(o, 0), name }]
            }
            None => Vec::new(),
        }
    }

    pub(crate) fn link_infos(&self, index: usize) -> Vec<LinkInfo> {
        let mut out = Vec::new();
        let Some(page) = self.page(index) else { return out };
        let Some(annots) = page.raw().get::<Array<'a>>(b"Annots") else { return out };
        let Some((t, _)) = self.page_transform(index) else { return out };
        let (w, h) = page_size(page);
        let bounds = Rect::new(0.0, 0.0, w, h);
        for a in annots.iter::<Dict<'a>>() {
            if out.len() >= MAX_PAGE_LINKS {
                break;
            }
            if a.get::<Name<'a>>(b"Subtype").is_none_or(|s| s.as_ref() != b"Link") {
                continue;
            }
            let Some(r) = a.get::<hayro_interpret::hayro_syntax::object::Rect>(b"Rect") else { continue };
            let r = t.transform_rect_bbox(Rect::new(r.x0, r.y0, r.x1, r.y1)).intersect(bounds);
            if !(r.width() > 0.0 && r.height() > 0.0) {
                continue;
            }
            out.push(LinkInfo {
                rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32],
                actions: self.actions_of(&a, Some(index)),
                triggers: self.triggers(&a, TriggerOwner::Annotation, Some(index)),
                contents: a.get::<PdfString<'a>>(b"Contents").map(|s| clean_title(&text_string(&s))).filter(|s| !s.is_empty()),
            });
        }
        out
    }

    /// Every named destination: the `/Dests` name tree, then the catalog's
    /// `/Dests` dictionary (names in both: the tree's), sorted by name.
    pub(crate) fn named_destinations(&self) -> Vec<NamedDest> {
        let mut out = Vec::new();
        let Some(catalog) = self.catalog.as_ref() else { return out };
        let mut names = std::collections::HashSet::new();
        if let Some(tree) = catalog.get::<Dict<'a>>(b"Names").and_then(|n| n.get::<Dict<'a>>(b"Dests")) {
            for (k, v) in tree_entries(self.pdf.xref(), &tree, TreeKind::Names, MAX_NAMED_DESTS) {
                let TreeKey::Str(k) = k else { continue };
                if names.insert(k.clone()) {
                    out.push(NamedDest { name: text_string(&k), view: self.dest_view(v, 1) });
                }
            }
        }
        if let Some(d) = catalog.get::<Dict<'a>>(b"Dests") {
            for key in d.keys().take(MAX_NAMED_DESTS.saturating_sub(out.len())) {
                let k = key.as_ref().to_vec();
                if names.insert(k.clone()) {
                    let view = d.get::<Object<'a>>(&k).and_then(|v| self.dest_view(v, 1));
                    out.push(NamedDest { name: String::from_utf8_lossy(&k).into_owned(), view });
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    // -------------------------------------------------------------- outline

    pub(crate) fn outline(&self) -> Vec<OutlineItem> {
        let Some(root) = self.catalog.as_ref().and_then(|c| c.get::<Dict<'a>>(b"Outlines")) else { return Vec::new() };
        let mut budget = MAX_OUTLINE_ITEMS;
        let mut seen = std::collections::HashSet::new();
        if let Some(id) = root.obj_id() {
            seen.insert(id);
        }
        self.outline_level(root.get::<Dict<'a>>(b"First"), 0, &mut budget, &mut seen)
    }

    fn outline_level(
        &self,
        mut item: Option<Dict<'a>>,
        depth: usize,
        budget: &mut usize,
        seen: &mut std::collections::HashSet<ObjectIdentifier>,
    ) -> Vec<OutlineItem> {
        let mut out = Vec::new();
        if depth >= MAX_OUTLINE_DEPTH {
            return out;
        }
        while let Some(d) = item {
            if *budget == 0 {
                break;
            }
            // A damaged outline may link back to an item already read.
            if let Some(id) = d.obj_id() {
                if !seen.insert(id) {
                    break;
                }
            }
            *budget -= 1;
            let title = d
                .get::<hayro_interpret::hayro_syntax::object::String<'a>>(b"Title")
                .map(|s| clean_title(&text_string(&s)))
                .unwrap_or_default();
            let target = self.target_of(&d, None);
            let open = d.get::<i64>(b"Count").is_some_and(|c| c > 0);
            let children = self.outline_level(d.get::<Dict<'a>>(b"First"), depth + 1, budget, seen);
            out.push(OutlineItem { title, target, open, children });
            item = d.get::<Dict<'a>>(b"Next");
        }
        out
    }

    /// The outline with every item's actions and style.
    pub(crate) fn outline_nodes(&self) -> Vec<OutlineNode> {
        let Some(root) = self.catalog.as_ref().and_then(|c| c.get::<Dict<'a>>(b"Outlines")) else { return Vec::new() };
        let mut budget = MAX_OUTLINE_ITEMS;
        let mut seen = std::collections::HashSet::new();
        if let Some(id) = root.obj_id() {
            seen.insert(id);
        }
        self.outline_node_level(root.get::<Dict<'a>>(b"First"), 0, &mut budget, &mut seen)
    }

    fn outline_node_level(
        &self,
        mut item: Option<Dict<'a>>,
        depth: usize,
        budget: &mut usize,
        seen: &mut std::collections::HashSet<ObjectIdentifier>,
    ) -> Vec<OutlineNode> {
        let mut out = Vec::new();
        if depth >= MAX_OUTLINE_DEPTH {
            return out;
        }
        while let Some(d) = item {
            if *budget == 0 {
                break;
            }
            if let Some(id) = d.obj_id() {
                if !seen.insert(id) {
                    break;
                }
            }
            *budget -= 1;
            let title = d.get::<PdfString<'a>>(b"Title").map(|s| clean_title(&text_string(&s))).unwrap_or_default();
            let color = d.get::<Array<'a>>(b"C").and_then(|c| {
                let v: Vec<f32> = c.iter::<f32>().take(3).collect();
                (v.len() == 3 && v.iter().all(|x| x.is_finite())).then(|| [v[0].clamp(0.0, 1.0), v[1].clamp(0.0, 1.0), v[2].clamp(0.0, 1.0)])
            });
            let flags = d.get::<i64>(b"F").unwrap_or(0);
            let children = self.outline_node_level(d.get::<Dict<'a>>(b"First"), depth + 1, budget, seen);
            out.push(OutlineNode {
                title,
                actions: self.actions_of(&d, None),
                open: d.get::<i64>(b"Count").is_some_and(|c| c > 0),
                color,
                italic: flags & 1 != 0,
                bold: flags & 2 != 0,
                children,
            });
            item = d.get::<Dict<'a>>(b"Next");
        }
        out
    }

    // ---------------------------------------------------------------- links

    pub(crate) fn page_links(&self, index: usize) -> Vec<Link> {
        let mut out = Vec::new();
        let Some(page) = self.page(index) else { return out };
        let Some(annots) = page.raw().get::<Array<'a>>(b"Annots") else { return out };
        let Some((t, _)) = self.page_transform(index) else { return out };
        let (w, h) = page_size(page);
        let bounds = Rect::new(0.0, 0.0, w, h);
        for a in annots.iter::<Dict<'a>>() {
            if out.len() >= MAX_PAGE_LINKS {
                break;
            }
            if a.get::<Name<'a>>(b"Subtype").is_none_or(|s| s.as_ref() != b"Link") {
                continue;
            }
            let Some(r) = a.get::<hayro_interpret::hayro_syntax::object::Rect>(b"Rect") else { continue };
            let Some(target) = self.target_of(&a, Some(index)) else { continue };
            let r = t.transform_rect_bbox(Rect::new(r.x0, r.y0, r.x1, r.y1)).intersect(bounds);
            if !(r.width() > 0.0 && r.height() > 0.0) {
                continue;
            }
            out.push(Link { rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32], target });
        }
        out
    }
}

/// The size of `page` as shown, in points (with its `/UserUnit`), as
/// `Document::page_size` gives it.
fn page_size(page: &Page<'_>) -> (f64, f64) {
    let (w, h) = page.render_dimensions();
    let uu = crate::user_unit(page);
    (w as f64 * uu, h as f64 * uu)
}

/// Value of `key` in a name tree (keys are strings, compared bytewise).
/// Every node is visited at most once and at most [`MAX_TREE_NODES`] are
/// visited in all: a damaged or hostile tree whose nodes share kids (a DAG
/// in which every level doubles the paths) would otherwise take 2^depth
/// steps.
fn name_tree_get<'a>(xref: &'a XRef, node: &Dict<'a>, key: &[u8], depth: usize) -> Option<Object<'a>> {
    let mut seen = std::collections::HashSet::new();
    let mut budget = MAX_TREE_NODES;
    name_tree_walk(xref, node, key, depth, &mut seen, &mut budget)
}

fn name_tree_walk<'a>(
    xref: &'a XRef,
    node: &Dict<'a>,
    key: &[u8],
    depth: usize,
    seen: &mut std::collections::HashSet<ObjectIdentifier>,
    budget: &mut usize,
) -> Option<Object<'a>> {
    if depth > MAX_TREE_DEPTH || *budget == 0 {
        return None;
    }
    *budget -= 1;
    if let Some(id) = node.obj_id() {
        if !seen.insert(id) {
            return None;
        }
    }
    if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut it = names.raw_iter();
        while let Some(k) = it.next() {
            let v = it.next()?;
            let k = match k {
                MaybeRef::NotRef(Object::String(s)) => s,
                _ => continue,
            };
            if k.as_ref() == key {
                return match v {
                    MaybeRef::Ref(r) => xref.get::<Object<'a>>(r.into()),
                    MaybeRef::NotRef(o) => Some(o),
                };
            }
        }
    }
    let kids = node.get::<Array<'a>>(b"Kids")?;
    for kid in kids.iter::<Dict<'a>>() {
        if let Some(limits) = kid.get::<Array<'a>>(b"Limits") {
            let mut l = limits.iter::<hayro_interpret::hayro_syntax::object::String<'a>>();
            if let (Some(lo), Some(hi)) = (l.next(), l.next()) {
                if key < lo.as_ref() || key > hi.as_ref() {
                    continue;
                }
            }
        }
        if *budget == 0 {
            return None;
        }
        if let Some(v) = name_tree_walk(xref, &kid, key, depth + 1, seen, budget) {
            return Some(v);
        }
    }
    None
}

/// Which kind of tree [`tree_entries`] walks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TreeKind {
    /// A name tree (`/Names`, string keys).
    Names,
    /// A number tree (`/Nums`, integer keys).
    Numbers,
}

/// A key of a name or number tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TreeKey {
    Str(Vec<u8>),
    Num(i64),
}

/// Every (key, value) of a name or number tree in tree order, at most
/// `max` of them. As [`name_tree_get`], every node is visited once and at
/// most [`MAX_TREE_NODES`] are visited.
pub(crate) fn tree_entries<'a>(xref: &'a XRef, root: &Dict<'a>, kind: TreeKind, max: usize) -> Vec<(TreeKey, Object<'a>)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut budget = MAX_TREE_NODES;
    tree_collect(xref, root, kind, max, 0, &mut seen, &mut budget, &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn tree_collect<'a>(
    xref: &'a XRef,
    node: &Dict<'a>,
    kind: TreeKind,
    max: usize,
    depth: usize,
    seen: &mut std::collections::HashSet<ObjectIdentifier>,
    budget: &mut usize,
    out: &mut Vec<(TreeKey, Object<'a>)>,
) {
    if depth > MAX_TREE_DEPTH || *budget == 0 || out.len() >= max {
        return;
    }
    *budget -= 1;
    if depth == 0 {
        if let Some(id) = node.obj_id() {
            seen.insert(id);
        }
    }
    let resolve = |v: MaybeRef<Object<'a>>| match v {
        MaybeRef::Ref(r) => xref.get::<Object<'a>>(r.into()),
        MaybeRef::NotRef(o) => Some(o),
    };
    let leaf_key: &[u8] = if kind == TreeKind::Names { b"Names" } else { b"Nums" };
    if let Some(items) = node.get::<Array<'a>>(leaf_key) {
        let mut it = items.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            if out.len() >= max {
                return;
            }
            let key = match (kind, resolve(k)) {
                (TreeKind::Names, Some(Object::String(s))) => TreeKey::Str(s.as_ref().to_vec()),
                (TreeKind::Numbers, Some(Object::Number(n))) => TreeKey::Num(n.as_i64()),
                _ => continue,
            };
            if let Some(v) = resolve(v) {
                out.push((key, v));
            }
        }
    }
    if let Some(kids) = node.get::<Array<'a>>(b"Kids") {
        for kid in kids.raw_iter() {
            if *budget == 0 || out.len() >= max {
                return;
            }
            // Only references are remembered (a direct kid reports the id
            // of the object holding it).
            let kid = match kid {
                MaybeRef::Ref(r) => {
                    if !seen.insert(r.into()) {
                        continue;
                    }
                    xref.get::<Dict<'a>>(r.into())
                }
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                MaybeRef::NotRef(_) => None,
            };
            if let Some(kid) = kid {
                tree_collect(xref, &kid, kind, max, depth + 1, seen, budget, out);
            }
        }
    }
}

/// The view kind and numbers after the page of an explicit destination.
fn view_fit<'a>(mut items: impl Iterator<Item = MaybeRef<Object<'a>>>) -> ViewFit {
    let kind = match items.next() {
        Some(MaybeRef::NotRef(Object::Name(n))) => n.as_ref().to_vec(),
        _ => b"Fit".to_vec(),
    };
    let mut nums = items.map(|o| match o {
        MaybeRef::NotRef(Object::Number(n)) => Some(n.as_f64()).filter(|v| v.is_finite()),
        _ => None,
    });
    let mut next = || nums.next().flatten();
    match kind.as_slice() {
        b"XYZ" => {
            let left = next();
            let top = next();
            // 0 and null keep the zoom; absurd factors are not a request.
            let zoom = next().filter(|z| *z > 0.0 && *z <= 1000.0);
            ViewFit::Xyz { left, top, zoom }
        }
        b"FitH" => ViewFit::FitH { top: next() },
        b"FitBH" => ViewFit::FitBH { top: next() },
        b"FitV" => ViewFit::FitV { left: next() },
        b"FitBV" => ViewFit::FitBV { left: next() },
        b"FitR" => {
            let (left, bottom, right, top) = (next(), next(), next(), next());
            ViewFit::FitR { left, bottom, right, top }
        }
        b"FitB" => ViewFit::FitB,
        _ => ViewFit::Fit,
    }
}

/// The name of a named destination (`None` for an explicit one).
fn dest_name(o: &Object<'_>) -> Option<String> {
    match o {
        Object::Name(n) => Some(n.as_str().to_owned()),
        Object::String(s) => Some(text_string(s)),
        _ => None,
    }
}

/// A destination of another document: `[n /Fit]` with a page number, or a name.
fn remote_dest(o: &Object<'_>) -> Option<RemoteDest> {
    match o {
        Object::Array(a) => {
            let mut items = a.raw_iter();
            let page = match items.next()? {
                MaybeRef::NotRef(Object::Number(n)) if n.as_i64() >= 0 => n.as_i64() as usize,
                // A page object of the other file cannot be resolved here.
                _ => 0,
            };
            Some(RemoteDest::Page { page, fit: view_fit(items) })
        }
        Object::Dict(d) => remote_dest(&d.get::<Object<'_>>(b"D")?),
        other => dest_name(other).map(RemoteDest::Named),
    }
}

fn win_launch(w: &Dict<'_>) -> WinLaunch {
    let s = |k: &[u8]| w.get::<PdfString<'_>>(k).map(|s| text_string(&s));
    WinLaunch { file: s(b"F").unwrap_or_default(), dir: s(b"D"), operation: s(b"O"), params: s(b"P") }
}

/// The text of a script: a text string or a stream (cut at
/// [`MAX_SCRIPT_CHARS`]).
fn script_text(o: &Object<'_>) -> String {
    let s = match o {
        Object::String(s) => text_string(s),
        Object::Stream(st) => match st.decoded_data() {
            Ok(b) => text_string(&b[..b.len().min(MAX_SCRIPT_CHARS * 4)]),
            Err(_) => String::new(),
        },
        _ => String::new(),
    };
    s.chars().take(MAX_SCRIPT_CHARS).collect()
}

/// `uri` resolved against `base` (`/URI /Base`): an address with a scheme
/// stays as it is; an absolute path replaces the base's path; anything
/// else is appended to the base's directory.
pub(crate) fn resolve_uri(base: Option<&str>, uri: &str) -> String {
    let has_scheme = |s: &str| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.find(':').is_some_and(|i| s[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)))
    };
    let Some(base) = base.filter(|b| has_scheme(b)) else { return uri.to_owned() };
    if has_scheme(uri) {
        return uri.to_owned();
    }
    // The end of the base's authority (`scheme://host`).
    let after_scheme = base.find("://").map(|i| i + 3).unwrap_or_else(|| base.find(':').map_or(0, |i| i + 1));
    let authority_end = base[after_scheme..].find('/').map_or(base.len(), |i| after_scheme + i);
    if let Some(rest) = uri.strip_prefix("//") {
        let scheme_end = base.find(':').unwrap_or(0);
        return format!("{}://{rest}", &base[..scheme_end]);
    }
    if uri.starts_with('/') {
        return format!("{}{uri}", &base[..authority_end]);
    }
    // Drop the base's query / fragment and its last path segment.
    let base_path = &base[..base[authority_end..].find(['?', '#']).map_or(base.len(), |i| authority_end + i)];
    let dir = match base_path[authority_end..].rfind('/') {
        Some(i) => &base_path[..authority_end + i + 1],
        None => return format!("{base_path}/{uri}"),
    };
    format!("{dir}{uri}")
}

/// Decode a PDF text string: UTF-16BE (with its byte order mark), UTF-8
/// (with its mark) or PDFDocEncoding.
pub(crate) fn text_string(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    b.iter().map(|&c| pdf_doc_char(c)).collect()
}

/// PDFDocEncoding (ISO 32000-1, Annex D.2).
fn pdf_doc_char(c: u8) -> char {
    const LOW: [char; 8] = ['\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}', '\u{02DC}'];
    const HIGH: [char; 32] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}', '\u{2039}', '\u{203A}',
        '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}',
        '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}',
        '\u{017E}', '\u{FFFD}',
    ];
    match c {
        0x18..=0x1F => LOW[(c - 0x18) as usize],
        0x80..=0x9F => HIGH[(c - 0x80) as usize],
        0xA0 => '\u{20AC}',
        _ => c as char,
    }
}

/// A title for display: one line, no control characters, bounded length.
fn clean_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_TITLE_CHARS));
    let mut space = false;
    for ch in s.chars().take(MAX_TITLE_CHARS) {
        if ch.is_control() || ch.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
    }
    out
}

/// Typed navigation data (read on demand, objects only: for a background
/// thread; a damaged document gives empty results, never a panic).
impl crate::Document {
    fn with_nav<T: Default>(&self, f: impl FnOnce(&Nav<'_>) -> T) -> T {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&Nav::new(&self.pdf, &self.nav)))).unwrap_or_default()
    }

    /// The link annotations of page `index` with all their actions and
    /// additional actions (links whose target is missing included).
    pub fn page_link_infos(&self, index: usize) -> Vec<LinkInfo> {
        self.with_nav(|n| n.link_infos(index))
    }

    /// The outline with each item's actions, colour and style.
    pub fn outline_nodes(&self) -> Vec<OutlineNode> {
        self.with_nav(|n| n.outline_nodes())
    }

    /// Additional actions of page `index` (`/AA`: open, close).
    pub fn page_triggers(&self, index: usize) -> Vec<TriggeredAction> {
        self.with_nav(|n| n.page_triggers(index))
    }

    /// Additional actions of the document (`/AA` of the catalog: will
    /// close, will save, ...).
    pub fn document_triggers(&self) -> Vec<TriggeredAction> {
        self.with_nav(|n| n.document_triggers())
    }

    /// `/OpenAction`: a destination (as one `GoTo`) or an action chain;
    /// empty if there is none. See also [`crate::Document::open_settings`].
    pub fn open_actions(&self) -> Vec<Action> {
        self.with_nav(|n| n.open_action())
    }

    /// Every named destination (name tree and `/Dests` dictionary), sorted
    /// by name.
    pub fn named_destinations(&self) -> Vec<NamedDest> {
        self.with_nav(|n| n.named_destinations())
    }

    /// The view of the named destination `name`.
    pub fn named_destination(&self, name: &str) -> Option<DestView> {
        self.with_nav(|n| {
            let key = name.as_bytes();
            n.named_dest(key).and_then(|o| n.dest_view(o, 1))
        })
    }

    /// `/URI /Base` of the document (relative addresses of URI actions
    /// are resolved against it).
    pub fn uri_base(&self) -> Option<String> {
        self.with_nav(|n| n.uri_base())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testpdf::{simple, V};
    use crate::Document;
    use pdfrust_core::{PageSource, SourceError};
    use std::sync::Arc;

    fn open(bytes: Vec<u8>) -> Arc<Document> {
        Document::from_bytes(Arc::new(bytes)).expect("test document opens")
    }

    /// Page `i` of the simple documents is object `10 + 2i`.
    fn page_ref(i: u32) -> V {
        V::Ref(10 + 2 * i)
    }

    fn outline_doc() -> Vec<u8> {
        // Named destinations: "intro" in the old /Dests dictionary, "ch2"
        // and "zeta" in a name tree with two leaves.
        let dests_dict = V::dict(&[("intro", V::Arr(vec![page_ref(0), V::name("Fit")]))]);
        let mut b = simple(
            4,
            &[("Outlines", V::Ref(100)), ("Dests", dests_dict), ("Names", V::dict(&[("Dests", V::Ref(200))]))],
            |_| Vec::new(),
        );
        b.add(200, V::dict(&[("Kids", V::Arr(vec![V::Ref(201), V::Ref(202)]))]));
        b.add(
            201,
            V::dict(&[
                ("Limits", V::Arr(vec![V::str("aaa"), V::str("ch2")])),
                ("Names", V::Arr(vec![V::str("aaa"), V::Arr(vec![page_ref(3), V::name("Fit")]), V::str("ch2"), V::Ref(203)])),
            ]),
        );
        b.add(203, V::dict(&[("D", V::Arr(vec![page_ref(1), V::name("XYZ"), V::Null, V::Real(400.0), V::Null]))]));
        b.add(
            202,
            V::dict(&[
                ("Limits", V::Arr(vec![V::str("m"), V::str("zeta")])),
                ("Names", V::Arr(vec![V::str("zeta"), V::Arr(vec![page_ref(2), V::name("FitH"), V::Real(300.0)])])),
            ]),
        );
        b.add(100, V::dict(&[("Type", V::name("Outlines")), ("First", V::Ref(101)), ("Last", V::Ref(104)), ("Count", V::Int(4))]));
        // 101: explicit XYZ on page 1 with two children; 102 (child): named
        // by string via the name tree; 103 (child): GoTo action with a name
        // in /Dests; 104: a URI, closed, PDFDocEncoding title.
        b.add(
            101,
            V::dict(&[
                ("Title", V::text("Chapter \u{e9}\u{e9}n")),
                ("Parent", V::Ref(100)),
                ("Next", V::Ref(104)),
                ("First", V::Ref(102)),
                ("Last", V::Ref(103)),
                ("Count", V::Int(2)),
                ("Dest", V::Arr(vec![page_ref(0), V::name("XYZ"), V::Real(50.0), V::Real(500.0), V::Int(0)])),
            ]),
        );
        b.add(102, V::dict(&[("Title", V::str("Second\r\nline")), ("Parent", V::Ref(101)), ("Next", V::Ref(103)), ("Dest", V::str("ch2"))]));
        b.add(
            103,
            V::dict(&[("Title", V::str("Intro")), ("Parent", V::Ref(101)), ("A", V::dict(&[("S", V::name("GoTo")), ("D", V::name("intro"))]))]),
        );
        b.add(
            104,
            V::dict(&[
                ("Title", V::Str(b"Web \x84 site".to_vec())),
                ("Parent", V::Ref(100)),
                ("Count", V::Int(-3)),
                ("First", V::Ref(105)),
                ("A", V::dict(&[("S", V::name("URI")), ("URI", V::str("https://example.com/a?b=1"))])),
            ]),
        );
        // A child that links back to itself (a damaged outline).
        b.add(105, V::dict(&[("Title", V::str("Zeta")), ("Parent", V::Ref(104)), ("Next", V::Ref(105)), ("Dest", V::name("zeta"))]));
        b.finish(1)
    }

    #[test]
    fn reads_the_outline_with_every_kind_of_destination() {
        let doc = open(outline_doc());
        let o = doc.outline();
        assert_eq!(o.len(), 2, "{o:#?}");
        let ch = &o[0];
        assert_eq!(ch.title, "Chapter \u{e9}\u{e9}n");
        assert!(ch.open);
        // XYZ 50 500 on a 600 pt high page: 100 pt from the top.
        assert_eq!(ch.target, Some(Target::Dest(Dest { page: 0, at: Some(Point::new(50.0, 100.0)), has_x: true })));
        assert_eq!(ch.children.len(), 2);
        assert_eq!(ch.children[0].title, "Second line");
        // XYZ null 400 null: only the top, 200 pt down.
        assert_eq!(ch.children[0].target, Some(Target::Dest(Dest { page: 1, at: Some(Point::new(0.0, 200.0)), has_x: false })));
        assert_eq!(ch.children[1].target, Some(Target::Dest(Dest { page: 0, at: None, has_x: false })));
        let web = &o[1];
        assert_eq!(web.title, "Web \u{2014} site");
        assert!(!web.open);
        assert_eq!(web.target, Some(Target::Uri("https://example.com/a?b=1".into())));
        assert_eq!(web.children.len(), 1, "the loop back is not followed");
        assert_eq!(web.children[0].target, Some(Target::Dest(Dest { page: 2, at: Some(Point::new(0.0, 300.0)), has_x: false })));
        // A document without an outline.
        assert!(open(simple(1, &[], |_| Vec::new()).finish(1)).outline().is_empty());
    }

    #[test]
    fn reads_link_annotations_in_page_space() {
        let link = |rect: [f64; 4], target: (&str, V)| {
            V::dict(&[("Type", V::name("Annot")), ("Subtype", V::name("Link")), ("Rect", V::rect(rect)), target])
        };
        let action = |kind: &str, extra: (&str, V)| V::dict(&[("S", V::name(kind)), extra]);
        let b = simple(3, &[], |i| {
            if i == 1 {
                let to_first = link([0.0, 0.0, 100.0, 50.0], ("Dest", V::Arr(vec![page_ref(0), V::name("Fit")])));
                return vec![("Rotate".into(), V::Int(90)), ("Annots".into(), V::Arr(vec![to_first]))];
            }
            if i != 0 {
                return Vec::new();
            }
            let annots = vec![
                link([40.0, 500.0, 200.0, 520.0], ("Dest", V::Arr(vec![page_ref(2), V::name("FitH"), V::Real(450.0)]))),
                link([40.0, 400.0, 200.0, 420.0], ("A", action("URI", ("URI", V::str("mailto:someone@example.com"))))),
                link([40.0, 300.0, 200.0, 320.0], ("A", action("JavaScript", ("JS", V::str("app.alert(1)"))))),
                link([40.0, 200.0, 200.0, 220.0], ("A", action("Launch", ("F", V::str("calc.exe"))))),
                link([40.0, 100.0, 200.0, 120.0], ("A", action("Named", ("N", V::name("NextPage"))))),
                // Not links, or leading nowhere: left out.
                V::dict(&[("Subtype", V::name("Text")), ("Rect", V::rect([0.0, 0.0, 10.0, 10.0]))]),
                link([0.0, 0.0, 10.0, 10.0], ("Dest", V::str("missing"))),
            ];
            vec![("Annots".into(), V::Arr(annots))]
        });
        let doc = open(b.finish(1));
        let links = doc.page_links(0);
        assert_eq!(links.len(), 5, "{links:#?}");
        assert_eq!(links[0].rect, [40.0, 80.0, 200.0, 100.0]);
        assert_eq!(links[0].target, Target::Dest(Dest { page: 2, at: Some(Point::new(0.0, 150.0)), has_x: false }));
        assert!(links[0].contains(Point::new(100.0, 90.0)) && !links[0].contains(Point::new(100.0, 101.0)));
        assert_eq!(links[1].target, Target::Uri("mailto:someone@example.com".into()));
        assert_eq!(links[2].target, Target::Action("javascript".into()));
        assert_eq!(links[3].target, Target::Action("launch".into()));
        assert_eq!(links[4].target, Target::Dest(Dest { page: 1, at: None, has_x: false }));
        // A page turned by /Rotate 90 is 600 wide and 400 high; its link in
        // the bottom left corner of user space lands at the top left.
        assert_eq!(doc.page_size(1), pdfrust_core::kurbo::Size::new(600.0, 400.0));
        let turned = doc.page_links(1);
        assert_eq!(turned.len(), 1);
        assert_eq!(turned[0].rect, [0.0, 0.0, 50.0, 100.0]);
        assert!(doc.page_links(2).is_empty() && doc.page_links(99).is_empty());
    }

    #[test]
    fn opens_encrypted_documents_with_the_right_password_only() {
        let mut b = simple(2, &[("Outlines", V::Ref(100))], |_| Vec::new());
        b.add(100, V::dict(&[("First", V::Ref(101)), ("Last", V::Ref(101))]));
        b.add(101, V::dict(&[("Title", V::str("Secret chapter")), ("Parent", V::Ref(100)), ("Dest", V::Arr(vec![page_ref(1), V::name("Fit")]))]));
        b.encrypt("open sesame", "boss", -4);
        let bytes: Arc<Vec<u8>> = Arc::new(b.finish(1));
        assert!(!bytes.windows(14).any(|w| w == b"Secret chapter"), "the strings are encrypted");
        let with = |pw: &str| Document::from_bytes_with_password(bytes.clone(), pw);
        assert!(matches!(Document::from_bytes(bytes.clone()), Err(SourceError::PasswordRequired)));
        assert!(matches!(with("wrong"), Err(SourceError::PasswordRequired)));
        assert!(matches!(with("open sesam"), Err(SourceError::PasswordRequired)));
        for pw in ["open sesame", "boss"] {
            let doc = with(pw).unwrap_or_else(|e| panic!("{pw}: {e}"));
            assert_eq!(doc.page_text(1).unwrap().text().trim(), "Page 2", "{pw}");
            assert_eq!(doc.outline()[0].title, "Secret chapter");
        }

        // Restricted only (no open password): opens as before, without asking.
        let mut b = simple(1, &[], |_| Vec::new());
        b.encrypt("", "boss", -3904);
        let doc = Document::from_bytes(Arc::new(b.finish(1))).expect("no open password");
        assert_eq!(doc.page_text(0).unwrap().text().trim(), "Page 1");
    }

    /// A name tree whose every node lists the same kid twice (2^30 paths)
    /// is looked up in as many steps as it has nodes, and so is one whose
    /// kids lead back to the root.
    #[test]
    fn name_tree_lookups_visit_every_node_once() {
        let mut b = simple(
            1,
            &[("Outlines", V::Ref(100)), ("Names", V::dict(&[("Dests", V::Ref(300))]))],
            |_| Vec::new(),
        );
        const LEVELS: u32 = 30;
        for k in 0..LEVELS {
            b.add(300 + k, V::dict(&[("Kids", V::Arr(vec![V::Ref(301 + k), V::Ref(301 + k)]))]));
        }
        // The last level: a leaf without the key, and a kid back to the root.
        b.add(
            300 + LEVELS,
            V::dict(&[("Names", V::Arr(vec![V::str("other"), V::Arr(vec![page_ref(0), V::name("Fit")])])), ("Kids", V::Arr(vec![V::Ref(300)]))]),
        );
        b.add(100, V::dict(&[("First", V::Ref(101)), ("Last", V::Ref(102))]));
        b.add(101, V::dict(&[("Title", V::str("Missing")), ("Parent", V::Ref(100)), ("Next", V::Ref(102)), ("Dest", V::str("nope"))]));
        b.add(102, V::dict(&[("Title", V::str("Found")), ("Parent", V::Ref(100)), ("Dest", V::str("other"))]));
        let doc = open(b.finish(1));
        let t = std::time::Instant::now();
        let o = doc.outline();
        assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].target, None);
        assert_eq!(o[1].target, Some(Target::Dest(Dest { page: 0, at: None, has_x: false })));
    }

    #[test]
    fn lists_named_destinations() {
        let doc = open(outline_doc());
        let d = doc.named_destinations();
        let names: Vec<&str> = d.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["aaa", "ch2", "intro", "zeta"]);
        assert_eq!(d[1].view.unwrap().dest, Dest { page: 1, at: Some(Point::new(0.0, 200.0)), has_x: false });
        assert_eq!(d[1].view.unwrap().fit, ViewFit::Xyz { left: None, top: Some(400.0), zoom: None });
        assert_eq!(d[3].view.unwrap().fit, ViewFit::FitH { top: Some(300.0) });
        assert_eq!(doc.named_destination("intro").unwrap().dest.page, 0);
        assert_eq!(doc.named_destination("nope"), None);
    }

    #[test]
    fn resolves_relative_uris() {
        let b = Some("https://example.com/docs/guide.pdf?x=1");
        assert_eq!(resolve_uri(b, "page2.html"), "https://example.com/docs/page2.html");
        assert_eq!(resolve_uri(b, "/root.html"), "https://example.com/root.html");
        assert_eq!(resolve_uri(b, "//cdn.example.org/a"), "https://cdn.example.org/a");
        assert_eq!(resolve_uri(b, "mailto:a@b.hr"), "mailto:a@b.hr");
        assert_eq!(resolve_uri(Some("https://example.com"), "a"), "https://example.com/a");
        assert_eq!(resolve_uri(None, "rel/a"), "rel/a");
        assert_eq!(resolve_uri(Some("not a base"), "rel/a"), "rel/a");
    }

    #[test]
    fn surfaces_every_action_as_typed_data() {
        let link = |rect: [f64; 4], a: V| V::dict(&[("Subtype", V::name("Link")), ("Rect", V::rect(rect)), ("A", a)]);
        let act = |s: &str, rest: &[(&str, V)]| {
            let mut e = vec![("S", V::name(s))];
            e.extend(rest.iter().cloned());
            V::dict(&e)
        };
        let mut b = simple(
            3,
            &[
                ("URI", V::dict(&[("Base", V::str("https://example.com/manual/"))])),
                ("Outlines", V::Ref(100)),
                ("AA", V::dict(&[("WC", act("JavaScript", &[("JS", V::str("bye()"))]))])),
                ("Names", V::dict(&[("EmbeddedFiles", V::dict(&[("Names", V::Arr(vec![V::str("inner.pdf"), V::Ref(330)]))]))])),
            ],
            |i| {
                if i != 0 {
                    return Vec::new();
                }
                let annots = vec![
                    link([0.0, 0.0, 10.0, 10.0], act("URI", &[("URI", V::str("ch1.html"))])),
                    link(
                        [0.0, 20.0, 10.0, 30.0],
                        act(
                            "GoToR",
                            &[("F", V::dict(&[("Type", V::name("Filespec")), ("UF", V::text("Dru\u{161}tvo.pdf"))])), ("D", V::Arr(vec![V::Int(4), V::name("FitH"), V::Int(100)])), ("NewWindow", V::Bool(true))],
                        ),
                    ),
                    link(
                        [0.0, 40.0, 10.0, 50.0],
                        act("Launch", &[("Win", V::dict(&[("F", V::str("cmd.exe")), ("P", V::str("/c del"))]))]),
                    ),
                    link([0.0, 60.0, 10.0, 70.0], act("Named", &[("N", V::name("LastPage"))])),
                    link(
                        [0.0, 80.0, 10.0, 90.0],
                        act("GoToE", &[("D", V::str("start")), ("T", V::dict(&[("R", V::name("C")), ("N", V::str("inner.pdf"))]))]),
                    ),
                    // A chain: GoTo page 2, then a URI, then back to the start (a loop).
                    link(
                        [0.0, 100.0, 10.0, 110.0],
                        act("GoTo", &[("D", V::Arr(vec![page_ref(1), V::name("Fit")])), ("Next", V::Arr(vec![V::Ref(120)]))]),
                    ),
                    V::dict(&[
                        ("Subtype", V::name("Link")),
                        ("Rect", V::rect([0.0, 120.0, 10.0, 130.0])),
                        ("Dest", V::str("missing")),
                        ("Contents", V::str("Broken  link")),
                        ("AA", V::dict(&[("E", act("Named", &[("N", V::name("NextPage"))]))])),
                    ]),
                ];
                vec![("Annots".into(), V::Arr(annots)), ("AA".into(), V::dict(&[("O", act("JavaScript", &[("JS", V::str("hi()"))]))]))]
            },
        );
        b.add(120, act("URI", &[("URI", V::str("https://x.org")), ("Next", V::Ref(120))]));
        b.add(330, V::dict(&[("Type", V::name("Filespec")), ("UF", V::str("inner.pdf")), ("EF", V::dict(&[("F", V::Ref(331))]))]));
        b.stream(331, &[("Type", V::name("EmbeddedFile"))], b"%PDF-1.7");
        b.add(100, V::dict(&[("First", V::Ref(101)), ("Last", V::Ref(101))]));
        b.add(
            101,
            V::dict(&[
                ("Title", V::str("Red")),
                ("Parent", V::Ref(100)),
                ("C", V::Arr(vec![V::Real(1.0), V::Real(0.0), V::Real(0.0)])),
                ("F", V::Int(3)),
                ("A", act("Named", &[("N", V::name("FirstPage"))])),
            ]),
        );
        let doc = open(b.finish(1));
        let links = doc.page_link_infos(0);
        assert_eq!(links.len(), 7);
        assert_eq!(
            links[0].actions,
            [Action::Uri { uri: "https://example.com/manual/ch1.html".into(), raw: "ch1.html".into(), is_map: false }]
        );
        // The base applies to the plain link targets as well.
        assert_eq!(doc.page_links(0)[0].target, Target::Uri("https://example.com/manual/ch1.html".into()));
        let Action::GoToR { file, dest, new_window } = &links[1].actions[0] else { panic!("{:?}", links[1]) };
        assert_eq!(file.as_ref().unwrap().name, "Dru\u{161}tvo.pdf");
        assert_eq!(dest, &Some(RemoteDest::Page { page: 4, fit: ViewFit::FitH { top: Some(100.0) } }));
        assert_eq!(*new_window, Some(true));
        let Action::Launch { windows, .. } = &links[2].actions[0] else { panic!() };
        assert_eq!(windows.as_ref().unwrap().params.as_deref(), Some("/c del"));
        assert_eq!(links[3].actions, [Action::Named { name: "LastPage".into(), page: Some(2) }]);
        let Action::GoToE { target, dest, .. } = &links[4].actions[0] else { panic!() };
        assert_eq!(dest, &Some(RemoteDest::Named("start".into())));
        let t = target.as_ref().unwrap();
        assert!(!t.to_parent);
        assert_eq!(t.name.as_deref(), Some("inner.pdf"));
        assert_eq!(t.attachment.map(|a| a.object_number()), Some(331));
        let chain = &links[5].actions;
        assert_eq!(chain.len(), 2, "the loop is followed once: {chain:?}");
        assert!(matches!(&chain[0], Action::GoTo { view: Some(v), name: None } if v.dest.page == 1 && v.fit == ViewFit::Fit));
        assert!(matches!(&chain[1], Action::Uri { uri, .. } if uri == "https://x.org"));
        assert_eq!(links[6].actions, [Action::GoTo { view: None, name: Some("missing".into()) }]);
        assert_eq!(links[6].contents.as_deref(), Some("Broken link"));
        assert_eq!(links[6].triggers, [TriggeredAction { trigger: Trigger::CursorEnter, actions: vec![Action::Named { name: "NextPage".into(), page: Some(1) }] }]);
        assert_eq!(doc.page_triggers(0), [TriggeredAction { trigger: Trigger::PageOpen, actions: vec![Action::JavaScript { script: "hi()".into() }] }]);
        assert!(doc.page_triggers(1).is_empty());
        assert_eq!(doc.document_triggers(), [TriggeredAction { trigger: Trigger::WillClose, actions: vec![Action::JavaScript { script: "bye()".into() }] }]);
        assert_eq!(doc.uri_base().as_deref(), Some("https://example.com/manual/"));
        let o = doc.outline_nodes();
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].color, o[0].italic, o[0].bold), (Some([1.0, 0.0, 0.0]), true, true));
        assert_eq!(o[0].actions, [Action::Named { name: "FirstPage".into(), page: Some(0) }]);
    }

    #[test]
    fn decodes_text_strings() {
        assert_eq!(text_string(b"plain"), "plain");
        assert_eq!(text_string(&[0xFE, 0xFF, 0x01, 0x0D, 0x00, 0x41]), "\u{010D}A");
        assert_eq!(text_string(&[0xEF, 0xBB, 0xBF, 0xC5, 0xBE]), "\u{017E}");
        assert_eq!(text_string(&[0x93, 0xA0, 0xE9]), "\u{FB01}\u{20AC}\u{E9}");
        assert_eq!(clean_title("  a\t\nb  "), "a b");
    }
}
