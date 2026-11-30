//! A small XML reader and writer: enough for XFDF (ISO 19444-1) and the
//! XFA `datasets` packet. Elements, attributes, text, CDATA, comments and
//! processing instructions are kept in order, so a document read and
//! written again keeps its structure. No DTDs (a `<!DOCTYPE>` is kept as
//! text and never expanded), no external entities, only the five predefined
//! and numeric character references; strict limits on size and depth.

use std::fmt::Write as _;

/// Input larger than this is refused.
pub const MAX_INPUT: usize = 64 << 20;
/// Elements nested deeper than this are refused.
pub const MAX_DEPTH: usize = 256;
/// More nodes than this are refused.
pub const MAX_NODES: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
    CData(String),
    Comment(String),
    /// `<?target data?>`, without the delimiters.
    Pi(String),
    /// `<!DOCTYPE ...>`, without the delimiters (kept, never interpreted).
    Doctype(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    /// The qualified name (`prefix:local` as written).
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn new(name: &str) -> Self {
        Element { name: name.to_owned(), attrs: Vec::new(), children: Vec::new() }
    }

    /// The name without its namespace prefix.
    pub fn local(&self) -> &str {
        local_name(&self.name)
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name || local_name(k) == name && !k.starts_with("xmlns")).map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, name: &str, value: &str) {
        match self.attrs.iter_mut().find(|(k, _)| k == name) {
            Some(slot) => slot.1 = value.to_owned(),
            None => self.attrs.push((name.to_owned(), value.to_owned())),
        }
    }

    pub fn with_attr(mut self, name: &str, value: &str) -> Self {
        self.set_attr(name, value);
        self
    }

    pub fn push(&mut self, e: Element) {
        self.children.push(Node::Element(e));
    }

    pub fn push_text(&mut self, t: &str) {
        self.children.push(Node::Text(t.to_owned()));
    }

    /// Child elements.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| if let Node::Element(e) = n { Some(e) } else { None })
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|n| if let Node::Element(e) = n { Some(e) } else { None })
    }

    /// The first child element with local name `name`.
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|e| e.local() == name)
    }

    /// The text content (text and CDATA, of this element and below).
    pub fn text(&self) -> String {
        let mut s = String::new();
        fn walk(e: &Element, s: &mut String) {
            for n in &e.children {
                match n {
                    Node::Text(t) | Node::CData(t) => s.push_str(t),
                    Node::Element(c) => walk(c, s),
                    _ => {}
                }
            }
        }
        walk(self, &mut s);
        s
    }

    /// Replace the content with `text` (child elements are removed).
    pub fn set_text(&mut self, text: &str) {
        self.children.clear();
        if !text.is_empty() {
            self.children.push(Node::Text(text.to_owned()));
        }
    }

    pub fn has_element_children(&self) -> bool {
        self.elements().next().is_some()
    }
}

pub fn local_name(n: &str) -> &str {
    n.rsplit(':').next().unwrap_or(n)
}

/// A parsed document: what comes before the root element (declaration,
/// comments, doctype), the root, and what comes after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub prolog: Vec<Node>,
    pub root: Element,
    pub epilog: Vec<Node>,
}

/// Why a document could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlError {
    pub offset: usize,
    pub message: String,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XML error at byte {}: {}", self.offset, self.message)
    }
}

/// The text of XML bytes: UTF-8 (with or without a byte order mark) or
/// UTF-16 with one.
pub fn decode_bytes(b: &[u8]) -> Result<String, XmlError> {
    let err = |m: &str| XmlError { offset: 0, message: m.into() };
    if b.len() > MAX_INPUT {
        return Err(err("the document is too large"));
    }
    if b.starts_with(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8(b[3..].to_vec()).map_err(|_| err("invalid UTF-8"));
    }
    if b.len() >= 2 && (b[..2] == [0xfe, 0xff] || b[..2] == [0xff, 0xfe]) {
        let be = b[0] == 0xfe;
        let units: Vec<u16> =
            b[2..].chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        return String::from_utf16(&units).map_err(|_| err("invalid UTF-16"));
    }
    match std::str::from_utf8(b) {
        Ok(s) => Ok(s.to_owned()),
        // Declared otherwise (ISO-8859-1, say): read the bytes as Latin-1.
        Err(_) => Ok(b.iter().map(|&c| c as char).collect()),
    }
}

