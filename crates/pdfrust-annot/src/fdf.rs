//! FDF (ISO 32000 12.7.8): form data and annotations in PDF syntax.
//! Written with the object writer of `obj.rs`; read with a small parser of
//! its own (an FDF file has no reliable cross-reference table), with strict
//! limits on size, nesting and object count.

use std::collections::HashMap;

use crate::exchange::{name_tree, popup_dict, xannot_dict, xannot_from_dict, ExportOptions, FieldData, ImportReport, NameTree, XAnnot};
use crate::obj::{decode_text, write_indirect, write_obj, Dict, Id, Obj};
use crate::session::EditSession;

pub const MAX_FDF: usize = 64 << 20;
const MAX_DEPTH: u32 = 64;
const MAX_OBJECTS: usize = 500_000;
const MAX_ITEMS: usize = 10_000_000;
const MAX_FIELDS: usize = 100_000;

/// The contents of an FDF file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FdfData {
    pub fields: Vec<FieldData>,
    pub annotations: Vec<XAnnot>,
    /// The document the data belongs to (`/F`).
    pub file: Option<String>,
}

// ------------------------------------------------------------- writing

fn field_obj(n: &NameTree<'_>) -> Obj {
    let mut d = Dict::new().with("T", Obj::text(&n.partial));
    if let Some(v) = n.value {
        let val = match (v.state, v.values.len()) {
            (true, _) => Obj::Name(v.values.first().map(|s| s.as_bytes().to_vec()).unwrap_or_else(|| b"Off".to_vec())),
            (false, 0) => Obj::text(""),
            (false, 1) => Obj::text(&v.values[0]),
            (false, _) => Obj::Array(v.values.iter().map(|s| Obj::text(s)).collect()),
        };
        d.set("V", val);
    }
    if !n.kids.is_empty() {
        d.set("Kids", Obj::Array(n.kids.iter().map(field_obj).collect()));
    }
    Obj::Dict(d)
}

/// The FDF file of `data`.
pub fn write(data: &FdfData) -> Vec<u8> {
    let mut out = b"%FDF-1.2\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut fdf = Dict::new();
    if let Some(f) = &data.file {
        fdf.set("F", Obj::text(f));
    }
    if !data.fields.is_empty() {
        fdf.set("Fields", Obj::Array(name_tree(&data.fields).iter().map(field_obj).collect()));
    }
    let mut objects: Vec<(Id, Obj)> = Vec::new();
    let mut next = 2u32;
    let mut ids: HashMap<&str, Id> = HashMap::new();
    for a in &data.annotations {
        ids.insert(a.name.as_str(), (next, 0));
        next += 1;
    }
    let mut refs = Vec::new();
    for a in &data.annotations {
        let id = ids[a.name.as_str()];
        let mut d = xannot_dict(a);
        d.set("Page", Obj::Int(a.page as i64));
        if let Some(p) = &a.popup {
            let pid = (next, 0);
            next += 1;
            let mut pd = popup_dict(p, Obj::reference(id));
            pd.set("Page", Obj::Int(a.page as i64));
            d.set("Popup", Obj::reference(pid));
            objects.push((pid, Obj::Dict(pd)));
            refs.push(Obj::reference(pid));
        }
        if let Some(irt) = a.in_reply_to.as_deref().and_then(|n| ids.get(n)) {
            d.set("IRT", Obj::reference(*irt));
        }
        objects.push((id, Obj::Dict(d)));
        refs.push(Obj::reference(id));
    }
    if !refs.is_empty() {
        fdf.set("Annots", Obj::Array(refs));
    }
    let catalog = Dict::new().with("FDF", Obj::Dict(fdf));
    write_indirect(&mut out, (1, 0), &Obj::Dict(catalog));
    objects.sort_by_key(|(id, _)| id.0);
    for (id, o) in &objects {
        write_indirect(&mut out, *id, o);
    }
    out.extend_from_slice(b"trailer\n");
    write_obj(&mut out, &Obj::Dict(Dict::new().with("Root", Obj::Ref(1, 0))));
    out.extend_from_slice(b"\n%%EOF\n");
    out
}

// ------------------------------------------------------------- reading

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Obj(Obj),
    Kw(Vec<u8>),
    DictStart,
    DictEnd,
    ArrStart,
    ArrEnd,
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
    items: usize,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | 0)
}

