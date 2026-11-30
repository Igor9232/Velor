//! Sanitizing: remove what a document carries besides what its pages show
//! (metadata, attachments, scripts, hidden layers and text, comments, form
//! fields, private application data, ...), each item on its own, and
//! [`scan`]: the same findings without changing anything, for a checklist.
//!
//! The output is a complete rewrite (`redact/model.rs`), so earlier
//! revisions, unreferenced objects and the input's object streams never
//! reach it, and it gets a new document ID. [`SanitizeReport`] lists what
//! was found (and removed) per [`Category`], and warns about opaque
//! rectangles drawn over text or images (pseudo-redactions that hide
//! nothing: the content under them is still in the file).

use std::path::Path;

use rustc_hash::FxHashSet;

use crate::content;
use crate::redact::model::{Dict, Item, Model, Obj};
use crate::redact::{self, Cfg, Engine, ProbeKind, R};
use crate::source::Doc;
use crate::{EditError, Options, Outcome, Progress};

/// Which annotations go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AnnotationFilter {
    #[default]
    Keep,
    /// Comments: markup annotations (notes, highlights, drawings, stamps,
    /// file attachments, ...) and their pop-ups.
    Comments,
    /// Every annotation except form widgets (see [`FieldAction`]).
    All,
    /// These /Subtype values ("Text", "Highlight", ...).
    Types(Vec<String>),
}

/// What becomes of form fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldAction {
    #[default]
    Keep,
    /// Their appearance becomes page content; the fields go.
    Flatten,
    /// The fields and their widgets go.
    Remove,
}

/// What to remove. Every item on its own; [`SanitizeOptions::all`] selects
/// everything (fields flattened, comments removed).
#[derive(Debug, Clone, Default)]
pub struct SanitizeOptions {
    /// The document information dictionary and every XMP /Metadata stream.
    pub metadata: bool,
    /// Embedded files, file-attachment annotations, /AF, portfolios.
    pub attachments: bool,
    /// Document JavaScript, JavaScript actions, every /AA trigger, XFA.
    pub javascript: bool,
    /// Actions that do more than navigate: Launch, SubmitForm, ImportData,
    /// ResetForm, Sound, Movie, Rendition, Hide, RichMediaExecute.
    pub actions: bool,
    /// Also GoToR, GoToE and URI actions.
    pub remote_actions: bool,
    /// Content of layers that are off by default, and those layers.
    pub hidden_layers: bool,
    /// All layer structure: hidden content goes, visible content stays as
    /// ordinary content.
    pub flatten_layers: bool,
    pub annotations: AnnotationFilter,
    pub form_fields: FieldAction,
    /// Text drawn invisibly (render mode 3, OCR layers included).
    pub hidden_text: bool,
    /// Content entirely outside the crop box; image samples outside it.
    pub outside_crop: bool,
    /// Embedded page thumbnails.
    pub thumbnails: bool,
    /// /PieceInfo and keys of the catalog and the pages that the PDF
    /// standard does not define (private application data).
    pub private_data: bool,
    /// Embedded search indexes (catalog entries naming a search index).
    pub search_index: bool,
    /// Link annotations to targets outside the document.
    pub external_links: bool,
    /// The logical structure tree (tags).
    pub structure: bool,
}

impl SanitizeOptions {
    pub fn all() -> Self {
        Self {
            metadata: true,
            attachments: true,
            javascript: true,
            actions: true,
            remote_actions: true,
            hidden_layers: true,
            flatten_layers: true,
            annotations: AnnotationFilter::Comments,
            form_fields: FieldAction::Flatten,
            hidden_text: true,
            outside_crop: true,
            thumbnails: true,
            private_data: true,
            search_index: true,
            external_links: true,
            structure: true,
        }
    }
}

/// A kind of hidden information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Metadata,
    Attachments,
    JavaScript,
    Actions,
    RemoteActions,
    HiddenLayers,
    Layers,
    Annotations,
    FormFields,
    HiddenText,
    OutsideCrop,
    Thumbnails,
    PrivateData,
    SearchIndex,
    ExternalLinks,
    Structure,
    /// Earlier revisions (incremental updates) of the file.
    PreviousRevisions,
    /// Objects in the file that nothing references.
    UnreferencedObjects,
    /// /Redact annotations not applied yet.
    PendingRedactions,
    /// The document ID (always regenerated on writing).
    DocumentId,
}

/// What was found of one category.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub category: Category,
    /// How many (objects, annotations, glyphs, ... as the category counts).
    pub count: usize,
    /// Names of what was found (keys, file names, subtypes), at most a few
    /// dozen.
    pub details: Vec<String>,
    /// It was removed (always `false` from [`scan`]).
    pub removed: bool,
}

/// An opaque rectangle drawn over text or images: it hides them on screen,
/// but they are still in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverWarning {
    pub page: usize,
    pub rect: [f64; 4],
    /// Glyphs and images under it.
    pub glyphs: usize,
    pub images: usize,
    /// The cover is an annotation (not page content).
    pub annotation: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SanitizeReport {
    pub findings: Vec<Finding>,
    pub covers: Vec<CoverWarning>,
}

impl SanitizeReport {
    pub fn get(&self, c: Category) -> Option<&Finding> {
        self.findings.iter().find(|f| f.category == c)
    }

    /// How many of category `c` were found (0 when none).
    pub fn count(&self, c: Category) -> usize {
        self.get(c).map_or(0, |f| f.count)
    }

