//! pdfrust-edit: open arbitrary bytes as a document, run every page tool on
//! it, and check that what a tool wrote reopens with the page count it
//! promised (an oracle, not only "no panic"). Also the page-range parser.

#![allow(dead_code)]

use std::path::Path;

use pdfrust_edit::{
    delete, describe_pages, extract, extract_with, insert, inspect, merge, parse_pages, rotate,
    split_with, Doc, Options, Progress, Split,
};

fn reopen_count(p: &Path) -> Result<usize, String> {
    Doc::open(p)
        .map(|d| d.page_count())
        .map_err(|e| format!("{e:?}"))
}

fn expect_pages(tool: &str, out: &Path, want: usize) {
    match reopen_count(out) {
        Ok(n) if n == want => {}
        Ok(n) => panic!("oracle: {tool} reported success but its output has {n} pages, not {want}"),
        Err(e) => panic!("oracle: {tool} reported success but its output does not reopen: {e}"),
    }
}

/// Run every tool on `data` (written to `dir/in.pdf`); outputs go to `dir`.
pub fn tools(dir: &Path, data: &[u8]) {
    let _ = std::fs::create_dir_all(dir);
    let src = dir.join("in.pdf");
    if std::fs::write(&src, data).is_err() {
        return;
    }
    let n = {
        let Ok(doc) = Doc::open(&src) else { return };
        let _ = doc.is_restricted();
        let _ = doc.is_signed();
        let _ = doc.is_encrypted();
        let _ = doc.notices();
        let _ = doc.page_size(0);
        let _ = doc.page_rotation(0);
        let _ = doc.page_size(usize::MAX);
        doc.page_count()
    };
    let _ = inspect(std::slice::from_ref(&src), &Options::default());
    if n == 0 {
        return;
    }
    let progress = Progress::new();
    let out = dir.join("out.pdf");

    let pages = [0, n - 1, 0];
    if extract(&src, &pages, &out, &progress).is_ok() {
        expect_pages("extract", &out, 3);
    }
    let classic = Options {
        classic: true,
        ..Options::default()
    };
    if extract_with(&src, &[n - 1], &out, &classic, &progress).is_ok() {
        expect_pages("extract (classic xref)", &out, 1);
    }
    if n > 1 && delete(&src, &[0], &out, &progress).is_ok() {
        expect_pages("delete", &out, n - 1);
    }
    // Deleting every page is refused.
    assert!(
        delete(&src, &(0..n).collect::<Vec<_>>(), &out, &progress).is_err(),
        "deleting every page must fail"
    );
    let all: Vec<usize> = (0..n.min(64)).collect();
    if rotate(&src, &all, 90, &out, &progress).is_ok() {
        expect_pages("rotate", &out, n);
    }
    if rotate(&src, &[0], -270, &out, &progress).is_ok() {
        expect_pages("rotate -270", &out, n);
    }
    if insert(&src, n / 2, &src, &[0], &out, &progress).is_ok() {
        expect_pages("insert", &out, n + 1);
    }
    if merge(&[src.clone(), src.clone()], &out, &progress).is_ok() {
        expect_pages("merge", &out, 2 * n);
    }
    // Out of range is an error, never a panic.
    assert!(
        extract(&src, &[n], &out, &progress).is_err(),
        "page {n} of {n} must be out of range"
    );
    assert!(
        insert(&src, n + 1, &src, &[0], &out, &progress).is_err(),
        "insert after the end must fail"
    );
    if n <= 6 {
        let parts = dir.join("parts");
        let _ = std::fs::create_dir_all(&parts);
        let opts = Options {
            replace: true,
            ..Options::default()
        };
        if let Ok(o) = split_with(&src, &Split::Every(1), &parts, &opts, &progress) {
            assert_eq!(o.files.len(), n, "split into single pages");
            for f in &o.files {
                expect_pages("split", f, 1);
            }
        }
    }
}

/// `data[0..2]` is the page count (at most 1000); the rest is the text.
pub fn range(data: &[u8]) {
    let (count, text) = match data {
        [a, b, rest @ ..] => ((u16::from_le_bytes([*a, *b]) % 1001) as usize, rest),
        _ => return,
    };
    let text = String::from_utf8_lossy(text);
    if let Ok(pages) = parse_pages(&text, count) {
        assert!(
            pages.iter().all(|&p| p < count),
            "parse_pages({text:?}, {count}) = {pages:?} has a page out of range"
        );
        if !pages.is_empty() {
            let d = describe_pages(&pages);
            assert_eq!(
                parse_pages(&d, count).as_deref(),
                Ok(&pages[..]),
                "describe_pages round trip of {pages:?} via {d:?}"
            );
        }
    }
}
