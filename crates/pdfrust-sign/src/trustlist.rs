//! Trust lists as additional trust anchors and qualification sources (all
//! opt-in): the EU trusted lists (the list of the lists, LOTL, pointing to
//! the member states' lists, ETSI TS 119 612) and the Adobe Approved Trust
//! List (certificates the user imports).
//!
//! Authenticity: an EU trusted list counts only when
//! - its enveloped XML signature (XMLDSig, canonical XML 1.0 or exclusive
//!   canonical XML, RSA PKCS #1 v1.5 / ECDSA with SHA-256/384/512)
//!   verifies with a certificate the caller pins (for the LOTL: the
//!   signing certificates published in the Official Journal; for a member
//!   state's list: the certificates the verified LOTL names for it), and the
//!   signature covers the whole document (a `URI=""` reference with the
//!   enveloped-signature transform); or
//! - the user imported it explicitly and pinned its SHA-256
//!   ([`ListTrust::Sha256`]); [`Tsl::signature_verified`] is then false.
//!
//! Not supported (such a list is rejected): DTDs and entity declarations,
//! references to anything but the whole document or an element by Id,
//! transforms other than enveloped-signature and the canonicalizations,
//! SHA-1, XPath. XAdES signed properties are verified as an `#Id` reference
//! when present, but the XAdES signing-certificate and signing-time values
//! are not evaluated (the pinned certificate decides).
//!
//! Cache directory layout (the caller chooses the directory):
//! - `lotl.xml`: the EU list of the lists;
//! - `<territory>.xml` (e.g. `HR.xml`): a member state's list, named by the
//!   SchemeTerritory of its LOTL pointer;
//! - `pinned.txt`: lines `<sha256 hex> <file name>` for lists the user
//!   imported by hand (verified by that hash instead of a signature).

use std::collections::BTreeMap;
use std::path::Path;

use crate::asn1;
use crate::crypto::{self, DigestAlg};
use crate::policy::{Anchor, Fetch, FetchRequest, TrustListConfirmation, TrustSource};
use crate::x509::{self, AlgId, Cert};

/// Size and shape limits (hostile input).
const MAX_XML: usize = 64 << 20;
const MAX_DEPTH: usize = 256;
const MAX_NODES: usize = 4_000_000;

// =================================================================== XML

/// A minimal XML reader: elements, attributes, namespaces, text (entity and
/// character references decoded, CDATA as text), comments and processing
/// instructions. No DTD.
pub mod xml {
    use std::collections::BTreeMap;

    pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

    #[derive(Debug, Clone)]
    pub enum Child {
        Elem(usize),
        Text(String),
        Comment(String),
        Pi(String, String),
    }

    #[derive(Debug, Clone)]
    pub struct Attr {
        pub prefix: String,
        pub local: String,
        pub value: String,
    }

    #[derive(Debug, Clone)]
    pub struct Elem {
        pub prefix: String,
        pub local: String,
        pub attrs: Vec<Attr>,
        /// Namespace declarations (prefix, "" for the default; URI).
        pub ns: Vec<(String, String)>,
        pub children: Vec<Child>,
        pub parent: Option<usize>,
    }

    impl Elem {
        pub fn qname(&self) -> String {
            if self.prefix.is_empty() {
                self.local.clone()
            } else {
                format!("{}:{}", self.prefix, self.local)
            }
        }

        pub fn attr(&self, local: &str) -> Option<&str> {
            self.attrs.iter().find(|a| a.prefix.is_empty() && a.local == local).map(|a| a.value.as_str())
        }
    }

    #[derive(Debug, Clone)]
    pub struct Doc {
        pub elems: Vec<Elem>,
        pub root: usize,
        /// Comments and processing instructions before and after the root.
        pub before: Vec<Child>,
        pub after: Vec<Child>,
    }

    impl Doc {
        /// The namespace URI `prefix` stands for at `e`.
        pub fn ns_of(&self, mut e: usize, prefix: &str) -> Option<&str> {
            if prefix == "xml" {
                return Some(XML_NS);
            }
            loop {
                let el = &self.elems[e];
                if let Some((_, uri)) = el.ns.iter().find(|(p, _)| p == prefix) {
                    return Some(uri.as_str());
                }
                e = el.parent?;
            }
        }

        /// The element's namespace URI ("" for none).
        pub fn ns_uri(&self, e: usize) -> &str {
            self.ns_of(e, &self.elems[e].prefix).unwrap_or("")
        }

        /// All namespace declarations in scope at `e` (without xml).
        pub fn in_scope(&self, e: usize) -> BTreeMap<String, String> {
            let mut chain = vec![e];
            let mut cur = e;
            while let Some(p) = self.elems[cur].parent {
                chain.push(p);
                cur = p;
            }
            let mut m = BTreeMap::new();
            for &x in chain.iter().rev() {
                for (p, u) in &self.elems[x].ns {
                    m.insert(p.clone(), u.clone());
                }
            }
            m
        }

        pub fn children(&self, e: usize) -> impl Iterator<Item = usize> + '_ {
            self.elems[e].children.iter().filter_map(|c| match c {
                Child::Elem(i) => Some(*i),
                _ => None,
            })
        }

        /// Child elements by local name.
        pub fn kids<'a>(&'a self, e: usize, local: &'a str) -> impl Iterator<Item = usize> + 'a {
            self.children(e).filter(move |&c| self.elems[c].local == local)
        }

        pub fn kid(&self, e: usize, local: &str) -> Option<usize> {
            self.kids(e, local).next()
        }

        /// The first element down a path of local names.
        pub fn path(&self, mut e: usize, path: &[&str]) -> Option<usize> {
            for p in path {
                e = self.kid(e, p)?;
            }
            Some(e)
        }

        /// The text of an element (its text children), trimmed.
        pub fn text(&self, e: usize) -> String {
            let mut s = String::new();
            for c in &self.elems[e].children {
                if let Child::Text(t) = c {
                    s.push_str(t);
                }
            }
            s.trim().to_owned()
        }