    fn add(&mut self, category: Category, count: usize, details: Vec<String>, removed: bool) {
        if count == 0 {
            return;
        }
        let mut details = details;
        details.sort();
        details.dedup();
        details.truncate(40);
        match self.findings.iter_mut().find(|f| f.category == category) {
            Some(f) => {
                f.count += count;
                f.details.extend(details);
                f.details.sort();
                f.details.dedup();
                f.removed |= removed;
            }
            None => self.findings.push(Finding { category, count, details, removed }),
        }
    }
}

/// The result of [`sanitize`].
#[derive(Debug, Clone)]
pub struct SanitizeOutcome {
    pub outcome: Outcome,
    pub report: SanitizeReport,
}

/// Sanitize `src` into `out`.
pub fn sanitize(src: &Path, out: &Path, opts: &SanitizeOptions, base: &Options, progress: &Progress) -> Result<SanitizeOutcome, EditError> {
    sanitize_doc(Doc::open_with(src, base.password())?, out, opts, base, progress)
}

/// [`sanitize`] of a document opened already (`out` may be the document
/// itself).
pub fn sanitize_doc(doc: Doc, out: &Path, opts: &SanitizeOptions, base: &Options, progress: &Progress) -> Result<SanitizeOutcome, EditError> {
    crate::legacy(sanitize_doc_out(doc, out, opts, base, &crate::Output::default(), progress), out)
}

/// [`sanitize_doc`] writing the file as `output` says
/// ([`crate::OutputSecurity::Keep`]: encrypted again as the input is). The
/// sanitizing is done on the decrypted content and the file written anew
/// from it, then encrypted.
pub fn sanitize_doc_out(
    doc: Doc,
    out: &Path,
    opts: &SanitizeOptions,
    base: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<SanitizeOutcome, crate::ProcessError> {
    if doc.is_restricted() {
        return Err(EditError::Restricted(doc.path().to_path_buf()).into());
    }
    let enc = crate::encrypt::encryptor(&output.security, &[&doc], base).map_err(crate::ProcessError::Encryption)?;
    let encrypt_again = enc.is_some();
    progress.set_total(doc.page_count());
    let in_place = crate::same_file(doc.path(), out);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut m = Model::load(&doc);
        let mut report = input_facts(&doc, &m, true);
        let r = apply_model(&mut m, opts);
        report.findings.extend(r.findings);
        report.covers = r.covers;
        redact::drop_signatures(&mut m);
        (m.to_bytes(base.classic), report)
    }));
    let (bytes, report) = r.map_err(|_| EditError::Unreadable(doc.path().to_path_buf()))?;
    let bytes = redact::finish_out(bytes, output, enc, base.classic, out)?;
    let outcome = Outcome {
        files: vec![out.to_path_buf()],
        pages: doc.page_count(),
        bytes: bytes.len() as u64,
        decrypted: doc.is_encrypted() && !encrypt_again,
        signatures_removed: doc.is_signed(),
    };
    let tmp = redact::write_file(&bytes, out)?;
    drop(doc);
    crate::commit(&tmp, out, in_place)?;
    for _ in 0..outcome.pages {
        progress.step();
    }
    Ok(SanitizeOutcome { outcome, report })
}

/// What [`sanitize`] with [`SanitizeOptions::all`] would find in `src`,
/// without writing anything.
pub fn scan(src: &Path, base: &Options) -> Result<SanitizeReport, EditError> {
    let doc = Doc::open_with(src, base.password())?;
    Ok(scan_doc(&doc))
}

/// [`scan`] of a document opened already.
pub fn scan_doc(doc: &Doc) -> SanitizeReport {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut m = Model::load(doc);
        let mut report = input_facts(doc, &m, false);
        let pending = redact::pending(doc).len();
        report.add(Category::PendingRedactions, pending, Vec::new(), false);
        let r = apply_model(&mut m, &SanitizeOptions::all());
        for mut f in r.findings {
            if f.category == Category::DocumentId {
                continue;
            }
            f.removed = false;
            report.findings.push(f);
        }
        report.covers = r.covers;
        report
    }))
    .unwrap_or_default()
}

/// Facts about the input file itself: earlier revisions, unreferenced
/// objects (both never reach a rewrite).
fn input_facts(doc: &Doc, m: &Model<'_>, removed: bool) -> SanitizeReport {
    let mut r = SanitizeReport::default();
    let data: &[u8] = doc.pdf().data().as_ref();
    let revisions = count(data, b"startxref").saturating_sub(1);
    r.add(Category::PreviousRevisions, revisions, Vec::new(), removed);
    // Objects of the file that are not cross-reference or object streams,
    // the encryption dictionary or page tree nodes, against those the
    // model read from the catalog and the info dictionary.
    let mut total = 0usize;
    for o in doc.pdf().objects() {
        let t = match &o {
            hayro_syntax::object::Object::Stream(s) => s.dict().get::<hayro_syntax::object::Name<'_>>(b"Type").map(|n| n.to_vec()),
            hayro_syntax::object::Object::Dict(d) => {
                if d.get::<hayro_syntax::object::Name<'_>>(b"Filter").is_some_and(|f| &*f == b"Standard") {
                    continue;
                }
                d.get::<hayro_syntax::object::Name<'_>>(b"Type").map(|n| n.to_vec())
            }
            _ => None,
        };
        if !matches!(t.as_deref(), Some(b"ObjStm" | b"XRef" | b"Pages")) {
            total += 1;
        }
    }
    let read = m.src.len() + 1;
    let unreferenced = total.saturating_sub(read);
    r.add(Category::UnreferencedObjects, unreferenced, Vec::new(), removed);
    r
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// Every live object id.
fn ids(m: &Model<'_>) -> Vec<u32> {
    (1..m.items.len() as u32).filter(|&i| m.is_live(i)).collect()
}

