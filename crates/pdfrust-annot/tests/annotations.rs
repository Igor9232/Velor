//! The annotation toolkit end to end: every type made through the API,
//! saved as an incremental update, opened again (with a new session, and
//! rendered with hayro), and checked: properties, geometry, appearances,
//! pixels in the right place; edits, copy and paste, replay of steps.

use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, Name, Stream};
use pdf_writer::{Content, Finish, Name as WName, Pdf, Rect as WRect, Ref, Str};
use pdfrust_annot::*;
use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};
use pdfrust_scene::Document;

const LINE: &str = "The quick brown fox jumps over the lazy dog";

/// `pages` A4-ish pages with a line of text; page 2 (if any) has `/Rotate 90`.
fn make_doc(pages: usize) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let font = Ref::new(3);
    pdf.type1_font(font).base_font(WName(b"Helvetica"));
    let ids: Vec<Ref> = (0..pages).map(|i| Ref::new(10 + 2 * i as i32)).collect();
    for (i, &id) in ids.iter().enumerate() {
        let content = Ref::new(11 + 2 * i as i32);
        let mut c = Content::new();
        c.begin_text();
        c.set_font(WName(b"F1"), 14.0);
        c.next_line(72.0, 720.0);
        c.show(Str(LINE.as_bytes()));
        c.end_text();
        pdf.stream(content, &c.finish().into_vec());
        let mut p = pdf.page(id);
        p.media_box(WRect::new(0.0, 0.0, 612.0, 792.0)).parent(tree).contents(content);
        p.resources().fonts().pair(WName(b"F1"), font);
        if i == 1 {
            p.rotate(90);
        }
        p.finish();
    }
    pdf.pages(tree).kids(ids.iter().copied()).count(pages as i32);
    pdf.catalog(catalog).pages(tree);
    pdf.finish()
}

fn open(bytes: Vec<u8>) -> Arc<Document> {
    Document::from_bytes(Arc::new(bytes)).expect("a valid PDF")
}

fn saved(original: &[u8], s: &EditSession) -> Vec<u8> {
    let mut v = original.to_vec();
    v.extend_from_slice(&s.update_bytes());
    v
}

/// The page rendered by hayro at 1 pixel per point: (width, height, RGBA).
fn render(bytes: &[u8], page: usize) -> (usize, usize, Vec<u8>) {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(bytes.to_vec())).unwrap();
    let pages = pdf.pages();
    let cache = RenderCache::new();
    let pix = hayro::render(
        &pages[page],
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings { x_scale: 1.0, y_scale: 1.0, bg_color: WHITE },
    );
    (pix.width() as usize, pix.height() as usize, pix.data_as_u8_slice().to_vec())
}

/// Pixels in `r` (page space) that are not white.
fn inked(img: &(usize, usize, Vec<u8>), r: Rect) -> usize {
    let (w, h, d) = img;
    let mut n = 0;
    for y in (r.y0.max(0.0) as usize)..(r.y1.min(*h as f64) as usize) {
        for x in (r.x0.max(0.0) as usize)..(r.x1.min(*w as f64) as usize) {
            let p = &d[(y * w + x) * 4..(y * w + x) * 4 + 3];
            if p.iter().any(|&c| c < 200) {
                n += 1;
            }
        }
    }
    n
}

/// The mean colour of non-white pixels in `r`.
fn mean_ink(img: &(usize, usize, Vec<u8>), r: Rect) -> [f64; 3] {
    let (w, h, d) = img;
    let (mut s, mut n) = ([0.0; 3], 0.0);
    for y in (r.y0.max(0.0) as usize)..(r.y1.min(*h as f64) as usize) {
        for x in (r.x0.max(0.0) as usize)..(r.x1.min(*w as f64) as usize) {
            let p = &d[(y * w + x) * 4..(y * w + x) * 4 + 3];
            if p.iter().any(|&c| c < 200) {
                for k in 0..3 {
                    s[k] += p[k] as f64;
                }
                n += 1.0;
            }
        }
    }
    if n > 0.0 {
        s.map(|v| v / n)
    } else {
        [255.0; 3]
    }
}

fn page_annots<'a>(pdf: &'a hayro_syntax::Pdf, page: usize) -> Vec<Dict<'a>> {
    pdf.pages()[page].raw().get::<Array<'_>>(b"Annots").map_or_else(Vec::new, |a| a.iter::<Dict<'_>>().collect())
}

fn name_of(d: &Dict<'_>, key: &[u8]) -> String {
    d.get::<Name<'_>>(key).map_or_else(String::new, |n| String::from_utf8_lossy(n.as_ref()).into_owned())
}

fn text_of(d: &Dict<'_>, key: &[u8]) -> String {
    d.get::<hayro_syntax::object::String<'_>>(key).map_or_else(String::new, |s| pdfrust_annot::obj::decode_text(s.as_bytes()))
}

