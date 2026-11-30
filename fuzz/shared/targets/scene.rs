//! hayro-interpret through pdfrust-scene: open a document, record each
//! page's display list (all images decoded), encode a region of it into a
//! Vello scene (CPU-side encoding only, no GPU), extract and search the
//! text, read the outline, links, destinations and actions.

#![allow(dead_code)]

use std::sync::Arc;

use pdfrust_core::kurbo::{Affine, Point, Rect};
use pdfrust_core::vello::Scene;
use pdfrust_core::PageSource;
use pdfrust_scene::{Document, SearchOptions};

const MAX_PAGES: usize = 4;

pub fn record_and_text(data: &[u8]) {
    let Ok(doc) = Document::from_bytes(Arc::new(data.to_vec())) else {
        return;
    };
    let _ = doc.outline();
    let _ = doc.outline_nodes();
    let _ = doc.named_destinations();
    let _ = doc.named_destination("a");
    let _ = doc.open_actions();
    let _ = doc.document_triggers();
    let _ = doc.uri_base();
    let n = doc.page_count().min(MAX_PAGES);
    for i in 0..n {
        let size = doc.page_size(i);
        let _ = doc.page_links(i);
        let _ = doc.page_link_infos(i);
        let _ = doc.page_triggers(i);
        if let Ok(list) = doc.load_page_list(i) {
            let _ = list.stats();
            let b = list.content_bounds();
            let region = Rect::new(
                0.0,
                0.0,
                size.width.clamp(1.0, 5000.0),
                size.height.clamp(1.0, 5000.0),
            );
            let _ = list.region_cost(region, Affine::IDENTITY);
            let mut scene = Scene::new();
            let _ = list.encode_region_stats(&mut scene, region, Affine::scale(0.5));
            let _ = b;
        }
        if let Ok(text) = doc.page_text(i) {
            let len = text.chars().len();
            let _ = text.search_str("e", SearchOptions::default());
            let _ = text.search_str(
                "a.?b",
                SearchOptions {
                    regex: true,
                    ..SearchOptions::default()
                },
            );
            let _ = text.search_str(
                "Hello",
                SearchOptions {
                    whole_word: true,
                    ignore_diacritics: true,
                    ..SearchOptions::default()
                },
            );
            if len > 0 {
                let mid = len / 2;
                let _ = text.word_at(mid);
                let _ = text.range_rects(0..len);
                let _ = text.snippet(mid..len, 20);
                let _ = text.substring(0..mid);
            }
            let _ = text.index_at(Point::new(72.0, 72.0));
            let _ = text.nearest_index(Point::new(300.0, 400.0));
        }
    }
    // The draft path (images deferred) of the first page, then refined.
    if n > 0 {
        if let Ok(d) = doc.load_page_draft(0) {
            if d.is_draft() {
                let _ = d.refined();
            }
        }
    }
}
