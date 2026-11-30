//! Interactive forms end to end: FDF / XFDF / CSV exchange, calculations
//! and formatting, field limits, tab order, XFA, flattening, button actions
//! and the form designer. Documents are written by hand in memory, changed
//! through the API, saved as an incremental update and opened again.

use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, ObjectIdentifier, Stream};
use pdfrust_annot::exchange::ExportOptions;
use pdfrust_annot::{EditSession, Trigger, XAnnot, XPopup, XfaError, XfaKind, XfaSaveMode};
use pdfrust_scene::Document;

fn raw_pdf(objs: &[(u32, String)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let max = objs.iter().map(|o| o.0).max().unwrap();
    let mut offs = vec![None; max as usize + 1];
    for (n, body) in objs {
        offs[*n as usize] = Some(out.len());
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", max + 1).as_bytes());
    for (i, o) in offs.iter().enumerate() {
        let e = match o {
            Some(o) => format!("{o:010} 00000 n\r\n"),
            None => format!("0000000000 {:05} f\r\n", if i == 0 { 65535 } else { 0 }),
        };
        out.extend_from_slice(e.as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", max + 1).as_bytes());
    out
}

/// A one-page form. `fields`: the roots; `annots`: the page's widgets;
/// `objs`: their objects; `form`: more AcroForm entries; `page`: more
/// page entries.
fn form_doc(fields: &[u32], annots: &[u32], objs: &[(u32, &str)], form: &str, page: &str) -> Vec<u8> {
    let refs = |v: &[u32]| v.iter().map(|n| format!("{n} 0 R")).collect::<Vec<_>>().join(" ");
    let content = "BT /F1 12 Tf 72 740 Td (Obrazac) Tj ET";
    let mut all: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R >>".into()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [{}] {page} >>",
                refs(annots)
            ),
        ),
        (4, format!("<< /Fields [{}] /DR << /Font << /Helv 5 0 R >> >> /DA (/Helv 0 Tf 0 g) {form} >>", refs(fields))),
        (5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        (6, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())),
    ];
    all.extend(objs.iter().map(|(n, b)| (*n, b.to_string())));
    raw_pdf(&all)
}

fn open(bytes: Vec<u8>) -> Arc<Document> {
    Document::from_bytes(Arc::new(bytes)).expect("a valid PDF")
}

fn saved(original: &[u8], s: &EditSession) -> Vec<u8> {
    let mut b = original.to_vec();
    b.extend_from_slice(&s.update_bytes());
    b
}

fn reopen(original: &[u8], s: &EditSession) -> (Vec<u8>, EditSession) {
    let b = saved(original, s);
    let s2 = EditSession::new(open(b.clone())).unwrap();
    (b, s2)
}

fn fi(s: &mut EditSession, name: &str) -> usize {
    s.field_by_name(name).unwrap_or_else(|| panic!("field {name}"))
}

fn value(s: &mut EditSession, name: &str) -> String {
    let i = fi(s, name);
    s.forms().fields[i].value.clone()
}

const W: &str = "/Type /Annot /Subtype /Widget /P 3 0 R /F 4";
const EMPTY_AP: &str = "<< /Type /XObject /Subtype /Form /BBox [0 0 12 12] /Length 0 >>\nstream\n\nendstream";

/// The main test form.
fn the_form() -> Vec<u8> {
    let objs: Vec<(u32, String)> = vec![
        (10, format!("<< {W} /FT /Tx /T (ime) /TU (Ime i prezime) /DA (/Helv 12 Tf 0 g) /Rect [50 700 250 720] >>")),
        (11, format!("<< {W} /FT /Btn /T (pristanak) /V /Off /AS /Off /AP << /N << /Yes 40 0 R /Off 41 0 R >> >> /Rect [50 670 62 682] >>")),
        (12, "<< /FT /Btn /Ff 49152 /T (boja) /Kids [13 0 R 14 0 R] >>".into()),
        (13, format!("<< {W} /Parent 12 0 R /AS /Off /AP << /N << /crvena 40 0 R /Off 41 0 R >> >> /Rect [300 670 312 682] >>")),
        (14, format!("<< {W} /Parent 12 0 R /AS /Off /AP << /N << /plava 40 0 R /Off 41 0 R >> >> /Rect [330 670 342 682] >>")),
        (
            15,
            format!("<< {W} /FT /Ch /Ff 2097152 /T (jezici) /Opt [[(hr) (Hrvatski)] [(en) (English)] [(de) (Deutsch)]] /DA (/Helv 10 Tf 0 g) /Rect [50 560 200 620] >>"),
        ),
        (16, format!("<< {W} /FT /Tx /Ff 8192 /T (lozinka) /V (tajna) /Rect [300 700 400 720] >>")),
        (17, format!("<< {W} /FT /Tx /T (kolicina) /DA (/Helv 10 Tf 0 g) /Rect [50 500 150 520] >>")),
        (18, format!("<< {W} /FT /Tx /T (cijena) /DA (/Helv 10 Tf 0 g) /Rect [200 500 300 520] >>")),
        (
            19,
            format!(
                "<< {W} /FT /Tx /Ff 1 /T (ukupno) /DA (/Helv 10 Tf 0 g) /Rect [350 500 450 520] /AA << /C << /S /JavaScript /JS (AFSimple_Calculate(\"PRD\", new Array (\"kolicina\", \"cijena\"));) >> /F << /S /JavaScript /JS (AFNumber_Format(2, 2, 0, 0, \" \\\\u20AC\", false);) >> /K << /S /JavaScript /JS (AFNumber_Keystroke(2, 2, 0, 0, \"\", false);) >> >> >>"
            ),
        ),
        (
            20,
            format!("<< {W} /FT /Tx /Ff 1 /T (porez) /Rect [470 500 560 520] /AA << /C << /S /JavaScript /JS (event.value = this.getField\\(\"ukupno\"\\).value * 0.25;) >> >> >>"),
        ),
        (
            21,
            format!("<< {W} /FT /Tx /T (datum) /Rect [50 450 150 470] /AA << /F << /S /JavaScript /JS (AFDate_FormatEx\\(\"dd.mm.yyyy\"\\);) >> /K << /S /JavaScript /JS (AFDate_KeystrokeEx\\(\"dd.mm.yyyy\"\\);) >> >> >>"),
        ),
        (
            22,
            format!("<< {W} /FT /Tx /T (postotak) /Rect [200 450 300 470] /AA << /V << /S /JavaScript /JS (AFRange_Validate\\(true, 0, true, 100\\);) >> /K << /S /JavaScript /JS (AFNumber_Keystroke\\(0, 0, 0, 0, \"\", true\\);) >> >> >>"),
        ),
        (23, format!("<< {W} /FT /Tx /T (skripta) /Rect [350 450 450 470] /AA << /C << /S /JavaScript /JS (app.alert\\(1\\);) >> >> >>")),
        (24, format!("<< {W} /FT /Tx /Ff 2 /T (obavezno) /Rect [50 400 150 420] >>")),
        (40, EMPTY_AP.to_string()),
        (41, EMPTY_AP.to_string()),
    ];
    let objs: Vec<(u32, &str)> = objs.iter().map(|(n, s)| (*n, s.as_str())).collect();
    let roots = [10, 11, 12, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24];
    let widgets = [10, 11, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24];
    form_doc(&roots, &widgets, &objs, "/CO [19 0 R 20 0 R]", "/Tabs /R")
}

fn fill(s: &mut EditSession) {
    let i = fi(s, "ime");
    s.set_field_value(i, "Đurđica Šoštarić-Čavić").unwrap();
    let i = fi(s, "pristanak");
    s.set_field_checked(i, 0, true).unwrap();
    let i = fi(s, "boja");
    s.set_field_checked(i, 1, true).unwrap();
    let i = fi(s, "jezici");
    s.set_field_values(i, &["hr", "de"]).unwrap();
}

fn check_filled(s: &mut EditSession) {
    assert_eq!(value(s, "ime"), "Đurđica Šoštarić-Čavić");
    assert_eq!(value(s, "pristanak"), "Yes");
    assert_eq!(value(s, "boja"), "plava");
    let i = fi(s, "jezici");
    assert_eq!(s.forms().fields[i].values, vec!["hr".to_string(), "de".to_string()]);
}

// ----------------------------------------------------------- exchange

#[test]
fn fdf_round_trip_of_field_values() {
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    fill(&mut s);
    let fdf = s.export_fdf(&ExportOptions { file_name: Some("obrazac.pdf".into()), ..Default::default() });
    assert!(fdf.starts_with(b"%FDF-1.2"));
    assert!(!fdf.windows(5).any(|w| w == b"tajna"), "password values are not exported unless asked");
    let with_pw = s.export_fdf(&ExportOptions { include_passwords: true, ..Default::default() });
    assert!(with_pw.windows(5).any(|w| w == b"tajna"));

    let mut fresh = EditSession::new(open(original.clone())).unwrap();
    let rep = fresh.import_fdf(&fdf).unwrap();
    assert!(rep.unknown_fields.is_empty(), "{rep:?}");
    assert!(rep.rejected.is_empty(), "{rep:?}");
    // The four filled in, and the two calculated ones (0 after the first calculation).
    assert_eq!(rep.fields_set, 6);
    check_filled(&mut fresh);
    // Saved and opened again.
    let (_, mut again) = reopen(&original, &fresh);
    check_filled(&mut again);
    // The parsed FDF has the hierarchy-free full names and the multi-selection.
    let data = pdfrust_annot::fdf::parse(&fdf).unwrap();
    assert_eq!(data.file.as_deref(), Some("obrazac.pdf"));
    assert!(data.fields.iter().any(|f| f.name == "jezici" && f.values.len() == 2));
}

#[test]
fn xfdf_and_csv_round_trips_of_field_values() {
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    fill(&mut s);
    let xfdf = s.export_xfdf(&ExportOptions::default());
    assert!(xfdf.contains("Đurđica Šoštarić-Čavić"));
    let mut fresh = EditSession::new(open(original.clone())).unwrap();
    let rep = fresh.import_xfdf(xfdf.as_bytes()).unwrap();
    assert_eq!(rep.fields_set, 6, "{rep:?}");
    let (_, mut again) = reopen(&original, &fresh);
    check_filled(&mut again);

    for delim in [',', '\t'] {
        let csv = s.export_csv(&ExportOptions::default(), delim);
        assert!(csv.lines().next().unwrap().contains("ime"));
        let mut fresh = EditSession::new(open(original.clone())).unwrap();
        let rep = fresh.import_csv(&csv, None, 0).unwrap();
        assert!(rep.rejected.is_empty(), "{rep:?}");
        let (_, mut again) = reopen(&original, &fresh);
        check_filled(&mut again);
    }
    // Unknown columns are reported.
    let mut fresh = EditSession::new(open(original.clone())).unwrap();
    let rep = fresh.import_csv("nema;ime\nx;Željko\n", None, 0).unwrap();
    assert_eq!(rep.unknown_fields, vec!["nema".to_string()]);
    assert_eq!(value(&mut fresh, "ime"), "Željko");
}

fn sample_annots() -> Vec<XAnnot> {
    vec![
        XAnnot {
            subtype: "Square".into(),
            page: 0,
            rect: [100.0, 100.0, 200.0, 150.0],
            name: "kvadrat-1".into(),
            author: Some("Ivana Kovačić".into()),
            contents: Some("Provjeriti iznos — čćđšž".into()),
            color: Some(vec![1.0, 0.0, 0.0]),
            interior: Some(vec![1.0, 1.0, 0.0]),
            border_width: Some(2.0),
            flags: 4,
            popup: Some(XPopup { rect: [300.0, 300.0, 500.0, 400.0], open: false }),
            ..Default::default()
        },
        XAnnot {
            subtype: "Text".into(),
            page: 0,
            rect: [100.0, 160.0, 120.0, 180.0],
            name: "odgovor-1".into(),
            author: Some("Marko Šimić".into()),
            contents: Some("Slažem se.".into()),
            in_reply_to: Some("kvadrat-1".into()),
            reply_type: Some("R".into()),
            flags: 4 | 8 | 16,
            ..Default::default()
        },
        XAnnot {
            subtype: "FreeText".into(),
            page: 0,
            rect: [50.0, 250.0, 300.0, 300.0],
            name: "tekst-1".into(),
            contents: Some("Napomena: Đakovo, Čakovec".into()),
            da: Some("/Helv 11 Tf 0 0 1 rg".into()),
            flags: 4,
            ..Default::default()
        },
        XAnnot {
            subtype: "Ink".into(),
            page: 0,
            rect: [10.0, 10.0, 60.0, 60.0],
            name: "crtez".into(),
            ink: vec![vec![12.0, 12.0, 30.0, 40.0, 58.0, 58.0]],
            color: Some(vec![0.0, 0.0, 1.0]),
            flags: 4,
            ..Default::default()
        },
        XAnnot { subtype: "Highlight".into(), page: 7, rect: [0.0, 0.0, 10.0, 10.0], name: "daleko".into(), ..Default::default() },
    ]
}

#[test]
fn annotations_travel_through_fdf_and_xfdf() {
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let rep = s.import_annotations(&sample_annots());
    assert_eq!(rep.annotations_added, 4, "{rep:?}");
    assert_eq!(rep.annotations_skipped.len(), 1, "the page out of range is reported: {rep:?}");
    assert!(rep.annotations_skipped[0].contains("page 8"));
    let (bytes, s2) = reopen(&original, &s);
    // Every imported annotation has an appearance; the popup is linked.
    let doc = open(bytes);
    let pdf = doc.pdf();
    let page = pdf.pages().iter().next().unwrap();
    let annots: Vec<Dict<'_>> = page.raw().get::<Array<'_>>(b"Annots").unwrap().iter::<Dict<'_>>().collect();
    let mine: Vec<&Dict<'_>> = annots.iter().filter(|d| d.get::<Dict<'_>>(b"AP").is_some() && d.get::<Stream<'_>>(b"FT").is_none()).collect();
    assert!(mine.len() >= 4);
    let popups = annots.iter().filter(|d| d.get::<hayro_syntax::object::Name<'_>>(b"Subtype").is_some_and(|n| n.as_ref() == b"Popup")).count();
    assert_eq!(popups, 1);

    for format in ["fdf", "xfdf"] {
        let opts = ExportOptions { fields: false, ..Default::default() };
        let mut s2 = EditSession::new(open(saved(&original, &s))).unwrap();
        let exported = s2.export_annotations(&opts);
        assert_eq!(exported.len(), 4);
        let reply = exported.iter().find(|a| a.name == "odgovor-1").unwrap();
        assert_eq!(reply.in_reply_to.as_deref(), Some("kvadrat-1"));
        let mut fresh = EditSession::new(open(original.clone())).unwrap();
        let rep = if format == "fdf" {
            fresh.import_fdf(&s2.export_fdf(&opts)).unwrap()
        } else {
            fresh.import_xfdf(s2.export_xfdf(&opts).as_bytes()).unwrap()
        };
        assert_eq!(rep.annotations_added, 4, "{format}: {rep:?}");
        let (_, back) = reopen(&original, &fresh);
        let again = back.export_annotations(&opts);
        for a in &exported {
            let b = again.iter().find(|b| b.name == a.name).unwrap_or_else(|| panic!("{format}: {} lost", a.name));
            assert_eq!(b.subtype, a.subtype);
            assert_eq!(b.contents, a.contents, "{format}: Croatian text survives");
            assert_eq!(b.author, a.author);
            assert_eq!(b.in_reply_to, a.in_reply_to);
            assert_eq!(b.popup.is_some(), a.popup.is_some());
            assert_eq!(b.rect, a.rect);
        }
        // Importing the same data again replaces, it does not duplicate.
        let mut twice = EditSession::new(open(saved(&original, &fresh))).unwrap();
        let rep = twice.import_xfdf(s2.export_xfdf(&opts).as_bytes()).unwrap();
        assert_eq!((rep.annotations_added, rep.annotations_replaced), (0, 4));
    }
    drop(s2);
}

// --------------------------------------------------------- calculations

#[test]
fn calculations_formats_and_keystrokes() {
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    assert_eq!(s.calculation_order(), vec![fi(&mut s, "ukupno"), fi(&mut s, "porez")]);
    let k = fi(&mut s, "kolicina");
    s.set_field_value(k, "3").unwrap();
    let c = fi(&mut s, "cijena");
    s.set_field_value(c, "2,5").unwrap();
    assert_eq!(value(&mut s, "ukupno"), "7.5", "AFSimple_Calculate PRD (with a decimal comma)");
    assert_eq!(value(&mut s, "porez"), "1.875", "an arithmetic expression");
    let u = fi(&mut s, "ukupno");
    assert_eq!(s.formatted_value(u), "7,50 €", "AFNumber_Format with sepStyle 2 and a currency");
    // The appearance shows the formatted value; /V keeps the raw one.
    let (bytes, mut s2) = reopen(&original, &s);
    assert_eq!(value(&mut s2, "ukupno"), "7.5");
    let doc = open(bytes);
    let w = doc.pdf().xref().get::<Dict<'_>>(ObjectIdentifier::new(19, 0)).unwrap();
    let ap = w.get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let text = String::from_utf8_lossy(&ap.decoded().unwrap()).into_owned();
    assert!(text.contains("372C3530") || text.contains("7,50"), "formatted digits in the appearance: {text}");

    // Keystroke and validation scripts.
    let d = fi(&mut s, "datum");
    assert!(s.set_field_value(d, "31.02.2024").is_err());
    s.set_field_value(d, "5.3.2024").unwrap();
    assert_eq!(s.formatted_value(d), "05.03.2024");
    let p = fi(&mut s, "postotak");
    let e = s.set_field_value(p, "150").unwrap_err();
    assert!(e.contains("less than or equal to 100"), "{e}");
    assert!(s.set_field_value(p, "abc").is_err());
    s.set_field_value(p, "50").unwrap();
    assert_eq!(s.check_field_value(p, "-1").unwrap_err(), "Invalid value: must be greater than or equal to 0 and less than or equal to 100.");

    // Unsupported scripts are reported, the field is left alone.
    let un = s.unsupported_scripts();
    assert_eq!(un.len(), 1, "{un:?}");
    assert_eq!((un[0].name.as_str(), un[0].trigger), ("skripta", Trigger::Calculate));
    assert_eq!(value(&mut s, "skripta"), "");
    // Calculations can be turned off.
    s.set_calculations_enabled(false);
    s.set_field_value(k, "4").unwrap();
    assert_eq!(value(&mut s, "ukupno"), "7.5");
    s.set_calculations_enabled(true);
    let rep = s.recalculate();
    assert_eq!(value(&mut s, "ukupno"), "10");
    assert!(rep.changed.contains(&u));
}

// ------------------------------------------------------- limits, order

#[test]
fn required_fields_constraints_and_tab_order() {
    let original = the_form();
    let mut s = EditSession::new(open(original)).unwrap();
    let ob = fi(&mut s, "obavezno");
    assert!(s.unfilled_required().contains(&ob));
    s.set_field_value(ob, "da").unwrap();
    assert!(!s.unfilled_required().contains(&ob));
    let pw = fi(&mut s, "lozinka");
    let c = s.field_constraints(pw).unwrap();
    assert!(c.password && !c.read_only);
    let u = fi(&mut s, "ukupno");
    assert!(s.field_constraints(u).unwrap().read_only);
    assert_eq!(s.page_tabs(0), Some(pdfrust_annot::TabOrder::Rows));
    // Rows: top to bottom, then left to right.
    let order = s.page_tab_order(0);
    let names: Vec<String> = order.iter().map(|&(f, _)| s.forms().fields[f].name.clone()).collect();
    let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
    assert!(pos("ime") < pos("lozinka") && pos("lozinka") < pos("pristanak"));
    assert!(pos("kolicina") < pos("cijena") && pos("cijena") < pos("ukupno") && pos("ukupno") < pos("datum"));
    let first = s.tab_order()[0].0;
    assert_eq!(s.forms().fields[first].name, "ime");
}

#[test]
fn do_not_scroll_refuses_text_that_does_not_fit() {
    let original = form_doc(&[10], &[10], &[(10, "<< /Type /Annot /Subtype /Widget /P 3 0 R /FT /Tx /Ff 8388608 /T (kratko) /DA (/Helv 12 Tf 0 g) /Rect [50 700 110 720] >>")], "", "");
    let mut s = EditSession::new(open(original)).unwrap();
    s.set_field_value(0, "abc").unwrap();
    assert!(s.set_field_value(0, "abcdefghijklmnopqrstuvwxyz").is_err());
}

// ---------------------------------------------------------------- XFA

fn xfa_doc(with_fields: bool) -> Vec<u8> {
    let xml = "<xfa:datasets xmlns:xfa=\"http://www.xfa.org/schema/xfa-data/1.0/\"><xfa:data><form1><Ime>staro</Ime><Grad/></form1></xfa:data></xfa:datasets>";
    let ds = format!("<< /Length {} >>\nstream\n{xml}\nendstream", xml.len());
    let objs = [
        (30, ds.as_str()),
        (31, "<< /FT /Tx /T (form1[0]) /Kids [32 0 R] >>"),
        (32, "<< /T (Page1[0]) /Parent 31 0 R /Kids [33 0 R] >>"),
        (33, "<< /Type /Annot /Subtype /Widget /P 3 0 R /F 4 /Parent 32 0 R /T (Ime[0]) /Rect [50 700 250 720] /V (staro) >>"),
    ];
    if with_fields {
        form_doc(&[31], &[33], &objs, "/XFA [(datasets) 30 0 R]", "")
    } else {
        form_doc(&[], &[], &objs[..1], "/XFA [(datasets) 30 0 R]", "")
    }
}

#[test]
fn static_xfa_data_is_updated_or_removed() {
    let original = xfa_doc(true);
    let mut s = EditSession::new(open(original.clone())).unwrap();
    assert_eq!(s.xfa_info().kind, XfaKind::Static);
    s.set_xfa_save_mode(XfaSaveMode::UpdateDatasets).unwrap();
    let f = fi(&mut s, "form1[0].Page1[0].Ime[0]");
    s.set_field_value(f, "Čakovec đ").unwrap();
    assert!(s.xfa_datasets_xml().unwrap().contains("<Ime>Čakovec đ</Ime>"));
    let (_, s2) = reopen(&original, &s);
    let xml = s2.xfa_datasets_xml().unwrap();
    assert!(xml.contains("<Ime>Čakovec đ</Ime>") && xml.contains("<Grad/>"), "{xml}");

    let mut s = EditSession::new(open(original.clone())).unwrap();
    s.set_xfa_save_mode(XfaSaveMode::Remove).unwrap();
    let (_, s3) = reopen(&original, &s);
    assert_eq!(s3.xfa_info().kind, XfaKind::None);
    assert!(s3.has_form());
}

#[test]
fn dynamic_xfa_is_reported() {
    let mut s = EditSession::new(open(xfa_doc(false))).unwrap();
    assert_eq!(s.xfa_info().kind, XfaKind::Dynamic);
    assert!(matches!(s.check_xfa_supported(), Err(XfaError::Dynamic { .. })));
    assert!(matches!(s.set_xfa_save_mode(XfaSaveMode::UpdateDatasets), Err(XfaError::Dynamic { .. })));
}

// ---------------------------------------------------------- flattening

/// The decoded content streams of page 1, joined.
fn page_content(bytes: &[u8]) -> String {
    let doc = open(bytes.to_vec());
    let pdf = doc.pdf();
    let page = pdf.pages().iter().next().unwrap();
    let mut out = String::new();
    if let Some(a) = page.raw().get::<Array<'_>>(b"Contents") {
        for s in a.iter::<Stream<'_>>() {
            out.push_str(&String::from_utf8_lossy(&s.decoded().unwrap()));
            out.push('\n');
        }
    } else if let Some(s) = page.raw().get::<Stream<'_>>(b"Contents") {
        out.push_str(&String::from_utf8_lossy(&s.decoded().unwrap()));
    }
    out
}

