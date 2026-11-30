//! Editing what a page draws: its text, images, drawings, shadings and
//! form XObjects, in place.
//!
//! [`list`] interprets a page's content (`content.rs`, the tokenizer
//! redaction uses) and returns its top-level objects in painting order:
//! text lines (show operators of one text object with the same font and
//! size on one baseline; lines grouped into [`Paragraph`]s by geometry),
//! images (XObjects and inline), paths (one painting operator with its
//! path), shadings (`sh`) and form XObject invocations (opaque; [`list`]
//! with `inside` enters one). Each has an [`ObjectId`] (the index of its
//! first operator, through the forms it is in), its box in default user
//! space, the graphics state that applies, and per operation whether it
//! can be done ([`Abilities`]) or why not ([`Refusal`]).
//!
//! [`apply`] performs a batch of [`Edit`]s on the file as it is (the ids
//! come from [`list`] of that file) and writes the whole document anew
//! (`redact/model.rs`, as redaction does: only what is still reachable is
//! written; signatures go). Every edit is exact or refused: nothing is
//! approximated, and when one edit of the batch cannot be done nothing is
//! written ([`ContentEditError::Refused`]).
//!
//! How the edits are done:
//!
//! * delete: the object's operators go; for text, the text position after
//!   them is set again (`Tm` and a `TJ` of numbers), so that the text
//!   after it does not move;
//! * move, scale, rotate ([`Edit::Transform`], a matrix in user space):
//!   paths, images, shadings and forms are wrapped in `q <matrix> cm … Q`;
//!   text gets its text matrix changed (`Tm`), the text object is not
//!   split. Refused when the object is clipped by a path it would no
//!   longer fit in, or painted with a tiling pattern (it would not follow);
//! * bring forward / send backward: the object moves past the next (or
//!   previous) object it overlaps, wrapped in `q … Q` with the graphics
//!   state it had (matrix, clip, colours, line style, ExtGStates, text
//!   state) set again; refused where that state cannot be rebuilt exactly
//!   (other transparency settings, other marked content);
//! * colour: colour operators of the object's own colour space family
//!   (gray, RGB, CMYK; ICC-based spaces by their number of components)
//!   before it and the old colour after it; refused for patterns and
//!   shadings;
//! * images: the pixels replaced by a PNG or JPEG file (same placement; the
//!   PNG's alpha becomes the soft mask), extracted ([`extract_image`]);
//! * text: the string of a line (or a simple paragraph, re-wrapped to its
//!   width) replaced. In the same font when it has every character
//!   (re-encoded, advances from its widths, the baseline start kept),
//!   otherwise in a substitute (`pdfrust_annot::fonts::TextFont`, the
//!   closest family, same size and colour; [`Note::FontSubstituted`]).
//!   Text longer than the room on its line gives [`Note::Overflow`] (it is
//!   not shrunk). Marked content around edited text keeps its MCID; its
//!   /ActualText is updated when it holds exactly the edited text, dropped
//!   otherwise (also in the structure tree);
//! * new text and new images as page content ([`Edit::AddText`],
//!   [`Edit::AddImage`]).
//!
//! Edits inside a form XObject change a copy of the form for that one use
//! (other uses keep the original); resources no longer used go.

use std::fmt;
use std::path::Path;

use rustc_hash::FxHashMap;

use crate::redact::model::Model;
use crate::source::Doc;
use crate::{EditError, Options, Outcome, Output, ProcessError, Progress};

mod fonts;
mod images;
mod interp;
mod render;

pub use pdfrust_annot::fonts::{FontFamily, FontStyle};

// ------------------------------------------------------------------- ids

/// An object of a page for one editing session: the index of its first
/// operator in the page's content (all content streams joined), then, for
/// an object inside a form XObject, the index inside the form, and so on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub Vec<u32>);

impl ObjectId {
    pub fn top(i: u32) -> Self {
        ObjectId(vec![i])
    }

    /// The form this object is in (`None`: the page itself).
    pub fn parent(&self) -> Option<ObjectId> {
        (self.0.len() > 1).then(|| ObjectId(self.0[..self.0.len() - 1].to_vec()))
    }

    /// `self` inside form `form`.
    pub fn child(form: &ObjectId, i: u32) -> Self {
        let mut v = form.0.clone();
        v.push(i);
        ObjectId(v)
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s: Vec<String> = self.0.iter().map(u32::to_string).collect();
        f.write_str(&s.join("/"))
    }
}