        /// Every element below (and including) `e`, in document order.
        pub fn descendants(&self, e: usize) -> Vec<usize> {
            let mut out = Vec::new();
            let mut stack = vec![e];
            while let Some(x) = stack.pop() {
                out.push(x);
                let kids: Vec<usize> = self.children(x).collect();
                stack.extend(kids.into_iter().rev());
            }
            out
        }
    }

    fn name_char(c: char) -> bool {
        !c.is_whitespace() && !matches!(c, '/' | '>' | '=' | '<' | '"' | '\'' | '&' | '?' | '!')
    }

    fn split(q: &str) -> (String, String) {
        match q.split_once(':') {
            Some((p, l)) => (p.to_owned(), l.to_owned()),
            None => (String::new(), q.to_owned()),
        }
    }

    /// Decode references; `attr`: also normalise literal white space.
    fn decode(s: &str, attr: bool) -> Result<String, String> {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find(|c| c == '&' || (attr && (c == '\t' || c == '\n'))) {
            out.push_str(&rest[..i]);
            let c = rest.as_bytes()[i];
            if c != b'&' {
                out.push(' ');
                rest = &rest[i + 1..];
                continue;
            }
            let end = rest[i..].find(';').ok_or("an unterminated reference")? + i;
            let name = &rest[i + 1..end];
            let ch = match name {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "apos" => '\'',
                "quot" => '"',
                n if n.starts_with("#x") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32).ok_or("a bad character reference")?,
                n if n.starts_with('#') => n[1..].parse::<u32>().ok().and_then(char::from_u32).ok_or("a bad character reference")?,
                _ => return Err(format!("the entity &{name}; (no DTD is read)")),
            };
            out.push(ch);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    pub fn parse(input: &[u8]) -> Result<Doc, String> {
        let text = std::str::from_utf8(input).map_err(|_| "not UTF-8")?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // End-of-line handling (XML 1.0 2.11).
        let s = text.replace("\r\n", "\n").replace('\r', "\n");
        let s = s.as_str();
        let mut pos = 0usize;
        let mut doc = Doc { elems: Vec::new(), root: usize::MAX, before: Vec::new(), after: Vec::new() };
        let mut stack: Vec<usize> = Vec::new();
        let find = |from: usize, pat: &str| s[from..].find(pat).map(|i| from + i);
        while pos < s.len() {
            let rest = &s[pos..];
            if !rest.starts_with('<') {
                let end = find(pos, "<").unwrap_or(s.len());
                let raw = &s[pos..end];
                match stack.last() {
                    Some(&e) => doc.elems[e].children.push(Child::Text(decode(raw, false)?)),
                    None if raw.trim().is_empty() => {}
                    None => return Err("text outside the document element".into()),
                }
                pos = end;
                continue;
            }
            let misc = |doc: &mut Doc, stack: &[usize], c: Child| match stack.last() {
                Some(&e) => doc.elems[e].children.push(c),
                None if doc.root == usize::MAX => doc.before.push(c),
                None => doc.after.push(c),
            };
            if rest.starts_with("<!--") {
                let end = find(pos + 4, "-->").ok_or("an unterminated comment")?;
                misc(&mut doc, &stack, Child::Comment(s[pos + 4..end].to_owned()));
                pos = end + 3;
            } else if rest.starts_with("<![CDATA[") {
                let end = find(pos + 9, "]]>").ok_or("an unterminated CDATA section")?;
                let &e = stack.last().ok_or("CDATA outside the document element")?;
                doc.elems[e].children.push(Child::Text(s[pos + 9..end].to_owned()));
                pos = end + 3;
            } else if rest.starts_with("<!") {
                return Err("a document type declaration (not accepted)".into());
            } else if rest.starts_with("<?") {
                let end = find(pos + 2, "?>").ok_or("an unterminated processing instruction")?;
                let body = &s[pos + 2..end];
                let (target, data) = match body.find(char::is_whitespace) {
                    Some(i) => (&body[..i], body[i..].trim_start()),
                    None => (body, ""),
                };
                if !target.eq_ignore_ascii_case("xml") {
                    misc(&mut doc, &stack, Child::Pi(target.to_owned(), data.to_owned()));
                }
                pos = end + 2;
            } else if rest.starts_with("</") {
                let end = find(pos, ">").ok_or("an unterminated end tag")?;
                let name = s[pos + 2..end].trim();
                let e = stack.pop().ok_or("an end tag without a start tag")?;
                if doc.elems[e].qname() != name {
                    return Err(format!("</{name}> closes <{}>", doc.elems[e].qname()));
                }
                pos = end + 1;
            } else {
                // A start tag.
                let mut i = pos + 1;
                let name_end = s[i..].find(|c: char| !name_char(c)).map_or(s.len(), |n| i + n);
                let qname = &s[i..name_end];
                if qname.is_empty() {
                    return Err("an element without a name".into());
                }
                if stack.is_empty() && doc.root != usize::MAX {
                    return Err("a second document element".into());
                }
                if stack.len() >= super::MAX_DEPTH || doc.elems.len() >= super::MAX_NODES {
                    return Err("the document is nested too deeply or too large".into());
                }
                i = name_end;
                let (prefix, local) = split(qname);
                let mut el = Elem { prefix, local, attrs: Vec::new(), ns: Vec::new(), children: Vec::new(), parent: stack.last().copied() };
                let empty;
                loop {
                    let ws = s[i..].find(|c: char| !c.is_whitespace()).map_or(s.len(), |n| i + n);
                    let had_ws = ws > i;
                    i = ws;
                    let r = &s[i..];
                    if r.starts_with("/>") {
                        empty = true;
                        i += 2;
                        break;
                    }
                    if r.starts_with('>') {
                        empty = false;
                        i += 1;
                        break;
                    }
                    if r.is_empty() {
                        return Err("an unterminated start tag".into());
                    }
                    if !had_ws {
                        return Err("attributes must be separated by white space".into());
                    }
                    let an_end = s[i..].find(|c: char| !name_char(c)).map_or(s.len(), |n| i + n);
                    let an = &s[i..an_end];
                    i = an_end;
                    i = s[i..].find(|c: char| !c.is_whitespace()).map_or(s.len(), |n| i + n);
                    if !s[i..].starts_with('=') || an.is_empty() {
                        return Err("an attribute without a value".into());
                    }
                    i += 1;
                    i = s[i..].find(|c: char| !c.is_whitespace()).map_or(s.len(), |n| i + n);
                    let q = s[i..].chars().next().ok_or("an unterminated attribute")?;
                    if q != '"' && q != '\'' {
                        return Err("an unquoted attribute value".into());
                    }
                    let vend = s[i + 1..].find(q).map(|n| i + 1 + n).ok_or("an unterminated attribute value")?;
                    let raw = &s[i + 1..vend];
                    if raw.contains('<') {
                        return Err("< in an attribute value".into());
                    }
                    let value = decode(raw, true)?;
                    i = vend + 1;
                    if an == "xmlns" {
                        el.ns.push((String::new(), value));
                    } else if let Some(p) = an.strip_prefix("xmlns:") {
                        if value.is_empty() {
                            return Err("an empty namespace for a prefix".into());
                        }
                        el.ns.push((p.to_owned(), value));
                    } else {
                        let (prefix, local) = split(an);
                        if el.attrs.iter().any(|a| a.prefix == prefix && a.local == local) {
                            return Err(format!("the attribute {an} twice"));
                        }
                        el.attrs.push(Attr { prefix, local, value });
                    }
                }
                let idx = doc.elems.len();
                doc.elems.push(el);
                match stack.last() {
                    Some(&p) => doc.elems[p].children.push(Child::Elem(idx)),
                    None => doc.root = idx,
                }
                // Every prefix must be declared.
                let e = &doc.elems[idx];
                let mut prefixes = vec![e.prefix.clone()];
                prefixes.extend(e.attrs.iter().map(|a| a.prefix.clone()));
                for p in prefixes.into_iter().filter(|p| !p.is_empty()) {
                    if doc.ns_of(idx, &p).is_none() {
                        return Err(format!("the undeclared prefix {p}"));
                    }
                }
                if !empty {
                    stack.push(idx);
                }
                pos = i;
            }
        }
        if !stack.is_empty() {
            return Err("the document ends inside an element".into());
        }
        if doc.root == usize::MAX {
            return Err("no document element".into());
        }
        Ok(doc)
    }
}