fn annot_count(bytes: &[u8]) -> usize {
    let doc = open(bytes.to_vec());
    let pdf = doc.pdf();
    let page = pdf.pages().iter().next().unwrap();
    page.raw().get::<Array<'_>>(b"Annots").map_or(0, |a| a.iter::<Dict<'_>>().count())
}

#[test]
fn flattening_fields_draws_them_and_removes_the_form() {
    use pdfrust_annot::flatten::FlattenOptions;
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    fill(&mut s);
    let rep = s.flatten(&FlattenOptions::fields_only()).unwrap();
    assert_eq!(rep.flattened, 14, "{rep:?}");
    assert!(rep.form_removed);
    let bytes = saved(&original, &s);
    assert_eq!(annot_count(&bytes), 0);
    let c = page_content(&bytes);
    assert!(c.starts_with("q\n"), "the old content is wrapped: {c}");
    assert!(c.contains("1 0 0 1 50 700 cm /FxF1 Do"), "BBox -> Rect: {c}");
    let s2 = EditSession::new(open(bytes)).unwrap();
    assert!(!s2.has_form());
    // The drawing is in the page: the page renders differently than before.
    let doc = open(saved(&original, &s));
    assert!(doc.pdf().pages().iter().next().unwrap().raw().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"XObject").is_some());
}

