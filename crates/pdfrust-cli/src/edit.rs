//! Page tools on the command line (see `pdfrust-edit`):
//!
//! ```text
//! pdfrust-cli extract <pdf> --pages "1-3,7" -o out.pdf
//! pdfrust-cli split   <pdf> (--every N | --at "5,9") -o DIR
//! pdfrust-cli merge   a.pdf b.pdf ... -o out.pdf
//! pdfrust-cli delete  <pdf> --pages "2,4-6" -o out.pdf
//! pdfrust-cli insert  <pdf> --from other.pdf [--pages "1-2"] --after N -o out.pdf
//! pdfrust-cli rotate  <pdf> [--pages "1-3"] --by 90|180|270 -o out.pdf
//! ```

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use pdfrust_edit::{Doc, Options, Progress, Split, parse_pages};

pub const USAGE: &str = "  pdfrust-cli extract <pdf> --pages \"1-3,7\" -o out.pdf
  pdfrust-cli split   <pdf> (--every N | --at \"5,9\") -o DIR [--replace]
  pdfrust-cli merge   a.pdf b.pdf ... -o out.pdf
  pdfrust-cli delete  <pdf> --pages \"2,4-6\" -o out.pdf
  pdfrust-cli insert  <pdf> --from other.pdf [--pages \"1-2\"] --after N -o out.pdf   (--after 0: at the start)
  pdfrust-cli rotate  <pdf> [--pages \"1-3\"] --by 90|180|270 -o out.pdf
    every tool: [--password PW] (user or owner password of encrypted inputs)
                [--classic] (cross-reference table, no object streams)
    -o may name the input itself: it is replaced when the new file is complete";

const COMMANDS: [&str; 6] = ["extract", "split", "merge", "delete", "insert", "rotate"];

/// Run a page tool if the command line asks for one (`None`: another
/// command).
pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first()?;
    if !COMMANDS.contains(&cmd.as_str()) {
        return None;
    }
    Some(run(cmd, &args[1..]))
}

#[derive(Default)]
struct Opts {
    inputs: Vec<PathBuf>,
    out: Option<PathBuf>,
    pages: Option<String>,
    every: Option<usize>,
    at: Option<String>,
    from: Option<PathBuf>,
    after: Option<usize>,
    by: Option<i32>,
    password: Option<String>,
    classic: bool,
    replace: bool,
}

fn parse(args: &[String]) -> Result<Opts> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("missing value for {a}"));
        match a.as_str() {
            "-o" | "--out" => o.out = Some(val()?.into()),
            "--pages" | "-p" => o.pages = Some(val()?),
            "--every" => o.every = Some(val()?.parse()?),
            "--at" => o.at = Some(val()?),
            "--from" => o.from = Some(val()?.into()),
            "--after" => o.after = Some(val()?.parse()?),
            "--by" => o.by = Some(val()?.parse()?),
            "--password" => o.password = Some(val()?),
            "--classic" => o.classic = true,
            "--replace" => o.replace = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            s if s.starts_with('-') && s.len() > 1 => bail!("unknown flag {s}\n{USAGE}"),
            s => o.inputs.push(s.into()),
        }
    }
    Ok(o)
}

