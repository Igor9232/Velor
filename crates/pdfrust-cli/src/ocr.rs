//! OCR of scanned PDFs (see `pdfrust-ocr`):
//!
//! ```text
//! pdfrust-cli ocr <in.pdf> [--lang hr|auto|profile] [--pages 1-5] [--dpi 300]
//!                 [--force] [--deskew] [--no-contrast]
//!                 [--out out.pdf | --text out.txt | --hocr out.hocr]
//! pdfrust-cli ocr --languages
//! ```

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use pdfrust_core::PageSource;
use pdfrust_ocr::{
    CancelToken, Engine, LanguageChoice, LayerOptions, OcrPage, OcrPolicy, PageOptions, PageOutcome, ocr_document,
    searchable_pdf, to_hocr, to_text,
};
use pdfrust_scene::Document;

pub const USAGE: &str = "  pdfrust-cli ocr <pdf> [--lang hr|auto|profile] [--pages 1-5] [--dpi 300] [--force] [--deskew] [--no-contrast]
                  [--out out.pdf | --text out.txt | --hocr out.hocr]   (no output: the text to stdout)
  pdfrust-cli ocr --languages";

/// Run `ocr` if the command line asks for it (`None`: another command).
pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("ocr") {
        return None;
    }
    Some(run(&args[1..]))
}

#[derive(Default)]
struct Opts {
    input: Option<PathBuf>,
    lang: Option<String>,
    pages: Option<String>,
    dpi: Option<f32>,
    out: Option<PathBuf>,
    text: Option<PathBuf>,
    hocr: Option<PathBuf>,
    force: bool,
    deskew: bool,
    no_contrast: bool,
    languages: bool,
}

fn parse(args: &[String]) -> Result<Opts> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("missing value for {a}"));
        match a.as_str() {
            "--lang" | "-l" => o.lang = Some(val()?),
            "--pages" | "-p" => o.pages = Some(val()?),
            "--dpi" => o.dpi = Some(val()?.parse()?),
            "--out" | "-o" => o.out = Some(val()?.into()),
            "--text" => o.text = Some(val()?.into()),
            "--hocr" => o.hocr = Some(val()?.into()),
            "--force" => o.force = true,
            "--deskew" => o.deskew = true,
            "--no-contrast" => o.no_contrast = true,
            "--languages" => o.languages = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            s if s.starts_with('-') => bail!("unknown flag {s}\n{USAGE}"),
            s => o.input = Some(s.into()),
        }
    }
    Ok(o)
}

fn run(args: &[String]) -> Result<i32> {
    let o = parse(args)?;
    let engine = Engine::new()?;
    if o.languages {
        let profile = engine.profile_languages().unwrap_or_default();
        println!("OCR languages (installed):");
        for l in engine.languages()? {
            println!("  {:<10} {}", l.tag, l.name);
        }
        println!("user languages: {}", profile.join(", "));
        println!("largest image side: {} px", engine.max_image_dimension());
        return Ok(0);
    }
    let input = o.input.clone().ok_or_else(|| anyhow!("no input file\n{USAGE}"))?;
    if [o.out.is_some(), o.text.is_some(), o.hocr.is_some()].iter().filter(|b| **b).count() > 1 {
        bail!("give one of --out, --text, --hocr");
    }
    let doc = Document::open(&input)?;
    let pages: Vec<usize> = match &o.pages {
        Some(p) => pdfrust_edit::parse_pages(p, doc.page_count()).map_err(|e| anyhow!("--pages: {e}"))?,
        None => (0..doc.page_count()).collect(),
    };
    let mut opts = PageOptions {
        language: o.lang.as_deref().map(LanguageChoice::parse).unwrap_or_default(),
        policy: if o.force { OcrPolicy::Always } else { OcrPolicy::Auto },
        ..Default::default()
    };
    if let Some(d) = o.dpi {
        opts.dpi = d;
    }
    opts.preprocess.deskew = o.deskew;
    opts.preprocess.contrast = !o.no_contrast;
    let tags = engine.resolve(&opts.language)?;
    eprintln!("language: {}", tags.join(" / "));
    let t0 = Instant::now();
    let cancel = CancelToken::new();
    let mut last = (usize::MAX, -1i32);
    let results = ocr_document(&engine, &doc, &pages, &opts, &cancel, &mut |p| {
        let pct = (p.fraction * 100.0) as i32;
        if (p.page, pct / 5) != last {
            last = (p.page, pct / 5);
            eprint!("\rpage {} ({}/{})  {pct:3} %   ", p.page + 1, (p.done + 1).min(p.total), p.total);
        }
    })?;
    eprintln!();
    let mut recognized: Vec<OcrPage> = Vec::new();
    for (index, outcome) in results {
        match outcome {
            PageOutcome::Recognized(p) => {
                eprintln!("page {}: {} words ({}, {:.0} dpi)", index + 1, p.word_count(), p.language, p.dpi);
                recognized.push(p);
            }
            PageOutcome::Skipped(a) => {
                let why = if a.has_ocr_layer {
                    "has an OCR text layer already"
                } else if a.text_chars > opts.heuristic.max_text_chars {
                    "has text"
                } else {
                    "is not a scan"
                };
                eprintln!("page {}: skipped, {why} ({} characters, {:.0} % images); --force to recognize it", index + 1, a.text_chars, a.image_coverage * 100.0);
            }
        }
    }
    eprintln!("{} pages recognized in {:.1} s", recognized.len(), t0.elapsed().as_secs_f64());
    if let Some(out) = &o.out {
        let (bytes, report) = searchable_pdf(&doc, &recognized, &LayerOptions { force: o.force, heuristic: opts.heuristic })?;
        // The input stays mapped until `doc` is dropped (it may be `out`).
        drop(doc);
        let mut tmp = out.clone().into_os_string();
        tmp.push(".pdfrust-ocr-tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, out).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        eprintln!(
            "{}: text layer on {} pages{}",
            out.display(),
            report.written.len() + report.replaced.len(),
            if report.replaced.is_empty() { String::new() } else { format!(" ({} replaced)", report.replaced.len()) }
        );
    } else if let Some(path) = &o.text {
        std::fs::write(path, to_text(&recognized))?;
        eprintln!("{}", path.display());
    } else if let Some(path) = &o.hocr {
        let title = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        std::fs::write(path, to_hocr(&recognized, &title))?;
        eprintln!("{}", path.display());
    } else {
        print!("{}", to_text(&recognized));
    }
    Ok(0)
}
