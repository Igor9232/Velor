//! Deterministic mutation tests of pdfrust-annot: edit sessions on mutated
//! documents (fields, annotations, values, markup, notes, ink, the
//! incremental update, reopening the saved bytes), and the pure helpers
//! (PDFDocEncoding round trip, `parse_da`, `incr::read_trailer`). The
//! always-on counterpart of `fuzz/fuzz_targets/annot_*.rs`.
//!
//!     cargo test -p pdfrust-annot --test fuzz_annot

#[path = "../../../fuzz/shared/harness.rs"]
mod harness;
#[path = "../../../fuzz/shared/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/shared/seeds.rs"]
mod seeds;
#[path = "../../../fuzz/shared/targets/annot.rs"]
mod target;

use std::path::Path;
use std::time::Duration;

use harness::{fuzz, property, regression, Budget};
use mutate::Flavor;

#[test]
fn edit_session_mutations() {
    let mut seeds = vec![
        seeds::form(),
        seeds::form_with_update(),
        seeds::minimal(),
        seeds::minimal_xref_stream(),
        seeds::object_stream(),
        seeds::navigation(),
    ];
    seeds.push(seeds::outline_cycle());
    fuzz(
        "annot_session",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 400,
            max_len: 64 << 10,
            wall: Duration::from_secs(5),
            ..Budget::default()
        },
        target::session,
    );
}

#[test]
fn text_string_round_trip() {
    let seeds: Vec<Vec<u8>> = [
        "",
        "Ana",
        "\u{17d}uto",
        "\u{fe}\u{ff}",
        "\u{ef}\u{bb}\u{bf}x",
        "\u{2022}\u{2013}\u{fb01}",
        "\u{ad}",
        "\u{7f}",
        "\0",
        "\u{1F600}",
        "\u{2c7}\u{2d8}",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    fuzz(
        "annot_text_round_trip",
        &seeds,
        Flavor::Text,
        Budget {
            iterations: 3000,
            max_len: 1024,
            ..Budget::default()
        },
        target::text_roundtrip,
    );
}

/// Every string of up to 3 characters from a pool of tricky ones.
#[test]
fn text_string_round_trip_property() {
    const POOL: &[char] = &[
        'a',
        '\u{0}',
        '\u{9}',
        '\u{18}',
        '\u{7f}',
        '\u{80}',
        '\u{a0}',
        '\u{ad}',
        '\u{fe}',
        '\u{ff}',
        '\u{ef}',
        '\u{bb}',
        '\u{bf}',
        '\u{2022}',
        '\u{20ac}',
        '\u{17d}',
        '\u{fb02}',
        '\u{d7ff}',
        '\u{e000}',
        '\u{10ffff}',
        '\u{1F600}',
    ];
    property("annot_text_pool", 20_000, |rng| {
        let s: String = (0..rng.below(4)).map(|_| *rng.pick(POOL)).collect();
        target::text_roundtrip(s.as_bytes());
    });
}

#[test]
fn default_appearance_strings() {
    let seeds: Vec<Vec<u8>> = [
        "/Helv 12 Tf 0 g",
        "0 g/Helv 10 Tf",
        "/F#20a 0 Tf 1 0 0 rg",
        "/Cour 9 Tf 0.1 0.2 0.3 0.4 k",
        "12 Tf",
        "/Helv Tf",
        "/ 1e400 Tf",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    fuzz(
        "annot_parse_da",
        &seeds,
        Flavor::Text,
        Budget {
            iterations: 3000,
            max_len: 2048,
            ..Budget::default()
        },
        target::da,
    );
}

#[test]
fn trailer_reader() {
    let seeds = vec![
        seeds::minimal(),
        seeds::minimal_xref_stream(),
        seeds::form_with_update(),
        seeds::prev_cycle(),
        seeds::object_stream(),
    ];
    fuzz(
        "annot_read_trailer",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 2000,
            max_len: 64 << 10,
            ..Budget::default()
        },
        target::trailer,
    );
}

#[test]
fn annot_regressions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/pdfrust-annot");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("fixed-") && name.ends_with(".bin") {
            regression(&name, &std::fs::read(e.path()).unwrap(), target::session);
        }
    }
}
