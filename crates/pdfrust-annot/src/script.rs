//! Form scripts without a JavaScript engine: the Acrobat-generated scripts
//! that cover nearly all real forms are recognized and executed natively.
//!
//! * `AFSimple_Calculate("SUM"|"AVG"|"PRD"|"MIN"|"MAX", fields)`;
//! * simplified field notation (`/** BVCALC a * b EVCALC **/`);
//! * `event.value = <expression>`, optionally after `var x = <expression>;`
//!   statements, where an expression has numbers, strings, `+ - * /`,
//!   parentheses, `this.getField("x").value`, `Number()`, `parseFloat()`,
//!   `AFMakeNumber()`, `Math.round/floor/ceil/abs/min/max` and
//!   `.toFixed(n)`;
//! * `AFNumber_Format/Keystroke`, `AFPercent_Format/Keystroke`,
//!   `AFDate_FormatEx/KeystrokeEx`, `AFDate_Format/Keystroke` (indexes),
//!   `AFTime_Format/Keystroke` (and `...Ex`), `AFSpecial_Format/Keystroke`
//!   (zip, zip + 4, phone, SSN), `AFSpecial_KeystrokeEx` (masks) and
//!   `AFRange_Validate`.
//!
//! Anything else is [`parse`]d to an error that says why: the caller
//! reports it as an unsupported script and leaves the field alone.

/// Input longer than this is not looked at.
const MAX_SCRIPT: usize = 64 * 1024;
const MAX_EXPR_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcOp {
    Sum,
    Avg,
    Product,
    Min,
    Max,
}

/// Number formatting (`AFNumber_Format(nDec, sepStyle, negStyle, currStyle,
/// strCurrency, bCurrencyPrepend)`).
#[derive(Debug, Clone, PartialEq)]
pub struct NumberStyle {
    pub decimals: u32,
    /// 0 `1,234.56`, 1 `1234.56`, 2 `1.234,56`, 3 `1234,56`, 4 `1'234.56`.
    pub sep: u32,
    /// 0 minus sign, 1 red, 2 parentheses, 3 red and parentheses.
    pub neg: u32,
    pub currency: String,
    pub prepend: bool,
}

/// A recognized script.
#[derive(Debug, Clone, PartialEq)]
pub enum Script {
    /// Nothing to do (an empty script).
    Empty,
    SimpleCalculate { op: CalcOp, fields: Vec<String> },
    /// `event.value = ...` (also simplified field notation).
    Calculate(Program),
    NumberFormat(NumberStyle),
    NumberKeystroke(NumberStyle),
    PercentFormat { decimals: u32, sep: u32 },
    PercentKeystroke { decimals: u32, sep: u32 },
    /// A date and/or time format (`AFDate_FormatEx`, `AFDate_Format`
    /// through its table, `AFTime_Format`, `AFTime_FormatEx`).
    DateFormat(String),
    DateKeystroke(String),
    /// 0 zip, 1 zip + 4, 2 phone, 3 social security number.
    SpecialFormat(u32),
    SpecialKeystroke(u32),
    /// `AFSpecial_KeystrokeEx(mask)`: `9` digit, `A` letter, `O` letter or
    /// digit, `X` any character, other characters literal.
    SpecialMask(String),
    RangeValidate { min: Option<f64>, max: Option<f64> },
}

/// `AFDate_Format(n)` / `AFDate_Keystroke(n)`.
pub const DATE_FORMATS: [&str; 14] = [
    "m/d",
    "m/d/yy",
    "mm/dd/yy",
    "mm/yy",
    "d-mmm",
    "d-mmm-yy",
    "dd-mmm-yy",
    "yy-mm-dd",
    "mmm-yy",
    "mmmm-yy",
    "mmm d, yyyy",
    "mmmm d, yyyy",
    "m/d/yy h:MM tt",
    "m/d/yy HH:MM",
];

/// `AFTime_Format(n)` / `AFTime_Keystroke(n)`.
pub const TIME_FORMATS: [&str; 4] = ["HH:MM", "h:MM tt", "HH:MM:ss", "h:MM:ss tt"];

