//! Tests of the print-production tools on generated documents.

use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect};

use super::testdoc::*;
use super::*;
use crate::Document;

/// The centre of a region in page space.
fn centre(r: [f32; 4]) -> Point {
    Point::new((r[0] + r[2] / 2.0) as f64 - 5.0, 395.0 - (r[1] + r[3] / 2.0) as f64)
}

/// The overprint parameters ride along with every colour without making
/// it larger (hayro clones colours for every drawing operation).
#[test]
fn colour_keeps_its_size() {
    assert_eq!(std::mem::size_of::<hayro_interpret::color::Color>(), 48);
}

fn doc() -> Arc<Document> {
    Document::from_bytes(Arc::new(print_pdf())).expect("test document opens")
}

fn close(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn page_boxes_in_page_space() {
    let d = doc();
    let b = d.page_boxes(0).unwrap();
    assert_eq!(b.page.width, 290.0);
    assert_eq!(b.page.height, 390.0);
    assert_eq!(b.user_unit, 1.0);
    // Page space: x - 5, 395 - y.
    assert_eq!(b.get(BoxKind::Media).rect, Rect::new(-5.0, -5.0, 295.0, 395.0));
    assert_eq!(b.get(BoxKind::Crop).rect, Rect::new(0.0, 0.0, 290.0, 390.0));
    assert_eq!(b.get(BoxKind::Bleed).rect, Rect::new(5.0, 5.0, 285.0, 385.0));
    assert_eq!(b.get(BoxKind::Trim).rect, Rect::new(14.0, 14.0, 276.0, 376.0));
    assert_eq!(b.get(BoxKind::Art).rect, Rect::new(35.0, 35.0, 255.0, 355.0));
    assert!(b.boxes.iter().all(|x| x.explicit));
    assert!(b.outside_page(b.get(BoxKind::Media)));
    assert!(!b.outside_page(b.get(BoxKind::Trim)));
    let (w, h) = b.get(BoxKind::Trim).size_mm(b.user_unit);
    assert!(close(w, 262.0 * 25.4 / 72.0, 1e-9) && close(h, 362.0 * 25.4 / 72.0, 1e-9));
    // Bleed: 9 pt beyond the trim on every side.
    let g = b.geometry();
    assert!(g.trim_set && g.bleed_set && !g.lacks_bleed());
    assert!(close(g.uniform_bleed().unwrap(), 9.0 * 25.4 / 72.0, 1e-9), "{g:?}");
    assert!(close(g.trim_mm.0, w, 1e-9));

    // Second page: rotated, UserUnit 2, boxes default to the crop box.
    let b = d.page_boxes(1).unwrap();
    assert_eq!(b.rotate, 90);
    assert_eq!(b.user_unit, 2.0);
    // Page space includes /UserUnit: 100 x 200 user units of 2 pt.
    assert_eq!((b.page.width, b.page.height), (200.0, 400.0));
    assert_eq!(b.get(BoxKind::Trim).rect, Rect::new(0.0, 0.0, 200.0, 400.0));
    assert!(!b.get(BoxKind::Trim).explicit && !b.get(BoxKind::Crop).explicit);
    let (w, h) = b.get(BoxKind::Media).size_mm(b.user_unit);
    assert!(close(w, 200.0 * 25.4 / 72.0, 1e-9) && close(h, 400.0 * 25.4 / 72.0, 1e-9), "{w} {h}");
    // No trim or bleed box: the crop box is both, so there is no bleed.
    let g = b.geometry();
    assert!(!g.trim_set && !g.bleed_set && g.lacks_bleed() && g.uniform_bleed() == Some(0.0));
    assert!(!g.same_as(&d.page_boxes(0).unwrap().geometry()));
}

#[test]
fn bleed_is_clipped_to_the_media_box_and_counted_per_side() {
    use pdfrust_core::kurbo::Size;
    let mk = |kind, rect, explicit| PageBox { kind, pdf: rect, rect, explicit };
    let b = PageBoxes {
        boxes: [
            mk(BoxKind::Media, Rect::new(0.0, 0.0, 100.0, 100.0), true),
            mk(BoxKind::Crop, Rect::new(0.0, 0.0, 100.0, 100.0), false),
            // Reaches past the media box on the left.
            mk(BoxKind::Bleed, Rect::new(-20.0, 2.0, 95.0, 98.0), true),
            mk(BoxKind::Trim, Rect::new(10.0, 10.0, 90.0, 90.0), true),
            mk(BoxKind::Art, Rect::new(10.0, 10.0, 90.0, 90.0), false),
        ],
        user_unit: 1.0,
        rotate: 0,
        page: Size::new(100.0, 100.0),
    };
    let g = b.geometry();
    let mm = |pt: f64| pt * 25.4 / 72.0;
    for (got, want) in g.bleed_mm.iter().zip([mm(10.0), mm(8.0), mm(5.0), mm(8.0)]) {
        assert!(close(*got, want, 1e-9), "{g:?}");
    }
    assert!(g.uniform_bleed().is_none() && !g.lacks_bleed());
}

fn render(d: &Document, scale: f64) -> Separations {
    let mut cache = SepCache::new();
    let req = SepRequest { page: 0, region: Rect::new(0.0, 0.0, 290.0, 390.0), scale, max_pixels: 4 << 20 };
    d.separations(&req, &mut cache, &|| false).unwrap()
}

#[test]
fn plates_overprint_and_knockout() {
    let d = doc();
    let s = render(&d, 1.0);
    assert_eq!((s.width, s.height), (290, 390));
    let names: Vec<&str> = s.plates.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Cyan", "Magenta", "Yellow", "Black", "PANTONE 485 C"]);
    let at = |r: [f32; 4]| s.values_at(centre(r)).unwrap();
    let approx = |v: &[f32], want: [f32; 5], what: &str| {
        for (i, (a, b)) in v.iter().zip(want).enumerate() {
            assert!((a - b).abs() < 0.01, "{what}: plate {i} is {a}, expected {b} ({v:?})");
        }
    };
    approx(&at([250.0, 380.0, 10.0, 10.0]), [0.5, 0.0, 0.0, 0.0, 0.0], "background");
    approx(&at(KNOCKOUT_SPOT), [0.0, 0.0, 0.0, 0.0, 0.7], "spot knocks out cyan");
    approx(&at(OVERPRINT_SPOT), [0.5, 0.0, 0.0, 0.0, 0.7], "spot overprints cyan");
    approx(&at(OPM1_MAGENTA), [0.5, 0.6, 0.0, 0.0, 0.0], "OPM 1 keeps cyan");
    approx(&at(OPM0_MAGENTA), [0.0, 0.6, 0.0, 0.0, 0.0], "OPM 0 replaces cyan");
    approx(&at(RICH_BLACK), [0.8, 0.7, 0.7, 1.0, 0.0], "rich black");
    approx(&at(RGB_RED), [0.0, 1.0, 1.0, 0.0, 0.0], "RGB red by formula");
    approx(&at(GRAY), [0.0, 0.0, 0.0, 0.75, 0.0], "gray to black");
    approx(&at(IMAGE), [1.0, 0.2, 0.0, 0.0, 0.0], "CMYK image");
    // The shading: tint = position across it.
    for f in [0.1f32, 0.5, 0.9] {
        let p = Point::new((SHADING[0] + SHADING[2] * f) as f64 - 5.0, 395.0 - (SHADING[1] + SHADING[3] / 2.0) as f64);
        let v = s.values_at(p).unwrap();
        assert!((v[4] - f).abs() < 0.02, "shading at {f}: {v:?}");
        assert!(v[0].abs() < 0.01, "the shading knocks out cyan: {v:?}");
    }
    assert!(s.notes.rgb_converted && s.notes.overprint && !s.notes.cancelled);
    // Total area coverage.
    let tac = s.tac_at(centre(RICH_BLACK)).unwrap();
    assert!((tac - 320.0).abs() < 1.0, "{tac}");
    assert!((s.max_tac() - 320.0).abs() < 1.0);
    // The warning marks exactly the rich black area at 300 %.
    let rgba = s.render_rgba(&[true; 5], false, Some(300.0));
    let marked = rgba.as_chunks::<4>().0.iter().filter(|p| p[0] >= 190 && p[2] >= 190 && p[1] < 70).count();
    assert!((1500..=1700).contains(&marked), "{marked}");
    // A single plate in black: cyan background at 50 %.
    let only_cyan: Vec<bool> = (0..5).map(|i| i == 0).collect();
    let g = s.render_rgba(&only_cyan, true, None);
    let (x, y) = s.pixel_at(Point::new(250.0, 10.0)).unwrap();
    let i = (y * s.width + x) as usize * 4;
    assert!((g[i] as i32 - 128).abs() <= 1, "{}", g[i]);
}

#[test]
fn regions_and_scale_limits() {
    let d = doc();
    let mut cache = SepCache::new();
    // A zoomed-in region: only the knockout spot area, at 4 px per point.
    let c = centre(KNOCKOUT_SPOT);
    let region = Rect::new(c.x - 10.0, c.y - 10.0, c.x + 10.0, c.y + 10.0);
    let s = d.separations(&SepRequest { page: 0, region, scale: 4.0, max_pixels: 4 << 20 }, &mut cache, &|| false).unwrap();
    assert_eq!((s.width, s.height), (80, 80));
    assert!((s.values_at(c).unwrap()[4] - 0.7).abs() < 0.01);
    // The pixel limit lowers the scale.
    let s = d
        .separations(&SepRequest { page: 0, region: Rect::new(0.0, 0.0, 290.0, 390.0), scale: 10.0, max_pixels: 10_000 }, &mut cache, &|| false)
        .unwrap();
    assert!(s.width as u64 * s.height as u64 <= 10_200, "{}x{}", s.width, s.height);
    // Cancelled at once: nothing drawn, and it says so.
    let s = d
        .separations(&SepRequest { page: 0, region: Rect::new(0.0, 0.0, 290.0, 390.0), scale: 1.0, max_pixels: 1 << 20 }, &mut cache, &|| true)
        .unwrap();
    assert!(s.notes.cancelled);
    assert!(s.planes.iter().all(|p| p.iter().all(|v| *v == 0)));
}

#[test]
fn print_info_of_the_test_document() {
    let d = doc();
    let calls = std::cell::Cell::new(0);
    let info = d.print_info(&|_| calls.set(calls.get() + 1), &|| false);
    assert!(calls.get() >= 1);
    assert_eq!(info.pages_done, 2);
    assert_eq!(info.pdfx_version.as_deref(), Some("PDF/X-3:2002"));
    assert_eq!(info.trapped.as_deref(), Some("False"));
    assert_eq!(info.output_intents.len(), 1);
    let oi = &info.output_intents[0];
    assert_eq!(oi.subtype, "GTS_PDFX");
    assert_eq!(oi.condition_identifier.as_deref(), Some("FOGRA39"));
    assert_eq!(oi.info.as_deref(), Some("Coated FOGRA39"));
    let p = oi.profile.as_ref().expect("profile");
    assert_eq!(p.color_space, "CMYK");
    assert!(p.description.as_ref().is_some_and(|d| !d.is_empty()), "{p:?}");
    assert_eq!(info.fonts.len(), 1);
    assert_eq!(info.fonts[0].name, "Helvetica");
    assert!(!info.fonts[0].embedded);
    assert_eq!(info.unembedded_fonts(), 1);
    assert_eq!(info.images.len(), 1);
    let im = &info.images[0];
    assert_eq!(im.pixels, (10, 10));
    assert!(close(im.ppi.0, 7.2, 1e-6) && close(im.ppi.1, 7.2, 1e-6), "{:?}", im.ppi);
    assert!(close(im.size_mm.0, 100.0 * 25.4 / 72.0, 1e-6));
    assert_eq!(im.color_space, "DeviceCMYK");
    assert!(im.low_res());
    assert_eq!(info.low_res_images(), 1);
    assert_eq!(info.spot_colors, ["PANTONE 485 C"]);
    let names: Vec<&str> = info.color_spaces.iter().map(|c| c.0.as_str()).collect();
    for want in ["DeviceCMYK", "DeviceRGB", "DeviceGray", "Separation"] {
        assert!(names.contains(&want), "{want} missing in {names:?}");
    }
}

// ------------------------------------------------- hand-written documents

/// A stream object: `dict` entries (without `/Length`) and the data.
pub(crate) fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    o.extend_from_slice(data);
    o.extend_from_slice(b"\nendstream");
    o
}