impl std::str::FromStr for ObjectId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let v: Result<Vec<u32>, _> = s.trim().split('/').map(|p| p.trim().parse::<u32>()).collect();
        match v {
            Ok(v) if !v.is_empty() => Ok(ObjectId(v)),
            _ => Err(format!("not an object id: {s:?} (numbers separated by /)")),
        }
    }
}

// --------------------------------------------------------------- objects

/// What an object is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Text,
    Path,
    Image,
    InlineImage,
    Shading,
    Form,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Path => "path",
            Kind::Image => "image",
            Kind::InlineImage => "inline image",
            Kind::Shading => "shading",
            Kind::Form => "form",
        }
    }
}

/// A colour as the content sets it.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// Gray, RGB or CMYK (also ICC-based and calibrated spaces, by their
    /// components): its family, the components, and how it looks (sRGB,
    /// approximately for CMYK).
    Color { space: String, components: Vec<f64>, rgb: [f32; 3] },
    /// A colour of a space this module does not convert (Separation,
    /// DeviceN, Indexed, Lab): its name and components.
    Other { space: String, components: Vec<f64> },
    Pattern,
}

impl Paint {
    /// How it looks, when that is known.
    pub fn rgb(&self) -> Option<[f32; 3]> {
        match self {
            Paint::Color { rgb, .. } => Some(*rgb),
            _ => None,
        }
    }
}

/// Why an operation cannot be done (exactly) on an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No object has this id on the page (the file changed, or a wrong id).
    NotFound,
    /// The operation does not apply to this kind of object.
    WrongKind,
    /// The content after some point could not be read.
    Unreadable,
    /// The object's font could not be read.
    FontUnreadable,
    /// The font is set by an ExtGState (`gs` with /Font), not by `Tf`.
    FontFromGState,
    /// Vertical writing.
    VerticalText,
    /// Text on a rotated or skewed text matrix (other than quarter turns).
    RotatedText,
    /// A Type 3 font.
    Type3Font,
    /// Text drawn as a clipping path (render modes 4 to 7).
    ClipText,
    /// A path that also sets the clip for what follows.
    AlsoClips,
    /// Painted with a tiling pattern (it would not follow a move).
    Pattern,
    /// A shading has no colour to change.
    ShadingColor,
    /// The object is partly hidden by a clipping path, or would leave the
    /// clipping path it is drawn in.
    Clipped,
    /// The object is clipped by a path that is not a rectangle.
    NonRectClip,
    /// The matrix cannot be inverted, or the object has no size.
    Degenerate,
    /// The graphics state at the new place cannot be made the same as the
    /// object's (transparency, clipping or marked content differ).
    StateDiffers,
    /// Nothing it overlaps is in front of (or behind) it.
    NothingToPass,
    /// Two edits of the batch contradict each other (an object reordered
    /// past one that is reordered too, a line of an edited paragraph
    /// edited on its own).
    Conflict,
    /// The text is not a simple left-aligned paragraph of lines with the
    /// same font, size, colour and line spacing.
    NotParagraph,
    /// Justified text, or text with extra character or word spacing.
    Justified,
    /// The text is in a form XObject used more than once.
    SharedForm,
    /// No font has a glyph for some of the characters.
    NoGlyphs(String),
    /// A stencil mask (an image painted in the fill colour).
    StencilMask,
    /// The new image file could not be read (PNG or JPEG).
    BadImage(String),
    /// An image kind that cannot be extracted (JPEG 2000, JBIG2, CCITT,
    /// unusual colour spaces or depths).
    ImageFormat,
    /// The page's content restores more graphics states than it saves:
    /// nothing can be added after it.
    Unbalanced,
    /// The text has no font size or horizontal scaling (it has no extent).
    NoTextSize,
    /// The new text is empty (delete the object instead).
    EmptyText,
    /// Form XObjects nested too deeply.
    TooDeep,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Refusal::NotFound => "no such object on the page (the file may have changed)",
            Refusal::WrongKind => "this cannot be done to this kind of object",
            Refusal::Unreadable => "the page content could not be read completely",
            Refusal::FontUnreadable => "the font of the text could not be read",
            Refusal::FontFromGState => "the font is set by a graphics state, not by the text",
            Refusal::VerticalText => "vertical text",
            Refusal::RotatedText => "the text is rotated or skewed",
            Refusal::Type3Font => "a Type 3 font",
            Refusal::ClipText => "the text is used as a clipping path",
            Refusal::AlsoClips => "the path also clips what is drawn after it",
            Refusal::Pattern => "it is painted with a pattern",
            Refusal::ShadingColor => "a shading has no single colour",
            Refusal::Clipped => "it is clipped by a path it would not fit in",
            Refusal::NonRectClip => "it is clipped by a path that is not a rectangle",
            Refusal::Degenerate => "the object has no size or the change cannot be undone",
            Refusal::StateDiffers => "its graphics state cannot be rebuilt at the new place",
            Refusal::NothingToPass => "nothing it overlaps is in front of (or behind) it",
            Refusal::Conflict => "two of the edits contradict each other",
            Refusal::NotParagraph => "the lines are not a simple left-aligned paragraph",
            Refusal::Justified => "justified text or text with extra spacing",
            Refusal::SharedForm => "the text is in a form used more than once",
            Refusal::NoGlyphs(s) => return write!(f, "no font has these characters: {s}"),
            Refusal::StencilMask => "a stencil mask (painted in a colour)",
            Refusal::BadImage(s) => return write!(f, "the image could not be read: {s}"),
            Refusal::ImageFormat => "an image of a kind that cannot be extracted",
            Refusal::Unbalanced => "the page content restores more states than it saves",
            Refusal::NoTextSize => "the text has no size",
            Refusal::EmptyText => "the new text is empty",
            Refusal::TooDeep => "form XObjects nested too deeply",
        };
        f.write_str(s)
    }
}