/// Apply `opts` to a model.
pub(crate) fn apply_model(m: &mut Model<'_>, opts: &SanitizeOptions) -> SanitizeReport {
    let mut rep = SanitizeReport::default();
    // Pseudo-redactions, before anything changes.
    rep.covers = covers(m);

    // What the content passes would remove with the pages they rewrite
    // (thumbnails, page-piece data, metadata) is counted first; actions
    // and links before the annotations holding them go.
    let links = external_links(m, opts.external_links, &mut rep);
    actions(m, opts, &mut rep);
    if opts.external_links {
        let mut c = 0;
        for id in links {
            redact::remove_annotation(m, id, &mut c);
        }
    }
    attachments(m, opts.attachments, &mut rep);
    metadata(m, opts.metadata, &mut rep);
    let mut thumbs = 0;
    for p in m.pages.clone() {
        if m.dict(p).is_some_and(|d| d.contains(b"Thumb")) {
            thumbs += 1;
            if opts.thumbnails {
                m.dict_mut(p).unwrap().remove(b"Thumb");
            }
        }
    }
    rep.add(Category::Thumbnails, thumbs, Vec::new(), opts.thumbnails);
    private_data(m, opts, &mut rep);

    // Content passes.
    let (hidden, ocg_count) = hidden_oc(m);
    let layers = opts.hidden_layers || opts.flatten_layers;
    if !hidden.is_empty() {
        let names: Vec<String> = hidden.iter().filter_map(|&id| m.dict(id).and_then(|d| d.get(b"Name")).and_then(|o| str_of(m, o))).collect();
        let cfg = Cfg { hidden_oc: hidden.clone(), strip_oc: opts.flatten_layers, ..Cfg::default() };
        let s = content_pass(m, |_, _| Some(cfg.clone()), layers);
        let mut n = 0;
        if layers {
            // Annotations in hidden layers.
            for page in 0..m.pages.len() {
                for (id, d) in redact::page_annots(m, page) {
                    if let (Some(id), Some(oc)) = (id, d.get(b"OC").and_then(Obj::as_ref_id)) {
                        if hidden.contains(&oc) {
                            redact::remove_annotation(m, id, &mut n);
                        }
                    }
                }
            }
            for &id in &hidden {
                m.delete(id);
            }
        }
        let _ = s;
        rep.add(Category::HiddenLayers, hidden.len(), names, layers);
    }
    if ocg_count > 0 {
        if opts.flatten_layers {
            if hidden.is_empty() {
                content_pass(m, |_, _| Some(Cfg { strip_oc: true, ..Cfg::default() }), true);
            }
            m.catalog_mut().remove(b"OCProperties");
            for id in ids(m) {
                if let Some(d) = m.dict_mut(id) {
                    d.remove(b"OC");
                }
            }
        }
        rep.add(Category::Layers, ocg_count, Vec::new(), opts.flatten_layers);
    }
    let s = content_pass(m, |_, _| Some(Cfg { invisible_text: true, ..Cfg::default() }), opts.hidden_text);
    rep.add(Category::HiddenText, s.invisible_glyphs, Vec::new(), opts.hidden_text);
    let s = content_pass(
        m,
        |m, page| {
            let cb = crop_box(m, page)?;
            let far = 1.0e5;
            Some(Cfg {
                crop: Some(cb),
                regions: vec![
                    R { x0: -far, y0: -far, x1: far, y1: cb.y0 },
                    R { x0: -far, y0: cb.y1, x1: far, y1: far },
                    R { x0: -far, y0: cb.y0, x1: cb.x0, y1: cb.y1 },
                    R { x0: cb.x1, y0: cb.y0, x1: far, y1: cb.y1 },
                ],
                ..Cfg::default()
            })
        },
        opts.outside_crop,
    );
    rep.add(Category::OutsideCrop, s.paths_removed + s.glyphs + s.images_removed + s.images, Vec::new(), opts.outside_crop);

    // Form fields.
    fields(m, opts.form_fields, &mut rep);
    // Annotations.
    annotations(m, opts, &mut rep);
    // Structure.
    if m.catalog().contains(b"StructTreeRoot") {
        rep.add(Category::Structure, 1, vec!["StructTreeRoot".into()], opts.structure);
        if opts.structure {
            let cat = m.catalog_mut();
            cat.remove(b"StructTreeRoot");
            cat.remove(b"MarkInfo");
            for id in ids(m) {
                if let Some(d) = m.dict_mut(id) {
                    d.remove(b"StructParent");
                    d.remove(b"StructParents");
                }
            }
        }
    }
    redact::cleanup_arrays(m);
    rep.add(Category::DocumentId, 1, Vec::new(), true);
    rep
}

/// Rewrite every page with the configuration `make` gives for it (`None`:
/// the page is left alone). Without `apply` the model is restored after
/// counting. Returns the counts.
fn content_pass(m: &mut Model<'_>, make: impl Fn(&Model<'_>, usize) -> Option<Cfg>, apply: bool) -> redact::Stats {
    let n_items = m.items.len();
    let pages: Vec<(u32, Option<Dict>)> = if apply { Vec::new() } else { m.pages.iter().map(|&p| (p, m.dict(p).cloned())).collect() };
    let s = {
        let fonts = hayro_font::FontCache::new();
        let mut eng = Engine::new(m, &fonts);
        for page in 0..eng.m.pages.len() {
            let Some(cfg) = make(eng.m, page) else { continue };
            eng.cfg = cfg;
            eng.rewrite_page(page, &[]);
        }
        std::mem::take(&mut eng.stats)
    };
    if !apply {
        m.items.truncate(n_items);
        for (p, d) in pages {
            if let (Some(d), Some(slot)) = (d, m.dict_mut(p)) {
                *slot = d;
            }
        }
    }
    s
}