pub fn parse(text: &str) -> Result<Document, XmlError> {
    if text.len() > MAX_INPUT {
        return Err(XmlError { offset: 0, message: "the document is too large".into() });
    }
    let mut p = Parser { s: text.as_bytes(), src: text, i: 0, nodes: 0 };
    let mut prolog = Vec::new();
    let root = loop {
        p.skip_ws();
        if p.i >= p.s.len() {
            return Err(p.err("no root element"));
        }
        if p.starts("<?") {
            prolog.push(p.pi()?);
        } else if p.starts("<!--") {
            prolog.push(p.comment()?);
        } else if p.starts("<!DOCTYPE") || p.starts("<!doctype") {
            prolog.push(p.doctype()?);
        } else if p.starts("<") {
            break p.element(0)?;
        } else {
            return Err(p.err("text before the root element"));
        }
    };
    let mut epilog = Vec::new();
    loop {
        p.skip_ws();
        if p.i >= p.s.len() {
            break;
        }
        if p.starts("<?") {
            epilog.push(p.pi()?);
        } else if p.starts("<!--") {
            epilog.push(p.comment()?);
        } else {
            // Trailing junk after the root (a NUL padding, a second root):
            // ignored, as lenient readers do.
            break;
        }
    }
    Ok(Document { prolog, root, epilog })
}

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    nodes: usize,
}

impl Parser<'_> {
    fn err(&self, m: &str) -> XmlError {
        XmlError { offset: self.i, message: m.into() }
    }

    fn starts(&self, p: &str) -> bool {
        self.s[self.i..].starts_with(p.as_bytes())
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn count(&mut self) -> Result<(), XmlError> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(self.err("too many nodes"));
        }
        Ok(())
    }

    fn until(&mut self, end: &str) -> Result<String, XmlError> {
        let rest = &self.src[self.i..];
        let Some(k) = rest.find(end) else { return Err(self.err(&format!("missing \"{end}\""))) };
        let out = rest[..k].to_owned();
        self.i += k + end.len();
        Ok(out)
    }

    fn pi(&mut self) -> Result<Node, XmlError> {
        self.i += 2;
        self.count()?;
        Ok(Node::Pi(self.until("?>")?))
    }

    fn comment(&mut self) -> Result<Node, XmlError> {
        self.i += 4;
        self.count()?;
        Ok(Node::Comment(self.until("-->")?))
    }

    fn doctype(&mut self) -> Result<Node, XmlError> {
        self.i += 2;
        let st = self.i;
        let mut depth = 0i32;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                b'>' if depth <= 0 => {
                    let out = self.src[st..self.i].to_owned();
                    self.i += 1;
                    return Ok(Node::Doctype(out));
                }
                _ => {}
            }
            self.i += 1;
        }
        Err(self.err("unterminated DOCTYPE"))
    }

    fn name(&mut self) -> Result<String, XmlError> {
        let st = self.i;
        while self.i < self.s.len() {
            let b = self.s[self.i];
            if b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'=' | b'<' | b'"' | b'\'') {
                break;
            }
            self.i += 1;
        }
        if st == self.i {
            return Err(self.err("a name is missing"));
        }
        Ok(self.src[st..self.i].to_owned())
    }

    fn element(&mut self, depth: usize) -> Result<Element, XmlError> {
        if depth > MAX_DEPTH {
            return Err(self.err("elements are nested too deeply"));
        }
        self.count()?;
        self.i += 1; // <
        let mut e = Element::new(&self.name()?);
        loop {
            self.skip_ws();
            if self.i >= self.s.len() {
                return Err(self.err("unterminated start tag"));
            }
            if self.starts("/>") {
                self.i += 2;
                return Ok(e);
            }
            if self.s[self.i] == b'>' {
                self.i += 1;
                break;
            }
            let k = self.name()?;
            self.skip_ws();
            if self.s.get(self.i) != Some(&b'=') {
                return Err(self.err("'=' expected after an attribute name"));
            }
            self.i += 1;
            self.skip_ws();
            let q = *self.s.get(self.i).ok_or_else(|| self.err("attribute value expected"))?;
            if q != b'"' && q != b'\'' {
                return Err(self.err("quoted attribute value expected"));
            }
            self.i += 1;
            let st = self.i;
            while self.i < self.s.len() && self.s[self.i] != q {
                self.i += 1;
            }
            if self.i >= self.s.len() {
                return Err(self.err("unterminated attribute value"));
            }
            let raw = &self.src[st..self.i];
            self.i += 1;
            // Attribute value normalization: literal whitespace is a space.
            let raw: String = raw.chars().map(|c| if matches!(c, '\t' | '\n' | '\r') { ' ' } else { c }).collect();
            let v = unescape(&raw).map_err(|m| self.err(&m))?;
            e.attrs.push((k, v));
        }
        // Content.
        loop {
            if self.i >= self.s.len() {
                return Err(self.err(&format!("element <{}> is not closed", e.name)));
            }
            if self.starts("</") {
                self.i += 2;
                let n = self.name()?;
                self.skip_ws();
                if self.s.get(self.i) != Some(&b'>') {
                    return Err(self.err("'>' expected"));
                }
                self.i += 1;
                if n != e.name {
                    return Err(self.err(&format!("</{n}> closes <{}>", e.name)));
                }
                return Ok(e);
            }
            if self.starts("<!--") {
                let c = self.comment()?;
                e.children.push(c);
            } else if self.starts("<![CDATA[") {
                self.i += 9;
                self.count()?;
                let t = self.until("]]>")?;
                e.children.push(Node::CData(t));
            } else if self.starts("<?") {
                let p = self.pi()?;
                e.children.push(p);
            } else if self.s[self.i] == b'<' {
                let c = self.element(depth + 1)?;
                e.children.push(Node::Element(c));
            } else {
                let st = self.i;
                while self.i < self.s.len() && self.s[self.i] != b'<' {
                    self.i += 1;
                }
                self.count()?;
                let raw = &self.src[st..self.i];
                let t = unescape(raw).map_err(|m| XmlError { offset: st, message: m })?;
                let t = t.replace("\r\n", "\n");
                e.children.push(Node::Text(t));
            }
        }
    }
}

