//! A small, non-validating XML reader: enough for XMP packets and for
//! telling what kind of XML an attachment holds (e-invoices).
//!
//! Namespaces are resolved (elements and attributes carry their namespace
//! URI); character references and the five predefined entities are
//! expanded; a DOCTYPE is skipped and its entities are never expanded (no
//! entity expansion attack). The tree is bounded: at most `max_nodes`
//! nodes and [`MAX_DEPTH`] levels. Past either limit, or at malformed
//! input, reading stops and what was read so far is kept (`truncated`).

/// Nesting followed at most.
pub(crate) const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Element {
    /// Namespace URI (empty: none).
    pub ns: String,
    pub local: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Attr {
    pub ns: String,
    pub local: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    Element(Element),
    Text(String),
}

/// A parsed document: its root element, and whether reading stopped early.
#[derive(Debug, Clone, Default)]
pub(crate) struct Doc {
    pub root: Element,
    pub truncated: bool,
}

pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

impl Element {
    pub(crate) fn is(&self, ns: &str, local: &str) -> bool {
        self.local == local && self.ns == ns
    }

    /// The element children.
    pub(crate) fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    /// The first element child named `local` in `ns`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn child(&self, ns: &str, local: &str) -> Option<&Element> {
        self.elements().find(|e| e.is(ns, local))
    }

    /// The first child named `local`, whatever its namespace.
    pub(crate) fn child_local(&self, local: &str) -> Option<&Element> {
        self.elements().find(|e| e.local == local)
    }

    pub(crate) fn attr(&self, ns: &str, local: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.local == local && a.ns == ns).map(|a| a.value.as_str())
    }

    /// The text of the element and its descendants, trimmed.
    pub(crate) fn text(&self) -> String {
        let mut out = String::new();
        self.collect_text(&mut out);
        out.trim().to_owned()
    }

    fn collect_text(&self, out: &mut String) {
        for n in &self.children {
            match n {
                Node::Text(t) => out.push_str(t),
                Node::Element(e) => e.collect_text(out),
            }
        }
    }

    /// Every element of the subtree (this one first), depth first.
    pub(crate) fn walk<'s>(&'s self, f: &mut impl FnMut(&'s Element)) {
        f(self);
        for e in self.elements() {
            e.walk(f);
        }
    }
}

/// Read `input` (the tree of its root element). `None` if it has no root
/// element at all.
pub(crate) fn parse(input: &str, max_nodes: usize) -> Option<Doc> {
    let mut p = Parser { s: input.as_bytes(), pos: 0, budget: max_nodes, truncated: false, scopes: Vec::new() };
    p.skip_prolog();
    if !p.peek_is(b"<") {
        return None;
    }
    let root = p.element(0)?;
    Some(Doc { root, truncated: p.truncated })
}

struct Parser<'s> {
    s: &'s [u8],
    pos: usize,
    budget: usize,
    truncated: bool,
    /// Namespace declarations in scope: (prefix, URI); "" is the default.
    scopes: Vec<(String, String)>,
}

