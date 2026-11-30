//! How a tab shows its document: the file as opened, with the user's layer
//! changes (`layers_panel.rs`), encoded at the window's NoZoom reference
//! scale and in the reading mode's colours (`readmode.rs`).
//!
//! Each of these is a view of the same `pdfrust_scene::Document` (its own
//! id, sharing the file's caches): `Document::with_layers` hands the new
//! view every loaded page that asked about none of the layers that changed,
//! `Document::with_encode_options` every loaded page, so switching costs no
//! interpretation of unaffected pages. The application swaps the shown view
//! everywhere it holds one (`app/views.rs`); the engine gets it through
//! `Engine::replace_pages`, so its tiles stay on screen until they are
//! drawn again (nothing flashes).
//!
//! Two views exist per tab: the *plain* one (layers, NoZoom scale) that
//! print production and printing get, and the *shown* one (the plain one
//! recoloured, or the plain one itself in day mode).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use pdfrust_scene::{Document, EncodeOptions, LayerId, Layers};

/// Points per inch over CSS pixels per inch: 100 % zoom is 96/72 logical
/// pixels per point.
const PX_PER_PT: f64 = 96.0 / 72.0;

/// User layer changes kept per tab at most (the oldest go).
const MAX_CHANGES: usize = 4096;

/// The per-tab state (parked with its tab, see `app/tabs.rs`).
#[derive(Default)]
pub struct DocView {
    /// The file the state belongs to (kept through F5 and saves).
    pub path: Option<PathBuf>,
    /// The user's layer changes since the file was opened, oldest first,
    /// one per layer (its last), replayed on a reload.
    pub layers: Vec<(LayerId, bool)>,
    /// The shown document without recolouring (print production,
    /// printing); `None` while no document is shown.
    pub plain: Option<Arc<Document>>,
    /// Layer tree rows the user collapsed (`layers_panel::Row::key`).
    pub collapsed: HashSet<u64>,
    /// Bumped on every change the layers panel shows.
    pub generation: u64,
    /// The document reads right to left (`/Direction /R2L`, with "Honour
    /// the document's initial view" on): two-page rows run right to left.
    pub right_to_left: bool,
}

impl DocView {
    /// Note a layer change (after its earlier one, if any: the order of the
    /// last changes decides radio groups, as when they were made).
    pub fn push(&mut self, id: LayerId, on: bool) {
        self.layers.retain(|(l, _)| *l != id);
        self.layers.push((id, on));
        if self.layers.len() > MAX_CHANGES {
            let extra = self.layers.len() - MAX_CHANGES;
            self.layers.drain(..extra);
        }
        self.generation += 1;
    }

    /// A document was opened for this tab: the state of another file goes;
    /// for the same file again (F5, after a save) the layer changes stay,
    /// except those of layers it no longer has.
    pub fn opened(&mut self, path: &std::path::Path, layers: &Layers, same_file: bool) {
        if !same_file {
            *self = DocView { generation: self.generation + 1, ..Default::default() };
        }
        self.path = Some(path.to_path_buf());
        self.layers = kept_changes(&self.layers, layers);
        self.plain = None;
        self.generation += 1;
    }
}

/// The changes whose layers `layers` still has (and may be changed).
pub fn kept_changes(changes: &[(LayerId, bool)], layers: &Layers) -> Vec<(LayerId, bool)> {
    changes.iter().copied().filter(|(id, _)| layers.get(*id).is_some_and(|l| !l.locked)).collect()
}

/// How the shown view of `base` is encoded: its level of detail, NoZoom
/// annotations at their nominal size at 100 % on a display of
/// `scale_factor`, and the reading mode's colours.
pub fn view_options(
    base: EncodeOptions,
    scale_factor: f64,
    recolor: Option<pdfrust_scene::Recolor>,
    enhance_thin_lines: bool,
) -> EncodeOptions {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
    EncodeOptions { nozoom_scale: Some(scale * PX_PER_PT), recolor, enhance_thin_lines, ..base }
}

