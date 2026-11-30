//! `compare`: the differences between two PDFs (`pdfrust_scene::compare`),
//! for automation.
//!
//! ```text
//! pdfrust-cli compare <old.pdf> <new.pdf> [--ignore-case] [--ignore-whitespace]
//!     [--ignore-diacritics] [--ignore-headers] [--ignore-page-numbers]
//!     [--same-pages] [--no-visual] [--report out.md|out.txt] [--exit-code]
//! ```
//! Without `--report` the plain-text report goes to stdout. `--exit-code`:
//! exit status 1 when the documents differ, 0 when they do not (2 on
//! errors, as every command). Comments and form fields are not compared
//! here (the application compares them).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow, bail};
use pdfrust_core::PageSource;
use pdfrust_scene::Document;
use pdfrust_scene::compare::{
    AttachmentInput, CompareOptions, CompareSource, DocMeta, PageAlignment, PageInput, Raster, ReportFormat, ReportLabels, compare,
    write_report,
};

pub const USAGE: &str = "  pdfrust-cli compare <old.pdf> <new.pdf> [--ignore-case] [--ignore-whitespace] [--ignore-diacritics]
                     [--ignore-headers] [--ignore-page-numbers] [--same-pages] [--no-visual]
                     [--report out.md|out.txt] [--exit-code]   (exit 1 with --exit-code when they differ)";

/// Run `compare` if the command line asks for it (`None`: another command).
pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("compare") {
        return None;
    }
    Some(run(&args[1..]))
}

#[derive(Default, Debug, PartialEq)]
struct Opts {
    files: Vec<PathBuf>,
    report: Option<PathBuf>,
    exit_code: bool,
    ignore_case: bool,
    ignore_whitespace: bool,
    ignore_diacritics: bool,
    ignore_headers: bool,
    ignore_page_numbers: bool,
    same_pages: bool,
    no_visual: bool,
}

fn parse(args: &[String]) -> Result<Option<Opts>> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--report" | "-o" => o.report = Some(it.next().ok_or_else(|| anyhow!("missing value for {a}"))?.into()),
            "--exit-code" => o.exit_code = true,
            "--ignore-case" => o.ignore_case = true,
            "--ignore-whitespace" => o.ignore_whitespace = true,
            "--ignore-diacritics" => o.ignore_diacritics = true,
            "--ignore-headers" => o.ignore_headers = true,
            "--ignore-page-numbers" => o.ignore_page_numbers = true,
            "--same-pages" => o.same_pages = true,
            "--no-visual" => o.no_visual = true,
            "-h" | "--help" => return Ok(None),
            s if s.starts_with('-') => bail!("unknown flag {s}\n{USAGE}"),
            s => o.files.push(s.into()),
        }
    }
    if o.files.len() != 2 {
        bail!("compare needs two files\n{USAGE}");
    }
    Ok(Some(o))
}

/// The pages of a document for the comparison, rendered with hayro for the
/// visual part.
struct Source(std::sync::Arc<Document>);

impl CompareSource for Source {
    fn page_count(&self) -> usize {
        self.0.page_count()
    }

    fn page(&self, index: usize) -> PageInput {
        let s = self.0.page_size(index);
        let rotation = self.0.raw_pdf().pages().get(index).map_or(0, |p| {
            use hayro::hayro_syntax::page::Rotation;
            match p.rotation() {
                Rotation::None => 0,
                Rotation::Horizontal => 90,
                Rotation::Flipped => 180,
                Rotation::FlippedHorizontal => 270,
            }
        });
        PageInput { text: self.0.page_text(index).unwrap_or_default(), size: (s.width, s.height), rotation, label: self.0.page_label(index) }
    }