/// What can be done to an object: `Ok`, or why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Abilities {
    pub delete: Result<(), Refusal>,
    /// Move, scale, rotate (whether a given move fits a clip is known
    /// only with the move: [`check`]).
    pub transform: Result<(), Refusal>,
    pub reorder: Result<(), Refusal>,
    pub recolor: Result<(), Refusal>,
    /// Replace the text of the line.
    pub edit_text: Result<(), Refusal>,
    /// Replace the text of its paragraph, re-wrapped.
    pub reflow: Result<(), Refusal>,
    pub replace_image: Result<(), Refusal>,
    pub extract_image: Result<(), Refusal>,
    /// A form XObject whose objects can be listed ([`list`] with `inside`).
    pub enter: bool,
}

impl Abilities {
    fn none(r: Refusal) -> Self {
        Abilities {
            delete: Err(r.clone()),
            transform: Err(r.clone()),
            reorder: Err(r.clone()),
            recolor: Err(r.clone()),
            edit_text: Err(r.clone()),
            reflow: Err(r.clone()),
            replace_image: Err(r.clone()),
            extract_image: Err(r),
            enter: false,
        }
    }
}

/// The text of a text object.
#[derive(Debug, Clone, PartialEq)]
pub struct TextInfo {
    /// The line's text as the font maps it to Unicode (U+FFFD where it
    /// does not say).
    pub text: String,
    /// The font's resource name and `/BaseFont` (without a subset prefix).
    pub font_resource: String,
    pub base_font: String,
    /// Type1, TrueType, Type0, Type3...
    pub font_subtype: String,
    pub embedded: bool,
    /// The `Tf` size, and the em size on the page (user space units).
    pub size: f64,
    pub em: f64,
    /// Where the line starts and ends on its baseline (user space).
    pub start: [f64; 2],
    pub end: [f64; 2],
    /// The direction of the baseline, degrees counter-clockwise.
    pub angle: f64,
    /// Render mode 3: invisible (recognized text over a scan).
    pub invisible: bool,
    /// Its paragraph in [`PageContent::paragraphs`].
    pub paragraph: Option<usize>,
    /// The font can (as far as listing tells) show text in itself; else
    /// edited text takes a substitute.
    pub own_font_editable: bool,
    /// Room on the line from its start to the next object or the page
    /// edge, user space units along the baseline.
    pub room: f64,
    /// The line's own width (same units).
    pub width: f64,
}

/// An image's size and kind.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub stencil: bool,
    pub soft_mask: bool,
    /// `/Filter` names.
    pub filters: Vec<String>,
}