// ------------------------------------------------------------ tokenizing

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    P(char),
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() || ch == '\u{feff}' {
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if ch == '"' || ch == '\'' {
            i += 1;
            let mut t = String::new();
            loop {
                let Some(&d) = c.get(i) else { return Err("unterminated string".into()) };
                i += 1;
                if d == ch {
                    break;
                }
                if d == '\\' {
                    let Some(&e) = c.get(i) else { return Err("unterminated string".into()) };
                    i += 1;
                    match e {
                        'n' => t.push('\n'),
                        'r' => t.push('\r'),
                        't' => t.push('\t'),
                        'u' | 'x' => {
                            let n = if e == 'u' { 4 } else { 2 };
                            let hex: String = c.get(i..i + n).map(|h| h.iter().collect()).unwrap_or_default();
                            let v = u32::from_str_radix(&hex, 16).map_err(|_| "bad escape in a string")?;
                            t.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                            i += n;
                        }
                        other => t.push(other),
                    }
                } else {
                    t.push(d);
                }
            }
            out.push(Tok::Str(t));
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let st = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            if i < c.len() && (c[i] == 'e' || c[i] == 'E') {
                i += 1;
                if i < c.len() && (c[i] == '+' || c[i] == '-') {
                    i += 1;
                }
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let t: String = c[st..i].iter().collect();
            out.push(Tok::Num(t.parse().map_err(|_| format!("bad number {t}"))?));
        } else if ch.is_alphabetic() || ch == '_' || ch == '$' {
            let st = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            out.push(Tok::Ident(c[st..i].iter().collect()));
        } else if "+-*/(),.;=[]".contains(ch) {
            out.push(Tok::P(ch));
            i += 1;
        } else {
            return Err(format!("'{ch}' is not supported"));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ expressions

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Number,
    ParseFloat,
    MakeNumber,
    Round,
    Floor,
    Ceil,
    Abs,
    Min,
    Max,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Num(f64),
    Str(String),
    /// `this.getField("name").value`.
    Field(String),
    /// `event.value`: the field's own value.
    EventValue,
    Var(String),
    Neg(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
    ToFixed(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `var x = e` or `x = e`.
    Let(String, Expr),
    /// `event.value = e`.
    Result(Expr),
}

/// A calculation: statements, the last of which sets `event.value`.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub stmts: Vec<Stmt>,
}

impl Program {
    /// The fields the calculation reads.
    pub fn fields(&self) -> Vec<String> {
        fn walk(e: &Expr, out: &mut Vec<String>) {
            match e {
                Expr::Field(f) => {
                    if !out.contains(f) {
                        out.push(f.clone());
                    }
                }
                Expr::Neg(a) => walk(a, out),
                Expr::Bin(_, a, b) | Expr::ToFixed(a, b) => {
                    walk(a, out);
                    walk(b, out);
                }
                Expr::Call(_, args) => args.iter().for_each(|a| walk(a, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for s in &self.stmts {
            match s {
                Stmt::Let(_, e) | Stmt::Result(e) => walk(e, &mut out),
            }
        }
        out
    }
}

struct P<'a> {
    t: &'a [Tok],
    i: usize,
    depth: usize,
    /// Simplified field notation: bare names are fields.
    sfn: bool,
}

impl P<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    fn is(&self, c: char) -> bool {
        self.peek() == Some(&Tok::P(c))
    }

    fn eat(&mut self, c: char) -> bool {
        if self.is(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(format!("'{c}' expected"))
        }
    }

    fn ident(&mut self) -> Option<String> {
        match self.peek() {
            Some(Tok::Ident(s)) => {
                let s = s.clone();
                self.i += 1;
                Some(s)
            }
            _ => None,
        }
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err("the expression is nested too deeply".into());
        }
        let mut a = self.term()?;
        loop {
            let op = if self.eat('+') {
                BinOp::Add
            } else if self.eat('-') {
                BinOp::Sub
            } else {
                break;
            };
            let b = self.term()?;
            a = Expr::Bin(op, Box::new(a), Box::new(b));
        }
        self.depth -= 1;
        Ok(a)
    }

    fn term(&mut self) -> Result<Expr, String> {
        let mut a = self.unary()?;
        loop {
            let op = if self.eat('*') {
                BinOp::Mul
            } else if self.eat('/') {
                BinOp::Div
            } else {
                break;
            };
            let b = self.unary()?;
            a = Expr::Bin(op, Box::new(a), Box::new(b));
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat('-') {
            self.depth += 1;
            if self.depth > MAX_EXPR_DEPTH {
                return Err("the expression is nested too deeply".into());
            }
            let e = self.unary()?;
            self.depth -= 1;
            return Ok(Expr::Neg(Box::new(e)));
        }
        if self.eat('+') {
            return self.unary();
        }
        let mut e = self.primary()?;
        // `.toFixed(n)` on anything.
        while self.is('.') {
            if self.t.get(self.i + 1) == Some(&Tok::Ident("toFixed".into())) {
                self.i += 2;
                self.expect('(')?;
                let n = if self.is(')') { Expr::Num(0.0) } else { self.expr()? };
                self.expect(')')?;
                e = Expr::ToFixed(Box::new(e), Box::new(n));
            } else {
                return Err("only .toFixed() is supported on a value".into());
            }
        }
        Ok(e)
    }

    fn args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect('(')?;
        let mut v = Vec::new();
        if self.eat(')') {
            return Ok(v);
        }
        loop {
            v.push(self.expr()?);
            if self.eat(')') {
                return Ok(v);
            }
            self.expect(',')?;
        }
    }

    /// `getField("x").value` after `this.` (or without it).
    fn get_field(&mut self) -> Result<Expr, String> {
        self.expect('(')?;
        let name = match self.peek() {
            Some(Tok::Str(s)) => s.clone(),
            _ => return Err("getField() takes a field name".into()),
        };
        self.i += 1;
        self.expect(')')?;
        self.expect('.')?;
        match self.ident().as_deref() {
            Some("value") => Ok(Expr::Field(name)),
            Some(other) => Err(format!("getField(...).{other} is not supported")),
            None => Err("getField(...).value expected".into()),
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(Expr::Num(n))
            }
            Some(Tok::Str(s)) => {
                self.i += 1;
                Ok(Expr::Str(s))
            }
            Some(Tok::P('(')) => {
                self.i += 1;
                let e = self.expr()?;
                self.expect(')')?;
                Ok(e)
            }
            Some(Tok::Ident(id)) => {
                self.i += 1;
                if self.sfn {
                    return Ok(Expr::Field(id));
                }
                match id.as_str() {
                    "this" => {
                        self.expect('.')?;
                        match self.ident().as_deref() {
                            Some("getField") => self.get_field(),
                            _ => Err("only this.getField() is supported".into()),
                        }
                    }
                    "getField" => self.get_field(),
                    "event" => {
                        self.expect('.')?;
                        match self.ident().as_deref() {
                            Some("value") => Ok(Expr::EventValue),
                            _ => Err("only event.value is supported".into()),
                        }
                    }
                    "Math" => {
                        self.expect('.')?;
                        let f = match self.ident().as_deref() {
                            Some("round") => Func::Round,
                            Some("floor") => Func::Floor,
                            Some("ceil") => Func::Ceil,
                            Some("abs") => Func::Abs,
                            Some("min") => Func::Min,
                            Some("max") => Func::Max,
                            Some(o) => return Err(format!("Math.{o} is not supported")),
                            None => return Err("Math.<function> expected".into()),
                        };
                        Ok(Expr::Call(f, self.args()?))
                    }
                    "Number" => Ok(Expr::Call(Func::Number, self.args()?)),
                    "parseFloat" => Ok(Expr::Call(Func::ParseFloat, self.args()?)),
                    "AFMakeNumber" => Ok(Expr::Call(Func::MakeNumber, self.args()?)),
                    _ if self.is('(') || self.is('.') => Err(format!("{id} is not supported")),
                    _ => Ok(Expr::Var(id)),
                }
            }
            Some(t) => Err(format!("unexpected {t:?}")),
            None => Err("unexpected end of the script".into()),
        }
    }
}

/// Simplified field notation: field names may have `\` escapes (`a\.b`).
fn sfn_tokens(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let st = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            let t: String = c[st..i].iter().collect();
            out.push(Tok::Num(t.parse().map_err(|_| format!("bad number {t}"))?));
        } else if "+-*/()".contains(ch) {
            out.push(Tok::P(ch));
            i += 1;
        } else {
            let mut name = String::new();
            while i < c.len() {
                let d = c[i];
                if d == '\\' && i + 1 < c.len() {
                    name.push(c[i + 1]);
                    i += 2;
                    continue;
                }
                if d.is_whitespace() || "+-*/()".contains(d) {
                    break;
                }
                name.push(d);
                i += 1;
            }
            out.push(Tok::Ident(name));
        }
    }
    Ok(out)
}

fn parse_program(tokens: &[Tok]) -> Result<Program, String> {
    let mut p = P { t: tokens, i: 0, depth: 0, sfn: false };
    let mut stmts = Vec::new();
    while p.peek().is_some() {
        if p.eat(';') {
            continue;
        }
        let save = p.i;
        let first = p.ident();
        match first.as_deref() {
            Some("var") | Some("let") | Some("const") => {
                let name = p.ident().ok_or("a variable name is expected")?;
                p.expect('=')?;
                let e = p.expr()?;
                stmts.push(Stmt::Let(name, e));
            }
            Some("event") if p.is('.') => {
                p.i += 1;
                if p.ident().as_deref() != Some("value") {
                    return Err("only event.value can be set".into());
                }
                p.expect('=')?;
                let e = p.expr()?;
                stmts.push(Stmt::Result(e));
            }
            Some(name) if p.is('=') => {
                p.i += 1;
                let name = name.to_owned();
                let e = p.expr()?;
                stmts.push(Stmt::Let(name, e));
            }
            Some(other) if matches!(other, "if" | "for" | "while" | "function" | "return" | "switch" | "try") => {
                return Err(format!("'{other}' statements are not supported"));
            }
            _ => {
                let _ = save;
                return Err("only assignments to variables and event.value are supported".into());
            }
        }
        if p.peek().is_some() && !p.eat(';') {
            return Err("';' expected".into());
        }
    }
    if !stmts.iter().any(|s| matches!(s, Stmt::Result(_))) {
        return Err("the script does not set event.value".into());
    }
    Ok(Program { stmts })
}

// ------------------------------------------------------------ AF* calls

#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Num(f64),
    Str(String),
    Bool(bool),
    List(Vec<String>),
}

