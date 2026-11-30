//! Making files smaller, and telling where their bytes go.
//!
//! [`audit`] sorts every object of a document into a category (images,
//! fonts, page contents, forms and annotations, metadata, structure,
//! attachments, other) and counts its bytes as written in a file (stream
//! data as stored, other objects as serialized; what is left of the file
//! size is cross-reference and object-stream overhead, and objects nothing
//! refers to). It also lists the fonts: embedded or not, subset or whole.
//!
//! [`optimize`] rewrites a document with these steps, each optional:
//!
//! - Flate streams recompressed at the best level, streams without a filter
//!   compressed (metadata excepted), whichever is smaller kept;
//! - images downsampled to a target resolution per class (colour, gray,
//!   one bit), by the area average or a bicubic filter, where their
//!   effective resolution is known: the smallest over every placement on
//!   the pages (the current transformation matrix of each `Do`, through
//!   form XObjects, scanned with hayro-syntax's content tokenizer). Images
//!   that are also used elsewhere (annotation appearances, patterns, soft
//!   masks, Type 3 glyphs) are left alone. Only images whose data decodes
//!   losslessly (Flate, LZW, RunLength, ASCII filters; 8 bits per
//!   component, or 1-bit gray and stencil masks; not Indexed, not with a
//!   colour-key mask) are resampled, and JPEG images (gray or RGB) when
//!   lossy recompression is on; they are written Flate-compressed with
//!   PNG predictors, as JPEG or as CCITT Group 4, whichever of those that
//!   are enabled is smallest (JPEG 2000, JBIG2 and CCITT images are never
//!   resampled or re-encoded: there is no encoder for JBIG2 and JPEG 2000);
//! - images recompressed losslessly (PNG predictors and Flate) when that is
//!   smaller;
//! - objects that are the same merged across the document (fonts, images,
//!   ICC profiles: same stream data and equivalent dictionaries, keys in
//!   any order, references to objects that are themselves the same);
//! - resources no content uses dropped from the /Resources dictionaries of
//!   pages, form XObjects, patterns and annotation appearances (a
//!   dictionary that is also used elsewhere, an AcroForm's /DR say, or by
//!   content that cannot be read, is left as it is);
//! - unused named destinations, empty structure trees, page thumbnails,
//!   /PieceInfo, metadata streams of XObjects and (optionally) document
//!   JavaScript removed;
//! - object streams and a cross-reference stream, objects grouped by the
//!   first page that uses them.
//!
//! - colour and gray images optionally re-encoded as JPEG (our baseline
//!   encoder) where that is smaller, and one-bit images as CCITT Group 4;
//! - fully embedded TrueType fonts used through Identity-H optionally
//!   subset to the glyphs the content shows (`subset.rs`).

use std::path::Path;
use std::sync::{Arc, Mutex};

use hayro_syntax::Pdf;
use hayro_syntax::content::UntypedIter;
use hayro_syntax::object::Object;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::encrypt::Encryptor;
use crate::source::Doc;
use crate::{Options, Outcome, Output, ProcessError, Progress};

pub(crate) mod model;
mod subset;
#[cfg(test)]
mod format_tests;

use model::{Dict, Item, Model, Obj, Stream};

/// How to resample images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Resample {
    /// Each new pixel the average of the pixels it covers.
    #[default]
    Average,
    /// A bicubic filter (Catmull-Rom, widened to the reduction).
    Bicubic,
}

/// Downsampling of one class of images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Downsample {
    /// The resolution images are brought down to (pixels per inch at their
    /// largest placement).
    pub target_ppi: f32,
    /// Only images above this resolution are resampled (Acrobat's usual
    /// 1.5 times the target).
    pub above_ppi: f32,
    pub method: Resample,
}

impl Downsample {
    pub fn to(target_ppi: f32) -> Self {
        Self { target_ppi, above_ppi: target_ppi * 1.5, method: Resample::Average }
    }
}

/// What is done to images.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImageOptions {
    /// Colour images (3 or 4 components).
    pub color: Option<Downsample>,
    /// Gray images (one component of 8 bits).
    pub gray: Option<Downsample>,
    /// One-bit images and stencil masks.
    pub mono: Option<Downsample>,
    /// Re-encode images losslessly (PNG predictors, Flate) where that is
    /// smaller.
    pub recompress: bool,
    /// Re-encode colour and gray images (gray or RGB, 8 bits) as baseline
    /// JPEG at this quality (1..=100) where that is smaller; existing JPEG
    /// images are re-encoded (and resampled) only with this, never at a
    /// higher quality than their tables imply. Soft masks and stencil
    /// masks are never re-encoded lossily (an image's soft mask stays a
    /// separate lossless image).
    pub jpeg_quality: Option<u8>,
    /// One-bit images and stencil masks as CCITT Group 4 (lossless) where
    /// that is smaller than Flate.
    pub mono_ccitt: bool,
}

/// The steps of [`optimize`].
#[derive(Debug, Clone, PartialEq)]
pub struct OptimizeOptions {
    pub recompress_flate: bool,
    pub compress_uncompressed: bool,
    pub images: ImageOptions,
    pub merge_duplicates: bool,
    pub remove_unused_resources: bool,
    /// Named destinations nothing in the document leads to (links from
    /// other files to them stop working).
    pub remove_unused_destinations: bool,
    pub remove_thumbnails: bool,
    pub remove_piece_info: bool,
    pub remove_javascript: bool,
    pub remove_xobject_metadata: bool,
    pub remove_empty_structure: bool,
    /// Object streams and a cross-reference stream (unless
    /// [`Options::classic`]).
    pub object_streams: bool,
    /// Subset fully embedded TrueType fonts used through Identity-H to the
    /// glyphs the document's content shows (see `optimize/subset.rs` for
    /// when a font is left whole).
    pub subset_fonts: bool,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            recompress_flate: true,
            compress_uncompressed: true,
            images: ImageOptions { recompress: true, ..ImageOptions::default() },
            merge_duplicates: true,
            remove_unused_resources: true,
            remove_unused_destinations: false,
            remove_thumbnails: true,
            remove_piece_info: true,
            remove_javascript: false,
            remove_xobject_metadata: true,
            remove_empty_structure: true,
            object_streams: true,
            subset_fonts: false,
        }
    }
}

impl OptimizeOptions {
    /// Everything that loses nothing a reader shows (no resampling).
    pub fn lossless() -> Self {
        Self::default()
    }

    /// For the screen: images at 150 ppi (one-bit images at 300), colour
    /// and gray images as JPEG of quality 75 where that is smaller, one-bit
    /// images as CCITT Group 4.
    pub fn screen() -> Self {
        Self {
            images: ImageOptions {
                color: Some(Downsample::to(150.0)),
                gray: Some(Downsample::to(150.0)),
                mono: Some(Downsample::to(300.0)),
                recompress: true,
                jpeg_quality: Some(75),
                mono_ccitt: true,
            },
            ..Self::default()
        }
    }
}

/// Where the bytes of a file go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SpaceCategory {
    Images,
    Fonts,
    /// Page content streams and form XObjects.
    Content,
    /// Annotations, form fields and their appearances.
    Forms,
    /// XMP metadata and the document information dictionary.
    Metadata,
    /// Catalog, page tree, outlines, names, structure tree.
    Structure,
    Attachments,
    Other,
    /// Cross-reference data, object stream headers, unreferenced objects.
    Overhead,
}

impl SpaceCategory {
    pub const ALL: [SpaceCategory; 9] = [
        SpaceCategory::Images,
        SpaceCategory::Fonts,
        SpaceCategory::Content,
        SpaceCategory::Forms,
        SpaceCategory::Metadata,
        SpaceCategory::Structure,
        SpaceCategory::Attachments,
        SpaceCategory::Other,
        SpaceCategory::Overhead,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRow {
    pub category: SpaceCategory,
    pub bytes: u64,
    pub objects: usize,
}

/// A font of the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontInfo {
    pub name: String,
    /// /Subtype: Type1, TrueType, Type0, Type3, ...
    pub kind: String,
    pub embedded: bool,
    /// Its name has a subset tag ("ABCDEF+").
    pub subset: bool,
    /// Bytes of the embedded font program.
    pub program_bytes: u64,
}

/// The result of [`audit`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpaceAudit {
    pub file_bytes: u64,
    /// One row per category, in [`SpaceCategory::ALL`] order.
    pub rows: Vec<SpaceRow>,
    pub fonts: Vec<FontInfo>,
}

impl SpaceAudit {
    pub fn bytes(&self, c: SpaceCategory) -> u64 {
        self.rows.iter().find(|r| r.category == c).map_or(0, |r| r.bytes)
    }
}