/// A PDF of objects 1.. (`objs[0]` is object 1): 1 must be the catalog.
pub(crate) fn raw_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// A one-page 100 x 100 document: objects 1-4 are the catalog, pages, page
/// (with `resources`) and its content; `extra` are objects 5...
pub(crate) fn page_pdf(resources: &str, content: &str, extra: &[Vec<u8>]) -> Arc<Document> {
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> /Contents 4 0 R >>").into_bytes(),
        stream("", content.as_bytes()),
    ];
    objs.extend_from_slice(extra);
    Document::from_bytes(Arc::new(raw_pdf(&objs))).expect("test document opens")
}

pub(crate) fn render_page(d: &Document) -> Separations {
    let mut cache = SepCache::new();
    let req = SepRequest { page: 0, region: Rect::new(0.0, 0.0, 100.0, 100.0), scale: 1.0, max_pixels: 1 << 20 };
    d.separations(&req, &mut cache, &|| false).unwrap()
}

/// Plate values at PDF user space point (x, y) of a 100 x 100 page.
pub(crate) fn at(s: &Separations, x: f64, y: f64) -> Vec<f32> {
    s.values_at(Point::new(x, 100.0 - y)).unwrap()
}

pub(crate) fn near(v: f32, want: f32, what: &str, all: &[f32]) {
    assert!((v - want).abs() < 0.02, "{what}: {v}, expected {want} ({all:?})");
}