// =================================================================== C14N

use xml::{Child, Doc};

const C14N: &str = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315";
const C14N_COMMENTS: &str = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments";
const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const EXC_C14N_COMMENTS: &str = "http://www.w3.org/2001/10/xml-exc-c14n#WithComments";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";

/// How to canonicalise.
#[derive(Debug, Clone, Default)]
pub struct C14nMode {
    pub exclusive: bool,
    pub comments: bool,
    /// Exclusive: the InclusiveNamespaces PrefixList ("#default" is "").
    pub inclusive_prefixes: Vec<String>,
}

impl C14nMode {
    fn from_uri(uri: &str) -> Option<C14nMode> {
        Some(match uri {
            C14N => C14nMode::default(),
            C14N_COMMENTS => C14nMode { comments: true, ..Default::default() },
            EXC_C14N => C14nMode { exclusive: true, ..Default::default() },
            EXC_C14N_COMMENTS => C14nMode { exclusive: true, comments: true, ..Default::default() },
            _ => return None,
        })
    }
}

fn esc_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

fn esc_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

/// Canonical XML of the subtree at `apex` (the whole document when `apex` is
/// the root and `whole` is set), leaving out the subtree `exclude`.
pub fn canonicalize(doc: &Doc, apex: usize, mode: &C14nMode, exclude: Option<usize>, whole: bool) -> Vec<u8> {
    let mut out = String::new();
    let misc = |c: &Child, out: &mut String| match c {
        Child::Comment(t) if mode.comments => {
            out.push_str("<!--");
            out.push_str(t);
            out.push_str("-->");
            true
        }
        Child::Pi(t, d) => {
            out.push_str("<?");
            out.push_str(t);
            if !d.is_empty() {
                out.push(' ');
                out.push_str(d);
            }
            out.push_str("?>");
            true
        }
        _ => false,
    };
    if whole {
        for c in &doc.before {
            if misc(c, &mut out) {
                out.push('\n');
            }
        }
    }
    // Inherited xml:* attributes (inclusive canonicalisation of a subset).
    let mut inherited: Vec<(String, String)> = Vec::new();
    if !mode.exclusive && !whole {
        let mut cur = doc.elems[apex].parent;
        while let Some(p) = cur {
            for a in &doc.elems[p].attrs {
                if a.prefix == "xml" && !inherited.iter().any(|(l, _)| *l == a.local) {
                    inherited.push((a.local.clone(), a.value.clone()));
                }
            }
            cur = doc.elems[p].parent;
        }
    }
    // Iterative rendering: (element, rendered namespaces, closing?).
    enum Step {
        Open(usize, BTreeMap<String, String>),
        Close(usize),
        Text(usize, usize),
    }
    let mut stack = vec![Step::Open(apex, BTreeMap::new())];
    while let Some(step) = stack.pop() {
        match step {
            Step::Close(e) => {
                out.push_str("</");
                out.push_str(&doc.elems[e].qname());
                out.push('>');
            }
            Step::Text(e, k) => match &doc.elems[e].children[k] {
                Child::Text(t) => esc_text(t, &mut out),
                c => {
                    misc(c, &mut out);
                }
            },
            Step::Open(e, rendered) => {
                if Some(e) == exclude {
                    continue;
                }
                let el = &doc.elems[e];
                let scope = doc.in_scope(e);
                let mut decls: BTreeMap<String, String> = BTreeMap::new();
                let wanted: Vec<String> = if mode.exclusive {
                    let mut w = vec![el.prefix.clone()];
                    w.extend(el.attrs.iter().filter(|a| !a.prefix.is_empty() && a.prefix != "xml").map(|a| a.prefix.clone()));
                    w.extend(mode.inclusive_prefixes.iter().filter(|p| scope.contains_key(*p)).cloned());
                    w
                } else {
                    scope.keys().cloned().collect()
                };
                for p in wanted {
                    let uri = scope.get(&p).cloned().unwrap_or_default();
                    let have = rendered.get(&p);
                    if have == Some(&uri) {
                        continue;
                    }
                    if p.is_empty() && uri.is_empty() && have.is_none_or(|h| h.is_empty()) {
                        continue;
                    }
                    decls.insert(p, uri);
                }
                let mut next = rendered.clone();
                for (p, u) in &decls {
                    next.insert(p.clone(), u.clone());
                }
                out.push('<');
                out.push_str(&el.qname());
                for (p, u) in &decls {
                    out.push_str(if p.is_empty() { " xmlns" } else { " xmlns:" });
                    out.push_str(p);
                    out.push_str("=\"");
                    esc_attr(u, &mut out);
                    out.push('"');
                }
                let mut attrs: Vec<(String, String, String, String)> = el
                    .attrs
                    .iter()
                    .map(|a| {
                        let ns = if a.prefix.is_empty() { String::new() } else { doc.ns_of(e, &a.prefix).unwrap_or("").to_owned() };
                        let q = if a.prefix.is_empty() { a.local.clone() } else { format!("{}:{}", a.prefix, a.local) };
                        (ns, a.local.clone(), q, a.value.clone())
                    })
                    .collect();
                if e == apex {
                    for (l, v) in &inherited {
                        if !attrs.iter().any(|(ns, al, _, _)| ns == xml::XML_NS && al == l) {
                            attrs.push((xml::XML_NS.to_owned(), l.clone(), format!("xml:{l}"), v.clone()));
                        }
                    }
                }
                attrs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
                for (_, _, q, v) in &attrs {
                    out.push(' ');
                    out.push_str(q);
                    out.push_str("=\"");
                    esc_attr(v, &mut out);
                    out.push('"');
                }
                out.push('>');
                stack.push(Step::Close(e));
                for (k, c) in el.children.iter().enumerate().rev() {
                    match c {
                        Child::Elem(x) => stack.push(Step::Open(*x, next.clone())),
                        _ => stack.push(Step::Text(e, k)),
                    }
                }
            }
        }
    }
    if whole {
        for c in &doc.after {
            let mut s = String::new();
            if misc(c, &mut s) {
                out.push('\n');
                out.push_str(&s);
            }
        }
    }
    out.into_bytes()
}

// =================================================================== XMLDSig

fn b64(s: &str) -> Option<Vec<u8>> {
    crate::trust::base64(&s.chars().filter(|c| !c.is_whitespace()).collect::<String>())
}

fn digest_by_uri(uri: &str) -> Result<DigestAlg, String> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmlenc#sha256" => DigestAlg::Sha256,
        "http://www.w3.org/2001/04/xmldsig-more#sha224" => DigestAlg::Sha224,
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => DigestAlg::Sha384,
        "http://www.w3.org/2001/04/xmlenc#sha512" => DigestAlg::Sha512,
        "http://www.w3.org/2000/09/xmldsig#sha1" => return Err("SHA-1 is not accepted".into()),
        u => return Err(format!("the digest {u} is not supported")),
    })
}