    fn render(&self, index: usize, scale: f32) -> Option<Raster> {
        let pdf = self.0.raw_pdf();
        let pages = pdf.pages();
        let p = pages.get(index)?;
        let cache = hayro::RenderCache::new();
        let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hayro::render(
                p,
                &cache,
                &hayro::hayro_interpret::InterpreterSettings::default(),
                &hayro::RenderSettings::default(),
                &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
            )
        }))
        .ok()?;
        let (w, h) = (pix.width() as usize, pix.height() as usize);
        let gray = pix.data_as_u8_slice().chunks_exact(4).map(|px| ((px[0] as u32 * 299 + px[1] as u32 * 587 + px[2] as u32 * 114) / 1000) as u8).collect();
        Some(Raster { width: w, height: h, gray })
    }
}

/// The document lists the command line compares (no comments or fields).
fn meta(doc: &Document) -> DocMeta {
    fn walk(nodes: &[pdfrust_scene::OutlineNode], depth: usize, out: &mut Vec<String>) {
        for n in nodes {
            if out.len() >= 100_000 {
                return;
            }
            out.push(format!("{}{}", "  ".repeat(depth.min(32)), n.title));
            walk(&n.children, depth + 1, out);
        }
    }
    let info = doc.document_info();
    let mut outline = Vec::new();
    walk(&doc.outline_nodes(), 0, &mut outline);
    DocMeta {
        info: info.info.iter().map(|e| (e.key.clone(), e.value.to_string())).collect(),
        outline,
        attachments: doc
            .attachments()
            .into_iter()
            .map(|a| AttachmentInput { name: a.name, size: a.size, checksum: a.checksum })
            .collect(),
        comments: Vec::new(),
        fields: Vec::new(),
    }
}

fn run(args: &[String]) -> Result<i32> {
    let Some(o) = parse(args)? else {
        println!("{USAGE}");
        return Ok(0);
    };
    let old = Document::open(&o.files[0]).map_err(|e| anyhow!("{}: {e}", o.files[0].display()))?;
    let new = Document::open(&o.files[1]).map_err(|e| anyhow!("{}: {e}", o.files[1].display()))?;
    let opts = CompareOptions {
        alignment: if o.same_pages { PageAlignment::SameNumbers } else { PageAlignment::Similarity },
        ignore_case: o.ignore_case,
        ignore_whitespace: o.ignore_whitespace,
        ignore_diacritics: o.ignore_diacritics,
        ignore_headers_footers: o.ignore_headers,
        ignore_page_numbers: o.ignore_page_numbers,
        visual: !o.no_visual,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let (ma, mb) = (meta(&old), meta(&new));
    let (sa, sb) = (Source(old.clone()), Source(new.clone()));
    let r = compare(&sa, &sb, &ma, &mb, &opts, &cancel, &mut |_| {});
    let labels_a: Vec<String> = (0..old.page_count()).map(|i| old.page_label(i)).collect();
    let labels_b: Vec<String> = (0..new.page_count()).map(|i| new.page_label(i)).collect();
    let name = |p: &PathBuf| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    let format = match o.report.as_ref().and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown") => ReportFormat::Markdown,
        _ => ReportFormat::Text,
    };
    let report = write_report(&r, &name(&o.files[0]), &name(&o.files[1]), &labels_a, &labels_b, format, &ReportLabels::default());
    match &o.report {
        Some(path) => {
            std::fs::write(path, report.as_bytes())?;
            println!("{} differences; report written to {}", r.summary.total(), path.display());
        }
        None => print!("{report}"),
    }
    Ok(if o.exit_code && r.has_differences() { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn options_parse() {
        let o = parse(&args("a.pdf b.pdf --ignore-case --report r.md --exit-code --no-visual")).unwrap().unwrap();
        assert_eq!(o.files, vec![PathBuf::from("a.pdf"), PathBuf::from("b.pdf")]);
        assert!(o.ignore_case && o.exit_code && o.no_visual && !o.ignore_whitespace);
        assert_eq!(o.report, Some(PathBuf::from("r.md")));
        assert!(parse(&args("a.pdf")).is_err());
        assert!(parse(&args("a.pdf b.pdf --bogus")).is_err());
        assert!(parse(&args("--help")).unwrap().is_none());
    }
}