#[test]
fn flattening_annotations_by_type_print_flags_and_rotation() {
    use pdfrust_annot::flatten::FlattenOptions;
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let mut annots = sample_annots();
    annots.truncate(4);
    // Not printed: removed undrawn (or kept on request).
    annots.push(XAnnot { subtype: "Circle".into(), page: 0, rect: [400.0, 100.0, 450.0, 150.0], name: "skriven".into(), flags: 2 | 4, ..Default::default() });
    s.import_annotations(&annots);
    let before = annot_count(&saved(&original, &s));
    let rep = s.flatten(&FlattenOptions { subtypes: Some(vec!["Square".into()]), ..FlattenOptions::annotations_only() }).unwrap();
    assert_eq!(rep.flattened, 1);
    // The square and its popup are gone; the form is untouched.
    let bytes = saved(&original, &s);
    assert_eq!(annot_count(&bytes), before - 2);
    assert!(EditSession::new(open(bytes)).unwrap().has_form());
    let rep = s.flatten(&FlattenOptions { keep_non_printing: true, ..FlattenOptions::annotations_only() }).unwrap();
    assert_eq!(rep.kept.len(), 1, "{rep:?}");
    let rep = s.flatten(&FlattenOptions::annotations_only()).unwrap();
    assert_eq!((rep.flattened, rep.removed_unprinted), (0, 1));

    // A note (NoRotate) on a page turned by 90 degrees is turned back.
    let rotated = form_doc(&[], &[], &[], "", "/Rotate 90");
    let mut s = EditSession::new(open(rotated.clone())).unwrap();
    s.import_annotations(&[XAnnot { subtype: "Text".into(), page: 0, rect: [100.0, 500.0, 120.0, 520.0], name: "n".into(), flags: 4 | 8 | 16, ..Default::default() }]);
    s.flatten(&FlattenOptions::annotations_only()).unwrap();
    let c = page_content(&saved(&rotated, &s));
    assert!(c.contains("0 1 -1 0 120 520 cm"), "rotated about the upper left corner: {c}");
}