/// The X.509 signature algorithm OID for an XMLDSig SignatureMethod.
fn signature_oid(uri: &str) -> Result<&'static str, String> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => "1.2.840.113549.1.1.11",
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384" => "1.2.840.113549.1.1.12",
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => "1.2.840.113549.1.1.13",
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256" => "1.2.840.10045.4.3.2",
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384" => "1.2.840.10045.4.3.3",
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha512" => "1.2.840.10045.4.3.4",
        "http://www.w3.org/2000/09/xmldsig#rsa-sha1" => return Err("RSA-SHA1 is not accepted".into()),
        u => return Err(format!("the signature method {u} is not supported")),
    })
}

fn is_dsig(doc: &Doc, e: usize, local: &str) -> bool {
    doc.elems[e].local == local && doc.ns_uri(e) == DSIG_NS
}

/// Verify the enveloped XML signature of `doc` with one of `signers`
/// (DER certificates). Returns the index of the signer.
pub fn verify_enveloped(doc: &Doc, signers: &[Vec<u8>]) -> Result<usize, String> {
    let sigs: Vec<usize> = doc.children(doc.root).filter(|&c| is_dsig(doc, c, "Signature")).collect();
    let sig = match sigs.as_slice() {
        [s] => *s,
        [] => return Err("the list is not signed".into()),
        _ => return Err("the list has more than one signature".into()),
    };
    // Exactly one Signature element anywhere (no wrapping games).
    if doc.descendants(doc.root).into_iter().filter(|&e| is_dsig(doc, e, "Signature")).count() != 1 {
        return Err("signatures inside the list".into());
    }
    let si = doc.kid(sig, "SignedInfo").filter(|&e| is_dsig(doc, e, "SignedInfo")).ok_or("no SignedInfo")?;
    let cm = doc.kid(si, "CanonicalizationMethod").ok_or("no CanonicalizationMethod")?;
    let cm_uri = doc.elems[cm].attr("Algorithm").unwrap_or_default();
    let mut mode = C14nMode::from_uri(cm_uri).ok_or_else(|| format!("the canonicalization {cm_uri} is not supported"))?;
    mode.inclusive_prefixes = prefix_list(doc, cm);
    let sm = doc.kid(si, "SignatureMethod").ok_or("no SignatureMethod")?;
    let sig_oid = signature_oid(doc.elems[sm].attr("Algorithm").unwrap_or_default())?;

    // References: one over the whole document is required.
    let ids = id_index(doc)?;
    let mut whole = false;
    for r in doc.kids(si, "Reference") {
        let uri = doc.elems[r].attr("URI").ok_or("a reference without URI")?;
        let (target, is_whole) = match uri {
            "" => (doc.root, true),
            u if u.starts_with('#') => (*ids.get(&u[1..]).ok_or_else(|| format!("no element with Id {}", &u[1..]))?, false),
            u => return Err(format!("the reference {u} is not supported")),
        };
        let mut c14n = C14nMode::default();
        let mut enveloped = false;
        if let Some(ts) = doc.kid(r, "Transforms") {
            for t in doc.kids(ts, "Transform") {
                let a = doc.elems[t].attr("Algorithm").unwrap_or_default();
                if a == ENVELOPED {
                    enveloped = true;
                } else if let Some(m) = C14nMode::from_uri(a) {
                    c14n = C14nMode { inclusive_prefixes: prefix_list(doc, t), ..m };
                } else {
                    return Err(format!("the transform {a} is not supported"));
                }
            }
        }
        // A same-document reference never includes comments.
        c14n.comments = false;
        let contains_sig = doc.descendants(target).contains(&sig);
        if contains_sig && !enveloped {
            return Err("a reference covers its own signature".into());
        }
        let bytes = canonicalize(doc, target, &c14n, enveloped.then_some(sig), is_whole);
        let dm = doc.kid(r, "DigestMethod").ok_or("no DigestMethod")?;
        let alg = digest_by_uri(doc.elems[dm].attr("Algorithm").unwrap_or_default())?;
        let dv = doc.kid(r, "DigestValue").map(|e| doc.text(e)).and_then(|t| b64(&t)).ok_or("no DigestValue")?;
        if alg.digest(&[&bytes]) != dv {
            return Err(format!("the digest of reference \"{uri}\" does not match: the list was changed"));
        }
        whole |= is_whole && enveloped;
    }
    if !whole {
        return Err("the signature does not cover the whole list".into());
    }
    let signed = canonicalize(doc, si, &mode, None, false);
    let value = doc.kid(sig, "SignatureValue").map(|e| doc.text(e)).and_then(|t| b64(&t)).ok_or("no SignatureValue")?;
    let alg_der = asn1::seq(&[&asn1::oid(sig_oid)]);
    let alg_t = asn1::first(&alg_der).map_err(|e| e.to_string())?;
    let alg = AlgId::parse(&alg_t).map_err(|e| e.to_string())?;
    for (i, s) in signers.iter().enumerate() {
        let Ok(c) = Cert::parse(s) else { continue };
        if let Ok(Ok(_)) = crypto::verify(c.spki, &alg, DigestAlg::Sha256, &signed, &value) {
            return Ok(i);
        }
    }
    Err("the signature does not verify with a pinned certificate".into())
}

fn prefix_list(doc: &Doc, e: usize) -> Vec<String> {
    doc.kid(e, "InclusiveNamespaces")
        .and_then(|i| doc.elems[i].attr("PrefixList").map(|s| s.to_owned()))
        .map(|s| s.split_whitespace().map(|p| if p == "#default" { String::new() } else { p.to_owned() }).collect())
        .unwrap_or_default()
}

/// Elements by Id/ID/id; an Id used twice is an error (signature wrapping).
fn id_index(doc: &Doc) -> Result<BTreeMap<String, usize>, String> {
    let mut m = BTreeMap::new();
    for (i, e) in doc.elems.iter().enumerate() {
        for a in e.attrs.iter().filter(|a| a.prefix.is_empty() && matches!(a.local.as_str(), "Id" | "ID" | "id")) {
            if m.insert(a.value.clone(), i).is_some() {
                return Err(format!("the Id {} is used twice", a.value));
            }
        }
    }
    Ok(m)
}

// =================================================================== TSL

const SVC_CA_QC: &str = "http://uri.etsi.org/TrstSvc/Svctype/CA/QC";
const STATUS_PREFIXES: [&str; 2] = ["http://uri.etsi.org/TrstSvc/TrustedList/Svcstatus/", "http://uri.etsi.org/TrstSvc/eSigDir-1999-93-EC-TrustedList/Svcstatus/"];

/// How a list's authenticity is established.
#[derive(Debug, Clone, Copy)]
pub enum ListTrust<'a> {
    /// Its XML signature must verify with one of these certificates.
    Signers(&'a [Vec<u8>]),
    /// The user imported it and pinned its SHA-256.
    Sha256([u8; 32]),
}

