//! Entry points of the cargo-fuzz targets. The bodies live in
//! `fuzz/shared/targets/` so that the always-on mutation tests
//! (`crates/*/tests/fuzz_*.rs`) run exactly the same code.

#[path = "../shared/mutate.rs"]
pub mod mutate;
#[path = "../shared/seeds.rs"]
pub mod seeds;

#[path = "../shared/targets/annot.rs"]
pub mod annot;
#[path = "../shared/targets/edit.rs"]
pub mod edit;
#[path = "../shared/targets/scene.rs"]
pub mod scene;
#[path = "../shared/targets/sign.rs"]
pub mod sign;
#[path = "../shared/targets/syntax.rs"]
pub mod syntax;

/// A per-process scratch folder for the page tools' outputs.
pub fn edit_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pdfrust-fuzz-edit-{}", std::process::id()))
}
