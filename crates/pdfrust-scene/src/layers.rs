//! Optional content ("layers", PDF 32000-1 8.11): the document's
//! `/OCProperties`, the visibility of every optional content group (OCG) in
//! a document view, and views with other visibilities.
//!
//! * [`Layers`] is the layer tree of the default configuration (`/D`): the
//!   groups with their names, `/Locked`, `/RBGroups` (radio buttons) and
//!   `/Order` (nesting and labels), and their initial visibility on screen
//!   and in print.
//! * The visibility of a view is the default configuration (`/BaseState`,
//!   `/ON`, `/OFF`), groups whose `/Intent` does not match the
//!   configuration's being ignored (always on), then the automatic states
//!   (`/AS`) of the view's event (`View` for the screen, `Print` for
//!   [`Document::for_print`]) with the groups' `/Usage` (categories `View`,
//!   `Print`, `Export`, `Zoom` at 100 %), and the user's changes
//!   ([`Document::with_layers`]; when printing, the automatic print states
//!   win over them).
//! * The interpreter asks [`OcState::visible`] (through
//!   `InterpreterSettings::optional_content`) about every `BDC /OC`, XObject
//!   `/OC` and annotation `/OC`: an OCG is on or off, an OCMD follows its
//!   visibility expression (`/VE`) or else its `/OCGs` with the `/P` policy.
//! * The groups a page's recording asked about are kept with its display
//!   list ([`collect`]); a view with other visibilities reuses the loaded
//!   pages that asked about none of the changed groups ([`PageMemo`]).

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro_interpret::{InterpreterSettings, OptionalContentFn};
use parking_lot::Mutex;
use pdfrust_core::SourceError;
use pdfrust_core::kurbo::Rect;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Document;
use crate::encode::EncodeOptions;
use crate::list::PageList;

/// Optional content groups read at most.
const MAX_OCGS: usize = 10_000;
/// Nodes of the `/Order` tree read at most, and its deepest nesting.
const MAX_ORDER_NODES: usize = 50_000;
const MAX_ORDER_DEPTH: usize = 32;
/// Deepest nesting of a visibility expression followed.
const MAX_VE_DEPTH: u32 = 32;
/// Entries of `/AS`, `/RBGroups` and similar arrays read at most.
const MAX_ARRAY_ENTRIES: usize = 10_000;

/// An optional content group: its object number and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId {
    pub object: u32,
    pub generation: i32,
}

impl From<ObjectIdentifier> for LayerId {
    fn from(id: ObjectIdentifier) -> Self {
        Self { object: id.obj_number, generation: id.gen_number }
    }
}

impl From<LayerId> for ObjectIdentifier {
    fn from(id: LayerId) -> Self {
        ObjectIdentifier::new(id.object, id.generation)
    }
}

/// What a group's `/Usage` dictionary says (only what the reader uses).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayerUsage {
    /// `/View /ViewState`.
    pub view: Option<bool>,
    /// `/Print /PrintState`.
    pub print: Option<bool>,
    /// `/Export /ExportState`.
    pub export: Option<bool>,
    /// `/Zoom /min /max` (magnification, 1.0 = 100 %; `max` may be
    /// infinite).
    pub zoom: Option<(f64, f64)>,
    /// `/Print /Subtype` (`Watermark`, `Trapping`, `PrintersMarks`, ...).
    pub print_subtype: Option<String>,
}

/// An optional content group of the document.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: LayerId,
    /// `/Name` (empty if missing).
    pub name: String,
    /// `/Intent` of the group (`View` if missing).
    pub intents: Vec<String>,
    /// In the configuration's `/Locked`: the user must not change it.
    pub locked: bool,
    /// Initial visibility on screen (default configuration and the
    /// automatic `View` states).
    pub visible: bool,
    /// Initial visibility when printing (default configuration and the
    /// automatic `Print` states).
    pub print_visible: bool,
    /// The configuration's intent does not include the group's: it has no
    /// effect on visibility (its content is always shown).
    pub ignored: bool,
    /// Listed in `/Order` (a reader shows only those).
    pub in_order: bool,
    /// Indices into [`Layers::radio_groups`] of the groups it belongs to.
    pub radio_groups: Vec<usize>,
    pub usage: LayerUsage,
}

/// A node of the layer tree ([`Layers::order`]).
#[derive(Clone, Debug, PartialEq)]
pub enum LayerNode {
    /// A group, with the groups nested under it.
    Layer { id: LayerId, children: Vec<LayerNode> },
    /// A label (a text string heading a sub-array of `/Order`) and the
    /// nodes under it.
    Label { label: String, children: Vec<LayerNode> },
}

/// The layers of a document (its default optional content configuration).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layers {
    /// Every group of `/OCGs`, in that order.
    pub layers: Vec<Layer>,
    /// The tree to show (`/Order`); empty if the configuration has none (a
    /// reader then shows `layers` flat).
    pub order: Vec<LayerNode>,
    /// `/RBGroups`: at most one group of each is on at a time.
    pub radio_groups: Vec<Vec<LayerId>>,
    /// `/Name` and `/Creator` of the configuration.
    pub name: Option<String>,
    pub creator: Option<String>,
    /// `/Intent` of the configuration (`View` if missing).
    pub intents: Vec<String>,
    /// Names of the alternate configurations (`/Configs`), not applied.
    pub alternate_configs: Vec<String>,
}

impl Layers {
    /// Whether the document has no optional content.
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    pub fn get(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }
}

/// The event whose automatic states (`/AS`) apply to a view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    View,
    Print,
}

/// One `/AS` entry: when `event` happens, the `ocgs` are set as their
/// `/Usage` says for `categories`.
struct AutoState {
    event: Vec<u8>,
    categories: Vec<Vec<u8>>,
    ocgs: Vec<ObjectIdentifier>,
}

/// Element `k` of `a`, resolved, if it is an array (a referenced
/// sub-array of `/Order` or `/VE`).
fn array_at<'a>(a: &Array<'a>, k: usize) -> Option<Array<'a>> {
    match a.iter::<Object<'a>>().nth(k)? {
        Object::Array(s) => Some(s),
        _ => None,
    }
}

/// `/OCProperties` as read once per document.
pub(crate) struct OcProps {
    info: Arc<Layers>,
    /// Index of every group in `info.layers`.
    index: FxHashMap<ObjectIdentifier, usize>,
    /// The groups off in the default configuration (`/BaseState`, `/ON`,
    /// `/OFF`), before automatic states.
    base_off: FxHashSet<ObjectIdentifier>,
    /// Groups without effect (intent mismatch).
    ignored: Arc<FxHashSet<ObjectIdentifier>>,
    auto: Vec<AutoState>,
}

fn name_bytes(o: &Object<'_>) -> Option<Vec<u8>> {
    match o {
        Object::Name(n) => Some(n.as_ref().to_vec()),
        _ => None,
    }
}