/// A service's digital identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Cert(Vec<u8>),
    Ski(Vec<u8>),
}

/// A criteria list of a qualification element.
#[derive(Debug, Clone, Default)]
pub struct Criteria {
    /// "all", "atLeastOne" or "none".
    pub assert: String,
    /// keyUsage bits that must be set (true) or clear (false).
    pub key_usage: Vec<Vec<(String, bool)>>,
    /// Policy sets: the certificate must carry every policy of a set.
    pub policy_sets: Vec<Vec<String>>,
    pub nested: Vec<Criteria>,
    /// Criteria this reader does not evaluate.
    pub unsupported: bool,
}

#[derive(Debug, Clone)]
pub struct Qualification {
    /// Qualifier URIs' last segment (QCWithQSCD, QCForESig, NotQualified...).
    pub qualifiers: Vec<String>,
    pub criteria: Criteria,
}

/// One status period of a service (the current one or a history instance).
#[derive(Debug, Clone)]
pub struct ServiceStatus {
    pub service_type: String,
    pub name: String,
    pub identities: Vec<Identity>,
    /// The last segment of the status URI (granted, withdrawn, ...).
    pub status: String,
    pub start: Option<i64>,
    pub qualifications: Vec<Qualification>,
    /// AdditionalServiceInformation URIs' last segment (ForeSignatures, ForeSeals, ...).
    pub additional: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Service {
    /// The current status first, then the history (newest first as listed).
    pub statuses: Vec<ServiceStatus>,
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub name: String,
    pub services: Vec<Service>,
}

/// A LOTL pointer to a member state's list.
#[derive(Debug, Clone)]
pub struct Pointer {
    pub territory: String,
    pub location: String,
    pub signers: Vec<Vec<u8>>,
    pub xml: bool,
}

/// One trusted list.
#[derive(Debug, Clone)]
pub struct Tsl {
    pub territory: String,
    pub sequence: Option<u64>,
    pub issued: Option<i64>,
    pub next_update: Option<i64>,
    pub operator: String,
    pub providers: Vec<Provider>,
    pub pointers: Vec<Pointer>,
    /// The XML signature was verified (else the list was pinned by hash).
    pub signature_verified: bool,
    pub sha256: Vec<u8>,
}

/// xsd:dateTime (UTC or with an offset).
fn date_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let off = match rest {
        "" | "Z" => 0,
        r if (r.starts_with('+') || r.starts_with('-')) && r.len() == 6 => {
            let sign = if r.starts_with('-') { -1 } else { 1 };
            sign * (r[1..3].parse::<i64>().ok()? * 3600 + r[4..6].parse::<i64>().ok()? * 60)
        }
        _ => return None,
    };
    Some(crate::time::from_civil(y, mo as u32, d as u32) * 86_400 + h * 3600 + mi * 60 + se - off)
}

fn last_segment(uri: &str) -> String {
    uri.trim().rsplit('/').next().unwrap_or_default().to_owned()
}

/// The English name (else the first) of a list of Name elements.
fn name_of(doc: &Doc, e: Option<usize>) -> String {
    let Some(e) = e else { return String::new() };
    let names: Vec<usize> = doc.kids(e, "Name").collect();
    let en = names.iter().find(|&&n| doc.elems[n].attrs.iter().any(|a| a.prefix == "xml" && a.local == "lang" && a.value == "en"));
    en.or(names.first()).map(|&n| doc.text(n)).unwrap_or_default()
}

fn identities(doc: &Doc, sdi: Option<usize>) -> Vec<Identity> {
    let mut out = Vec::new();
    let Some(sdi) = sdi else { return out };
    for d in doc.kids(sdi, "DigitalId") {
        if let Some(c) = doc.kid(d, "X509Certificate").and_then(|c| b64(&doc.text(c))) {
            out.push(Identity::Cert(c));
        }
        if let Some(k) = doc.kid(d, "X509SKI").and_then(|c| b64(&doc.text(c))) {
            out.push(Identity::Ski(k));
        }
    }
    out
}

fn criteria(doc: &Doc, e: usize) -> Criteria {
    let mut c = Criteria { assert: doc.elems[e].attr("assert").unwrap_or("all").to_owned(), ..Default::default() };
    for k in doc.children(e) {
        match doc.elems[k].local.as_str() {
            "KeyUsage" => c.key_usage.push(
                doc.kids(k, "KeyUsageBit")
                    .map(|b| (doc.elems[b].attr("name").unwrap_or_default().to_owned(), doc.text(b).eq_ignore_ascii_case("true")))
                    .collect(),
            ),
            "PolicySet" => c.policy_sets.push(
                doc.kids(k, "PolicyIdentifier").filter_map(|p| doc.kid(p, "Identifier")).map(|i| doc.text(i).trim_start_matches("urn:oid:").to_owned()).collect(),
            ),
            "CriteriaList" => c.nested.push(criteria(doc, k)),
            "Description" => {}
            _ => c.unsupported = true,
        }
    }
    c
}

fn service_status(doc: &Doc, e: usize) -> ServiceStatus {
    let mut s = ServiceStatus {
        service_type: doc.kid(e, "ServiceTypeIdentifier").map(|x| doc.text(x)).unwrap_or_default(),
        name: name_of(doc, doc.kid(e, "ServiceName")),
        identities: identities(doc, doc.kid(e, "ServiceDigitalIdentity")),
        status: doc.kid(e, "ServiceStatus").map(|x| doc.text(x)).unwrap_or_default(),
        start: doc.kid(e, "StatusStartingTime").and_then(|x| date_time(&doc.text(x))),
        qualifications: Vec::new(),
        additional: Vec::new(),
    };
    if !STATUS_PREFIXES.iter().any(|p| s.status.starts_with(p)) {
        s.status = format!("unknown:{}", s.status);
    } else {
        s.status = last_segment(&s.status);
    }
    if let Some(exts) = doc.kid(e, "ServiceInformationExtensions") {
        for x in doc.kids(exts, "Extension") {
            for q in doc.kids(x, "Qualifications") {
                for qe in doc.kids(q, "QualificationElement") {
                    let qualifiers = doc
                        .kid(qe, "Qualifiers")
                        .map(|qs| doc.kids(qs, "Qualifier").filter_map(|x| doc.elems[x].attr("uri").map(last_segment)).collect())
                        .unwrap_or_default();
                    let criteria = doc.kid(qe, "CriteriaList").map(|c| criteria(doc, c)).unwrap_or(Criteria { unsupported: true, ..Default::default() });
                    s.qualifications.push(Qualification { qualifiers, criteria });
                }
            }
            for a in doc.kids(x, "AdditionalServiceInformation") {
                if let Some(u) = doc.kid(a, "URI") {
                    s.additional.push(last_segment(&doc.text(u)));
                }
            }
        }
    }
    s
}

