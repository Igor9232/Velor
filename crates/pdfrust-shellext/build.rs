//! Version information for `pdfrust_shell.dll` (what the file's
//! properties show), written as a `.res` file byte by byte and handed to
//! the MSVC linker, the same way `pdfrust-app/build.rs` does for the
//! program (no resource compiler needed). Other targets get nothing.

use std::path::PathBuf;

const RT_VERSION: u16 = 16;

/// The copyright line in the DLL's version information: the one place for
/// it in this crate. Keep it equal to `COPYRIGHT` in pdfrust-app/build.rs
/// (the owner's legal name or company; a unit test of pdfrust-app checks
/// that both say the same).
const COPYRIGHT: &str = "Copyright © 2026 Igor Lihtar";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    let mut res = Vec::new();
    // A `.res` file starts with an empty entry.
    entry(&mut res, 0, 0, 0, 0, &[]);
    entry(&mut res, RT_VERSION, 1, 0x0409, 0x0030, &version_info());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("pdfrust_shell.res");
    std::fs::write(&out, res).expect("write pdfrust_shell.res");
    println!("cargo:rustc-link-arg-cdylib={}", out.display());
    // LNK4104 "export of DllGetClassObject ... should be PRIVATE": only
    // means the COM entry points also land in the import library (rustc
    // writes the export list; it has no PRIVATE marker).
    println!("cargo:rustc-link-arg-cdylib=/IGNORE:4104");
}

/// One resource with an ordinal type and name.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, lang: u16, flags: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes()); // header size
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // data version
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&lang.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // version
    out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    out.extend_from_slice(data);
    pad4(out);
}

fn pad4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
}

/// One node of a `VS_VERSIONINFO` tree.
fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0u8; 6];
    v.extend_from_slice(&utf16z(key));
    pad4(&mut v);
    v.extend_from_slice(value);
    for c in children {
        pad4(&mut v);
        v.extend_from_slice(c);
    }
    let len = v.len() as u16;
    v[0..2].copy_from_slice(&len.to_le_bytes());
    v[2..4].copy_from_slice(&value_len.to_le_bytes());
    v[4..6].copy_from_slice(&(text as u16).to_le_bytes());
    v
}

fn string(key: &str, value: &str) -> Vec<u8> {
    let val = utf16z(value);
    node(key, &val, (val.len() / 2) as u16, true, &[])
}

fn version_info() -> Vec<u8> {
    let parse = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(0);
    let (major, minor, patch) = (parse("CARGO_PKG_VERSION_MAJOR"), parse("CARGO_PKG_VERSION_MINOR"), parse("CARGO_PKG_VERSION_PATCH"));
    let version = format!("{major}.{minor}.{patch}.0");
    let mut fixed = Vec::new();
    let ms = ((major as u32) << 16) | minor as u32;
    let ls = (patch as u32) << 16;
    // Signature, struct version, file/product version, flags mask, flags,
    // OS (VOS_NT_WINDOWS32), type (VFT_DLL), subtype, date.
    for v in [0xFEEF04BDu32, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 2, 0, 0, 0] {
        fixed.extend_from_slice(&v.to_le_bytes());
    }
    let strings = node(
        "040904B0",
        &[],
        0,
        true,
        &[
            string("CompanyName", "Velor"),
            string("FileDescription", "Velor PDF thumbnails and preview"),
            string("FileVersion", &version),
            string("InternalName", "pdfrust_shell"),
            string("OriginalFilename", "pdfrust_shell.dll"),
            string("ProductName", "Velor"),
            string("ProductVersion", &version),
            string("LegalCopyright", COPYRIGHT),
        ],
    );
    let string_info = node("StringFileInfo", &[], 0, true, &[strings]);
    let translation = node("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let var_info = node("VarFileInfo", &[], 0, true, &[translation]);
    node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[string_info, var_info])
}