fn call_args(p: &mut P<'_>) -> Result<Vec<Arg>, String> {
    p.expect('(')?;
    let mut out = Vec::new();
    if p.eat(')') {
        return Ok(out);
    }
    loop {
        let neg = p.eat('-');
        let a = match p.peek().cloned() {
            Some(Tok::Num(n)) => {
                p.i += 1;
                Arg::Num(if neg { -n } else { n })
            }
            Some(Tok::Str(s)) => {
                p.i += 1;
                Arg::Str(s)
            }
            Some(Tok::Ident(id)) if id == "true" || id == "false" => {
                p.i += 1;
                Arg::Bool(id == "true")
            }
            Some(Tok::Ident(id)) if id == "new" => {
                p.i += 1;
                if p.ident().as_deref() != Some("Array") {
                    return Err("new Array(...) expected".into());
                }
                Arg::List(str_list(p, ')')?)
            }
            Some(Tok::P('[')) => Arg::List(str_list(p, ']')?),
            _ => return Err("only literal arguments are supported".into()),
        };
        out.push(a);
        if p.eat(')') {
            return Ok(out);
        }
        p.expect(',')?;
    }
}

fn str_list(p: &mut P<'_>, close: char) -> Result<Vec<String>, String> {
    let open = if close == ')' { '(' } else { '[' };
    p.expect(open)?;
    let mut v = Vec::new();
    if p.eat(close) {
        return Ok(v);
    }
    loop {
        match p.peek().cloned() {
            Some(Tok::Str(s)) => {
                p.i += 1;
                v.push(s);
            }
            _ => return Err("a list of field names expected".into()),
        }
        if p.eat(close) {
            return Ok(v);
        }
        p.expect(',')?;
    }
}

fn num_arg(a: &[Arg], i: usize) -> Result<f64, String> {
    match a.get(i) {
        Some(Arg::Num(n)) => Ok(*n),
        Some(Arg::Bool(b)) => Ok(*b as u8 as f64),
        Some(Arg::Str(s)) => s.trim().parse().map_err(|_| format!("argument {} is not a number", i + 1)),
        _ => Err(format!("argument {} is missing", i + 1)),
    }
}

fn bool_arg(a: &[Arg], i: usize) -> bool {
    match a.get(i) {
        Some(Arg::Bool(b)) => *b,
        Some(Arg::Num(n)) => *n != 0.0,
        Some(Arg::Str(s)) => s == "true",
        _ => false,
    }
}

fn str_arg(a: &[Arg], i: usize) -> Result<String, String> {
    match a.get(i) {
        Some(Arg::Str(s)) => Ok(s.clone()),
        Some(Arg::Num(n)) => Ok(js_number(*n)),
        _ => Err(format!("argument {} is missing", i + 1)),
    }
}

/// `"a, b"` or `["a","b"]`: field names.
fn list_arg(a: &[Arg], i: usize) -> Result<Vec<String>, String> {
    match a.get(i) {
        Some(Arg::List(l)) => Ok(l.iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()),
        Some(Arg::Str(s)) => Ok(s.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()),
        _ => Err(format!("argument {} is not a list of fields", i + 1)),
    }
}

fn number_style(a: &[Arg]) -> Result<NumberStyle, String> {
    Ok(NumberStyle {
        decimals: num_arg(a, 0)?.clamp(0.0, 15.0) as u32,
        sep: num_arg(a, 1).unwrap_or(0.0).clamp(0.0, 4.0) as u32,
        neg: num_arg(a, 2).unwrap_or(0.0).clamp(0.0, 3.0) as u32,
        currency: str_arg(a, 4).unwrap_or_default(),
        prepend: bool_arg(a, 5),
    })
}

/// Recognize `src` (the JavaScript of one trigger). `Err` says why it is
/// not supported.
pub fn parse(src: &str) -> Result<Script, String> {
    if src.len() > MAX_SCRIPT {
        return Err("the script is too long".into());
    }
    // Simplified field notation is kept in a comment of the generated
    // script; it is the authoritative form.
    if let (Some(a), Some(b)) = (src.find("BVCALC"), src.find("EVCALC")) {
        if a + 6 <= b {
            let toks = sfn_tokens(&src[a + 6..b])?;
            if toks.is_empty() {
                return Ok(Script::Empty);
            }
            let mut p = P { t: &toks, i: 0, depth: 0, sfn: true };
            let e = p.expr()?;
            if p.peek().is_some() {
                return Err("unexpected text in the simplified field notation".into());
            }
            return Ok(Script::Calculate(Program { stmts: vec![Stmt::Result(e)] }));
        }
    }
    let toks = tokenize(src)?;
    let toks: Vec<Tok> = toks;
    if toks.iter().all(|t| *t == Tok::P(';')) {
        return Ok(Script::Empty);
    }
    if let Some(Tok::Ident(name)) = toks.first() {
        if name.starts_with("AF") && name != "AFMakeNumber" {
            let mut p = P { t: &toks, i: 1, depth: 0, sfn: false };
            let a = call_args(&mut p)?;
            while p.eat(';') {}
            if p.peek().is_some() {
                return Err("more than one statement".into());
            }
            return af_call(name, &a);
        }
    }
    parse_program(&toks).map(Script::Calculate)
}