/// The crop box of a page within its media box.
fn crop_box(m: &Model<'_>, page: usize) -> Option<R> {
    let d = m.page_dict(page)?;
    let media = redact::rect_of(m, d.get(b"MediaBox"))?;
    let crop = redact::rect_of(m, d.get(b"CropBox")).unwrap_or(media);
    let r = R { x0: crop.x0.max(media.x0), y0: crop.y0.max(media.y0), x1: crop.x1.min(media.x1), y1: crop.y1.min(media.y1) };
    (!r.is_empty()).then_some(r)
}

fn str_of(m: &Model<'_>, o: &Obj) -> Option<String> {
    match m.resolve(o) {
        Obj::Str(s) => Some(redact::text_string(s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

// ----------------------------------------------------------------- layers

/// The optional content groups and membership dictionaries hidden in the
/// default configuration, and the number of groups.
fn hidden_oc(m: &Model<'_>) -> (FxHashSet<u32>, usize) {
    let mut hidden = FxHashSet::default();
    let Some(ocp) = m.catalog().get(b"OCProperties").and_then(|o| m.resolve_dict(o)) else { return (hidden, 0) };
    let groups: Vec<u32> = ocp.get(b"OCGs").and_then(|a| m.resolve_arr(a)).map(|a| a.iter().filter_map(Obj::as_ref_id).collect()).unwrap_or_default();
    let d = ocp.get(b"D").and_then(|o| m.resolve_dict(o));
    let list = |k: &[u8]| -> FxHashSet<u32> {
        d.and_then(|d| d.get(k)).and_then(|a| m.resolve_arr(a)).map(|a| a.iter().filter_map(Obj::as_ref_id).collect()).unwrap_or_default()
    };
    let (on, off) = (list(b"ON"), list(b"OFF"));
    let base_off = d.and_then(|d| d.name(b"BaseState")) == Some(b"OFF");
    let visible = |id: u32| if base_off { on.contains(&id) } else { !off.contains(&id) };
    for &g in &groups {
        if !visible(g) {
            hidden.insert(g);
        }
    }
    // Membership dictionaries.
    fn ve(m: &Model<'_>, o: &Obj, vis: &dyn Fn(u32) -> bool, depth: u32) -> bool {
        if depth > 16 {
            return true;
        }
        match o {
            Obj::Ref(r) if m.dict(*r).is_some() => vis(*r),
            o => match m.resolve(o) {
                Obj::Arr(a) => {
                    let op = a.first().and_then(Obj::as_name).unwrap_or_default();
                    let mut args = a[1..].iter().map(|x| ve(m, x, vis, depth + 1));
                    match op {
                        b"Not" => !args.next().unwrap_or(true),
                        b"And" => args.all(|x| x),
                        b"Or" => args.any(|x| x),
                        _ => true,
                    }
                }
                _ => true,
            },
        }
    }
    for id in 1..m.items.len() as u32 {
        let Some(d) = m.dict(id) else { continue };
        if d.name(b"Type") != Some(b"OCMD") {
            continue;
        }
        let vis = &visible;
        let shown = if let Some(e) = d.get(b"VE") {
            ve(m, e, vis, 0)
        } else {
            let ocgs: Vec<u32> = match d.get(b"OCGs") {
                Some(Obj::Ref(r)) if m.get(*r).is_none_or(|o| !matches!(o, Obj::Arr(_))) => vec![*r],
                Some(o) => m.resolve_arr(o).map(|a| a.iter().filter_map(Obj::as_ref_id).collect()).unwrap_or_default(),
                None => Vec::new(),
            };
            let states: Vec<bool> = ocgs.iter().map(|&g| vis(g)).collect();
            if states.is_empty() {
                true
            } else {
                match d.name(b"P").unwrap_or(b"AnyOn") {
                    b"AllOn" => states.iter().all(|&s| s),
                    b"AnyOff" => states.iter().any(|&s| !s),
                    b"AllOff" => states.iter().all(|&s| !s),
                    _ => states.iter().any(|&s| s),
                }
            }
        };
        if !shown {
            hidden.insert(id);
        }
    }
    (hidden, groups.len())
}

// ----------------------------------------------------------------- covers

/// Opaque rectangles over text or images (page content and annotations).
fn covers(m: &mut Model<'_>) -> Vec<CoverWarning> {
    let mut out = Vec::new();
    let n_items = m.items.len();
    let fonts = hayro_font::FontCache::new();
    let mut eng = Engine::new(m, &fonts);
    for page in 0..eng.m.pages.len() {
        eng.cfg = Cfg { probe: true, ..Cfg::default() };
        eng.probes.clear();
        eng.rewrite_page(page, &[]);
        let probes = std::mem::take(&mut eng.probes);
        for (k, p) in probes.iter().enumerate() {
            if p.kind != ProbeKind::Fill {
                continue;
            }
            let (mut glyphs, mut images) = (0, 0);
            for q in &probes[..k] {
                let a = overlap(&q.rect, &p.rect);
                let area = (q.rect.x1 - q.rect.x0) * (q.rect.y1 - q.rect.y0);
                match q.kind {
                    ProbeKind::Glyph if area > 0.0 && a >= 0.5 * area => glyphs += 1,
                    ProbeKind::Image if a > 0.0 && a >= 0.25 * ((p.rect.x1 - p.rect.x0) * (p.rect.y1 - p.rect.y0)).min(area) => images += 1,
                    _ => {}
                }
            }
            if glyphs + images > 0 {
                out.push(CoverWarning { page, rect: p.rect.arr(), glyphs, images, annotation: false });
            }
        }
        // Annotations drawn opaquely over the page.
        let annots = redact::page_annots(eng.m, page);
        for (_, d) in annots {
            let st = d.name(b"Subtype").unwrap_or_default();
            if !matches!(st, b"Square" | b"Polygon" | b"Circle" | b"FreeText" | b"Stamp") {
                continue;
            }
            let opaque = d.get(b"CA").and_then(Obj::as_f64).is_none_or(|a| a >= 1.0);
            let filled = d.contains(b"IC") || st == b"Stamp" || st == b"FreeText";
            let Some(r) = redact::rect_of(eng.m, d.get(b"Rect")) else { continue };
            if !opaque || !filled {
                continue;
            }
            let glyphs = probes.iter().filter(|q| q.kind == ProbeKind::Glyph && overlap(&q.rect, &r) > 0.0).count();
            let images = probes.iter().filter(|q| q.kind == ProbeKind::Image && overlap(&q.rect, &r) > 0.0).count();
            if glyphs + images > 0 {
                out.push(CoverWarning { page, rect: r.arr(), glyphs, images, annotation: true });
            }
        }
    }
    drop(eng);
    m.items.truncate(n_items);
    out
}

fn overlap(a: &R, b: &R) -> f64 {
    let w = a.x1.min(b.x1) - a.x0.max(b.x0);
    let h = a.y1.min(b.y1) - a.y0.max(b.y0);
    if w > 0.0 && h > 0.0 {
        w * h
    } else {
        0.0
    }
}

// ------------------------------------------------------------- form fields

fn fields(m: &mut Model<'_>, action: FieldAction, rep: &mut SanitizeReport) {
    let Some(form) = m.catalog().get(b"AcroForm").cloned() else { return };
    let mut widgets: Vec<(usize, u32)> = Vec::new();
    for page in 0..m.pages.len() {
        for (id, d) in redact::page_annots(m, page) {
            if let (Some(id), Some(b"Widget")) = (id, d.name(b"Subtype")) {
                widgets.push((page, id));
            }
        }
    }
    let nfields = m.resolve_dict(&form).and_then(|f| f.get(b"Fields")).and_then(|a| m.resolve_arr(a)).map_or(0, |a| a.len());
    let mut names = Vec::new();
    for &(_, w) in &widgets {
        if let Some(t) = m.dict(w).and_then(|d| d.get(b"T").or_else(|| d.get(b"Parent").and_then(|p| m.resolve_dict(p)).and_then(|p| p.get(b"T")))).and_then(|t| str_of(m, t)) {
            names.push(t);
        }
    }
    let removed = action != FieldAction::Keep;
    rep.add(Category::FormFields, nfields.max(widgets.len()), names, removed);
    if !removed {
        return;
    }
    if action == FieldAction::Flatten {
        for page in 0..m.pages.len() {
            let ws: Vec<u32> = widgets.iter().filter(|w| w.0 == page).map(|w| w.1).collect();
            flatten_widgets(m, page, &ws);
        }
    }
    for &(_, w) in &widgets {
        let mut n = 0;
        redact::remove_annotation(m, w, &mut n);
    }
    m.catalog_mut().remove(b"AcroForm");
}

/// Draw the widgets' normal appearances into the page content.
fn flatten_widgets(m: &mut Model<'_>, page: usize, ws: &[u32]) {
    let mut draws: Vec<(u32, redact::M)> = Vec::new();
    for &w in ws {
        let Some(d) = m.dict(w) else { continue };
        let flags = d.get(b"F").and_then(Obj::as_f64).unwrap_or(0.0) as i64;
        if flags & (2 | 32) != 0 {
            continue;
        }
        let Some(rect) = redact::rect_of(m, d.get(b"Rect")) else { continue };
        let Some(n) = d.get(b"AP").and_then(|a| m.resolve_dict(a)).and_then(|ap| ap.get(b"N")).cloned() else { continue };
        let ap = match &n {
            Obj::Ref(r) if m.stream(*r).is_some() => Some(*r),
            o => {
                let st = d.name(b"AS").map(<[u8]>::to_vec);
                m.resolve_dict(o).and_then(|states| st.and_then(|s| states.get(&s).and_then(Obj::as_ref_id)))
            }
        };
        let Some(ap) = ap else { continue };
        let Some(ad) = m.dict(ap) else { continue };
        let bbox = redact::rect_of(m, ad.get(b"BBox")).unwrap_or(R { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 });
        let fm = redact::matrix_of(m, ad.get(b"Matrix"));
        let tb = bbox.map(&fm);
        if tb.is_empty() || tb.x1 - tb.x0 <= 0.0 || tb.y1 - tb.y0 <= 0.0 {
            continue;
        }
        let sx = (rect.x1 - rect.x0) / (tb.x1 - tb.x0);
        let sy = (rect.y1 - rect.y0) / (tb.y1 - tb.y0);
        let a = [sx, 0.0, 0.0, sy, rect.x0 - tb.x0 * sx, rect.y0 - tb.y0 * sy];
        draws.push((ap, a));
    }
    if draws.is_empty() {
        return;
    }
    let pid = m.pages[page];
    let mut content = m.page_content(page).unwrap_or_default();
    let mut res = m.page_dict(page).and_then(|pd| pd.get(b"Resources")).and_then(|r| m.resolve_dict(r)).cloned().unwrap_or_default();
    let mut xo = res.get(b"XObject").and_then(|o| m.resolve_dict(o)).cloned().unwrap_or_default();
    let mut body = b"q\n".to_vec();
    body.append(&mut content);
    body.extend_from_slice(b"\nQ\n");
    for (i, (ap, a)) in draws.iter().enumerate() {
        let name = format!("FlatW{}", i + 1).into_bytes();
        xo.set(&name, Obj::Ref(*ap));
        body.extend_from_slice(b"q ");
        for v in a {
            crate::redact::model::real(&mut body, *v);
            body.push(b' ');
        }
        body.extend_from_slice(b"cm /");
        body.extend_from_slice(&name);
        body.extend_from_slice(b" Do Q\n");
    }
    res.set(b"XObject", Obj::Dict(xo));
    let cid = m.add_flate_stream(Dict::new(), &body);
    let pd = m.dict_mut(pid).unwrap();
    pd.set(b"Contents", Obj::Ref(cid));
    pd.set(b"Resources", Obj::Dict(res));
}

// ------------------------------------------------------------ annotations

const MARKUP: &[&[u8]] = &[
    b"Text", b"FreeText", b"Line", b"Square", b"Circle", b"Polygon", b"PolyLine", b"Highlight", b"Underline", b"Squiggly", b"StrikeOut",
    b"Stamp", b"Caret", b"Ink", b"FileAttachment", b"Sound", b"Popup",
];

fn annotations(m: &mut Model<'_>, opts: &SanitizeOptions, rep: &mut SanitizeReport) {
    let filter = &opts.annotations;
    let mut found = 0;
    let mut kinds = Vec::new();
    let mut gone: FxHashSet<u32> = FxHashSet::default();
    for page in 0..m.pages.len() {
        for (id, d) in redact::page_annots(m, page) {
            let st = d.name(b"Subtype").unwrap_or_default().to_vec();
            let is_comment = MARKUP.contains(&st.as_slice());
            if is_comment {
                found += 1;
                kinds.push(String::from_utf8_lossy(&st).into_owned());
            }
            let take = match filter {
                AnnotationFilter::Keep => false,
                AnnotationFilter::Comments => is_comment,
                AnnotationFilter::All => st != b"Widget" && st != b"Redact",
                AnnotationFilter::Types(t) => t.iter().any(|x| x.as_bytes() == st.as_slice()),
            };
            if take {
                if let Some(id) = id {
                    gone.insert(id);
                }
            }
        }
    }
    let mut n = 0;
    for id in redact::replies(m, &gone) {
        redact::remove_annotation(m, id, &mut n);
    }
    for &id in &gone {
        redact::remove_annotation(m, id, &mut n);
    }
    rep.add(Category::Annotations, found, kinds, *filter != AnnotationFilter::Keep);
}

/// Link annotations to targets outside the document.
/// Counted here; the caller removes them (after their actions are counted).
fn external_links(m: &Model<'_>, remove: bool, rep: &mut SanitizeReport) -> Vec<u32> {
    let mut gone = Vec::new();
    let mut targets = Vec::new();
    for page in 0..m.pages.len() {
        for (id, d) in redact::page_annots(m, page) {
            if d.name(b"Subtype") == Some(b"Link") && is_external(m, &d) {
                if let Some(u) = d.get(b"A").and_then(|a| m.resolve_dict(a)).and_then(|a| a.get(b"URI").or_else(|| a.get(b"F"))).and_then(|u| str_of(m, u)) {
                    targets.push(u);
                }
                gone.push(id);
            }
        }
    }
    rep.add(Category::ExternalLinks, gone.len(), targets, remove);
    gone.into_iter().flatten().collect()
}

fn is_external(m: &Model<'_>, d: &Dict) -> bool {
    d.get(b"A").and_then(|a| m.resolve_dict(a)).and_then(|a| a.name(b"S")).is_some_and(|s| matches!(s, b"URI" | b"GoToR" | b"Launch" | b"GoToE" | b"SubmitForm"))
}

// ---------------------------------------------------------------- actions

fn action_kind(s: &[u8], opts: &SanitizeOptions) -> Option<Category> {
    match s {
        b"JavaScript" => Some(Category::JavaScript),
        b"Launch" | b"SubmitForm" | b"ImportData" | b"ResetForm" | b"Sound" | b"Movie" | b"Rendition" | b"Hide" | b"RichMediaExecute" => {
            Some(Category::Actions)
        }
        b"GoToR" | b"GoToE" | b"URI" => Some(Category::RemoteActions),
        _ => {
            let _ = opts;
            None
        }
    }
}

fn wanted(c: Category, opts: &SanitizeOptions) -> bool {
    match c {
        Category::JavaScript => opts.javascript,
        Category::Actions => opts.actions,
        Category::RemoteActions => opts.remote_actions,
        _ => false,
    }
}

fn actions(m: &mut Model<'_>, opts: &SanitizeOptions, rep: &mut SanitizeReport) {
    let mut counts: Vec<(Category, String)> = Vec::new();
    // Document JavaScript.
    let names = m.catalog().get(b"Names").cloned();
    if let Some(nd) = names.as_ref().and_then(|n| m.resolve_dict(n)).cloned() {
        if nd.contains(b"JavaScript") {
            counts.push((Category::JavaScript, "document JavaScript".into()));
            if opts.javascript {
                let mut nd = nd;
                nd.remove(b"JavaScript");
                set_names(m, nd);
            }
        }
    }
    if let Some(form) = m.catalog().get(b"AcroForm").cloned() {
        if m.resolve_dict(&form).is_some_and(|f| f.contains(b"XFA")) {
            counts.push((Category::JavaScript, "XFA form".into()));
            if opts.javascript {
                match form {
                    Obj::Ref(r) => {
                        m.dict_mut(r).unwrap().remove(b"XFA");
                    }
                    Obj::Dict(mut f) => {
                        f.remove(b"XFA");
                        m.catalog_mut().set(b"AcroForm", Obj::Dict(f));
                    }
                    _ => {}
                }
            }
        }
    }
    // Indirect action objects.
    for id in ids(m) {
        let Some(d) = m.dict(id) else { continue };
        if !d.contains(b"S") || d.contains(b"Subtype") && d.name(b"Type") != Some(b"Action") {
            continue;
        }
        let Some(c) = d.name(b"S").and_then(|s| action_kind(s, opts)) else { continue };
        counts.push((c, String::from_utf8_lossy(d.name(b"S").unwrap()).into_owned()));
        if wanted(c, opts) {
            m.delete(id);
        }
    }
    // Direct actions and triggers anywhere.
    for id in ids(m) {
        let item = std::mem::replace(&mut m.items[id as usize], Item::Free);
        let item = match item {
            Item::Obj(mut o) => {
                walk_actions(&mut o, opts, &mut counts, 0);
                Item::Obj(o)
            }
            Item::Stream(mut s) => {
                let mut o = Obj::Dict(std::mem::take(&mut s.dict));
                walk_actions(&mut o, opts, &mut counts, 0);
                if let Obj::Dict(d) = o {
                    s.dict = d;
                }
                Item::Stream(s)
            }
            Item::Free => Item::Free,
        };
        m.items[id as usize] = item;
    }
    // Entries that referred to an action that went.
    for id in ids(m) {
        let dead: Vec<&'static [u8]> = match m.dict(id) {
            Some(d) => [&b"A"[..], b"OpenAction", b"Next"]
                .into_iter()
                .filter(|k| matches!(d.get(k), Some(Obj::Ref(r)) if !m.is_live(*r)))
                .collect(),
            None => continue,
        };
        if let Some(d) = m.dict_mut(id) {
            for k in dead {
                d.remove(k);
            }
        }
    }
    for c in [Category::JavaScript, Category::Actions, Category::RemoteActions] {
        let found: Vec<String> = counts.iter().filter(|x| x.0 == c).map(|x| x.1.clone()).collect();
        rep.add(c, found.len(), found, wanted(c, opts));
    }
}

fn walk_actions(o: &mut Obj, opts: &SanitizeOptions, counts: &mut Vec<(Category, String)>, depth: u32) {
    if depth > 64 {
        return;
    }
    match o {
        Obj::Dict(d) => {
            if d.contains(b"AA") {
                counts.push((Category::JavaScript, "trigger (/AA)".into()));
                if opts.javascript {
                    d.remove(b"AA");
                }
            }
            for key in [&b"A"[..], b"OpenAction", b"Next"] {
                let bad = match d.get(key) {
                    Some(Obj::Dict(a)) => a.name(b"S").and_then(|s| action_kind(s, opts)).map(|c| (c, String::from_utf8_lossy(a.name(b"S").unwrap()).into_owned())),
                    _ => None,
                };
                if let Some((c, s)) = bad {
                    counts.push((c, s));
                    if wanted(c, opts) {
                        d.remove(key);
                    }
                }
                if let Some(Obj::Arr(a)) = d.get_mut(key) {
                    a.retain(|x| match x {
                        Obj::Dict(ad) => !ad.name(b"S").and_then(|s| action_kind(s, opts)).is_some_and(|c| wanted(c, opts)),
                        _ => true,
                    });
                }
            }
            for (_, v) in d.0.iter_mut() {
                walk_actions(v, opts, counts, depth + 1);
            }
        }
        Obj::Arr(a) => {
            for v in a {
                walk_actions(v, opts, counts, depth + 1);
            }
        }
        _ => {}
    }
}

fn set_names(m: &mut Model<'_>, nd: Dict) {
    match m.catalog().get(b"Names").cloned() {
        Some(Obj::Ref(r)) => {
            if let Some(d) = m.dict_mut(r) {
                *d = nd;
            }
        }
        _ => m.catalog_mut().set(b"Names", Obj::Dict(nd)),
    }
}

// ------------------------------------------------------------ attachments

/// Leaf values of a name tree.
fn name_tree_len(m: &Model<'_>, o: &Obj, names: &mut Vec<String>, depth: u32) -> usize {
    name_tree_len_in(m, o, names, depth, &mut crate::source::TreeVisit::new())
}

/// [`name_tree_len`], each node object once.
fn name_tree_len_in(m: &Model<'_>, o: &Obj, names: &mut Vec<String>, depth: u32, visit: &mut crate::source::TreeVisit) -> usize {
    if depth > 32 || !visit.enter_num(o.as_ref_id()) {
        return 0;
    }
    let Some(d) = m.resolve_dict(o) else { return 0 };
    let mut n = 0;
    if let Some(a) = d.get(b"Names").and_then(|a| m.resolve_arr(a)) {
        for pair in a.chunks(2) {
            n += 1;
            if let Some(s) = str_of(m, &pair[0]) {
                names.push(s);
            }
        }
    }
    if let Some(k) = d.get(b"Kids").and_then(|a| m.resolve_arr(a)) {
        for kid in k {
            n += name_tree_len_in(m, kid, names, depth + 1, visit);
        }
    }
    n
}

fn attachments(m: &mut Model<'_>, remove: bool, rep: &mut SanitizeReport) {
    let mut names = Vec::new();
    let mut n = 0;
    if let Some(nd) = m.catalog().get(b"Names").and_then(|o| m.resolve_dict(o)).cloned() {
        if let Some(ef) = nd.get(b"EmbeddedFiles") {
            n += name_tree_len(m, ef, &mut names, 0).max(1);
            if remove {
                let mut nd = nd.clone();
                nd.remove(b"EmbeddedFiles");
                set_names(m, nd);
            }
        }
    }
    if m.catalog().contains(b"Collection") {
        n += 1;
        names.push("portfolio".into());
        if remove {
            m.catalog_mut().remove(b"Collection");
        }
    }
    let mut gone = Vec::new();
    for page in 0..m.pages.len() {
        for (id, d) in redact::page_annots(m, page) {
            if d.name(b"Subtype") == Some(b"FileAttachment") {
                n += 1;
                if let Some(id) = id {
                    gone.push(id);
                }
            }
        }
    }
    for id in ids(m) {
        if m.dict(id).is_some_and(|d| d.contains(b"AF")) {
            n += 1;
            if remove {
                m.dict_mut(id).unwrap().remove(b"AF");
            }
        }
    }
    if remove {
        let mut c = 0;
        for id in gone {
            redact::remove_annotation(m, id, &mut c);
        }
    }
    rep.add(Category::Attachments, n, names, remove);
}

// --------------------------------------------------------------- metadata

fn metadata(m: &mut Model<'_>, remove: bool, rep: &mut SanitizeReport) {
    let mut names = Vec::new();
    let mut n = 0;
    if let Some(info) = m.info.and_then(|i| m.dict(i)) {
        if !info.0.is_empty() {
            n += 1;
            names.extend(info.0.iter().map(|(k, _)| String::from_utf8_lossy(k).into_owned()));
        }
    }
    let mut xmp = 0;
    for id in ids(m) {
        if m.dict(id).is_some_and(|d| d.contains(b"Metadata")) {
            xmp += 1;
            if remove {
                m.dict_mut(id).unwrap().remove(b"Metadata");
            }
        }
    }
    if xmp > 0 {
        names.push("XMP".into());
    }
    if remove {
        m.info = None;
    }
    rep.add(Category::Metadata, n + xmp, names, remove);
}

// ----------------------------------------------------------- private data

const CATALOG_KEYS: &[&[u8]] = &[
    b"Type", b"Version", b"Extensions", b"Pages", b"PageLabels", b"Names", b"Dests", b"ViewerPreferences", b"PageLayout", b"PageMode",
    b"Outlines", b"Threads", b"OpenAction", b"AA", b"URI", b"AcroForm", b"Metadata", b"StructTreeRoot", b"MarkInfo", b"Lang",
    b"SpiderInfo", b"OutputIntents", b"PieceInfo", b"OCProperties", b"Perms", b"Legal", b"Requirements", b"Collection", b"NeedsRendering",
    b"DSS", b"AF", b"DPartRoot",
];
const PAGE_KEYS: &[&[u8]] = &[
    b"Type", b"Parent", b"LastModified", b"Resources", b"MediaBox", b"CropBox", b"BleedBox", b"TrimBox", b"ArtBox", b"BoxColorInfo",
    b"Contents", b"Rotate", b"Group", b"Thumb", b"B", b"Dur", b"Trans", b"Annots", b"AA", b"Metadata", b"PieceInfo", b"StructParents",
    b"ID", b"PZ", b"SeparationInfo", b"Tabs", b"TemplateInstantiated", b"PresSteps", b"UserUnit", b"VP", b"AF", b"OutputIntents", b"DPart",
];

fn private_data(m: &mut Model<'_>, opts: &SanitizeOptions, rep: &mut SanitizeReport) {
    let mut names = Vec::new();
    let mut n = 0;
    let mut search = Vec::new();
    // Search indexes: catalog entries (and page-piece entries of the
    // catalog) whose name says so.
    let is_index = |k: &[u8]| {
        let s = String::from_utf8_lossy(k).to_ascii_lowercase();
        s.contains("search") || s.contains("index")
    };
    let cat = m.catalog().clone();
    for (k, _) in &cat.0 {
        if is_index(k) && !CATALOG_KEYS.contains(&k.as_slice()) {
            search.push(k.clone());
        }
    }
    if let Some(pi) = cat.get(b"PieceInfo").and_then(|o| m.resolve_dict(o)) {
        for (k, _) in &pi.0 {
            if is_index(k) {
                search.push(k.clone());
            }
        }
    }
    rep.add(Category::SearchIndex, search.len(), search.iter().map(|k| String::from_utf8_lossy(k).into_owned()).collect(), opts.search_index);
    if opts.search_index {
        for k in &search {
            m.catalog_mut().remove(k);
        }
        if let Some(pi) = cat.get(b"PieceInfo").and_then(Obj::as_ref_id) {
            if let Some(d) = m.dict_mut(pi) {
                for k in &search {
                    d.remove(k);
                }
            }
        } else if let Some(Obj::Dict(mut pi)) = m.catalog().get(b"PieceInfo").cloned() {
            for k in &search {
                pi.remove(k);
            }
            m.catalog_mut().set(b"PieceInfo", Obj::Dict(pi));
        }
    }
    for id in ids(m) {
        if m.dict(id).is_some_and(|d| d.contains(b"PieceInfo")) {
            n += 1;
            names.push("PieceInfo".into());
            if opts.private_data {
                m.dict_mut(id).unwrap().remove(b"PieceInfo");
            }
        }
    }
    let mut strip = |m: &mut Model<'_>, id: u32, allowed: &[&[u8]]| {
        let extra: Vec<Vec<u8>> =
            m.dict(id).map(|d| d.0.iter().filter(|(k, _)| !allowed.contains(&k.as_slice())).map(|(k, _)| k.clone()).collect()).unwrap_or_default();
        for k in extra {
            n += 1;
            names.push(String::from_utf8_lossy(&k).into_owned());
            if opts.private_data {
                m.dict_mut(id).unwrap().remove(&k);
            }
        }
    };
    let root = m.root;
    strip(m, root, CATALOG_KEYS);
    for p in m.pages.clone() {
        strip(m, p, PAGE_KEYS);
    }
    rep.add(Category::PrivateData, n, names, opts.private_data);
}

#[allow(dead_code)]
fn unused(_: &content::Op) {}
