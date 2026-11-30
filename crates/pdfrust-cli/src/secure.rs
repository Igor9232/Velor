//! Security, size, Fast Web View and standards on the command line (see
//! `pdfrust-edit`):
//!
//! ```text
//! pdfrust-cli encrypt   <pdf> -o out.pdf [--user PW] [--owner PW] [--aes128|--rc4] [--no-print] ...
//! pdfrust-cli decrypt   <pdf> -o out.pdf --password PW
//! pdfrust-cli optimize  <pdf> -o out.pdf [--screen | --ppi N] [--linearize] [--remove-js]
//! pdfrust-cli linearize <pdf> -o out.pdf
//! pdfrust-cli audit     <pdf>
//! pdfrust-cli check-linearization <pdf>
//! pdfrust-cli pdfa-check <pdf> [--standard a1b|a2b|a3b|x1a|x3|x4]
//! pdfrust-cli pdfa      <pdf> -o out.pdf --icc profile.icc [--a3]
//! ```

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use pdfrust_edit::*;

pub const USAGE: &str = "  pdfrust-cli encrypt   <pdf> -o out.pdf [--user PW] [--owner PW] [--aes128 | --rc4] [--keep-metadata-clear]
                        [--no-print] [--no-print-hq] [--no-modify] [--no-copy] [--no-annotate] [--no-fill]
                        [--no-accessibility] [--no-assemble] [--password PW (of an encrypted input: owner)]
  pdfrust-cli decrypt   <pdf> -o out.pdf --password PW
  pdfrust-cli optimize  <pdf> -o out.pdf [--screen | --ppi N] [--linearize] [--remove-js] [--remove-dests] [--password PW]
                        [--jpeg Q (re-encode colour/gray images as JPEG, 1-100)] [--ccitt] [--subset-fonts]
  pdfrust-cli linearize <pdf> -o out.pdf [--password PW]
  pdfrust-cli audit     <pdf> [--password PW]
  pdfrust-cli check-linearization <pdf> [--password PW]
  pdfrust-cli pdfa-check <pdf> [--standard a1b|a2b|a3b|x1a|x3|x4]
  pdfrust-cli pdfa      <pdf> -o out.pdf --icc profile.icc [--condition NAME] [--a3]";

const COMMANDS: [&str; 8] = ["encrypt", "decrypt", "optimize", "linearize", "audit", "check-linearization", "pdfa-check", "pdfa"];

pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first()?;
    if !COMMANDS.contains(&cmd.as_str()) {
        return None;
    }
    Some(run(cmd, &args[1..]))
}