/// What [`optimize`] did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OptimizeReport {
    pub before: SpaceAudit,
    pub after: SpaceAudit,
    pub streams_recompressed: usize,
    pub images_downsampled: usize,
    pub images_recompressed: usize,
    /// Images that would have been resampled but could not be, and why.
    pub images_skipped: Vec<String>,
    pub duplicates_merged: usize,
    pub resources_removed: usize,
    pub destinations_removed: usize,
    /// Other things removed ("3 thumbnails", ...).
    pub removed: Vec<String>,
    /// Objects no longer reachable, dropped.
    pub objects_dropped: usize,
    /// Images re-encoded as JPEG.
    pub images_lossy: usize,
    /// Every image that changed: its size before and after.
    pub image_changes: Vec<ImageChange>,
    /// Fonts subset, and fonts left whole with the reason.
    pub fonts_subset: Vec<FontSubset>,
    pub fonts_not_subset: Vec<String>,
}

/// An image [`optimize`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageChange {
    /// Its object number in the written file's model.
    pub object: u32,
    /// Width, height and stream bytes before and after.
    pub old: (u32, u32, u64),
    pub new: (u32, u32, u64),
    /// "Flate", "JPEG q75", "CCITT G4".
    pub how: String,
}

/// A font [`optimize`] subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontSubset {
    /// The new /BaseFont (with its subset tag).
    pub name: String,
    pub glyphs_kept: usize,
    pub glyphs_total: usize,
    /// Font program bytes before and after (uncompressed).
    pub old_bytes: u64,
    pub new_bytes: u64,
}

// ------------------------------------------------------------------ audit

/// Where the bytes of `doc` go.
pub fn audit(doc: &Doc) -> SpaceAudit {
    let m = model::load(doc.pdf());
    audit_model(&m, doc.pdf().data().as_ref().len() as u64)
}

pub(crate) fn audit_model(m: &Model, file_bytes: u64) -> SpaceAudit {
    let cat = categorize(m);
    let mut sizes: FxHashMap<SpaceCategory, (u64, usize)> = FxHashMap::default();
    let mut sum = 0u64;
    for (n, item) in m.objects.iter().enumerate() {
        let Some(item) = item else { continue };
        let Some(&c) = cat.get(&(n as u32)) else { continue };
        let b = model::object_bytes(n as u32, item, None, true).len() as u64;
        sum += b;
        let e = sizes.entry(c).or_default();
        e.0 += b;
        e.1 += 1;
    }
    let rows = SpaceCategory::ALL
        .iter()
        .map(|&c| {
            if c == SpaceCategory::Overhead {
                SpaceRow { category: c, bytes: file_bytes.saturating_sub(sum), objects: 0 }
            } else {
                let (bytes, objects) = sizes.get(&c).copied().unwrap_or_default();
                SpaceRow { category: c, bytes, objects }
            }
        })
        .collect();
    SpaceAudit { file_bytes, rows, fonts: fonts(m) }
}

fn is_tree(d: &Dict) -> bool {
    matches!(d.name(b"Type"), Some(b"Page" | b"Pages" | b"Catalog"))
}

/// The category of every reachable object.
fn categorize(m: &Model) -> FxHashMap<u32, SpaceCategory> {
    use SpaceCategory::*;
    let mut cat: FxHashMap<u32, SpaceCategory> = FxHashMap::default();
    let mut roots: Vec<(SpaceCategory, u32)> = Vec::new();
    let pages = m.pages();
    for (n, item) in m.objects.iter().enumerate() {
        let n = n as u32;
        let Some(d) = item.as_ref().and_then(Item::dict) else { continue };
        let c = match (d.name(b"Type"), d.name(b"Subtype")) {
            (_, Some(b"Image")) => Some(Images),
            (Some(b"Font" | b"FontDescriptor"), _) => Some(Fonts),
            (Some(b"EmbeddedFile" | b"Filespec"), _) => Some(Attachments),
            (Some(b"Metadata"), _) => Some(Metadata),
            (_, Some(b"Form")) => Some(Content),
            (Some(b"Annot"), _) => Some(Forms),
            _ => None,
        };
        if let Some(c) = c {
            roots.push((c, n));
        }
    }
    for &p in &pages {
        if let Some(d) = m.dict(p) {
            match d.get(b"Contents") {
                Some(Obj::Ref(c)) => roots.push((Content, *c)),
                Some(Obj::Array(a)) => roots.extend(a.iter().filter_map(Obj::as_ref).map(|c| (Content, c))),
                _ => {}
            }
            if let Some(Obj::Array(a)) = d.get(b"Annots") {
                roots.extend(a.iter().filter_map(Obj::as_ref).map(|c| (Forms, c)));
            }
        }
    }
    if let Some(i) = m.info {
        roots.push((Metadata, i));
    }
    if let Some(c) = m.catalog() {
        if let Some(r) = c.get(b"AcroForm").and_then(Obj::as_ref) {
            roots.push((Forms, r));
        }
        if let Some(names) = m.resolve_dict(c.get(b"Names").unwrap_or(&Obj::Null)) {
            if let Some(r) = names.get(b"EmbeddedFiles").and_then(Obj::as_ref) {
                roots.push((Attachments, r));
            }
        }
    }
    roots.sort_by_key(|r| r.0);
    for (c, n) in roots {
        spread(m, n, c, &mut cat);
    }
    // The rest: structure from the catalog and page tree, then whatever is
    // reached from there.
    let mut structural = vec![m.root];
    structural.extend(pages.iter().copied());
    for n in structural {
        cat.entry(n).or_insert(Structure);
    }
    let reach = m.reachable();
    for n in reach {
        cat.entry(n).or_insert_with(|| {
            m.dict(n).map_or(Other, |d| match d.name(b"Type") {
                Some(b"Outlines" | b"StructTreeRoot" | b"StructElem" | b"Pages" | b"Page") => Structure,
                _ => Other,
            })
        });
    }
    // Outlines, names, structure: below the catalog.
    cat
}

fn spread(m: &Model, start: u32, c: SpaceCategory, cat: &mut FxHashMap<u32, SpaceCategory>) {
    let mut stack = vec![start];
    let mut refs = Vec::new();
    while let Some(n) = stack.pop() {
        if cat.contains_key(&n) {
            continue;
        }
        let Some(item) = m.get(n) else { continue };
        if item.dict().is_some_and(is_tree) && n != start {
            continue;
        }
        cat.insert(n, c);
        refs.clear();
        match item {
            Item::Obj(Obj::Dict(d)) | Item::Stream(Stream { dict: d, .. }) => {
                for (k, v) in &d.0 {
                    if matches!(&k[..], b"Parent" | b"P" | b"Pg" | b"StructParent") {
                        continue;
                    }
                    v.refs(&mut refs);
                }
            }
            other => other.refs(&mut refs),
        }
        stack.extend(refs.iter().copied());
    }
}

