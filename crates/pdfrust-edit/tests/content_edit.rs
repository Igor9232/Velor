//! Content editing, proven on the output: every test writes a document,
//! edits it, re-opens the result and checks with pdfrust-scene (text,
//! objects) and rendered pixels (hayro) both the change and that nothing
//! else on the page moved: outside the edited areas the pixels are the
//! same, exactly.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfrust_edit::content_edit::{self, ContentEditError, Edit, FontFamily, FontStyle, Kind, Note, ObjectId, OrderStep, PageContent, Refusal};
use pdfrust_edit::{Doc, Options, Output, OutputSecurity, Progress};
use pdfrust_scene::prepress::inspect::{InspectCache, ObjectKind};
use pdfrust_scene::{Document, SearchOptions};

// ----------------------------------------------------------------- helpers

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-content-edit");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn build(objs: &[(u32, Vec<u8>)], root: u32) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let size = objs.iter().map(|o| o.0).max().unwrap() + 1;
    let mut offs = vec![0usize; size as usize];
    for (n, body) in objs {
        offs[*n as usize] = out.len();
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f\r\n").as_bytes());
    for o in &offs[1..] {
        if *o == 0 {
            out.extend_from_slice(b"0000000000 65535 f\r\n");
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

fn b(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// One page (612 x 792) with `content`; resources: Helvetica /F1,
/// Times /F2, a 4x4 red image /Im1, plus `res`; `page_extra` in the page
/// dictionary; `more` objects from 20 on.
fn one_page(content: &str, res: &str, page_extra: &str, cat_extra: &str, more: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    let red: Vec<u8> = std::iter::repeat_n([255u8, 0, 0], 16).flatten().collect();
    let mut objs = vec![
        (1, b(&format!("<< /Type /Catalog /Pages 2 0 R {cat_extra} >>"))),
        (2, b("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
        (
            3,
            b(&format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> /XObject << /Im1 10 0 R >> {res} >> {page_extra} >>"
            )),
        ),
        (4, stream("", content.as_bytes())),
        (5, b("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")),
        (6, b("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /WinAnsiEncoding >>")),
        (10, stream("/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8", &red)),
    ];
    objs.extend(more);
    build(&objs, 1)
}

/// The usual test page: a 24 pt line, a 12 pt paragraph of three lines,
/// a red and an overlapping blue rectangle, the image at 100..150.
const BASE: &str = "BT /F1 24 Tf 72 700 Td (Hello World) Tj ET
BT /F1 12 Tf 72 600 Td 14 TL (First line of text) Tj T* (Second line here) Tj T* (Third one) Tj ET
1 0 0 rg 300 300 100 50 re f
0 0 1 rg 350 320 100 50 re f
q 50 0 0 50 100 100 cm /Im1 Do Q
";

fn write(name: &str, bytes: &[u8]) -> PathBuf {
    let p = tmp(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn list(path: &Path) -> PageContent {
    content_edit::list(&Doc::open(path).unwrap(), 0, None).unwrap()
}

fn edit(src: &Path, name: &str, edits: &[Edit]) -> (PathBuf, content_edit::ContentEditReport) {
    let out = tmp(name);
    let _ = std::fs::remove_file(&out);
    let r = content_edit::apply(Doc::open(src).unwrap(), edits, &out, &Options::default(), &Output::default(), &Progress::new())
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    (out, r)
}

fn text_of(path: &Path) -> String {
    Document::open(path).unwrap().page_text(0).unwrap().text()
}

/// Rendered at `scale` (72 dpi = 1): width, height, RGBA.
fn render(path: &Path, scale: f32) -> (usize, usize, Vec<u8>) {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let pdf = hayro_syntax::Pdf::new(Arc::new(std::fs::read(path).unwrap())).unwrap();
    let pages = pdf.pages();
    let pix = hayro::render(&pages[0], &RenderCache::new(), &InterpreterSettings::default(), &RenderSettings::default(), &PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        bg_color: WHITE,
    });
    (pix.width() as usize, pix.height() as usize, pix.data_as_u8_slice().to_vec())
}

const SCALE: f32 = 1.0;
const PAGE_H: f64 = 792.0;

/// The pixel at user space point (x, y).
fn px(r: &(usize, usize, Vec<u8>), x: f64, y: f64) -> [u8; 3] {
    let (w, _, d) = r;
    let (i, j) = ((x * SCALE as f64) as usize, ((PAGE_H - y) * SCALE as f64) as usize);
    let k = (j * w + i) * 4;
    [d[k], d[k + 1], d[k + 2]]
}

/// Outside `areas` (user space, grown by 2 pixels) the two renderings are
/// the same, exactly; returns how many pixels were compared.
fn same_outside(a: &(usize, usize, Vec<u8>), b: &(usize, usize, Vec<u8>), areas: &[[f64; 4]]) -> usize {
    assert_eq!((a.0, a.1), (b.0, b.1));
    let s = SCALE as f64;
    let grown: Vec<[f64; 4]> = areas
        .iter()
        .map(|r| [r[0].min(r[2]) * s - 2.0, (PAGE_H - r[1].max(r[3])) * s - 2.0, r[0].max(r[2]) * s + 2.0, (PAGE_H - r[1].min(r[3])) * s + 2.0])
        .collect();
    let mut n = 0;
    for y in 0..a.1 {
        for x in 0..a.0 {
            let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
            if grown.iter().any(|g| cx >= g[0] && cx <= g[2] && cy >= g[1] && cy <= g[3]) {
                continue;
            }
            let k = (y * a.0 + x) * 4;
            assert_eq!(&a.2[k..k + 4], &b.2[k..k + 4], "pixel ({x}, {y}) changed outside the edited areas");
            n += 1;
        }
    }
    n
}

fn by_text<'c>(c: &'c PageContent, t: &str) -> &'c content_edit::ContentObject {
    c.objects.iter().find(|o| o.text.as_ref().is_some_and(|x| x.text == t)).unwrap_or_else(|| panic!("no line {t:?}"))
}

fn of_kind(c: &PageContent, k: Kind) -> Vec<&content_edit::ContentObject> {
    c.objects.iter().filter(|o| o.kind == k).collect()
}

fn near(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

fn find_rects(path: &Path, needle: &str) -> Option<Vec<pdfrust_core::kurbo::Rect>> {
    let d = Document::open(path).unwrap();
    let t = d.page_text(0).unwrap();
    t.search_str(needle, SearchOptions::default()).unwrap().into_iter().next().map(|m| m.rects)
}

/// The scene's objects of page 1 (inspector), page space (y down).
fn scene_objects(path: &Path) -> Vec<(ObjectKind, [f64; 4])> {
    let d = Document::open(path).unwrap();
    let o = d.page_objects(0, &mut InspectCache::new()).unwrap();
    o.all().map(|h| (h.kind, [h.bbox.x0, h.bbox.y0, h.bbox.x1, h.bbox.y1])).collect()
}

fn png_solid(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().unwrap();
        let data: Vec<u8> = std::iter::repeat_n(rgb, (w * h) as usize).flatten().collect();
        wr.write_image_data(&data).unwrap();
    }
    out
}

/// The usual test page, in a file of the calling test's own.
fn base() -> PathBuf {
    let name: String = std::thread::current().name().unwrap_or("t").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    write(&format!("base-{name}.pdf"), &one_page(BASE, "", "", "", Vec::new()))
}

// ------------------------------------------------------------------- tests

#[test]
fn objects_are_listed_in_painting_order_with_their_boxes() {
    let c = list(&base());
    let kinds: Vec<Kind> = c.objects.iter().map(|o| o.kind).collect();
    assert_eq!(kinds, [Kind::Text, Kind::Text, Kind::Text, Kind::Text, Kind::Path, Kind::Path, Kind::Image]);
    let z: Vec<usize> = c.objects.iter().map(|o| o.z).collect();
    assert_eq!(z, (0..7).collect::<Vec<_>>());
    let hello = by_text(&c, "Hello World");
    let t = hello.text.as_ref().unwrap();
    assert_eq!(t.font_resource, "F1");
    assert_eq!(t.base_font, "Helvetica");
    assert_eq!(t.size, 24.0);
    assert!((t.start[0] - 72.0).abs() < 1e-6 && (t.start[1] - 700.0).abs() < 1e-6);
    assert!(t.own_font_editable, "Helvetica shows its own text");
    assert!(t.room > 500.0 && t.room < 541.0, "to the page's edge: {}", t.room);
    assert!(hello.can.edit_text.is_ok() && hello.can.delete.is_ok() && hello.can.transform.is_ok());
    // The paragraph.
    assert_eq!(c.paragraphs.len(), 1);
    let p = &c.paragraphs[0];
    assert_eq!(p.lines.len(), 3);
    assert!((p.leading - 14.0).abs() < 1e-6);
    assert!(p.reflow.is_ok(), "{:?}", p.reflow);
    assert!(by_text(&c, "Second line here").can.reflow.is_ok());
    assert_eq!(hello.can.reflow, Err(Refusal::NotParagraph));
    // Paths and the image.
    let paths = of_kind(&c, Kind::Path);
    assert!(near(paths[0].bbox, [300.0, 300.0, 400.0, 350.0], 1e-9));
    assert_eq!(paths[0].fill.as_ref().and_then(|p| p.rgb()), Some([1.0, 0.0, 0.0]));
    let img = of_kind(&c, Kind::Image)[0];
    assert!(near(img.bbox, [100.0, 100.0, 150.0, 150.0], 1e-9));
    assert_eq!(img.image.as_ref().map(|i| (i.width, i.height)), Some((4, 4)));
    assert!(img.can.replace_image.is_ok() && img.can.extract_image.is_ok());
    // Hit testing, topmost first.
    let at = c.at([375.0, 335.0], 0.0);
    assert_eq!(at.len(), 2);
    assert_eq!(at[0].fill.as_ref().and_then(|p| p.rgb()), Some([0.0, 0.0, 1.0]));
    // Ids round-trip as text.
    let id: ObjectId = hello.id.to_string().parse().unwrap();
    assert_eq!(id, hello.id);
}

#[test]
fn deleting_a_path_removes_only_it() {
    let src = base();
    let c = list(&src);
    let red = of_kind(&c, Kind::Path)[0].clone();
    let before = render(&src, SCALE);
    let (out, r) = edit(&src, "del-path.pdf", &[Edit::Delete { page: 0, id: red.id.clone() }]);
    assert_eq!(r.applied, 1);
    let after = render(&out, SCALE);
    // Where only red was: white now; the blue on top stays.
    assert_eq!(px(&before, 310.0, 310.0), [255, 0, 0]);
    assert_eq!(px(&after, 310.0, 310.0), [255, 255, 255]);
    assert_eq!(px(&after, 375.0, 335.0), [0, 0, 255]);
    assert!(same_outside(&before, &after, &[red.bbox]) > 400_000);
    assert_eq!(of_kind(&list(&out), Kind::Path).len(), 1);
}

#[test]
fn deleting_a_line_keeps_the_text_after_it_in_place() {
    // The second show of the line continues where the first ended.
    let content = "BT /F1 12 Tf 72 500 Td (Keep) Tj /F2 12 Tf ( this) Tj /F1 12 Tf ( too) Tj ET";
    let src = write("del-line.pdf", &one_page(content, "", "", "", Vec::new()));
    let c = list(&src);
    let lines: Vec<&str> = c.objects.iter().filter_map(|o| o.text.as_ref().map(|t| t.text.as_str())).collect();
    assert_eq!(lines, ["Keep", " this", " too"], "a font change starts a new line object");
    let this = by_text(&c, " this").clone();
    let too_before = find_rects(&src, "too").unwrap();
    let before = render(&src, SCALE);
    let (out, _) = edit(&src, "del-line-out.pdf", &[Edit::Delete { page: 0, id: this.id.clone() }]);
    let t = text_of(&out);
    assert!(t.contains("Keep") && t.contains("too") && !t.contains("this"), "{t:?}");
    let too_after = find_rects(&out, "too").unwrap();
    assert!((too_before[0].x0 - too_after[0].x0).abs() < 0.01, "{too_before:?} vs {too_after:?}");
    let after = render(&out, SCALE);
    assert!(same_outside(&before, &after, &[this.bbox]) > 400_000);
}

#[test]
fn moving_and_scaling_an_image_changes_only_its_place() {
    let src = base();
    let c = list(&src);
    let img = of_kind(&c, Kind::Image)[0].clone();
    let before = render(&src, SCALE);
    // Moved by (200, 300).
    let (out, _) = edit(&src, "move-img.pdf", &[Edit::Transform { page: 0, id: img.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 200.0, 300.0] }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 125.0, 125.0), [255, 255, 255]);
    assert_eq!(px(&after, 325.0, 425.0), [255, 0, 0]);
    let moved = [300.0, 400.0, 350.0, 450.0];
    assert!(same_outside(&before, &after, &[img.bbox, moved]) > 400_000);
    let c2 = list(&out);
    assert!(near(of_kind(&c2, Kind::Image)[0].bbox, moved, 1e-6));
    // The scene sees it there too (page space, y down).
    let imgs: Vec<[f64; 4]> = scene_objects(&out).into_iter().filter(|o| o.0 == ObjectKind::Image).map(|o| o.1).collect();
    assert_eq!(imgs.len(), 1);
    assert!(near(imgs[0], [300.0, 792.0 - 450.0, 350.0, 792.0 - 400.0], 0.01), "{imgs:?}");
    // Twice as large about its lower left corner, and a quarter turn.
    let scale = [2.0, 0.0, 0.0, 2.0, -100.0, -100.0];
    let (out, _) = edit(&src, "scale-img.pdf", &[Edit::Transform { page: 0, id: img.id.clone(), matrix: scale }]);
    assert!(near(of_kind(&list(&out), Kind::Image)[0].bbox, [100.0, 100.0, 200.0, 200.0], 1e-6));
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 190.0, 190.0), [255, 0, 0]);
    assert!(same_outside(&before, &after, &[[100.0, 100.0, 200.0, 200.0]]) > 400_000);
    // Rotated 90 degrees about its centre (125, 125).
    let rot = [0.0, 1.0, -1.0, 0.0, 250.0, 0.0];
    let (out, _) = edit(&src, "rot-img.pdf", &[Edit::Transform { page: 0, id: img.id.clone(), matrix: rot }]);
    let o = of_kind(&list(&out), Kind::Image)[0].clone();
    assert!(near(o.bbox, img.bbox, 1e-6), "{:?}", o.bbox);
    assert!((o.ctm[1] - 50.0).abs() < 1e-6 && (o.ctm[2] + 50.0).abs() < 1e-6, "turned: {:?}", o.ctm);
}

/// A picture cropped as Word writes it: alone in a `q … Q` group with a
/// matrix, a crop rectangle and its own matrix. The image (75..175) is
/// larger than the crop (100..150); only the crop's square shows.
#[test]
fn a_cropped_picture_moves_with_its_crop() {
    let content = "BT /F1 24 Tf 72 700 Td (Hello World) Tj ET
q 1 0 0 1 20 10 cm 80 90 50 50 re W n 100 0 0 100 55 65 cm /Im1 Do Q
0 0 1 rg 400 600 50 50 re f
";
    let src = write("cropped.pdf", &one_page(content, "", "", "", Vec::new()));
    let c = list(&src);
    let img = of_kind(&c, Kind::Image)[0].clone();
    assert!(img.clipped && img.can.transform.is_ok());
    let before = render(&src, SCALE);
    assert_eq!(px(&before, 125.0, 125.0), [255, 0, 0]);
    assert_eq!(px(&before, 85.0, 85.0), [255, 255, 255], "cropped away");
    // Moved by (250, 300): the shown square goes to 350..400 x 400..450,
    // cropped exactly as before.
    let (out, _) = edit(&src, "cropped-moved.pdf", &[Edit::Transform { page: 0, id: img.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 250.0, 300.0] }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 125.0, 125.0), [255, 255, 255], "gone from its old place");
    assert_eq!(px(&after, 375.0, 425.0), [255, 0, 0]);
    assert_eq!(px(&after, 340.0, 425.0), [255, 255, 255], "the crop moved with it");
    assert_eq!(px(&after, 375.0, 460.0), [255, 255, 255], "the crop moved with it");
    let moved = [350.0, 400.0, 400.0, 450.0];
    assert!(same_outside(&before, &after, &[[100.0, 100.0, 150.0, 150.0], moved]) > 400_000);
    // It is still a cropped picture, and can move again.
    let c2 = list(&out);
    let img2 = of_kind(&c2, Kind::Image)[0].clone();
    assert!(img2.clipped && img2.can.transform.is_ok());
    assert!(near(img2.bbox, [325.0, 375.0, 425.0, 475.0], 1e-6), "{:?}", img2.bbox);
    let (out2, _) = edit(&out, "cropped-back.pdf", &[Edit::Transform { page: 0, id: img2.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, -250.0, -300.0] }]);
    assert!(same_outside(&before, &render(&out2, SCALE), &[]) > 480_000, "back where it was, pixel for pixel");
}