impl Tsl {
    /// Read a trusted list whose authenticity `trust` establishes.
    pub fn parse(bytes: &[u8], trust: ListTrust<'_>) -> Result<Tsl, String> {
        if bytes.len() > MAX_XML {
            return Err("the list is too large".into());
        }
        let sha256 = DigestAlg::Sha256.digest(&[bytes]);
        let doc = xml::parse(bytes)?;
        let verified = match trust {
            ListTrust::Sha256(h) => {
                if sha256 != h {
                    return Err("the list is not the one pinned (SHA-256 differs)".into());
                }
                false
            }
            ListTrust::Signers(s) => {
                verify_enveloped(&doc, s)?;
                true
            }
        };
        let root = doc.root;
        if doc.elems[root].local != "TrustServiceStatusList" {
            return Err("not a trusted list".into());
        }
        let si = doc.kid(root, "SchemeInformation").ok_or("no scheme information")?;
        let text = |path: &[&str]| doc.path(si, path).map(|e| doc.text(e));
        let mut tsl = Tsl {
            territory: text(&["SchemeTerritory"]).unwrap_or_default(),
            sequence: text(&["TSLSequenceNumber"]).and_then(|t| t.parse().ok()),
            issued: text(&["ListIssueDateTime"]).and_then(|t| date_time(&t)),
            next_update: text(&["NextUpdate", "dateTime"]).and_then(|t| date_time(&t)),
            operator: name_of(&doc, doc.kid(si, "SchemeOperatorName")),
            providers: Vec::new(),
            pointers: Vec::new(),
            signature_verified: verified,
            sha256,
        };
        if let Some(ptrs) = doc.kid(si, "PointersToOtherTSL") {
            for p in doc.kids(ptrs, "OtherTSLPointer") {
                let mut signers = Vec::new();
                if let Some(ids) = doc.kid(p, "ServiceDigitalIdentities") {
                    for sdi in doc.kids(ids, "ServiceDigitalIdentity") {
                        for i in identities(&doc, Some(sdi)) {
                            if let Identity::Cert(c) = i {
                                signers.push(c);
                            }
                        }
                    }
                }
                let mut territory = String::new();
                let mut xml = false;
                if let Some(ai) = doc.kid(p, "AdditionalInformation") {
                    for oi in doc.kids(ai, "OtherInformation") {
                        for k in doc.children(oi) {
                            match doc.elems[k].local.as_str() {
                                "SchemeTerritory" => territory = doc.text(k),
                                "MimeType" => xml |= doc.text(k).contains("xml"),
                                _ => {}
                            }
                        }
                    }
                }
                let location = doc.kid(p, "TSLLocation").map(|e| doc.text(e)).unwrap_or_default();
                tsl.pointers.push(Pointer { territory, location, signers, xml });
            }
        }
        if let Some(list) = doc.kid(root, "TrustServiceProviderList") {
            for tsp in doc.kids(list, "TrustServiceProvider") {
                let name = name_of(&doc, doc.path(tsp, &["TSPInformation", "TSPName"]));
                let mut services = Vec::new();
                if let Some(svcs) = doc.kid(tsp, "TSPServices") {
                    for svc in doc.kids(svcs, "TSPService") {
                        let mut statuses = Vec::new();
                        if let Some(info) = doc.kid(svc, "ServiceInformation") {
                            statuses.push(service_status(&doc, info));
                        }
                        if let Some(h) = doc.kid(svc, "ServiceHistory") {
                            for inst in doc.kids(h, "ServiceHistoryInstance") {
                                statuses.push(service_status(&doc, inst));
                            }
                        }
                        services.push(Service { statuses });
                    }
                }
                tsl.providers.push(Provider { name, services });
            }
        }
        Ok(tsl)
    }
}

impl Service {
    /// The status period in force at `at` (the latest that started by then).
    pub fn at(&self, at: i64) -> Option<&ServiceStatus> {
        self.statuses.iter().filter(|s| s.start.is_some_and(|t| t <= at)).max_by_key(|s| s.start)
    }
}

/// Whether a service identity names `c` (the same certificate, the same key
/// and subject, or the same subject key identifier).
fn identifies(id: &Identity, c: &Cert<'_>) -> bool {
    match id {
        Identity::Cert(der) => {
            der.as_slice() == c.raw || Cert::parse(der).is_ok_and(|s| s.spki == c.spki && s.subject == c.subject)
        }
        Identity::Ski(k) => c.subject_key_id.is_some_and(|s| s == k.as_slice()),
    }
}

/// Granted statuses (eIDAS, and those that counted before July 2016).
fn granted(status: &str) -> bool {
    matches!(status, "granted" | "undersupervision" | "accredited" | "supervisionincessation")
}

/// Whether `crit` holds for `leaf`: Some(bool), or None when it cannot be
/// evaluated.
fn criteria_hold(crit: &Criteria, leaf: &Cert<'_>) -> Option<bool> {
    if crit.unsupported {
        return None;
    }
    let bit = |name: &str| -> bool {
        let n = match name {
            "digitalSignature" => 0,
            "nonRepudiation" | "contentCommitment" => 1,
            "keyEncipherment" => 2,
            "dataEncipherment" => 3,
            "keyAgreement" => 4,
            "keyCertSign" => 5,
            "crlSign" => 6,
            "encipherOnly" => 7,
            _ => return false,
        };
        leaf.key_usage.is_some_and(|b| b.first().is_some_and(|&v| v & (0x80 >> n) != 0))
    };
    let mut results: Vec<Option<bool>> = Vec::new();
    for ku in &crit.key_usage {
        results.push(Some(ku.iter().all(|(n, v)| bit(n) == *v)));
    }
    let pols = leaf.policies.clone().unwrap_or_default();
    for set in &crit.policy_sets {
        results.push(Some(set.iter().all(|p| pols.contains(p))));
    }
    for n in &crit.nested {
        results.push(criteria_hold(n, leaf));
    }
    if results.iter().any(|r| r.is_none()) {
        return None;
    }
    let r = results.into_iter().flatten();
    Some(match crit.assert.as_str() {
        "atLeastOne" => r.into_iter().any(|x| x),
        "none" => !r.into_iter().any(|x| x),
        _ => r.into_iter().all(|x| x),
    })
}

/// The EU trusted lists that were loaded, with what could not be.
#[derive(Debug, Clone, Default)]
pub struct TrustedLists {
    pub lists: Vec<Tsl>,
    /// Lists that were rejected, and why.
    pub problems: Vec<String>,
}

