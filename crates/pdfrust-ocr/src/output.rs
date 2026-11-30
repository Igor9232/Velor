//! Plain text and hOCR output.

use std::fmt::Write as _;

use crate::geom::quad_bbox;
use crate::layer::OcrPage;

/// The text of `pages`: lines separated by line breaks, pages by a form
/// feed.
pub fn to_text(pages: &[OcrPage]) -> String {
    let mut s = String::new();
    for (i, p) in pages.iter().enumerate() {
        if i > 0 {
            s.push('\x0c');
        }
        s.push_str(&p.text());
        s.push('\n');
    }
    s
}

fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' => {}
            c => out.push(c),
        }
    }
}

/// `x0 y0 x1 y1` of a box in page points at `dpi` pixels (hOCR boxes are in
/// pixels of the page image).
fn bbox(b: [f32; 4], dpi: f32) -> String {
    let s = dpi / 72.0;
    let px = |v: f32| (v * s).round().max(0.0) as i64;
    format!("{} {} {} {}", px(b[0]), px(b[1]), px(b[2]), px(b[3]))
}

/// `pages` as an hOCR 1.2 document: `ocr_page` (with `ppageno` and
/// `scan_res`), `ocr_line` and `ocrx_word` elements with their boxes in
/// pixels of the page at its recognition resolution.
pub fn to_hocr(pages: &[OcrPage], title: &str) -> String {
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n");
    let lang = pages.first().map(|p| p.language.as_str()).unwrap_or("");
    s.push_str("<html xmlns=\"http://www.w3.org/1999/xhtml\"");
    if !lang.is_empty() {
        s.push_str(" xml:lang=\"");
        escape(lang, &mut s);
        s.push_str("\" lang=\"");
        escape(lang, &mut s);
        s.push('"');
    }
    s.push_str(">\n<head>\n<title>");
    escape(title, &mut s);
    s.push_str("</title>\n<meta http-equiv=\"Content-Type\" content=\"text/html;charset=utf-8\"/>\n");
    s.push_str("<meta name=\"ocr-system\" content=\"pdfrust (Windows.Media.Ocr)\"/>\n");
    s.push_str("<meta name=\"ocr-capabilities\" content=\"ocr_page ocr_line ocrx_word\"/>\n</head>\n<body>\n");
    let mut word_id = 0usize;
    for p in pages {
        let n = p.page + 1;
        let _ = write!(
            s,
            "<div class=\"ocr_page\" id=\"page_{n}\" lang=\"{}\" title=\"bbox {}; ppageno {}; scan_res {} {}\">\n",
            {
                let mut l = String::new();
                escape(&p.language, &mut l);
                l
            },
            bbox([0.0, 0.0, p.size[0], p.size[1]], p.dpi),
            p.page,
            p.dpi.round() as i64,
            p.dpi.round() as i64
        );
        for (li, line) in p.lines.iter().enumerate() {
            let _ = write!(s, "<span class=\"ocr_line\" id=\"line_{n}_{}\" title=\"bbox {}\">", li + 1, bbox(line.bbox(), p.dpi));
            for (wi, w) in line.words.iter().enumerate() {
                if wi > 0 {
                    s.push(' ');
                }
                word_id += 1;
                let _ = write!(s, "<span class=\"ocrx_word\" id=\"word_{n}_{word_id}\" title=\"bbox {}\">", bbox(quad_bbox(&w.quad), p.dpi));
                escape(&w.text, &mut s);
                s.push_str("</span>");
            }
            s.push_str("</span>\n");
        }
        s.push_str("</div>\n");
    }
    s.push_str("</body>\n</html>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Line, Word};

    fn page(n: usize, words: &[(&str, [f32; 4])]) -> OcrPage {
        OcrPage {
            page: n,
            size: [72.0, 144.0],
            dpi: 300.0,
            language: "hr-HR".into(),
            text_angle: None,
            lines: vec![Line::new(words.iter().map(|(t, b)| Word::new(*t, *b)).collect())],
        }
    }

    #[test]
    fn plain_text() {
        let a = page(0, &[("Dobar", [0.0, 0.0, 10.0, 5.0]), ("dan", [12.0, 0.0, 20.0, 5.0])]);
        let b = page(1, &[("Žuto", [0.0, 0.0, 10.0, 5.0])]);
        assert_eq!(to_text(&[a, b]), "Dobar dan\n\x0cŽuto\n");
        assert_eq!(to_text(&[]), "");
    }

    #[test]
    fn hocr_document() {
        let a = page(0, &[("a<b&c", [7.2, 14.4, 72.0, 28.8]), ("\"đ\"", [0.0, 0.0, 1.0, 1.0])]);
        let h = to_hocr(&[a], "scan & co");
        assert!(h.starts_with("<?xml"));
        assert!(h.contains("<title>scan &amp; co</title>"));
        assert!(h.contains("lang=\"hr-HR\""));
        assert!(h.contains("title=\"bbox 0 0 300 600; ppageno 0; scan_res 300 300\""), "{h}");
        assert!(h.contains("<span class=\"ocrx_word\" id=\"word_1_1\" title=\"bbox 30 60 300 120\">a&lt;b&amp;c</span>"), "{h}");
        assert!(h.contains(">&quot;đ&quot;</span>"));
        assert!(h.contains("class=\"ocr_line\" id=\"line_1_1\" title=\"bbox 0 0 300 120\""), "{h}");
        assert!(h.trim_end().ends_with("</html>"));
    }
}