/// A PDF text string as Rust text (UTF-16BE or UTF-8 with their byte
/// order marks, else PDFDocEncoding read as Latin-1).
fn text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    b.iter().map(|&c| c as char).collect()
}

/// The object references in `key` of `d`: one reference or an array of them.
fn refs(d: &Dict<'_>, key: &[u8]) -> Vec<ObjectIdentifier> {
    if let Some(a) = d.get::<Array<'_>>(key) {
        return a
            .raw_iter()
            .take(MAX_ARRAY_ENTRIES)
            .filter_map(|i| i.as_obj_ref().map(Into::into))
            .collect();
    }
    d.get_ref(key).map(|r| vec![r.into()]).unwrap_or_default()
}

/// `/Intent`: a name or an array of names (`default` if missing).
fn intents(d: &Dict<'_>, default: &str) -> Vec<String> {
    if let Some(n) = d.get::<Name<'_>>(b"Intent") {
        return vec![n.as_str().to_owned()];
    }
    if let Some(a) = d.get::<Array<'_>>(b"Intent") {
        let v: Vec<String> = a.iter::<Name<'_>>().take(64).map(|n| n.as_str().to_owned()).collect();
        if !v.is_empty() {
            return v;
        }
    }
    vec![default.to_owned()]
}

fn state_name(d: Option<Dict<'_>>, key: &[u8]) -> Option<bool> {
    match d?.get::<Name<'_>>(key)?.as_ref() {
        b"ON" => Some(true),
        b"OFF" => Some(false),
        _ => None,
    }
}

fn usage(ocg: &Dict<'_>) -> LayerUsage {
    let Some(u) = ocg.get::<Dict<'_>>(b"Usage") else { return LayerUsage::default() };
    let zoom = u.get::<Dict<'_>>(b"Zoom").map(|z| {
        let min = z.get::<f64>(b"min").filter(|v| v.is_finite()).unwrap_or(0.0);
        let max = z.get::<f64>(b"max").filter(|v| v.is_finite()).unwrap_or(f64::INFINITY);
        (min, max)
    });
    LayerUsage {
        view: state_name(u.get::<Dict<'_>>(b"View"), b"ViewState"),
        print: state_name(u.get::<Dict<'_>>(b"Print"), b"PrintState"),
        export: state_name(u.get::<Dict<'_>>(b"Export"), b"ExportState"),
        zoom,
        print_subtype: u
            .get::<Dict<'_>>(b"Print")
            .and_then(|p| p.get::<Name<'_>>(b"Subtype"))
            .map(|n| n.as_str().to_owned()),
    }
}

impl OcProps {
    /// `/OCProperties` of `pdf`'s catalog; `None` without optional content.
    pub(crate) fn read(pdf: &Pdf) -> Option<Self> {
        let xref = pdf.xref();
        let catalog = xref.get::<Dict<'_>>(xref.root_id())?;
        let props = catalog.get::<Dict<'_>>(b"OCProperties")?;
        let ocgs: Vec<ObjectIdentifier> = refs(&props, b"OCGs").into_iter().take(MAX_OCGS).collect();
        let config = props.get::<Dict<'_>>(b"D").unwrap_or_default();
        let config_intents = intents(&config, "View");
        let all_intents = config_intents.iter().any(|i| i == "All");

        let mut index = FxHashMap::default();
        let mut layers = Vec::new();
        let mut ignored = FxHashSet::default();
        for id in ocgs {
            if index.contains_key(&id) {
                continue;
            }
            let d = xref.get::<Dict<'_>>(id).unwrap_or_default();
            let own = intents(&d, "View");
            let is_ignored = !all_intents && !own.iter().any(|i| config_intents.contains(i));
            if is_ignored {
                ignored.insert(id);
            }
            index.insert(id, layers.len());
            layers.push(Layer {
                id: id.into(),
                name: d.get::<PdfString<'_>>(b"Name").map(|s| text(&s)).unwrap_or_default(),
                intents: own,
                locked: false,
                visible: true,
                print_visible: true,
                ignored: is_ignored,
                in_order: false,
                radio_groups: Vec::new(),
                usage: usage(&d),
            });
        }

        // The default configuration.
        let mut base_off = FxHashSet::default();
        if config.get::<Name<'_>>(b"BaseState").is_some_and(|b| b.as_ref() == b"OFF") {
            base_off.extend(index.keys().copied());
        }
        for id in refs(&config, b"ON") {
            base_off.remove(&id);
        }
        for id in refs(&config, b"OFF") {
            base_off.insert(id);
        }
        for id in refs(&config, b"Locked") {
            if let Some(&i) = index.get(&id) {
                layers[i].locked = true;
            }
        }
        let mut radio_groups = Vec::new();
        if let Some(rb) = config.get::<Array<'_>>(b"RBGroups") {
            for group in rb.iter::<Array<'_>>().take(MAX_ARRAY_ENTRIES) {
                let ids: Vec<ObjectIdentifier> = group
                    .raw_iter()
                    .take(MAX_ARRAY_ENTRIES)
                    .filter_map(|i| i.as_obj_ref().map(Into::into))
                    .filter(|id| index.contains_key(id))
                    .collect();
                if ids.is_empty() {
                    continue;
                }
                let g = radio_groups.len();
                for id in &ids {
                    let l = &mut layers[index[id]];
                    if !l.radio_groups.contains(&g) {
                        l.radio_groups.push(g);
                    }
                }
                radio_groups.push(ids.into_iter().map(LayerId::from).collect());
            }
        }
        let mut auto = Vec::new();
        if let Some(a) = config.get::<Array<'_>>(b"AS") {
            for d in a.iter::<Dict<'_>>().take(MAX_ARRAY_ENTRIES) {
                let event = d.get::<Name<'_>>(b"Event").map(|n| n.as_ref().to_vec()).unwrap_or_default();
                let categories = match d.get::<Object<'_>>(b"Category") {
                    Some(Object::Array(c)) => c.iter::<Object<'_>>().take(16).filter_map(|o| name_bytes(&o)).collect(),
                    Some(o) => name_bytes(&o).into_iter().collect(),
                    None => Vec::new(),
                };
                auto.push(AutoState { event, categories, ocgs: refs(&d, b"OCGs") });
            }
        }

        let mut order = Vec::new();
        if let Some(o) = config.get::<Array<'_>>(b"Order") {
            let mut budget = MAX_ORDER_NODES;
            let mut seen = FxHashSet::default();
            order = order_level(&o, &index, &mut layers, 0, &mut budget, &mut seen);
        }

        let mut out = Self {
            info: Arc::new(Layers::default()),
            index,
            base_off,
            ignored: Arc::new(ignored),
            auto,
        };
        let view = out.state(Event::View, &[]);
        let print = out.state(Event::Print, &[]);
        for l in &mut layers {
            let id = l.id.into();
            l.visible = view.is_on(id);
            l.print_visible = print.is_on(id);
        }
        out.info = Arc::new(Layers {
            layers,
            order,
            radio_groups,
            name: config.get::<PdfString<'_>>(b"Name").map(|s| text(&s)),
            creator: config.get::<PdfString<'_>>(b"Creator").map(|s| text(&s)),
            intents: config_intents,
            alternate_configs: props
                .get::<Array<'_>>(b"Configs")
                .map(|c| {
                    c.iter::<Dict<'_>>()
                        .take(256)
                        .map(|d| d.get::<PdfString<'_>>(b"Name").map(|s| text(&s)).unwrap_or_default())
                        .collect()
                })
                .unwrap_or_default(),
        });
        Some(out)
    }

    /// What the `/Usage` of group `id` says for `categories` when `event`
    /// happens: on only if every category that says something says on.
    fn auto_state(&self, id: ObjectIdentifier, categories: &[Vec<u8>]) -> Option<bool> {
        let u = &self.info.layers.get(*self.index.get(&id)?)?.usage;
        let mut out = None;
        for c in categories {
            let v = match c.as_slice() {
                b"View" => u.view,
                b"Print" => u.print,
                b"Export" => u.export,
                // At 100 %: a view is recorded once for every zoom level.
                b"Zoom" => u.zoom.map(|(min, max)| min <= 1.0 && 1.0 < max),
                _ => None,
            };
            if let Some(v) = v {
                out = Some(out.unwrap_or(true) && v);
            }
        }
        out
    }

    /// The visibility for `event` with the user's `changes`.
    fn state(&self, event: Event, changes: &[(ObjectIdentifier, bool)]) -> OcState {
        let mut off = self.base_off.clone();
        let set = |off: &mut FxHashSet<ObjectIdentifier>, id: ObjectIdentifier, on: bool| {
            if on {
                off.remove(&id);
            } else {
                off.insert(id);
            }
        };
        let name: &[u8] = match event {
            Event::View => b"View",
            Event::Print => b"Print",
        };
        let auto = |off: &mut FxHashSet<ObjectIdentifier>| {
            for a in self.auto.iter().filter(|a| a.event == name) {
                for &id in &a.ocgs {
                    if let Some(on) = self.auto_state(id, &a.categories) {
                        if on {
                            off.remove(&id);
                        } else {
                            off.insert(id);
                        }
                    }
                }
            }
        };
        match event {
            Event::View => {
                auto(&mut off);
                for &(id, on) in changes {
                    set(&mut off, id, on);
                }
            }
            // A print state the document asks for wins over what is shown.
            Event::Print => {
                for &(id, on) in changes {
                    set(&mut off, id, on);
                }
                auto(&mut off);
            }
        }
        OcState { off, ignored: self.ignored.clone() }
    }
}