#[test]
fn overprinting_gray_marks_only_black() {
    let d = page_pdf(
        "/ExtGState << /OP << /OP true /op true /OPM 1 >> >>",
        "0.5 0 0 0 k 0 0 100 100 re f q /OP gs 0 g 10 10 30 30 re f Q 0 g 60 10 30 30 re f",
        &[],
    );
    let s = render_page(&d);
    let v = at(&s, 25.0, 25.0);
    near(v[0], 0.5, "cyan under overprinting black", &v);
    near(v[3], 1.0, "black", &v);
    let v = at(&s, 75.0, 25.0);
    near(v[0], 0.0, "cyan under knocking-out black", &v);
    near(v[3], 1.0, "black", &v);
    assert!(s.notes.overprint);
}

#[test]
fn registration_reaches_spot_plates_painted_later() {
    let tint = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 0 0 1] /N 1 >>";
    let d = page_pdf(
        &format!("/ColorSpace << /Reg [/Separation /All /DeviceCMYK {tint}] /Spot [/Separation /LateSpot /DeviceCMYK {tint}] >>"),
        "/Reg cs 1 scn 10 10 30 30 re f /Spot cs 0.4 scn 60 10 30 30 re f",
        &[],
    );
    let s = render_page(&d);
    assert_eq!(s.plates.len(), 5, "{:?}", s.plates);
    let v = at(&s, 25.0, 25.0);
    for (i, x) in v.iter().enumerate() {
        near(*x, 1.0, &format!("registration on plate {i}"), &v);
    }
    let v = at(&s, 75.0, 25.0);
    near(v[4], 0.4, "the spot", &v);
}

