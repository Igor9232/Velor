//! Deterministic mutation tests of pdfrust-edit: every page tool on mutated
//! documents, with an oracle (a tool that reports success must have written
//! a file that reopens with the promised page count), and the page-range
//! parser (no panic, pages in range, `describe_pages` round trip). The
//! always-on counterpart of `fuzz/fuzz_targets/edit_*.rs`.
//!
//!     cargo test -p pdfrust-edit --test fuzz_edit

#[path = "../../../fuzz/shared/harness.rs"]
mod harness;
#[path = "../../../fuzz/shared/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/shared/seeds.rs"]
mod seeds;
#[path = "../../../fuzz/shared/targets/edit.rs"]
mod target;

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harness::{fuzz, property, regression, Budget};
use mutate::Flavor;

fn work_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fuzz-edit")
}

fn tools(data: &[u8]) {
    target::tools(&work_dir(), data);
}

#[test]
fn page_tools_mutations() {
    let mut seeds = seeds::valid();
    seeds.push(seeds::page_tree_cycle());
    seeds.push(seeds::name_tree_dag(30));
    seeds.push(seeds::deep_nesting(600));
    seeds.push(seeds::outline_cycle());
    fuzz(
        "edit_page_tools",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 250,
            max_len: 64 << 10,
            wall: Duration::from_secs(6),
            ..Budget::default()
        },
        tools,
    );
}

#[test]
fn page_range_parser() {
    let seeds: Vec<Vec<u8>> = [
        "1-3, 7", "10-", "-5", "5-3", "all", " 7 ;2", "1,1,1", "0", "3-", "-", "1-2-3", "  ",
        "ALL, 2",
    ]
    .iter()
    .map(|t| [&[10u8, 0][..], t.as_bytes()].concat())
    .collect();
    fuzz(
        "edit_page_ranges",
        &seeds,
        Flavor::Text,
        Budget {
            iterations: 4000,
            max_len: 512,
            ..Budget::default()
        },
        target::range,
    );
}

/// Random typed-looking text against random page counts.
#[test]
fn page_range_property() {
    property("edit_page_range_text", 20_000, |rng| {
        let count = rng.below(2000) as u16;
        let text = mutate::random_text(rng, 12);
        let mut data = count.to_le_bytes().to_vec();
        data.extend_from_slice(text.as_bytes());
        target::range(&data);
    });
}

/// The hand-made Flate streams of `fuzz/shared/seeds.rs` are valid zlib
/// (the seeds would test nothing otherwise).
#[test]
fn seed_deflate_streams_inflate() {
    for n in [0usize, 1, 2, 3, 257, 258, 259, 1000, 70_000] {
        let z = seeds::zlib_zero_bomb(n);
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&z[..])
            .read_to_end(&mut out)
            .expect("bomb inflates");
        assert_eq!(out.len(), n);
        assert!(out.iter().all(|&b| b == 0));
        let data: Vec<u8> = (0..n).map(|i| (i * 7) as u8).collect();
        let z = seeds::zlib_stored(&data);
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&z[..])
            .read_to_end(&mut out)
            .expect("stored inflates");
        assert_eq!(out, data);
    }
}

#[test]
fn edit_regressions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/pdfrust-edit");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("fixed-") && name.ends_with(".bin") {
            regression(&name, &std::fs::read(e.path()).unwrap(), tools);
        }
    }
}

/// Diagnostic: time and peak heap of the page tools on name-tree DAGs of
/// growing depth (every node lists the next level three times).
///     cargo test -p pdfrust-edit --test fuzz_edit name_tree_dag_scaling -- --ignored --nocapture
#[test]
#[ignore]
fn name_tree_dag_scaling() {
    for levels in [4u32, 8, 12, 16, 20, 24, 30] {
        let o = harness::run_case(
            tools,
            &seeds::name_tree_dag(levels),
            0,
            &Budget {
                case_timeout: Duration::from_secs(120),
                mem_cap: usize::MAX / 8,
                ..Budget::default()
            },
        );
        eprintln!("levels {levels}: {o:?}");
    }
}
/// Fixed resource exhaustion, kept as an always-on regression:
/// `fuzz/regressions/pdfrust-edit/fixed-edit-name-tree-dag-slow.bin` (3.6 KB):
/// the catalog's `/Names /Dests` and `/EmbeddedFiles` (and `/Dests`) point
/// at a name tree of 12 levels where every node lists the next one three
/// times (3^12 = 531441 paths to one leaf). The page tools took ~14 s and
/// ~200 MB on it; every name-tree, number-tree and field-tree walk of
/// pdfrust-edit now visits each node object once (`source::TreeVisit`: a
/// visited set and a node budget). Found by `page_tools_mutations` (the
/// `name_tree_dag(30)` seed, case 9).
#[test]
fn fixed_edit_name_tree_dag_slow() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/regressions/pdfrust-edit/fixed-edit-name-tree-dag-slow.bin");
    let data = std::fs::read(p).unwrap();
    let start = std::time::Instant::now();
    regression("fixed-edit-name-tree-dag-slow", &data, tools);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "page tools took {:?} on a 3.6 KB name-tree DAG",
        start.elapsed()
    );
}