impl TrustedLists {
    /// Load the cache directory (see the module documentation): the LOTL
    /// verified with `lotl_signers`, each member list it points to verified
    /// with the certificates of its pointer, and the pinned lists. Lists
    /// past their next update (as of `now`) are not used.
    pub fn load_dir(dir: &Path, lotl_signers: &[Vec<u8>], now: i64) -> TrustedLists {
        let mut out = TrustedLists::default();
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        match read("lotl.xml").and_then(|b| Tsl::parse(&b, ListTrust::Signers(lotl_signers)).map_err(|e| format!("lotl.xml: {e}"))) {
            Ok(lotl) => {
                for p in lotl.pointers.iter().filter(|p| p.xml && valid_territory(&p.territory)) {
                    let name = format!("{}.xml", p.territory);
                    match read(&name) {
                        Ok(b) => match Tsl::parse(&b, ListTrust::Signers(&p.signers)) {
                            Ok(t) if t.territory != p.territory => out.problems.push(format!("{name}: the list is for {}", t.territory)),
                            Ok(t) => out.add(t, now, &name),
                            Err(e) => out.problems.push(format!("{name}: {e}")),
                        },
                        Err(e) => out.problems.push(e),
                    }
                }
                out.add(lotl, now, "lotl.xml");
            }
            Err(e) => out.problems.push(e),
        }
        if let Ok(pins) = std::fs::read_to_string(dir.join("pinned.txt")) {
            for line in pins.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                let Some((hash, name)) = line.split_once(char::is_whitespace) else { continue };
                let name = name.trim();
                let Some(h) = hex32(hash) else {
                    out.problems.push(format!("pinned.txt: bad hash for {name}"));
                    continue;
                };
                if name.contains(['/', '\\']) || name.contains("..") {
                    out.problems.push(format!("pinned.txt: {name} is not a file of the directory"));
                    continue;
                }
                match read(name).and_then(|b| Tsl::parse(&b, ListTrust::Sha256(h)).map_err(|e| format!("{name}: {e}"))) {
                    Ok(t) => out.add(t, now, name),
                    Err(e) => out.problems.push(e),
                }
            }
        }
        out
    }

    fn add(&mut self, t: Tsl, now: i64, name: &str) {
        if t.next_update.is_some_and(|n| n < now) {
            self.problems.push(format!("{name}: out of date (next update was due)"));
            return;
        }
        self.lists.push(t);
    }

    /// Download the LOTL from `lotl_url` and the member lists it points to
    /// into `dir` (only http(s) addresses; each list is verified when it is
    /// loaded, not here). Returns what was written.
    pub fn refresh(dir: &Path, lotl_url: &str, lotl_signers: &[Vec<u8>], fetch: &dyn Fetch) -> Result<Vec<String>, String> {
        let get = |url: &str| -> Result<Vec<u8>, String> {
            if !crate::policy::fetchable(url) {
                return Err(format!("not fetched (not http): {url}"));
            }
            fetch.fetch(&FetchRequest { url, body: None, content_type: None, max_len: MAX_XML, timeout: std::time::Duration::from_secs(60) })
        };
        let lotl = get(lotl_url)?;
        // Verified before its pointers are followed.
        let parsed = Tsl::parse(&lotl, ListTrust::Signers(lotl_signers))?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("lotl.xml"), &lotl).map_err(|e| e.to_string())?;
        let mut done = vec!["lotl.xml".to_owned()];
        for p in parsed.pointers.iter().filter(|p| p.xml && valid_territory(&p.territory)) {
            if let Ok(b) = get(&p.location) {
                if Tsl::parse(&b, ListTrust::Signers(&p.signers)).is_ok() {
                    let name = format!("{}.xml", p.territory);
                    std::fs::write(dir.join(&name), &b).map_err(|e| e.to_string())?;
                    done.push(name);
                }
            }
        }
        Ok(done)
    }

    /// What the lists say about `chain` (leaf first) at `at`: whether an
    /// issuer of the leaf is a CA/QC service granted then, and the leaf's
    /// qualification.
    pub fn confirm(&self, chain: &[Vec<u8>], at: i64) -> Option<TrustListConfirmation> {
        let leaf = Cert::parse(chain.first()?).ok()?;
        let issuers: Vec<Cert> = chain.iter().skip(1).filter_map(|c| Cert::parse(c).ok()).collect();
        let mut fallback = None;
        for tsl in &self.lists {
            for p in &tsl.providers {
                for svc in &p.services {
                    // The service must name one of the issuers in some period.
                    if !svc.statuses.iter().any(|s| s.service_type == SVC_CA_QC && s.identities.iter().any(|id| issuers.iter().any(|c| identifies(id, c)))) {
                        continue;
                    }
                    let mut conf = TrustListConfirmation {
                        granted: false,
                        qualified_esig: false,
                        qualified_eseal: false,
                        qscd: false,
                        provider: p.name.clone(),
                        service: svc.statuses.first().map(|s| s.name.clone()).unwrap_or_default(),
                        territory: tsl.territory.clone(),
                        list_issued: tsl.issued,
                        list_signature_verified: tsl.signature_verified,
                    };
                    let Some(st) = svc.at(at).filter(|s| s.service_type == SVC_CA_QC && s.identities.iter().any(|id| issuers.iter().any(|c| identifies(id, c)))) else {
                        fallback.get_or_insert(conf);
                        continue;
                    };
                    conf.service = st.name.clone();
                    conf.granted = granted(&st.status);
                    if conf.granted {
                        qualify(&mut conf, st, &leaf);
                        return Some(conf);
                    }
                    fallback.get_or_insert(conf);
                }
            }
        }
        fallback
    }

    /// The certificates of the CA/QC services granted at `at`, as trust
    /// anchors.
    pub fn anchors(&self, at: i64) -> Vec<Anchor> {
        let mut out: Vec<Anchor> = Vec::new();
        for s in self.lists.iter().flat_map(|t| &t.providers).flat_map(|p| &p.services) {
            let Some(st) = s.at(at).filter(|st| st.service_type == SVC_CA_QC && granted(&st.status)) else { continue };
            for id in &st.identities {
                if let Identity::Cert(c) = id {
                    if !out.iter().any(|a| &a.cert == c) {
                        out.push(Anchor { cert: c.clone(), source: TrustSource::EuTrustedList });
                    }
                }
            }
        }
        out
    }
}

/// Apply the service's qualifiers (TS 119 615): the certificate's own
/// claims, overridden by qualifiers whose criteria hold (a qualifier whose
/// criteria cannot be evaluated only counts when it takes something away).
fn qualify(conf: &mut TrustListConfirmation, st: &ServiceStatus, leaf: &Cert<'_>) {
    let mut qualified = leaf.qualified;
    let mut qscd = leaf.qscd;
    let mut esig = leaf.qc_types.is_empty() || leaf.qc_types.contains(&crate::QcType::ESign);
    let mut eseal = leaf.qc_types.contains(&crate::QcType::ESeal);
    for q in &st.qualifications {
        let holds = criteria_hold(&q.criteria, leaf);
        for name in &q.qualifiers {
            let positive = matches!(name.as_str(), "QCStatement" | "QCWithQSCD" | "QCForESig" | "QCForESeal" | "QCQSCDManagedOnBehalf");
            if holds == Some(false) || (holds.is_none() && positive) {
                continue;
            }
            match name.as_str() {
                "QCStatement" => qualified = true,
                "NotQualified" => qualified = false,
                "QCWithQSCD" | "QCQSCDManagedOnBehalf" => qscd = true,
                "QCNoQSCD" => qscd = false,
                "QCForESig" => (esig, eseal) = (true, false),
                "QCForESeal" => (esig, eseal) = (false, true),
                "QCForWSA" => (esig, eseal) = (false, false),
                _ => {}
            }
        }
    }
    // What the service issues qualified certificates for.
    let purposes: Vec<&str> = st.additional.iter().map(|s| s.as_str()).filter(|s| matches!(*s, "ForeSignatures" | "ForeSeals" | "ForWebSiteAuthentication")).collect();
    if !purposes.is_empty() {
        esig &= purposes.contains(&"ForeSignatures");
        eseal &= purposes.contains(&"ForeSeals");
    }
    conf.qualified_esig = qualified && esig;
    conf.qualified_eseal = qualified && eseal;
    conf.qscd = qualified && qscd;
}