/// One level of `/Order`: group references (a sub-array right after a
/// group holds its children), sub-arrays whose first element is a text
/// string (a labelled collection) or not (unlabelled nesting).
fn order_level(
    a: &Array<'_>,
    index: &FxHashMap<ObjectIdentifier, usize>,
    layers: &mut [Layer],
    depth: usize,
    budget: &mut usize,
    seen: &mut FxHashSet<ObjectIdentifier>,
) -> Vec<LayerNode> {
    let mut out: Vec<LayerNode> = Vec::new();
    if depth > MAX_ORDER_DEPTH {
        return out;
    }
    for (k, item) in a.raw_iter().enumerate() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let sub = match item {
            MaybeRef::Ref(r) => {
                let id: ObjectIdentifier = r.into();
                if let Some(&i) = index.get(&id) {
                    // A group listed twice is shown once.
                    if seen.insert(id) {
                        layers[i].in_order = true;
                        out.push(LayerNode::Layer { id: id.into(), children: Vec::new() });
                    }
                    continue;
                }
                // A reference to a sub-array.
                match array_at(a, k) {
                    Some(s) => s,
                    None => continue,
                }
            }
            MaybeRef::NotRef(Object::Array(s)) => s,
            MaybeRef::NotRef(_) => continue,
        };
        let label = match sub.raw_iter().next() {
            Some(MaybeRef::NotRef(Object::String(s))) => Some(text(&s)),
            _ => None,
        };
        let mut children = order_level(&sub, index, layers, depth + 1, budget, seen);
        match label {
            Some(label) => {
                // The label itself is the first element: not a node.
                out.push(LayerNode::Label { label, children });
            }
            None => match out.last_mut() {
                Some(LayerNode::Layer { children: c, .. }) if c.is_empty() => *c = children,
                // Nesting without a parent group: the nodes at this level.
                _ => out.append(&mut children),
            },
        }
    }
    out
}

/// The visibility of the groups in one view.
pub(crate) struct OcState {
    off: FxHashSet<ObjectIdentifier>,
    ignored: Arc<FxHashSet<ObjectIdentifier>>,
}

impl OcState {
    fn is_on(&self, id: ObjectIdentifier) -> bool {
        !self.off.contains(&id) || self.ignored.contains(&id)
    }

    fn ocg(&self, id: ObjectIdentifier) -> bool {
        note(id);
        self.is_on(id)
    }

    /// Whether optional content with the dictionary `d` (an OCG or an OCMD,
    /// object `id`) is visible.
    pub(crate) fn visible(&self, d: &Dict<'_>, id: Option<ObjectIdentifier>) -> bool {
        let is_ocmd = d.get::<Name<'_>>(b"Type").is_some_and(|n| n.as_ref() == b"OCMD");
        if !is_ocmd {
            return match id.or_else(|| d.obj_id()) {
                Some(id) => self.ocg(id),
                None => true,
            };
        }
        if let Some(ve) = d.get::<Array<'_>>(b"VE") {
            if let Some(v) = self.expression(&ve, 0) {
                return v;
            }
        }
        let ids = refs(d, b"OCGs");
        if ids.is_empty() {
            return true;
        }
        let on: Vec<bool> = ids.iter().map(|&id| self.ocg(id)).collect();
        match d.get::<Name<'_>>(b"P").as_ref().map(|n| n.as_ref()) {
            Some(b"AllOn") => on.iter().all(|&v| v),
            Some(b"AnyOff") => on.iter().any(|&v| !v),
            Some(b"AllOff") => on.iter().all(|&v| !v),
            _ => on.iter().any(|&v| v),
        }
    }

    /// A visibility expression: `[/And e ...]`, `[/Or e ...]`, `[/Not e]`,
    /// each `e` a group or an expression. `None` if malformed. Every
    /// operand is evaluated (the page depends on all of them).
    fn expression(&self, a: &Array<'_>, depth: u32) -> Option<bool> {
        if depth > MAX_VE_DEPTH {
            return None;
        }
        let mut items = a.raw_iter();
        let op = match items.next()? {
            MaybeRef::NotRef(Object::Name(n)) => n.as_ref().to_vec(),
            _ => return None,
        };
        let mut values = Vec::new();
        for (k, item) in items.enumerate().take(MAX_ARRAY_ENTRIES) {
            let v = match item {
                MaybeRef::Ref(r) => match array_at(a, k + 1) {
                    // A reference to a sub-expression.
                    Some(sub) => self.expression(&sub, depth + 1),
                    None => Some(self.ocg(r.into())),
                },
                MaybeRef::NotRef(Object::Array(sub)) => self.expression(&sub, depth + 1),
                MaybeRef::NotRef(_) => None,
            };
            values.push(v?);
        }
        match op.as_slice() {
            b"And" => Some(values.iter().all(|&v| v)),
            b"Or" => Some(values.iter().any(|&v| v)),
            b"Not" if values.len() == 1 => Some(!values[0]),
            _ => None,
        }
    }
}