#[test]
fn transparency_groups_composite_as_a_whole() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency >>",
        b"1 0 0 0 k 0 0 60 60 re f 40 40 60 60 re f",
    );
    let d = page_pdf("/ExtGState << /H << /ca 0.5 /CA 0.5 >> >> /XObject << /Fm 5 0 R >>", "q /H gs /Fm Do Q", &[form]);
    let s = render_page(&d);
    // The overlap is one group at 50 %, not two objects at 50 % (75 %).
    let v = at(&s, 50.0, 50.0);
    near(v[0], 0.5, "overlap", &v);
    near(at(&s, 20.0, 20.0)[0], 0.5, "single", &v);
    assert!((s.max_tac() - 50.0).abs() < 1.0, "{}", s.max_tac());

    // Objects at 50 % each, without a group: 75 % where they overlap.
    let d = page_pdf("/ExtGState << /H << /ca 0.5 >> >>", "/H gs 1 0 0 0 k 0 0 60 60 re f 40 40 60 60 re f", &[]);
    let v = at(&render_page(&d), 50.0, 50.0);
    near(v[0], 0.75, "objects", &v);
}

#[test]
fn isolated_group_overprint_does_not_see_the_page() {
    // An overprinting magenta inside an isolated group knocks out the cyan
    // backdrop (the group's backdrop is transparent); in a non-isolated
    // group it overprints it.
    for (isolated, cyan) in [(true, 0.0), (false, 0.5)] {
        let form = stream(
            &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I {isolated} >> /Resources << /ExtGState << /OP << /OP true /op true /OPM 1 >> >> >>"),
            b"/OP gs 0 1 0 0 k 10 10 30 30 re f",
        );
        let d = page_pdf("/ExtGState << /H << /ca 0.99 >> >> /XObject << /Fm 5 0 R >>", "0.5 0 0 0 k 0 0 100 100 re f q /H gs /Fm Do Q", &[form]);
        let v = at(&render_page(&d), 25.0, 25.0);
        near(v[0], cyan * 0.99 + if isolated { 0.5 * 0.01 } else { 0.0 }, &format!("cyan, isolated {isolated}"), &v);
        near(v[1], 0.99, "magenta", &v);
    }
}