fn run(cmd: &str, args: &[String]) -> Result<i32> {
    let o = parse(args)?;
    let out = o.out.clone().ok_or_else(|| anyhow!("-o is required\n{USAGE}"))?;
    let input = || o.inputs.first().cloned().ok_or_else(|| anyhow!("no input file\n{USAGE}"));
    let opts = Options { password: o.password.clone(), classic: o.classic, replace: o.replace };
    // Each input is opened (and parsed) once: its page count comes from the
    // document the tool then writes from.
    let open = |p: &PathBuf| -> Result<Doc> { Ok(Doc::open_with(p, opts.password.as_deref())?) };
    let pages_of = |d: &Doc, default_all: bool| -> Result<Vec<usize>> {
        let n = d.page_count();
        match &o.pages {
            Some(t) => Ok(parse_pages(t, n)?),
            None if default_all => Ok((0..n).collect()),
            None => bail!("--pages is required"),
        }
    };
    let notices = |d: &Doc| {
        let n = d.notices();
        if n.signed {
            eprintln!("note: {} is signed; the signatures will not be valid in the new file and are removed", d.path().display());
        }
        if n.restricted {
            eprintln!("note: the permissions of {} do not allow changing its pages; give its owner password", d.path().display());
        }
    };
    let progress = Progress::new();
    let t0 = Instant::now();
    let outcome = match cmd {
        "extract" | "delete" | "rotate" => {
            let doc = open(&input()?)?;
            notices(&doc);
            match cmd {
                "extract" => {
                    let pages = pages_of(&doc, false)?;
                    pdfrust_edit::extract_doc(doc, &pages, &out, &opts, &progress)?
                }
                "delete" => {
                    let pages = pages_of(&doc, false)?;
                    pdfrust_edit::delete_doc(doc, &pages, &out, &opts, &progress)?
                }
                _ => {
                    let by = o.by.ok_or_else(|| anyhow!("--by 90|180|270 is required"))?;
                    if by % 90 != 0 {
                        bail!("--by must be a multiple of 90");
                    }
                    let pages = pages_of(&doc, true)?;
                    pdfrust_edit::rotate_doc(doc, &pages, by, &out, &opts, &progress)?
                }
            }
        }
        "insert" => {
            let base_path = input()?;
            let from_path = o.from.clone().ok_or_else(|| anyhow!("--from is required"))?;
            let after = o.after.ok_or_else(|| anyhow!("--after is required (0: at the start)"))?;
            let base = open(&base_path)?;
            notices(&base);
            let same = std::fs::canonicalize(&base_path).ok().is_some_and(|a| std::fs::canonicalize(&from_path).ok() == Some(a));
            let from = if same { None } else { Some(open(&from_path)?) };
            if let Some(f) = &from {
                notices(f);
            }
            let pages = pages_of(from.as_ref().unwrap_or(&base), true)?;
            pdfrust_edit::insert_docs(base, after, from, &pages, &out, &opts, &progress)?
        }
        "merge" => {
            if o.inputs.is_empty() {
                bail!("no input files\n{USAGE}");
            }
            let n = pdfrust_edit::inspect(&o.inputs, &opts)?;
            if n.signed {
                eprintln!("note: an input is signed; the signatures will not be valid in the new file and are removed");
            }
            pdfrust_edit::merge_with(&o.inputs, &out, &opts, &progress)?
        }
        "split" => {
            let doc = open(&input()?)?;
            notices(&doc);
            let how = match (o.every, &o.at) {
                (Some(n), None) if n > 0 => Split::Every(n),
                (None, Some(at)) => Split::Before(parse_pages(at, doc.page_count())?),
                _ => bail!("give either --every N or --at PAGES"),
            };
            match pdfrust_edit::split_doc(doc, &how, &out, &opts, &progress) {
                Err(e @ pdfrust_edit::EditError::Exists(_)) => bail!("{e} (--replace replaces them)"),
                r => r?,
            }
        }
        _ => unreachable!(),
    };
    let secs = t0.elapsed().as_secs_f64();
    for f in &outcome.files {
        println!("{}", f.display());
    }
    println!(
        "{} page(s) in {} file(s), {:.2} MB, {:.3} s",
        outcome.pages,
        outcome.files.len(),
        outcome.bytes as f64 / 1e6,
        secs
    );
    if outcome.decrypted {
        println!("note: the input was encrypted; the new file is not");
    }
    if outcome.signatures_removed {
        println!("note: the input was signed; the new file has no signatures");
    }
    if let Some((ws, private)) = peak_memory() {
        println!("peak memory: {:.1} MB working set, {:.1} MB private", ws as f64 / 1e6, private as f64 / 1e6);
    }
    Ok(0)
}

/// Peak working set and peak private bytes of this process.
#[cfg(windows)]
fn peak_memory() -> Option<(u64, u64)> {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: `c` is a properly sized PROCESS_MEMORY_COUNTERS.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    ok.then_some((c.peak_working_set_size as u64, c.peak_pagefile_usage as u64))
}

#[cfg(not(windows))]
fn peak_memory() -> Option<(u64, u64)> {
    None
}