fn af_call(name: &str, a: &[Arg]) -> Result<Script, String> {
    let idx = |i: usize, len: usize| -> Result<usize, String> {
        let n = num_arg(a, i)?;
        if n < 0.0 || n as usize >= len {
            return Err(format!("{name}: index {n} is out of range"));
        }
        Ok(n as usize)
    };
    Ok(match name {
        "AFSimple_Calculate" => {
            let op = match str_arg(a, 0)?.to_ascii_uppercase().as_str() {
                "SUM" => CalcOp::Sum,
                "AVG" => CalcOp::Avg,
                "PRD" => CalcOp::Product,
                "MIN" => CalcOp::Min,
                "MAX" => CalcOp::Max,
                o => return Err(format!("AFSimple_Calculate(\"{o}\") is not supported")),
            };
            Script::SimpleCalculate { op, fields: list_arg(a, 1)? }
        }
        "AFNumber_Format" => Script::NumberFormat(number_style(a)?),
        "AFNumber_Keystroke" => Script::NumberKeystroke(number_style(a)?),
        "AFPercent_Format" => Script::PercentFormat {
            decimals: num_arg(a, 0)?.clamp(0.0, 15.0) as u32,
            sep: num_arg(a, 1).unwrap_or(0.0).clamp(0.0, 4.0) as u32,
        },
        "AFPercent_Keystroke" => Script::PercentKeystroke {
            decimals: num_arg(a, 0)?.clamp(0.0, 15.0) as u32,
            sep: num_arg(a, 1).unwrap_or(0.0).clamp(0.0, 4.0) as u32,
        },
        "AFDate_FormatEx" => Script::DateFormat(str_arg(a, 0)?),
        "AFDate_KeystrokeEx" => Script::DateKeystroke(str_arg(a, 0)?),
        "AFDate_Format" => Script::DateFormat(DATE_FORMATS[idx(0, DATE_FORMATS.len())?].into()),
        "AFDate_Keystroke" => Script::DateKeystroke(DATE_FORMATS[idx(0, DATE_FORMATS.len())?].into()),
        "AFTime_Format" => Script::DateFormat(TIME_FORMATS[idx(0, TIME_FORMATS.len())?].into()),
        "AFTime_Keystroke" => Script::DateKeystroke(TIME_FORMATS[idx(0, TIME_FORMATS.len())?].into()),
        "AFTime_FormatEx" => Script::DateFormat(str_arg(a, 0)?),
        "AFTime_KeystrokeEx" => Script::DateKeystroke(str_arg(a, 0)?),
        "AFSpecial_Format" => Script::SpecialFormat(idx(0, 4)? as u32),
        "AFSpecial_Keystroke" => Script::SpecialKeystroke(idx(0, 4)? as u32),
        "AFSpecial_KeystrokeEx" => Script::SpecialMask(str_arg(a, 0)?),
        "AFRange_Validate" => Script::RangeValidate {
            min: bool_arg(a, 0).then(|| num_arg(a, 1)).transpose()?,
            max: bool_arg(a, 2).then(|| num_arg(a, 3)).transpose()?,
        },
        other => return Err(format!("{other}() is not supported")),
    })
}

// ------------------------------------------------------------ evaluation

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Num(f64),
    Str(String),
}

impl Value {
    pub fn to_num(&self) -> f64 {
        match self {
            Value::Num(n) => *n,
            Value::Str(s) => {
                let t = s.trim();
                if t.is_empty() {
                    0.0
                } else {
                    t.parse().unwrap_or(f64::NAN)
                }
            }
        }
    }

    /// The value as `event.value` would show it.
    pub fn to_text(&self) -> String {
        match self {
            Value::Num(n) => js_number(*n),
            Value::Str(s) => s.clone(),
        }
    }
}

/// A JavaScript number as text (`String(n)`), for the finite numbers forms
/// work with; NaN and infinities are `""` (nothing is shown).
pub fn js_number(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e21 {
        return format!("{}", n as i128);
    }
    format!("{n}")
}

/// What a field's value is to a script: a number when it looks like one
/// (as Acrobat's `field.value`), else the text.
pub fn field_value(raw: &str) -> Value {
    let t = raw.trim();
    if !t.is_empty() {
        if let Ok(n) = t.parse::<f64>() {
            if n.is_finite() && !t.ends_with('.') && t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
                return Value::Num(n);
            }
        }
    }
    Value::Str(raw.to_owned())
}

/// `AFMakeNumber`: a number from text, with `,` as a decimal point too;
/// `None` when it is not one.
pub fn make_number(s: &str) -> Option<f64> {
    let t: String = s.trim().replace(',', ".");
    if t.is_empty() {
        return None;
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(&t);
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_digit() || c == '.') || body.matches('.').count() > 1 || body == "." {
        return None;
    }
    t.parse().ok()
}

fn value_make_number(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => make_number(s),
    }
}

/// JavaScript's `toFixed`: rounding half away from zero on the decimal
/// value (as forms expect: `1.005` -> `1.01`).
pub fn to_fixed(n: f64, d: u32) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let d = d.min(20) as usize;
    let r = round_half_away(n, d as i32);
    let s = format!("{:.*}", d, r);
    if s.starts_with('-') && s[1..].chars().all(|c| c == '0' || c == '.') {
        return s[1..].to_owned();
    }
    s
}

fn round_half_away(n: f64, d: i32) -> f64 {
    let m = 10f64.powi(d);
    // A tiny nudge in the direction of the sign absorbs binary
    // representation error (1.005 is 1.00499999...).
    let x = n * m;
    (x.abs() * (1.0 + 1e-12)).round().copysign(x) / m
}

pub struct EvalError(pub String);