thread_local! {
    /// The groups asked about by the recordings running on this thread
    /// (innermost last; see [`collect`]).
    static ASKED: RefCell<Vec<FxHashSet<ObjectIdentifier>>> = const { RefCell::new(Vec::new()) };
}

fn note(id: ObjectIdentifier) {
    ASKED.with(|a| {
        if let Some(top) = a.borrow_mut().last_mut() {
            top.insert(id);
        }
    });
}

/// Run `f` (a page interpretation on this thread) and return the groups
/// the interpreter asked about meanwhile, sorted.
pub(crate) fn collect<T>(f: impl FnOnce() -> T) -> (T, Vec<ObjectIdentifier>) {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0 {
                ASKED.with(|a| a.borrow_mut().pop());
            }
        }
    }
    ASKED.with(|a| a.borrow_mut().push(FxHashSet::default()));
    let mut guard = Guard(false);
    let out = f();
    guard.0 = true;
    let mut ids: Vec<ObjectIdentifier> = ASKED.with(|a| a.borrow_mut().pop()).unwrap_or_default().into_iter().collect();
    ids.sort_unstable();
    (out, ids)
}

/// The optional content of one document view.
pub(crate) struct OcView {
    props: Arc<OcProps>,
    event: Event,
    /// The user's changes, in order.
    changes: Vec<(ObjectIdentifier, bool)>,
    state: Arc<OcState>,
}

impl OcView {
    fn new(props: Arc<OcProps>, event: Event, changes: Vec<(ObjectIdentifier, bool)>) -> Self {
        let state = Arc::new(props.state(event, &changes));
        Self { props, event, changes, state }
    }

    fn hook(&self) -> OptionalContentFn {
        let state = self.state.clone();
        Arc::new(move |d, id| state.visible(d, id))
    }
}

/// What a view of a document records (beyond the interpreter settings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecordOptions {
    /// Only `Widget` annotations (form fields) are kept.
    pub(crate) widgets_only: bool,
}

/// The pages a view of a document has loaded (weakly) and the ones it was
/// handed by the view it was made from, to reuse instead of recording them
/// again; and the pages' visible bounds.
#[derive(Default)]
pub(crate) struct PageMemo {
    pages: Mutex<FxHashMap<usize, MemoSlot>>,
}

#[derive(Default)]
struct MemoSlot {
    loaded: Weak<PageList>,
    /// From the parent view, until it is loaded.
    seed: Option<Arc<PageList>>,
    bounds: Option<Option<Rect>>,
}

impl PageMemo {
    /// Page `index` was loaded (or refined) in this view.
    pub(crate) fn note(&self, index: usize, page: &Arc<PageList>) {
        self.pages.lock().entry(index).or_default().loaded = Arc::downgrade(page);
    }

    /// Forget every page (tests that need a page unshared).
    #[cfg(test)]
    pub(crate) fn forget(&self) {
        self.pages.lock().clear();
    }

    /// The page handed over by the parent view, once.
    pub(crate) fn take_seed(&self, index: usize) -> Option<Arc<PageList>> {
        self.pages.lock().get_mut(&index)?.seed.take()
    }

    /// The loaded page `index`, if it is still alive.
    fn page(&self, index: usize) -> Option<Arc<PageList>> {
        let p = self.pages.lock();
        let s = p.get(&index)?;
        s.loaded.upgrade().or_else(|| s.seed.clone())
    }

    pub(crate) fn bounds(&self, index: usize) -> Option<Option<Rect>> {
        self.pages.lock().get(&index)?.bounds
    }

    pub(crate) fn set_bounds(&self, index: usize, b: Option<Rect>) {
        self.pages.lock().entry(index).or_default().bounds = Some(b);
    }

    /// The memo of a child view: the pages alive here for which `keep`
    /// holds, as seeds (with their bounds).
    fn handed_down(&self, keep: impl Fn(&PageList) -> bool) -> PageMemo {
        let p = self.pages.lock();
        let mut out = FxHashMap::default();
        for (&i, s) in p.iter() {
            let page = s.loaded.upgrade().or_else(|| s.seed.clone());
            if let Some(page) = page.filter(|pg| keep(pg)) {
                out.insert(i, MemoSlot { loaded: Weak::new(), seed: Some(page), bounds: s.bounds });
            }
        }
        PageMemo { pages: Mutex::new(out) }
    }
}

/// The per-view state of a [`Document`]: optional content, what is
/// recorded, how pages are encoded, and the pages loaded.
#[derive(Default)]
pub(crate) struct View {
    oc: Option<Arc<OcView>>,
    pub(crate) record: RecordOptions,
    pub(crate) encode: EncodeOptions,
    pub(crate) memo: PageMemo,
}

impl View {
    /// The view of a freshly opened document (screen).
    pub(crate) fn open(pdf: &Pdf, settings: &mut InterpreterSettings) -> Self {
        let props = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| OcProps::read(pdf))).ok().flatten();
        let view = Self { oc: props.map(|p| Arc::new(OcView::new(Arc::new(p), Event::View, Vec::new()))), ..Self::default() };
        view.install(settings);
        view
    }

    /// The same view of an edited version of the document (`pdf`): the
    /// optional content is read again, the user's changes are kept.
    pub(crate) fn overlay(&self, pdf: &Pdf, settings: &mut InterpreterSettings) -> Self {
        let props = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| OcProps::read(pdf))).ok().flatten();
        let oc = props.map(|p| {
            let (event, changes) = self.oc.as_ref().map_or((Event::View, Vec::new()), |o| (o.event, o.changes.clone()));
            Arc::new(OcView::new(Arc::new(p), event, changes))
        });
        let view = Self { oc, record: self.record, encode: self.encode, memo: PageMemo::default() };
        view.install(settings);
        view
    }

    /// This view as printed: the automatic print states apply, pages are
    /// recorded with `record` and encoded with `encode`.
    pub(crate) fn printed(&self, record: RecordOptions, encode: EncodeOptions, settings: &mut InterpreterSettings) -> Self {
        let oc = self.oc.as_ref().map(|o| Arc::new(OcView::new(o.props.clone(), Event::Print, o.changes.clone())));
        let view = Self { oc, record, encode, memo: PageMemo::default() };
        view.install(settings);
        view
    }

    fn install(&self, settings: &mut InterpreterSettings) {
        settings.optional_content = self.oc.as_ref().map(|o| o.hook());
    }

    fn layers(&self) -> Arc<Layers> {
        self.oc.as_ref().map(|o| o.props.info.clone()).unwrap_or_default()
    }
}