/// One object of the page.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentObject {
    pub id: ObjectId,
    pub kind: Kind,
    /// Painting order (0 first, at the bottom).
    pub z: usize,
    /// Bounding box in default user space.
    pub bbox: [f64; 4],
    /// The object's own corners in user space (the image or form square,
    /// the text line's box, the path's box), counter-clockwise from its
    /// lower left: for handles that follow a turned object.
    pub quad: [[f64; 2]; 4],
    /// The current transformation matrix it is drawn with.
    pub ctm: [f64; 6],
    /// A clipping path applies (beyond the page's crop box).
    pub clipped: bool,
    pub fill: Option<Paint>,
    pub stroke: Option<Paint>,
    pub text: Option<TextInfo>,
    pub image: Option<ImageInfo>,
    /// For a form XObject: how many times it is used in the document.
    pub form_uses: usize,
    pub can: Abilities,
}

/// Lines of text that make a paragraph (top to bottom).
#[derive(Debug, Clone, PartialEq)]
pub struct Paragraph {
    pub lines: Vec<ObjectId>,
    /// Whether its text can be replaced as a whole (re-wrapped).
    pub reflow: Result<(), Refusal>,
    /// The longest line, and the distance between baselines (user space).
    pub width: f64,
    pub leading: f64,
}

/// The objects of a page (or of a form on it).
#[derive(Debug, Clone, PartialEq)]
pub struct PageContent {
    pub page: usize,
    /// The form whose objects these are (`None`: the page's).
    pub inside: Option<ObjectId>,
    pub objects: Vec<ContentObject>,
    pub paragraphs: Vec<Paragraph>,
    /// Default user space to the page as shown (points, y down, origin at
    /// the top left of the crop box, the page's /Rotate applied).
    pub to_shown: [f64; 6],
    /// The page's crop box (user space).
    pub crop: [f64; 4],
    /// Part of the content could not be read: objects after it are not
    /// listed and nothing on the page can be edited.
    pub unreadable: bool,
}

impl PageContent {
    pub fn get(&self, id: &ObjectId) -> Option<&ContentObject> {
        self.objects.iter().find(|o| &o.id == id)
    }

    /// The objects whose box contains user-space point `p` (within `tol`),
    /// topmost first.
    pub fn at(&self, p: [f64; 2], tol: f64) -> Vec<&ContentObject> {
        let mut v: Vec<&ContentObject> = self
            .objects
            .iter()
            .filter(|o| p[0] >= o.bbox[0] - tol && p[0] <= o.bbox[2] + tol && p[1] >= o.bbox[1] - tol && p[1] <= o.bbox[3] + tol)
            .collect();
        v.sort_by(|a, b| b.z.cmp(&a.z));
        v
    }
}

// ----------------------------------------------------------------- edits

/// Which way [`Edit::Order`] moves an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderStep {
    /// In front of the next object it overlaps.
    Forward,
    /// Behind the previous object it overlaps.
    Backward,
}

/// One change of the content of a page (pages 0-based; ids from [`list`]
/// of the same file).
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Delete { page: usize, id: ObjectId },
    /// Move / scale / rotate: `matrix` (a b c d e f, user space) applied
    /// after the object's own placement.
    Transform { page: usize, id: ObjectId, matrix: [f64; 6] },
    Order { page: usize, id: ObjectId, step: OrderStep },
    /// New fill and / or stroke colour (RGB 0..1, written in the object's
    /// colour space family).
    SetColor { page: usize, id: ObjectId, fill: Option<[f32; 3]>, stroke: Option<[f32; 3]> },
    /// New text for a line (`paragraph`: for the line's whole paragraph,
    /// re-wrapped to its width; `\n` breaks a line).
    ReplaceText { page: usize, id: ObjectId, text: String, paragraph: bool },
    /// New pixels for an image: PNG or JPEG data.
    ReplaceImage { page: usize, id: ObjectId, data: Vec<u8> },
    /// New text with its baseline starting at `at` (user space), upright
    /// as the page is shown; `\n` starts a new line.
    AddText { page: usize, at: [f64; 2], text: String, size: f64, color: [f32; 3], style: FontStyle },
    /// A new image (PNG or JPEG data) filling `rect` (user space), upright
    /// as the page is shown.
    AddImage { page: usize, rect: [f64; 4], data: Vec<u8> },
}

