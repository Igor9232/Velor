//! A Word document (Office Open XML, WordprocessingML) of a [`TextDoc`]:
//! the minimal package (content types, relationships, document, styles,
//! numbering, core properties) with styles for the headings, body text,
//! lists (bulleted and numbered, nine levels), table grid and captions;
//! simple tables with their column and row spans; a page break where a
//! page of the PDF starts. A text and structure export: the layout,
//! fonts and images of the pages are not kept (figures appear as their
//! alternate descriptions).

use crate::textexport::{xml_escape as e, Block, Cell, TextDoc};
use crate::zip::ZipWriter;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

fn content_types() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
<Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/>\
<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
</Types>"
        .into()
}

fn package_rels() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
</Relationships>"
        .into()
}

fn document_rels() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering\" Target=\"numbering.xml\"/>\
</Relationships>"
        .into()
}

fn core(d: &TextDoc) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
<dc:title>{}</dc:title><dc:creator>Velor</dc:creator>{}</cp:coreProperties>",
        e(d.title.as_deref().unwrap_or("")),
        d.lang.as_deref().map_or(String::new(), |l| format!("<dc:language>{}</dc:language>", e(l))),
    )
}

fn styles(lang: Option<&str>) -> String {
    let mut s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:styles xmlns:w=\"{W}\">\
<w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Calibri\" w:cs=\"Calibri\"/><w:sz w:val=\"22\"/><w:szCs w:val=\"22\"/><w:lang w:val=\"{}\"/></w:rPr></w:rPrDefault>\
<w:pPrDefault><w:pPr><w:spacing w:after=\"160\" w:line=\"264\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults>\
<w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style>",
        e(lang.unwrap_or("en-US"))
    );
    let sizes = [32, 28, 26, 24, 22, 22];
    for (i, sz) in sizes.iter().enumerate() {
        let l = i + 1;
        s.push_str(&format!(
            "<w:style w:type=\"paragraph\" w:styleId=\"Heading{l}\"><w:name w:val=\"heading {l}\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>\
<w:pPr><w:keepNext/><w:spacing w:before=\"{}\" w:after=\"80\"/><w:outlineLvl w:val=\"{i}\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"{sz}\"/><w:szCs w:val=\"{sz}\"/></w:rPr></w:style>",
            if l == 1 { 360 } else { 240 }
        ));
    }
    s.push_str(
        "<w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\"><w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/><w:pPr><w:spacing w:after=\"40\"/><w:contextualSpacing/></w:pPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Caption\"><w:name w:val=\"caption\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/><w:rPr><w:i/><w:color w:val=\"555555\"/></w:rPr></w:style>\
<w:style w:type=\"table\" w:default=\"1\" w:styleId=\"TableNormal\"><w:name w:val=\"Normal Table\"/><w:tblPr><w:tblCellMar><w:left w:w=\"108\" w:type=\"dxa\"/><w:right w:w=\"108\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr></w:style>\
<w:style w:type=\"table\" w:styleId=\"TableGrid\"><w:name w:val=\"Table Grid\"/><w:basedOn w:val=\"TableNormal\"/><w:pPr><w:spacing w:after=\"0\"/></w:pPr><w:tblPr><w:tblBorders>\
<w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/><w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/>\
<w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/><w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/>\
<w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/><w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/>\
</w:tblBorders></w:tblPr></w:style></w:styles>",
    );
    s
}

fn numbering() -> String {
    let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:numbering xmlns:w=\"{W}\">");
    let bullets = ["\u{2022}", "\u{25e6}", "\u{25aa}"];
    for (id, ordered) in [(0, false), (1, true)] {
        s.push_str(&format!("<w:abstractNum w:abstractNumId=\"{id}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>"));
        for l in 0..9 {
            let (fmt, text) = if ordered {
                (["decimal", "lowerLetter", "lowerRoman"][l % 3], format!("%{}.", l + 1))
            } else {
                ("bullet", bullets[l % 3].to_owned())
            };
            s.push_str(&format!(
                "<w:lvl w:ilvl=\"{l}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{fmt}\"/><w:lvlText w:val=\"{}\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"{}\" w:hanging=\"360\"/></w:pPr></w:lvl>",
                e(&text),
                720 * (l + 1)
            ));
        }
        s.push_str("</w:abstractNum>");
    }
    s.push_str("<w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num><w:num w:numId=\"2\"><w:abstractNumId w:val=\"1\"/></w:num>");
    s.push_str("</w:numbering>");
    s
}