/// Run a calculation: `field(name)` gives a field's raw value (`None`:
/// there is no such field, which aborts the calculation as
/// `getField(...)` returning null would), `own` is the field's own value.
pub fn eval(p: &Program, field: &dyn Fn(&str) -> Option<String>, own: &str) -> Result<Value, EvalError> {
    let mut vars: Vec<(String, Value)> = Vec::new();
    let mut result = None;
    for s in &p.stmts {
        match s {
            Stmt::Let(n, e) => {
                let v = eval_expr(e, field, own, &vars)?;
                match vars.iter_mut().find(|(k, _)| k == n) {
                    Some(slot) => slot.1 = v,
                    None => vars.push((n.clone(), v)),
                }
            }
            Stmt::Result(e) => result = Some(eval_expr(e, field, own, &vars)?),
        }
    }
    result.ok_or_else(|| EvalError("event.value is not set".into()))
}

fn eval_expr(e: &Expr, field: &dyn Fn(&str) -> Option<String>, own: &str, vars: &[(String, Value)]) -> Result<Value, EvalError> {
    let ev = |x: &Expr| eval_expr(x, field, own, vars);
    Ok(match e {
        Expr::Num(n) => Value::Num(*n),
        Expr::Str(s) => Value::Str(s.clone()),
        Expr::Field(name) => field_value(&field(name).ok_or_else(|| EvalError(format!("there is no field \"{name}\"")))?),
        Expr::EventValue => field_value(own),
        Expr::Var(v) => vars.iter().find(|(k, _)| k == v).map(|(_, x)| x.clone()).ok_or_else(|| EvalError(format!("{v} is not defined")))?,
        Expr::Neg(a) => Value::Num(-ev(a)?.to_num()),
        Expr::Bin(op, a, b) => {
            let (a, b) = (ev(a)?, ev(b)?);
            match op {
                BinOp::Add => match (&a, &b) {
                    (Value::Num(x), Value::Num(y)) => Value::Num(x + y),
                    _ => Value::Str(a.to_text() + &b.to_text()),
                },
                BinOp::Sub => Value::Num(a.to_num() - b.to_num()),
                BinOp::Mul => Value::Num(a.to_num() * b.to_num()),
                BinOp::Div => Value::Num(a.to_num() / b.to_num()),
            }
        }
        Expr::Call(f, args) => {
            let v: Vec<Value> = args.iter().map(ev).collect::<Result<_, _>>()?;
            let first = v.first().map(Value::to_num).unwrap_or(f64::NAN);
            Value::Num(match f {
                Func::Number => match v.first() {
                    None => 0.0,
                    Some(x) => x.to_num(),
                },
                Func::ParseFloat => match v.first() {
                    Some(Value::Str(s)) => parse_float_prefix(s),
                    Some(x) => x.to_num(),
                    None => f64::NAN,
                },
                Func::MakeNumber => match v.first() {
                    Some(x) => value_make_number(x).unwrap_or(0.0),
                    None => 0.0,
                },
                Func::Round => (first + 0.5).floor(),
                Func::Floor => first.floor(),
                Func::Ceil => first.ceil(),
                Func::Abs => first.abs(),
                Func::Min => v.iter().map(Value::to_num).fold(f64::INFINITY, f64::min),
                Func::Max => v.iter().map(Value::to_num).fold(f64::NEG_INFINITY, f64::max),
            })
        }
        Expr::ToFixed(a, d) => {
            let n = ev(a)?.to_num();
            let d = ev(d)?.to_num();
            Value::Str(to_fixed(n, if d.is_finite() { d.clamp(0.0, 20.0) as u32 } else { 0 }))
        }
    })
}

fn parse_float_prefix(s: &str) -> f64 {
    let t = s.trim_start();
    let mut end = 0;
    let b = t.as_bytes();
    if end < b.len() && (b[end] == b'+' || b[end] == b'-') {
        end += 1;
    }
    let mut dot = false;
    while end < b.len() && (b[end].is_ascii_digit() || (b[end] == b'.' && !dot)) {
        dot |= b[end] == b'.';
        end += 1;
    }
    t[..end].parse().unwrap_or(f64::NAN)
}

/// `AFSimple_Calculate` over the values given (every field and the
/// terminal fields below a named parent field).
pub fn simple_calculate(op: CalcOp, values: &[String]) -> f64 {
    let nums: Vec<f64> = values.iter().map(|v| make_number(v).unwrap_or(0.0)).collect();
    match op {
        CalcOp::Sum => nums.iter().sum(),
        CalcOp::Product => nums.iter().product(),
        CalcOp::Avg => {
            if nums.is_empty() {
                0.0
            } else {
                nums.iter().sum::<f64>() / nums.len() as f64
            }
        }
        CalcOp::Min => nums.iter().copied().reduce(f64::min).unwrap_or(0.0),
        CalcOp::Max => nums.iter().copied().reduce(f64::max).unwrap_or(0.0),
    }
}

// ------------------------------------------------------------ formatting

/// A formatted value: the text shown and whether it is shown in red (a
/// negative number in a red style).
#[derive(Debug, Clone, PartialEq)]
pub struct Formatted {
    pub text: String,
    pub red: bool,
}

/// The separators of a `sepStyle`: (thousands, decimal).
pub fn separators(sep: u32) -> (Option<char>, char) {
    match sep {
        1 => (None, '.'),
        2 => (Some('.'), ','),
        3 => (None, ','),
        4 => (Some('\''), '.'),
        _ => (Some(','), '.'),
    }
}

/// `n` with `decimals` decimals in the separator style.
pub fn group_number(n: f64, decimals: u32, sep: u32) -> String {
    let (th, dp) = separators(sep);
    let s = to_fixed(n.abs(), decimals);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i.to_owned(), Some(f.to_owned())),
        None => (s, None),
    };
    let mut grouped = String::new();
    let digits: Vec<char> = int.chars().collect();
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            if let Some(t) = th {
                grouped.push(t);
            }
        }
        grouped.push(*c);
    }
    if let Some(f) = frac {
        grouped.push(dp);
        grouped.push_str(&f);
    }
    grouped
}

pub fn format_number(raw: &str, st: &NumberStyle) -> Formatted {
    if raw.trim().is_empty() {
        return Formatted { text: String::new(), red: false };
    }
    let Some(n) = make_number(raw) else { return Formatted { text: raw.to_owned(), red: false } };
    let body = group_number(n, st.decimals, st.sep);
    let body = if st.currency.is_empty() {
        body
    } else if st.prepend {
        format!("{}{}", st.currency, body)
    } else {
        format!("{}{}", body, st.currency)
    };
    // Negative only if it is still negative when rounded.
    let negative = n < 0.0 && to_fixed(n, st.decimals).starts_with('-');
    if !negative {
        return Formatted { text: body, red: false };
    }
    match st.neg {
        1 => Formatted { text: body, red: true },
        2 => Formatted { text: format!("({body})"), red: false },
        3 => Formatted { text: format!("({body})"), red: true },
        _ => Formatted { text: format!("-{body}"), red: false },
    }
}