#[test]
fn moving_a_line_moves_only_that_line() {
    let src = base();
    let c = list(&src);
    let second = by_text(&c, "Second line here").clone();
    let third_before = find_rects(&src, "Third one").unwrap();
    let before = render(&src, SCALE);
    let (out, _) = edit(&src, "move-line.pdf", &[Edit::Transform { page: 0, id: second.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 100.0, 0.0] }]);
    let c2 = list(&out);
    let moved = by_text(&c2, "Second line here").text.clone().unwrap();
    assert!((moved.start[0] - 172.0).abs() < 1e-6 && (moved.start[1] - 586.0).abs() < 1e-6, "{:?}", moved.start);
    // The line after it (T*) did not move.
    let third_after = find_rects(&out, "Third one").unwrap();
    assert!((third_before[0].x0 - third_after[0].x0).abs() < 0.01 && (third_before[0].y0 - third_after[0].y0).abs() < 0.01);
    let after = render(&out, SCALE);
    let mut new_box = second.bbox;
    new_box[0] += 100.0;
    new_box[2] += 100.0;
    assert!(same_outside(&before, &after, &[second.bbox, new_box]) > 400_000);
}

#[test]
fn colours_change_in_the_objects_own_colour_space() {
    let content = "0.5 g 50 50 40 40 re f\n0 1 1 0 k 100 50 40 40 re f\n0 0 1 RG 4 w 150 50 m 190 90 l S\nBT /F1 24 Tf 72 700 Td (Hello) Tj ET";
    let src = write("color.pdf", &one_page(content, "", "", "", Vec::new()));
    let c = list(&src);
    let paths = of_kind(&c, Kind::Path);
    let text = by_text(&c, "Hello").clone();
    let before = render(&src, SCALE);
    let edits = [
        Edit::SetColor { page: 0, id: paths[0].id.clone(), fill: Some([1.0, 1.0, 1.0]), stroke: None },
        Edit::SetColor { page: 0, id: paths[1].id.clone(), fill: Some([0.0, 0.0, 0.0]), stroke: None },
        Edit::SetColor { page: 0, id: paths[2].id.clone(), fill: None, stroke: Some([1.0, 0.0, 0.0]) },
        Edit::SetColor { page: 0, id: text.id.clone(), fill: Some([0.0, 0.5, 0.0]), stroke: None },
    ];
    let (out, _) = edit(&src, "color-out.pdf", &edits);
    let c2 = list(&out);
    let p2 = of_kind(&c2, Kind::Path);
    let paint = |o: &content_edit::ContentObject, fill: bool| match if fill { &o.fill } else { &o.stroke } {
        Some(content_edit::Paint::Color { space, components, .. }) => (space.clone(), components.clone()),
        other => panic!("{other:?}"),
    };
    assert_eq!(paint(p2[0], true), ("DeviceGray".to_string(), vec![1.0]), "gray stays gray");
    assert_eq!(paint(p2[1], true), ("DeviceCMYK".to_string(), vec![0.0, 0.0, 0.0, 1.0]), "CMYK stays CMYK");
    assert_eq!(paint(p2[2], false), ("DeviceRGB".to_string(), vec![1.0, 0.0, 0.0]));
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 70.0, 70.0), [255, 255, 255]);
    // CMYK black, as the renderer converts it.
    assert!(px(&after, 120.0, 70.0).iter().all(|&v| v < 60), "{:?}", px(&after, 120.0, 70.0));
    let g = px(&after, 72.0 + 8.0, 700.0 + 8.0);
    let _ = g;
    // The text after the colour change keeps its colour, the rest its pixels.
    assert_eq!(by_text(&c2, "Hello").fill.as_ref().and_then(|p| p.rgb()), Some([0.0, 0.5, 0.0]));
    let areas: Vec<[f64; 4]> = vec![paths[0].bbox, paths[1].bbox, paths[2].bbox, text.bbox];
    assert!(same_outside(&before, &after, &areas) > 400_000);
}