impl Edit {
    pub fn page(&self) -> usize {
        match self {
            Edit::Delete { page, .. }
            | Edit::Transform { page, .. }
            | Edit::Order { page, .. }
            | Edit::SetColor { page, .. }
            | Edit::ReplaceText { page, .. }
            | Edit::ReplaceImage { page, .. }
            | Edit::AddText { page, .. }
            | Edit::AddImage { page, .. } => *page,
        }
    }

    pub fn id(&self) -> Option<&ObjectId> {
        match self {
            Edit::Delete { id, .. }
            | Edit::Transform { id, .. }
            | Edit::Order { id, .. }
            | Edit::SetColor { id, .. }
            | Edit::ReplaceText { id, .. }
            | Edit::ReplaceImage { id, .. } => Some(id),
            Edit::AddText { .. } | Edit::AddImage { .. } => None,
        }
    }
}

/// What an applied edit did that the user should know.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// The text is in another font than the original (`font`: the one
    /// used), which did not have every character.
    FontSubstituted { edit: usize, font: String },
    /// The new text is longer than the room on its line (or its paragraph
    /// needs more lines than there is room for): it overlaps what follows
    /// or leaves the page.
    Overflow { edit: usize },
    /// The new image's proportions differ from the old one's: it is
    /// stretched to the same place.
    AspectChanged { edit: usize },
    /// Replacement text (/ActualText) of marked content or a structure
    /// element no longer matched and was removed.
    ActualTextDropped { edit: usize },
}

/// What [`apply`] did.
#[derive(Debug, Clone)]
pub struct ContentEditReport {
    pub outcome: Outcome,
    /// Edits applied (all of them).
    pub applied: usize,
    /// Pages whose content changed (0-based).
    pub pages: Vec<usize>,
    pub notes: Vec<Note>,
}

/// Why [`apply`] wrote nothing.
#[derive(Debug)]
pub enum ContentEditError {
    /// Opening, permissions, writing, encryption.
    Process(ProcessError),
    /// Edit `edit` (index in the batch) cannot be done.
    Refused { edit: usize, reason: Refusal },
}

impl fmt::Display for ContentEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContentEditError::Process(e) => e.fmt(f),
            ContentEditError::Refused { edit, reason } => write!(f, "edit {} cannot be done: {reason}", edit + 1),
        }
    }
}

impl std::error::Error for ContentEditError {}

impl From<EditError> for ContentEditError {
    fn from(e: EditError) -> Self {
        ContentEditError::Process(ProcessError::Edit(e))
    }
}

impl From<ProcessError> for ContentEditError {
    fn from(e: ProcessError) -> Self {
        ContentEditError::Process(e)
    }
}

// ------------------------------------------------------------------- api

/// The objects of page `page` (0-based), or of the form XObject `inside`
/// on it.
pub fn list(doc: &Doc, page: usize, inside: Option<&ObjectId>) -> Result<PageContent, ContentEditError> {
    if page >= doc.page_count() {
        return Err(EditError::PageOutOfRange { page, count: doc.page_count() }.into());
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let m = Model::load(doc);
        interp::list_page(&m, page, inside)
    }));
    match r {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(reason)) => Err(ContentEditError::Refused { edit: 0, reason }),
        Err(_) => Err(EditError::Unreadable(doc.path().to_path_buf()).into()),
    }
}

/// What a text edit would do, before it is applied: the lines it makes,
/// whether the font is substituted, whether it overflows.
#[derive(Debug, Clone, PartialEq)]
pub struct TextPlan {
    pub lines: Vec<String>,
    /// `Some(font)`: the text needs a substitute font.
    pub substitute: Option<String>,
    pub overflow: bool,
}

/// [`Edit::ReplaceText`] tried without writing anything.
pub fn plan_text(doc: &Doc, page: usize, id: &ObjectId, text: &str, paragraph: bool) -> Result<TextPlan, Refusal> {
    if page >= doc.page_count() {
        return Err(Refusal::NotFound);
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let m = Model::load(doc);
        render::plan_text(&m, page, id, text, paragraph)
    }))
    .unwrap_or(Err(Refusal::Unreadable))
}