fn run(cmd: &str, args: &[String]) -> Result<i32> {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut enc = Encryption::new(Algorithm::Aes256, "", "");
    let mut settings = OptimizeOptions::lossless();
    let mut linear = false;
    let mut standard = Standard::PdfA2b;
    let mut icc: Option<PathBuf> = None;
    let mut condition = "sRGB IEC61966-2.1".to_owned();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("missing value for {a}"));
        match a.as_str() {
            "-o" | "--out" => out = Some(val()?.into()),
            "--password" => password = Some(val()?),
            "--user" => enc.user_password = val()?,
            "--owner" => enc.owner_password = val()?,
            "--aes128" => enc.algorithm = Algorithm::Aes128,
            "--rc4" => enc.algorithm = Algorithm::Rc4_128,
            "--keep-metadata-clear" => enc.encrypt_metadata = false,
            "--no-print" => enc.permissions.print = false,
            "--no-print-hq" => enc.permissions.print_high_quality = false,
            "--no-modify" => enc.permissions.modify = false,
            "--no-copy" => enc.permissions.copy = false,
            "--no-annotate" => enc.permissions.annotate = false,
            "--no-fill" => enc.permissions.fill_forms = false,
            "--no-accessibility" => enc.permissions.accessibility = false,
            "--no-assemble" => enc.permissions.assemble = false,
            "--screen" => settings = OptimizeOptions::screen(),
            "--ppi" => {
                let ppi: f32 = val()?.parse()?;
                settings.images.color = Some(Downsample::to(ppi));
                settings.images.gray = Some(Downsample::to(ppi));
                settings.images.mono = Some(Downsample::to(ppi * 2.0));
            }
            "--linearize" => linear = true,
            "--remove-js" => settings.remove_javascript = true,
            "--remove-dests" => settings.remove_unused_destinations = true,
            "--jpeg" => settings.images.jpeg_quality = Some(val()?.parse::<u8>()?.clamp(1, 100)),
            "--ccitt" => settings.images.mono_ccitt = true,
            "--subset-fonts" => settings.subset_fonts = true,
            "--standard" => {
                standard = match val()?.to_ascii_lowercase().as_str() {
                    "a1b" => Standard::PdfA1b,
                    "a2b" => Standard::PdfA2b,
                    "a3b" => Standard::PdfA3b,
                    "x1a" => Standard::PdfX1a,
                    "x3" => Standard::PdfX3,
                    "x4" => Standard::PdfX4,
                    s => bail!("unknown standard {s}"),
                }
            }
            "--icc" => icc = Some(val()?.into()),
            "--condition" => condition = val()?,
            "--a3" => standard = Standard::PdfA3b,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            s if s.starts_with('-') && s.len() > 1 => bail!("unknown flag {s}\n{USAGE}"),
            s => input = Some(s.into()),
        }
    }
    let input = input.ok_or_else(|| anyhow!("no input file\n{USAGE}"))?;
    let opts = Options { password: password.clone(), ..Options::default() };
    let doc = Doc::open_with(&input, password.as_deref())?;
    let need_out = || out.clone().ok_or_else(|| anyhow!("-o is required\n{USAGE}"));
    let progress = Progress::new();
    match cmd {
        "encrypt" => {
            let o = protect(doc, &need_out()?, &enc, &opts, &progress)?;
            println!("{} pages, {} bytes, {:?}", o.pages, o.bytes, enc.algorithm);
        }
        "decrypt" => {
            let o = unprotect(doc, &need_out()?, &opts, &progress)?;
            println!("{} pages, {} bytes, not encrypted", o.pages, o.bytes);
        }
        "optimize" => {
            let output = Output { linearize: linear, ..Output::default() };
            let (o, r) = optimize(doc, &need_out()?, &opts, &settings, &output, &progress)?;
            println!("{} -> {} bytes ({} pages)", r.before.file_bytes, o.bytes, o.pages);
            for (b, a) in r.before.rows.iter().zip(&r.after.rows) {
                println!("  {:<12} {:>12} -> {:>12}", format!("{:?}", b.category), b.bytes, a.bytes);
            }
            println!(
                "  images downsampled {}, recompressed {}; streams recompressed {}; duplicates merged {}; resources removed {}",
                r.images_downsampled, r.images_recompressed, r.streams_recompressed, r.duplicates_merged, r.resources_removed
            );
            for s in r.removed.iter().chain(&r.images_skipped) {
                println!("  {s}");
            }
            for c in &r.image_changes {
                println!("  image {}: {}x{} {} bytes -> {}x{} {} bytes ({})", c.object, c.old.0, c.old.1, c.old.2, c.new.0, c.new.1, c.new.2, c.how);
            }
            for f in &r.fonts_subset {
                println!("  font {}: {} of {} glyphs, {} -> {} bytes", f.name, f.glyphs_kept, f.glyphs_total, f.old_bytes, f.new_bytes);
            }
            for s in &r.fonts_not_subset {
                println!("  font kept whole: {s}");
            }
        }
        "linearize" => {
            let o = linearize(doc, &need_out()?, &opts, &Output::default(), &progress)?;
            println!("{} pages, {} bytes, linearized", o.pages, o.bytes);
        }
        "audit" => {
            let a = audit(&doc);
            println!("{} bytes", a.file_bytes);
            for r in &a.rows {
                println!("  {:<12} {:>12} bytes {:>8} objects", format!("{:?}", r.category), r.bytes, r.objects);
            }
            for f in &a.fonts {
                println!(
                    "  font {} ({}): {}{}, {} bytes",
                    f.name,
                    f.kind,
                    if f.embedded { "embedded" } else { "not embedded" },
                    if f.subset { ", subset" } else if f.embedded { ", whole font" } else { "" },
                    f.program_bytes
                );
            }
        }
        "check-linearization" => {
            let data = std::fs::read(&input)?;
            match check_linearization(&data, password.as_deref().unwrap_or("")) {
                Ok(l) => println!("linearized: {} pages, first page ends at {}, {} shared objects", l.pages, l.first_page_end, l.shared_objects),
                Err(e) => {
                    for x in e {
                        println!("  {x}");
                    }
                    return Ok(1);
                }
            }
        }
        "pdfa-check" => {
            let claims = detect_standards(&doc);
            println!("claims: {claims:?}");
            let c = check_standard(&doc, standard);
            println!("{}: {}", standard.name(), if c.passes { "the structural checks pass" } else { "fails" });
            for i in &c.issues {
                println!("  [{}] {}{}", i.rule, i.message, if i.fixable { " (fixable)" } else { "" });
            }
            return Ok(i32::from(!c.passes));
        }
        "pdfa" => {
            let icc = icc.map(std::fs::read).transpose()?;
            let o = PdfaOptions { standard, icc_profile: icc, output_condition: condition };
            let r = convert_to_pdfa(doc, &need_out()?, &opts, &o, &progress)?;
            for f in &r.fixes {
                println!("  fixed: {f}");
            }
            for i in &r.result.issues {
                println!("  [{}] {}", i.rule, i.message);
            }
            println!("{}", if r.identified { format!("written as {}", standard.name()) } else { "NOT conformant: written without a PDF/A identification".into() });
            return Ok(i32::from(!r.identified));
        }
        _ => unreachable!(),
    }
    Ok(0)
}
