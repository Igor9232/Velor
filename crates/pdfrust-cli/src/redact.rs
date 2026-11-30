//! Redaction and sanitizing on the command line (see `pdfrust-edit`):
//!
//! ```text
//! pdfrust-cli redact   <pdf> [--area "PAGE:x0,y0,x1,y1"]... [--no-annotations]
//!                      [--fill r,g,b | --no-fill] [--text "Redacted"]
//!                      [--rasterize never|unsafe|always] [--dpi N] [--sanitize] -o out.pdf
//! pdfrust-cli sanitize <pdf> [--only item,item,...] -o out.pdf
//! pdfrust-cli scan     <pdf>
//! ```
//!
//! Areas are in PDF points of the page's default user space, pages 1-based.

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use pdfrust_edit::{AnnotationFilter, Area, FieldAction, Options, Progress, Rasterize, RedactOptions, SanitizeOptions, SanitizeReport};

pub const USAGE: &str = "  pdfrust-cli redact   <pdf> [--area \"PAGE:x0,y0,x1,y1\"]... [--no-annotations] [--fill r,g,b | --no-fill]
                       [--text \"Redacted\"] [--rasterize never|unsafe|always] [--dpi N] [--sanitize] -o out.pdf
  pdfrust-cli sanitize <pdf> [--only metadata,attachments,javascript,actions,remote,hidden-layers,layers,comments,
                       annotations,flatten-fields,remove-fields,hidden-text,crop,thumbnails,private,search,links,structure] -o out.pdf
  pdfrust-cli scan     <pdf>   (what sanitize would find; nothing is written)
    every command: [--password PW] [--classic]";

const COMMANDS: [&str; 3] = ["redact", "sanitize", "scan"];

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
    let mut base = Options::default();
    let mut ro = RedactOptions::default();
    let mut sanitize = false;
    let mut only: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("missing value for {a}"));
        match a.as_str() {
            "-o" | "--out" => out = Some(PathBuf::from(val()?)),
            "--password" => base.password = Some(val()?),
            "--classic" => base.classic = true,
            "--area" => ro.areas.push(parse_area(&val()?)?),
            "--no-annotations" => ro.apply_annotations = false,
            "--fill" => {
                let v: Vec<f32> = val()?.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>()?;
                if v.len() != 3 {
                    bail!("--fill takes r,g,b (0..1)");
                }
                ro.fill = Some([v[0], v[1], v[2]]);
            }
            "--no-fill" => ro.fill = None,
            "--text" => ro.overlay_text = Some(val()?),
            "--rasterize" => {
                ro.rasterize = match val()?.as_str() {
                    "never" => Rasterize::Never,
                    "unsafe" => Rasterize::WhenUnsafe,
                    "always" => Rasterize::Always,
                    v => bail!("--rasterize: never, unsafe or always, not {v}"),
                }
            }
            "--dpi" => ro.dpi = val()?.parse()?,
            "--sanitize" => sanitize = true,
            "--only" => only = Some(val()?),
            s if s.starts_with('-') => bail!("unknown flag {s}\n{USAGE}"),
            s => input = Some(PathBuf::from(s)),
        }
    }
    let input = input.ok_or_else(|| anyhow!("no input file\n{USAGE}"))?;
    let progress = Progress::new();
    match cmd {
        "scan" => {
            let r = pdfrust_edit::scan(&input, &base)?;
            print_report(&r, false);
            Ok(0)
        }
        "redact" => {
            let out = out.ok_or_else(|| anyhow!("-o is missing"))?;
            if sanitize {
                ro.sanitize = Some(SanitizeOptions::all());
            }
            let r = pdfrust_edit::redact(&input, &out, &ro, &base, &progress)?;
            let p = &r.report;
            println!(
                "{}: {} areas on {} pages ({} annotations applied); {} glyphs, {} paths removed, {} clipped, {} images redacted, {} forms rewritten, {} annotations removed, {} field values removed",
                out.display(),
                p.areas,
                p.pages.len(),
                p.annotations_applied,
                p.glyphs_removed,
                p.paths_removed,
                p.paths_clipped,
                p.images_redacted,
                p.forms_rewritten,
                p.annotations_removed,
                p.fields_cleared
            );
            if !p.rasterized.is_empty() {
                let l: Vec<String> = p.rasterized.iter().map(|x| (x + 1).to_string()).collect();
                println!("rasterized pages: {}", l.join(", "));
            }
            for n in &p.notices {
                println!("note: {n}");
            }
            if let Some(s) = &p.sanitize {
                print_report(s, true);
            }
            Ok(0)
        }
        _ => {
            let out = out.ok_or_else(|| anyhow!("-o is missing"))?;
            let opts = match only {
                None => SanitizeOptions::all(),
                Some(list) => parse_only(&list)?,
            };
            let r = pdfrust_edit::sanitize(&input, &out, &opts, &base, &progress)?;
            println!("{}:", out.display());
            print_report(&r.report, true);
            Ok(0)
        }
    }
}

fn parse_area(s: &str) -> Result<Area> {
    let (page, rect) = s.split_once(':').ok_or_else(|| anyhow!("--area PAGE:x0,y0,x1,y1"))?;
    let page: usize = page.trim().parse()?;
    let v: Vec<f64> = rect.split(',').map(|x| x.trim().parse()).collect::<Result<_, _>>()?;
    if page == 0 || v.len() != 4 {
        bail!("--area PAGE:x0,y0,x1,y1 (pages from 1)");
    }
    Ok(Area::new(page - 1, [v[0], v[1], v[2], v[3]]))
}

fn parse_only(list: &str) -> Result<SanitizeOptions> {
    let mut o = SanitizeOptions::default();
    for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match item {
            "metadata" => o.metadata = true,
            "attachments" => o.attachments = true,
            "javascript" => o.javascript = true,
            "actions" => o.actions = true,
            "remote" => o.remote_actions = true,
            "hidden-layers" => o.hidden_layers = true,
            "layers" => o.flatten_layers = true,
            "comments" => o.annotations = AnnotationFilter::Comments,
            "annotations" => o.annotations = AnnotationFilter::All,
            "flatten-fields" => o.form_fields = FieldAction::Flatten,
            "remove-fields" => o.form_fields = FieldAction::Remove,
            "hidden-text" => o.hidden_text = true,
            "crop" => o.outside_crop = true,
            "thumbnails" => o.thumbnails = true,
            "private" => o.private_data = true,
            "search" => o.search_index = true,
            "links" => o.external_links = true,
            "structure" => o.structure = true,
            other => bail!("unknown sanitize item {other}"),
        }
    }
    Ok(o)
}

fn print_report(r: &SanitizeReport, written: bool) {
    for f in &r.findings {
        let state = if f.removed { "removed" } else if written { "kept" } else { "found" };
        let details = if f.details.is_empty() { String::new() } else { format!(" ({})", f.details.join(", ")) };
        println!("  {:?}: {} {state}{details}", f.category, f.count);
    }
    for c in &r.covers {
        println!(
            "  warning: page {}: an opaque {} at [{:.1} {:.1} {:.1} {:.1}] covers {} glyphs and {} images that are still in the file",
            c.page + 1,
            if c.annotation { "annotation" } else { "rectangle" },
            c.rect[0],
            c.rect[1],
            c.rect[2],
            c.rect[3],
            c.glyphs,
            c.images
        );
    }
}