/// Every annotation has what other readers need: an appearance stream,
/// `/Rect`, `/F` Print, `/M`, `/NM`, `/T`, `/C`.
fn check_required(d: &Dict<'_>) {
    let st = name_of(d, b"Subtype");
    let ap = d.get::<Dict<'_>>(b"AP").unwrap_or_else(|| panic!("{st}: no /AP"));
    let n = ap.get::<Stream<'_>>(b"N").unwrap_or_else(|| panic!("{st}: no /AP /N stream"));
    assert!(n.dict().get::<Array<'_>>(b"BBox").is_some(), "{st}: appearance /BBox");
    assert_eq!(d.get::<Array<'_>>(b"Rect").map(|a| a.iter::<f64>().count()), Some(4), "{st}: /Rect");
    assert!(d.get::<i64>(b"F").unwrap_or(0) & 4 != 0, "{st}: printed");
    if st != "Link" {
        assert!(text_of(d, b"M").starts_with("D:"), "{st}: /M");
        assert!(!text_of(d, b"NM").is_empty(), "{st}: /NM");
        assert!(!text_of(d, b"T").is_empty(), "{st}: /T");
        assert!(d.get::<Array<'_>>(b"C").is_some(), "{st}: /C");
    }
    assert!(d.get::<Dict<'_>>(b"BS").is_some() || d.get::<Array<'_>>(b"Border").is_some() || st == "Text", "{st}: border");
}

fn near(a: Point, b: Point) -> bool {
    (a - b).hypot() < 0.05
}

fn session(bytes: &[u8]) -> EditSession {
    std::env::set_var("PDFRUST_AUTHOR", "Tester");
    EditSession::new(open(bytes.to_vec())).unwrap()
}

const RED: [f32; 3] = [0.9, 0.1, 0.1];
const BLUE: [f32; 3] = [0.1, 0.2, 0.9];

#[test]
fn shapes_lines_and_measurements_round_trip_and_render() {
    let original = make_doc(2);
    let mut s = session(&original);
    let mut arrow = ShapeSpec::arrow(0, Point::new(100.0, 200.0), Point::new(300.0, 200.0), RED);
    arrow.endings = [LineEnding::Circle, LineEnding::ClosedArrow];
    arrow.interior = Some(BLUE);
    arrow.border = Border::solid(2.0);
    arrow.leader = Leader { length: 10.0, extension: 4.0, offset: 2.0 };
    let line = s.add_shape(&arrow).unwrap();
    let mut sq = ShapeSpec::rect(0, Rect::new(100.0, 300.0, 200.0, 380.0), BLUE);
    sq.interior = Some([1.0, 1.0, 0.0]);
    sq.border = Border::dashed(3.0, &[4.0, 2.0]);
    let square = s.add_shape(&sq).unwrap();
    let circle = s.add_shape(&ShapeSpec::ellipse(0, Rect::new(300.0, 300.0, 420.0, 360.0), RED)).unwrap();
    let mut csq = ShapeSpec::rect(0, Rect::new(450.0, 300.0, 550.0, 380.0), RED);
    csq.border = Border::cloudy(1.0, 2.0);
    let cloudy_sq = s.add_shape(&csq).unwrap();
    let tri = vec![Point::new(100.0, 500.0), Point::new(200.0, 450.0), Point::new(220.0, 560.0)];
    let polygon = s.add_shape(&ShapeSpec::polygon(0, tri.clone(), BLUE)).unwrap();
    let mut pl = ShapeSpec::polyline(0, vec![Point::new(300.0, 450.0), Point::new(350.0, 520.0), Point::new(420.0, 470.0)], RED);
    pl.endings = [LineEnding::Slash, LineEnding::OpenArrow];
    let polyline = s.add_shape(&pl).unwrap();
    let cloud = s.add_shape(&ShapeSpec::cloud(0, vec![Point::new(450.0, 450.0), Point::new(560.0, 450.0), Point::new(560.0, 540.0), Point::new(450.0, 540.0)], RED)).unwrap();
    // 1 mm of paper = 0.1 m; a 72 pt line is 25.4 mm = 2.54 m.
    let scale = MeasureScale { decimal_comma: true, ..MeasureScale::per_mm(0.1, "m") };
    let dim = s.add_shape(&ShapeSpec::line(0, Point::new(100.0, 650.0), Point::new(172.0, 650.0), BLUE).measured(scale.clone())).unwrap();
    let area = s
        .add_shape(&ShapeSpec::polygon(0, vec![Point::new(300.0, 600.0), Point::new(372.0, 600.0), Point::new(372.0, 672.0), Point::new(300.0, 672.0)], BLUE).measured(scale.clone()))
        .unwrap();
    // Every line ending.
    for (i, e) in LineEnding::ALL.iter().enumerate() {
        let y = 60.0 + i as f64 * 12.0;
        let mut l = ShapeSpec::line(0, Point::new(450.0, y), Point::new(560.0, y), RED);
        l.endings = [*e, *e];
        s.add_shape(&l).unwrap();
    }

    let bytes = saved(&original, &s);
    let doc = open(bytes.clone());
    let pdf = doc.pdf();
    let annots = page_annots(pdf, 0);
    assert_eq!(annots.len(), 9 + LineEnding::ALL.len());
    for d in &annots {
        check_required(d);
    }
    let lines: Vec<&Dict<'_>> = annots.iter().filter(|d| name_of(d, b"Subtype") == "Line").collect();
    let le: Vec<String> = lines[0].get::<Array<'_>>(b"LE").unwrap().iter::<Name<'_>>().map(|n| String::from_utf8_lossy(n.as_ref()).into_owned()).collect();
    assert_eq!(le, ["Circle", "ClosedArrow"]);
    let dimd = annots.iter().find(|d| name_of(d, b"IT") == "LineDimension").expect("a dimension line");
    assert_eq!(text_of(dimd, b"Contents"), "2,54 m");
    assert!(dimd.get::<Dict<'_>>(b"Measure").is_some());
    let aread = annots.iter().find(|d| name_of(d, b"IT") == "PolygonDimension").expect("an area");
    assert_eq!(text_of(aread, b"Contents"), "6,45 m²");
    let cl = annots.iter().find(|d| d.get::<Dict<'_>>(b"BE").is_some() && name_of(d, b"Subtype") == "Square").unwrap();
    assert_eq!(cl.get::<Array<'_>>(b"RD").unwrap().iter::<f64>().count(), 4);

    // Read back with a new session: the same properties.
    let s2 = session(&bytes);
    let get = |id| s2.annotation(0, id).unwrap();
    let a = get(line);
    let Shape::Line { start, end } = a.shape else { panic!("{:?}", a.shape) };
    assert!(near(start, Point::new(100.0, 200.0)) && near(end, Point::new(300.0, 200.0)));
    assert_eq!(a.endings, [LineEnding::Circle, LineEnding::ClosedArrow]);
    assert_eq!(a.interior, Some(BLUE));
    assert!((a.border.width - 2.0).abs() < 1e-6);
    assert!((a.leader.length - 10.0).abs() < 1e-6 && (a.leader.extension - 4.0).abs() < 1e-6);
    let a = get(square);
    let Shape::Box { inner } = a.shape else { panic!() };
    assert!((inner.x0 - 100.0).abs() < 0.01 && (inner.y1 - 380.0).abs() < 0.01, "{inner:?}");
    assert_eq!(a.border.style, BorderStyle::Dashed);
    assert_eq!(a.border.dash, vec![4.0, 2.0]);
    let a = get(cloudy_sq);
    let Shape::Box { inner } = a.shape else { panic!() };
    assert!((inner.x0 - 450.0).abs() < 0.01 && (inner.y0 - 300.0).abs() < 0.01, "cloudy square keeps its box: {inner:?}");
    assert_eq!(a.border.cloudy, Some(2.0));
    let a = get(polygon);
    let Shape::Path { points, closed: true } = &a.shape else { panic!() };
    assert!(points.iter().zip(&tri).all(|(p, q)| near(*p, *q)));
    assert_eq!(get(polyline).endings, [LineEnding::Slash, LineEnding::OpenArrow]);
    assert_eq!(get(cloud).border.cloudy, Some(1.0));
    assert_eq!(get(circle).subtype, Subtype::Circle);
    let d = get(dim);
    assert_eq!(d.measure.as_ref().map(|m| m.unit.as_str()), Some("m"));
    assert!((d.measure.as_ref().unwrap().factor - scale.factor).abs() < 1e-9);
    assert_eq!(measured_value(&get(area)).map(|(v, a)| ((v * 100.0).round() / 100.0, a)), Some((6.45, true)));

    // Rendered: the arrow's line, the square's fill and border, the cloud.
    let img = render(&bytes, 0);
    // The line is drawn 10 pt to the side (leader), clockwise in user space:
    // downwards on an upright page in user space = +y in page space.
    assert!(inked(&img, Rect::new(180.0, 207.0, 220.0, 213.0)) > 40, "the leader-offset line");
    assert_eq!(inked(&img, Rect::new(180.0, 195.0, 220.0, 198.0)), 0, "not where the end points are");
    let fill = mean_ink(&img, Rect::new(130.0, 320.0, 170.0, 360.0));
    assert!(fill[0] > 200.0 && fill[1] > 200.0 && fill[2] < 80.0, "yellow fill: {fill:?}");
    assert!(inked(&img, Rect::new(440.0, 290.0, 450.0, 390.0)) > 20, "the cloud's bumps outside its box");
    assert!(inked(&img, Rect::new(100.0, 635.0, 175.0, 665.0)) > 50, "dimension line with its caption");
}

#[test]
fn editing_moves_resizes_recolours_and_replays() {
    let original = make_doc(2);
    let mut s = session(&original);
    let sq = s.add_shape(&ShapeSpec::rect(0, Rect::new(100.0, 100.0, 200.0, 150.0), BLUE)).unwrap();
    let ln = s.add_shape(&ShapeSpec::line(0, Point::new(100.0, 300.0), Point::new(200.0, 300.0), RED)).unwrap();
    let a = s.annotation(0, sq).unwrap();
    // Move, resize from the lower right corner, colour, opacity, border.
    s.edit_annotation(0, sq, &a.moved(Vec2::new(50.0, 20.0))).unwrap();
    let a = s.annotation(0, sq).unwrap();
    let br = a.handles().into_iter().find(|(h, _)| *h == Handle::BottomRight).unwrap().1;
    assert!(near(br, Point::new(250.0, 170.0)), "{br:?}");
    let edit = a.resize(Handle::BottomRight, Point::new(300.0, 220.0), false);
    s.edit_annotation(0, sq, &edit).unwrap();
    s.edit_annotation_many(
        0,
        sq,
        &[AnnotEdit::Color(Some([0.0, 0.6, 0.0])), AnnotEdit::Interior(Some([1.0, 0.8, 0.8])), AnnotEdit::Opacity(0.5), AnnotEdit::BorderWidth(4.0), AnnotEdit::Cloudy(Some(1.0))],
    )
    .unwrap();
    let a = s.annotation(0, sq).unwrap();
    let Shape::Box { inner } = a.shape else { panic!() };
    assert!((inner.x0 - 150.0).abs() < 0.01 && (inner.y0 - 120.0).abs() < 0.01 && (inner.x1 - 300.0).abs() < 0.01 && (inner.y1 - 220.0).abs() < 0.01, "{inner:?}");
    assert_eq!(a.opacity, 0.5);
    assert_eq!(a.border.cloudy, Some(1.0));
    // A line: one end dragged, then turned by 90 degrees about its centre.
    s.edit_annotation(0, ln, &AnnotEdit::MoveVertex { index: 1, to: Point::new(300.0, 300.0) }).unwrap();
    s.edit_annotation(0, ln, &AnnotEdit::Rotate(90.0)).unwrap();
    let Shape::Line { start, end } = s.annotation(0, ln).unwrap().shape else { panic!() };
    assert!(near(start, Point::new(200.0, 400.0)) && near(end, Point::new(200.0, 200.0)), "{start:?} {end:?}");
    // Squares do not turn.
    assert!(s.edit_annotation(0, sq, &AnnotEdit::Rotate(10.0)).is_err());
    // Locked: geometry is refused, text is allowed.
    s.edit_annotation(0, sq, &AnnotEdit::Flag { flag: annot_flags::LOCKED as u32, on: true }).unwrap();
    assert!(s.edit_annotation(0, sq, &AnnotEdit::Transform(Affine::translate((5.0, 5.0)))).is_err());
    s.edit_annotation(0, sq, &AnnotEdit::Contents("Zaključano: čćđšž".into())).unwrap();
    s.edit_annotation(0, sq, &AnnotEdit::Author("Ana Šimić".into())).unwrap_err();
    s.edit_annotation(0, sq, &AnnotEdit::Flag { flag: annot_flags::LOCKED as u32, on: false }).unwrap();
    s.edit_annotation(0, sq, &AnnotEdit::Author("Ana Šimić".into())).unwrap();
    s.edit_annotation(0, sq, &AnnotEdit::Subject("Pregled".into())).unwrap();

    // Order: the square to the front, then back.
    let order = |s: &EditSession| s.list_annotations(0).iter().map(|a| a.id).collect::<Vec<_>>();
    assert_eq!(order(&s), vec![sq, ln]);
    s.reorder_annotation(0, sq, Order::Front).unwrap();
    assert_eq!(order(&s), vec![ln, sq]);
    s.reorder_annotation(0, sq, Order::Backward).unwrap();
    assert_eq!(order(&s), vec![sq, ln]);

    // Duplicate, copy to the turned page, paste there.
    let dup = s.duplicate_annotation(0, sq, Vec2::new(0.0, 200.0)).unwrap();
    let blob = s.copy_annotation(0, sq).unwrap();
    assert_eq!(clip_info(&blob).unwrap().subtype, "Square");
    let pasted = s.paste_annotation(1, &blob, Some(Point::new(300.0, 300.0))).unwrap();
    let d = s.annotation(0, dup).unwrap();
    assert!((d.geometry_bounds().center() - Point::new(225.0, 370.0)).hypot() < 0.01);
    assert_ne!(d.name, s.annotation(0, sq).unwrap().name);
    let p = s.annotation(1, pasted).unwrap();
    assert!((p.geometry_bounds().center() - Point::new(300.0, 300.0)).hypot() < 0.01, "{:?}", p.geometry_bounds());
    let Shape::Box { inner } = p.shape else { panic!() };
    assert!((inner.width() - 150.0).abs() < 0.01 && (inner.height() - 100.0).abs() < 0.01, "same size as shown on the turned page: {inner:?}");
    assert_eq!(p.author, "Ana Šimić");

    // Saved and reopened: what the session showed.
    let bytes = saved(&original, &s);
    let s2 = session(&bytes);
    let back = s2.annotation(0, sq).unwrap();
    assert_eq!(back.contents, "Zaključano: čćđšž");
    assert_eq!(back.author, "Ana Šimić");
    assert_eq!(back.subject, "Pregled");
    assert_eq!(back.color, Some([0.0, 0.6, 0.0]));
    assert_eq!(back.interior, Some([1.0, 0.8, 0.8]));
    let Shape::Box { inner } = back.shape else { panic!() };
    assert!((inner.x0 - 150.0).abs() < 0.01 && (inner.y1 - 220.0).abs() < 0.01, "{inner:?}");
    for d in page_annots(open(bytes.clone()).pdf(), 1) {
        check_required(&d);
    }
    let img = render(&bytes, 1);
    assert!(inked(&img, Rect::new(220.0, 245.0, 380.0, 355.0)) > 500, "the pasted square on the turned page");

    // Replay: the same steps on a fresh session give the same objects.
    let steps = vec![
        AnnotOp::Shape(ShapeSpec::rect(0, Rect::new(100.0, 100.0, 200.0, 150.0), BLUE)),
        AnnotOp::Edit { page: 0, id: (0, 0), edits: vec![] },
    ];
    let run = |steps: &[AnnotOp]| {
        let mut s = session(&original);
        let id = steps[0].run(&mut s).unwrap().unwrap();
        let op = AnnotOp::Edit { page: 0, id, edits: vec![AnnotEdit::Transform(Affine::translate((10.0, 0.0))), AnnotEdit::Color(Some(RED))] };
        op.run(&mut s).unwrap();
        AnnotOp::Duplicate { page: 0, id, offset: Vec2::new(0.0, 50.0) }.run(&mut s).unwrap();
        (id, s.object_count(), s.list_annotations(0).iter().map(|a| (a.id, a.rect)).collect::<Vec<_>>())
    };
    assert_eq!(run(&steps), run(&steps));
}

#[test]
fn hit_testing_is_precise() {
    let original = make_doc(1);
    let mut s = session(&original);
    let ln = s.add_shape(&ShapeSpec::line(0, Point::new(100.0, 100.0), Point::new(300.0, 300.0), RED)).unwrap();
    let open_sq = s.add_shape(&ShapeSpec::rect(0, Rect::new(350.0, 100.0, 450.0, 200.0), RED)).unwrap();
    let mut filled = ShapeSpec::ellipse(0, Rect::new(350.0, 300.0, 450.0, 400.0), RED);
    filled.interior = Some(BLUE);
    let circ = s.add_shape(&filled).unwrap();
    let ink = s.add_ink(0, &[vec![Point::new(100.0, 500.0), Point::new(200.0, 500.0)]], BLUE, 2.0).unwrap();
    let hl = s.add_markup(0, Markup::Highlight, &[Rect::new(100.0, 600.0, 300.0, 615.0)], COLORS[0]).unwrap();
    let hit = |p: Point| s.hit_annotation(0, p, 2.0, false).map(|(a, _)| a.id);
    assert_eq!(hit(Point::new(200.0, 201.0)), Some(ln), "near the diagonal");
    assert_eq!(hit(Point::new(200.0, 230.0)), None, "inside the line's box, far from it");
    assert_eq!(hit(Point::new(400.0, 150.0)), None, "inside an unfilled square");
    assert_eq!(hit(Point::new(350.5, 150.0)), Some(open_sq), "on its border");
    assert_eq!(hit(Point::new(400.0, 350.0)), Some(circ), "inside a filled circle");
    assert_eq!(hit(Point::new(352.0, 302.0)), None, "the circle's corner is outside the ellipse");
    assert_eq!(hit(Point::new(150.0, 501.5)), Some(ink));
    assert_eq!(hit(Point::new(150.0, 510.0)), None);
    assert_eq!(hit(Point::new(200.0, 607.0)), Some(hl));
    // Handles.
    let a = s.annotation(0, ln).unwrap();
    assert_eq!(a.handle_at(Point::new(299.0, 299.0), 3.0), Some(Handle::Vertex(1)));
    let sq = s.annotation(0, open_sq).unwrap();
    assert_eq!(sq.handle_at(Point::new(450.0, 150.0), 3.0), Some(Handle::Right));
}

#[test]
fn text_markup_squiggly_carets_and_replacements() {
    let original = make_doc(2);
    let doc = open(original.clone());
    let mut s = session(&original);
    let rects = doc.page_text(0).unwrap().range_rects(4..9);
    let sq = s.add_squiggly(0, &rects, RED).unwrap();
    let caret = s.add_caret(0, &CaretSpec { at: Point::new(300.0, 80.0), size: 14.0, color: BLUE, contents: "umetni ovo".into() }).unwrap();
    let strike = doc.page_text(0).unwrap().range_rects(10..15);
    let after = Point::new(strike[0].x1, strike[0].y1);
    let (c, so) = s.add_replacement(0, &strike, &CaretSpec { at: after, size: 14.0, color: RED, contents: "crvena".into() }).unwrap();
    // Squiggly and replacement on the turned page too.
    let rects2 = doc.page_text(1).unwrap().range_rects(0..3);
    s.add_squiggly(1, &rects2, RED).unwrap();
    let bytes = saved(&original, &s);
    let s2 = session(&bytes);
    let a = s2.annotation(0, sq).unwrap();
    assert_eq!(a.subtype, Subtype::Squiggly);
    let Shape::Quads(q) = &a.shape else { panic!() };
    assert!(near(q[0][0], Point::new(rects[0].x0, rects[0].y0)));
    let ca = s2.annotation(0, caret).unwrap();
    assert_eq!(ca.contents, "umetni ovo");
    assert!(ca.popup.is_some());
    let so = s2.annotation(0, so).unwrap();
    assert_eq!(so.in_reply_to, Some(c));
    assert_eq!(so.reply_type.as_deref(), Some("Group"));
    let comments = s2.comments(0);
    let rc = comments.iter().find(|x| x.id == c).unwrap();
    assert_eq!(rc.group, vec![so.id], "the strike-out is grouped with its caret");
    assert!(!comments.iter().any(|x| x.id == so.id));
    let pdf = open(bytes.clone());
    for d in page_annots(pdf.pdf(), 0).iter().filter(|d| name_of(d, b"Subtype") != "Popup") {
        check_required(d);
        assert!(d.get::<Array<'_>>(b"RD").is_some() || name_of(d, b"Subtype") != "Caret");
    }
    let img = render(&bytes, 0);
    let r = rects[0];
    // The wave sits low in the line box, in red.
    let ink = mean_ink(&img, Rect::new(r.x0, r.y1 - r.height() * 0.3, r.x1, r.y1 + 1.0));
    assert!(ink[0] > ink[2] + 60.0, "red squiggle: {ink:?}");
    assert!(inked(&img, Rect::new(292.0, 70.0, 308.0, 84.0)) > 10, "the caret");
}

#[test]
fn free_text_boxes_typewriter_and_callouts_in_croatian() {
    let original = make_doc(2);
    let mut s = session(&original);
    let style = TextStyle { size: 14.0, color: [0.0, 0.0, 0.8], bold: true, ..Default::default() };
    let text = "Čačak, Đakovo i Šibenik: žuta ćuprija";
    let mut boxed = FreeTextSpec::text_box(0, Rect::new(100.0, 100.0, 300.0, 200.0), text, style);
    boxed.fill = Some([1.0, 1.0, 0.85]);
    boxed.border_color = Some(RED);
    let b = s.add_free_text(&boxed).unwrap();
    let tw = s.add_free_text(&FreeTextSpec::typewriter(0, Point::new(100.0, 300.0), "Plain WinAnsi text", TextStyle::default())).unwrap();
    let co = s.add_free_text(&FreeTextSpec::callout(0, Rect::new(350.0, 400.0, 550.0, 450.0), Point::new(200.0, 500.0), "Oblačić", TextStyle::default())).unwrap();
    let turned = s.add_free_text(&FreeTextSpec::text_box(1, Rect::new(100.0, 100.0, 250.0, 140.0), "Na okrenutoj stranici", TextStyle::default())).unwrap();

    let bytes = saved(&original, &s);
    let doc = open(bytes.clone());
    let annots = page_annots(doc.pdf(), 0);
    for d in &annots {
        check_required(d);
    }
    let bd = &annots[0];
    assert_eq!(name_of(bd, b"Subtype"), "FreeText");
    let da = text_of(bd, b"DA");
    assert!(da.contains("/HeBo 14 Tf") && da.contains("0 0 0.8 rg") && da.contains("0.9 0.1 0.1 RG"), "{da}");
    let ds = text_of(bd, b"DS");
    assert!(ds.contains("14pt") && ds.contains("#0000CC") && ds.contains("bold"), "{ds}");
    let rc = text_of(bd, b"RC");
    assert!(rc.contains("Čačak") && rc.contains("font-weight:bold"), "{rc}");
    assert_eq!(rich_text_plain(&rc), text);
    assert_eq!(text_of(bd, b"Contents"), text);
    // The Croatian letters need an embedded font: a Type0 or a standard font
    // with extra glyphs; the WinAnsi text uses a standard font.
    let font_of = |d: &Dict<'_>| {
        let n = d.get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
        let f = n.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap().get::<Dict<'_>>(b"F1").unwrap();
        (name_of(&f, b"Subtype"), f.get::<Dict<'_>>(b"Encoding").is_some() || name_of(&f, b"Subtype") == "Type0")
    };
    let (sub, special) = font_of(bd);
    assert!(sub == "Type0" || special, "Croatian text: {sub}");
    assert_eq!(font_of(&annots[1]).0, "Type1");
    assert_eq!(name_of(&annots[1], b"IT"), "FreeTextTypeWriter");
    assert_eq!(name_of(&annots[2], b"IT"), "FreeTextCallout");
    assert_eq!(annots[2].get::<Array<'_>>(b"CL").unwrap().iter::<f64>().count(), 4);

    let s2 = session(&bytes);
    let a = s2.annotation(0, b).unwrap();
    let Shape::Box { inner } = a.shape else { panic!() };
    assert!((inner.x0 - 100.0).abs() < 0.01 && (inner.y1 - 200.0).abs() < 0.01, "{inner:?}");
    let t = a.text.unwrap();
    assert!(t.bold && (t.size - 14.0).abs() < 1e-6 && t.color == [0.0, 0.0, 0.8]);
    assert_eq!(a.interior, Some([1.0, 1.0, 0.85]));
    assert_eq!(a.color, Some(RED));
    let c = s2.annotation(0, co).unwrap();
    assert!(near(c.callout[0], Point::new(200.0, 500.0)));
    assert_eq!(c.endings[0], LineEnding::OpenArrow);
    let t1 = s2.annotation(1, turned).unwrap();
    let Shape::Box { inner } = t1.shape else { panic!() };
    assert!((inner.width() - 150.0).abs() < 0.01 && (inner.height() - 40.0).abs() < 0.01, "upright as shown on the turned page: {inner:?}");
    assert_eq!(t1.rotation, 0.0);
    let twa = s2.annotation(0, tw).unwrap();
    assert!(twa.rect.width() > 50.0 && twa.rect.height() > 10.0, "the typewriter box fits its text");

    let img = render(&bytes, 0);
    assert!(inked(&img, Rect::new(102.0, 102.0, 298.0, 140.0)) > 100, "the box's text");
    let ink = mean_ink(&img, Rect::new(105.0, 105.0, 295.0, 135.0));
    assert!(ink[2] > ink[0] + 40.0, "blue text: {ink:?}");
    assert!(inked(&img, Rect::new(195.0, 470.0, 360.0, 505.0)) > 40, "the callout line");
    let img1 = render(&bytes, 1);
    assert!(inked(&img1, Rect::new(100.0, 100.0, 250.0, 140.0)) > 50, "text on the turned page");

    // Edits: new text, style, rotation; the rich text follows.
    let mut s3 = session(&bytes);
    s3.edit_annotation(0, b, &AnnotEdit::Contents("Novi tekst: đak".into())).unwrap();
    s3.edit_annotation(0, b, &AnnotEdit::Align(Align::Center)).unwrap();
    s3.edit_annotation(0, b, &AnnotEdit::Rotate(30.0)).unwrap();
    assert!(s3.edit_annotation(0, co, &AnnotEdit::Rotate(30.0)).is_err(), "callouts do not turn");
    assert!(s3.set_annotation_text(tw, "Duži tekst pisaćeg stroja"));
    let bytes3 = saved(&bytes, &s3);
    let s4 = session(&bytes3);
    let a = s4.annotation(0, b).unwrap();
    assert_eq!(a.contents, "Novi tekst: đak");
    assert_eq!(rich_text_plain(a.rich_text.as_deref().unwrap()), "Novi tekst: đak");
    assert!((a.rotation - 30.0).abs() < 1e-6, "{}", a.rotation);
    let Shape::Box { inner } = a.shape else { panic!() };
    assert!((inner.width() - 200.0).abs() < 0.05 && (inner.height() - 100.0).abs() < 0.05, "the turned box keeps its size: {inner:?}");
    assert_eq!(a.text.unwrap().align, Align::Center);
    assert!(s4.annotation(0, tw).unwrap().rect.width() > twa.rect.width());
}

/// A small RGBA PNG: left half opaque red, right half transparent.
fn png_bytes() -> Vec<u8> {
    let (w, h) = (8u32, 4u32);
    let mut data = Vec::new();
    for _ in 0..h {
        for x in 0..w {
            data.extend_from_slice(if x < w / 2 { &[255, 0, 0, 255] } else { &[0, 0, 255, 0] });
        }
    }
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&data).unwrap();
    }
    out
}

#[test]
fn stamps_images_pages_and_signatures() {
    let original = make_doc(2);
    let mut s = session(&original);
    let mut appr = StampSpec::new(0, Point::new(200.0, 150.0), StampName::Approved);
    appr.label = Some("Odobreno – čćđšž".into());
    let approved = s.add_stamp(&appr).unwrap();
    let t = StampTime { year: 2026, month: 11, day: 22, hour: 14, minute: 5 };
    let dynamic = s.add_stamp(&StampSpec::dynamic(0, Point::new(200.0, 260.0), StampName::Draft, "Igor", &t, DateStyle::Croatian)).unwrap();
    for (i, n) in StampName::ALL.iter().enumerate() {
        s.add_stamp(&StampSpec::new(1, Point::new(150.0 + (i % 2) as f64 * 250.0, 80.0 + (i / 2) as f64 * 60.0), *n)).unwrap();
    }
    let img = s.add_image_stamp(0, Rect::new(350.0, 100.0, 510.0, 300.0), &png_bytes(), None).unwrap();
    let page_stamp = s.add_pdf_stamp(0, Rect::new(100.0, 400.0, 200.0, 600.0), &make_doc(1)).unwrap();
    let sig = SignatureBlob::from_strokes(&[vec![Point::new(0.0, 10.0), Point::new(30.0, 0.0), Point::new(60.0, 20.0)]], 2.0).unwrap();
    let sig = SignatureBlob::from_bytes(&sig.to_bytes()).unwrap();
    let sg = s.add_signature(0, Rect::new(350.0, 500.0, 500.0, 560.0), &sig, BLUE).unwrap();

    let bytes = saved(&original, &s);
    let doc = open(bytes.clone());
    for p in 0..2 {
        for d in page_annots(doc.pdf(), p) {
            check_required(&d);
        }
    }
    let annots = page_annots(doc.pdf(), 0);
    assert_eq!(name_of(&annots[0], b"Name"), "Approved");
    let ap = annots[2].get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let xo = ap.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"XObject").unwrap();
    let im = xo.get::<Stream<'_>>(b"Im0").unwrap();
    assert!(im.dict().get::<Stream<'_>>(b"SMask").is_some(), "the PNG's transparency is a soft mask");
    assert_eq!(name_of(&annots[2], b"IT"), "StampImage");

    let s2 = session(&bytes);
    let a = s2.annotation(0, approved).unwrap();
    assert_eq!(a.stamp.as_ref().unwrap().label, "Odobreno – čćđšž");
    assert_eq!(a.icon.as_deref(), Some("Approved"));
    let d = s2.annotation(0, dynamic).unwrap();
    assert_eq!(d.stamp.as_ref().unwrap().sub.as_deref(), Some("Igor, 22.11.2026. 14:05"));
    let im = s2.annotation(0, img).unwrap();
    let Shape::Box { inner } = im.shape else { panic!() };
    assert!((inner.width() / inner.height() - 2.0).abs() < 0.01, "the image keeps its proportions: {inner:?}");
    assert!(s2.annotation(0, page_stamp).is_some() && s2.annotation(0, sg).is_some());

    let pix = render(&bytes, 0);
    assert!(inked(&pix, Rect::new(150.0, 135.0, 250.0, 165.0)) > 100, "the approved stamp");
    let ink = mean_ink(&pix, Rect::new(140.0, 130.0, 260.0, 170.0));
    assert!(ink[1] > ink[0] && ink[1] > ink[2], "green: {ink:?}");
    // The image: red on the left, the transparent right half shows the page.
    let left = mean_ink(&pix, Rect::new(360.0, 165.0, 420.0, 235.0));
    assert!(left[0] > 200.0 && left[1] < 60.0, "{left:?}");
    assert_eq!(inked(&pix, Rect::new(440.0, 165.0, 500.0, 235.0)), 0, "transparent");
    assert!(inked(&pix, Rect::new(100.0, 400.0, 200.0, 600.0)) > 5, "the imported page's text");
    assert!(inked(&pix, Rect::new(350.0, 500.0, 500.0, 560.0)) > 30, "the signature");
    let pix1 = render(&bytes, 1);
    assert!(inked(&pix1, Rect::new(0.0, 0.0, 792.0, 612.0)) > 2000, "all standard stamps drawn");

    // A stamp turns, recolours (drawn again) and the image fades (wrapped).
    let mut s3 = session(&bytes);
    s3.edit_annotation(0, approved, &AnnotEdit::Rotate(15.0)).unwrap();
    s3.edit_annotation(0, approved, &AnnotEdit::Color(Some(RED))).unwrap();
    s3.edit_annotation(0, img, &AnnotEdit::Opacity(0.4)).unwrap();
    s3.edit_annotation(0, img, &AnnotEdit::Rotate(90.0)).unwrap();
    let b3 = saved(&bytes, &s3);
    let s4 = session(&b3);
    let a = s4.annotation(0, approved).unwrap();
    assert!((a.rotation - 15.0).abs() < 1e-6);
    let im = s4.annotation(0, img).unwrap();
    assert!((im.rotation - 90.0).abs() < 1e-6, "{}", im.rotation);
    let Shape::Box { inner } = im.shape else { panic!() };
    assert!((inner.width() / inner.height() - 2.0).abs() < 0.01, "turned, same box: {inner:?}");
    let pix = render(&b3, 0);
    let red = mean_ink(&pix, Rect::new(140.0, 120.0, 260.0, 180.0));
    assert!(red[0] > red[1] + 40.0, "recoloured red: {red:?}");
}

#[test]
fn comments_replies_states_and_filters() {
    let original = make_doc(1);
    let mut s = session(&original);
    let hl = s.add_markup(0, Markup::Highlight, &[Rect::new(72.0, 60.0, 200.0, 76.0)], COLORS[0]).unwrap();
    let sq = s.add_shape(&ShapeSpec::rect(0, Rect::new(100.0, 300.0, 200.0, 400.0), RED)).unwrap();
    s.set_comment(0, hl, "Provjeriti ovaj dio — čćđšž").unwrap();
    let r1 = s.add_reply(0, hl, "Slažem se").unwrap();
    let r2 = s.add_reply(0, r1, "Odgovor na odgovor").unwrap();
    let st = s.set_review_state(0, hl, StateModel::Review, "Accepted").unwrap();
    // The same author again: the state changes in place.
    assert_eq!(s.set_review_state(0, hl, StateModel::Review, "Completed").unwrap(), st);
    s.set_review_state(0, hl, StateModel::Marked, "Marked").unwrap();
    assert!(s.set_review_state(0, hl, StateModel::Review, "Maybe").is_err());
    s.ensure_popup(0, sq).unwrap();

    let bytes = saved(&original, &s);
    let doc = open(bytes.clone());
    for d in page_annots(doc.pdf(), 0).iter().filter(|d| name_of(d, b"Subtype") != "Popup") {
        check_required(d);
    }
    let s2 = session(&bytes);
    let list = s2.comments(0);
    assert_eq!(list.iter().map(|c| c.id).collect::<Vec<_>>(), vec![hl, sq], "top to bottom, no replies at the top level");
    let c = &list[0];
    assert_eq!(c.contents, "Provjeriti ovaj dio — čćđšž");
    assert_eq!(rich_text_plain(c.rich_text.as_deref().unwrap()), c.contents);
    assert_eq!(c.replies.len(), 1);
    assert_eq!(c.replies[0].id, r1);
    assert_eq!(c.replies[0].replies[0].id, r2);
    assert_eq!(c.reply_count(), 2);
    assert_eq!(c.review_state(), Some("Completed"));
    assert!(c.is_marked_by("Tester"));
    assert!(c.modified_unix.is_some());
    assert!(s2.annotation(0, hl).unwrap().popup.is_some(), "a commented markup gets a popup");
    // Replies and states are not drawn, not hit.
    assert!(s2.hit_annotation(0, Point::new(73.0, 61.0), 1.0, false).is_some_and(|(a, _)| a.id == hl));
    assert!(s2.annotation(0, st).unwrap().is_hidden());
    // Filters.
    let f = |f: CommentFilter| filter_comments(&list, &f).iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(f(CommentFilter { types: vec![Subtype::Square], ..Default::default() }), vec![sq]);
    assert_eq!(f(CommentFilter { states: vec!["Completed".into()], ..Default::default() }), vec![hl]);
    assert_eq!(f(CommentFilter { states: vec!["None".into()], ..Default::default() }), vec![sq]);
    assert_eq!(f(CommentFilter { text: "ODGOVOR NA".into(), ..Default::default() }), vec![hl], "found in a reply");
    assert_eq!(f(CommentFilter { authors: vec!["Nobody".into()], ..Default::default() }), Vec::<Id>::new());
    assert_eq!(comment_authors(&list), vec!["Tester".to_string()]);
    let mut by_type = list.clone();
    sort_comments(&mut by_type, CommentSort::Type);
    assert_eq!(by_type[0].subtype, Subtype::Highlight);
    // Deleting the comment takes its replies and states with it.
    let mut s3 = session(&bytes);
    assert!(s3.delete_annotation(0, hl));
    assert!(s3.list_annotations(0).iter().all(|a| a.in_reply_to.is_none()));
    assert_eq!(s3.comments(0).len(), 1);
}

#[test]
fn redaction_marks_and_links() {
    let original = make_doc(2);
    let doc = open(original.clone());
    let mut s = session(&original);
    let found = doc.page_text(0).unwrap().range_rects(4..15);
    let style = RedactStyle { overlay_text: "UKLONJENO".into(), ..Default::default() };
    let red = s.add_redaction_rects(0, &found, &style).unwrap();
    let uri = s.add_link(0, Rect::new(100.0, 300.0, 200.0, 320.0), &LinkTarget::Uri("https://example.com/".into()), &LinkStyle { width: 1.0, ..Default::default() }).unwrap();
    let goto = s
        .add_link(0, Rect::new(100.0, 350.0, 200.0, 370.0), &LinkTarget::Page { page: 1, fit: Fit::Xyz { at: Point::new(0.0, 0.0), zoom: None } }, &LinkStyle::default())
        .unwrap();
    let bytes = saved(&original, &s);
    let pdf = open(bytes.clone());
    for d in page_annots(pdf.pdf(), 0) {
        check_required(&d);
    }
    let rd = &page_annots(pdf.pdf(), 0)[0];
    assert_eq!(name_of(rd, b"Subtype"), "Redact");
    assert_eq!(text_of(rd, b"OverlayText"), "UKLONJENO");
    assert!(rd.get::<Stream<'_>>(b"RO").is_some(), "the overlay appearance");
    let s2 = session(&bytes);
    let regions = s2.redaction_regions(0);
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].id, red);
    // User space: the page is upright, y flipped.
    let q = regions[0].quads[0];
    assert!((q[0].x - found[0].x0).abs() < 0.01 && (q[0].y - (792.0 - found[0].y0)).abs() < 0.01, "{q:?}");
    assert_eq!(regions[0].interior, Some([0.0, 0.0, 0.0]));
    let links = s2.links(0);
    assert_eq!(links.len(), 2);
    assert_eq!(s2.annotation(0, uri).unwrap().link, Some(LinkTarget::Uri("https://example.com/".into())));
    let g = s2.annotation(0, goto).unwrap();
    let Some(LinkTarget::Page { page: 1, fit: Fit::Xyz { at, .. } }) = g.link else { panic!("{:?}", g.link) };
    assert!(near(at, Point::new(0.0, 0.0)), "{at:?}");
    // The links work in the reader.
    assert_eq!(open(bytes.clone()).page_links(0).len(), 2);
    let img = render(&bytes, 0);
    assert!(inked(&img, Rect::new(99.0, 299.0, 201.0, 301.0)) > 50, "the link's border");
    // The redaction preview is an outline: the text under it still shows.
    let r = found[0];
    assert!(inked(&img, Rect::new(r.x0 + 2.0, r.y0 + 2.0, r.x1 - 2.0, r.y1 - 2.0)) > 20);
    // Edit and delete.
    let mut s3 = session(&bytes);
    s3.edit_annotation(0, uri, &AnnotEdit::Link(LinkTarget::Uri("https://example.org/".into()))).unwrap();
    assert!(s3.delete_annotation(0, goto));
    assert_eq!(s3.links(0).len(), 1);
    assert_eq!(s3.links(0)[0].link, Some(LinkTarget::Uri("https://example.org/".into())));
}

/// Markup made with an opacity (`/CA`, drawn with it); locked annotations
/// refuse deleting, moving and restyling unless forced.
#[test]
fn markup_opacity_and_locked_annotations() {
    let original = make_doc(1);
    let doc = open(original.clone());
    let mut s = session(&original);
    let rects = doc.page_text(0).unwrap().range_rects(4..9);
    let hl = s.add_markup_with_opacity(0, Markup::Highlight, &rects, RED, 0.4).unwrap();
    let ul = s.add_markup_with_opacity(0, Markup::Underline, &rects, BLUE, 0.5).unwrap();
    let st = s.add_markup_with_opacity(0, Markup::StrikeOut, &rects, BLUE, 1.0).unwrap();
    let sq = s.add_squiggly_with_opacity(0, &rects, RED, 0.25).unwrap();
    let bytes = saved(&original, &s);
    let s2 = session(&bytes);
    assert_eq!(s2.annotation(0, hl).unwrap().opacity, 0.4);
    assert_eq!(s2.annotation(0, ul).unwrap().opacity, 0.5);
    assert_eq!(s2.annotation(0, st).unwrap().opacity, 1.0);
    assert_eq!(s2.annotation(0, sq).unwrap().opacity, 0.25);
    // The highlight is lighter than one at full opacity.
    let mut full = session(&original);
    full.add_markup(0, Markup::Highlight, &rects, RED).unwrap();
    let r = rects[0];
    let ink = |b: &[u8]| mean_ink(&render(b, 0), Rect::new(r.x0 + 1.0, r.y0 + 1.0, r.x1 - 1.0, r.y1 - 1.0));
    let (light, dark) = (ink(&bytes), ink(&saved(&original, &full)));
    assert!(light[1] > dark[1] + 30.0, "{light:?} {dark:?}");

    // Locked: delete, move and restyle are refused; forced, they work.
    s.edit_annotation(0, ul, &AnnotEdit::Flag { flag: annot_flags::LOCKED as u32, on: true }).unwrap();
    assert!(!s.delete_annotation(0, ul));
    assert_eq!(s.delete_annotation_checked(0, ul, false), Err("the annotation is locked".into()));
    let a = s.annotation(0, ul).unwrap();
    assert!(s.edit_annotation(0, ul, &a.moved(Vec2::new(5.0, 5.0))).is_err());
    assert!(s.edit_annotation_checked(0, ul, &a.moved(Vec2::new(5.0, 5.0)), false).is_err());
    s.edit_annotation_checked(0, ul, &AnnotEdit::Opacity(0.8), true).unwrap();
    assert_eq!(s.annotation(0, ul).unwrap().opacity, 0.8);
    s.delete_annotation_checked(0, ul, true).unwrap();
    assert!(s.annotation(0, ul).is_none());
    // Unlocked ones are deleted as before.
    assert!(s.delete_annotation(0, st));
    assert!(s.delete_annotation_checked(0, st, false).is_err(), "already gone");
}