fn fonts(m: &Model) -> Vec<FontInfo> {
    let mut out = Vec::new();
    for item in m.objects.iter().flatten() {
        let Some(d) = item.dict() else { continue };
        if d.name(b"Type") != Some(b"Font") || d.name(b"Subtype") == Some(b"CIDFontType0") || d.name(b"Subtype") == Some(b"CIDFontType2") {
            continue;
        }
        let kind = String::from_utf8_lossy(d.name(b"Subtype").unwrap_or(b"?")).into_owned();
        let name = String::from_utf8_lossy(d.name(b"BaseFont").unwrap_or(b"")).into_owned();
        let descriptor = font_descriptor(m, d);
        let program = descriptor.and_then(|fd| [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().find_map(|k| fd.get(k)?.as_ref()));
        let subset = name.len() > 7 && name.as_bytes()[6] == b'+' && name.as_bytes()[..6].iter().all(u8::is_ascii_uppercase);
        out.push(FontInfo {
            name,
            embedded: program.is_some() || kind == "Type3",
            subset,
            program_bytes: program.and_then(|p| m.stream(p)).map_or(0, |s| s.data.len() as u64),
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup();
    out
}

/// The font descriptor of a font (of its descendant for Type 0).
pub(crate) fn font_descriptor<'m>(m: &'m Model, font: &'m Dict) -> Option<&'m Dict> {
    if let Some(fd) = font.get(b"FontDescriptor") {
        return m.resolve_dict(fd);
    }
    let Some(Obj::Array(desc)) = font.get(b"DescendantFonts").and_then(|o| m.resolve(o)) else { return None };
    let d = m.resolve_dict(desc.first()?)?;
    m.resolve_dict(d.get(b"FontDescriptor")?)
}

// ---------------------------------------------------------------- scanning

/// The resource dictionary of a content: indirect, or written into its
/// owner (a page or a form stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ResKey {
    Obj(u32),
    In(u32),
}

/// A category dictionary (/Font, /XObject, ...) of a resource dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CatKey {
    Obj(u32),
    In(ResKey, &'static [u8]),
}

const CATEGORIES: [&[u8]; 7] = [b"Font", b"XObject", b"ExtGState", b"ColorSpace", b"Pattern", b"Shading", b"Properties"];

/// What scanning the content of every page found.
#[derive(Default)]
pub(crate) struct Scan {
    /// Names used, per resource dictionary and category.
    used: FxHashMap<(ResKey, &'static [u8]), FxHashSet<Vec<u8>>>,
    /// Resource dictionaries whose use is not fully known.
    tainted: FxHashSet<ResKey>,
    /// Every resource dictionary a scanned content uses, and its owner.
    pub owners: FxHashMap<ResKey, FxHashSet<u32>>,
    /// The smallest resolution of each image over its placements on pages
    /// (x and y, pixels per inch).
    pub ppi: FxHashMap<u32, (f64, f64)>,
    /// (category dictionary, name) entries through which images were
    /// placed on pages.
    image_entries: FxHashMap<u32, FxHashSet<(CatKey, Vec<u8>)>>,
    /// Images also met somewhere their placement is not known.
    pub unknown_images: FxHashSet<u32>,
    /// Device colour spaces used: gray, RGB, CMYK.
    pub device: [bool; 3],
}

type Matrix = [f64; 6];

fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn matrix_of(m: &Model, o: Option<&Obj>) -> Matrix {
    let Some(Obj::Array(a)) = o.and_then(|o| m.resolve(o)) else { return IDENTITY };
    let v: Vec<f64> = a.iter().filter_map(|x| m.resolve(x).and_then(Obj::as_f64)).collect();
    if v.len() == 6 { [v[0], v[1], v[2], v[3], v[4], v[5]] } else { IDENTITY }
}

pub(crate) fn scan(m: &Model, pdf: &Pdf) -> Scan {
    let mut s = Scan::default();
    let mut visiting: Vec<u32> = Vec::new();
    for p in m.pages() {
        let Some(d) = m.dict(p) else { continue };
        let uu = d.get(b"UserUnit").and_then(|o| m.resolve(o)).and_then(Obj::as_f64).unwrap_or(1.0);
        let res = res_key(m, p);
        let mut data = Vec::new();
        let mut ok = true;
        let mut contents: Vec<u32> = Vec::new();
        match d.get(b"Contents") {
            Some(Obj::Ref(c)) => match m.get(*c) {
                Some(Item::Stream(_)) => contents.push(*c),
                Some(Item::Obj(Obj::Array(a))) => contents.extend(a.iter().filter_map(Obj::as_ref)),
                _ => {}
            },
            Some(Obj::Array(a)) => contents.extend(a.iter().filter_map(Obj::as_ref)),
            _ => {}
        }
        for c in contents {
            match m.decoded(pdf, c) {
                Some(b) => {
                    data.extend_from_slice(&b);
                    data.push(b'\n');
                }
                None => ok = false,
            }
        }
        let scale = [1.0 / uu, 0.0, 0.0, 1.0 / uu, 0.0, 0.0];
        if let Some(r) = res {
            s.owners.entry(r).or_default().insert(p);
            if !ok {
                s.tainted.insert(r);
            }
        }
        s.content(m, pdf, &data, res, scale, true, &mut visiting, 0);
        // Annotation appearances: forms of their own, placements unknown.
        if let Some(Obj::Array(annots)) = d.get(b"Annots").and_then(|o| m.resolve(o)) {
            for a in annots {
                let Some(ad) = m.resolve_dict(a) else { continue };
                let Some(ap) = ad.get(b"AP").and_then(|o| m.resolve_dict(o)) else { continue };
                for key in [&b"N"[..], b"R", b"D"] {
                    let Some(v) = ap.get(key) else { continue };
                    let mut forms = Vec::new();
                    match v {
                        Obj::Ref(r) if m.stream(*r).is_some() => forms.push(*r),
                        other => {
                            if let Some(states) = m.resolve_dict(other) {
                                forms.extend(states.0.iter().filter_map(|(_, x)| x.as_ref()));
                            }
                        }
                    }
                    for f in forms {
                        s.form(m, pdf, f, None, IDENTITY, false, &mut visiting, 0);
                    }
                }
            }
        }
    }
    s
}

/// The resource dictionary of owner `n` (a page or a form stream).
fn res_key(m: &Model, n: u32) -> Option<ResKey> {
    match m.dict(n)?.get(b"Resources")? {
        Obj::Ref(r) => m.dict(*r).map(|_| ResKey::Obj(*r)),
        Obj::Dict(_) => Some(ResKey::In(n)),
        _ => None,
    }
}

fn res_dict(m: &Model, k: ResKey) -> Option<&Dict> {
    match k {
        ResKey::Obj(n) => m.dict(n),
        ResKey::In(owner) => match m.dict(owner)?.get(b"Resources")? {
            Obj::Dict(d) => Some(d),
            _ => None,
        },
    }
}

fn cat_key(m: &Model, r: ResKey, category: &'static [u8]) -> Option<CatKey> {
    match res_dict(m, r)?.get(category)? {
        Obj::Ref(n) => m.dict(*n).map(|_| CatKey::Obj(*n)),
        Obj::Dict(_) => Some(CatKey::In(r, category)),
        _ => None,
    }
}

fn cat_dict(m: &Model, k: CatKey) -> Option<&Dict> {
    match k {
        CatKey::Obj(n) => m.dict(n),
        CatKey::In(r, c) => match res_dict(m, r)?.get(c)? {
            Obj::Dict(d) => Some(d),
            _ => None,
        },
    }
}

/// The object a resource name stands for (`None` if not an indirect one).
fn resource(m: &Model, r: Option<ResKey>, category: &'static [u8], name: &[u8]) -> Option<(CatKey, Option<u32>)> {
    let ck = cat_key(m, r?, category)?;
    let v = cat_dict(m, ck)?.get(name)?;
    Some((ck, v.as_ref()))
}

impl Scan {
    fn use_name(&mut self, r: Option<ResKey>, category: &'static [u8], name: &[u8]) {
        if let Some(r) = r {
            self.used.entry((r, category)).or_default().insert(name.to_vec());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn form(&mut self, m: &Model, pdf: &Pdf, f: u32, inherited: Option<ResKey>, ctm: Matrix, known: bool, visiting: &mut Vec<u32>, depth: u32) {
        if depth > 24 || visiting.contains(&f) {
            return;
        }
        let Some(st) = m.stream(f) else { return };
        let res = res_key(m, f).or(inherited);
        if let Some(r) = res {
            self.owners.entry(r).or_default().insert(f);
        }
        let ctm = mul(&matrix_of(m, st.dict.get(b"Matrix")), &ctm);
        visiting.push(f);
        match m.decoded(pdf, f) {
            Some(data) => self.content(m, pdf, &data, res, ctm, known, visiting, depth + 1),
            None => {
                if let Some(r) = res {
                    self.tainted.insert(r);
                }
            }
        }
        visiting.pop();
    }

    #[allow(clippy::too_many_arguments)]
    fn content(&mut self, m: &Model, pdf: &Pdf, data: &[u8], res: Option<ResKey>, base: Matrix, known: bool, visiting: &mut Vec<u32>, depth: u32) {
        let mut iter = UntypedIter::new(data);
        let mut ctm = base;
        let mut stack: Vec<Matrix> = Vec::new();
        let name_at = |ops: &[Object<'_>], i: usize| -> Option<Vec<u8>> {
            match ops.get(i) {
                Some(Object::Name(n)) => Some(n.to_vec()),
                _ => None,
            }
        };
        while let Some(ins) = iter.next() {
            let op: &[u8] = ins.operator;
            let ops: Vec<Object<'_>> = ins.operands().cloned().collect();
            match op {
                b"q" => stack.push(ctm),
                b"Q" => ctm = stack.pop().unwrap_or(base),
                b"cm" => {
                    let v: Vec<f64> = ops
                        .iter()
                        .filter_map(|o| match o {
                            Object::Number(n) => Some(n.as_f64()),
                            _ => None,
                        })
                        .collect();
                    if v.len() == 6 {
                        ctm = mul(&[v[0], v[1], v[2], v[3], v[4], v[5]], &ctm);
                    }
                }
                b"Tf" => {
                    if let Some(n) = name_at(&ops, 0) {
                        self.use_name(res, b"Font", &n);
                        // Type 3 glyphs have resources of their own: left as
                        // they are.
                        if let Some((_, Some(f))) = resource(m, res, b"Font", &n) {
                            if let Some(fr) = m.dict(f).and_then(|d| d.get(b"Resources")).and_then(Obj::as_ref) {
                                self.tainted.insert(ResKey::Obj(fr));
                            }
                        }
                    }
                }
                b"gs" => {
                    if let Some(n) = name_at(&ops, 0) {
                        self.use_name(res, b"ExtGState", &n);
                        // A soft mask's group: placements there are unknown.
                        if let Some((ck, _)) = resource(m, res, b"ExtGState", &n) {
                            let g = cat_dict(m, ck).and_then(|d| d.get(&n)).and_then(|o| m.resolve_dict(o));
                            if let Some(sm) = g.and_then(|g| g.get(b"SMask")).and_then(|o| m.resolve_dict(o)) {
                                if let Some(gf) = sm.get(b"G").and_then(Obj::as_ref) {
                                    self.form(m, pdf, gf, None, IDENTITY, false, visiting, depth + 1);
                                }
                            }
                        }
                    }
                }
                b"cs" | b"CS" => {
                    if let Some(n) = name_at(&ops, 0) {
                        match &n[..] {
                            b"DeviceGray" => self.device[0] = true,
                            b"DeviceRGB" => self.device[1] = true,
                            b"DeviceCMYK" => self.device[2] = true,
                            b"Pattern" => {}
                            _ => self.use_name(res, b"ColorSpace", &n),
                        }
                    }
                }
                b"g" | b"G" => self.device[0] = true,
                b"rg" | b"RG" => self.device[1] = true,
                b"k" | b"K" => self.device[2] = true,
                b"scn" | b"SCN" => {
                    if let Some(Object::Name(n)) = ops.last() {
                        let n = n.to_vec();
                        self.use_name(res, b"Pattern", &n);
                        if let Some((_, Some(p))) = resource(m, res, b"Pattern", &n) {
                            if m.stream(p).is_some() {
                                self.form(m, pdf, p, None, IDENTITY, false, visiting, depth + 1);
                            }
                        }
                    }
                }
                b"sh" => {
                    if let Some(n) = name_at(&ops, 0) {
                        self.use_name(res, b"Shading", &n);
                    }
                }
                b"BDC" | b"DP" => {
                    if let Some(n) = name_at(&ops, 1) {
                        self.use_name(res, b"Properties", &n);
                    }
                }
                b"BI" => {
                    // Inline images may name colour spaces: all are kept.
                    if let Some(r) = res {
                        self.used.entry((r, b"ColorSpace")).or_default();
                        self.tainted_category(r, b"ColorSpace");
                    }
                }
                b"Do" => {
                    let Some(n) = name_at(&ops, 0) else { continue };
                    self.use_name(res, b"XObject", &n);
                    let Some((ck, Some(x))) = resource(m, res, b"XObject", &n) else { continue };
                    let Some(xs) = m.stream(x) else { continue };
                    match xs.dict.name(b"Subtype") {
                        Some(b"Image") => {
                            if !known {
                                self.unknown_images.insert(x);
                                continue;
                            }
                            self.image_entries.entry(x).or_default().insert((ck, n.clone()));
                            let w = xs.dict.get(b"Width").and_then(Obj::as_f64).unwrap_or(0.0);
                            let h = xs.dict.get(b"Height").and_then(Obj::as_f64).unwrap_or(0.0);
                            let sx = (ctm[0].hypot(ctm[1]) / 72.0).max(1e-9);
                            let sy = (ctm[2].hypot(ctm[3]) / 72.0).max(1e-9);
                            let e = self.ppi.entry(x).or_insert((f64::INFINITY, f64::INFINITY));
                            e.0 = e.0.min(w / sx);
                            e.1 = e.1.min(h / sy);
                        }
                        Some(b"Form") => self.form(m, pdf, x, res, ctm, known, visiting, depth + 1),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn tainted_category(&mut self, r: ResKey, c: &'static [u8]) {
        // Marked by an entry holding the empty name: every name counts.
        self.used.entry((r, c)).or_default().insert(Vec::new());
    }

    /// Images whose every use is a page placement scanned here.
    pub(crate) fn placed_images(&self, m: &Model) -> FxHashMap<u32, (f64, f64)> {
        let counts = m.ref_counts();
        let mut out = FxHashMap::default();
        for (&img, entries) in &self.image_entries {
            if self.unknown_images.contains(&img) {
                continue;
            }
            if counts.get(&img).copied().unwrap_or(0) != entries.len() {
                continue;
            }
            if let Some(&p) = self.ppi.get(&img) {
                out.insert(img, p);
            }
        }
        out
    }
}

/// Drop the resources no content uses; how many went.
fn prune_resources(m: &mut Model, s: &Scan) -> usize {
    let counts = m.ref_counts();
    // A resource dictionary is known when every reference to it comes from
    // the /Resources of an owner that was scanned.
    let known = |r: &ResKey| -> bool {
        if s.tainted.contains(r) {
            return false;
        }
        match r {
            ResKey::Obj(n) => s.owners.get(r).is_some_and(|o| o.len() == counts.get(n).copied().unwrap_or(0)),
            ResKey::In(_) => true,
        }
    };
    // Category dictionaries shared by several resource dictionaries: the
    // union of what they use, all of them known.
    let mut users: FxHashMap<CatKey, Vec<ResKey>> = FxHashMap::default();
    for r in s.owners.keys() {
        for c in CATEGORIES {
            if let Some(ck) = cat_key(m, *r, c) {
                users.entry(ck).or_default().push(*r);
            }
        }
    }
    let mut removed = 0;
    for (ck, rs) in users {
        if !rs.iter().all(known) {
            continue;
        }
        if let CatKey::Obj(n) = ck {
            if counts.get(&n).copied().unwrap_or(0) != rs.len() {
                continue;
            }
        }
        let category = match ck {
            CatKey::In(_, c) => c,
            CatKey::Obj(_) => {
                // The category this dictionary is under.
                let Some(c) = CATEGORIES.iter().find(|c| cat_key(m, rs[0], c) == Some(ck)) else { continue };
                c
            }
        };
        let mut used: FxHashSet<Vec<u8>> = FxHashSet::default();
        for r in &rs {
            if let Some(u) = s.used.get(&(*r, category)) {
                used.extend(u.iter().cloned());
            }
        }
        if used.contains(&Vec::new()) {
            continue;
        }
        let keep_default = category == b"ColorSpace";
        let dict: Option<&mut Dict> = match ck {
            CatKey::Obj(n) => m.dict_mut(n),
            CatKey::In(r, c) => {
                let owner_dict = match r {
                    ResKey::Obj(n) => m.dict_mut(n),
                    ResKey::In(o) => match m.dict_mut(o).and_then(|d| d.get_mut(b"Resources")) {
                        Some(Obj::Dict(d)) => Some(d),
                        _ => None,
                    },
                };
                match owner_dict.and_then(|d| d.get_mut(c)) {
                    Some(Obj::Dict(d)) => Some(d),
                    _ => None,
                }
            }
        };
        if let Some(d) = dict {
            let before = d.0.len();
            d.0.retain(|(k, _)| used.contains(k) || (keep_default && k.starts_with(b"Default")));
            removed += before - d.0.len();
        }
    }
    removed
}

// ------------------------------------------------------------------ images

/// Image classes of [`ImageOptions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Color,
    Gray,
    Mono,
}

const LOSSLESS: [&[u8]; 10] =
    [b"FlateDecode", b"Fl", b"LZWDecode", b"LZW", b"RunLengthDecode", b"RL", b"ASCII85Decode", b"A85", b"ASCIIHexDecode", b"AHx"];

/// Components of an image's colour space; `None` for one that cannot be
/// resampled (Indexed, unknown).
fn components(m: &Model, cs: Option<&Obj>) -> Option<usize> {
    let cs = m.resolve(cs?)?;
    match cs {
        Obj::Name(n) => match &n[..] {
            b"DeviceGray" | b"CalGray" | b"G" => Some(1),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(3),
            b"DeviceCMYK" | b"CMYK" => Some(4),
            _ => None,
        },
        Obj::Array(a) => match a.first()?.as_name()? {
            b"ICCBased" => m.stream(a.get(1)?.as_ref()?)?.dict.get(b"N")?.as_i64().map(|n| n as usize),
            b"CalGray" | b"Separation" => Some(1),
            b"CalRGB" | b"Lab" => Some(3),
            b"DeviceN" => match m.resolve(a.get(1)?)? {
                Obj::Array(names) => Some(names.len()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// Image `n` as samples, if it can be resampled: class, components, bits.
fn image_kind(m: &Model, n: u32) -> Result<(Class, usize, usize), String> {
    let s = m.stream(n).ok_or("not a stream")?;
    let d = &s.dict;
    if d.get(b"Mask").is_some_and(|o| matches!(m.resolve(o), Some(Obj::Array(_)))) {
        return Err("colour-key masked".into());
    }
    if let Some(f) = s.filters().iter().find(|f| !LOSSLESS.contains(&&f[..])) {
        if f == b"DCTDecode" || f == b"DCT" {
            return Err("JPEG data (re-encoded only with lossy recompression)".into());
        }
        return Err(format!("{} data (no encoder for it)", String::from_utf8_lossy(f)));
    }
    let mask = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
    let bpc = if mask { 1 } else { d.get(b"BitsPerComponent").and_then(Obj::as_i64).unwrap_or(8) as usize };
    if mask {
        return Ok((Class::Mono, 1, 1));
    }
    let c = components(m, d.get(b"ColorSpace")).ok_or("its colour space cannot be resampled")?;
    match (bpc, c) {
        (1, 1) => Ok((Class::Mono, 1, 1)),
        (8, 1) => Ok((Class::Gray, 1, 8)),
        (8, n) => Ok((Class::Color, n, 8)),
        _ => Err(format!("{bpc} bits per component")),
    }
}

/// Unpacked 8-bit samples of a 1-bit image (0 or 255).
fn unpack_bits(data: &[u8], w: usize, h: usize) -> Vec<u8> {
    let row = w.div_ceil(8);
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let b = data.get(y * row + x / 8).copied().unwrap_or(0);
            out.push(if b & (0x80 >> (x % 8)) != 0 { 255 } else { 0 });
        }
    }
    out
}

fn pack_bits(data: &[u8], w: usize, h: usize) -> Vec<u8> {
    let row = w.div_ceil(8);
    let mut out = vec![0u8; row * h];
    for y in 0..h {
        for x in 0..w {
            if data[y * w + x] >= 128 {
                out[y * row + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

/// Weights of each new sample: (first source index, weights).
fn weights(src: usize, dst: usize, method: Resample) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|i| {
            let (lo, hi, w): (isize, isize, Vec<f32>) = match method {
                Resample::Average => {
                    let a = i as f64 * scale;
                    let b = (i + 1) as f64 * scale;
                    let lo = a.floor() as isize;
                    let hi = (b.ceil() as isize).min(src as isize) - 1;
                    let w = (lo..=hi).map(|j| ((j + 1) as f64).min(b) - (j as f64).max(a)).map(|x| x.max(0.0) as f32).collect();
                    (lo, hi, w)
                }
                Resample::Bicubic => {
                    let support = 2.0 * scale.max(1.0);
                    let center = (i as f64 + 0.5) * scale - 0.5;
                    let lo = (center - support).ceil() as isize;
                    let hi = (center + support).floor() as isize;
                    let w = (lo..=hi).map(|j| cubic((j as f64 - center) / scale.max(1.0)) as f32).collect();
                    (lo, hi, w)
                }
            };
            // Clamp to the image, folding weights outside onto the edge.
            let mut folded = vec![0f32; src];
            let mut first = usize::MAX;
            let mut last = 0usize;
            for (k, j) in (lo..=hi).enumerate() {
                let jj = j.clamp(0, src as isize - 1) as usize;
                folded[jj] += w[k];
                first = first.min(jj);
                last = last.max(jj);
            }
            if first == usize::MAX {
                return (0, vec![1.0]);
            }
            let mut ws: Vec<f32> = folded[first..=last].to_vec();
            let sum: f32 = ws.iter().sum();
            if sum.abs() > 1e-6 {
                ws.iter_mut().for_each(|x| *x /= sum);
            }
            (first, ws)
        })
        .collect()
}

fn cubic(x: f64) -> f64 {
    // Catmull-Rom (Keys, a = -0.5).
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// `src` (w x h, `c` interleaved 8-bit components) resampled to nw x nh.
pub(crate) fn resample(src: &[u8], w: usize, h: usize, c: usize, nw: usize, nh: usize, method: Resample) -> Vec<u8> {
    let wx = weights(w, nw, method);
    let wy = weights(h, nh, method);
    // Horizontal pass into floats.
    let mut tmp = vec![0f32; nw * h * c];
    for y in 0..h {
        let row = &src[y * w * c..(y + 1) * w * c];
        for (x, (first, ws)) in wx.iter().enumerate() {
            for ch in 0..c {
                let mut acc = 0f32;
                for (k, wt) in ws.iter().enumerate() {
                    acc += wt * row[(first + k) * c + ch] as f32;
                }
                tmp[(y * nw + x) * c + ch] = acc;
            }
        }
    }
    let mut out = vec![0u8; nw * nh * c];
    for (y, (first, ws)) in wy.iter().enumerate() {
        for x in 0..nw {
            for ch in 0..c {
                let mut acc = 0f32;
                for (k, wt) in ws.iter().enumerate() {
                    acc += wt * tmp[((first + k) * nw + x) * c + ch];
                }
                out[(y * nw + x) * c + ch] = acc.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Rows of `bpp`-byte pixels filtered with the PNG filter that suits each
/// row best (sum of absolute values), each row prefixed by its type.
pub(crate) fn png_predict(data: &[u8], row_bytes: usize, bpp: usize) -> Vec<u8> {
    let rows = data.len() / row_bytes.max(1);
    let mut out = Vec::with_capacity(data.len() + rows);
    let zero = vec![0u8; row_bytes];
    let mut cand = vec![vec![0u8; row_bytes]; 5];
    for r in 0..rows {
        let cur = &data[r * row_bytes..(r + 1) * row_bytes];
        let prev = if r == 0 { &zero[..] } else { &data[(r - 1) * row_bytes..r * row_bytes] };
        for i in 0..row_bytes {
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            cand[0][i] = cur[i];
            cand[1][i] = cur[i].wrapping_sub(a);
            cand[2][i] = cur[i].wrapping_sub(b);
            cand[3][i] = cur[i].wrapping_sub(((a as u16 + b as u16) / 2) as u8);
            let p = a as i16 + b as i16 - c as i16;
            let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
            let pred = if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            };
            cand[4][i] = cur[i].wrapping_sub(pred);
        }
        let best = (0..5).min_by_key(|&k| cand[k].iter().map(|&v| (v as i8).unsigned_abs() as u64).sum::<u64>()).unwrap_or(0);
        out.push(best as u8);
        out.extend_from_slice(&cand[best]);
    }
    out
}

/// The data and filter of a re-encoded image.
struct Encoded {
    data: Vec<u8>,
    filter: &'static str,
    parms: Option<Dict>,
    /// How, for the report ("Flate", "JPEG q75", "CCITT G4").
    how: String,
}

/// Samples (w x h, `c` components of `bits` 8 or 1) Flate-compressed, with
/// PNG predictors for 8 bits.
fn flate_encoded(samples: &[u8], w: usize, c: usize, bits: usize) -> Encoded {
    if bits == 8 {
        let predicted = png_predict(samples, w * c, c);
        let mut p = Dict::default();
        p.set(b"Predictor", Obj::Int(15));
        p.set(b"Colors", Obj::Int(c as i64));
        p.set(b"BitsPerComponent", Obj::Int(8));
        p.set(b"Columns", Obj::Int(w as i64));
        Encoded { data: model::deflate_level(&predicted, 9), filter: "FlateDecode", parms: Some(p), how: "Flate".into() }
    } else {
        Encoded { data: model::deflate_level(samples, 9), filter: "FlateDecode", parms: None, how: "Flate".into() }
    }
}

/// 1-bit samples (rows padded to bytes) as CCITT Group 4: the sample
/// values are kept (a 0 bit is coded black, `/BlackIs1 false`).
fn ccitt_encoded(samples: &[u8], w: usize, h: usize) -> Encoded {
    let data = crate::ccitt_enc::encode_g4_packed(samples, w, h, false);
    let mut p = Dict::default();
    p.set(b"K", Obj::Int(-1));
    p.set(b"Columns", Obj::Int(w as i64));
    p.set(b"Rows", Obj::Int(h as i64));
    Encoded { data, filter: "CCITTFaxDecode", parms: Some(p), how: "CCITT G4".into() }
}

fn jpeg_encoded(samples: &[u8], w: usize, h: usize, c: usize, quality: u8) -> Option<Encoded> {
    let color = match c {
        1 => crate::JpegColor::Gray,
        3 => crate::JpegColor::Rgb,
        _ => return None,
    };
    let opts = crate::JpegOptions { quality, subsampling: crate::Subsampling::S420, dpi: None };
    let data = crate::encode_jpeg(samples, w as u32, h as u32, color, &opts).ok()?;
    Some(Encoded { data, filter: "DCTDecode", parms: None, how: format!("JPEG q{quality}") })
}

/// Replace image `n`'s data with `e` (now `w x h`).
fn apply_encoded(m: &mut Model, n: u32, e: Encoded, w: usize, h: usize) {
    let Some(Item::Stream(s)) = m.get_mut(n) else { return };
    s.data = e.data;
    s.dict.set(b"Width", Obj::Int(w as i64));
    s.dict.set(b"Height", Obj::Int(h as i64));
    s.dict.set(b"Filter", Obj::name(e.filter));
    s.dict.remove(b"DecodeParms");
    s.dict.remove(b"DL");
    if let Some(p) = e.parms {
        s.dict.set(b"DecodeParms", Obj::Dict(p));
    }
}

/// Whether image `n` has only DCT data (a JPEG).
fn is_jpeg(m: &Model, n: u32) -> bool {
    m.stream(n).is_some_and(|s| matches!(&s.filters()[..], [f] if f == b"DCTDecode" || f == b"DCT"))
}

/// Whether the colour space of an image is gray or RGB (device,
/// calibrated or ICC based): what lossy recompression may change.
fn gray_or_rgb(m: &Model, cs: Option<&Obj>) -> bool {
    let Some(cs) = cs.and_then(|o| m.resolve(o)) else { return false };
    match cs {
        Obj::Name(n) => matches!(&n[..], b"DeviceGray" | b"DeviceRGB" | b"CalGray" | b"CalRGB" | b"G" | b"RGB"),
        Obj::Array(a) => match a.first().and_then(Obj::as_name) {
            Some(b"CalGray" | b"CalRGB") => true,
            Some(b"ICCBased") => components(m, Some(cs)).is_some_and(|n| n == 1 || n == 3),
            _ => false,
        },
        _ => false,
    }
}

/// A JPEG image `n` as samples for lossy recompression: class,
/// components, the quality its tables imply.
fn jpeg_kind(m: &Model, n: u32) -> Result<(Class, usize, u8), String> {
    let s = m.stream(n).ok_or("not a stream")?;
    if !gray_or_rgb(m, s.dict.get(b"ColorSpace")) {
        return Err("a JPEG image in a colour space other than gray or RGB".into());
    }
    if s.dict.get(b"Mask").is_some_and(|o| matches!(m.resolve(o), Some(Obj::Array(_)))) {
        return Err("colour-key masked".into());
    }
    let q = crate::jpeg_quality(&s.data).ok_or("a JPEG image whose quality cannot be told")?;
    match components(m, s.dict.get(b"ColorSpace")) {
        Some(1) => Ok((Class::Gray, 1, q)),
        Some(3) => Ok((Class::Color, 3, q)),
        _ => Err("a JPEG image with an unusual number of components".into()),
    }
}

fn images(m: &mut Model, pdf: &Pdf, scan: &Scan, o: &ImageOptions, r: &mut OptimizeReport) {
    let placed = scan.placed_images(m);
    let all: Vec<u32> = (0..m.objects.len() as u32).filter(|&n| m.stream(n).is_some_and(|s| s.dict.name(b"Subtype") == Some(b"Image"))).collect();
    // Images that are the soft mask or stencil mask of another: their
    // samples are alpha (never re-encoded lossily).
    let mut masks: FxHashSet<u32> = FxHashSet::default();
    for &n in &all {
        if let Some(d) = m.dict(n) {
            for k in [&b"SMask"[..], b"Mask"] {
                if let Some(x) = d.get(k).and_then(Obj::as_ref) {
                    masks.insert(x);
                }
            }
        }
    }
    let lossy = o.jpeg_quality.map(|q| q.clamp(1, 100));
    for n in all {
        let jpeg = lossy.is_some() && is_jpeg(m, n);
        let kind: Result<(Class, usize, usize), String> = if jpeg {
            match jpeg_kind(m, n) {
                Ok((class, c, _)) => Ok((class, c, 8)),
                Err(e) => Err(e),
            }
        } else {
            image_kind(m, n)
        };
        let settings = match &kind {
            Ok((Class::Color, ..)) => o.color,
            Ok((Class::Gray, ..)) => o.gray,
            Ok((Class::Mono, ..)) => o.mono,
            Err(_) => None,
        };
        let wants_lossy = lossy.is_some() && matches!(kind, Ok((Class::Color | Class::Gray, 1 | 3, 8))) && !masks.contains(&n);
        let wants_ccitt = o.mono_ccitt && matches!(kind, Ok((Class::Mono, ..)));
        if settings.is_none() && !o.recompress && !wants_lossy && !wants_ccitt {
            continue;
        }
        let (class, c, bits) = match kind {
            Ok(k) => k,
            Err(why) => {
                let any = o.color.is_some() || o.gray.is_some() || o.mono.is_some() || lossy.is_some();
                if any {
                    r.images_skipped.push(format!("image {n}: {why}"));
                }
                continue;
            }
        };
        let d = &m.stream(n).unwrap().dict;
        let w = d.get(b"Width").and_then(Obj::as_i64).unwrap_or(0).max(0) as usize;
        let h = d.get(b"Height").and_then(Obj::as_i64).unwrap_or(0).max(0) as usize;
        if w == 0 || h == 0 {
            continue;
        }
        let decoded = if jpeg { m.decoded_jpeg(pdf, n, w as u32, h as u32, c as u8) } else { m.decoded(pdf, n) };
        let Some(data) = decoded else {
            r.images_skipped.push(format!("image {n}: its data does not decode"));
            continue;
        };
        let row = if bits == 1 { w.div_ceil(8) } else { w * c };
        if data.len() < row * h {
            r.images_skipped.push(format!("image {n}: its data is short"));
            continue;
        }
        let old_size = m.stream(n).unwrap().data.len();
        let mut target: Option<(usize, usize, Resample)> = None;
        if let Some(ds) = settings {
            match placed.get(&n) {
                Some(&(px, py)) if px.is_finite() && py.is_finite() => {
                    let ppi = px.min(py);
                    if ppi > f64::from(ds.above_ppi) {
                        let f = f64::from(ds.target_ppi) / ppi;
                        let nw = ((w as f64 * f).round() as usize).max(1);
                        let nh = ((h as f64 * f).round() as usize).max(1);
                        if nw < w && nh < h {
                            target = Some((nw, nh, ds.method));
                        }
                    }
                }
                _ => r.images_skipped.push(format!("image {n}: not only placed on pages (resolution unknown)")),
            }
        }
        let _ = class;
        let (samples, nw, nh): (Vec<u8>, usize, usize) = match target {
            Some((nw, nh, method)) => {
                let unpacked: Vec<u8> = if bits == 1 { unpack_bits(&data, w, h) } else { data[..w * h * c].to_vec() };
                let out = resample(&unpacked, w, h, c, nw, nh, method);
                (if bits == 1 { pack_bits(&out, nw, nh) } else { out }, nw, nh)
            }
            None => (data[..row * h].to_vec(), w, h),
        };
        let downsampled = target.is_some();
        // The candidates; the smallest is kept.
        let mut cands: Vec<Encoded> = Vec::new();
        if !jpeg || downsampled {
            if downsampled || o.recompress {
                cands.push(flate_encoded(&samples, nw, c, bits));
            }
        }
        if wants_lossy {
            // An existing JPEG is never made better than its tables say.
            let q = match (jpeg, m.stream(n).and_then(|s| crate::jpeg_quality(&s.data))) {
                (true, Some(q0)) => lossy.unwrap_or(75).min(q0),
                _ => lossy.unwrap_or(75),
            };
            if let Some(e) = jpeg_encoded(&samples, nw, nh, c, q) {
                cands.push(e);
            }
        }
        if wants_ccitt && bits == 1 {
            cands.push(ccitt_encoded(&samples, nw, nh));
        }
        let Some(best) = cands.into_iter().min_by_key(|e| e.data.len()) else { continue };
        // Without resampling, a change must make the image smaller (an
        // existing JPEG by a tenth at least: re-encoding costs quality).
        let limit = if jpeg { old_size - old_size / 10 } else { old_size };
        if !downsampled && best.data.len() >= limit {
            continue;
        }
        let lossy_now = best.filter == "DCTDecode";
        r.image_changes.push(ImageChange { object: n, old: (w as u32, h as u32, old_size as u64), new: (nw as u32, nh as u32, best.data.len() as u64), how: best.how.clone() });
        apply_encoded(m, n, best, nw, nh);
        if downsampled {
            r.images_downsampled += 1;
        }
        if lossy_now {
            r.images_lossy += 1;
        } else if !downsampled {
            r.images_recompressed += 1;
        }
    }
}

// ----------------------------------------------------------- compression

fn recompress(m: &mut Model, o: &OptimizeOptions) -> usize {
    let mut n = 0;
    for item in m.objects.iter_mut().flatten() {
        let Item::Stream(s) = item else { continue };
        let f = s.filters();
        if s.dict.name(b"Type") == Some(b"Metadata") || s.dict.name(b"Subtype") == Some(b"XML") {
            continue;
        }
        if f.is_empty() && o.compress_uncompressed && s.data.len() >= 32 {
            let z = model::deflate_level(&s.data, 9);
            if z.len() < s.data.len() {
                s.data = z;
                s.dict.set(b"Filter", Obj::name("FlateDecode"));
                n += 1;
            }
        } else if (f == [b"FlateDecode".to_vec()] || f == [b"Fl".to_vec()]) && o.recompress_flate {
            if let Some(raw) = model::inflate(&s.data) {
                let z = model::deflate_level(&raw, 9);
                if z.len() < s.data.len() {
                    s.data = z;
                    n += 1;
                }
            }
        }
    }
    n
}

// ------------------------------------------------------------- duplicates

fn mergeable(d: &Dict) -> bool {
    const OWN: &[&[u8]] = &[
        b"Parent", b"P", b"Kids", b"FT", b"T", b"IRT", b"Popup", b"StructParent", b"StructParents", b"Pg", b"Rect", b"First", b"Last",
        b"Next", b"Prev",
    ];
    const TYPES: &[&[u8]] = &[
        b"Annot", b"OCG", b"OCMD", b"Page", b"Pages", b"Catalog", b"StructElem", b"StructTreeRoot", b"Sig", b"Outlines", b"Bead",
        b"Thread", b"ObjStm", b"XRef",
    ];
    !OWN.iter().any(|k| d.contains(k)) && !d.name(b"Type").is_some_and(|t| TYPES.contains(&t))
}

fn canonical(buf: &mut Vec<u8>, o: &Obj) {
    match o {
        Obj::Dict(d) => canonical_dict(buf, d),
        Obj::Array(a) => {
            buf.push(b'[');
            for v in a {
                canonical(buf, v);
                buf.push(b' ');
            }
            buf.push(b']');
        }
        o => model::ser(buf, o),
    }
}

fn canonical_dict(buf: &mut Vec<u8>, d: &Dict) {
    let mut e: Vec<&(Vec<u8>, Obj)> = d.0.iter().collect();
    e.sort_by(|a, b| a.0.cmp(&b.0));
    buf.extend_from_slice(b"<<");
    for (k, v) in e {
        crate::writer::name(buf, k);
        buf.push(b' ');
        canonical(buf, v);
        buf.push(b' ');
    }
    buf.extend_from_slice(b">>");
}

/// Merge objects that are the same; how many went.
fn merge_duplicates(m: &mut Model) -> usize {
    let mut total = 0;
    for _round in 0..8 {
        let mut seen: FxHashMap<Vec<u8>, u32> = FxHashMap::default();
        let mut map: FxHashMap<u32, u32> = FxHashMap::default();
        for (n, item) in m.objects.iter().enumerate() {
            let n = n as u32;
            if n == m.root || Some(n) == m.info {
                continue;
            }
            let Some(item) = item else { continue };
            let mut key = Vec::new();
            match item {
                Item::Stream(s) => {
                    if !mergeable(&s.dict) {
                        continue;
                    }
                    key.push(b'S');
                    canonical_dict(&mut key, &s.dict);
                    key.extend_from_slice(&(s.data.len() as u64).to_le_bytes());
                    key.extend_from_slice(&s.data);
                }
                Item::Obj(Obj::Dict(d)) => {
                    if !mergeable(d) {
                        continue;
                    }
                    key.push(b'D');
                    canonical_dict(&mut key, d);
                }
                Item::Obj(o @ Obj::Array(_)) => {
                    key.push(b'A');
                    canonical(&mut key, o);
                }
                _ => continue,
            }
            match seen.get(&key) {
                Some(&first) => {
                    map.insert(n, first);
                }
                None => {
                    seen.insert(key, n);
                }
            }
        }
        if map.is_empty() {
            break;
        }
        total += map.len();
        m.redirect(&map);
        for n in map.keys() {
            m.objects[*n as usize] = None;
        }
    }
    total
}

// ---------------------------------------------------------------- removal

fn strip(m: &mut Model, o: &OptimizeOptions, r: &mut OptimizeReport) {
    let pages: FxHashSet<u32> = m.pages().into_iter().collect();
    let (mut thumbs, mut pieces, mut metas, mut scripts) = (0, 0, 0, 0);
    for (n, item) in m.objects.iter_mut().enumerate() {
        let Some(item) = item else { continue };
        let is_xobject = item.dict().is_some_and(|d| matches!(d.name(b"Subtype"), Some(b"Image" | b"Form")) && matches!(item, Item::Stream(_)));
        let Some(d) = item.dict_mut() else { continue };
        if o.remove_thumbnails && pages.contains(&(n as u32)) && d.remove(b"Thumb").is_some() {
            thumbs += 1;
        }
        if o.remove_piece_info && d.remove(b"PieceInfo").is_some() {
            pieces += 1;
        }
        if o.remove_xobject_metadata && is_xobject && d.remove(b"Metadata").is_some() {
            metas += 1;
        }
        if o.remove_javascript {
            if d.remove(b"AA").is_some() {
                scripts += 1;
            }
            for key in [&b"A"[..], b"OpenAction"] {
                if d.get(key).is_some_and(|a| matches!(a, Obj::Dict(ad) if ad.name(b"S") == Some(b"JavaScript"))) {
                    d.remove(key);
                    scripts += 1;
                }
            }
        }
    }
    if o.remove_javascript {
        // Actions that are objects of their own.
        let js: FxHashSet<u32> = (0..m.objects.len() as u32).filter(|&n| m.dict(n).is_some_and(|d| d.name(b"S") == Some(b"JavaScript"))).collect();
        for item in m.objects.iter_mut().flatten() {
            if let Some(d) = item.dict_mut() {
                for key in [&b"A"[..], b"OpenAction", b"Next"] {
                    if d.get(key).and_then(Obj::as_ref).is_some_and(|x| js.contains(&x)) {
                        d.remove(key);
                        scripts += 1;
                    }
                }
            }
        }
        let names = m.catalog().and_then(|c| c.get(b"Names")).cloned();
        let removed = match names {
            Some(Obj::Ref(nn)) => m.dict_mut(nn).and_then(|d| d.remove(b"JavaScript")).is_some(),
            Some(Obj::Dict(_)) => match m.catalog_mut().and_then(|c| c.get_mut(b"Names")) {
                Some(Obj::Dict(d)) => d.remove(b"JavaScript").is_some(),
                _ => false,
            },
            _ => false,
        };
        if removed {
            scripts += 1;
        }
    }
    if o.remove_empty_structure {
        let empty = m.catalog().and_then(|c| c.get(b"StructTreeRoot")).and_then(|s| m.resolve_dict(s)).is_some_and(|s| match s.get(b"K") {
            None | Some(Obj::Null) => true,
            Some(Obj::Array(a)) => a.is_empty(),
            _ => false,
        });
        if empty {
            m.catalog_mut().map(|c| c.remove(b"StructTreeRoot"));
            r.removed.push("an empty structure tree".into());
        }
    }
    for (count, what) in [(thumbs, "thumbnails"), (pieces, "PieceInfo dictionaries"), (metas, "XObject metadata streams"), (scripts, "scripts")] {
        if count > 0 {
            r.removed.push(format!("{count} {what}"));
        }
    }
}

/// Every name a destination is reached by.
fn used_destination_names(m: &Model) -> FxHashSet<Vec<u8>> {
    let mut used = FxHashSet::default();
    let mut add = |o: &Obj| match o {
        Obj::Name(n) | Obj::Str(n) => {
            used.insert(n.clone());
        }
        _ => {}
    };
    let mut visit = |d: &Dict| {
        if let Some(v) = d.get(b"Dest") {
            add(v);
        }
        if matches!(d.name(b"S"), Some(b"GoTo")) {
            if let Some(v) = d.get(b"D") {
                add(v);
            }
        }
    };
    fn walk(o: &Obj, visit: &mut dyn FnMut(&Dict)) {
        match o {
            Obj::Dict(d) => {
                visit(d);
                d.0.iter().for_each(|(_, v)| walk(v, visit));
            }
            Obj::Array(a) => a.iter().for_each(|v| walk(v, visit)),
            _ => {}
        }
    }
    for item in m.objects.iter().flatten() {
        match item {
            Item::Obj(o) => walk(o, &mut visit),
            Item::Stream(s) => walk(&Obj::Dict(s.dict.clone()), &mut visit),
        }
    }
    used
}

fn name_tree_pairs(m: &Model, node: &Dict, out: &mut Vec<(Vec<u8>, Obj)>, depth: u32) {
    name_tree_pairs_in(m, node, out, depth, &mut crate::source::TreeVisit::new());
}

/// [`name_tree_pairs`], each node object once.
fn name_tree_pairs_in(m: &Model, node: &Dict, out: &mut Vec<(Vec<u8>, Obj)>, depth: u32, visit: &mut crate::source::TreeVisit) {
    if depth > 32 {
        return;
    }
    if let Some(Obj::Array(a)) = node.get(b"Names").and_then(|o| m.resolve(o)) {
        for pair in a.chunks(2) {
            if let [Obj::Str(k), v] = pair {
                out.push((k.clone(), v.clone()));
            } else if let [k, v] = pair {
                if let Some(Obj::Str(k)) = m.resolve(k) {
                    out.push((k.clone(), v.clone()));
                }
            }
        }
    }
    if let Some(Obj::Array(kids)) = node.get(b"Kids").and_then(|o| m.resolve(o)) {
        for k in kids {
            if !visit.enter_num(match k { Obj::Ref(n) => Some(*n), _ => None }) {
                continue;
            }
            if let Some(kd) = m.resolve_dict(k) {
                name_tree_pairs_in(m, &kd.clone(), out, depth + 1, visit);
            }
        }
    }
}

fn remove_unused_destinations(m: &mut Model) -> usize {
    let used = used_destination_names(m);
    let mut removed = 0;
    // The /Dests name tree: rebuilt as one node with the names in use.
    let names_obj = m.catalog().and_then(|c| c.get(b"Names")).cloned();
    let tree = names_obj.as_ref().and_then(|n| m.resolve_dict(n)).and_then(|n| n.get(b"Dests")).cloned();
    if let Some(t) = tree {
        if let Some(td) = m.resolve_dict(&t).cloned() {
            let mut pairs = Vec::new();
            name_tree_pairs(m, &td, &mut pairs, 0);
            let before = pairs.len();
            pairs.retain(|(k, _)| used.contains(k));
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            pairs.dedup_by(|a, b| a.0 == b.0);
            removed += before - pairs.len();
            if removed > 0 {
                let mut node = Dict::default();
                node.set(b"Names", Obj::Array(pairs.into_iter().flat_map(|(k, v)| [Obj::Str(k), v]).collect()));
                let num = m.add(Item::Obj(Obj::Dict(node)));
                let set = |d: &mut Dict| d.set(b"Dests", Obj::Ref(num));
                match names_obj {
                    Some(Obj::Ref(n)) => {
                        if let Some(d) = m.dict_mut(n) {
                            set(d);
                        }
                    }
                    _ => {
                        if let Some(Obj::Dict(d)) = m.catalog_mut().and_then(|c| c.get_mut(b"Names")) {
                            set(d);
                        }
                    }
                }
            }
        }
    }
    // The PDF 1.1 /Dests dictionary.
    let dests = m.catalog().and_then(|c| c.get(b"Dests")).cloned();
    let d: Option<&mut Dict> = match dests {
        Some(Obj::Ref(n)) => m.dict_mut(n),
        Some(Obj::Dict(_)) => match m.catalog_mut().and_then(|c| c.get_mut(b"Dests")) {
            Some(Obj::Dict(d)) => Some(d),
            _ => None,
        },
        _ => None,
    };
    if let Some(d) = d {
        let before = d.0.len();
        d.0.retain(|(k, _)| used.contains(k));
        removed += before - d.0.len();
    }
    removed
}

/// Objects in the order the pages first need them (for object streams).
pub(crate) fn page_order(m: &Model) -> Vec<u32> {
    let mut order = Vec::new();
    let mut seen = FxHashSet::default();
    let pages = m.pages();
    let page_set: FxHashSet<u32> = pages.iter().copied().collect();
    let mut stack = Vec::new();
    let mut refs = Vec::new();
    for p in pages {
        stack.push(p);
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            order.push(n);
            let Some(item) = m.get(n) else { continue };
            refs.clear();
            match item.dict() {
                Some(d) => {
                    for (k, v) in &d.0 {
                        if k != b"Parent" {
                            v.refs(&mut refs);
                        }
                    }
                }
                None => item.refs(&mut refs),
            }
            for r in refs.iter().rev() {
                if !(page_set.contains(r) && *r != n) && !seen.contains(r) {
                    stack.push(*r);
                }
            }
        }
    }
    order
}

// ------------------------------------------------------------ the pipeline

/// Run the steps of `o` on `m` (`pdf`: the file it was loaded from).
pub(crate) fn run_steps(m: &mut Model, pdf: &Pdf, o: &OptimizeOptions) -> OptimizeReport {
    let mut r = OptimizeReport::default();
    strip(m, o, &mut r);
    if o.remove_unused_destinations {
        r.destinations_removed = remove_unused_destinations(m);
    }
    let needs_scan = o.remove_unused_resources || o.images.color.is_some() || o.images.gray.is_some() || o.images.mono.is_some();
    if needs_scan {
        let s = scan(m, pdf);
        if o.remove_unused_resources {
            r.resources_removed = prune_resources(m, &s);
        }
        if o.images.color.is_some() || o.images.gray.is_some() || o.images.mono.is_some() || o.images.recompress || o.images.jpeg_quality.is_some() || o.images.mono_ccitt {
            images(m, pdf, &s, &o.images, &mut r);
        }
    } else if o.images.recompress || o.images.jpeg_quality.is_some() || o.images.mono_ccitt {
        images(m, pdf, &Scan::default(), &o.images, &mut r);
    }
    if o.subset_fonts {
        // Objects nothing reaches would count as references.
        r.objects_dropped += m.collect_garbage();
        let (done, skipped) = subset::subset_fonts(m, pdf);
        r.fonts_subset = done;
        r.fonts_not_subset = skipped;
    }
    r.objects_dropped += m.collect_garbage();
    if o.merge_duplicates {
        r.duplicates_merged = merge_duplicates(m);
    }
    r.streams_recompressed = recompress(m, o);
    r.objects_dropped += m.collect_garbage();
    r
}

/// The file `bytes` (written by the writer, not encrypted) processed as
/// `output` says: optimized, linearized, encrypted with `enc`.
pub(crate) fn finish(bytes: Vec<u8>, output: &Output, enc: Option<Arc<Encryptor>>, classic: bool) -> Result<(Vec<u8>, Option<OptimizeReport>), String> {
    let pdf = Pdf::new(bytes).map_err(|_| "the written file could not be read back".to_owned())?;
    let mut m = model::load(&pdf);
    let report = output.optimize.as_ref().map(|o| run_steps(&mut m, &pdf, o));
    let object_streams = !classic && output.optimize.as_ref().is_none_or(|o| o.object_streams);
    let data = if output.linearize {
        crate::linearize::write_checked(&m, enc)?
    } else {
        let wo = model::WriteOptions { object_streams, enc, order: page_order(&m), level: 9 };
        model::write(&m, &wo)
    };
    let report = report.map(|mut r| {
        r.after = audit_model(&m, data.len() as u64);
        r
    });
    Ok((data, report))
}

/// `doc` made smaller as `settings` says, written into `out` (encrypted,
/// linearized as `output` says; its `optimize` is replaced by `settings`).
pub fn optimize(
    doc: Doc,
    out: &Path,
    opts: &Options,
    settings: &OptimizeOptions,
    output: &Output,
    progress: &Progress,
) -> Result<(Outcome, OptimizeReport), ProcessError> {
    let before = audit(&doc);
    let output = Output { optimize: Some(settings.clone()), ..output.clone() };
    let sink = Mutex::new(None);
    let outcome = crate::rewrite_doc_with(doc, out, opts, &output, progress, Some(&sink))?;
    let mut report: OptimizeReport = sink.into_inner().ok().flatten().unwrap_or_default();
    report.before = before;
    Ok((outcome, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_flat_colour_and_averages() {
        let src = vec![200u8; 8 * 8 * 3];
        for method in [Resample::Average, Resample::Bicubic] {
            let out = resample(&src, 8, 8, 3, 3, 3, method);
            assert!(out.iter().all(|&v| v == 200), "{method:?}");
        }
        // Black and white columns average to gray.
        let stripes: Vec<u8> = (0..16).map(|i| if i % 2 == 0 { 0 } else { 255 }).collect();
        let out = resample(&stripes, 4, 4, 1, 2, 2, Resample::Average);
        assert!(out.iter().all(|&v| (127..=128).contains(&v)), "{out:?}");
    }

    #[test]
    fn png_prediction_inverts() {
        let data: Vec<u8> = (0..60u32).map(|i| (i * 7 % 256) as u8).collect();
        let p = png_predict(&data, 12, 3);
        assert_eq!(p.len(), data.len() + 5);
        // Undo.
        let mut out: Vec<u8> = Vec::new();
        for r in 0..5 {
            let t = p[r * 13];
            let row = &p[r * 13 + 1..(r + 1) * 13];
            for i in 0..12 {
                let a = if i >= 3 { out[r * 12 + i - 3] } else { 0 };
                let b = if r > 0 { out[(r - 1) * 12 + i] } else { 0 };
                let c = if r > 0 && i >= 3 { out[(r - 1) * 12 + i - 3] } else { 0 };
                let pred = match t {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    _ => {
                        let pp = a as i16 + b as i16 - c as i16;
                        let (pa, pb, pc) = ((pp - a as i16).abs(), (pp - b as i16).abs(), (pp - c as i16).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                };
                out.push(row[i].wrapping_add(pred));
            }
        }
        assert_eq!(out, data);
    }

    #[test]
    fn bits_pack_and_unpack() {
        let data = vec![0b1010_0000u8, 0b1100_0000];
        let u = unpack_bits(&data, 3, 2);
        assert_eq!(u, vec![255, 0, 255, 255, 255, 0]);
        assert_eq!(pack_bits(&u, 3, 2), data);
    }
}