#[test]
fn signatures_are_kept_unless_asked() {
    use pdfrust_annot::designer::{NewField, NewFieldKind};
    use pdfrust_annot::flatten::FlattenOptions;
    let original = the_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    s.add_field(&NewField::new("potpis", NewFieldKind::Signature, 0, [300.0, 50.0, 500.0, 100.0])).unwrap();
    let rep = s.flatten(&FlattenOptions::fields_only()).unwrap();
    assert!(!rep.form_removed);
    let (_, mut s2) = reopen(&original, &s);
    assert_eq!(s2.forms().fields.len(), 1);
    assert_eq!(s2.forms().fields[0].name, "potpis");
    let rep = s.flatten(&FlattenOptions { signatures: true, ..FlattenOptions::fields_only() }).unwrap();
    assert!(rep.form_removed);
}

// ------------------------------------------------------------- buttons

#[test]
fn push_buttons_reset_hide_and_request_a_submit() {
    use pdfrust_annot::actions::{FormAction, SubmitFormat};
    let objs = [
        (10, "<< /Type /Annot /Subtype /Widget /P 3 0 R /F 4 /FT /Tx /T (ime) /DV (Zadano) /DA (/Helv 10 Tf 0 g) /Rect [50 700 250 720] >>"),
        (11, "<< /Type /Annot /Subtype /Widget /P 3 0 R /F 4 /FT /Tx /T (grad) /DA (/Helv 10 Tf 0 g) /Rect [50 650 250 670] >>"),
        (
            12,
            "<< /Type /Annot /Subtype /Widget /P 3 0 R /F 4 /FT /Btn /Ff 65536 /T (posalji) /Rect [50 600 150 630] /MK << /CA (Pošalji) /BG [0.8 0.8 1] /BC [0 0 1] >> /A << /S /ResetForm /Fields [(ime)] /Next << /S /SubmitForm /F (https://example.invalid/obrazac) /Flags 32 /Fields [10 0 R] >> >> /AA << /U << /S /Hide /T (grad) >> >> >>",
        ),
    ];
    let original = form_doc(&[10, 11, 12], &[10, 11, 12], &objs, "", "");
    let mut s = EditSession::new(open(original.clone())).unwrap();
    // The button gets an appearance with its caption.
    assert_eq!(s.generate_appearances(), 3);
    let ime = fi(&mut s, "ime");
    s.set_field_value(ime, "Čedo").unwrap();
    let b = fi(&mut s, "posalji");
    let acts = s.button_actions(b, 0);
    assert_eq!(acts.len(), 3, "{acts:?}");
    let out = s.press_button(b, 0).unwrap();
    assert_eq!(value(&mut s, "ime"), "Zadano", "reset to the default value");
    assert_eq!(out.performed.len(), 2);
    let grad = fi(&mut s, "grad");
    assert!(s.forms().fields[grad].widgets[0].hidden);
    let [FormAction::SubmitForm(req)] = out.requests.as_slice() else { panic!("{:?}", out.requests) };
    assert_eq!(req.url, "https://example.invalid/obrazac");
    assert_eq!(req.format, SubmitFormat::Xfdf);
    assert_eq!(req.fields, vec!["ime".to_string()]);
    s.set_field_value(ime, "Đuro").unwrap();
    let (payload, mime) = s.submit_payload(req).unwrap();
    assert_eq!(mime, "application/vnd.adobe.xfdf");
    let text = String::from_utf8(payload).unwrap();
    assert!(text.contains("Đuro") && !text.contains("\"grad\""), "{text}");
    let (bytes, _) = reopen(&original, &s);
    let doc = open(bytes);
    let w = doc.pdf().xref().get::<Dict<'_>>(ObjectIdentifier::new(11, 0)).unwrap();
    assert_eq!(w.get::<i32>(b"F"), Some(6), "hidden is saved");
}

