//! Editing page content on the command line (see
//! `pdfrust_edit::content_edit`), for scripted tests:
//!
//! ```text
//! pdfrust-cli content list         <pdf> [--page N] [--inside ID]
//! pdfrust-cli content delete       <pdf> --page N --id ID [--id ID]... -o out.pdf
//! pdfrust-cli content move         <pdf> --page N --id ID --by DX,DY [--scale S] -o out.pdf
//! pdfrust-cli content replace-text <pdf> --page N --id ID --text "new text" [--paragraph] -o out.pdf
//! pdfrust-cli content extract-image <pdf> --page N --id ID -o out.png|.jpg
//! ```
//!
//! Pages are 1-based; ids are those `list` prints (operator indices, `/`
//! between the levels of form XObjects); distances are PDF points of the
//! page's default user space.

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use pdfrust_edit::content_edit::{self, Edit, ObjectId};
use pdfrust_edit::{Doc, Options, Output, Progress};

pub const USAGE: &str = "  pdfrust-cli content list         <pdf> [--page N] [--inside ID]
  pdfrust-cli content delete       <pdf> --page N --id ID [--id ID]... -o out.pdf
  pdfrust-cli content move         <pdf> --page N --id ID --by DX,DY [--scale S] -o out.pdf
  pdfrust-cli content replace-text <pdf> --page N --id ID --text \"new text\" [--paragraph] -o out.pdf
  pdfrust-cli content extract-image <pdf> --page N --id ID -o out.png
    every command: [--password PW] [--classic]";

pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("content") {
        return None;
    }
    Some(run(&args[1..]))
}

fn run(args: &[String]) -> Result<i32> {
    let sub = args.first().ok_or_else(|| anyhow!("content: what to do?\n{USAGE}"))?.clone();
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut page = 1usize;
    let mut ids: Vec<ObjectId> = Vec::new();
    let mut inside: Option<ObjectId> = None;
    let mut by: Option<(f64, f64)> = None;
    let mut scale = 1.0f64;
    let mut text: Option<String> = None;
    let mut paragraph = false;
    let mut base = Options::default();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| anyhow!("missing value for {a}"));
        match a.as_str() {
            "-o" | "--out" => out = Some(PathBuf::from(val()?)),
            "--page" => page = val()?.parse()?,
            "--id" => ids.push(val()?.parse().map_err(|e: String| anyhow!(e))?),
            "--inside" => inside = Some(val()?.parse().map_err(|e: String| anyhow!(e))?),
            "--by" => {
                let v: Vec<f64> = val()?.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>()?;
                if v.len() != 2 {
                    bail!("--by takes DX,DY");
                }
                by = Some((v[0], v[1]));
            }
            "--scale" => scale = val()?.parse()?,
            "--text" => text = Some(val()?),
            "--paragraph" => paragraph = true,
            "--password" => base.password = Some(val()?),
            "--classic" => base.classic = true,
            s if s.starts_with('-') => bail!("unknown flag {s}\n{USAGE}"),
            s => input = Some(PathBuf::from(s)),
        }
    }
    let input = input.ok_or_else(|| anyhow!("no input file\n{USAGE}"))?;
    if page == 0 {
        bail!("pages are 1-based");
    }
    let p = page - 1;
    let doc = Doc::open_with(&input, base.password.as_deref())?;
    let need_id = || -> Result<ObjectId> { ids.first().cloned().ok_or_else(|| anyhow!("--id is required")) };
    let edits: Vec<Edit> = match sub.as_str() {
        "list" => {
            let c = content_edit::list(&doc, p, inside.as_ref())?;
            if c.unreadable {
                println!("note: part of the content could not be read; nothing on this page can be edited");
            }
            for o in &c.objects {
                let b = o.bbox;
                let mut line = format!("{:<10} {:<12} [{:.2} {:.2} {:.2} {:.2}]", o.id.to_string(), o.kind.name(), b[0], b[1], b[2], b[3]);
                if let Some(t) = &o.text {
                    line.push_str(&format!(" {:?} {} {}pt", t.text, t.base_font, t.size));
                    if let Some(k) = t.paragraph {
                        line.push_str(&format!(" paragraph {}", k + 1));
                    }
                }
                if let Some(i) = &o.image {
                    line.push_str(&format!(" {}x{}", i.width, i.height));
                }
                if o.kind == content_edit::Kind::Form {
                    line.push_str(&format!(" uses {}", o.form_uses));
                }
                let refused: Vec<String> = [
                    ("delete", &o.can.delete),
                    ("move", &o.can.transform),
                    ("text", &o.can.edit_text),
                ]
                .iter()
                .filter_map(|(n, r)| r.as_ref().err().filter(|e| **e != content_edit::Refusal::WrongKind).map(|e| format!("{n}: {e}")))
                .collect();
                if !refused.is_empty() {
                    line.push_str(&format!("  (no {})", refused.join("; ")));
                }
                println!("{line}");
            }
            for (k, para) in c.paragraphs.iter().enumerate() {
                let ids: Vec<String> = para.lines.iter().map(ObjectId::to_string).collect();
                let r = match &para.reflow {
                    Ok(()) => "can be re-wrapped".to_string(),
                    Err(e) => format!("not re-wrapped: {e}"),
                };
                println!("paragraph {}: {} ({r})", k + 1, ids.join(", "));
            }
            return Ok(0);
        }
        "extract-image" => {
            let out = out.ok_or_else(|| anyhow!("-o is required"))?;
            let x = content_edit::extract_image(&doc, p, &need_id()?).map_err(|e| anyhow!("{e}"))?;
            std::fs::write(&out, &x.data)?;
            println!("{} ({} bytes, {})", out.display(), x.data.len(), x.ext);
            return Ok(0);
        }
        "delete" => {
            if ids.is_empty() {
                bail!("--id is required");
            }
            ids.iter().map(|id| Edit::Delete { page: p, id: id.clone() }).collect()
        }
        "move" => {
            let (dx, dy) = by.unwrap_or((0.0, 0.0));
            let id = need_id()?;
            // Scaled about the object's lower left corner, then moved.
            let c = content_edit::list(&doc, p, id.parent().as_ref())?;
            let o = c.get(&id).ok_or_else(|| anyhow!("no object {id} on page {page}"))?;
            let (x0, y0) = (o.bbox[0], o.bbox[1]);
            let m = [scale, 0.0, 0.0, scale, x0 - scale * x0 + dx, y0 - scale * y0 + dy];
            vec![Edit::Transform { page: p, id, matrix: m }]
        }
        "replace-text" => {
            let t = text.clone().ok_or_else(|| anyhow!("--text is required"))?;
            let id = need_id()?;
            let plan = content_edit::plan_text(&doc, p, &id, &t, paragraph).map_err(|e| anyhow!("{e}"))?;
            if let Some(f) = &plan.substitute {
                println!("note: the font does not have these characters; {f} is used instead");
            }
            if plan.overflow {
                println!("warning: the text is longer than the room it has");
            }
            vec![Edit::ReplaceText { page: p, id, text: t, paragraph }]
        }
        s => bail!("content {s}: unknown\n{USAGE}"),
    };
    let out = out.ok_or_else(|| anyhow!("-o is required"))?;
    let r = content_edit::apply(doc, &edits, &out, &base, &Output::default(), &Progress::new())?;
    println!("{}: {} edits, {} bytes", out.display(), r.applied, r.outcome.bytes);
    for n in &r.notes {
        println!("note: {n:?}");
    }
    if r.outcome.signatures_removed {
        println!("note: the digital signatures were removed");
    }
    Ok(0)
}
