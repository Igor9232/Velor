//! Editing PDF documents: annotations (highlight, underline, strike-out,
//! sticky notes, freehand ink), filling in interactive forms, and saving
//! the changes as an incremental update appended to the unchanged file.
//!
//! * [`EditSession`] holds the changed and new objects. Nothing exists
//!   before the first change: a reader that never edits pays nothing.
//! * [`EditSession::apply`] gives the document as the changes make it
//!   ([`EditedSource`], for the render engine) and the pages to draw again.
//!   The edited document shares the file data and every cache of the opened
//!   one (`pdfrust_scene::Document::with_overlay`), so only the changed
//!   pages are interpreted again.
//! * [`EditSession::write_temp`] and [`incr::replace`] save: the original
//!   bytes, then the update (objects, a cross-reference table or stream in
//!   the file's style, a trailer with `/Prev`), into a temporary file that
//!   replaces the original by a rename once it is complete.

mod afm;
mod annot;
mod crypto;
mod font;
/// Text fonts for content streams of other tools (any script, embedded
/// system font subsets): see [`fonts::TextFont`].
pub mod fonts;
mod form;
pub mod incr;
pub mod obj;
mod session;
mod source;
mod ttf;
#[cfg(test)]
mod tests_encrypted;
// Interactive forms: scripts, data exchange, flattening, design, XFA.
pub mod actions;
mod appear;
mod calc;
pub mod designer;
pub mod exchange;
pub mod fdf;
pub mod flatten;
pub mod xfdf;
pub mod script;
mod streams;
mod xfa;
pub mod xml;

pub use annot::{flags as annot_flags, AnnotInfo, Markup};
pub use crypto::perm as permission_bits;
/// The standard security handler of an encrypted document, unlocked with
/// its password, for writing encrypted updates (see `pdfrust-sign`).
pub use crypto::{Security, SecurityError};
/// Ciphers and hashes for writing encrypted files (see `pdfrust-edit`).
pub use crypto::primitives as crypto_primitives;
pub use form::{flags as field_flags, has_form, parse_da, Da, Field, FieldKind, Forms, Widget};
pub use obj::Id;
pub use session::{user_name, Applied, Changes, EditSession, PageGeo, Permissions, Signatures};
pub use source::EditedSource;
pub use calc::{CalcReport, FieldScripts, Trigger, UnsupportedScript};
pub use form::{FieldConstraints, SessionSettings, TabOrder, WidgetLook};
pub use exchange::{ExportOptions, FieldData, ImportReport, XAnnot, XPopup};
pub use xfa::{XfaError, XfaInfo, XfaKind, XfaSaveMode};

// Annotation toolkit: the editing model, shapes, free text, stamps,
// comments, redaction marks, links.
mod comments;
mod draw;
mod freetext;
mod link;
mod model;
mod objcopy;
mod redact;
mod shapes;
mod stamp;
pub use comments::{comment_authors, filter_comments, parse_pdf_date, sort_comments, Comment, CommentFilter, CommentSort, CommentState, StateModel};
pub use freetext::{rich_text, rich_text_plain, FreeTextKind, FreeTextSpec};
pub use link::{Fit, LinkHighlight, LinkStyle, LinkTarget};
pub use model::{
    Align, AnnotEdit, AnnotOp, Annotation, Border, BorderStyle, FontFamily, Handle, HitPart, Leader, LineEnding, Order, Shape, Subtype, TextStyle,
};
pub use objcopy::{clip_info, ClipInfo};
pub use redact::{RedactRegion, RedactStyle};
pub use shapes::{measured_value, CaretSpec, MeasureScale, ShapeKind, ShapeSpec};
pub use stamp::{dynamic_text, DateStyle, SignatureBlob, StampLook, StampName, StampSpec, StampTime};

/// Colours offered for annotations (RGB, 0..1).
pub const COLORS: [[f32; 3]; 5] = [
    [1.0, 0.86, 0.2],  // yellow
    [0.45, 0.85, 0.35], // green
    [0.35, 0.65, 1.0], // blue
    [1.0, 0.45, 0.7],  // pink
    [0.92, 0.2, 0.2],  // red
];