#[test]
fn bringing_forward_and_sending_backward_change_the_overlap_only() {
    let src = base();
    let c = list(&src);
    let paths = of_kind(&c, Kind::Path);
    let (red, blue) = (paths[0].clone(), paths[1].clone());
    let before = render(&src, SCALE);
    assert_eq!(px(&before, 375.0, 335.0), [0, 0, 255]);
    let (out, _) = edit(&src, "forward.pdf", &[Edit::Order { page: 0, id: red.id.clone(), step: OrderStep::Forward }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 375.0, 335.0), [255, 0, 0], "red is in front now");
    assert_eq!(px(&after, 310.0, 310.0), [255, 0, 0]);
    assert_eq!(px(&after, 440.0, 360.0), [0, 0, 255]);
    let overlap = [350.0, 320.0, 400.0, 350.0];
    assert!(same_outside(&before, &after, &[overlap]) > 400_000);
    let (out, _) = edit(&src, "backward.pdf", &[Edit::Order { page: 0, id: blue.id.clone(), step: OrderStep::Backward }]);
    assert_eq!(px(&render(&out, SCALE), 375.0, 335.0), [255, 0, 0]);
    // The image overlaps nothing.
    let img = of_kind(&c, Kind::Image)[0].clone();
    let e = content_edit::apply(Doc::open(&src).unwrap(), &[Edit::Order { page: 0, id: img.id, step: OrderStep::Forward }], &tmp("none.pdf"), &Options::default(), &Output::default(), &Progress::new());
    assert!(matches!(e, Err(ContentEditError::Refused { reason: Refusal::NothingToPass, .. })));
}