/// Whether two encodings differ (NoZoom scales compared with a tolerance).
pub fn options_differ(a: &EncodeOptions, b: &EncodeOptions) -> bool {
    let nz = match (a.nozoom_scale, b.nozoom_scale) {
        (Some(x), Some(y)) => (x - y).abs() > 1e-9,
        (x, y) => x.is_some() != y.is_some(),
    };
    a.lod != b.lod || a.recolor != b.recolor || a.enhance_thin_lines != b.enhance_thin_lines || nz
}

/// `doc` encoded with `options`, or `doc` itself when it already is.
pub fn encoded(doc: &Arc<Document>, options: EncodeOptions) -> Arc<Document> {
    if !options_differ(&doc.encode_options(), &options) {
        return doc.clone();
    }
    doc.with_encode_options(options).unwrap_or_else(|e| {
        log::warn!("view: cannot encode the document differently ({e}); shown as it is");
        doc.clone()
    })
}

/// `doc` in its own colours (what printing and print production use): the
/// same view without the reading mode's recolouring.
pub fn without_recolor(doc: &Arc<Document>) -> Arc<Document> {
    let o = doc.encode_options();
    if o.recolor.is_none() {
        return doc.clone();
    }
    encoded(doc, EncodeOptions { recolor: None, ..o })
}

/// The plain and the shown view of `base` (the file as opened) with the
/// user's `changes` and `options` (see the module documentation). What
/// cannot be made is left out (logged): the file then shows as opened.
pub fn compose(base: &Arc<Document>, changes: &[(LayerId, bool)], options: EncodeOptions) -> (Arc<Document>, Arc<Document>) {
    let layered = if changes.is_empty() {
        base.clone()
    } else {
        base.with_layers(changes).unwrap_or_else(|e| {
            log::warn!("view: the layer changes cannot be applied ({e})");
            base.clone()
        })
    };
    let plain = encoded(&layered, EncodeOptions { recolor: None, ..options });
    let shown = if options.recolor.is_some() { encoded(&plain, options) } else { plain.clone() };
    (plain, shown)
}

/// The plain and shown views for other `options` (the reading mode or the
/// display changed), from the current ones: unchanged views are kept (the
/// same `Arc`), so nothing is redrawn for nothing.
pub fn restyle(plain: &Arc<Document>, shown: &Arc<Document>, options: EncodeOptions) -> (Arc<Document>, Arc<Document>) {
    let new_plain = encoded(plain, EncodeOptions { recolor: None, ..options });
    let new_shown = if options.recolor.is_none() {
        new_plain.clone()
    } else if Arc::ptr_eq(&new_plain, plain) && !options_differ(&shown.encode_options(), &options) {
        shown.clone()
    } else {
        encoded(&new_plain, options)
    };
    (new_plain, new_shown)
}

/// The layers whose visibility differs between two views of a document.
pub fn changed_layers(old: &Document, new: &Document) -> HashSet<LayerId> {
    old.layers().layers.iter().map(|l| l.id).filter(|&id| old.layer_visible(id) != new.layer_visible(id)).collect()
}

/// Pages of `old` that may look different with `changed` layers: those
/// that asked about one of them when they were recorded, and those not
/// loaded (nobody knows).
pub fn affected_pages(old: &Document, changed: &HashSet<LayerId>, pages: usize) -> Vec<usize> {
    if changed.is_empty() {
        return Vec::new();
    }
    (0..pages).filter(|&p| old.page_layers(p).is_none_or(|deps| deps.iter().any(|d| changed.contains(d)))).collect()
}