fn run(text: &str) -> String {
    run_with(text, "")
}

/// A run of `text` with run properties `rpr`.
fn run_with(text: &str, rpr: &str) -> String {
    // Tabs and line breaks as their own elements.
    let mut s = String::from("<w:r>");
    s.push_str(rpr);
    for (i, part) in text.split('\n').enumerate() {
        if i > 0 {
            s.push_str("<w:br/>");
        }
        for (j, t) in part.split('\t').enumerate() {
            if j > 0 {
                s.push_str("<w:tab/>");
            }
            if !t.is_empty() {
                s.push_str(&format!("<w:t xml:space=\"preserve\">{}</w:t>", e(t)));
            }
        }
    }
    s.push_str("</w:r>");
    s
}

fn paragraph(style: Option<&str>, extra: &str, text: &str) -> String {
    let mut s = String::from("<w:p>");
    if style.is_some() || !extra.is_empty() {
        s.push_str("<w:pPr>");
        if let Some(st) = style {
            s.push_str(&format!("<w:pStyle w:val=\"{st}\"/>"));
        }
        s.push_str(extra);
        s.push_str("</w:pPr>");
    }
    s.push_str(&run(text));
    s.push_str("</w:p>");
    s
}

/// Text width of an A4 page with 2 cm margins, in twentieths of a point.
const TEXT_WIDTH: usize = 9638;

fn table(rows: &[Vec<Cell>]) -> String {
    // Columns of the grid: spans resolved; rows spanned from above get a
    // continuing vertical merge.
    let mut cols = 0usize;
    // Per grid column: rows still covered from above, and the width of the
    // merged cell that starts at that column (0 inside it).
    let mut below: Vec<(u32, u32)> = Vec::new();
    let mut out_rows = Vec::new();
    for row in rows {
        let mut cells: Vec<(Option<&Cell>, u32)> = Vec::new(); // (cell or continuation, span)
        let mut c = 0usize;
        let mut it = row.iter();
        let mut pending = it.next();
        loop {
            if let Some(&(_, width)) = below.get(c).filter(|b| b.0 > 0) {
                // A vertical merge continues here, as wide as it started.
                let span = width.max(1);
                for k in c..(c + span as usize).min(below.len()) {
                    below[k].0 = below[k].0.saturating_sub(1);
                }
                cells.push((None, span));
                c += span as usize;
                continue;
            }
            let Some(cell) = pending else {
                if below.iter().skip(c).any(|b| b.0 > 0) {
                    // Columns still covered further right: empty cells up
                    // to them.
                    cells.push((None, 0));
                    c += 1;
                    continue;
                }
                break;
            };
            let span = cell.col_span.clamp(1, 63);
            if below.len() < c + span as usize {
                below.resize(c + span as usize, (0, 0));
            }
            for k in 0..span as usize {
                below[c + k] = (cell.row_span.clamp(1, 1000) - 1, if k == 0 { span } else { 0 });
            }
            cells.push((Some(cell), span));
            c += span as usize;
            pending = it.next();
        }
        cols = cols.max(c);
        out_rows.push(cells);
    }
    if cols == 0 {
        return String::new();
    }
    let w = TEXT_WIDTH / cols;
    let mut s = String::from("<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/><w:tblW w:w=\"0\" w:type=\"auto\"/><w:tblLook w:val=\"04A0\" w:firstRow=\"1\" w:lastRow=\"0\" w:firstColumn=\"1\" w:lastColumn=\"0\" w:noHBand=\"0\" w:noVBand=\"1\"/></w:tblPr><w:tblGrid>");
    for _ in 0..cols {
        s.push_str(&format!("<w:gridCol w:w=\"{w}\"/>"));
    }
    s.push_str("</w:tblGrid>");
    for (r, cells) in out_rows.iter().enumerate() {
        let header = rows[r].iter().all(|c| c.header);
        s.push_str("<w:tr>");
        if header {
            s.push_str("<w:trPr><w:tblHeader/></w:trPr>");
        }
        let mut used = 0usize;
        for &(cell, span) in cells {
            // An empty filler cell (span 0) is one plain column.
            let (cell, span, filler) = if span == 0 { (None, 1, true) } else { (cell, span, false) };
            s.push_str(&format!("<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>", w * span as usize));
            if span > 1 {
                s.push_str(&format!("<w:gridSpan w:val=\"{span}\"/>"));
            }
            match cell {
                Some(c) if c.row_span > 1 => s.push_str("<w:vMerge w:val=\"restart\"/>"),
                None if !filler => s.push_str("<w:vMerge/>"),
                _ => {}
            }
            s.push_str("</w:tcPr>");
            match cell {
                Some(c) if c.header => s.push_str(&format!("<w:p><w:pPr><w:spacing w:after=\"0\"/></w:pPr>{}</w:p>", run_with(&c.text, "<w:rPr><w:b/></w:rPr>"))),
                Some(c) => s.push_str(&paragraph(None, "<w:spacing w:after=\"0\"/>", &c.text)),
                None => s.push_str("<w:p/>"),
            }
            s.push_str("</w:tc>");
            used += span as usize;
        }
        // Rows shorter than the grid: empty cells.
        for _ in used..cols {
            s.push_str(&format!("<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/></w:tcPr><w:p/></w:tc>"));
        }
        s.push_str("</w:tr>");
    }
    s.push_str("</w:tbl><w:p/>");
    s
}