#[test]
fn reordering_keeps_the_graphics_state_of_the_object() {
    // The red square is drawn under a matrix and a clip in its own q..Q.
    let content = "q 1 0 0 1 300 300 cm 0 0 200 200 re W n 1 0 0 rg 0 0 100 50 re f Q\n0 0 1 rg 350 320 100 50 re f";
    let src = write("state.pdf", &one_page(content, "", "", "", Vec::new()));
    let c = list(&src);
    let red = of_kind(&c, Kind::Path)[0].clone();
    assert!(red.clipped);
    let before = render(&src, SCALE);
    let (out, _) = edit(&src, "state-out.pdf", &[Edit::Order { page: 0, id: red.id, step: OrderStep::Forward }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 375.0, 335.0), [255, 0, 0]);
    assert!(same_outside(&before, &after, &[[350.0, 320.0, 400.0, 350.0]]) > 400_000);
}

#[test]
fn an_image_gets_new_pixels_in_the_same_place_and_can_be_extracted() {
    let src = base();
    let c = list(&src);
    let img = of_kind(&c, Kind::Image)[0].clone();
    // Extracted: a 4x4 red PNG.
    let x = content_edit::extract_image(&Doc::open(&src).unwrap(), 0, &img.id).unwrap();
    assert_eq!(x.ext, "png");
    let dec = png::Decoder::new(std::io::Cursor::new(&x.data));
    let mut rd = dec.read_info().unwrap();
    let mut buf = vec![0; rd.output_buffer_size().unwrap()];
    let info = rd.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (4, 4));
    assert_eq!(&buf[..3], &[255, 0, 0]);
    let before = render(&src, SCALE);
    let green = png_solid(8, 4, [0, 255, 0]);
    let (out, r) = edit(&src, "replace-img.pdf", &[Edit::ReplaceImage { page: 0, id: img.id.clone(), data: green }]);
    assert!(r.notes.contains(&Note::AspectChanged { edit: 0 }));
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 125.0, 125.0), [0, 255, 0]);
    assert!(same_outside(&before, &after, &[img.bbox]) > 400_000);
    let i2 = of_kind(&list(&out), Kind::Image)[0].clone();
    assert!(near(i2.bbox, img.bbox, 1e-9));
    assert_eq!(i2.image.as_ref().map(|i| (i.width, i.height)), Some((8, 4)));
    // The old image is not in the file any more.
    let bytes = std::fs::read(&out).unwrap();
    assert!(!bytes.windows(9).any(|w| w == b"/Width 4 "), "the old image went");
}