/// Check a batch without writing: the notes it would give, or the first
/// edit that cannot be done.
pub fn check(doc: &Doc, edits: &[Edit]) -> Result<Vec<Note>, ContentEditError> {
    for e in edits {
        if e.page() >= doc.page_count() {
            return Err(EditError::PageOutOfRange { page: e.page(), count: doc.page_count() }.into());
        }
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut m = Model::load(doc);
        render::apply_all(&mut m, edits, &Progress::new())
    }));
    match r {
        Ok(Ok((notes, _))) => Ok(notes),
        Ok(Err(Fail::Refused(edit, reason))) => Err(ContentEditError::Refused { edit, reason }),
        Ok(Err(Fail::Cancelled)) => Err(EditError::Cancelled.into()),
        Err(_) => Err(EditError::Unreadable(doc.path().to_path_buf()).into()),
    }
}

/// An image's data as a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedImage {
    pub data: Vec<u8>,
    /// `jpg` (the JPEG data as embedded) or `png`.
    pub ext: &'static str,
}

/// The image `id` of page `page` as a file (JPEG data as it is, anything
/// else decoded into a PNG, with its soft mask as alpha).
pub fn extract_image(doc: &Doc, page: usize, id: &ObjectId) -> Result<ExtractedImage, Refusal> {
    if page >= doc.page_count() {
        return Err(Refusal::NotFound);
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let m = Model::load(doc);
        images::extract(&m, page, id)
    }))
    .unwrap_or(Err(Refusal::ImageFormat))
}

/// Apply `edits` to `doc` and write the result to `out` as `output` says
/// (`OutputSecurity::Keep` encrypts it again as the input is). `out` may
/// be the document's own file (it is replaced once the document is
/// closed). Nothing is written when an edit is refused.
pub fn apply(
    doc: Doc,
    edits: &[Edit],
    out: &Path,
    opts: &Options,
    output: &Output,
    progress: &Progress,
) -> Result<ContentEditReport, ContentEditError> {
    if doc.is_restricted() {
        return Err(EditError::Restricted(doc.path().to_path_buf()).into());
    }
    for e in edits {
        if e.page() >= doc.page_count() {
            return Err(EditError::PageOutOfRange { page: e.page(), count: doc.page_count() }.into());
        }
    }
    let enc = crate::encrypt::encryptor(&output.security, &[&doc], opts).map_err(ProcessError::Encryption)?;
    let encrypt_again = enc.is_some();
    let in_place = crate::same_file(doc.path(), out);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut m = Model::load(&doc);
        let (notes, pages) = render::apply_all(&mut m, edits, progress)?;
        crate::redact::drop_signatures(&mut m);
        Ok::<_, Fail>((m.to_bytes(opts.classic), notes, pages))
    }));
    let (bytes, notes, pages) = match r {
        Ok(Ok(v)) => v,
        Ok(Err(Fail::Refused(edit, reason))) => return Err(ContentEditError::Refused { edit, reason }),
        Ok(Err(Fail::Cancelled)) => return Err(EditError::Cancelled.into()),
        Err(_) => return Err(EditError::Unreadable(doc.path().to_path_buf()).into()),
    };
    let (signed, encrypted, count) = (doc.is_signed(), doc.is_encrypted(), doc.page_count());
    let bytes = crate::redact::finish_out(bytes, output, enc, opts.classic, out)?;
    let written = crate::redact::write_file(&bytes, out)?;
    drop(doc);
    crate::commit(&written, out, in_place)?;
    Ok(ContentEditReport {
        outcome: Outcome {
            files: vec![out.to_path_buf()],
            pages: count,
            bytes: bytes.len() as u64,
            decrypted: encrypted && !encrypt_again,
            signatures_removed: signed,
        },
        applied: edits.len(),
        pages,
        notes,
    })
}

/// Why applying stopped.
#[derive(Debug)]
pub(crate) enum Fail {
    Refused(usize, Refusal),
    Cancelled,
}

/// Count of references to each model object (how often a form is used).
pub(crate) fn ref_counts(m: &Model<'_>) -> FxHashMap<u32, usize> {
    use crate::redact::model::{Item, Obj};
    fn walk(o: &Obj, out: &mut FxHashMap<u32, usize>) {
        match o {
            Obj::Ref(r) => *out.entry(*r).or_default() += 1,
            Obj::Arr(a) => a.iter().for_each(|v| walk(v, out)),
            Obj::Dict(d) => d.0.iter().for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let mut out = FxHashMap::default();
    for id in m.reachable() {
        match &m.items[id as usize] {
            Item::Obj(o) => walk(o, &mut out),
            Item::Stream(s) => s.dict.0.iter().for_each(|(_, v)| walk(v, &mut out)),
            Item::Free => {}
        }
    }
    out
}