#[test]
fn soft_masks_are_applied() {
    // Luminosity: a 50 % gray mask halves the black.
    let lum = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceGray >>", b"0.5 g 0 0 100 100 re f");
    // Alpha: only where the mask group paints (the left half).
    let alpha = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency >>", b"0 g 0 0 50 100 re f");
    let d = page_pdf(
        "/ExtGState << /L << /SMask << /Type /Mask /S /Luminosity /G 5 0 R >> >> /A << /SMask << /Type /Mask /S /Alpha /G 6 0 R >> >> >>",
        "q /L gs 0 0 0 1 k 0 0 100 50 re f Q q /A gs 1 0 0 0 k 0 50 100 50 re f Q",
        &[lum, alpha],
    );
    let s = render_page(&d);
    let v = at(&s, 50.0, 25.0);
    near(v[3], 0.5, "luminosity mask", &v);
    let v = at(&s, 25.0, 75.0);
    near(v[0], 1.0, "alpha mask inside", &v);
    let v = at(&s, 75.0, 75.0);
    near(v[0], 0.0, "alpha mask outside", &v);
    assert!(s.notes.transparency && !s.notes.soft_mask);
}

#[test]
fn separable_blend_modes() {
    // Backdrop 50 % black, source 80 % black.
    for (mode, want) in [("Normal", 0.8), ("Multiply", 0.9), ("Screen", 0.4), ("Darken", 0.8), ("Lighten", 0.5), ("Difference", 0.7)] {
        let d = page_pdf(
            &format!("/ExtGState << /B << /BM /{mode} >> >>"),
            "0 0 0 0.5 k 0 0 100 100 re f /B gs 0 0 0 0.8 k 10 10 80 80 re f",
            &[],
        );
        let s = render_page(&d);
        let v = at(&s, 50.0, 50.0);
        near(v[3], want, mode, &v);
        assert!(!s.notes.blend_modes, "{mode}");
    }
}