#[test]
fn a_line_is_edited_in_its_own_font_from_the_same_start() {
    let src = base();
    let c = list(&src);
    let hello = by_text(&c, "Hello World").clone();
    let start = find_rects(&src, "Hello").unwrap()[0];
    let before = render(&src, SCALE);
    let plan = content_edit::plan_text(&Doc::open(&src).unwrap(), 0, &hello.id, "Hello PDFRUST", false).unwrap();
    assert_eq!(plan.substitute, None);
    assert!(!plan.overflow);
    let (out, r) = edit(&src, "text-same.pdf", &[Edit::ReplaceText { page: 0, id: hello.id.clone(), text: "Hello PDFRUST".into(), paragraph: false }]);
    assert!(r.notes.is_empty(), "{:?}", r.notes);
    let t = text_of(&out);
    assert!(t.contains("Hello PDFRUST") && !t.contains("World"), "{t:?}");
    let start2 = find_rects(&out, "Hello").unwrap()[0];
    assert!((start.x0 - start2.x0).abs() < 0.01 && (start.y1 - start2.y1).abs() < 0.01);
    let c2 = list(&out);
    let h2 = by_text(&c2, "Hello PDFRUST");
    assert_eq!(h2.text.as_ref().unwrap().font_resource, "F1", "the same font");
    let after = render(&out, SCALE);
    let band = [72.0, 690.0, 612.0, 730.0];
    assert!(same_outside(&before, &after, &[band]) > 400_000);
}