pub fn format_percent(raw: &str, decimals: u32, sep: u32) -> Formatted {
    if raw.trim().is_empty() {
        return Formatted { text: String::new(), red: false };
    }
    let Some(n) = make_number(raw) else { return Formatted { text: raw.to_owned(), red: false } };
    let v = n * 100.0;
    let body = group_number(v, decimals, sep);
    let neg = v < 0.0 && to_fixed(v, decimals).starts_with('-');
    Formatted { text: format!("{}{}%", if neg { "-" } else { "" }, body), red: false }
}

/// Whether `raw` is a number as `AFNumber_Keystroke` accepts it when the
/// value is committed (digits, a sign, the style's decimal separator; `.`
/// is always accepted). Empty is accepted.
pub fn number_ok(raw: &str, sep: u32) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return true;
    }
    let (_, dp) = separators(sep);
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    let mut seen = false;
    let mut digits = 0;
    for c in t.chars() {
        if c.is_ascii_digit() {
            digits += 1;
        } else if (c == dp || c == '.') && !seen {
            seen = true;
        } else {
            return false;
        }
    }
    digits > 0
}

// ---------------------------------------------------------------- dates

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// A date and time as forms use them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// 0 Sunday.
fn weekday(y: i32, m: u32, d: u32) -> usize {
    // Sakamoto's method.
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    ((y + y / 4 - y / 100 + y / 400 + t[(m - 1) as usize] + d as i32).rem_euclid(7)) as usize
}

fn current_year() -> i32 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Close enough for "the year": 365.2425 days.
    1970 + (secs as f64 / 31_556_952.0) as i32
}

/// The parts of a date format in the order they appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Year,
    Month,
    MonthName,
    Day,
    Hour,
    Minute,
    Second,
    AmPm,
}

fn format_parts(fmt: &str) -> Vec<Part> {
    let c: Vec<char> = fmt.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let mut n = 1;
        while i + n < c.len() && c[i + n] == ch {
            n += 1;
        }
        let part = match ch {
            'y' => Some(Part::Year),
            'm' if n >= 3 => Some(Part::MonthName),
            'm' => Some(Part::Month),
            'd' if n <= 2 => Some(Part::Day),
            'H' | 'h' => Some(Part::Hour),
            'M' => Some(Part::Minute),
            's' => Some(Part::Second),
            't' => Some(Part::AmPm),
            _ => None,
        };
        if let Some(p) = part {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        i += n;
    }
    out
}

/// `AFParseDateEx`: read a date (and time) typed in the style of `fmt`:
/// the numbers are taken in the order the format has them; a month may be
/// written as a name; a missing year is this year; two-digit years are
/// 1950..2049. Also reads ISO dates (`2024-03-15`) and PDF dates.
pub fn parse_date(input: &str, fmt: &str) -> Option<DateTime> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(d) = s.strip_prefix("D:") {
        let digits: String = d.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 8 {
            let g = |a: usize, b: usize| digits.get(a..b).and_then(|x| x.parse::<u32>().ok());
            let dt = DateTime {
                year: g(0, 4)? as i32,
                month: g(4, 6)?,
                day: g(6, 8)?,
                hour: g(8, 10).unwrap_or(0),
                minute: g(10, 12).unwrap_or(0),
                second: g(12, 14).unwrap_or(0),
            };
            return valid(dt);
        }
    }
    let mut nums: Vec<(u32, usize)> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_digit() {
            let st = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            let t: String = c[st..i].iter().collect();
            if t.len() > 9 {
                return None;
            }
            nums.push((t.parse().ok()?, i - st));
        } else if c[i].is_alphabetic() {
            let st = i;
            while i < c.len() && c[i].is_alphabetic() {
                i += 1;
            }
            words.push(c[st..i].iter().collect::<String>().to_lowercase());
        } else {
            i += 1;
        }
    }
    let parts = format_parts(fmt);
    let has_date = parts.iter().any(|p| matches!(p, Part::Year | Part::Month | Part::MonthName | Part::Day));
    // ISO order, whatever the format, when the first number has 4 digits
    // and the format starts otherwise.
    let iso = nums.len() >= 3 && nums[0].1 == 4 && parts.first() != Some(&Part::Year);
    let mut month_word = None;
    let mut pm = None;
    for w in &words {
        if w.len() >= 3 {
            if let Some(m) = MONTHS.iter().position(|m| m.to_lowercase().starts_with(w.as_str())) {
                month_word = Some(m as u32 + 1);
                continue;
            }
        }
        match w.as_str() {
            "am" | "a" => pm = Some(false),
            "pm" | "p" => pm = Some(true),
            _ => {}
        }
    }
    let mut dt = DateTime { year: current_year(), month: 1, day: 1, hour: 0, minute: 0, second: 0 };
    let mut year_digits = 4;
    let mut it = nums.iter();
    let order: Vec<Part> = if iso {
        let mut o = vec![Part::Year, Part::Month, Part::Day];
        o.extend(parts.iter().copied().filter(|p| matches!(p, Part::Hour | Part::Minute | Part::Second)));
        o
    } else {
        parts.clone()
    };
    let mut got_year = false;
    let mut got_month = month_word.is_some();
    let mut got_day = false;
    if let Some(m) = month_word {
        dt.month = m;
    }
    // Numbers for date parts first if the date has fewer numbers than the
    // format asks for (no year typed): the year is left out.
    let date_parts = order.iter().filter(|p| matches!(p, Part::Year | Part::Month | Part::MonthName | Part::Day)).count();
    let date_nums_needed = date_parts
        .saturating_sub(usize::from(month_word.is_some() && (order.contains(&Part::Month) || order.contains(&Part::MonthName))));
    let skip_year = has_date && nums.len() < date_nums_needed && order.contains(&Part::Year);
    for p in &order {
        match p {
            Part::Year => {
                if skip_year {
                    continue;
                }
                if let Some(&(v, d)) = it.next() {
                    dt.year = v as i32;
                    year_digits = d;
                    got_year = true;
                }
            }
            Part::Month | Part::MonthName => {
                if month_word.is_some() {
                    continue;
                }
                if let Some(&(v, _)) = it.next() {
                    dt.month = v;
                    got_month = true;
                }
            }
            Part::Day => {
                if let Some(&(v, _)) = it.next() {
                    dt.day = v;
                    got_day = true;
                }
            }
            Part::Hour => {
                if let Some(&(v, _)) = it.next() {
                    dt.hour = v;
                }
            }
            Part::Minute => {
                if let Some(&(v, _)) = it.next() {
                    dt.minute = v;
                }
            }
            Part::Second => {
                if let Some(&(v, _)) = it.next() {
                    dt.second = v;
                }
            }
            Part::AmPm => {}
        }
    }
    // Numbers left over: the format did not account for them.
    if it.next().is_some() {
        return None;
    }
    if has_date {
        let needs_day = order.contains(&Part::Day);
        if !got_month || (needs_day && !got_day) {
            return None;
        }
        if got_year && year_digits <= 2 {
            dt.year += if dt.year < 50 { 2000 } else { 1900 };
        }
    }
    match pm {
        Some(true) if dt.hour < 12 => dt.hour += 12,
        Some(false) if dt.hour == 12 => dt.hour = 0,
        _ => {}
    }
    if !has_date {
        dt.year = 2000;
    }
    valid(dt)
}

