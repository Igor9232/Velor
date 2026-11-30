//! Small test documents (for this crate's tests and its integration tests):
//! pages with a grey image ("scans"), Helvetica text or raw content, with
//! `/Rotate`, `/UserUnit` and inherited resources. Not used otherwise.

use std::sync::Arc;

use pdfrust_scene::testpdf::{Builder, V};
use pdfrust_scene::Document;

use crate::image::GrayImage;

/// One page of a test document.
#[derive(Debug, Clone, Default)]
pub struct Page<'a> {
    pub width: f64,
    pub height: f64,
    /// `/Rotate` (0 for none).
    pub rotate: i32,
    /// `/UserUnit` (0 for none).
    pub user_unit: f64,
    /// A grey image (DeviceGray, 8 bits) and where it goes, in user space
    /// `[x0, y0, x1, y1]`.
    pub image: Option<(GrayImage, [f64; 4])>,
    /// A line of Helvetica text near the top.
    pub text: Option<&'a str>,
    /// More content, as written.
    pub content: Option<String>,
    /// Resources on the page tree node instead of the page.
    pub inherit_resources: bool,
}

/// The file of a document with `pages`.
pub fn pdf(pages: &[Page<'_>]) -> Vec<u8> {
    let mut b = Builder::new();
    b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
    b.add(3, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
    let shared = V::dict(&[("Font", V::dict(&[("F1", V::Ref(3))]))]);
    let inherit = pages.iter().any(|p| p.inherit_resources);
    let mut kids = Vec::new();
    for (i, p) in pages.iter().enumerate() {
        let id = 10 + 3 * i as u32;
        kids.push(V::Ref(id));
        let mut content = String::new();
        let mut xobjects = Vec::new();
        if let Some((img, r)) = &p.image {
            b.stream(
                id + 2,
                &[
                    ("Type", V::name("XObject")),
                    ("Subtype", V::name("Image")),
                    ("Width", V::Int(img.width as i64)),
                    ("Height", V::Int(img.height as i64)),
                    ("ColorSpace", V::name("DeviceGray")),
                    ("BitsPerComponent", V::Int(8)),
                ],
                &img.data,
            );
            xobjects.push(("Im1".to_string(), V::Ref(id + 2)));
            content.push_str(&format!("q {} 0 0 {} {} {} cm /Im1 Do Q\n", r[2] - r[0], r[3] - r[1], r[0], r[1]));
        }
        if let Some(t) = p.text {
            content.push_str(&format!("BT /F1 12 Tf 20 {} Td ({t}) Tj ET\n", p.height - 30.0));
        }
        if let Some(c) = &p.content {
            content.push_str(c);
        }
        b.stream(id + 1, &[], content.as_bytes());
        let mut d = vec![
            ("Type".to_string(), V::name("Page")),
            ("Parent".to_string(), V::Ref(2)),
            ("MediaBox".to_string(), V::rect([0.0, 0.0, p.width, p.height])),
            ("Contents".to_string(), V::Ref(id + 1)),
        ];
        let mut res = vec![("Font".to_string(), V::dict(&[("F1", V::Ref(3))]))];
        if !xobjects.is_empty() {
            res.push(("XObject".to_string(), V::Dict(xobjects)));
        }
        if !p.inherit_resources || p.image.is_some() {
            d.push(("Resources".to_string(), V::Dict(res)));
        }
        if p.rotate != 0 {
            d.push(("Rotate".to_string(), V::Int(p.rotate as i64)));
        }
        if p.user_unit > 0.0 {
            d.push(("UserUnit".to_string(), V::Real(p.user_unit)));
        }
        b.add(id, V::Dict(d));
    }
    let mut node = vec![
        ("Type".to_string(), V::name("Pages")),
        ("Kids".to_string(), V::Arr(kids)),
        ("Count".to_string(), V::Int(pages.len() as i64)),
    ];
    if inherit {
        node.push(("Resources".to_string(), shared));
    }
    b.add(2, V::Dict(node));
    b.finish(1)
}

/// The document of [`pdf`], opened.
pub fn document(pages: &[Page<'_>]) -> Arc<Document> {
    Document::from_bytes(Arc::new(pdf(pages))).expect("test document opens")
}
