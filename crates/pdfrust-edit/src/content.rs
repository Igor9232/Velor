//! Content streams as a list of operations that can be changed and written
//! back: a tokenizer that keeps every operand (numbers, strings, names,
//! arrays, dictionaries) and inline images (`BI` .. `ID` data `EI`), and a
//! writer for the result.
//!
//! Parsing is strict about structure: when the data stops making sense (an
//! unterminated string or array, an inline image without its end) the
//! operations read so far are returned with the offset of the problem, so
//! that a caller that must not keep what it did not understand (redaction)
//! can drop the rest.

use crate::redact::model::{Dict, Obj, write_obj, write_string, real};

/// One operator with its operands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Op {
    pub operands: Vec<Obj>,
    pub op: Vec<u8>,
    /// For `BI`: the image dictionary (as written, abbreviations included)
    /// and its data.
    pub inline: Option<Box<InlineImage>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InlineImage {
    pub dict: Dict,
    pub data: Vec<u8>,
}

impl Op {
    pub fn new(op: &[u8], operands: Vec<Obj>) -> Op {
        Op { operands, op: op.to_vec(), inline: None }
    }

    pub fn is(&self, op: &[u8]) -> bool {
        self.op == op
    }

    pub fn num(&self, i: usize) -> f64 {
        self.operands.get(i).and_then(Obj::as_f64).unwrap_or(0.0)
    }

    /// The last operand as a name.
    pub fn last_name(&self) -> Option<&[u8]> {
        self.operands.last().and_then(Obj::as_name)
    }
}

/// The result of [`parse`].
pub(crate) struct Parsed {
    pub ops: Vec<Op>,
    /// Where the data could not be read any further (`None`: all of it was
    /// read). Operands left over at the end without an operator count as
    /// unreadable too.
    pub error: Option<usize>,
}

/// Read a content stream.
pub(crate) fn parse(data: &[u8]) -> Parsed {
    let mut l = Lexer { d: data, i: 0 };
    let mut ops = Vec::new();
    let mut operands: Vec<Obj> = Vec::new();
    loop {
        l.skip_ws();
        if l.i >= data.len() {
            break;
        }
        let start = l.i;
        match l.value_or_op() {
            Some(Tok::Value(v)) => {
                operands.push(v);
                if operands.len() > 4096 {
                    return Parsed { ops, error: Some(start) };
                }
            }
            Some(Tok::Op(op)) => {
                if op == b"BI" {
                    match l.inline_image() {
                        Some(img) => {
                            ops.push(Op { operands: Vec::new(), op: op.to_vec(), inline: Some(Box::new(img)) });
                            operands.clear();
                        }
                        None => return Parsed { ops, error: Some(start) },
                    }
                } else {
                    ops.push(Op { operands: std::mem::take(&mut operands), op: op.to_vec(), inline: None });
                }
            }
            None => return Parsed { ops, error: Some(start) },
        }
    }
    let error = (!operands.is_empty()).then_some(data.len());
    Parsed { ops, error }
}

/// [`parse`], with where each operation is in `data` (from its first
/// operand to the end of the operator; for `BI`, to the end of `EI`), so
/// that a caller can copy operations it does not change byte for byte.
/// (Content editing, `content_edit.rs`.)
pub(crate) fn parse_spans(data: &[u8]) -> (Parsed, Vec<(usize, usize)>) {
    let mut l = Lexer { d: data, i: 0 };
    let mut ops = Vec::new();
    let mut spans = Vec::new();
    let mut operands: Vec<Obj> = Vec::new();
    let mut first: Option<usize> = None;
    loop {
        l.skip_ws();
        if l.i >= data.len() {
            break;
        }
        let start = l.i;
        match l.value_or_op() {
            Some(Tok::Value(v)) => {
                operands.push(v);
                first.get_or_insert(start);
                if operands.len() > 4096 {
                    return (Parsed { ops, error: Some(start) }, spans);
                }
            }
            Some(Tok::Op(op)) => {
                let from = first.take().unwrap_or(start);
                if op == b"BI" {
                    match l.inline_image() {
                        Some(img) => {
                            ops.push(Op { operands: Vec::new(), op: op.to_vec(), inline: Some(Box::new(img)) });
                            operands.clear();
                        }
                        None => return (Parsed { ops, error: Some(start) }, spans),
                    }
                } else {
                    ops.push(Op { operands: std::mem::take(&mut operands), op: op.to_vec(), inline: None });
                }
                spans.push((from, l.i));
            }
            None => return (Parsed { ops, error: Some(start) }, spans),
        }
    }
    let error = (!operands.is_empty()).then_some(data.len());
    (Parsed { ops, error }, spans)
}