fn valid(dt: DateTime) -> Option<DateTime> {
    (dt.month >= 1
        && dt.month <= 12
        && dt.day >= 1
        && dt.day <= days_in_month(dt.year, dt.month)
        && dt.hour < 24
        && dt.minute < 60
        && dt.second < 60
        && (1..=9999).contains(&dt.year))
    .then_some(dt)
}

/// `util.printd(fmt, date)`.
pub fn format_date(dt: &DateTime, fmt: &str) -> String {
    let c: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' && i + 1 < c.len() {
            out.push(c[i + 1]);
            i += 2;
            continue;
        }
        let mut n = 1;
        while i + n < c.len() && c[i + n] == ch {
            n += 1;
        }
        let h12 = if dt.hour % 12 == 0 { 12 } else { dt.hour % 12 };
        match ch {
            'y' if n >= 4 => out.push_str(&format!("{:04}", dt.year)),
            'y' if n >= 2 => out.push_str(&format!("{:02}", dt.year.rem_euclid(100))),
            'm' if n >= 4 => out.push_str(MONTHS[(dt.month - 1) as usize]),
            'm' if n == 3 => out.push_str(&MONTHS[(dt.month - 1) as usize][..3]),
            'm' if n == 2 => out.push_str(&format!("{:02}", dt.month)),
            'm' => out.push_str(&dt.month.to_string()),
            'd' if n >= 4 => out.push_str(DAYS[weekday(dt.year, dt.month, dt.day)]),
            'd' if n == 3 => out.push_str(&DAYS[weekday(dt.year, dt.month, dt.day)][..3]),
            'd' if n == 2 => out.push_str(&format!("{:02}", dt.day)),
            'd' => out.push_str(&dt.day.to_string()),
            'H' if n >= 2 => out.push_str(&format!("{:02}", dt.hour)),
            'H' => out.push_str(&dt.hour.to_string()),
            'h' if n >= 2 => out.push_str(&format!("{:02}", h12)),
            'h' => out.push_str(&h12.to_string()),
            'M' if n >= 2 => out.push_str(&format!("{:02}", dt.minute)),
            'M' => out.push_str(&dt.minute.to_string()),
            's' if n >= 2 => out.push_str(&format!("{:02}", dt.second)),
            's' => out.push_str(&dt.second.to_string()),
            't' if n >= 2 => out.push_str(if dt.hour < 12 { "am" } else { "pm" }),
            't' => out.push(if dt.hour < 12 { 'a' } else { 'p' }),
            _ => {
                for _ in 0..n {
                    out.push(ch);
                }
            }
        }
        i += n;
    }
    out
}

// -------------------------------------------------------------- special

pub const SPECIAL_MASKS: [&str; 4] = ["99999", "99999-9999", "(999) 999-9999", "999-99-9999"];

fn digits_of(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn apply_mask(data: &str, mask: &str) -> String {
    let mut it = data.chars();
    let mut out = String::new();
    for m in mask.chars() {
        if matches!(m, '9' | 'A' | 'O' | 'X') {
            match it.next() {
                Some(c) => out.push(c),
                None => break,
            }
        } else {
            out.push(m);
        }
    }
    out
}

/// `AFSpecial_Format(n)`: the digits put into the format's mask (a phone
/// number of 7 digits without the area code); as typed when the number of
/// digits does not fit.
pub fn format_special(raw: &str, kind: u32) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let d = digits_of(raw);
    let mask = match (kind, d.len()) {
        (0, 5) => SPECIAL_MASKS[0],
        (1, 9) => SPECIAL_MASKS[1],
        (2, 10) => SPECIAL_MASKS[2],
        (2, 7) => "999-9999",
        (3, 9) => SPECIAL_MASKS[3],
        _ => return raw.to_owned(),
    };
    apply_mask(&d, mask)
}

/// `AFSpecial_Keystroke(n)` when the value is committed.
pub fn special_ok(raw: &str, kind: u32) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return true;
    }
    if !t.chars().all(|c| c.is_ascii_digit() || " -().".contains(c)) {
        return false;
    }
    let n = digits_of(t).len();
    match kind {
        0 => n == 5,
        1 => n == 9,
        2 => n == 10 || n == 7,
        _ => n == 9,
    }
}