fn is_delim(b: u8) -> bool {
    b"()<>[]{}/%".contains(&b)
}

impl Lexer<'_> {
    fn skip_ws(&mut self) {
        while self.i < self.s.len() {
            if is_ws(self.s[self.i]) {
                self.i += 1;
            } else if self.s[self.i] == b'%' {
                while self.i < self.s.len() && self.s[self.i] != b'\n' && self.s[self.i] != b'\r' {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    fn token(&mut self) -> Result<Option<Tok>, String> {
        self.skip_ws();
        let Some(&b) = self.s.get(self.i) else { return Ok(None) };
        self.items += 1;
        if self.items > MAX_ITEMS {
            return Err("the file has too many objects".into());
        }
        Ok(Some(match b {
            b'<' if self.s.get(self.i + 1) == Some(&b'<') => {
                self.i += 2;
                Tok::DictStart
            }
            b'>' if self.s.get(self.i + 1) == Some(&b'>') => {
                self.i += 2;
                Tok::DictEnd
            }
            b'[' => {
                self.i += 1;
                Tok::ArrStart
            }
            b']' => {
                self.i += 1;
                Tok::ArrEnd
            }
            b'(' => Tok::Obj(Obj::Str(self.literal()?)),
            b'<' => Tok::Obj(Obj::Str(self.hex()?)),
            b'/' => {
                self.i += 1;
                let mut n = Vec::new();
                while self.i < self.s.len() && !is_ws(self.s[self.i]) && !is_delim(self.s[self.i]) {
                    let c = self.s[self.i];
                    if c == b'#' && self.i + 2 < self.s.len() {
                        if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&self.s[self.i + 1..self.i + 3]).unwrap_or("x"), 16) {
                            n.push(v);
                            self.i += 3;
                            continue;
                        }
                    }
                    n.push(c);
                    self.i += 1;
                }
                Tok::Obj(Obj::Name(n))
            }
            _ => {
                let st = self.i;
                while self.i < self.s.len() && !is_ws(self.s[self.i]) && !is_delim(self.s[self.i]) {
                    self.i += 1;
                }
                if st == self.i {
                    // A stray delimiter (`)`, `}`, `>`): skip it.
                    self.i += 1;
                    return Ok(Some(Tok::Kw(vec![b])));
                }
                let w = &self.s[st..self.i];
                match w {
                    b"true" => Tok::Obj(Obj::Bool(true)),
                    b"false" => Tok::Obj(Obj::Bool(false)),
                    b"null" => Tok::Obj(Obj::Null),
                    _ => {
                        let t = std::str::from_utf8(w).unwrap_or("");
                        if let Ok(i) = t.parse::<i64>() {
                            Tok::Obj(Obj::Int(i))
                        } else if let Ok(r) = t.parse::<f64>() {
                            Tok::Obj(Obj::num(r))
                        } else {
                            Tok::Kw(w.to_vec())
                        }
                    }
                }
            }
        }))
    }

    fn literal(&mut self) -> Result<Vec<u8>, String> {
        self.i += 1;
        let mut out = Vec::new();
        let mut depth = 1;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            self.i += 1;
            match c {
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else { break };
                    self.i += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if self.s.get(self.i) == Some(&b'\n') {
                                self.i += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.s.get(self.i) {
                                    Some(&d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.i += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(out);
                    }
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        Err("a string is not closed".into())
    }

    fn hex(&mut self) -> Result<Vec<u8>, String> {
        self.i += 1;
        let mut digits = Vec::new();
        while self.i < self.s.len() && self.s[self.i] != b'>' {
            let c = self.s[self.i];
            if c.is_ascii_hexdigit() {
                digits.push(c);
            } else if !is_ws(c) {
                return Err("bad hex string".into());
            }
            self.i += 1;
        }
        if self.i >= self.s.len() {
            return Err("a hex string is not closed".into());
        }
        self.i += 1;
        if digits.len() % 2 == 1 {
            digits.push(b'0');
        }
        Ok(digits.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap_or("00"), 16).unwrap_or(0)).collect())
    }

    /// A value starting with `first`.
    fn value(&mut self, first: Tok, depth: u32) -> Result<Obj, String> {
        if depth > MAX_DEPTH {
            return Err("objects are nested too deeply".into());
        }
        match first {
            Tok::Obj(Obj::Int(n)) => {
                // `n g R`?
                let save = (self.i, self.items);
                if let Ok(Some(Tok::Obj(Obj::Int(g)))) = self.token() {
                    if let Ok(Some(Tok::Kw(k))) = self.token() {
                        if k == b"R" && n >= 0 && n <= u32::MAX as i64 && (0..=65535).contains(&g) {
                            return Ok(Obj::Ref(n as u32, g as i32));
                        }
                    }
                }
                (self.i, self.items) = save;
                Ok(Obj::Int(n))
            }
            Tok::Obj(o) => Ok(o),
            Tok::ArrStart => {
                let mut a = Vec::new();
                loop {
                    match self.token()? {
                        None => return Err("an array is not closed".into()),
                        Some(Tok::ArrEnd) => return Ok(Obj::Array(a)),
                        Some(t) => a.push(self.value(t, depth + 1)?),
                    }
                }
            }
            Tok::DictStart => {
                let mut d = Dict::new();
                loop {
                    match self.token()? {
                        None => return Err("a dictionary is not closed".into()),
                        Some(Tok::DictEnd) => break,
                        Some(Tok::Obj(Obj::Name(k))) => {
                            let t = self.token()?.ok_or("a dictionary is not closed")?;
                            if t == Tok::DictEnd {
                                break;
                            }
                            let v = self.value(t, depth + 1)?;
                            d.0.push((k, v));
                        }
                        Some(_) => return Err("a dictionary key is not a name".into()),
                    }
                }
                // A stream?
                let save = (self.i, self.items);
                if let Ok(Some(Tok::Kw(k))) = self.token() {
                    if k == b"stream" {
                        if self.s.get(self.i) == Some(&b'\r') {
                            self.i += 1;
                        }
                        if self.s.get(self.i) == Some(&b'\n') {
                            self.i += 1;
                        }
                        let st = self.i;
                        let len = match d.get("Length") {
                            Some(Obj::Int(n)) if *n >= 0 && st + (*n as usize) <= self.s.len() => Some(*n as usize),
                            _ => None,
                        };
                        let end = match len {
                            Some(n) if self.s[st + n..].starts_with(b"endstream") || self.s[st + n..].trim_ascii_start().starts_with(b"endstream") => st + n,
                            _ => find(&self.s[st..], b"endstream").map(|k| st + k).ok_or("a stream is not closed")?,
                        };
                        let mut data = self.s[st..end].to_vec();
                        if len.is_none() {
                            while data.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                                data.pop();
                            }
                        }
                        self.i = end;
                        let _ = self.token();
                        return Ok(Obj::Stream(d, data));
                    }
                }
                (self.i, self.items) = save;
                Ok(Obj::Dict(d))
            }
            Tok::DictEnd | Tok::ArrEnd | Tok::Kw(_) => Err("unexpected token".into()),
        }
    }
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// The objects of an FDF file and its trailer's `/Root`.
struct Parsed {
    objects: HashMap<u32, Obj>,
    root: Option<Obj>,
}

fn parse_objects(bytes: &[u8]) -> Result<Parsed, String> {
    if bytes.len() > MAX_FDF {
        return Err("the file is too large".into());
    }
    let start = find(&bytes[..bytes.len().min(1024)], b"%FDF-").ok_or("this is not an FDF file")?;
    let mut lx = Lexer { s: bytes, i: start, items: 0 };
    let mut objects = HashMap::new();
    let mut root = None;
    let mut window: Vec<Tok> = Vec::new();
    loop {
        let t = match lx.token() {
            Ok(Some(t)) => t,
            Ok(None) => break,
            Err(e) if e.contains("too many") => return Err(e),
            Err(_) => {
                lx.i += 1;
                continue;
            }
        };
        match &t {
            Tok::Kw(k) if k == b"obj" => {
                let n = window.len();
                if n >= 2 {
                    if let (Tok::Obj(Obj::Int(num)), Tok::Obj(Obj::Int(_))) = (&window[n - 2], &window[n - 1]) {
                        let num = *num;
                        let first = lx.token()?.ok_or("an object is not complete")?;
                        let v = lx.value(first, 0)?;
                        if num >= 0 && num <= u32::MAX as i64 {
                            objects.insert(num as u32, v);
                        }
                        if objects.len() > MAX_OBJECTS {
                            return Err("the file has too many objects".into());
                        }
                    }
                }
                window.clear();
            }
            Tok::Kw(k) if k == b"trailer" => {
                if let Some(first) = lx.token()? {
                    if let Ok(Obj::Dict(d)) = lx.value(first, 0) {
                        if let Some(r) = d.get("Root") {
                            root = Some(r.clone());
                        }
                    }
                }
                window.clear();
            }
            Tok::DictStart | Tok::ArrStart => {
                // A value outside an object: read past it.
                let _ = lx.value(t, 0);
                window.clear();
            }
            _ => {
                window.push(t);
                if window.len() > 2 {
                    window.remove(0);
                }
            }
        }
    }
    // Without a trailer: the first object with /FDF.
    if root.is_none() {
        let mut keys: Vec<&u32> = objects.keys().collect();
        keys.sort();
        root = keys.into_iter().find(|k| matches!(&objects[k], Obj::Dict(d) if d.get("FDF").is_some())).map(|k| Obj::Ref(*k, 0));
    }
    Ok(Parsed { objects, root })
}

impl Parsed {
    fn resolve(&self, o: &Obj) -> Option<Obj> {
        let mut cur = o.clone();
        for _ in 0..16 {
            match cur {
                Obj::Ref(n, _) => cur = self.objects.get(&n)?.clone(),
                other => return Some(other),
            }
        }
        None
    }
}

fn fdf_text(o: &Obj) -> Option<String> {
    match o {
        Obj::Str(s) => Some(decode_text(s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

fn walk_fields(p: &Parsed, o: &Obj, prefix: &str, depth: u32, out: &mut Vec<FieldData>) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("fields are nested too deeply".into());
    }
    if out.len() > MAX_FIELDS {
        return Err("the file has too many fields".into());
    }
    let Some(Obj::Dict(d)) = p.resolve(o) else { return Ok(()) };
    let partial = d.get("T").and_then(|t| p.resolve(t)).and_then(|t| fdf_text(&t));
    let name = match (&partial, prefix.is_empty()) {
        (Some(t), true) => t.clone(),
        (Some(t), false) => format!("{prefix}.{t}"),
        (None, _) => prefix.to_owned(),
    };
    if let Some(v) = d.get("V").and_then(|v| p.resolve(v)) {
        let (values, state) = match &v {
            Obj::Name(n) => (vec![String::from_utf8_lossy(n).into_owned()], true),
            Obj::Str(s) => (if s.is_empty() { Vec::new() } else { vec![decode_text(s)] }, false),
            Obj::Array(a) => (a.iter().filter_map(|x| p.resolve(x)).filter_map(|x| fdf_text(&x)).collect(), false),
            Obj::Stream(_, data) => (vec![decode_text(data)], false),
            Obj::Int(_) | Obj::Real(_) => (vec![crate::script::js_number(v.as_f64().unwrap_or(0.0))], false),
            _ => (Vec::new(), false),
        };
        if !name.is_empty() {
            out.push(FieldData { name: name.clone(), values, state });
        }
    }
    if let Some(Obj::Array(kids)) = d.get("Kids").and_then(|k| p.resolve(k)) {
        for k in &kids {
            walk_fields(p, k, &name, depth + 1, out)?;
        }
    }
    Ok(())
}

/// Read an FDF file.
pub fn parse(bytes: &[u8]) -> Result<FdfData, String> {
    let p = parse_objects(bytes)?;
    let root = p.root.as_ref().and_then(|r| p.resolve(r)).ok_or("the FDF file has no catalog")?;
    let Obj::Dict(cat) = root else { return Err("the FDF catalog is not a dictionary".into()) };
    let Some(Obj::Dict(fdf)) = cat.get("FDF").and_then(|f| p.resolve(f)) else { return Err("the FDF file has no /FDF dictionary".into()) };
    let mut out = FdfData::default();
    out.file = match fdf.get("F").and_then(|f| p.resolve(f)) {
        Some(Obj::Str(s)) => Some(decode_text(&s)),
        Some(Obj::Dict(fs)) => fs.get("UF").or(fs.get("F")).and_then(|f| p.resolve(f)).and_then(|f| fdf_text(&f)),
        _ => None,
    };
    if let Some(Obj::Array(fields)) = fdf.get("Fields").and_then(|f| p.resolve(f)) {
        for f in &fields {
            walk_fields(&p, f, "", 0, &mut out.fields)?;
        }
    }
    if let Some(Obj::Array(annots)) = fdf.get("Annots").and_then(|a| p.resolve(a)) {
        let resolve = |o: &Obj| p.resolve(o);
        let nm_of = |o: &Obj| -> Option<String> {
            let id = o.as_ref_id();
            match p.resolve(o)? {
                Obj::Dict(d) => match d.get("NM").and_then(|v| p.resolve(v)) {
                    Some(Obj::Str(s)) if !s.is_empty() => Some(decode_text(&s)),
                    _ => id.map(|id| format!("fdf-obj-{}", id.0)),
                },
                _ => None,
            }
        };
        for a in annots.iter().take(MAX_FIELDS) {
            let Some(Obj::Dict(d)) = p.resolve(a) else { continue };
            let page = d.get("Page").and_then(|x| p.resolve(x)).and_then(|x| x.as_f64()).unwrap_or(0.0);
            let page = if page.is_finite() && page >= 0.0 { page as usize } else { usize::MAX };
            let fallback = a.as_ref_id().map(|id| format!("fdf-obj-{}", id.0)).unwrap_or_default();
            if let Some(x) = xannot_from_dict(&d, page, &resolve, &nm_of, fallback) {
                out.annotations.push(x);
            }
        }
    }
    Ok(out)
}

impl EditSession {
    /// The form data and annotations as an FDF file.
    pub fn export_fdf(&mut self, opts: &ExportOptions) -> Vec<u8> {
        let data = FdfData {
            fields: if opts.fields { self.export_field_data(opts) } else { Vec::new() },
            annotations: if opts.annotations { self.export_annotations(opts) } else { Vec::new() },
            file: opts.file_name.clone(),
        };
        write(&data)
    }

    /// Import an FDF file: its field values and annotations.
    pub fn import_fdf(&mut self, bytes: &[u8]) -> Result<ImportReport, String> {
        let data = parse(bytes)?;
        Ok(self.import_data(&data.fields, &data.annotations))
    }

    /// Import field values and annotations (one report).
    pub(crate) fn import_data(&mut self, fields: &[FieldData], annots: &[XAnnot]) -> ImportReport {
        let mut rep = if fields.is_empty() { ImportReport::default() } else { self.import_field_data(fields) };
        if !annots.is_empty() {
            let a = self.import_annotations(annots);
            rep.annotations_added = a.annotations_added;
            rep.annotations_replaced = a.annotations_replaced;
            rep.annotations_skipped = a.annotations_skipped;
        }
        rep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_fields() {
        let data = FdfData {
            fields: vec![
                FieldData { name: "osoba.ime".into(), values: vec!["Đurđa Čolić".into()], state: false },
                FieldData { name: "osoba.grad".into(), values: vec!["Šibenik".into()], state: false },
                FieldData { name: "pristanak".into(), values: vec!["Yes".into()], state: true },
                FieldData { name: "jezici".into(), values: vec!["hr".into(), "en".into()], state: false },
            ],
            annotations: Vec::new(),
            file: Some("obrazac.pdf".into()),
        };
        let bytes = write(&data);
        let back = parse(&bytes).unwrap();
        assert_eq!(back.file.as_deref(), Some("obrazac.pdf"));
        let mut a = back.fields.clone();
        a.sort_by(|x, y| x.name.cmp(&y.name));
        let mut b = data.fields.clone();
        b.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(a, b);
    }

    #[test]
    fn reads_acrobat_style_fdf_and_refuses_junk() {
        let src = b"%FDF-1.2\n%\xe2\xe3\xcf\xd3\n1 0 obj\n<</FDF<</Fields[<</T(a)/Kids[<</T(b)/V(x\\(y\\))>>]>><</T(n)/V 5>>]/ID[<00><01>]>>/Type/Catalog>>\nendobj\ntrailer\n<</Root 1 0 R>>\n%%EOF\n";
        let d = parse(src).unwrap();
        assert_eq!(d.fields[0], FieldData { name: "a.b".into(), values: vec!["x(y)".into()], state: false });
        assert_eq!(d.fields[1].values, vec!["5".to_string()]);
        assert!(parse(b"%PDF-1.7 nothing").is_err());
        let deep = format!("%FDF-1.2\n1 0 obj\n<</FDF<</Fields{}>>>>\nendobj\ntrailer<</Root 1 0 R>>", "[".repeat(500));
        assert!(parse(deep.as_bytes()).is_err());
    }
}
