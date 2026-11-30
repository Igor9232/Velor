//! Organizing, page boxes, stamps, new documents and export on the command
//! line (see `pdfrust-edit`), and batch page export as PNG images.
//!
//! ```text
//! pdfrust-cli export-pages <pdf> [--pages "1-3"] [--dpi 150] -o "out-{page}.png"
//! pdfrust-cli watermark    <pdf> --text "DRAFT" [--opacity 0.3] [--rotate 45] [--size 60] [--under] [--pages ..] -o out.pdf
//! pdfrust-cli page-numbers <pdf> [--format "{page} / {pages}"] [--pages ..] -o out.pdf
//! pdfrust-cli bates        a.pdf b.pdf ... --prefix ABC- [--digits 6] [--start 1] -o DIR
//! pdfrust-cli unstamp      <pdf> -o out.pdf
//! pdfrust-cli nup          <pdf> [--per 4] -o out.pdf
//! pdfrust-cli resize       <pdf> --to a4|a3|a5|letter|legal|WxH [--pages ..] -o out.pdf
//! pdfrust-cli crop         <pdf> --margins "t,r,b,l" [--pages ..] -o out.pdf
//! pdfrust-cli images-to-pdf a.png b.jpg ... [--fit a4] -o out.pdf
//! pdfrust-cli extract-images <pdf> [--pages ..] -o DIR
//! pdfrust-cli outline      <pdf> [--json]
//! pdfrust-cli interleave   front.pdf back.pdf [--reverse] -o out.pdf
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use pdfrust_edit::*;

pub const USAGE: &str = "  pdfrust-cli export-pages <pdf> [--pages \"1-3\"] [--dpi 150] -o \"out-{page}.png\"   (CPU renderer; {page} is 1-based)
  pdfrust-cli watermark    <pdf> --text T [--opacity 0.3] [--rotate 45] [--size 60] [--under] [--pages ..] -o out.pdf
  pdfrust-cli page-numbers <pdf> [--format \"{page} / {pages}\"] [--pages ..] -o out.pdf
  pdfrust-cli bates        a.pdf b.pdf ... [--prefix P] [--digits 6] [--start 1] -o DIR
  pdfrust-cli unstamp      <pdf> -o out.pdf   (removes PDFRUST watermarks, headers, footers, Bates numbers)
  pdfrust-cli nup          <pdf> [--per 2|4|6|9] -o out.pdf
  pdfrust-cli resize       <pdf> --to a4|a3|a5|letter|legal|WxH [--pages ..] -o out.pdf
  pdfrust-cli crop         <pdf> --margins \"t,r,b,l\" [--pages ..] -o out.pdf
  pdfrust-cli images-to-pdf a.png b.jpg ... [--fit a4|letter|dpi] -o out.pdf
  pdfrust-cli extract-images <pdf> [--pages ..] -o DIR
  pdfrust-cli outline      <pdf> [--json]
  pdfrust-cli interleave   front.pdf back.pdf [--reverse] -o out.pdf";

const COMMANDS: [&str; 12] = [
    "export-pages", "watermark", "page-numbers", "bates", "unstamp", "nup", "resize", "crop", "images-to-pdf", "extract-images", "outline",
    "interleave",
];

pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first()?;
    if !COMMANDS.contains(&cmd.as_str()) {
        return None;
    }
    Some(run(cmd, &args[1..]))
}

#[derive(Default)]
struct Args {
    inputs: Vec<PathBuf>,
    out: Option<PathBuf>,
    flags: Vec<(String, String)>,
    switches: Vec<String>,
}

impl Args {
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.iter().rev().find(|f| f.0 == k).map(|f| f.1.as_str())
    }
    fn num(&self, k: &str, default: f64) -> Result<f64> {
        self.get(k).map_or(Ok(default), |v| v.parse().map_err(|_| anyhow!("{k}: not a number: {v}")))
    }
    fn on(&self, k: &str) -> bool {
        self.switches.iter().any(|s| s == k)
    }
    fn input(&self) -> Result<&Path> {
        self.inputs.first().map(PathBuf::as_path).ok_or_else(|| anyhow!("no input file\n{USAGE}"))
    }
    fn out(&self) -> Result<&Path> {
        self.out.as_deref().ok_or_else(|| anyhow!("-o is required"))
    }
    fn opts(&self) -> Options {
        Options { password: self.get("--password").map(str::to_owned), classic: self.on("--classic"), ..Options::default() }
    }
    fn pages(&self, count: usize) -> Result<Vec<usize>> {
        match self.get("--pages") {
            Some(p) => parse_pages(p, count).map_err(|e| anyhow!("{e}")),
            None => Ok((0..count).collect()),
        }
    }
}