#[test]
fn non_separable_blend_modes_on_cmyk() {
    // Backdrop 50 % black; source 80 % cyan.
    let run = |mode: &str| {
        let d = page_pdf(
            &format!("/ExtGState << /B << /BM /{mode} >> >>"),
            "0 0 0 0.5 k 0 0 100 100 re f /B gs 0.8 0 0 0 k 10 10 80 80 re f",
            &[],
        );
        let s = render_page(&d);
        assert!(!s.notes.blend_modes, "{mode}");
        at(&s, 50.0, 50.0)
    };
    // Luminosity: the backdrop's (neutral) hue at the source's luminosity
    // (0.3 * 0.2 + 0.59 + 0.11 = 0.76: 24 % C, M, Y), the source's K.
    let v = run("Luminosity");
    for p in 0..3 {
        near(v[p], 0.24, "luminosity CMY", &v);
    }
    near(v[3], 0.0, "luminosity K from the source", &v);
    // Hue and Color over a neutral backdrop: stays neutral, K from the
    // backdrop.
    for mode in ["Hue", "Saturation"] {
        let v = run(mode);
        near(v[0] + v[1] + v[2], 0.0, mode, &v);
        near(v[3], 0.5, mode, &v);
    }
    // Color: the source's hue at the backdrop's luminosity; the backdrop's
    // CMY are white (luminosity 1), which only white has: no CMY, K kept.
    let v = run("Color");
    near(v[0] + v[1] + v[2], 0.0, "color", &v);
    near(v[3], 0.5, "color K", &v);
}

#[test]
fn knockout_groups_composite_with_the_initial_backdrop() {
    for (knockout, want) in [(true, 0.5), (false, 0.75)] {
        let form = stream(
            &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /K {knockout} >> /Resources << /ExtGState << /H << /ca 0.5 >> >> >>"),
            b"/H gs 1 0 0 0 k 0 0 60 60 re f 40 40 60 60 re f",
        );
        let d = page_pdf("/XObject << /Fm 5 0 R >>", "/Fm Do", &[form]);
        let s = render_page(&d);
        let v = at(&s, 50.0, 50.0);
        near(v[0], want, &format!("overlap, knockout {knockout}"), &v);
        near(at(&s, 20.0, 20.0)[0], 0.5, "single", &v);
        assert!(!s.notes.knockout);
    }
}

#[test]
fn luminosity_masks_use_the_group_colour_space() {
    // Pure cyan in a gray mask group: gray 1 - 0.3 = 0.7 (in RGB its
    // luminance would be about 0.5).
    let lum = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceGray >>", b"1 0 0 0 k 0 0 100 100 re f");
    let d = page_pdf("/ExtGState << /L << /SMask << /Type /Mask /S /Luminosity /G 5 0 R >> >> >>", "/L gs 0 0 0 1 k 0 0 100 100 re f", &[lum]);
    let v = at(&render_page(&d), 50.0, 50.0);
    near(v[3], 0.7, "gray group luminosity", &v);
    // In a CMYK group: the luminosity of its RGB complement, 0.7 too for
    // cyan (0, 1, 1); 50 % black gives 0.5.
    let lum = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceCMYK >>", b"0 0 0 0.5 k 0 0 100 100 re f");
    let d = page_pdf("/ExtGState << /L << /SMask << /Type /Mask /S /Luminosity /G 5 0 R >> >> >>", "/L gs 0 0 0 1 k 0 0 100 100 re f", &[lum]);
    let v = at(&render_page(&d), 50.0, 50.0);
    near(v[3], 0.5, "CMYK group luminosity", &v);
}

#[test]
fn shading_bbox_background_and_overprint() {
    let pattern = "<< /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 0 10 0] \
        /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0 0] /C1 [1 0 0 0] /N 1 >> /Extend [false false] \
        /Background [0 1 0 0] /BBox [0 0 50 100] >> >>";
    let d = page_pdf(
        &format!("/Pattern << /P {pattern} >> /ExtGState << /OP << /OP true /op true /OPM 1 >> >>"),
        "0 0 0 0.5 k 0 0 100 100 re f /OP gs /Pattern cs /P scn 0 0 100 100 re f",
        &[],
    );
    let s = render_page(&d);
    let v = at(&s, 5.0, 50.0);
    near(v[0], 1.0, "the shading", &v);
    near(v[3], 0.5, "overprinted black under the shading", &v);
    let v = at(&s, 30.0, 50.0);
    near(v[1], 1.0, "the background", &v);
    near(v[0], 0.0, "no cyan in the background", &v);
    let v = at(&s, 75.0, 50.0);
    near(v[0] + v[1], 0.0, "outside the BBox", &v);
    near(v[3], 0.5, "black outside", &v);
}