#[test]
fn text_the_font_cannot_show_takes_a_substitute() {
    let src = base();
    let c = list(&src);
    let hello = by_text(&c, "Hello World").clone();
    let new = "Привет Đurđevac";
    let r = content_edit::apply(
        Doc::open(&src).unwrap(),
        &[Edit::ReplaceText { page: 0, id: hello.id.clone(), text: new.into(), paragraph: false }],
        &tmp("text-sub.pdf"),
        &Options::default(),
        &Output::default(),
        &Progress::new(),
    );
    match r {
        Ok(r) => {
            assert!(r.notes.iter().any(|n| matches!(n, Note::FontSubstituted { edit: 0, .. })), "{:?}", r.notes);
            let t = text_of(&tmp("text-sub.pdf"));
            assert!(t.contains(new), "{t:?}");
            let before = render(&src, SCALE);
            let after = render(&tmp("text-sub.pdf"), SCALE);
            assert!(same_outside(&before, &after, &[[72.0, 690.0, 612.0, 730.0]]) > 400_000);
        }
        // No system font with Cyrillic on this machine.
        Err(ContentEditError::Refused { reason: Refusal::NoGlyphs(_), .. }) => eprintln!("skipped: no system font with Cyrillic"),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn text_longer_than_its_room_is_reported() {
    let src = base();
    let c = list(&src);
    let hello = by_text(&c, "Hello World").clone();
    let long = "This text is far too long to fit on the line where it was written";
    let p = content_edit::plan_text(&Doc::open(&src).unwrap(), 0, &hello.id, long, false).unwrap();
    assert!(p.overflow);
    let (_, r) = edit(&src, "overflow.pdf", &[Edit::ReplaceText { page: 0, id: hello.id, text: long.into(), paragraph: false }]);
    assert!(r.notes.contains(&Note::Overflow { edit: 0 }));
}

#[test]
fn a_paragraph_is_rewrapped_to_its_width() {
    let src = base();
    let c = list(&src);
    let p = c.paragraphs[0].clone();
    let width = p.width;
    let new = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    let plan = content_edit::plan_text(&Doc::open(&src).unwrap(), 0, &p.lines[1], new, true).unwrap();
    assert!(plan.lines.len() > 3, "{:?}", plan.lines);
    assert!(!plan.overflow);
    let before = render(&src, SCALE);
    let (out, r) = edit(&src, "reflow.pdf", &[Edit::ReplaceText { page: 0, id: p.lines[1].clone(), text: new.into(), paragraph: true }]);
    assert!(r.notes.is_empty(), "{:?}", r.notes);
    let c2 = list(&out);
    let lines: Vec<&content_edit::ContentObject> = c2.objects.iter().filter(|o| o.text.as_ref().is_some_and(|t| t.size == 12.0)).collect();
    assert_eq!(lines.len(), plan.lines.len());
    for (k, l) in lines.iter().enumerate() {
        let t = l.text.as_ref().unwrap();
        assert!(t.width <= width + 0.2, "{} wider than {width}", t.width);
        assert!((t.start[0] - 72.0).abs() < 1e-6 && (t.start[1] - (600.0 - 14.0 * k as f64)).abs() < 1e-6, "{k}: {:?}", t.start);
        assert_eq!(t.text, plan.lines[k]);
    }
    let all = text_of(&out);
    let words: Vec<&str> = all.split_whitespace().collect::<Vec<_>>();
    for w in new.split_whitespace() {
        assert!(words.contains(&w), "{w}");
    }
    assert!(!text_of(&out).contains("Second"));
    // Only the paragraph's area changed.
    let area = [72.0, 600.0 - 14.0 * plan.lines.len() as f64 - 4.0, 72.0 + width + 2.0, 612.0];
    assert!(same_outside(&before, &after_render(&out), &[area]) > 400_000);
}

fn after_render(p: &Path) -> (usize, usize, Vec<u8>) {
    render(p, SCALE)
}

#[test]
fn what_cannot_be_done_exactly_is_refused() {
    let type3 = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 21 0 R >> /Encoding << /Type /Encoding /Differences [97 /a] >> /FirstChar 97 /LastChar 97 /Widths [1000] /Resources << >> >>";
    let pattern = "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << >> /Length 24 >>\nstream\n1 0 0 rg 0 0 5 5 re f   \nendstream";
    let content = "BT /F1 12 Tf 2 Tw 72 400 Td 14 TL (aaa bbb) Tj T* (ccc ddd) Tj ET
BT /F1 12 Tf 0.7071 0.7071 -0.7071 0.7071 300 500 Tm 14 TL (Line one) Tj T* (Line two) Tj ET
BT /T3 12 Tf 72 200 Td 14 TL (aa) Tj T* (aaa) Tj ET
0 0 1 rg 20 20 30 30 re W f n
q 0 0 200 100 re W n 1 0 0 rg 150 80 100 100 re f 0 1 0 rg 10 10 20 20 re f Q
/Pattern cs /P1 scn 400 100 50 50 re f
BT 7 Tr /F1 12 Tf 400 400 Td (Clip) Tj ET";
    let src = write(
        "refuse.pdf",
        &one_page(content, "/Font << /F1 5 0 R /T3 20 0 R >> /Pattern << /P1 22 0 R >>", "", "", vec![
            (20, b(type3)),
            (21, stream("", b"1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f")),
            (22, b(pattern)),
        ]),
    );
    let c = list(&src);
    let para = |t: &str| c.paragraphs.iter().find(|p| p.lines.contains(&by_text(&c, t).id)).map(|p| p.reflow.clone());
    assert_eq!(para("aaa bbb"), Some(Err(Refusal::Justified)));
    assert_eq!(para("Line one"), Some(Err(Refusal::RotatedText)));
    assert_eq!(para("aa"), Some(Err(Refusal::Type3Font)));
    // Single-line editing stays possible for these.
    assert!(by_text(&c, "Line one").can.edit_text.is_ok());
    let paths = of_kind(&c, Kind::Path);
    assert_eq!(paths[0].can.delete, Err(Refusal::AlsoClips));
    assert_eq!(paths[3].can.transform, Err(Refusal::Pattern));
    assert_eq!(paths[3].can.recolor, Err(Refusal::Pattern));
    assert_eq!(by_text(&c, "Clip").can.delete, Err(Refusal::ClipText));
    // Partly outside a clip it shares with another object: it cannot
    // move (nor can a refused batch write anything). (Alone in its group
    // with its clip, it moves with the clip: `a_cropped_picture_moves_with_its_crop`.)
    let clipped = paths[1].clone();
    let out = tmp("refused.pdf");
    let _ = std::fs::remove_file(&out);
    let e = content_edit::apply(
        Doc::open(&src).unwrap(),
        &[
            Edit::Delete { page: 0, id: by_text(&c, "Line one").id.clone() },
            Edit::Transform { page: 0, id: clipped.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 10.0, 0.0] },
        ],
        &out,
        &Options::default(),
        &Output::default(),
        &Progress::new(),
    );
    assert!(matches!(e, Err(ContentEditError::Refused { edit: 1, reason: Refusal::Clipped })), "{e:?}");
    assert!(!out.exists(), "nothing written");
    // A Type 3 line edited alone takes a substitute.
    let t3 = by_text(&c, "aa").clone();
    let p = content_edit::plan_text(&Doc::open(&src).unwrap(), 0, &t3.id, "bb", false).unwrap();
    assert!(p.substitute.is_some());
    // Nothing to add after content that restores more than it saves.
    let src = write("unbalanced.pdf", &one_page("Q 0 0 1 rg 10 10 10 10 re f", "", "", "", Vec::new()));
    let add = Edit::AddText { page: 0, at: [10.0, 10.0], text: "x".into(), size: 10.0, color: [0.0; 3], style: FontStyle::default() };
    let e = content_edit::apply(Doc::open(&src).unwrap(), &[add], &tmp("unb.pdf"), &Options::default(), &Output::default(), &Progress::new());
    assert!(matches!(e, Err(ContentEditError::Refused { reason: Refusal::Unbalanced, .. })));
}

#[test]
fn marked_content_keeps_its_mcid_and_actual_text_follows_the_text() {
    let content = "/Span <</ActualText (Hello World) /MCID 0>> BDC BT /F1 24 Tf 72 700 Td (Hello World) Tj ET EMC
/P <</MCID 1>> BDC BT /F1 12 Tf 72 600 Td (Other) Tj ET EMC";
    let src = write("mc.pdf", &one_page(content, "", "/StructParents 0", "/MarkInfo << /Marked true >>", Vec::new()));
    let c = list(&src);
    let hello = by_text(&c, "Hello World").clone();
    let (out, _) = edit(&src, "mc-out.pdf", &[Edit::ReplaceText { page: 0, id: hello.id, text: "Hello PDFRUST".into(), paragraph: false }]);
    let pdf = hayro_syntax::Pdf::new(Arc::new(std::fs::read(&out).unwrap())).unwrap();
    let data = pdf.pages()[0].page_stream().unwrap().to_vec();
    let s = String::from_utf8_lossy(&data);
    assert!(s.contains("/ActualText (Hello PDFRUST)") && s.contains("/MCID 0"), "{s}");
    assert!(s.contains("/MCID 1"));
    assert!(text_of(&out).contains("Hello PDFRUST"));
}

#[test]
fn an_object_in_a_form_used_twice_changes_in_that_use_only() {
    let form = stream("/Type /XObject /Subtype /Form /BBox [0 0 20 20] /Resources << >>", b"0 1 0 rg 0 0 20 20 re f");
    let content = "q 1 0 0 1 400 600 cm /Fm1 Do Q q 1 0 0 1 450 600 cm /Fm1 Do Q";
    let src = write("form.pdf", &one_page(content, "/XObject << /Fm1 20 0 R /Im1 10 0 R >>", "", "", vec![(20, form)]));
    let c = list(&src);
    let forms = of_kind(&c, Kind::Form);
    assert_eq!(forms.len(), 2);
    assert_eq!(forms[0].form_uses, 2);
    assert!(forms[0].can.enter);
    let inner = content_edit::list(&Doc::open(&src).unwrap(), 0, Some(&forms[0].id)).unwrap();
    let sq = of_kind(&inner, Kind::Path)[0].clone();
    assert!(near(sq.bbox, [400.0, 600.0, 420.0, 620.0], 1e-9));
    assert_eq!(sq.id.parent().as_ref(), Some(&forms[0].id));
    let before = render(&src, SCALE);
    let (out, _) = edit(&src, "form-out.pdf", &[Edit::SetColor { page: 0, id: sq.id.clone(), fill: Some([1.0, 0.0, 0.0]), stroke: None }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 410.0, 610.0), [255, 0, 0]);
    assert_eq!(px(&after, 460.0, 610.0), [0, 255, 0], "the other use keeps the original");
    assert!(same_outside(&before, &after, &[sq.bbox]) > 400_000);
    // Moving an object inside the form.
    let (out, _) = edit(&src, "form-move.pdf", &[Edit::Delete { page: 0, id: sq.id.clone() }]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 410.0, 610.0), [255, 255, 255]);
    assert_eq!(px(&after, 460.0, 610.0), [0, 255, 0]);
}