// ------------------------------------------------------------ designer

fn blank_doc(pages: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 10 + i)).collect();
    let mut objs: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
        (2, format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", kids.join(" "))),
    ];
    for i in 0..pages {
        objs.push((10 + i as u32, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into()));
    }
    raw_pdf(&objs)
}

#[test]
fn the_designer_makes_and_changes_fields() {
    use pdfrust_annot::designer::{NewField, NewFieldKind};
    use pdfrust_annot::FieldKind;
    let original = blank_doc(2);
    let mut s = EditSession::new(open(original.clone())).unwrap();
    assert!(!s.has_form());
    let mut t = NewField::new("osoba.ime", NewFieldKind::Text { multiline: false, password: false, comb: false, max_len: Some(30), file_select: false }, 0, [50.0, 700.0, 250.0, 720.0]);
    t.value = Some("Čedomir Šulc".into());
    t.tooltip = Some("Ime".into());
    t.font_size = 11.0;
    t.background = Some([0.9, 0.9, 1.0]);
    t.flags = pdfrust_annot::field_flags::REQUIRED;
    s.add_field(&t).unwrap();
    let mut cb = NewField::new("pristanak", NewFieldKind::CheckBox { export: "Da".into() }, 0, [50.0, 650.0, 64.0, 664.0]);
    cb.value = Some("Da".into());
    s.add_field(&cb).unwrap();
    for (i, e) in ["m", "z"].iter().enumerate() {
        let mut r = NewField::new("spol", NewFieldKind::Radio { export: e.to_string() }, 0, [50.0 + 30.0 * i as f64, 620.0, 64.0 + 30.0 * i as f64, 634.0]);
        r.value = Some("z".into());
        s.add_field(&r).unwrap();
    }
    let opts = vec![("zg".to_string(), "Zagreb".to_string()), ("st".to_string(), "Split".to_string())];
    s.add_field(&NewField::new("grad", NewFieldKind::Combo { options: opts.clone(), editable: false }, 0, [50.0, 580.0, 200.0, 600.0])).unwrap();
    s.add_field(&NewField::new("jezici", NewFieldKind::List { options: opts, multi_select: true }, 0, [50.0, 500.0, 200.0, 560.0])).unwrap();
    s.add_field(&NewField::new("u_redu", NewFieldKind::PushButton { caption: "U redu".into() }, 0, [300.0, 500.0, 380.0, 530.0])).unwrap();
    s.add_field(&NewField::new("potpis", NewFieldKind::Signature, 0, [300.0, 400.0, 500.0, 450.0])).unwrap();
    assert!(s.add_field(&NewField::new("grad", NewFieldKind::Signature, 0, [0.0, 0.0, 10.0, 10.0])).is_err(), "names are unique");

    let missing0: Vec<String> = s.forms().fields.iter().filter(|f| !f.widgets.iter().all(|w| w.has_appearance)).map(|f| f.name.clone()).collect();
    assert!(missing0.is_empty(), "in session {missing0:?}");
    let (bytes, mut s2) = reopen(&original, &s);
    let kinds: Vec<(String, FieldKind)> = s2.forms().fields.iter().map(|f| (f.name.clone(), f.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            ("osoba.ime".into(), FieldKind::Text),
            ("pristanak".into(), FieldKind::CheckBox),
            ("spol".into(), FieldKind::Radio),
            ("grad".into(), FieldKind::Combo),
            ("jezici".into(), FieldKind::List),
            ("u_redu".into(), FieldKind::PushButton),
            ("potpis".into(), FieldKind::Signature),
        ]
    );
    assert_eq!(value(&mut s2, "osoba.ime"), "Čedomir Šulc");
    assert_eq!(value(&mut s2, "pristanak"), "Da");
    assert_eq!(value(&mut s2, "spol"), "z");
    let ime = fi(&mut s2, "osoba.ime");
    assert_eq!(s2.forms().fields[ime].tooltip.as_deref(), Some("Ime"));
    assert_eq!(s2.forms().fields[ime].max_len, Some(30));
    assert!(s2.unfilled_required().is_empty());
    let missing: Vec<String> = s2.forms().fields.iter().filter(|f| !f.widgets.iter().all(|w| w.has_appearance)).map(|f| f.name.clone()).collect();
    assert!(missing.is_empty(), "{missing:?}");
    let doc = open(bytes);
    let cat = doc.pdf().xref().get::<Dict<'_>>(ObjectIdentifier::new(1, 0)).unwrap();
    let af = cat.get::<Dict<'_>>(b"AcroForm").unwrap();
    assert_eq!(af.get::<i32>(b"SigFlags"), Some(1));
    let fonts = af.get::<Dict<'_>>(b"DR").unwrap().get::<Dict<'_>>(b"Font").unwrap();
    assert!(fonts.get::<Dict<'_>>(b"Helv").is_some() && fonts.get::<Dict<'_>>(b"ZaDb").is_some());

    // Change: rename, move, tab order, duplicate onto page 2, delete.
    let g = fi(&mut s, "grad");
    s.rename_field(g, "mjesto").unwrap();
    let g = fi(&mut s, "mjesto");
    s.set_widget_rect(g, 0, [60.0, 580.0, 260.0, 602.0]).unwrap();
    assert_eq!(s.forms().fields[g].widgets[0].rect, [60.0, 580.0, 260.0, 602.0]);
    let ime = fi(&mut s, "osoba.ime");
    let order = vec![(g, 0), (ime, 0)];
    s.set_tab_order(0, &order).unwrap();
    let po = s.page_tab_order(0);
    assert!(po.iter().position(|x| *x == (fi(&mut s, "mjesto"), 0)) < po.iter().position(|x| *x == (fi(&mut s, "osoba.ime"), 0)));
    assert_eq!(s.duplicate_widget(ime, 0, &[1]).unwrap(), 1);
    let ime = fi(&mut s, "osoba.ime");
    assert_eq!(s.forms().fields[ime].widgets.len(), 2);
    assert_eq!(s.forms().fields[ime].widgets[1].page, Some(1));
    s.set_field_value(ime, "Željka").unwrap();
    let u = fi(&mut s, "u_redu");
    s.delete_field(u).unwrap();
    let (_, mut s3) = reopen(&original, &s);
    assert!(s3.field_by_name("u_redu").is_none());
    assert!(s3.field_by_name("grad").is_none());
    let ime = fi(&mut s3, "osoba.ime");
    let f = s3.forms().fields[ime].clone();
    assert_eq!(f.value, "Željka");
    assert_eq!(f.widgets.iter().filter_map(|w| w.page).collect::<Vec<_>>(), vec![0, 1]);
}

