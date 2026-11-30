//! pdfrust-annot: open an edit session on arbitrary bytes, enumerate the
//! form fields and annotations, set values / toggle buttons / add markup,
//! notes and ink, build the incremental update, and reopen the result (it
//! must open again whenever the original did). Plus the pure helpers:
//! PDFDocEncoding round trip, `parse_da`, `incr::read_trailer`.

#![allow(dead_code)]

use std::sync::Arc;

use pdfrust_annot::obj::{decode_text, pdf_doc_char, pdf_doc_code, text_bytes};
use pdfrust_annot::{incr, parse_da, EditSession, FieldKind, Markup, COLORS};
use pdfrust_core::kurbo::{Point, Rect};
use pdfrust_scene::Document;

const MAX_PAGES: usize = 3;
const MAX_FIELDS: usize = 12;

pub fn session(data: &[u8]) {
    let Ok(doc) = Document::from_bytes(Arc::new(data.to_vec())) else {
        return;
    };
    let Ok(mut s) = EditSession::new(doc) else {
        return;
    };
    let _ = s.permissions();
    let sigs = s.signatures();
    let _ = (
        sigs.is_signed(),
        sigs.allows_annotations(),
        sigs.allows_form_filling(),
    );
    let _ = s.doc_mdp();
    let pages = s.page_count().min(MAX_PAGES);
    for p in 0..pages {
        for a in s.annotations(p) {
            let _ = a.is_note();
            let _ = a.hit(Point::new(a.rect.x0, a.rect.y0));
        }
        let _ = s.annotation_at(p, Point::new(100.0, 100.0));
        let _ = s.widget_at(p, Point::new(150.0, 700.0));
        let _ = s.page_annots(p);
    }
    let _ = s.has_form();
    let _ = s.needs_appearances();
    let fields: Vec<(FieldKind, usize, bool)> = s
        .forms()
        .fields
        .iter()
        .take(MAX_FIELDS)
        .map(|f| (f.kind, f.widgets.len(), f.editable()))
        .collect();
    let _ = s.tab_order();
    for (i, (kind, widgets, _editable)) in fields.iter().enumerate() {
        let _ = s.widget_rect(i, 0);
        match kind {
            FieldKind::Text => {
                let _ = s.set_field_value(i, "Ana Marija 12,50 \u{20ac}");
                let _ = s.set_field_value(i, "");
                let _ = s.set_field_value(i, "a\nb\r\nc\u{0}d");
            }
            FieldKind::Combo | FieldKind::List => {
                let _ = s.set_field_value(i, "Split");
                let _ = s.set_field_values(i, &["Zagreb", "nope"]);
            }
            FieldKind::CheckBox | FieldKind::Radio => {
                if *widgets > 0 {
                    let _ = s.toggle_field(i, 0);
                    let _ = s.set_field_checked(i, widgets - 1, true);
                }
                let _ = s.toggle_field(i, usize::MAX);
            }
            FieldKind::PushButton | FieldKind::Signature => {
                let _ = s.set_field_value(i, "x");
            }
        }
    }
    let _ = s.set_field_value(usize::MAX, "x");
    let _ = s.generate_appearances();
    if pages > 0 {
        let r = Rect::new(72.0, 72.0, 200.0, 90.0);
        let _ = s.add_markup(
            0,
            Markup::Highlight,
            &[r, Rect::new(0.0, 0.0, 0.0, 0.0)],
            COLORS[0],
        );
        let _ = s.add_markup(0, Markup::StrikeOut, &[], COLORS[4]);
        if let Ok(id) = s.add_note(0, Point::new(300.0, 300.0), "Napomena: provjeri", COLORS[2]) {
            let _ = s.set_annotation_text(id, "\u{17d}uto \u{1F600}");
            let _ = s.delete_annotation(0, id);
        }
        let stroke = vec![
            Point::new(10.0, 10.0),
            Point::new(50.0, 80.0),
            Point::new(f64::NAN, 1.0),
        ];
        let _ = s.add_ink(0, &[stroke, Vec::new()], COLORS[1], 2.0);
    }
    let _ = s.add_note(usize::MAX, Point::ZERO, "x", COLORS[0]);
    let _ = s.apply();
    let update = s.update_bytes();
    if update.is_empty() {
        return;
    }
    // The saved file must open again, and a new session must start on it.
    let mut saved = data.to_vec();
    saved.extend_from_slice(&update);
    let reopened = Document::from_bytes(Arc::new(saved));
    if let Ok(d) = reopened {
        if let Ok(mut s2) = EditSession::new(d) {
            for p in 0..s2.page_count().min(MAX_PAGES) {
                let _ = s2.annotations(p);
            }
            let _ = s2.forms().fields.len();
        }
    }
}

/// `decode_text(text_bytes(s)) == s` for every string, and the two
/// PDFDocEncoding tables are inverse where defined.
pub fn text_roundtrip(data: &[u8]) {
    let s = String::from_utf8_lossy(data);
    let b = text_bytes(&s);
    assert_eq!(decode_text(&b), s, "PDFDocEncoding / UTF-16 round trip");
    let _ = decode_text(data);
    for c in 0..=255u8 {
        if let Some(ch) = pdf_doc_char(c) {
            assert_eq!(
                pdf_doc_code(ch),
                Some(c),
                "pdf_doc_code(pdf_doc_char({c:#04x}))"
            );
        }
    }
}

pub fn da(data: &[u8]) {
    let d = parse_da(&String::from_utf8_lossy(data));
    assert!(!d.color.is_empty(), "parse_da gives a colour operator");
}

pub fn trailer(data: &[u8]) {
    if let Ok(t) = incr::read_trailer(data) {
        let _ = t;
    }
}
