//! The print test document (shared by the tests and `pdfrust-cli gen-print-test`).
//! Regions are user space x, y, w, h; the crop box starts at 5, 5 and the
//! page is 390 high, so page space is (x - 5, 395 - y).

#![allow(dead_code)]

use pdf_writer::types::{FunctionShadingType, OutputIntentSubtype, OverprintMode};
use pdf_writer::writers::{ColorSpace, ExtGraphicsState};
use pdf_writer::{Content, Finish, Name, Pdf, Rect as PRect, Ref, Str, TextStr};

pub const SPOT: &[u8] = b"PANTONE 485 C";

/// Regions of the first page (user space x, y, w, h; the crop box starts at
/// 5, 5 and the page is 390 high, so page space is (x - 5, 395 - y)).
pub const KNOCKOUT_SPOT: [f32; 4] = [20.0, 300.0, 40.0, 40.0];
pub const OVERPRINT_SPOT: [f32; 4] = [80.0, 300.0, 40.0, 40.0];
pub const OPM1_MAGENTA: [f32; 4] = [140.0, 300.0, 40.0, 40.0];
pub const OPM0_MAGENTA: [f32; 4] = [200.0, 300.0, 40.0, 40.0];
pub const RICH_BLACK: [f32; 4] = [20.0, 230.0, 40.0, 40.0];
pub const RGB_RED: [f32; 4] = [80.0, 230.0, 40.0, 40.0];
pub const GRAY: [f32; 4] = [140.0, 230.0, 40.0, 40.0];
pub const IMAGE: [f32; 4] = [20.0, 100.0, 100.0, 100.0];
pub const SHADING: [f32; 4] = [150.0, 100.0, 100.0, 40.0];

fn rect(c: &mut Content, r: [f32; 4]) {
    c.rect(r[0], r[1], r[2], r[3]);
    c.fill_nonzero();
}

fn spot_space(cs: ColorSpace<'_>) {
    let mut sep = cs.separation(Name(SPOT));
    sep.alternate_color_space().device_cmyk();
    sep.tint_exponential().domain([0.0, 1.0]).c0([0.0, 0.0, 0.0, 0.0]).c1([0.0, 0.6, 1.0, 0.0]).n(1.0);
}