/// A form for `edit_field`: a text field with scripts and an action, with
/// two widgets (a duplicated field), a radio group of two buttons with
/// their own states, a push button.
fn editable_form() -> Vec<u8> {
    let objs: Vec<(u32, String)> = vec![
        (
            10,
            "<< /FT /Tx /T (iznos) /DA (/Helv 10 Tf 0 g) /V (12345) /Kids [11 0 R 12 0 R] /AA << /K << /S /JavaScript /JS (AFNumber_Keystroke\\(2, 0, 0, 0, \"\", true\\);) >> >> >>"
                .into(),
        ),
        (11, format!("<< {W} /Parent 10 0 R /Rect [50 700 250 720] /MK << /BC [0 0 1] >> /A << /S /URI /URI (https://example.invalid/) >> >>")),
        (12, format!("<< {W} /Parent 10 0 R /Rect [50 650 250 670] /DA (/Helv 9 Tf 0 g) >>")),
        (20, "<< /FT /Btn /Ff 49152 /T (izbor) /V /a /Kids [21 0 R 22 0 R] >>".into()),
        (21, format!("<< {W} /Parent 20 0 R /Rect [50 600 62 612] /AS /a /AP << /N << /a 40 0 R /Off 41 0 R >> /D << /a 40 0 R /Off 41 0 R >> >> >>")),
        (22, format!("<< {W} /Parent 20 0 R /Rect [80 600 92 612] /AS /Off /AP << /N << /b 40 0 R /Off 41 0 R >> >> >>")),
        (30, format!("<< {W} /FT /Btn /Ff 65536 /T (gumb) /Rect [300 600 380 630] /MK << /CA (Staro) /BG [0.5] >> /A << /S /ResetForm >> >>")),
        (40, EMPTY_AP.into()),
        (41, EMPTY_AP.into()),
    ];
    let objs: Vec<(u32, &str)> = objs.iter().map(|(n, s)| (*n, s.as_str())).collect();
    form_doc(&[10, 20, 30], &[11, 21, 12, 22, 30], &objs, "", "")
}

