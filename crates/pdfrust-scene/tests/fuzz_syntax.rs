//! Deterministic mutation tests of hayro-syntax (the vendored copy, through
//! pdfrust-scene's dependency on it): open, walk the xref and the pages,
//! decode every stream, lex every content stream. The always-on
//! counterpart of `fuzz/fuzz_targets/syntax_*.rs`; the harness, mutators
//! and seeds are shared with it (`fuzz/shared/`).
//!
//!     cargo test -p pdfrust-scene --test fuzz_syntax
//!     PDFRUST_FUZZ_ITERS=20000 PDFRUST_FUZZ_SECS=600 cargo test --release -p pdfrust-scene --test fuzz_syntax
//!
//! A failure prints the seed and the iteration (`PDFRUST_FUZZ_SEED`,
//! `PDFRUST_FUZZ_ONLY` reproduce it) and saves the input under
//! `target/tmp/fuzz-failures/`.

#[path = "../../../fuzz/shared/harness.rs"]
mod harness;
#[path = "../../../fuzz/shared/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/shared/seeds.rs"]
mod seeds;
#[path = "../../../fuzz/shared/targets/syntax.rs"]
mod target;

use std::path::{Path, PathBuf};

use harness::{fuzz, fuzz_with, regression, Budget};
use mutate::Flavor;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The hand-made seeds plus the small files of `testdata/`.
fn corpus() -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = seeds::all().into_iter().map(|s| s.1).collect();
    if let Ok(rd) = std::fs::read_dir(repo().join("testdata")) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for p in files {
            if std::fs::metadata(&p).is_ok_and(|m| m.len() <= 64 << 10) {
                if let Ok(b) = std::fs::read(&p) {
                    v.push(b);
                }
            }
        }
    }
    v
}

fn budget() -> Budget {
    Budget {
        iterations: 1500,
        max_len: 64 << 10,
        ..Budget::default()
    }
}

#[test]
fn syntax_mutations() {
    fuzz(
        "syntax_open_walk_decode",
        &corpus(),
        Flavor::Pdf,
        budget(),
        target::open_walk_decode,
    );
}

#[test]
fn syntax_password() {
    let seeds = vec![
        [&[3u8][..], b"abc", &seeds::bogus_encrypt()].concat(),
        [&[0u8][..], &seeds::minimal()].concat(),
        [&[1u8][..], b"x", &seeds::object_stream()].concat(),
    ];
    fuzz(
        "syntax_password",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 300,
            ..budget()
        },
        target::open_with_password,
    );
}

/// Generated hostile structures with random parameters: Flate bombs under
/// absurd image sizes, `/W` and `/Index` values, deep nesting, name-tree
/// DAGs, shared huge soft masks.
#[test]
fn syntax_hostile_structures() {
    let seeds: Vec<Vec<u8>> = seeds::all().into_iter().map(|s| s.1).collect();
    fuzz_with(
        "syntax_hostile",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 120,
            ..budget()
        },
        target::open_walk_decode,
        hostile,
    );
}

pub fn hostile(rng: &mut mutate::Rng) -> Option<Vec<u8>> {
    let big = [
        0u64,
        1,
        7,
        65_535,
        1 << 20,
        1 << 31,
        1 << 32,
        u32::MAX as u64,
        1 << 40,
        i64::MAX as u64,
        u64::MAX,
    ];
    let widths = [
        "[0 0 0]",
        "[1 0 0]",
        "[0 4 0]",
        "[255 255 255]",
        "[1 4 2 9]",
        "[]",
        "[-1 4 2]",
        "[1 2147483647 2]",
        "[1 4]",
    ];
    let index = [
        "[0 2147483647]",
        "[0 7]",
        "[4294967295 10]",
        "[0 -5]",
        "[]",
        "[0 7 0 7 0 7 0 7]",
        "[9223372036854775807 2]",
    ];
    Some(match rng.below(6) {
        0 => seeds::flate_bomb_image(
            *rng.pick(&big),
            *rng.pick(&big),
            *rng.pick(&[0usize, 1, 4096, 1 << 20]),
        ),
        1 => seeds::xref_w_loop(rng.pick(&widths), rng.pick(&index)),
        2 => seeds::deep_nesting(*rng.pick(&[10usize, 511, 512, 513, 4_000, 30_000])),
        3 => seeds::name_tree_dag(*rng.pick(&[1u32, 16, 64, 200])),
        4 => seeds::smask_amplification(*rng.pick(&[1usize, 50, 400])),
        _ => {
            let mut d = seeds::prev_cycle();
            mutate::mutate(rng, &mut d, &[], Flavor::Pdf, 3, 64 << 10);
            d
        }
    })
}

/// Saved regression inputs (`fuzz/regressions/hayro-syntax/fixed-*.bin`
/// must stay fixed; `open-*.bin` are known and have their own ignored test).
#[test]
fn syntax_regressions() {
    let dir = repo().join("fuzz/regressions/hayro-syntax");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("fixed-") && name.ends_with(".bin") {
            regression(
                &name,
                &std::fs::read(e.path()).unwrap(),
                target::open_walk_decode,
            );
        }
    }
}

#[test]
fn seeds_are_valid_pdfs() {
    for (name, data) in seeds::all() {
        let ok = hayro_syntax::Pdf::new(data).is_ok();
        // The adversarial ones may or may not open; the valid ones must.
        if !matches!(
            name,
            "flate_bomb_image"
                | "smask_amplification"
                | "xref_w_zero"
                | "xref_w_huge"
                | "page_tree_cycle"
                | "outline_cycle"
                | "name_tree_dag"
                | "xobject_recursion"
                | "deep_nesting"
                | "prev_cycle"
                | "bogus_encrypt"
        ) {
            assert!(ok, "seed {name} does not open");
        }
    }
}

/// Writes the hand-made seeds into `fuzz/seeds/pdf/` (the read-only seed
/// corpus of every PDF target of cargo-fuzz) after `fuzz/shared/seeds.rs`
/// changed:
///     cargo test -p pdfrust-scene --test fuzz_syntax write_seed_corpus -- --ignored
#[test]
#[ignore]
fn write_seed_corpus() {
    let dir = repo().join("fuzz/seeds/pdf");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, data) in seeds::all() {
        std::fs::write(dir.join(format!("seed-{name}.pdf")), data).unwrap();
    }
}