const SWITCHES: [&str; 5] = ["--under", "--json", "--reverse", "--classic", "--frame"];

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-o" | "--out" => a.out = Some(it.next().ok_or_else(|| anyhow!("missing value for -o"))?.into()),
            s if SWITCHES.contains(&s) => a.switches.push(s.to_owned()),
            s if s.starts_with("--") => a.flags.push((s.to_owned(), it.next().ok_or_else(|| anyhow!("missing value for {s}"))?.clone())),
            s => a.inputs.push(s.into()),
        }
    }
    Ok(a)
}

fn paper_size(s: &str) -> Result<(f64, f64)> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "a3" => paper::A3,
        "a4" => paper::A4,
        "a5" => paper::A5,
        "letter" => paper::LETTER,
        "legal" => paper::LEGAL,
        "tabloid" => paper::TABLOID,
        other => {
            let (w, h) = other.split_once('x').ok_or_else(|| anyhow!("not a paper size: {s}"))?;
            (w.trim().parse()?, h.trim().parse()?)
        }
    })
}

fn report(o: &Outcome) {
    println!("{} pages, {} bytes -> {}", o.pages, o.bytes, o.files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", "));
    if o.decrypted {
        println!("note: an input was encrypted; the output is not");
    }
    if o.signatures_removed {
        println!("note: an input was signed; the output has no signatures");
    }
}