#[test]
fn fields_are_changed_in_place() {
    use pdfrust_annot::designer::FieldEdit;
    use pdfrust_annot::field_flags as ff;
    use pdfrust_annot::{FieldKind, WidgetLook};
    let original = editable_form();
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let before_order = s.page_tab_order(0);
    let ids: Vec<_> = s.forms().fields.iter().map(|f| (f.id, f.widgets.iter().map(|w| w.id).collect::<Vec<_>>())).collect();

    // The text field (two widgets, scripts, an action on a widget).
    let iznos = fi(&mut s, "iznos");
    let e = FieldEdit {
        tooltip: Some(Some("Iznos u eurima".into())),
        default_value: Some(Some("0".into())),
        font: Some("Cour".into()),
        font_size: Some(14.0),
        text_color: Some([1.0, 0.0, 0.0]),
        align: Some(2),
        required: Some(true),
        multiline: Some(true),
        max_len: Some(Some(4)),
        border_color: Some(Some([0.0, 0.5, 0.0])),
        background: Some(Some([1.0, 1.0, 0.8])),
        border_width: Some(2.0),
        ..Default::default()
    };
    s.edit_field(iznos, &e).unwrap();
    assert!(s.edit_field(iznos, &FieldEdit { options: Some(vec![]), ..Default::default() }).is_err(), "not a choice field");
    // The radio group: new export values (states renamed), new look.
    let izbor = fi(&mut s, "izbor");
    s.edit_field(izbor, &FieldEdit { export_values: Some(vec!["prvi".into(), "drugi".into()]), background: Some(Some([0.9, 0.9, 0.9])), read_only: Some(true), ..Default::default() }).unwrap();
    // The push button: caption and colours.
    let gumb = fi(&mut s, "gumb");
    assert_eq!(s.widget_look(gumb, 0).unwrap(), WidgetLook { border_color: None, background: Some([0.5; 3]), border_width: 1.0, caption: Some("Staro".into()) });
    s.edit_field(gumb, &FieldEdit { caption: Some("Novo".into()), border_color: Some(Some([0.0, 0.0, 0.0])), ..Default::default() }).unwrap();
    // A push button is found by `interactive_widget_at`, not by `widget_at`.
    let g = s.widget_rect(gumb, 0).unwrap().1.center();
    assert_eq!(s.widget_at(0, g), None);
    assert_eq!(s.interactive_widget_at(0, g), Some((gumb, 0)));

    // Same objects, same order (tab order), same structure.
    let ids_after: Vec<_> = s.forms().fields.iter().map(|f| (f.id, f.widgets.iter().map(|w| w.id).collect::<Vec<_>>())).collect();
    assert_eq!(ids, ids_after);
    assert_eq!(s.page_tab_order(0), before_order);

    let (bytes, mut s2) = reopen(&original, &s);
    let iz = fi(&mut s2, "iznos");
    let f = s2.forms().fields[iz].clone();
    assert_eq!(f.tooltip.as_deref(), Some("Iznos u eurima"));
    assert_eq!(f.default_values, vec!["0".to_string()]);
    assert_eq!(f.max_len, Some(4));
    assert_eq!(f.value, "1234", "cut to the new length");
    assert!(f.flags & ff::REQUIRED != 0 && f.flags & ff::MULTILINE != 0);
    assert_eq!(f.quadding, 2);
    assert_eq!(pdfrust_annot::parse_da(f.da.as_deref().unwrap()).font, b"Cour".to_vec());
    assert_eq!(pdfrust_annot::parse_da(f.da.as_deref().unwrap()).size, 14.0);
    assert!(f.widgets.iter().all(|w| w.has_appearance));
    let look = s2.widget_look(iz, 1).unwrap();
    assert_eq!((look.border_color, look.background, look.border_width), (Some([0.0, 0.5, 0.0]), Some([1.0, 1.0, 0.8]), 2.0));
    let doc = open(bytes);
    let x = doc.pdf().xref();
    let field = x.get::<Dict<'_>>(ObjectIdentifier::new(10, 0)).unwrap();
    assert!(field.get::<Dict<'_>>(b"AA").and_then(|aa| aa.get::<Dict<'_>>(b"K")).is_some(), "the scripts are kept");
    assert_eq!(field.get::<Array<'_>>(b"Kids").unwrap().raw_iter().count(), 2);
    let w11 = x.get::<Dict<'_>>(ObjectIdentifier::new(11, 0)).unwrap();
    assert!(w11.get::<Dict<'_>>(b"A").is_some(), "the action is kept");
    // The widget with its own /DA follows the new font too.
    let w12 = x.get::<Dict<'_>>(ObjectIdentifier::new(12, 0)).unwrap();
    let da12 = w12.get::<hayro_syntax::object::String<'_>>(b"DA").unwrap();
    assert!(std::str::from_utf8(&da12).unwrap().starts_with("/Cour 14 Tf"));
    let fonts = x.get::<Dict<'_>>(ObjectIdentifier::new(4, 0)).unwrap().get::<Dict<'_>>(b"DR").unwrap().get::<Dict<'_>>(b"Font").unwrap();
    assert!(fonts.get::<Dict<'_>>(b"Cour").is_some(), "the font is added to /DR");

    let iz = fi(&mut s2, "izbor");
    let r = s2.forms().fields[iz].clone();
    assert_eq!(r.kind, FieldKind::Radio);
    assert_eq!(r.value, "prvi", "the value follows the renamed state");
    assert_eq!(r.export_value(0).as_deref(), Some("prvi"));
    assert_eq!(r.export_value(1).as_deref(), Some("drugi"));
    assert!(r.is_on(0) && !r.is_on(1));
    assert!(r.read_only());
    assert!(r.widgets.iter().all(|w| w.has_appearance));
    let b = fi(&mut s2, "gumb");
    let look = s2.widget_look(b, 0).unwrap();
    assert_eq!(look.caption.as_deref(), Some("Novo"));
    assert_eq!(look.border_color, Some([0.0; 3]));
    let gd = x.get::<Dict<'_>>(ObjectIdentifier::new(30, 0)).unwrap();
    assert!(gd.get::<Dict<'_>>(b"A").is_some(), "the button keeps its action");
}

/// Calculations off and the XFA save mode survive a session made again
/// (the app's undo) and a rebase.
#[test]
fn session_settings_survive_a_rebuild() {
    use pdfrust_annot::SessionSettings;
    let original = xfa_doc(true);
    let mut s = EditSession::new(open(original.clone())).unwrap();
    assert_eq!(s.session_settings(), SessionSettings::default());
    s.set_calculations_enabled(false);
    s.set_xfa_save_mode(XfaSaveMode::Remove).unwrap();
    let kept = s.session_settings();
    assert_eq!(kept, SessionSettings { calculate: false, xfa: XfaSaveMode::Remove });
    // Made again from the document: restored (and `Remove` applied again).
    let mut again = EditSession::new(open(original.clone())).unwrap();
    again.restore_session_settings(&kept).unwrap();
    assert!(!again.calculations_enabled());
    assert_eq!(again.xfa_save_mode(), XfaSaveMode::Remove);
    let (_, s3) = reopen(&original, &again);
    assert_eq!(s3.xfa_info().kind, XfaKind::None);
    // A rebase keeps them as they were.
    let mut r = EditSession::rebase(open(original.clone()), s.into_changes()).unwrap();
    assert_eq!(r.session_settings(), kept);
    // Not an XFA form: Remove is refused (calculations are still set).
    let mut plain = EditSession::new(open(the_form())).unwrap();
    assert!(matches!(plain.restore_session_settings(&kept), Err(XfaError::NotXfa)));
    assert!(!plain.calculations_enabled());
}
