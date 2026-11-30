//! `info` and `attachments`: document information for inspection.
//!
//! ```text
//! pdfrust-cli info <pdf>                 metadata, standards, encryption, open settings, labels, fonts
//! pdfrust-cli attachments <pdf> [-o DIR] list attachments and the e-invoice; with -o, save them
//! ```

use std::path::Path;

use anyhow::Result;
use pdfrust_scene::{Document, sanitize_file_name};

/// Largest attachment saved by `attachments -o`.
const MAX_SAVE: usize = 512 << 20;

pub fn info(path: &Path) -> Result<()> {
    let doc = Document::open(path)?;
    let i = doc.document_info();
    println!("version      {} (header {:?}, catalog {:?})", i.version, i.header_version, i.catalog_version);
    println!("pages        {}   size {} bytes   linearized {}", i.page_count, i.file_size, i.linearized);
    println!("tagged       {} (suspects {}, structure tree {})   lang {:?}", i.tagged, i.suspects, i.has_structure_tree, i.lang);
    println!("standards    PDF/A {:?}   PDF/X {:?}   PDF/UA {:?}", i.pdfa, i.pdfx, i.pdfua);
    println!("form {}   javascript {}", i.has_form, i.has_javascript);
    match &i.encryption {
        Some(e) => println!("encryption   {} {} V{} R{:?} P {:?} -> {:?}", e.filter, e.cipher, e.v, e.r, e.p, e.permissions),
        None => println!("encryption   none"),
    }
    for e in &i.info {
        println!("info  {}{} = {}", e.key, if e.standard { "" } else { " (custom)" }, e.value);
    }
    if let Some(x) = &i.xmp {
        println!("xmp   {x:?}");
    }
    println!("open  {:?}", doc.open_settings());
    let labels = doc.page_labels();
    if !labels.is_empty() {
        let first: Vec<String> = (0..i.page_count.min(12)).map(|p| doc.page_label(p)).collect();
        println!("labels {}", first.join(", "));
    }
    println!("named destinations {}", doc.named_destinations().len());
    if let Some(t) = doc.structure_tree() {
        println!("structure {} elements{}", t.elements.len(), if t.truncated { " (truncated)" } else { "" });
    }
    let fonts = doc.fonts(200_000);
    println!("fonts ({} pages read{})", fonts.pages_scanned, if fonts.complete { "" } else { ", incomplete" });
    for f in &fonts.fonts {
        println!(
            "  {} {}{} embedded {} subset {} encoding {:?} pages {} (first {})",
            f.name,
            f.subtype,
            f.cid_subtype.as_ref().map(|c| format!("/{c}")).unwrap_or_default(),
            f.embedded,
            f.subset,
            f.encoding,
            f.pages,
            f.first_page + 1
        );
    }
    Ok(())
}

pub fn attachments(path: &Path, out: Option<&Path>) -> Result<()> {
    let doc = Document::open(path)?;
    let list = doc.attachments();
    for a in &list {
        println!(
            "{} ({}) mime {:?} size {:?} modified {} relationship {:?} sources {:?}",
            a.name,
            a.file_name,
            a.mime,
            a.size,
            a.modified.map(|d| d.to_string()).unwrap_or_default(),
            a.relationship.as_ref().map(|r| r.as_str()),
            a.sources
        );
    }
    if let Some(inv) = doc.e_invoice() {
        println!("e-invoice {inv:?}");
    }
    if let Some(dir) = out {
        std::fs::create_dir_all(dir)?;
        for a in &list {
            let Some(id) = a.id else { continue };
            match doc.attachment_bytes(id, MAX_SAVE) {
                Ok(bytes) => {
                    let target = dir.join(sanitize_file_name(&a.file_name));
                    std::fs::write(&target, bytes)?;
                    println!("saved {}", target.display());
                }
                Err(e) => println!("{}: {e}", a.file_name),
            }
        }
    }
    Ok(())
}