/// `AFSpecial_KeystrokeEx(mask)` when the value is committed: the value as
/// the mask makes it (literal characters inserted when only the data was
/// typed), or `None` when it does not fit.
pub fn mask_value(raw: &str, mask: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return Some(String::new());
    }
    let fits = |c: char, m: char| match m {
        '9' => c.is_ascii_digit(),
        'A' => c.is_alphabetic(),
        'O' => c.is_alphanumeric(),
        'X' => true,
        _ => false,
    };
    let m: Vec<char> = mask.chars().collect();
    let v: Vec<char> = t.chars().collect();
    if v.len() == m.len() && v.iter().zip(&m).all(|(&c, &k)| if matches!(k, '9' | 'A' | 'O' | 'X') { fits(c, k) } else { c == k }) {
        return Some(t.to_owned());
    }
    let slots: Vec<char> = m.iter().copied().filter(|k| matches!(k, '9' | 'A' | 'O' | 'X')).collect();
    if v.len() == slots.len() && v.iter().zip(&slots).all(|(&c, &k)| fits(c, k)) {
        return Some(apply_mask(t, mask));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_af_calls() {
        assert_eq!(
            parse("AFSimple_Calculate(\"SUM\", new Array (\"a\", \"b.c\"));").unwrap(),
            Script::SimpleCalculate { op: CalcOp::Sum, fields: vec!["a".into(), "b.c".into()] }
        );
        assert_eq!(parse("AFSimple_Calculate(\"PRD\", \"x, y\")").unwrap(), Script::SimpleCalculate {
            op: CalcOp::Product,
            fields: vec!["x".into(), "y".into()]
        });
        assert_eq!(
            parse("AFNumber_Format(2, 2, 0, 0, \" \\u20AC\", false);").unwrap(),
            Script::NumberFormat(NumberStyle { decimals: 2, sep: 2, neg: 0, currency: " €".into(), prepend: false })
        );
        assert_eq!(parse("AFDate_FormatEx(\"dd.mm.yyyy\");").unwrap(), Script::DateFormat("dd.mm.yyyy".into()));
        assert_eq!(parse("AFDate_Format(2)").unwrap(), Script::DateFormat("mm/dd/yy".into()));
        assert_eq!(parse("AFTime_Format(1)").unwrap(), Script::DateFormat("h:MM tt".into()));
        assert_eq!(parse("AFRange_Validate(true, 0, true, 100)").unwrap(), Script::RangeValidate { min: Some(0.0), max: Some(100.0) });
        assert_eq!(parse("AFRange_Validate(false, 0, true, -5)").unwrap(), Script::RangeValidate { min: None, max: Some(-5.0) });
        assert!(parse("app.alert('x')").is_err());
        assert!(parse("AFFoo(1)").is_err());
        assert!(parse("if (a) event.value = 1").is_err());
        assert_eq!(parse("  ").unwrap(), Script::Empty);
    }

    #[test]
    fn evaluates_expressions() {
        let s = parse("var a = this.getField(\"qty\").value; var b = getField(\"price\").value;\nevent.value = Math.round(a * b * 100) / 100 + 1;").unwrap();
        let Script::Calculate(p) = s else { panic!() };
        assert_eq!(p.fields(), vec!["qty".to_string(), "price".to_string()]);
        let f = |n: &str| Some(if n == "qty" { "3".to_string() } else { "2.505".to_string() });
        assert_eq!(eval(&p, &f, "").ok().unwrap(), Value::Num(8.52));
        let Script::Calculate(p) = parse("event.value = (Number(this.getField(\"a\").value) - 1).toFixed(2)").unwrap() else { panic!() };
        assert_eq!(eval(&p, &|_| Some("1.5".into()), "").ok().unwrap().to_text(), "0.50");
        // Missing field: aborted.
        assert!(eval(&p, &|_| None, "").is_err());
        // Simplified field notation with an escaped dot.
        let Script::Calculate(p) = parse("/** BVCALC (a\\.b + c) * 2 EVCALC **/ event.value = 0").unwrap() else { panic!() };
        assert_eq!(p.fields(), vec!["a.b".to_string(), "c".to_string()]);
        assert_eq!(eval(&p, &|n| Some(if n == "a.b" { "1" } else { "2" }.into()), "").ok().unwrap(), Value::Num(6.0));
        // Strings concatenate with +, as in JavaScript.
        let Script::Calculate(p) = parse("event.value = getField(\"a\").value + \" kn\"").unwrap() else { panic!() };
        assert_eq!(eval(&p, &|_| Some("5".into()), "").ok().unwrap().to_text(), "5 kn");
    }

    #[test]
    fn formats_numbers() {
        let st = |dec, sep, neg, cur: &str, pre| NumberStyle { decimals: dec, sep, neg, currency: cur.into(), prepend: pre };
        assert_eq!(format_number("1234567.891", &st(2, 0, 0, "$", true)).text, "$1,234,567.89");
        assert_eq!(format_number("1234567,891", &st(2, 2, 0, " €", false)).text, "1.234.567,89 €");
        assert_eq!(format_number("-1234.5", &st(1, 1, 2, "", false)).text, "(1234.5)");
        assert!(format_number("-1", &st(0, 0, 1, "", false)).red);
        assert_eq!(format_number("1000", &st(0, 4, 0, "", false)).text, "1'000");
        assert_eq!(format_number("-0.001", &st(2, 0, 0, "", false)).text, "0.00");
        assert_eq!(format_number("1.005", &st(2, 0, 0, "", false)).text, "1.01");
        assert_eq!(format_number("", &st(2, 0, 0, "", false)).text, "");
        assert_eq!(format_percent("0.256", 1, 0).text, "25.6%");
        assert!(number_ok("1234,5", 2) && number_ok("-12.5", 0) && !number_ok("1,234.5", 0) && !number_ok("abc", 0));
    }

    #[test]
    fn dates_times_and_specials() {
        let d = parse_date("5.3.2024", "dd.mm.yyyy").unwrap();
        assert_eq!((d.year, d.month, d.day), (2024, 3, 5));
        assert_eq!(format_date(&d, "dd.mm.yyyy"), "05.03.2024");
        assert_eq!(format_date(&d, "mmmm d, yyyy"), "March 5, 2024");
        assert_eq!(format_date(&d, "ddd dd-mmm-yy"), "Tue 05-Mar-24");
        assert!(parse_date("31.2.2024", "dd.mm.yyyy").is_none());
        assert_eq!(parse_date("2024-03-05", "mm/dd/yyyy").map(|d| (d.month, d.day)), Some((3, 5)));
        let d = parse_date("Mar 7, 99", "mmm d, yy").unwrap();
        assert_eq!((d.year, d.month, d.day), (1999, 3, 7));
        let t = parse_date("3:07 pm", "h:MM tt").unwrap();
        assert_eq!(format_date(&t, "HH:MM"), "15:07");
        assert!(parse_date("25:00", "HH:MM").is_none());
        assert_eq!(format_special("123456789", 3), "123-45-6789");
        assert_eq!(format_special("5551234567", 2), "(555) 123-4567");
        assert_eq!(format_special("5551234", 2), "555-1234");
        assert!(special_ok("10000", 0) && !special_ok("1000", 0) && !special_ok("12a45", 0));
        assert_eq!(mask_value("HR12", "AA-99").as_deref(), Some("HR-12"));
        assert_eq!(mask_value("HR-12", "AA-99").as_deref(), Some("HR-12"));
        assert_eq!(mask_value("1R-12", "AA-99"), None);
    }
}