/// A print test document: page boxes, a spot colour with and without
/// overprint, overprint mode, rich black, RGB and gray objects, a low
/// resolution CMYK image, a spot colour shading, an unembedded font, an
/// output intent and a PDF/X version; a second page with `/UserUnit 2` and
/// `/Rotate 90`.
pub fn print_pdf() -> Vec<u8> {
    let mut pdf = Pdf::new();
    let (catalog, pages, p1, p2, c1, c2) = (Ref::new(1), Ref::new(2), Ref::new(3), Ref::new(4), Ref::new(5), Ref::new(6));
    let (font, image, icc, info, spot_cs, shading, func) =
        (Ref::new(7), Ref::new(8), Ref::new(9), Ref::new(10), Ref::new(11), Ref::new(12), Ref::new(13));

    let mut cat = pdf.catalog(catalog);
    cat.pages(pages);
    cat.output_intents()
        .push()
        .subtype(OutputIntentSubtype::PDFX)
        .output_condition_identifier(TextStr("FOGRA39"))
        .info(TextStr("Coated FOGRA39"))
        .dest_output_profile(icc);
    cat.finish();
    pdf.pages(pages).kids([p1, p2]).count(2);

    let mut page = pdf.page(p1);
    page.parent(pages)
        .media_box(PRect::new(0.0, 0.0, 300.0, 400.0))
        .crop_box(PRect::new(5.0, 5.0, 295.0, 395.0))
        .bleed_box(PRect::new(10.0, 10.0, 290.0, 390.0))
        .trim_box(PRect::new(19.0, 19.0, 281.0, 381.0))
        .art_box(PRect::new(40.0, 40.0, 260.0, 360.0))
        .contents(c1);
    let mut res = page.resources();
    res.color_spaces().pair(Name(b"Spot"), spot_cs);
    {
        let mut gs = res.ext_g_states();
        gs.insert(Name(b"OP1")).start::<ExtGraphicsState>().overprint(true).overprint_fill(true).overprint_mode(OverprintMode::IgnoreZeroChannel);
        gs.insert(Name(b"OP0")).start::<ExtGraphicsState>().overprint(true).overprint_fill(true).overprint_mode(OverprintMode::OverrideAllColorants);
    }
    res.x_objects().pair(Name(b"Im1"), image);
    res.fonts().pair(Name(b"F1"), font);
    res.shadings().pair(Name(b"Sh1"), shading);
    res.finish();
    page.finish();

    let mut page = pdf.page(p2);
    page.parent(pages).media_box(PRect::new(0.0, 0.0, 200.0, 100.0)).user_unit(2.0).contents(c2);
    page.pair(Name(b"Rotate"), 90);
    page.finish();

    let mut c = Content::new();
    // Background: 50 % cyan over the whole page.
    c.set_fill_cmyk(0.5, 0.0, 0.0, 0.0);
    rect(&mut c, [0.0, 0.0, 300.0, 400.0]);
    // The spot colour knocks out, then overprints.
    c.set_fill_color_space(Name(b"Spot"));
    c.set_fill_color([0.7]);
    rect(&mut c, KNOCKOUT_SPOT);
    c.save_state();
    c.set_parameters(Name(b"OP1"));
    rect(&mut c, OVERPRINT_SPOT);
    // Magenta overprinting with /OPM 1 (cyan stays) and /OPM 0 (cyan goes).
    c.set_fill_cmyk(0.0, 0.6, 0.0, 0.0);
    rect(&mut c, OPM1_MAGENTA);
    c.set_parameters(Name(b"OP0"));
    rect(&mut c, OPM0_MAGENTA);
    c.restore_state();
    c.set_fill_cmyk(0.8, 0.7, 0.7, 1.0);
    rect(&mut c, RICH_BLACK);
    c.set_fill_rgb(1.0, 0.0, 0.0);
    rect(&mut c, RGB_RED);
    c.set_fill_gray(0.25);
    rect(&mut c, GRAY);
    // A 10 x 10 pixel image over 100 pt: 7.2 ppi.
    c.save_state();
    c.transform([IMAGE[2], 0.0, 0.0, IMAGE[3], IMAGE[0], IMAGE[1]]);
    c.x_object(Name(b"Im1"));
    c.restore_state();
    // The spot colour from 0 to 100 % left to right.
    c.save_state();
    c.rect(SHADING[0], SHADING[1], SHADING[2], SHADING[3]);
    c.clip_nonzero();
    c.end_path();
    c.shading(Name(b"Sh1"));
    c.restore_state();
    c.begin_text();
    c.set_fill_gray(0.0);
    c.set_font(Name(b"F1"), 10.0);
    c.next_line(20.0, 30.0);
    c.show(Str(b"Print test"));
    c.end_text();
    pdf.stream(c1, &c.finish().into_vec());
    pdf.stream(c2, &Content::new().finish().into_vec());

    pdf.type1_font(font).base_font(Name(b"Helvetica"));
    // Cyan 100 %, magenta 20 % in every pixel.
    let pixels: Vec<u8> = (0..100).flat_map(|_| [255u8, 51, 0, 0]).collect();
    let mut img = pdf.image_xobject(image, &pixels);
    img.width(10).height(10).bits_per_component(8);
    img.color_space().device_cmyk();
    img.finish();
    let profile = include_bytes!("../../../../vendor/hayro-interpret/assets/CGATS001Compat-v2-micro.icc");
    pdf.icc_profile(icc, profile).n(4);
    spot_space(pdf.indirect(spot_cs).start::<ColorSpace>());
    let mut sh = pdf.function_shading(shading);
    sh.shading_type(FunctionShadingType::Axial);
    sh.insert(Name(b"ColorSpace")).primitive(spot_cs);
    sh.coords([SHADING[0], 0.0, SHADING[0] + SHADING[2], 0.0]).function(func).extend([true, true]);
    sh.finish();
    pdf.exponential_function(func).domain([0.0, 1.0]).c0([0.0]).c1([1.0]).n(1.0);
    let mut di = pdf.document_info(info);
    di.title(TextStr("Print test"));
    di.pair(Name(b"GTS_PDFXVersion"), TextStr("PDF/X-3:2002"));
    di.pair(Name(b"Trapped"), Name(b"False"));
    di.finish();
    pdf.finish()
}