fn run(cmd: &str, args: &[String]) -> Result<i32> {
    let a = parse(args)?;
    let p = Progress::new();
    let open = || Doc::open_with(a.input()?, a.get("--password")).map_err(|e| anyhow!("{e}"));
    let e = |e: EditError| anyhow!("{e}");
    match cmd {
        "export-pages" => {
            let input = a.input()?;
            let out = a.out()?.to_string_lossy().into_owned();
            let dpi = a.num("--dpi", 150.0)?;
            let count = open()?.page_count();
            let pages = a.pages(count)?;
            if pages.len() > 1 && !out.contains("{page}") {
                bail!("-o needs {{page}} for more than one page");
            }
            export_pages(input, &pages, dpi as f32, &out)?;
        }
        "watermark" => {
            let text = a.get("--text").ok_or_else(|| anyhow!("--text is required"))?;
            let mut wm = Watermark::text(text);
            wm.opacity = a.num("--opacity", 0.3)? as f32;
            wm.rotation = a.num("--rotate", 45.0)?;
            if let StampSource::Text { style, .. } = &mut wm.source {
                style.size = a.num("--size", 60.0)?;
            }
            wm.over = !a.on("--under");
            let doc = open()?;
            wm.pages.pages = Some(a.pages(doc.page_count())?);
            let o = add_watermark(doc, &wm, a.out()?, &a.opts(), &p).map_err(e)?;
            report(&o.outcome);
        }
        "page-numbers" => {
            let mut hf = HeaderFooter::page_numbers(a.get("--format").unwrap_or("{page} / {pages}"), 1);
            let doc = open()?;
            hf.pages.pages = Some(a.pages(doc.page_count())?);
            let o = add_header_footer(doc, &hf, a.out()?, &a.opts(), &p).map_err(e)?;
            report(&o.outcome);
        }
        "bates" => {
            let dir = a.out()?;
            let b = Bates {
                prefix: a.get("--prefix").unwrap_or("").into(),
                suffix: a.get("--suffix").unwrap_or("").into(),
                digits: a.num("--digits", 6.0)? as usize,
                start: a.num("--start", 1.0)? as u64,
            };
            let hf = HeaderFooter { bates: Some(b), ..HeaderFooter::default() };
            let files: Vec<(PathBuf, PathBuf)> = a.inputs.iter().map(|i| (i.clone(), dir.join(i.file_name().unwrap_or_default()))).collect();
            for o in bates_number(&files, &hf, &a.opts(), &p).map_err(e)? {
                report(&o.outcome);
                println!("next number: {}", o.next_bates.unwrap_or(0));
            }
        }
        "unstamp" => {
            let o = remove_stamps(open()?, &[], a.out()?, &a.opts(), &p).map_err(e)?;
            println!("{} pages had stamps", o.stamped);
            report(&o.outcome);
        }
        "nup" => {
            let doc = open()?;
            let mut layout = NUp::preset(a.num("--per", 4.0)? as usize, paper_size(a.get("--paper").unwrap_or("a4"))?);
            layout.frame = a.on("--frame");
            let pages = a.pages(doc.page_count())?;
            report(&n_up(doc, &pages, &layout, a.out()?, &a.opts(), &p).map_err(e)?);
        }
        "resize" => {
            let to = paper_size(a.get("--to").ok_or_else(|| anyhow!("--to is required"))?)?;
            let doc = open()?;
            let pages = a.pages(doc.page_count())?;
            report(&resize_pages(doc, &pages, to, a.out()?, &a.opts(), &p).map_err(e)?);
        }
        "crop" => {
            let m: Vec<f64> = a.get("--margins").ok_or_else(|| anyhow!("--margins is required"))?.split(',').map(|v| v.trim().parse()).collect::<Result<_, _>>()?;
            let [top, right, bottom, left] = m[..] else { bail!("--margins needs four numbers: top,right,bottom,left") };
            let doc = open()?;
            let pages = a.pages(doc.page_count())?;
            let spec = BoxSpec::Margins { top, right, bottom, left };
            report(&set_boxes(doc, &pages, &[(PageBox::Crop, spec)], a.out()?, &a.opts(), &p).map_err(e)?);
        }
        "images-to-pdf" => {
            let fit = match a.get("--fit").unwrap_or("a4") {
                "dpi" => ImageFit::Dpi(a.num("--dpi", 96.0)?),
                s => ImageFit::Page { size: paper_size(s)?, margin: a.num("--margin", 0.0)?, orient: true },
            };
            report(&create_from_images(&a.inputs, fit, a.out()?, &p).map_err(e)?);
        }
        "extract-images" => {
            let doc = open()?;
            let pages = a.pages(doc.page_count())?;
            let stem = a.input()?.file_stem().map_or("page".into(), |s| s.to_string_lossy().into_owned());
            let (files, skipped) = extract_images(&doc, &pages, a.out()?, &stem).map_err(e)?;
            println!("{} images written to {}, {skipped} left out", files.len(), a.out()?.display());
        }
        "outline" => {
            let tree = read_outline(&open()?);
            print!("{}", if a.on("--json") { outline_json(&tree) + "\n" } else { outline_text(&tree) });
        }
        "interleave" => {
            let [x, y] = &a.inputs[..] else { bail!("give two files") };
            let pw = a.get("--password");
            let (x, y) = (Doc::open_with(x, pw).map_err(e)?, Doc::open_with(y, pw).map_err(e)?);
            report(&interleave(x, Some(y), a.on("--reverse"), a.out()?, &a.opts(), &p).map_err(e)?);
        }
        _ => unreachable!(),
    }
    Ok(0)
}

/// Pages rendered by the CPU reference renderer at `dpi`, one PNG each.
fn export_pages(input: &Path, pages: &[usize], dpi: f32, out: &str) -> Result<()> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};

    let data = std::fs::read(input)?;
    let pdf = Pdf::new(Arc::new(data)).map_err(|e| anyhow!("hayro: {e:?}"))?;
    let all = pdf.pages();
    let cache = RenderCache::new();
    let scale = dpi / 72.0;
    for &i in pages {
        let page = all.get(i).ok_or_else(|| anyhow!("page {} out of range", i + 1))?;
        let unit = page.user_unit();
        let pix = hayro::render(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings { x_scale: scale * unit, y_scale: scale * unit, bg_color: WHITE },
        );
        let path = PathBuf::from(out.replace("{page}", &(i + 1).to_string()));
        crate::write_png(&path, pix.width() as u32, pix.height() as u32, pix.data_as_u8_slice())?;
        println!("page {} -> {} ({}x{})", i + 1, path.display(), pix.width(), pix.height());
    }
    Ok(())
}