#[test]
fn text_in_a_shared_form_is_not_rewrapped() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 300 100] /Resources << /Font << /F1 5 0 R >> >>",
        b"BT /F1 12 Tf 0 80 Td 14 TL (First line) Tj T* (Second line) Tj ET",
    );
    let content = "q 1 0 0 1 72 500 cm /Fm1 Do Q q 1 0 0 1 72 300 cm /Fm1 Do Q";
    let src = write("form-text.pdf", &one_page(content, "/XObject << /Fm1 20 0 R /Im1 10 0 R >>", "", "", vec![(20, form)]));
    let c = list(&src);
    let f = of_kind(&c, Kind::Form)[0].clone();
    let inner = content_edit::list(&Doc::open(&src).unwrap(), 0, Some(&f.id)).unwrap();
    assert_eq!(inner.paragraphs[0].reflow, Err(Refusal::SharedForm));
    // One line edited in one use: the other use keeps its text.
    let first = by_text(&inner, "First line").clone();
    let (out, _) = edit(&src, "form-text-out.pdf", &[Edit::ReplaceText { page: 0, id: first.id, text: "Changed".into(), paragraph: false }]);
    let t = text_of(&out);
    assert!(t.contains("Changed") && t.contains("First line"), "{t:?}");
}

#[test]
fn new_text_and_images_are_page_content_upright_on_turned_pages() {
    for rotate in [0, 90] {
        let src = write(&format!("add-{rotate}.pdf"), &one_page(BASE, "", &format!("/Rotate {rotate}"), "", Vec::new()));
        let before = render(&src, SCALE);
        let style = FontStyle { family: FontFamily::Times, bold: true, italic: false };
        let edits = [
            Edit::AddText { page: 0, at: [300.0, 500.0], text: "Added text".into(), size: 14.0, color: [0.0, 0.0, 1.0], style },
            Edit::AddImage { page: 0, rect: [400.0, 600.0, 440.0, 640.0], data: png_solid(2, 2, [0, 128, 0]) },
        ];
        let (out, _) = edit(&src, &format!("add-{rotate}-out.pdf"), &edits);
        assert!(text_of(&out).contains("Added text"));
        let c = list(&out);
        let t = by_text(&c, "Added text");
        let ti = t.text.as_ref().unwrap();
        assert!((ti.start[0] - 300.0).abs() < 1e-6 && (ti.start[1] - 500.0).abs() < 1e-6);
        // Upright as shown: turned against the page's /Rotate.
        let expect = if rotate == 0 { 0.0 } else { 90.0 };
        assert!((ti.angle - expect).abs() < 1e-6, "{rotate}: {}", ti.angle);
        let img = of_kind(&c, Kind::Image).into_iter().find(|i| near(i.bbox, [400.0, 600.0, 440.0, 640.0], 1e-6));
        assert!(img.is_some(), "{rotate}");
        if rotate == 0 {
            let after = render(&out, SCALE);
            assert_eq!(px(&after, 420.0, 620.0), [0, 128, 0]);
            let tb = t.bbox;
            assert!(same_outside(&before, &after, &[tb, [400.0, 600.0, 440.0, 640.0]]) > 400_000);
        }
    }
}

#[test]
fn an_encrypted_document_is_written_encrypted_again() {
    let src = base();
    let enc = tmp("enc.pdf");
    let e = pdfrust_edit::Encryption::new(pdfrust_edit::Algorithm::Aes256, "tajna", "vlasnik");
    pdfrust_edit::protect(Doc::open(&src).unwrap(), &enc, &e, &Options::default(), &Progress::new()).unwrap();
    let doc = Doc::open_with(&enc, Some("vlasnik")).unwrap();
    let c = content_edit::list(&doc, 0, None).unwrap();
    let red = of_kind(&c, Kind::Path)[0].id.clone();
    let out = tmp("enc-out.pdf");
    let opts = Options { password: Some("vlasnik".into()), ..Default::default() };
    let output = Output { security: OutputSecurity::Keep, ..Default::default() };
    let r = content_edit::apply(doc, &[Edit::Delete { page: 0, id: red }], &out, &opts, &output, &Progress::new()).unwrap();
    assert!(!r.outcome.decrypted);
    assert!(matches!(Doc::open(&out), Err(pdfrust_edit::EditError::Password(_))));
    let again = Doc::open_with(&out, Some("tajna")).unwrap();
    assert!(again.is_encrypted());
    assert_eq!(of_kind(&content_edit::list(&again, 0, None).unwrap(), Kind::Path).len(), 1);
}