impl Parser<'_> {
    fn peek_is(&self, t: &[u8]) -> bool {
        self.s[self.pos.min(self.s.len())..].starts_with(t)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    /// Move past the next `t` (or to the end).
    fn skip_past(&mut self, t: &[u8]) {
        match find(&self.s[self.pos.min(self.s.len())..], t) {
            Some(i) => self.pos += i + t.len(),
            None => self.pos = self.s.len(),
        }
    }

    fn skip_prolog(&mut self) {
        if self.peek_is("\u{FEFF}".as_bytes()) {
            self.pos += 3;
        }
        loop {
            self.skip_ws();
            if self.peek_is(b"<?") {
                self.skip_past(b"?>");
            } else if self.peek_is(b"<!--") {
                self.skip_past(b"-->");
            } else if self.peek_is(b"<!") {
                self.skip_doctype();
            } else {
                return;
            }
        }
    }

    /// `<!DOCTYPE ... [ internal subset ] >`, skipped.
    fn skip_doctype(&mut self) {
        let mut in_subset = false;
        while self.pos < self.s.len() {
            match self.s[self.pos] {
                b'[' => in_subset = true,
                b']' => in_subset = false,
                b'>' if !in_subset => {
                    self.pos += 1;
                    return;
                }
                _ => {}
            }
            self.pos += 1;
        }
    }

    fn name(&mut self) -> &str {
        let start = self.pos;
        while self.pos < self.s.len() && !matches!(self.s[self.pos], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>' | b'=' | b'<') {
            self.pos += 1;
        }
        std::str::from_utf8(&self.s[start..self.pos]).unwrap_or("")
    }

    fn resolve(&self, prefix: &str) -> String {
        match prefix {
            "xml" => XML_NS.to_owned(),
            _ => self.scopes.iter().rev().find(|(p, _)| p == prefix).map(|(_, u)| u.clone()).unwrap_or_default(),
        }
    }

    fn take_node(&mut self) -> bool {
        if self.budget == 0 {
            self.truncated = true;
            return false;
        }
        self.budget -= 1;
        true
    }

    /// The element starting at `<`.
    fn element(&mut self, depth: usize) -> Option<Element> {
        if depth >= MAX_DEPTH || !self.take_node() {
            self.truncated = true;
            return None;
        }
        self.pos += 1; // '<'
        let qname = self.name().to_owned();
        if qname.is_empty() {
            self.truncated = true;
            return None;
        }
        // Attributes, as written.
        let mut raw: Vec<(String, String)> = Vec::new();
        let mut empty = false;
        loop {
            self.skip_ws();
            if self.pos >= self.s.len() {
                self.truncated = true;
                break;
            }
            if self.peek_is(b"/>") {
                self.pos += 2;
                empty = true;
                break;
            }
            if self.peek_is(b">") {
                self.pos += 1;
                break;
            }
            let name = self.name().to_owned();
            if name.is_empty() {
                // Malformed: skip a byte rather than loop.
                self.pos += 1;
                continue;
            }
            self.skip_ws();
            if !self.peek_is(b"=") {
                raw.push((name, String::new()));
                continue;
            }
            self.pos += 1;
            self.skip_ws();
            let quote = self.s.get(self.pos).copied();
            let value = if matches!(quote, Some(b'"' | b'\'')) {
                self.pos += 1;
                let start = self.pos;
                let q = quote.unwrap_or(b'"');
                while self.pos < self.s.len() && self.s[self.pos] != q {
                    self.pos += 1;
                }
                let v = unescape(&self.s[start..self.pos.min(self.s.len())]);
                self.pos = (self.pos + 1).min(self.s.len());
                v
            } else {
                self.name().to_owned()
            };
            raw.push((name, value));
        }
        let scope_len = self.scopes.len();
        for (name, value) in &raw {
            if name == "xmlns" {
                self.scopes.push((String::new(), value.clone()));
            } else if let Some(p) = name.strip_prefix("xmlns:") {
                self.scopes.push((p.to_owned(), value.clone()));
            }
        }
        let (prefix, local) = split_qname(&qname);
        let mut el = Element { ns: self.resolve(prefix), local: local.to_owned(), ..Default::default() };
        for (name, value) in raw {
            if name == "xmlns" || name.starts_with("xmlns:") {
                continue;
            }
            let (p, l) = split_qname(&name);
            // Unprefixed attributes are in no namespace.
            let ns = if p.is_empty() { String::new() } else { self.resolve(p) };
            el.attrs.push(Attr { ns, local: l.to_owned(), value });
        }
        if !empty {
            self.content(&mut el, depth);
        }
        self.scopes.truncate(scope_len);
        Some(el)
    }

    fn content(&mut self, el: &mut Element, depth: usize) {
        loop {
            if self.truncated || self.pos >= self.s.len() {
                self.truncated = true;
                return;
            }
            if self.peek_is(b"</") {
                self.skip_past(b">");
                return;
            }
            if self.peek_is(b"<![CDATA[") {
                let start = self.pos + 9;
                self.skip_past(b"]]>");
                let end = self.pos.saturating_sub(3).max(start).min(self.s.len());
                let text = String::from_utf8_lossy(&self.s[start..end]).into_owned();
                if !text.trim().is_empty() && self.take_node() {
                    el.children.push(Node::Text(text));
                }
                continue;
            }
            if self.peek_is(b"<!--") {
                self.skip_past(b"-->");
                continue;
            }
            if self.peek_is(b"<?") {
                self.skip_past(b"?>");
                continue;
            }
            if self.peek_is(b"<!") {
                self.skip_doctype();
                continue;
            }
            if self.peek_is(b"<") {
                match self.element(depth + 1) {
                    Some(child) => el.children.push(Node::Element(child)),
                    None => return,
                }
                continue;
            }
            let start = self.pos;
            while self.pos < self.s.len() && self.s[self.pos] != b'<' {
                self.pos += 1;
            }
            let text = unescape(&self.s[start..self.pos]);
            if !text.trim().is_empty() && self.take_node() {
                el.children.push(Node::Text(text));
            }
        }
    }
}

fn split_qname(q: &str) -> (&str, &str) {
    match q.split_once(':') {
        Some((p, l)) => (p, l),
        None => ("", q),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Text with character references and the predefined entities expanded
/// (other entities are kept as written).
pub(crate) fn unescape(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    if !s.contains('&') {
        return s.into_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = &*s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_namespaces_text_and_attributes() {
        let x = r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "b">]><!-- c -->
            <a:root xmlns:a="urn:a" xmlns="urn:d" a:k="1 &amp; 2" plain='v'>
              <child>T&#233;xt &lt;ok&gt; &unknown; <![CDATA[<raw>]]></child>
              <a:empty/>
            </a:root>"#;
        let d = parse(x, 100).unwrap();
        assert!(!d.truncated);
        assert!(d.root.is("urn:a", "root"));
        assert_eq!(d.root.attr("urn:a", "k"), Some("1 & 2"));
        assert_eq!(d.root.attr("", "plain"), Some("v"));
        let c = d.root.child("urn:d", "child").unwrap();
        assert_eq!(c.text(), "T\u{e9}xt <ok> &unknown; <raw>");
        assert!(d.root.child("urn:a", "empty").is_some());
        let mut n = 0;
        d.root.walk(&mut |_| n += 1);
        assert_eq!(n, 3);
    }

    #[test]
    fn stays_bounded_on_hostile_input() {
        // Deep nesting stops at MAX_DEPTH, many nodes at the budget.
        let deep = "<a>".repeat(10_000);
        let d = parse(&deep, 1_000_000).unwrap();
        assert!(d.truncated);
        let wide = format!("<r>{}</r>", "<i/>".repeat(10_000));
        let d = parse(&wide, 100).unwrap();
        assert!(d.truncated);
        assert_eq!(d.root.elements().count(), 99);
        // Garbage and cut input never panic.
        for s in ["", "no xml", "<", "<a b=", "<a b='x", "<a><b></a", "<a>&#xFFFFFFFF;&#99999999999;</a>", "<\u{e9}\u{e9}/>"] {
            let _ = parse(s, 100);
        }
    }
}