#[test]
fn uncoloured_tiling_strokes_use_the_stroke_colour() {
    let cell = stream("/PatternType 1 /PaintType 2 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << >>", b"0 0 10 10 re f");
    let d = page_pdf(
        "/ColorSpace << /PC [/Pattern /DeviceCMYK] >> /Pattern << /T 5 0 R >>",
        "/PC cs 0 1 0 0 /T scn /PC CS 1 0 0 0 /T SCN 6 w 50 0 m 50 100 l S",
        &[cell],
    );
    let v = at(&render_page(&d), 50.0, 50.0);
    near(v[0], 1.0, "stroke colour", &v);
    near(v[1], 0.0, "not the fill colour", &v);
}

#[test]
fn preflight_sees_patterns_groups_devicen_images_and_appearance_states() {
    let tint2 = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 0 0 1] /N 1 >>";
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R /OutputIntents [<< /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB) >>] >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceRGB >> \
             /Annots [<< /Type /Annot /Subtype /Widget /Rect [0 0 10 10] /AS /On /AP << /N << /On 8 0 R /Off 8 0 R >> >> >>] \
             /Resources << /Pattern << /T 5 0 R >> /XObject << /Im 6 0 R /Lab 7 0 R /Fm 10 0 R >> >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", b"/Pattern cs /T scn 0 0 50 50 re f q 10 0 0 10 60 60 cm /Im Do Q q 10 0 0 10 80 80 cm /Lab Do Q /Fm Do"),
        stream(
            &format!("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << /ColorSpace << /S [/Separation /TileSpot /DeviceCMYK {tint2}] >> >>"),
            b"/S cs 1 scn 0 0 5 5 re f",
        ),
        stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace [/DeviceN [/InkA /InkB] /DeviceCMYK 12 0 R]",
            b"\xff\x80",
        ),
        stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace [/ICCBased 9 0 R]", b"\x80\x80\x80"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /Font << /F 11 0 R >> >>", b""),
        stream("/N 3", include_bytes!("../../../../vendor/hayro-interpret/assets/LAB.icc")),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceCMYK /I true >>", b"0 0 0 1 k 0 0 1 1 re f"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_vec(),
        stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1 0 1]", b"{ pop pop 0 0 0 1 }"),
    ];
    let d = Document::from_bytes(Arc::new(raw_pdf(&objs))).expect("opens");
    let info = d.print_info(&|_| {}, &|| false);
    assert!(info.spot_colors.contains(&"TileSpot".to_owned()), "tiling pattern spot: {:?}", info.spot_colors);
    for n in ["InkA", "InkB"] {
        assert!(info.spot_colors.contains(&n.to_owned()), "DeviceN image {n}: {:?}", info.spot_colors);
    }
    assert!(info.group_spaces.contains(&"DeviceRGB".to_owned()), "page group: {:?}", info.group_spaces);
    assert!(info.group_spaces.iter().any(|s| s == "DeviceCMYK"), "form group: {:?}", info.group_spaces);
    assert!(info.fonts.iter().any(|f| f.name == "Courier"), "appearance state font: {:?}", info.fonts);
    let lab = info.images.iter().find(|i| i.pixels == (1, 1) && i.color_space.starts_with("ICCBased"));
    assert_eq!(lab.map(|i| i.color_space.as_str()), Some("ICCBased Lab"), "{:?}", info.images);
    assert_eq!(info.output_intents.len(), 1);
    assert_eq!(info.output_intents[0].subtype, "GTS_PDFA1");
}