impl Document {
    /// The document's layers (optional content groups of its default
    /// configuration); empty without optional content. Cheap (read when
    /// the document is opened).
    pub fn layers(&self) -> Arc<Layers> {
        self.view.layers()
    }

    /// Whether layer `id` is visible in this view (`None` for an unknown
    /// id). For a print view ([`Document::for_print`]): visible on paper.
    pub fn layer_visible(&self, id: LayerId) -> Option<bool> {
        let oc = self.view.oc.as_ref()?;
        let id = ObjectIdentifier::from(id);
        oc.props.index.contains_key(&id).then(|| oc.state.is_on(id))
    }

    /// This document with layers switched on or off: a new view (its own
    /// id) over the same file, sharing this one's caches. Locked layers and
    /// unknown ids are left as they are; switching a layer of a radio group
    /// on switches the others of the group off.
    ///
    /// The pages this view has loaded that asked about none of the layers
    /// whose visibility changes are handed to the new view as they are
    /// (and given again by its `load_page`); the others are recorded again
    /// when they are loaded.
    pub fn with_layers(&self, changes: &[(LayerId, bool)]) -> Result<Arc<Self>, SourceError> {
        let Some(oc) = self.view.oc.as_ref() else {
            return self.with_view(|v| v.oc.clone(), |_| true);
        };
        let info = &oc.props.info;
        let mut all = oc.changes.clone();
        for &(id, on) in changes {
            let oid = ObjectIdentifier::from(id);
            let Some(&i) = oc.props.index.get(&oid) else { continue };
            let layer = &info.layers[i];
            if layer.locked {
                continue;
            }
            if on {
                for &g in &layer.radio_groups {
                    for &other in &info.radio_groups[g] {
                        if other != id && !info.get(other).is_some_and(|l| l.locked) {
                            all.push((other.into(), false));
                        }
                    }
                }
            }
            all.push((oid, on));
        }
        // Keep the last change of each group.
        let mut seen = FxHashSet::default();
        let mut compact: Vec<(ObjectIdentifier, bool)> =
            all.into_iter().rev().filter(|(id, _)| seen.insert(*id)).collect();
        compact.reverse();
        let next = Arc::new(OcView::new(oc.props.clone(), oc.event, compact));
        let changed: FxHashSet<ObjectIdentifier> =
            oc.props.index.keys().copied().filter(|&id| oc.state.is_on(id) != next.state.is_on(id)).collect();
        self.with_view(
            move |_| Some(next.clone()),
            move |page| page.oc_deps().iter().all(|id| !changed.contains(id)),
        )
    }

    /// This document with pages encoded with `options` (for instance a
    /// night or sepia [`crate::Recolor`]): a new view (its own id) that is
    /// handed every page this one has loaded, so switching costs no page
    /// interpretation, only encoding.
    pub fn with_encode_options(&self, options: EncodeOptions) -> Result<Arc<Self>, SourceError> {
        let (record, oc) = (self.view.record, self.view.oc.clone());
        let memo = self.view.memo.handed_down(|_| true);
        let mut settings = self.settings.clone();
        let view = View { oc, record, encode: options, memo };
        view.install(&mut settings);
        self.derived(settings, view)
    }

    /// How the pages of this view are encoded.
    pub fn encode_options(&self) -> EncodeOptions {
        self.view.encode
    }

    /// The layers page `index` asked about when it was recorded in this
    /// view (`None` if it is not loaded): only these can change it.
    pub fn page_layers(&self, index: usize) -> Option<Vec<LayerId>> {
        let page = self.view.memo.page(index)?;
        Some(page.oc_deps().iter().map(|&id| id.into()).collect())
    }

    /// The bounding box of the visible content of page `index` in page
    /// space (see [`PageList::visible_bounds`]), for "fit visible" zoom
    /// and automatic cropping; `None` for a blank page. Cached per page and
    /// view (and handed to views that reuse the page); the first call loads
    /// the page (a draft: large images are not decoded), so it belongs on a
    /// background thread.
    pub fn page_visible_bounds(&self, index: usize) -> Result<Option<Rect>, SourceError> {
        if let Some(b) = self.view.memo.bounds(index) {
            return Ok(b);
        }
        let page = match self.view.memo.page(index) {
            Some(p) => p,
            None => self.load_page_draft(index)?,
        };
        let b = page.visible_bounds();
        self.view.memo.set_bounds(index, b);
        Ok(b)
    }