/// Resolve character and predefined entity references.
pub fn unescape(s: &str) -> Result<String, String> {
    if !s.contains('&') {
        return Ok(s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(k) = rest.find('&') {
        out.push_str(&rest[..k]);
        rest = &rest[k + 1..];
        let Some(end) = rest.find(';').filter(|&e| e <= 12) else {
            // A lone ampersand: kept (lenient).
            out.push('&');
            continue;
        };
        let ent = &rest[..end];
        let c = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => return Err(format!("unknown entity &{ent};")),
        }
    }
    out.push_str(rest);
    Ok(out)
}

pub fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\t') => {
                let _ = write!(out, "&#{};", c as u32);
            }
            c => out.push(c),
        }
    }
}

pub fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "&#{};", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Write `e` (and everything below it) as it is, without added
/// whitespace.
pub fn write_element(e: &Element, out: &mut String) {
    out.push('<');
    out.push_str(&e.name);
    for (k, v) in &e.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_attr(v, out);
        out.push('"');
    }
    if e.children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for n in &e.children {
        write_node(n, out);
    }
    out.push_str("</");
    out.push_str(&e.name);
    out.push('>');
}

pub fn write_node(n: &Node, out: &mut String) {
    match n {
        Node::Element(e) => write_element(e, out),
        Node::Text(t) => escape_text(t, out),
        Node::CData(t) => {
            // "]]>" cannot be inside a CDATA section: split it.
            out.push_str("<![CDATA[");
            out.push_str(&t.replace("]]>", "]]]]><![CDATA[>"));
            out.push_str("]]>");
        }
        Node::Comment(t) => {
            out.push_str("<!--");
            out.push_str(t);
            out.push_str("-->");
        }
        Node::Pi(t) => {
            out.push_str("<?");
            out.push_str(t);
            out.push_str("?>");
        }
        Node::Doctype(t) => {
            out.push_str("<!");
            out.push_str(t);
            out.push('>');
        }
    }
}

pub fn write_document(d: &Document) -> String {
    let mut out = String::new();
    for n in &d.prolog {
        write_node(n, &mut out);
        out.push('\n');
    }
    write_element(&d.root, &mut out);
    for n in &d.epilog {
        out.push('\n');
        write_node(n, &mut out);
    }
    out
}

/// Write `e` indented (for documents made here: no mixed content is
/// changed, as an element with text is written on one line).
pub fn write_pretty(e: &Element, depth: usize, out: &mut String) {
    for _ in 0..depth {
        out.push_str("  ");
    }
    let mixed = e.children.iter().any(|n| matches!(n, Node::Text(_) | Node::CData(_)));
    if mixed || e.children.is_empty() {
        write_element(e, out);
        out.push('\n');
        return;
    }
    out.push('<');
    out.push_str(&e.name);
    for (k, v) in &e.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_attr(v, out);
        out.push('"');
    }
    out.push_str(">\n");
    for n in &e.children {
        match n {
            Node::Element(c) => write_pretty(c, depth + 1, out),
            other => {
                write_node(other, out);
                out.push('\n');
            }
        }
    }
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push_str("</");
    out.push_str(&e.name);
    out.push_str(">\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_back() {
        let src = "<?xml version=\"1.0\"?>\n<!-- c --><a x=\"1 &amp; 2\" y='&#x10D;'><b>t&lt;ext čćđšž</b><![CDATA[<raw>]]><c/><?pi data?></a>";
        let d = parse(src).unwrap();
        assert_eq!(d.root.attr("x"), Some("1 & 2"));
        assert_eq!(d.root.attr("y"), Some("č"));
        assert_eq!(d.root.child("b").unwrap().text(), "t<ext čćđšž");
        assert_eq!(d.prolog.len(), 2);
        let w = write_document(&d);
        assert_eq!(parse(&w).unwrap(), d);
    }

    #[test]
    fn refuses_bad_input() {
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("<a>&ext;</a>").is_err());
        let deep = "<a>".repeat(MAX_DEPTH + 5) + &"</a>".repeat(MAX_DEPTH + 5);
        assert!(parse(&deep).is_err());
        assert!(parse("").is_err());
        // A doctype is kept, never expanded.
        let d = parse("<!DOCTYPE x [<!ENTITY e \"boom\">]><x>a</x>").unwrap();
        assert_eq!(d.root.text(), "a");
    }
}