/// Whether a view shows the document differently from the file (its
/// previews must not go into the disk cache, which keeps the file's).
pub fn differs_from_file(changes: &[(LayerId, bool)], options: &EncodeOptions) -> bool {
    !changes.is_empty() || options.recolor.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_scene::Recolor;

    fn id(n: u32) -> LayerId {
        LayerId { object: n, generation: 0 }
    }

    #[test]
    fn changes_keep_the_last_per_layer_in_order() {
        let mut v = DocView::default();
        v.push(id(1), false);
        v.push(id(2), true);
        v.push(id(1), true);
        assert_eq!(v.layers, [(id(2), true), (id(1), true)]);
        let g = v.generation;
        v.push(id(3), false);
        assert!(v.generation > g);
    }

    #[test]
    fn options_follow_the_display_and_the_reading_mode() {
        let base = EncodeOptions::default();
        let o = view_options(base, 1.5, None, false);
        assert_eq!(o.nozoom_scale, Some(1.5 * 96.0 / 72.0));
        assert_eq!(o.lod, base.lod);
        assert!(!options_differ(&view_options(base, 1.0, None, false), &base), "100 % display: the default");
        assert!(options_differ(&o, &base));
        let n = view_options(base, 1.0, Some(Recolor::night()), false);
        assert!(options_differ(&n, &base));
        assert_eq!(view_options(base, f64::NAN, None, false).nozoom_scale, base.nozoom_scale);
        let thin = view_options(base, 1.0, None, true);
        assert!(thin.enhance_thin_lines && options_differ(&thin, &base), "Enhance thin lines is a different encoding");
        assert!(differs_from_file(&[], &n));
        assert!(!differs_from_file(&[], &o));
        assert!(differs_from_file(&[(id(1), false)], &o));
    }

    #[test]
    fn views_of_a_document_without_layers() {
        let bytes = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new()).finish(1);
        let doc = Document::from_bytes(Arc::new(bytes)).expect("parse");
        let base_options = doc.encode_options();
        // Nothing to change: the document itself, twice.
        let (plain, shown) = compose(&doc, &[], view_options(base_options, 1.0, None, false));
        assert!(Arc::ptr_eq(&plain, &doc) && Arc::ptr_eq(&shown, &doc));
        // Night: the shown view is recoloured, the plain one is not.
        let (plain, shown) = compose(&doc, &[], view_options(base_options, 1.0, Some(Recolor::night()), false));
        assert!(Arc::ptr_eq(&plain, &doc));
        assert_eq!(shown.encode_options().recolor, Some(Recolor::night()));
        assert_eq!(without_recolor(&shown).encode_options().recolor, None);
        assert!(Arc::ptr_eq(&without_recolor(&plain), &plain));
        // The same options again: the same views; day again: the plain one.
        let night = view_options(base_options, 1.0, Some(Recolor::night()), false);
        let (p2, s2) = restyle(&plain, &shown, night);
        assert!(Arc::ptr_eq(&p2, &plain) && Arc::ptr_eq(&s2, &shown));
        let (p3, s3) = restyle(&plain, &shown, view_options(base_options, 1.0, None, false));
        assert!(Arc::ptr_eq(&p3, &plain) && Arc::ptr_eq(&s3, &plain));
        let (p4, s4) = restyle(&plain, &shown, view_options(base_options, 1.0, Some(Recolor::sepia()), false));
        assert!(Arc::ptr_eq(&p4, &plain) && s4.encode_options().recolor == Some(Recolor::sepia()));
        // Another display: both views are made anew.
        let (p5, s5) = restyle(&plain, &shown, view_options(base_options, 2.0, Some(Recolor::night()), false));
        assert_eq!(p5.encode_options().nozoom_scale, Some(2.0 * 96.0 / 72.0));
        assert_eq!(s5.encode_options().nozoom_scale, p5.encode_options().nozoom_scale);
        assert_eq!(s5.encode_options().recolor, Some(Recolor::night()));
        // Unknown layers change nothing; no page is affected.
        let changed = changed_layers(&doc, &shown);
        assert!(changed.is_empty());
        assert!(affected_pages(&doc, &changed, 2).is_empty());
        let mut v = DocView::default();
        v.push(id(7), false);
        v.opened(std::path::Path::new("a.pdf"), &doc.layers(), true);
        assert!(v.layers.is_empty(), "the file has no such layer");
    }
}