    fn with_view(
        &self,
        oc: impl FnOnce(&View) -> Option<Arc<OcView>>,
        keep: impl Fn(&PageList) -> bool,
    ) -> Result<Arc<Self>, SourceError> {
        let view = View {
            oc: oc(&self.view),
            record: self.view.record,
            encode: self.view.encode,
            memo: self.view.memo.handed_down(keep),
        };
        let mut settings = self.settings.clone();
        view.install(&mut settings);
        self.derived(settings, view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::{PageContent, PageSource};

    /// A PDF of `pages` pages (contents given, objects 3.. are the pages,
    /// then their contents), with `catalog` added to the catalog and the
    /// `extra` objects numbered from 100.
    pub(crate) fn doc(catalog: &str, pages: &[(&str, &str)], extra: &[(u32, String)]) -> Vec<u8> {
        let n = pages.len() as u32;
        let mut objs: Vec<(u32, String)> = vec![
            (1, format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>")),
            (
                2,
                format!(
                    "<< /Type /Pages /Kids [{}] /Count {n} >>",
                    (0..n).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ")
                ),
            ),
        ];
        for (i, (content, page)) in pages.iter().enumerate() {
            let i = i as u32;
            objs.push((
                3 + i,
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] {page} /Contents {} 0 R >>", 3 + n + i),
            ));
            objs.push((3 + n + i, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())));
        }
        objs.extend(extra.iter().cloned());
        objs.sort_by_key(|o| o.0);
        let size = objs.last().map_or(1, |o| o.0 + 1);
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = vec![None; size as usize];
        for (id, o) in &objs {
            offs[*id as usize] = Some(out.len());
            out.extend_from_slice(format!("{id} 0 obj\n{o}\nendobj\n").as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
        for (i, o) in offs.iter().enumerate() {
            match o {
                Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
                None if i == 0 => out.extend_from_slice(b"0000000000 65535 f \n"),
                None => out.extend_from_slice(b"0000000000 00000 f \n"),
            }
        }
        out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        out
    }

    fn fills(d: &Document, page: usize) -> usize {
        let p = d.load_page_list(page).unwrap();
        p.display_list().entries.iter().filter(|e| matches!(e.item, crate::list::Item::Fill { .. })).count()
    }

    fn ocg(name: &str, extra: &str) -> String {
        format!("<< /Type /OCG /Name ({name}) {extra} >>")
    }

    const PROPS: &str = "/Resources << /Properties << /A 100 0 R /B 101 0 R /C 102 0 R /M 103 0 R >> >>";

    fn layered(d: &str) -> Vec<u8> {
        doc(
            &format!("/OCProperties << /OCGs [100 0 R 101 0 R 102 0 R] /D << {d} >> >>"),
            &[
                ("/OC /A BDC 0 0 10 10 re f EMC /OC /B BDC 20 0 10 10 re f EMC", PROPS),
                ("0 0 10 10 re f", ""),
                ("/OC /M BDC 0 0 10 10 re f EMC", PROPS),
            ],
            &[
                (100, ocg("Alpha", "")),
                (101, ocg("Beta", "/Usage << /Print << /PrintState /OFF >> /View << /ViewState /ON >> >>")),
                (102, ocg("Gamma", "/Intent /Design")),
                (103, "<< /Type /OCMD /VE [/And 100 0 R [/Not 101 0 R]] >>".to_string()),
            ],
        )
    }

    fn id(n: u32) -> LayerId {
        LayerId { object: n, generation: 0 }
    }

    #[test]
    fn the_layer_tree_is_read() {
        let bytes = layered(
            "/Name (Default) /OFF [101 0 R] /Locked [102 0 R] /RBGroups [[100 0 R 101 0 R]] \
             /Order [100 0 R [101 0 R] (Loose) [(Label) 102 0 R]] \
             /AS [<< /Event /Print /Category [/Print] /OCGs [101 0 R] >>]",
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let l = d.layers();
        assert_eq!(l.layers.len(), 3);
        assert_eq!(l.name.as_deref(), Some("Default"));
        let names: Vec<&str> = l.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "Beta", "Gamma"]);
        assert!(l.layers[0].visible && !l.layers[1].visible);
        assert!(l.layers[2].locked && l.layers[2].ignored);
        assert_eq!(l.radio_groups, vec![vec![id(100), id(101)]]);
        assert_eq!(l.layers[0].radio_groups, vec![0]);
        assert_eq!(l.layers[1].usage.print, Some(false));
        assert!(!l.layers[1].print_visible);
        assert_eq!(
            l.order,
            vec![
                LayerNode::Layer { id: id(100), children: vec![LayerNode::Layer { id: id(101), children: vec![] }] },
                LayerNode::Label { label: "Label".into(), children: vec![LayerNode::Layer { id: id(102), children: vec![] }] },
            ]
        );
        assert!(l.layers.iter().all(|l| l.in_order));
        // Without optional content: nothing.
        let plain = Document::from_bytes(Arc::new(doc("", &[("", "")], &[]))).unwrap();
        assert!(plain.layers().is_empty());
        assert_eq!(plain.layer_visible(id(100)), None);
    }

    #[test]
    fn visibility_follows_the_configuration_and_changes() {
        let d = Document::from_bytes(Arc::new(layered("/OFF [101 0 R]"))).unwrap();
        // Beta is off.
        assert_eq!(fills(&d, 0), 1);
        // The OCMD: Alpha and not Beta.
        assert_eq!(fills(&d, 2), 1);
        let on = d.with_layers(&[(id(101), true)]).unwrap();
        assert_ne!(on.id(), d.id());
        assert_eq!(on.layer_visible(id(101)), Some(true));
        assert_eq!(fills(&on, 0), 2);
        assert_eq!(fills(&on, 2), 0);
        let off = on.with_layers(&[(id(100), false), (id(101), false)]).unwrap();
        assert_eq!(fills(&off, 0), 0);
        assert_eq!(fills(&off, 2), 0);
        // BaseState OFF with an ON list.
        let d = Document::from_bytes(Arc::new(layered("/BaseState /OFF /ON [100 0 R]"))).unwrap();
        assert_eq!(fills(&d, 0), 1);
        assert_eq!(fills(&d, 2), 1);
    }

    #[test]
    fn radio_groups_and_locks_are_respected() {
        let d = Document::from_bytes(Arc::new(layered("/RBGroups [[100 0 R 101 0 R]] /OFF [101 0 R] /Locked [102 0 R]")))
            .unwrap();
        let v = d.with_layers(&[(id(101), true), (id(102), false)]).unwrap();
        assert_eq!(v.layer_visible(id(101)), Some(true));
        assert_eq!(v.layer_visible(id(100)), Some(false));
        assert_eq!(v.layer_visible(id(102)), Some(true));
        assert_eq!(v.layer_visible(id(999)), None);
    }

    #[test]
    fn print_follows_the_automatic_states() {
        let d = Document::from_bytes(Arc::new(layered("/AS [<< /Event /Print /Category [/Print] /OCGs [101 0 R] >> << /Event /View /Category [/View] /OCGs [101 0 R] >>] /OFF [101 0 R]"))).unwrap();
        // View: the ViewState ON wins over /OFF.
        assert_eq!(d.layer_visible(id(101)), Some(true));
        assert_eq!(fills(&d, 0), 2);
        let p = d.for_print().unwrap();
        assert_eq!(p.layer_visible(id(101)), Some(false));
        assert_eq!(fills(&p, 0), 1);
        // A user's change in view does not beat the print state.
        let v = d.with_layers(&[(id(101), true)]).unwrap().for_print().unwrap();
        assert_eq!(v.layer_visible(id(101)), Some(false));
    }

    #[test]
    fn intents_that_do_not_match_are_ignored() {
        let bytes = doc(
            "/OCProperties << /OCGs [100 0 R] /D << /OFF [100 0 R] >> >>",
            &[("/OC /A BDC 0 0 10 10 re f EMC", "/Resources << /Properties << /A 100 0 R >> >>")],
            &[(100, ocg("Design", "/Intent [/Design]"))],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        assert_eq!(fills(&d, 0), 1);
        // `/Intent /All` in the configuration: the group counts.
        let bytes = doc(
            "/OCProperties << /OCGs [100 0 R] /D << /OFF [100 0 R] /Intent /All >> >>",
            &[("/OC /A BDC 0 0 10 10 re f EMC", "/Resources << /Properties << /A 100 0 R >> >>")],
            &[(100, ocg("Design", "/Intent [/Design]"))],
        );
        assert_eq!(fills(&Document::from_bytes(Arc::new(bytes)).unwrap(), 0), 0);
    }

    #[test]
    fn visibility_expressions_and_policies() {
        let page = "/Resources << /Properties << /M 110 0 R >> >>";
        let ocmd = |m: &str| {
            doc(
                "/OCProperties << /OCGs [100 0 R 101 0 R 102 0 R] /D << /OFF [101 0 R] >> >>",
                &[("/OC /M BDC 0 0 10 10 re f EMC", page)],
                &[
                    (100, ocg("A", "")),
                    (101, ocg("B", "")),
                    (102, ocg("C", "")),
                    (110, format!("<< /Type /OCMD {m} >>")),
                ],
            )
        };
        let shown = |m: &str| fills(&Document::from_bytes(Arc::new(ocmd(m))).unwrap(), 0) == 1;
        assert!(shown("/OCGs [100 0 R 101 0 R]"));
        assert!(!shown("/OCGs [100 0 R 101 0 R] /P /AllOn"));
        assert!(shown("/OCGs [100 0 R 101 0 R] /P /AnyOff"));
        assert!(!shown("/OCGs [100 0 R 101 0 R] /P /AllOff"));
        assert!(!shown("/OCGs 101 0 R"));
        assert!(shown("/OCGs []"));
        assert!(shown("/VE [/Or 101 0 R [/And 100 0 R 102 0 R]]"));
        assert!(!shown("/VE [/And 100 0 R [/Not [/Or 102 0 R 101 0 R]]]"));
        assert!(shown("/VE [/Not 101 0 R]"));
        // A malformed expression: /OCGs and /P decide.
        assert!(!shown("/VE [/Xor 100 0 R] /OCGs [101 0 R]"));
    }

    #[test]
    fn xobjects_images_and_annotations_with_oc() {
        let form = "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /OC 100 0 R /Length 15 >>\nstream\n0 0 10 10 re f\nendstream";
        let image = "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /OC 100 0 R /Length 1 >>\nstream\n\x00\nendstream";
        let ap = "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 15 >>\nstream\n0 0 10 10 re f\nendstream";
        let bytes = doc(
            "/OCProperties << /OCGs [100 0 R] /D << >> >>",
            &[(
                "/F0 Do q 10 0 0 10 20 20 cm /Im0 Do Q",
                "/Resources << /XObject << /F0 101 0 R /Im0 102 0 R >> >> /Annots [104 0 R]",
            )],
            &[
                (100, ocg("A", "")),
                (101, form.to_string()),
                (102, image.to_string()),
                (103, ap.to_string()),
                (104, "<< /Type /Annot /Subtype /Square /Rect [50 50 60 60] /F 4 /OC 100 0 R /AP << /N 103 0 R >> >>".to_string()),
            ],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let count = |d: &Document| {
            let p = d.load_page_list(0).unwrap();
            let e = &p.display_list().entries;
            (
                e.iter().filter(|e| matches!(e.item, crate::list::Item::Fill { .. })).count(),
                e.iter().filter(|e| matches!(e.item, crate::list::Item::Image { .. })).count(),
            )
        };
        assert_eq!(count(&d), (2, 1));
        let _held = d.load_page_list(0).unwrap();
        assert_eq!(d.page_layers(0), Some(vec![id(100)]));
        let off = d.with_layers(&[(id(100), false)]).unwrap();
        assert_eq!(count(&off), (0, 0));
    }

    #[test]
    fn unaffected_pages_are_reused() {
        let d = Document::from_bytes(Arc::new(layered("/OFF [101 0 R]"))).unwrap();
        let pages: Vec<_> = (0..3).map(|i| d.load_page_list(i).unwrap()).collect();
        assert_eq!(d.page_layers(0), Some(vec![ObjectIdentifier::new(100, 0).into(), id(101)]));
        assert_eq!(d.page_layers(1), Some(vec![]));
        // Gamma (no page asks about it): every page is reused.
        let g = d.with_layers(&[(id(102), false)]).unwrap();
        let before = g.interpretations();
        for (i, p) in pages.iter().enumerate() {
            let again = g.load_page(i).unwrap();
            assert_eq!(again.item_count(), p.item_count());
        }
        assert_eq!(g.interpretations(), before);
        // Beta: pages 0 and 2 ask about it, page 1 does not.
        let b = d.with_layers(&[(id(101), true)]).unwrap();
        for i in 0..3 {
            b.load_page(i).unwrap();
        }
        assert_eq!(b.interpretations(), 2);
        drop(pages);
    }

    use crate::{AnnotationFilter, EncodeOptions, PrintOptions, Recolor};
    use pdfrust_core::kurbo::{Affine, Point};
    use pdfrust_core::vello::Scene;

    fn annotated() -> Vec<u8> {
        let ap = "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 15 >>\nstream\n0 0 10 10 re f\nendstream";
        doc(
            "",
            &[("0 0 5 5 re f", "/Annots [101 0 R 102 0 R]")],
            &[
                (100, ap.to_string()),
                (101, "<< /Type /Annot /Subtype /Square /Rect [50 50 60 60] /F 4 /AP << /N 100 0 R >> >>".into()),
                (102, "<< /Type /Annot /Subtype /Widget /Rect [70 70 80 80] /F 4 /AP << /N 100 0 R >> >>".into()),
            ],
        )
    }

    #[test]
    fn print_filters_annotations() {
        let d = Document::from_bytes(Arc::new(annotated())).unwrap();
        let with = |a: AnnotationFilter| d.for_print_with(&PrintOptions { annotations: a, simplify: false }).unwrap();
        assert_eq!(fills(&with(AnnotationFilter::All), 0), 3);
        assert_eq!(fills(&with(AnnotationFilter::DocumentAndForms), 0), 2);
        assert_eq!(fills(&with(AnnotationFilter::NoAnnotations), 0), 1);
        // The widget alone, at its place.
        let forms = with(AnnotationFilter::FormFieldsOnly);
        assert_eq!(fills(&forms, 0), 1);
        let b = forms.load_page_list(0).unwrap().visible_bounds().unwrap();
        assert!((b.x0 - 70.0).abs() < 1e-6 && (b.y0 - 20.0).abs() < 1e-6, "{b:?}");
        // Print pages: exact (no level of detail), NoZoom at nominal size.
        let p = with(AnnotationFilter::All);
        assert!(!p.encode_options().lod && p.encode_options().nozoom_scale.is_none());
        assert!(!p.load_page_list(0).unwrap().encode_options().lod);
        assert!(d.for_print().unwrap().encode_options().lod);
    }

    #[test]
    fn nozoom_annotations_keep_their_size() {
        let ap = "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 15 >>\nstream\n0 0 10 10 re f\nendstream";
        let bytes = doc(
            "",
            &[("", "/Annots [101 0 R]")],
            &[
                (100, ap.to_string()),
                (101, "<< /Type /Annot /Subtype /Text /Rect [10 80 20 90] /F 12 /AP << /N 100 0 R >> >>".into()),
            ],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = d.load_page_list(0).unwrap();
        let anchor = Point::new(10.0, 10.0);
        assert_eq!(page.display_list().nozoom, vec![(0, anchor)]);
        let region = Rect::new(0.0, 0.0, 100.0, 100.0);
        let fp = |t: Affine, nozoom: Option<f64>| {
            let mut s = Scene::new();
            let o = EncodeOptions { nozoom_scale: nozoom, ..EncodeOptions::default() };
            page.encode_region_with(&mut s, region, t, &o);
            (crate::tests::fingerprint(&s), format!("{:?}", s.encoding().transforms))
        };
        let at100 = Affine::scale(96.0 / 72.0);
        let at200 = Affine::scale(2.0 * 96.0 / 72.0);
        // At 100 % as without NoZoom; at 200 % half the size about the anchor.
        assert_eq!(fp(at100, Some(96.0 / 72.0)), fp(at100, None));
        assert_eq!(fp(at200, Some(96.0 / 72.0)), fp(at200 * Affine::scale_about(0.5, anchor), None));
        assert_ne!(fp(at200, Some(96.0 / 72.0)), fp(at200, None));
        // Zoomed out the annotation grows and is not culled away.
        let small = Affine::scale(0.25 * 96.0 / 72.0);
        let mut s = Scene::new();
        let st = page.encode_region_with(&mut s, Rect::new(30.0, 30.0, 50.0, 50.0), small, &EncodeOptions::default());
        assert_eq!(st.items, 1);
    }

    #[test]
    fn visible_bounds_skip_backgrounds_and_follow_clips() {
        let bytes = doc(
            "",
            &[
                ("1 1 1 rg 0 0 100 100 re f 0 0 0 rg 10 20 30 40 re f q 0 0 50 50 re W n 40 0 30 30 re f Q", ""),
                ("1 1 1 rg 0 0 100 100 re f", ""),
            ],
            &[],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let b = d.page_visible_bounds(0).unwrap().unwrap();
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(close(b.x0, 10.0) && close(b.x1, 50.0) && close(b.y0, 40.0) && close(b.y1, 100.0), "{b:?}");
        assert_eq!(d.page_visible_bounds(1).unwrap(), None);
        // Cached, and handed to views that reuse the page.
        let n = d.interpretations();
        assert_eq!(d.page_visible_bounds(0).unwrap(), Some(b));
        assert_eq!(d.interpretations(), n);
    }

    #[test]
    fn recolouring_maps_colours() {
        use pdfrust_core::peniko::Color;
        let night = Recolor::night();
        let close = |c: Color, v: [f32; 3]| (0..3).all(|i| (c.components[i] - v[i]).abs() < 0.01);
        assert!(close(night.map(Color::WHITE), [0.0, 0.0, 0.0]));
        assert!(close(night.map(Color::BLACK), [1.0, 1.0, 1.0]));
        // Dark red becomes light red (hue kept).
        assert!(close(night.map(Color::new([0.5, 0.0, 0.0, 1.0])), [1.0, 0.5, 0.5]));
        let sepia = Recolor::sepia();
        let p = Recolor::SEPIA_PAPER.map(|v| v as f32 / 255.0);
        let i = Recolor::SEPIA_INK.map(|v| v as f32 / 255.0);
        assert!(close(sepia.paper(), p));
        assert!(close(sepia.map(Color::BLACK), i));
        assert_eq!(EncodeOptions::default().paper(), Color::WHITE);
    }

    #[test]
    fn recolouring_is_an_encode_option() {
        let black = Document::from_bytes(Arc::new(doc("", &[("0 0 0 rg 10 10 10 10 re f", "")], &[]))).unwrap();
        let white = Document::from_bytes(Arc::new(doc("", &[("1 1 1 rg 10 10 10 10 re f", "")], &[]))).unwrap();
        let region = Rect::new(0.0, 0.0, 100.0, 100.0);
        let encode = |d: &Document| {
            let mut s = Scene::new();
            d.load_page_list(0).unwrap().encode_region_stats(&mut s, region, Affine::IDENTITY);
            s
        };
        let plain = encode(&black);
        let page = black.load_page_list(0).unwrap();
        let night = black.with_encode_options(EncodeOptions { recolor: Some(Recolor::night()), ..EncodeOptions::default() }).unwrap();
        // No interpretation: the page is handed over.
        let dark = encode(&night);
        assert_eq!(night.interpretations(), 0);
        drop(page);
        // The paper first, then the rectangle in white.
        let (dark, light) = (dark.encoding(), encode(&white));
        let light = light.encoding();
        assert_eq!(dark.draw_tags.len(), plain.encoding().draw_tags.len() + 1);
        assert_eq!(dark.draw_data.last(), light.draw_data.last());
    }

    #[test]
    fn transfer_curves_of_soft_masks_are_applied() {
        let form = "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceGray >> /Length 32 >>\nstream\n0.5 g 0 0 100 100 re f\nendstream";
        let bytes = doc(
            "",
            &[("/GS0 gs 0 0 1 rg 0 0 50 50 re f", "/Resources << /ExtGState << /GS0 101 0 R >> >>")],
            &[
                (100, form.to_string()),
                (
                    101,
                    "<< /Type /ExtGState /SMask << /S /Luminosity /G 100 0 R /TR << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 2 >> >> >>"
                        .into(),
                ),
            ],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = d.load_page_list(0).unwrap();
        let mask = page
            .display_list()
            .entries
            .iter()
            .find_map(|e| match &e.item {
                crate::list::Item::PushGroup { mask: Some(m), .. } => Some(m.clone()),
                _ => None,
            })
            .expect("a masked group");
        assert!(mask.kind == crate::list::MaskKind::Luminosity);
        let image = mask.list.entries.iter().find_map(|e| match &e.item {
            crate::list::Item::Image { image, .. } => Some(image.clone()),
            _ => None,
        });
        // 0.5 squared: a quarter (64 of 255, within rounding).
        let px = image.expect("the mapped mask").base_pixels()[0];
        assert!((60..=68).contains(&px), "{px}");
    }

    #[test]
    fn overlapping_tiling_cells_are_folded() {
        // A cell 100 x 100 with steps of 1: 10 000 copies overlap a period.
        let pattern = "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 100 100] /XStep 1 /YStep 1 /Resources << >> /Length 25 >>\nstream\n0 0 1 rg 0 0 100 100 re f\nendstream";
        let bytes = doc(
            "",
            &[("/Pattern cs /P0 scn 0 0 100 100 re f", "/Resources << /Pattern << /P0 100 0 R >> >>")],
            &[(100, pattern.to_string())],
        );
        let d = Document::from_bytes(Arc::new(bytes)).unwrap();
        let page = d.load_page_list(0).unwrap();
        let t = std::time::Instant::now();
        let mut s = Scene::new();
        let st = page.encode_region_stats(&mut s, Rect::new(0.0, 0.0, 100.0, 100.0), Affine::scale(2.0));
        assert!(st.cpu_shading_pixels > 0, "rasterized, not truncated");
        assert!(t.elapsed().as_secs() < 20);
    }
}