fn document(d: &TextDoc) -> String {
    let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"{W}\"><w:body>");
    if let Some(t) = &d.title {
        if !matches!(d.blocks.first(), Some(Block::Heading { level: 1, .. })) {
            s.push_str(&paragraph(Some("Heading1"), "", t));
        }
    }
    for b in &d.blocks {
        match b {
            Block::Heading { level, text } => s.push_str(&paragraph(Some(&format!("Heading{}", (*level).clamp(1, 6))), "", text)),
            Block::Paragraph(t) => s.push_str(&paragraph(None, "", t)),
            Block::ListItem { depth, ordered, text, .. } => {
                let num = format!("<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"{}\"/></w:numPr>", (*depth).min(8), if *ordered { 2 } else { 1 });
                s.push_str(&paragraph(Some("ListParagraph"), &num, text));
            }
            Block::Table(rows) => s.push_str(&table(rows)),
            Block::Figure { alt } => s.push_str(&paragraph(Some("Caption"), "", alt.as_deref().unwrap_or("[figure]"))),
            Block::PageBreak(_) => s.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>"),
        }
    }
    // A4, 2 cm margins.
    s.push_str("<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1134\" w:right=\"1134\" w:bottom=\"1134\" w:left=\"1134\" w:header=\"567\" w:footer=\"567\" w:gutter=\"0\"/></w:sectPr>");
    s.push_str("</w:body></w:document>");
    s
}

