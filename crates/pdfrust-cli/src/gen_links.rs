//! Test documents for navigation (`gen-testdata --only links|locked`):
//! an outline, internal and external links, and encrypted documents. Written
//! with `pdfrust_scene::testpdf` (it can encrypt, pdf-writer cannot).
//! Not part of the default corpus.

use std::path::Path;

use anyhow::{Context, Result};
use pdfrust_scene::testpdf::{Builder, V};

const W: f64 = 595.0;
const H: f64 = 842.0;
const PAGES: usize = 8;

fn page_id(i: usize) -> u32 {
    10 + 2 * i as u32
}

/// `[page /XYZ left top null]` at user-space `top`.
fn xyz(page: usize, top: f64) -> V {
    V::Arr(vec![V::Ref(page_id(page)), V::name("XYZ"), V::Real(56.0), V::Real(top), V::Null])
}

fn text(c: &mut String, size: f64, x: f64, y: f64, s: &str) {
    c.push_str(&format!("BT /F1 {size} Tf {x} {y} Td ({s}) Tj ET\n"));
}

/// A blue, underlined line of text with a link annotation over it.
fn link_line(c: &mut String, annots: &mut Vec<V>, y: f64, label: &str, target: (&str, V)) {
    let w = label.len() as f64 * 6.2;
    c.push_str(&format!("0.1 0.3 0.8 rg 0.1 0.3 0.8 RG 0.6 w 72 {} m {} {} l S\n", y - 2.0, 72.0 + w, y - 2.0));
    text(c, 12.0, 72.0, y, label);
    c.push_str("0 g 0 G\n");
    annots.push(V::dict(&[
        ("Type", V::name("Annot")),
        ("Subtype", V::name("Link")),
        ("Rect", V::rect([70.0, y - 4.0, 74.0 + w, y + 12.0])),
        ("Border", V::Arr(vec![V::Int(0), V::Int(0), V::Int(0)])),
        target,
    ]));
}

fn action(kind: &str, entry: (&str, V)) -> V {
    V::dict(&[("S", V::name(kind)), entry])
}