/// Write operations as a content stream.
pub(crate) fn write(ops: &[Op], out: &mut Vec<u8>) {
    let none = |_: u32| None;
    for op in ops {
        if let Some(img) = &op.inline {
            out.extend_from_slice(b"BI");
            for (k, v) in &img.dict.0 {
                out.push(b' ');
                crate::writer::name(out, k);
                out.push(b' ');
                write_obj(out, v, &none);
            }
            out.extend_from_slice(b"\nID ");
            out.extend_from_slice(&img.data);
            out.extend_from_slice(b"\nEI\n");
            continue;
        }
        for v in &op.operands {
            write_operand(out, v);
            out.push(b' ');
        }
        out.extend_from_slice(&op.op);
        out.push(b'\n');
    }
}

fn write_operand(out: &mut Vec<u8>, v: &Obj) {
    match v {
        Obj::Real(r) => real(out, *r),
        Obj::Str(s) => write_string(out, s),
        _ => write_obj(out, v, &|_| None),
    }
}

enum Tok<'d> {
    Value(Obj),
    Op(&'d [u8]),
}

struct Lexer<'d> {
    d: &'d [u8],
    i: usize,
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0)
}

fn is_delim(c: u8) -> bool {
    matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn is_regular(c: u8) -> bool {
    !is_ws(c) && !is_delim(c)
}

impl<'d> Lexer<'d> {
    fn peek(&self) -> Option<u8> {
        self.d.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if is_ws(c) {
                self.i += 1;
            } else if c == b'%' {
                while let Some(c) = self.peek() {
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    fn value_or_op(&mut self) -> Option<Tok<'d>> {
        let c = self.peek()?;
        match c {
            b'/' | b'(' | b'[' => self.value(0).map(Tok::Value),
            b'<' => self.value(0).map(Tok::Value),
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.number().map(Tok::Value),
            c if is_regular(c) => {
                let s = self.i;
                while self.peek().is_some_and(is_regular) {
                    self.i += 1;
                }
                let word = &self.d[s..self.i];
                Some(match word {
                    b"true" => Tok::Value(Obj::Bool(true)),
                    b"false" => Tok::Value(Obj::Bool(false)),
                    b"null" => Tok::Value(Obj::Null),
                    w => Tok::Op(w),
                })
            }
            // `)`, `>`, `]`, `{`, `}` where an operand or operator belongs.
            _ => None,
        }
    }

    fn value(&mut self, depth: u32) -> Option<Obj> {
        if depth > 64 {
            return None;
        }
        self.skip_ws();
        let c = self.peek()?;
        match c {
            b'/' => Some(Obj::Name(self.name())),
            b'(' => self.literal().map(Obj::Str),
            b'<' if self.d.get(self.i + 1) == Some(&b'<') => {
                self.i += 2;
                let mut d = Dict::new();
                loop {
                    self.skip_ws();
                    match self.peek()? {
                        b'>' => {
                            if self.d.get(self.i + 1) != Some(&b'>') {
                                return None;
                            }
                            self.i += 2;
                            return Some(Obj::Dict(d));
                        }
                        b'/' => {
                            let k = self.name();
                            let v = self.value(depth + 1)?;
                            d.0.push((k, v));
                        }
                        _ => return None,
                    }
                }
            }
            b'<' => self.hex().map(Obj::Str),
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                loop {
                    self.skip_ws();
                    match self.peek()? {
                        b']' => {
                            self.i += 1;
                            return Some(Obj::Arr(a));
                        }
                        _ => a.push(self.value(depth + 1)?),
                    }
                }
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.number(),
            c if is_regular(c) => {
                let s = self.i;
                while self.peek().is_some_and(is_regular) {
                    self.i += 1;
                }
                match &self.d[s..self.i] {
                    b"true" => Some(Obj::Bool(true)),
                    b"false" => Some(Obj::Bool(false)),
                    b"null" => Some(Obj::Null),
                    // An operator inside an array or dictionary.
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn name(&mut self) -> Vec<u8> {
        self.i += 1;
        let mut out = Vec::new();
        while let Some(c) = self.peek().filter(|&c| is_regular(c)) {
            if c == b'#' {
                let h = |b: u8| (b as char).to_digit(16);
                if let (Some(a), Some(b)) =
                    (self.d.get(self.i + 1).and_then(|&b| h(b)), self.d.get(self.i + 2).and_then(|&b| h(b)))
                {
                    out.push((a * 16 + b) as u8);
                    self.i += 3;
                    continue;
                }
            }
            out.push(c);
            self.i += 1;
        }
        out
    }

    fn number(&mut self) -> Option<Obj> {
        let s = self.i;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.i += 1;
        }
        // Several signs ("--5") are read as one, as other readers do.
        while matches!(self.peek(), Some(b'+' | b'-')) {
            self.i += 1;
        }
        let mut dot = false;
        let mut digits = false;
        while let Some(c) = self.peek() {
            match c {
                b'0'..=b'9' => digits = true,
                b'.' if !dot => dot = true,
                _ => break,
            }
            self.i += 1;
        }
        // Garbage glued to the number ("12x") is not a number.
        if self.peek().is_some_and(|c| is_regular(c) && c != b'.') && !digits {
            return None;
        }
        let text: String = self.d[s..self.i].iter().map(|&b| b as char).filter(|c| *c != '+').collect();
        let neg = text.matches('-').count() % 2 == 1;
        let body = text.trim_start_matches('-');
        if !digits {
            return Some(Obj::Int(0));
        }
        if dot {
            let v: f64 = format!("0{body}").parse().ok()?;
            Some(Obj::Real(if neg { -v } else { v }))
        } else {
            let v: i64 = body.parse().unwrap_or(i64::MAX);
            Some(Obj::Int(if neg { -v } else { v }))
        }
    }

    fn literal(&mut self) -> Option<Vec<u8>> {
        self.i += 1;
        let mut out = Vec::new();
        let mut depth = 1;
        loop {
            let c = self.peek()?;
            self.i += 1;
            match c {
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(out);
                    }
                    out.push(c);
                }
                b'\\' => {
                    let e = self.peek()?;
                    self.i += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.i += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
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
                c => out.push(c),
            }
        }
    }

    fn hex(&mut self) -> Option<Vec<u8>> {
        self.i += 1;
        let mut out = Vec::new();
        let mut half: Option<u8> = None;
        loop {
            let c = self.peek()?;
            self.i += 1;
            if c == b'>' {
                if let Some(h) = half {
                    out.push(h << 4);
                }
                return Some(out);
            }
            if is_ws(c) {
                continue;
            }
            let v = (c as char).to_digit(16)? as u8;
            match half.take() {
                Some(h) => out.push((h << 4) | v),
                None => half = Some(v),
            }
        }
    }

    /// After `BI`: the dictionary up to `ID`, the data, and `EI`.
    fn inline_image(&mut self) -> Option<InlineImage> {
        let mut dict = Dict::new();
        loop {
            self.skip_ws();
            match self.peek()? {
                b'/' => {
                    let k = self.name();
                    let v = self.value(1)?;
                    dict.0.push((k, v));
                }
                _ => {
                    let s = self.i;
                    while self.peek().is_some_and(is_regular) {
                        self.i += 1;
                    }
                    if &self.d[s..self.i] != b"ID" {
                        return None;
                    }
                    break;
                }
            }
        }
        // One white-space character after ID.
        if self.peek().is_some_and(is_ws) {
            self.i += 1;
        }
        let start = self.i;
        let len = inline_length(&dict);
        if let Some(n) = len {
            let end = start.checked_add(n)?;
            if end <= self.d.len() {
                let mut j = end;
                while self.d.get(j).is_some_and(|&c| is_ws(c)) {
                    j += 1;
                }
                if self.d[j..].starts_with(b"EI") && self.d.get(j + 2).is_none_or(|&c| !is_regular(c)) {
                    let data = self.d[start..end].to_vec();
                    self.i = j + 2;
                    return Some(InlineImage { dict, data });
                }
            }
        }
        // Filtered data (or a length that does not fit): the first "EI"
        // with white space before it and a delimiter after it that is
        // followed by something that reads as content.
        let mut j = start;
        while j + 2 <= self.d.len() {
            if self.d[j] == b'E'
                && self.d[j + 1] == b'I'
                && j > start
                && is_ws(self.d[j - 1])
                && self.d.get(j + 2).is_none_or(|&c| !is_regular(c))
                && plausible_after(&self.d[j + 2..])
            {
                let mut end = j - 1;
                // The white space before EI is not data (one byte of it).
                if end > start && self.d[end - 1] == b'\r' && self.d[end] == b'\n' {
                    end -= 1;
                }
                let data = self.d[start..end].to_vec();
                self.i = j + 2;
                return Some(InlineImage { dict, data });
            }
            j += 1;
        }
        None
    }
}

/// Whether what follows a candidate `EI` looks like content (operators and
/// operands), so that "EI" inside compressed image data is not taken for
/// the end.
fn plausible_after(rest: &[u8]) -> bool {
    let head = &rest[..rest.len().min(64)];
    let mut l = Lexer { d: head, i: 0 };
    for _ in 0..4 {
        l.skip_ws();
        if l.i >= head.len() {
            return true;
        }
        let before = l.i;
        match l.value_or_op() {
            Some(Tok::Op(op)) => return op.len() <= 3 && op.iter().all(|c| c.is_ascii_alphabetic() || *c == b'*' || *c == b'\'' || *c == b'"'),
            Some(Tok::Value(_)) => {}
            None => return l.i == before && head.len() - before < 8,
        }
    }
    true
}

/// The data length of an unfiltered inline image, from its dictionary
/// (`None` when it is filtered or the size is unknown).
fn inline_length(d: &Dict) -> Option<usize> {
    if d.contains(b"F") || d.contains(b"Filter") {
        if let Some(l) = d.get(b"L").or_else(|| d.get(b"Length")).and_then(Obj::as_f64) {
            return Some(l as usize);
        }
        return None;
    }
    let get = |a: &[u8], b: &[u8]| d.get(a).or_else(|| d.get(b)).and_then(Obj::as_f64);
    let w = get(b"W", b"Width")? as usize;
    let h = get(b"H", b"Height")? as usize;
    let mask = matches!(d.get(b"IM").or_else(|| d.get(b"ImageMask")), Some(Obj::Bool(true)));
    let bpc = if mask { 1 } else { get(b"BPC", b"BitsPerComponent")? as usize };
    let comps = if mask {
        1
    } else {
        match d.get(b"CS").or_else(|| d.get(b"ColorSpace")) {
            Some(Obj::Name(n)) => match n.as_slice() {
                b"G" | b"DeviceGray" | b"CalGray" => 1,
                b"RGB" | b"DeviceRGB" | b"CalRGB" => 3,
                b"CMYK" | b"DeviceCMYK" => 4,
                _ => return None,
            },
            Some(Obj::Arr(a)) if matches!(a.first().and_then(Obj::as_name), Some(b"I" | b"Indexed")) => 1,
            _ => return None,
        }
    };
    w.checked_mul(comps)?.checked_mul(bpc)?.div_ceil(8).checked_mul(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_operands_and_operators() {
        let src = b"q 1 0 0 1 72.5 -3 cm /F1 12 Tf BT (a\\(b\\)c) Tj [(x) -120 <414243>] TJ ET /P <</MCID 3>> BDC EMC Q";
        let p = parse(src);
        assert!(p.error.is_none());
        let ops: Vec<&[u8]> = p.ops.iter().map(|o| o.op.as_slice()).collect();
        assert_eq!(ops, [&b"q"[..], b"cm", b"Tf", b"BT", b"Tj", b"TJ", b"ET", b"BDC", b"EMC", b"Q"]);
        assert_eq!(p.ops[4].operands[0], Obj::Str(b"a(b)c".to_vec()));
        assert_eq!(p.ops[5].operands[0], Obj::Arr(vec![Obj::Str(b"x".to_vec()), Obj::Int(-120), Obj::Str(b"ABC".to_vec())]));
        assert_eq!(p.ops[1].operands[4], Obj::Real(72.5));
        let mut out = Vec::new();
        write(&p.ops, &mut out);
        let again = parse(&out);
        assert_eq!(again.ops, p.ops);
    }

    #[test]
    fn inline_images_are_read_whole() {
        let mut src = b"q BI /W 2 /H 2 /CS /G /BPC 8 ID ".to_vec();
        src.extend_from_slice(&[b'E', b'I', 0, 255]);
        src.extend_from_slice(b"\nEI Q");
        let p = parse(&src);
        assert!(p.error.is_none(), "{:?}", p.error);
        assert_eq!(p.ops.len(), 3);
        assert_eq!(p.ops[1].inline.as_ref().unwrap().data, vec![b'E', b'I', 0, 255]);
        // Filtered: up to the EI that is followed by content.
        let src = b"BI /W 1 /H 1 /CS /G /BPC 8 /F /AHx ID 7F> EI 0 0 m";
        let p = parse(src);
        assert!(p.error.is_none());
        assert_eq!(p.ops[0].inline.as_ref().unwrap().data, b"7F>".to_vec());
        assert!(p.ops[1].is(b"m"));
    }

    #[test]
    fn broken_data_reports_where() {
        let p = parse(b"BT (open string Tj ET");
        assert_eq!(p.ops.len(), 1);
        assert_eq!(p.error, Some(3));
        let p = parse(b"1 2 3");
        assert!(p.error.is_some());
    }
}
