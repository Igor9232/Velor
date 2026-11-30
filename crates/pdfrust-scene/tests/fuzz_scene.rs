//! Deterministic mutation tests of hayro-interpret through pdfrust-scene:
//! record display lists (all images decoded), encode them into a Vello
//! scene on the CPU, extract and search text, read navigation data. The
//! always-on counterpart of `fuzz/fuzz_targets/scene_record.rs`.
//!
//!     cargo test -p pdfrust-scene --test fuzz_scene
//!
//! pdfrust-scene contains interpreter panics itself (`catch_unwind`); the
//! harness still sees them through its panic hook and lists them as
//! "contained" (`PDFRUST_FUZZ_STRICT=1` makes them fail the test).

#[path = "../../../fuzz/shared/harness.rs"]
mod harness;
#[path = "../../../fuzz/shared/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/shared/seeds.rs"]
mod seeds;
#[path = "../../../fuzz/shared/targets/scene.rs"]
mod target;

use std::path::Path;
use std::time::Duration;

use harness::{fuzz, fuzz_with, regression, Budget};
use mutate::Flavor;

fn budget() -> Budget {
    Budget {
        iterations: 500,
        max_len: 64 << 10,
        wall: Duration::from_secs(5),
        ..Budget::default()
    }
}

#[test]
fn scene_mutations() {
    let mut seeds = seeds::valid();
    if let Ok(b) =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/patterns.pdf"))
    {
        seeds.push(b);
    }
    fuzz(
        "scene_record_and_text",
        &seeds,
        Flavor::Pdf,
        budget(),
        target::record_and_text,
    );
}

/// The hostile shapes (recursion through form XObjects, SMask
/// amplification, Flate bombs with absurd sizes, cycles, deep nesting).
#[test]
fn scene_hostile_structures() {
    let seeds: Vec<Vec<u8>> = seeds::all().into_iter().map(|s| s.1).collect();
    fuzz_with(
        "scene_hostile",
        &seeds,
        Flavor::Pdf,
        Budget {
            iterations: 80,
            ..budget()
        },
        target::record_and_text,
        |rng| {
            // Huge widths with little data: the fixed `fix_image_length` /
            // `decode_packed_samples` padding crash (see the regression test).
            let big = [
                1u64,
                3,
                1 << 16,
                1 << 24,
                1 << 28,
                1 << 31,
                u32::MAX as u64,
                1 << 40,
            ];
            Some(match rng.below(5) {
                0 => {
                    let w = *rng.pick(&big);
                    let h = *rng.pick(&big);
                    seeds::flate_bomb_image(w, h, *rng.pick(&[1usize, 4096, 1 << 20]))
                }
                1 => seeds::smask_amplification(*rng.pick(&[1usize, 100, 1000])),
                2 => seeds::deep_nesting(*rng.pick(&[64usize, 600, 5000, 30_000])),
                3 => seeds::xobject_recursion(),
                _ => {
                    let mut d = seeds::graphics();
                    mutate::mutate(rng, &mut d, &[], Flavor::Pdf, 6, 64 << 10);
                    d
                }
            })
        },
    );
}

#[test]
fn scene_regressions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/pdfrust-scene");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("fixed-") && name.ends_with(".bin") {
            regression(
                &name,
                &std::fs::read(e.path()).unwrap(),
                target::record_and_text,
            );
        }
    }
}

/// Fixed crash, kept as an always-on regression (the vendor owner fixed it
/// in vendor/hayro-interpret/src/x_object/decode/{mod,mask,image}.rs):
/// an image XObject `/Width 4294967295 /Height 1 /DeviceGray
/// /BitsPerComponent 8` whose Flate data inflates to 1 byte made
/// `fix_image_length` pad the last partial row to the claimed width (~4 GiB,
/// an allocation-failure abort `catch_unwind` cannot contain). Found by
/// `scene_hostile_structures` case 20 (base seed 0xcad97cc06d3c60e7); the
/// `/Width 16777216` variant (6-16 s per case) by case 810.
#[test]
fn fixed_hayro_fix_image_length_huge_width() {
    for name in [
        "fixed-hayro-fix-image-length-huge-width.bin",
        "fixed-hayro-fix-image-length-wide-slow.bin",
    ] {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/regressions/pdfrust-scene")
            .join(name);
        regression(name, &std::fs::read(p).unwrap(), target::record_and_text);
    }
}
/// Fixed overflow, kept as an always-on regression:
/// `fuzz/regressions/pdfrust-scene/fixed-scene-decode-bytes-overflow.bin`
/// (210 bytes, minimized), an image `/Width 4294967295 /Height 2147483648`.
/// `pdfrust_scene::decode_bytes` (src/lib.rs) computed
/// `width as u64 * height as u64 * per_pixel`, which overflowed u64 ("attempt
/// to multiply with overflow" in debug builds, escaping to the caller of
/// `load_page_list`; a wrapped, wrong parallel-decode estimate in release).
/// Now saturating (also the neighbouring size checks in record.rs). Found by
/// `scene_hostile_structures` case 20 (base seed 0xcad97cc06d3c60e7).
#[test]
fn fixed_scene_decode_bytes_overflow() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/regressions/pdfrust-scene/fixed-scene-decode-bytes-overflow.bin");
    regression(
        "fixed-scene-decode-bytes-overflow",
        &std::fs::read(p).unwrap(),
        target::record_and_text,
    );
}
