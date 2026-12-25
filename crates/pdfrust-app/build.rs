//! Windows resources for `pdfrust.exe` (shipped as `Velor.exe`): the application icon (what Explorer,
//! the taskbar and Alt+Tab show), version information (the name Task
//! Manager and the file's properties show) and the application manifest
//! (DPI awareness, long paths, UTF-8 code page, Common Controls 6,
//! `asInvoker`, Windows 10/11).
//!
//! The `.res` file is written here byte by byte, without a resource compiler,
//! and handed to the MSVC linker, which accepts `.res` files as input. Other
//! targets get no resources.

use std::path::{Path, PathBuf};

/// The copyright line of Velor: the file's version information
/// (`LegalCopyright`) and, as `VELOR_COPYRIGHT`, the About dialog. The one
/// place to put the owner's legal name or company; packaging/LICENSE.txt,
/// packaging/LICENCA-hr.txt and the shell extension's build.rs must carry the
/// same line (a unit test, `install::legal`, checks them).
const COPYRIGHT: &str = "Copyright © 2026 Igor Lihtar";

/// Icon images in `assets/` (PNG, as Windows Vista and later accept them in
/// icon resources), smallest first.
const ICON_SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
/// Windows libraries only some features need (printing, file dialogs, updates,
/// signatures, screen readers, crash reports): loading them all took a good
/// part of the start.
const LATE_DLLS: [&str; 12] = [
    "comdlg32.dll", "winspool.drv", "winhttp.dll", "wintrust.dll", "crypt32.dll", "ncrypt.dll", "dbghelp.dll",
    "secur32.dll", "setupapi.dll", "uiautomationcore.dll", "oleaut32.dll", "shell32.dll",
];
/// Language-neutral resources.
const LANG: u16 = 0;
/// MOVEABLE | PURE | DISCARDABLE, what resource compilers write for icons.
const FLAGS: u16 = 0x1030;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    for size in ICON_SIZES {
        println!("cargo:rerun-if-changed={}", manifest.join(format!("assets/icon-{size}.png")).display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VELOR_COPYRIGHT={COPYRIGHT}");
    compress_notices(&manifest.join("../../packaging/THIRD-PARTY-NOTICES.txt"));
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    let res = resources(&manifest.join("assets"));
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("pdfrust.res");
    std::fs::write(&out, res).expect("write pdfrust.res");
    // Only the application binary (not its test harness).
    println!("cargo:rustc-link-arg-bin=pdfrust={}", out.display());
    // The manifest is in the resources: the linker must not make one too
    // (a second RT_MANIFEST 1 would not link).
    println!("cargo:rustc-link-arg-bin=pdfrust=/MANIFEST:NO");
    // Loaded at their first use instead of at every start.
    for dll in LATE_DLLS {
        println!("cargo:rustc-link-arg-bin=pdfrust=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bin=pdfrust=delayimp.lib");
    // (No warning for one the linker finds no import of.)
    println!("cargo:rustc-link-arg-bin=pdfrust=/IGNORE:4199");
}

/// The third-party notices as the program carries them (`install/legal.rs`).
fn compress_notices(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read(path).expect("read the third-party notices");
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut z, &text).expect("compress");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("notices.z");
    std::fs::write(out, z.finish().expect("compress")).expect("write notices.z");
}

fn resources(assets: &Path) -> Vec<u8> {
    let mut res = Vec::new();
    // A `.res` file starts with an empty entry.
    entry(&mut res, 0, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(ICON_SIZES.len() as u16).to_le_bytes());
    for (i, size) in ICON_SIZES.iter().enumerate() {
        let path = assets.join(format!("icon-{size}.png"));
        let png = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e} (run `pdfrust-cli gen-icon`)", path.display()));
        let id = i as u16 + 1;
        entry(&mut res, RT_ICON, id, LANG, FLAGS, &png);
        let dim = if *size >= 256 { 0 } else { *size as u8 };
        group.extend_from_slice(&[dim, dim, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planes
        group.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        group.extend_from_slice(&(png.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    // The first icon group is the file's icon.
    entry(&mut res, RT_GROUP_ICON, 1, LANG, FLAGS, &group);
    entry(&mut res, RT_VERSION, 1, 0x0409, 0x0030, &version_info());
    // ID 1: the manifest Windows reads when it starts the program.
    entry(&mut res, RT_MANIFEST, 1, LANG, 0x0030, MANIFEST.as_bytes());
    res
}

/// The application manifest:
/// * `asInvoker`: never elevated, no installer detection (the program
///   installs itself per user without administrator rights);
/// * Windows 10/11 compatibility (no version lies, current behaviour);
/// * Per-monitor DPI awareness v2 (crisp on every monitor; winit asks for
///   the same at run time, the manifest makes it apply from the start, also
///   to the message boxes shown before the window);
/// * long paths (beyond 260 characters, where the system allows them);
/// * UTF-8 as the process code page: everything calls the wide (`W`)
///   functions anyway, so this only makes the `A` functions that libraries
///   might call agree with Rust's UTF-8 strings;
/// * Common Controls 6 (themed message boxes and dialogs).
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Velor.Reader" version="1.0.0.0" processorArchitecture="*"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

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

/// One node of a `VS_VERSIONINFO` tree: `wLength`, `wValueLength`, `wType`,
/// key, padding, value, padding, children.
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
    // For text values the length counts UTF-16 units, the terminator included.
    node(key, &val, (val.len() / 2) as u16, true, &[])
}

fn version_info() -> Vec<u8> {
    let parse = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(0);
    let (major, minor, patch) = (parse("CARGO_PKG_VERSION_MAJOR"), parse("CARGO_PKG_VERSION_MINOR"), parse("CARGO_PKG_VERSION_PATCH"));
    let version = format!("{major}.{minor}.{patch}.0");

    // VS_FIXEDFILEINFO.
    let mut fixed = Vec::new();
    let ms = ((major as u32) << 16) | minor as u32;
    let ls = (patch as u32) << 16;
    for v in [0xFEEF04BDu32, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0] {
        fixed.extend_from_slice(&v.to_le_bytes());
    }
    let strings = node(
        "040904B0",
        &[],
        0,
        true,
        &[
            string("CompanyName", "Velor"),
            string("FileDescription", "Velor"),
            string("FileVersion", &version),
            string("InternalName", "Velor"),
            // What the release ships (`dist\Velor\Velor.exe`); Cargo builds
            // `pdfrust.exe`, the packaging scripts rename it.
            string("OriginalFilename", "Velor.exe"),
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