fn valid_territory(t: &str) -> bool {
    (2..=3).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_uppercase())
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

// =================================================================== AATL

/// Trust anchors from a certificate bundle the user imported as the Adobe
/// Approved Trust List: PEM (any number of CERTIFICATE or PKCS7 blocks), a
/// DER certificate, or a DER PKCS #7 / CMS certificate bundle (.p7b, .p7c:
/// a SignedData whose certificates are taken; its signature, if any, is not
/// checked: the user's import is what makes them trusted). Only CA
/// certificates are kept.
pub fn aatl_anchors(file: &[u8]) -> Vec<Anchor> {
    let mut certs: Vec<Vec<u8>> = Vec::new();
    for item in crate::trust::pem_or_der(file) {
        if Cert::parse(&item).is_ok() {
            certs.push(item);
        } else {
            certs.extend(p7_certs(&item));
        }
    }
    let mut out: Vec<Anchor> = Vec::new();
    for c in certs {
        let Ok(p) = Cert::parse(&c) else { continue };
        if p.is_ca == Some(true) && !out.iter().any(|a| a.cert == c) {
            out.push(Anchor { cert: c, source: TrustSource::Aatl });
        }
    }
    out
}

/// The certificates of a (degenerate) PKCS #7 SignedData.
fn p7_certs(der: &[u8]) -> Vec<Vec<u8>> {
    let read = || -> Option<Vec<Vec<u8>>> {
        let ci = asn1::first(der).ok()?;
        let mut r = ci.reader();
        if r.next().ok()?.oid().ok()? != "1.2.840.113549.1.7.2" {
            return None;
        }
        let sd = asn1::first(r.expect(asn1::ctx(0)).ok()?.value).ok()?;
        let mut s = sd.reader();
        s.next().ok()?;
        s.next().ok()?;
        s.next().ok()?;
        let certs = s.optional(asn1::ctx(0)).ok()??;
        let mut out = Vec::new();
        let mut cr = certs.reader();
        while let Ok(c) = cr.next() {
            if c.tag == asn1::SEQUENCE {
                out.push(c.raw.to_vec());
            }
        }
        Some(out)
    };
    read().unwrap_or_default()
}

/// The certificates of a file the user chose (PEM with any number of
/// CERTIFICATE blocks, or one DER certificate), unchecked: e.g. LOTL
/// signing certificates to pin, or root certificates to trust.
pub fn certificates_from(file: &[u8]) -> Vec<Vec<u8>> {
    crate::trust::pem_or_der(file).into_iter().filter(|c| Cert::parse(c).is_ok()).collect()
}

/// The subject's short name of a certificate (for messages).
pub fn subject_name(der: &[u8]) -> String {
    Cert::parse(der).map(|c| x509::name_info(c.subject).display()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c14n_of(s: &str, exclusive: bool) -> String {
        let d = xml::parse(s.as_bytes()).unwrap();
        String::from_utf8(canonicalize(&d, d.root, &C14nMode { exclusive, ..Default::default() }, None, true)).unwrap()
    }

    #[test]
    fn canonical_xml_basics() {
        // Attribute order, empty elements, escapes, line ends, white space in attributes.
        let s = "<?xml version=\"1.0\"?>\r\n<!-- c -->\n<a xmlns=\"urn:x\" b='1' a=\"x&#9;y\nz\"><e/><t>&lt;&amp;&gt;\"'\r\n</t></a>\n<?pi data?>";
        assert_eq!(c14n_of(s, false), "<a xmlns=\"urn:x\" a=\"x&#x9;y z\" b=\"1\"><e></e><t>&lt;&amp;&gt;\"'\n</t></a>\n<?pi data?>");
        // Superfluous namespace declarations are dropped; exclusive keeps only used ones.
        let s = r#"<p:r xmlns:p="urn:p" xmlns:q="urn:q"><p:k xmlns:p="urn:p" q:at="v"/></p:r>"#;
        assert_eq!(c14n_of(s, false), r#"<p:r xmlns:p="urn:p" xmlns:q="urn:q"><p:k q:at="v"></p:k></p:r>"#);
        let d = xml::parse(s.as_bytes()).unwrap();
        let k = d.children(d.root).next().unwrap();
        let exc = String::from_utf8(canonicalize(&d, k, &C14nMode { exclusive: true, ..Default::default() }, None, false)).unwrap();
        assert_eq!(exc, r#"<p:k xmlns:p="urn:p" xmlns:q="urn:q" q:at="v"></p:k>"#);
        let inc = String::from_utf8(canonicalize(&d, k, &C14nMode::default(), None, false)).unwrap();
        assert_eq!(inc, r#"<p:k xmlns:p="urn:p" xmlns:q="urn:q" q:at="v"></p:k>"#);
        // xmlns="" undoes a default namespace.
        assert_eq!(c14n_of(r#"<a xmlns="urn:a"><b xmlns=""/></a>"#, false), r#"<a xmlns="urn:a"><b xmlns=""></b></a>"#);
        assert_eq!(c14n_of(r#"<a><b xmlns=""/></a>"#, false), "<a><b></b></a>");
        // Attributes sorted by namespace URI, then local name; unqualified first.
        assert_eq!(c14n_of(r#"<a xmlns:z="urn:a" xmlns:y="urn:b" y:c="1" z:d="2" e="3"/>"#, false), r#"<a xmlns:y="urn:b" xmlns:z="urn:a" e="3" z:d="2" y:c="1"></a>"#);
    }

    #[test]
    fn hostile_xml_is_rejected() {
        assert!(xml::parse(b"<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>").is_err());
        assert!(xml::parse(b"<a>&x;</a>").is_err());
        assert!(xml::parse(b"<a><b></a>").is_err());
        assert!(xml::parse(b"<p:a/>").is_err(), "undeclared prefix");
        assert!(xml::parse(b"<a x='1' x='2'/>").is_err());
        assert!(xml::parse(b"<a/><b/>").is_err());
        let deep = "<a>".repeat(1000) + &"</a>".repeat(1000);
        assert!(xml::parse(deep.as_bytes()).is_err());
    }

    #[test]
    fn dates() {
        assert_eq!(date_time("2026-11-21T10:00:00Z"), Some(1_795_255_200));
        assert_eq!(date_time("2026-11-21T11:00:00.5+01:00"), Some(1_795_255_200));
        assert_eq!(date_time("2026-11-21"), None);
    }
}