#[test]
fn several_edits_in_one_batch() {
    let src = base();
    let c = list(&src);
    let paths = of_kind(&c, Kind::Path);
    let img = of_kind(&c, Kind::Image)[0].clone();
    let hello = by_text(&c, "Hello World").clone();
    let before = render(&src, SCALE);
    let edits = [
        Edit::Delete { page: 0, id: paths[1].id.clone() },
        Edit::Transform { page: 0, id: img.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 50.0] },
        Edit::Transform { page: 0, id: img.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 50.0] },
        Edit::ReplaceText { page: 0, id: hello.id.clone(), text: "Hi".into(), paragraph: false },
        Edit::Transform { page: 0, id: hello.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 0.0, -20.0] },
    ];
    let (out, r) = edit(&src, "batch.pdf", &edits);
    assert_eq!(r.pages, vec![0]);
    let c2 = list(&out);
    assert!(near(of_kind(&c2, Kind::Image)[0].bbox, [100.0, 200.0, 150.0, 250.0], 1e-6), "moves add up");
    let hi = by_text(&c2, "Hi").text.clone().unwrap();
    assert!((hi.start[1] - 680.0).abs() < 1e-6);
    let after = render(&out, SCALE);
    let areas = [paths[1].bbox, img.bbox, [100.0, 200.0, 150.0, 250.0], hello.bbox, [72.0, 670.0, 250.0, 710.0]];
    assert!(same_outside(&before, &after, &areas) > 300_000);
}

#[test]
fn an_embedded_subset_shows_its_own_glyphs_and_substitutes_for_others() {
    let src = write("subset-src.pdf", &one_page("0 0 1 rg 10 10 20 20 re f", "", "", "", Vec::new()));
    let mut wm = pdfrust_edit::Watermark::text("Москва дом");
    wm.rotation = 0.0;
    wm.scale = 0.3;
    let marked = tmp("subset-wm.pdf");
    let o = pdfrust_edit::add_watermark(Doc::open(&src).unwrap(), &wm, &marked, &Options::default(), &Progress::new()).unwrap();
    if o.missing_glyphs {
        eprintln!("skipped: no system font with Cyrillic");
        return;
    }
    let c = list(&marked);
    let form = of_kind(&c, Kind::Form)[0].clone();
    let inner = content_edit::list(&Doc::open(&marked).unwrap(), 0, Some(&form.id)).unwrap();
    let line = inner.objects.iter().find(|o| o.text.as_ref().is_some_and(|t| t.text.contains("Москва"))).expect("the watermark's line").clone();
    let t = line.text.as_ref().unwrap();
    assert_eq!(t.font_subtype, "Type0");
    assert!(t.embedded && t.own_font_editable, "{t:?}");
    let doc = Doc::open(&marked).unwrap();
    // Letters of the subset: the same font; others: a substitute.
    let same = content_edit::plan_text(&doc, 0, &line.id, "Мосвка дом", false).unwrap();
    assert_eq!(same.substitute, None);
    let other = content_edit::plan_text(&doc, 0, &line.id, "Привет", false).unwrap();
    assert!(other.substitute.is_some());
    drop(doc);
    let before = render(&marked, SCALE);
    let (out, r) = edit(&marked, "subset-out.pdf", &[Edit::ReplaceText { page: 0, id: line.id.clone(), text: "Мосвка дом".into(), paragraph: false }]);
    assert!(r.notes.is_empty(), "{:?}", r.notes);
    assert!(text_of(&out).contains("Мосвка дом"), "{:?}", text_of(&out));
    let inner2 = content_edit::list(&Doc::open(&out).unwrap(), 0, Some(&of_kind(&list(&out), Kind::Form)[0].id)).unwrap();
    let l2 = inner2.objects.iter().find(|o| o.text.is_some()).unwrap();
    assert_eq!(l2.text.as_ref().unwrap().font_resource, t.font_resource, "the same font");
    let after = render(&out, SCALE);
    assert!(same_outside(&before, &after, &[line.bbox]) > 400_000);
}

#[test]
fn inline_images_and_shadings_are_objects_too() {
    let mut content = b"q 40 0 0 40 300 300 cm BI /W 2 /H 2 /CS /RGB /BPC 8 ID ".to_vec();
    // (Samples that are text: the page content is built as a string.)
    content.extend(std::iter::repeat_n([0x20u8, 0x20, 0x7E], 4).flatten());
    content.extend_from_slice(b"\nEI Q\nq 100 100 50 50 re W n /Sh1 sh Q\n");
    let sh = "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [100 0 150 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 1 0] /N 1 >> >>";
    let pdf = one_page(&String::from_utf8_lossy(&content), "/Shading << /Sh1 20 0 R >>", "", "", vec![(20, b(sh))]);
    let src = write("inline.pdf", &pdf);
    let c = list(&src);
    let inl = of_kind(&c, Kind::InlineImage)[0].clone();
    assert!(near(inl.bbox, [300.0, 300.0, 340.0, 340.0], 1e-9));
    let shd = of_kind(&c, Kind::Shading)[0].clone();
    assert!(near(shd.bbox, [100.0, 100.0, 150.0, 150.0], 1e-9), "{:?}", shd.bbox);
    assert_eq!(shd.can.recolor, Err(Refusal::ShadingColor));
    let x = content_edit::extract_image(&Doc::open(&src).unwrap(), 0, &inl.id).unwrap();
    assert_eq!(x.ext, "png");
    let before = render(&src, SCALE);
    let (out, _) = edit(&src, "inline-out.pdf", &[
        Edit::Transform { page: 0, id: inl.id.clone(), matrix: [1.0, 0.0, 0.0, 1.0, 100.0, 0.0] },
        Edit::Delete { page: 0, id: shd.id.clone() },
    ]);
    let after = render(&out, SCALE);
    assert_eq!(px(&after, 420.0, 320.0), [0x20, 0x20, 0x7E]);
    assert_eq!(px(&after, 320.0, 320.0), [255, 255, 255]);
    assert_eq!(px(&after, 125.0, 125.0), [255, 255, 255]);
    assert!(same_outside(&before, &after, &[inl.bbox, [400.0, 300.0, 440.0, 340.0], shd.bbox]) > 400_000);
    // Replaced by an image XObject.
    let (out, _) = edit(&src, "inline-new.pdf", &[Edit::ReplaceImage { page: 0, id: inl.id.clone(), data: png_solid(2, 2, [0, 255, 0]) }]);
    let c2 = list(&out);
    assert!(of_kind(&c2, Kind::InlineImage).is_empty());
    assert!(near(of_kind(&c2, Kind::Image)[0].bbox, inl.bbox, 1e-9));
    assert_eq!(px(&render(&out, SCALE), 320.0, 320.0), [0, 255, 0]);
}