#[test]
fn degenerate_requests_do_not_panic() {
    let d = doc();
    let mut cache = SepCache::new();
    for (region, scale) in [
        (Rect::new(0.0, 0.0, 290.0, 390.0), f64::NAN),
        (Rect::new(0.0, 0.0, 290.0, 390.0), f64::INFINITY),
        (Rect::new(0.0, 0.0, 290.0, 0.001), 1.0e6),
        (Rect::new(f64::NAN, 0.0, 10.0, 10.0), 1.0),
    ] {
        let _ = d.separations(&SepRequest { page: 0, region, scale, max_pixels: 1 << 20 }, &mut cache, &|| false);
    }
    // A very wide strip stays within the pixel limit.
    let s = d.separations(&SepRequest { page: 0, region: Rect::new(0.0, 0.0, 290.0, 0.5), scale: 1000.0, max_pixels: 1 << 20 }, &mut cache, &|| false).unwrap();
    assert!(s.width as u64 * s.height as u64 <= (1 << 20) + s.width as u64 + s.height as u64 + 1);
}

/// The AVX2 ink mixing of `render_rgba` gives the scalar loop's bytes,
/// exactly, on random planes (sizes that are not multiples of 8, zero and
/// full samples, a plate without an ink colour, plates hidden, the TAC
/// marking).
#[test]
fn render_rgba_simd_is_bit_identical() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for (w, h, planes) in [(37u32, 11u32, 5usize), (8, 1, 1), (3, 2, 2), (64, 64, 8), (1, 1, 0)] {
        let n = (w * h) as usize;
        let plates: Vec<PlateInfo> = (0..planes.saturating_sub(1))
            .map(|i| PlateInfo { name: format!("P{i}"), process: None, rgb: [next() as u8, next() as u8, next() as u8], alternate: None })
            .collect();
        let data: Vec<Vec<u8>> = (0..planes)
            .map(|_| {
                (0..n)
                    .map(|_| match next() % 5 {
                        0 => 0,
                        1 => 255,
                        _ => next() as u8,
                    })
                    .collect()
            })
            .collect();
        let s = Separations {
            page: 0,
            region: Rect::new(0.0, 0.0, w as f64, h as f64),
            scale: 1.0,
            width: w,
            height: h,
            plates,
            planes: data,
            notes: Notes::default(),
            tac_max: 0.0,
            gamut: None,
        };
        let mut shown = vec![true; planes];
        if planes > 2 {
            shown[1] = false;
        }
        for (shown, gray, tac) in [(vec![true; planes], false, None), (shown.clone(), false, Some(180.0)), (shown, true, None)] {
            let fast = s.render_rgba(&shown, gray, tac);
            let slow = s.render_rgba_scalar(&shown, gray, tac);
            assert_eq!(fast, slow, "{w}x{h}, {planes} planes, gray {gray}, tac {tac:?}");
        }
    }
    #[cfg(target_arch = "x86_64")]
    eprintln!("AVX2: {}", std::is_x86_feature_detected!("avx2"));
}

/// Text knockout (`/TK`): transparent glyphs of one text object that
/// overlap knock each other out (the overlap has the glyphs' own 50 %),
/// across runs and within one; with `/TK false` they composite (75 %).
#[test]
fn text_knockout_in_separations() {
    let font = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
    let max_cyan = |gs: &str, text: &str| {
        let d = page_pdf(
            &format!("{font} /ExtGState << /H << /ca 0.5 >> /HF << /ca 0.5 /TK false >> >>"),
            &format!("/{gs} gs 1 0 0 0 k BT /F1 80 Tf 30 20 Td {text} ET"),
            &[],
        );
        let s = render_page(&d);
        s.planes[0].iter().copied().max().unwrap_or(0) as f32 / 255.0
    };
    // Two runs at the same place (`0 0 Td` goes back to the line start).
    let runs = "(I) Tj 0 0 Td (I) Tj";
    // One run whose second glyph is moved back onto the first.
    let one = "[(I) 278 (I)] TJ";
    for text in [runs, one] {
        let ko = max_cyan("H", text);
        assert!((ko - 0.5).abs() < 0.03, "{text}: knockout {ko}");
        let no = max_cyan("HF", text);
        assert!((no - 0.75).abs() < 0.03, "{text}: no knockout {no}");
    }
    // Opaque text is not put in a group: the same as before.
    let d = page_pdf(font, "1 0 0 0 k BT /F1 80 Tf 30 20 Td (I) Tj 0 0 Td (I) Tj ET", &[]);
    let s = render_page(&d);
    assert!(!s.notes.transparency);
}