/// `d` as the bytes of a .docx file.
pub fn to_docx(d: &TextDoc) -> Result<Vec<u8>, String> {
    let mut z = ZipWriter::new();
    z.add("[Content_Types].xml", content_types().as_bytes(), false)?;
    z.add("_rels/.rels", package_rels().as_bytes(), false)?;
    z.add("word/_rels/document.xml.rels", document_rels().as_bytes(), false)?;
    z.add("word/document.xml", document(d).as_bytes(), false)?;
    z.add("word/styles.xml", styles(d.lang.as_deref()).as_bytes(), false)?;
    z.add("word/numbering.xml", numbering().as_bytes(), false)?;
    z.add("docProps/core.xml", core(d).as_bytes(), false)?;
    z.finish()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A strict enough XML well-formedness check: one root, tags nested
    /// and closed, attributes quoted and unique, entities known, no `<` or
    /// `&` loose in text.
    pub(crate) fn well_formed(x: &str) -> bool {
        let x = x.strip_prefix("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n").unwrap_or(x);
        let b = x.as_bytes();
        let mut stack: Vec<&str> = Vec::new();
        let mut roots = 0;
        let mut i = 0;
        let entity_ok = |s: &str| matches!(s, "amp" | "lt" | "gt" | "quot" | "apos") || s.starts_with('#');
        while i < b.len() {
            if b[i] == b'<' {
                let Some(end) = x[i..].find('>').map(|e| i + e) else { return false };
                let tag = &x[i + 1..end];
                if let Some(name) = tag.strip_prefix('/') {
                    if stack.pop() != Some(name.trim()) {
                        return false;
                    }
                } else {
                    let selfclose = tag.ends_with('/');
                    let body = tag.trim_end_matches('/');
                    let name = body.split_whitespace().next().unwrap_or("");
                    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, ':' | '_' | '-' | '.')) {
                        return false;
                    }
                    // Attributes: name="value" pairs.
                    let mut rest = body[name.len()..].trim();
                    let mut names = Vec::new();
                    while !rest.is_empty() {
                        let Some(eq) = rest.find('=') else { return false };
                        let an = rest[..eq].trim();
                        if an.is_empty() || names.contains(&an) {
                            return false;
                        }
                        names.push(an);
                        let v = rest[eq + 1..].trim_start();
                        let Some(q) = v.chars().next().filter(|&q| q == '"' || q == '\'') else { return false };
                        let Some(close) = v[1..].find(q) else { return false };
                        let val = &v[1..1 + close];
                        if val.contains('<') {
                            return false;
                        }
                        rest = v[close + 2..].trim();
                    }
                    if stack.is_empty() {
                        roots += 1;
                    }
                    if !selfclose {
                        stack.push(name);
                    }
                }
                i = end + 1;
            } else if b[i] == b'&' {
                let Some(semi) = x[i..].find(';') else { return false };
                if !entity_ok(&x[i + 1..i + semi]) {
                    return false;
                }
                i += semi + 1;
            } else {
                if stack.is_empty() && !b[i].is_ascii_whitespace() {
                    return false;
                }
                i += 1;
            }
        }
        stack.is_empty() && roots == 1
    }

    #[test]
    fn the_checker_rejects_broken_xml() {
        assert!(well_formed("<a x=\"1\"><b/>t &amp; u</a>"));
        assert!(!well_formed("<a><b></a></b>"));
        assert!(!well_formed("<a x=1/>"));
        assert!(!well_formed("<a>&nbsp;</a>"));
        assert!(!well_formed("<a/><b/>"));
        assert!(!well_formed("<a x=\"1\" x=\"2\"/>"));
    }

    #[test]
    fn docx_package_reads_back() {
        let d = crate::textexport::tests::sample();
        let data = to_docx(&d).unwrap();
        let entries = crate::zip::read::entries(&data);
        let names: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(names[0], "[Content_Types].xml");
        for n in ["_rels/.rels", "word/document.xml", "word/styles.xml", "word/numbering.xml", "docProps/core.xml", "word/_rels/document.xml.rels"] {
            assert!(names.contains(&n), "{n}");
        }
        for (name, body) in &entries {
            let s = std::str::from_utf8(body).unwrap();
            assert!(well_formed(s), "{name} is not well-formed:\n{s}");
        }
        let doc = std::str::from_utf8(&entries.iter().find(|e| e.0 == "word/document.xml").unwrap().1).unwrap();
        assert!(doc.contains("<w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t xml:space=\"preserve\">Čćžšđ naslov</w:t>"));
        assert!(doc.contains("Odlomak s *zvjezdicom* i &lt;oznakom&gt;."));
        assert!(doc.contains("<w:ilvl w:val=\"1\"/><w:numId w:val=\"2\"/>"));
        assert!(doc.contains("<w:gridSpan w:val=\"2\"/>") && doc.contains("<w:vMerge w:val=\"restart\"/>") && doc.contains("<w:vMerge/>"));
        assert!(doc.contains("Osijek &quot;centar&quot;"));
        assert!(doc.contains("<w:br w:type=\"page\"/>"));
        assert!(doc.contains(">Graf prihoda<"));
        // Every table row covers the three grid columns.
        let tbl = &doc[doc.find("<w:tbl>").unwrap()..doc.find("</w:tbl>").unwrap()];
        for row in tbl.split("<w:tr>").skip(1) {
            let spans: usize = row.split("<w:tc>").skip(1).map(|c| c.split("<w:gridSpan w:val=\"").nth(1).map_or(1, |v| v[..1].parse().unwrap())).sum();
            assert_eq!(spans, 3, "{row}");
        }
        let core = std::str::from_utf8(&entries.iter().find(|e| e.0 == "docProps/core.xml").unwrap().1).unwrap();
        assert!(core.contains("<dc:title>Naslov &amp; &lt;dokument&gt;</dc:title>") && core.contains("<dc:language>hr</dc:language>"));
    }
}