pub fn links(dir: &Path) -> Result<()> {
    let mut b = Builder::new();
    b.add(
        1,
        V::dict(&[
            ("Type", V::name("Catalog")),
            ("Pages", V::Ref(2)),
            ("Outlines", V::Ref(300)),
            ("Names", V::dict(&[("Dests", V::Ref(400))])),
            ("PageMode", V::name("UseOutlines")),
        ]),
    );
    b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr((0..PAGES).map(|i| V::Ref(page_id(i))).collect())), ("Count", V::Int(PAGES as i64))]));
    b.add(5, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("Type1")), ("BaseFont", V::name("Helvetica"))]));
    // Named destinations: "chapter-N" for each chapter's heading.
    let mut names = Vec::new();
    for i in 1..PAGES {
        names.push(V::str(&format!("chapter-{i}")));
        names.push(xyz(i, H - 60.0));
    }
    b.add(400, V::dict(&[("Names", V::Arr(names))]));

    for i in 0..PAGES {
        let mut c = String::new();
        let mut annots = Vec::new();
        if i == 0 {
            text(&mut c, 26.0, 72.0, H - 90.0, "Links and outline");
            text(&mut c, 12.0, 72.0, H - 120.0, "Inside the document:");
            for k in 1..PAGES {
                let target = if k % 2 == 1 { ("Dest", xyz(k, H - 60.0)) } else { ("A", action("GoTo", ("D", V::str(&format!("chapter-{k}"))))) };
                link_line(&mut c, &mut annots, H - 140.0 - 18.0 * k as f64, &format!("Go to chapter {k}"), target);
            }
            text(&mut c, 12.0, 72.0, H - 300.0, "Outside the document:");
            let uri = |u: &str| ("A", action("URI", ("URI", V::str(u))));
            link_line(&mut c, &mut annots, H - 320.0, "https://example.com/pdfrust", uri("https://example.com/pdfrust"));
            link_line(&mut c, &mut annots, H - 338.0, "mailto:someone@example.com", uri("mailto:someone@example.com"));
            link_line(&mut c, &mut annots, H - 356.0, "file:///C:/Windows/System32/calc.exe", uri("file:///C:/Windows/System32/calc.exe"));
            link_line(&mut c, &mut annots, H - 374.0, "javascript:app.alert(1)", uri("javascript:app.alert(1)"));
            link_line(&mut c, &mut annots, H - 392.0, "A script", ("A", action("JavaScript", ("JS", V::str("app.alert(2)")))));
            link_line(&mut c, &mut annots, H - 410.0, "Launch a program", ("A", action("Launch", ("F", V::str("calc.exe")))));
            link_line(&mut c, &mut annots, H - 428.0, "Next page", ("A", action("Named", ("N", V::name("NextPage")))));
        } else {
            text(&mut c, 24.0, 56.0, H - 80.0, &format!("Chapter {i}"));
            for s in 0..3 {
                let y = H - 160.0 - 220.0 * s as f64;
                text(&mut c, 15.0, 56.0, y, &format!("Section {i}.{}", s + 1));
                for l in 0..8 {
                    text(&mut c, 11.0, 56.0, y - 24.0 - 15.0 * l as f64, "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor.");
                }
            }
            link_line(&mut c, &mut annots, 50.0, "Back to the contents", ("Dest", V::Arr(vec![V::Ref(page_id(0)), V::name("Fit")])));
        }
        let id = page_id(i);
        let mut d = vec![
            ("Type", V::name("Page")),
            ("Parent", V::Ref(2)),
            ("MediaBox", V::rect([0.0, 0.0, W, H])),
            ("Contents", V::Ref(id + 1)),
            ("Resources", V::dict(&[("Font", V::dict(&[("F1", V::Ref(5))]))])),
            ("Annots", V::Arr(annots)),
        ];
        if i == 5 {
            d.push(("Rotate", V::Int(90)));
        }
        b.add(id, V::dict(&d));
        b.stream(id + 1, &[], c.as_bytes());
    }

    // The outline: a contents entry, chapters with their sections (closed
    // after chapter 2), and a web link.
    let mut next_id = 301;
    let mut alloc = || {
        let r = next_id;
        next_id += 1;
        r
    };
    let top: Vec<u32> = (0..PAGES + 1).map(|_| alloc()).collect();
    let mut items: Vec<(u32, Vec<(&str, V)>)> = Vec::new();
    for (k, &id) in top.iter().enumerate() {
        let mut d: Vec<(&str, V)> = vec![("Parent", V::Ref(300))];
        if k > 0 {
            d.push(("Prev", V::Ref(top[k - 1])));
        }
        if k + 1 < top.len() {
            d.push(("Next", V::Ref(top[k + 1])));
        }
        match k {
            0 => {
                d.push(("Title", V::str("Contents")));
                d.push(("Dest", V::Arr(vec![V::Ref(page_id(0)), V::name("Fit")])));
            }
            k if k == PAGES => {
                d.push(("Title", V::str("PDFRUST on the web")));
                d.push(("A", action("URI", ("URI", V::str("https://example.com/pdfrust")))));
            }
            k => {
                let title = if k == 5 { "Chapter 5 (turned page)".to_string() } else { format!("Chapter {k}") };
                d.push(("Title", V::text(&title)));
                d.push(("Dest", V::str(&format!("chapter-{k}"))));
                let kids: Vec<u32> = (0..3).map(|_| alloc()).collect();
                d.push(("First", V::Ref(kids[0])));
                d.push(("Last", V::Ref(kids[2])));
                d.push(("Count", V::Int(if k <= 2 { 3 } else { -3 })));
                for (s, &kid) in kids.iter().enumerate() {
                    let mut kd: Vec<(&str, V)> = vec![("Parent", V::Ref(id))];
                    if s > 0 {
                        kd.push(("Prev", V::Ref(kids[s - 1])));
                    }
                    if s + 1 < kids.len() {
                        kd.push(("Next", V::Ref(kids[s + 1])));
                    }
                    let title = format!("Section {k}.{}", s + 1);
                    kd.push(("Title", V::text(&title)));
                    kd.push(("Dest", xyz(k, H - 140.0 - 220.0 * s as f64)));
                    items.push((kid, kd.into_iter().map(|(a, v)| (a, v)).collect()));
                }
            }
        }
        items.push((id, d));
    }
    for (id, d) in items {
        b.add(id, V::dict(&d));
    }
    b.add(300, V::dict(&[("Type", V::name("Outlines")), ("First", V::Ref(top[0])), ("Last", V::Ref(*top.last().unwrap())), ("Count", V::Int(top.len() as i64))]));
    save(dir, "links.pdf", &b)
}

/// `locked.pdf` (opens with the password "test", owner password "owner")
/// and `restricted.pdf` (no open password, only restrictions).
pub fn locked(dir: &Path) -> Result<()> {
    let mut b = pdfrust_scene::testpdf::simple(3, &[], |_| Vec::new());
    b.encrypt("test", "owner", -3904);
    save(dir, "locked.pdf", &b)?;
    let mut b = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new());
    b.encrypt("", "owner", -3904);
    save(dir, "restricted.pdf", &b)
}

fn save(dir: &Path, name: &str, b: &Builder) -> Result<()> {
    let path = dir.join(name);
    let bytes = b.finish(1);
    std::fs::write(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    println!("  {} ({:.1} KB)", path.display(), bytes.len() as f64 / 1e3);
    Ok(())
}
