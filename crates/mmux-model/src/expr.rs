//! The `when` / `wait --for` expression language (§13, §14).
//!
//! ```text
//! expr    := or
//! or      := and ( "||" and )*
//! and     := unary ( "&&" unary )*
//! unary   := "!" unary | cmp
//! cmp     := operand ( op operand )?      op: == != =~ !~ in < <= > >=
//! operand := 'str' | "str" | number | true | false | null | /regex/flags
//!          | [ operand, ... ] | ( expr ) | path
//! path    := ident [ "(" operand, ... ")" ] ( "." ident )*
//! ```
//! Paths are resolved by a [`Context`]. A [`Schema`] validates paths at load time.

use std::fmt;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Runtime value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Value>),
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::List(l) => !l.is_empty(),
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    fn to_text(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Num(n) => fmt_num(*n),
            Value::Str(s) => s.clone(),
            Value::List(l) => l.iter().map(|v| v.to_text()).collect::<Vec<_>>().join("\n"),
        }
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.into())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}
impl From<Option<String>> for Value {
    fn from(o: Option<String>) -> Self {
        o.map(Value::Str).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmpOp {
    Eq,
    Ne,
    Match,
    NotMatch,
    In,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A path like `pane.kind` or `pane('atlas/01JD7').text`.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    pub root: String,
    pub args: Option<Vec<Expr>>,
    pub fields: Vec<String>,
}

impl Path {
    /// Dotted form without call args: `pane.text` for `pane('x').text`.
    pub fn dotted(&self) -> String {
        let mut s = self.root.clone();
        for f in &self.fields {
            s.push('.');
            s.push_str(f);
        }
        s
    }
}

#[derive(Debug, Clone)]
pub enum Expr {
    Lit(Value),
    Regex(RegexLit),
    List(Vec<Expr>),
    Path(Path),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, CmpOp, Box<Expr>),
}

#[derive(Debug, Clone)]
pub struct RegexLit {
    pub src: String,
    pub re: Regex,
}

impl PartialEq for RegexLit {
    fn eq(&self, o: &Self) -> bool {
        self.src == o.src
    }
}
impl PartialEq for Expr {
    fn eq(&self, o: &Self) -> bool {
        use Expr::*;
        match (self, o) {
            (Lit(a), Lit(b)) => a == b,
            (Regex(a), Regex(b)) => a == b,
            (List(a), List(b)) => a == b,
            (Path(a), Path(b)) => a == b,
            (Not(a), Not(b)) => a == b,
            (And(a, b), And(c, d)) | (Or(a, b), Or(c, d)) => a == c && b == d,
            (Cmp(a, x, b), Cmp(c, y, d)) => x == y && a == c && b == d,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message} (at column {})", offset + 1)]
pub struct ExprError {
    pub message: String,
    /// byte offset into the expression source
    pub offset: usize,
}

fn err<T>(offset: usize, m: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError { message: m.into(), offset })
}

// ---------------------------------------------------------------- lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(f64),
    Regex(String, String),
    Op(&'static str),
    LParen,
    RParen,
    LBrack,
    RBrack,
    Comma,
    Dot,
    Not,
    And,
    Or,
}

fn lex(src: &str) -> Result<Vec<(usize, Tok)>, ExprError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out: Vec<(usize, Tok)> = Vec::new();
    while i < b.len() {
        let c = b[i] as char;
        let start = i;
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                i += 1;
            }
            '(' => {
                out.push((start, Tok::LParen));
                i += 1
            }
            ')' => {
                out.push((start, Tok::RParen));
                i += 1
            }
            '[' => {
                out.push((start, Tok::LBrack));
                i += 1
            }
            ']' => {
                out.push((start, Tok::RBrack));
                i += 1
            }
            ',' => {
                out.push((start, Tok::Comma));
                i += 1
            }
            '.' if !(i + 1 < b.len() && (b[i + 1] as char).is_ascii_digit() && !prev_is_value(&out)) => {
                out.push((start, Tok::Dot));
                i += 1
            }
            '&' => {
                if b.get(i + 1) == Some(&b'&') {
                    out.push((start, Tok::And));
                    i += 2
                } else {
                    return err(start, "expected `&&`");
                }
            }
            '|' => {
                if b.get(i + 1) == Some(&b'|') {
                    out.push((start, Tok::Or));
                    i += 2
                } else {
                    return err(start, "expected `||`");
                }
            }
            '=' => match b.get(i + 1) {
                Some(b'=') => {
                    out.push((start, Tok::Op("==")));
                    i += 2
                }
                Some(b'~') => {
                    out.push((start, Tok::Op("=~")));
                    i += 2
                }
                _ => return err(start, "expected `==` or `=~`"),
            },
            '!' => match b.get(i + 1) {
                Some(b'=') => {
                    out.push((start, Tok::Op("!=")));
                    i += 2
                }
                Some(b'~') => {
                    out.push((start, Tok::Op("!~")));
                    i += 2
                }
                _ => {
                    out.push((start, Tok::Not));
                    i += 1
                }
            },
            '<' | '>' => {
                let eq = b.get(i + 1) == Some(&b'=');
                let op = match (c, eq) {
                    ('<', true) => "<=",
                    ('<', false) => "<",
                    ('>', true) => ">=",
                    _ => ">",
                };
                out.push((start, Tok::Op(op)));
                i += if eq { 2 } else { 1 };
            }
            '\'' | '"' => {
                let q = c;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                let rest = &src[i..];
                let mut it = rest.char_indices();
                while let Some((j, ch)) = it.next() {
                    if ch == '\\' {
                        if let Some((_, n)) = it.next() {
                            s.push(match n {
                                'n' => '\n',
                                't' => '\t',
                                o => o,
                            });
                        }
                    } else if ch == q {
                        i += j + 1;
                        closed = true;
                        break;
                    } else {
                        s.push(ch);
                    }
                }
                if !closed {
                    return err(start, "unterminated string");
                }
                out.push((start, Tok::Str(s)));
            }
            '/' => {
                // regex literal
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                let rest = &src[i..];
                let mut it = rest.char_indices();
                while let Some((j, ch)) = it.next() {
                    if ch == '\\' {
                        if let Some((_, n)) = it.next() {
                            if n != '/' {
                                s.push('\\');
                            }
                            s.push(n);
                        }
                    } else if ch == '/' {
                        i += j + 1;
                        closed = true;
                        break;
                    } else {
                        s.push(ch);
                    }
                }
                if !closed {
                    return err(start, "unterminated regex");
                }
                let mut flags = String::new();
                while i < b.len() && (b[i] as char).is_ascii_alphabetic() {
                    flags.push(b[i] as char);
                    i += 1;
                }
                out.push((start, Tok::Regex(s, flags)));
            }
            c if c.is_ascii_digit() || (c == '-' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit())) || c == '.' => {
                let mut j = i + 1;
                while j < b.len() && ((b[j] as char).is_ascii_digit() || b[j] == b'.') {
                    j += 1;
                }
                // allow unit suffix like 10s? no; plain numbers only
                let t = &src[i..j];
                let n: f64 = t.parse().map_err(|_| ExprError { message: format!("bad number `{t}`"), offset: start })?;
                out.push((start, Tok::Num(n)));
                i = j;
            }
            c if c.is_ascii_alphabetic() || c == '_' || c == '$' => {
                let mut j = i + 1;
                while j < b.len() && ((b[j] as char).is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                let w = &src[i..j];
                let t = match w {
                    "and" => Tok::And,
                    "or" => Tok::Or,
                    "not" => Tok::Not,
                    "in" => Tok::Op("in"),
                    _ => Tok::Ident(w.to_string()),
                };
                out.push((start, t));
                i = j;
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                return err(start, format!("unexpected character `{ch}`"));
            }
        }
    }
    Ok(out)
}

fn prev_is_value(out: &[(usize, Tok)]) -> bool {
    matches!(out.last(), Some((_, Tok::Ident(_) | Tok::RParen | Tok::RBrack | Tok::Str(_))))
}

// ---------------------------------------------------------------- parser

struct P<'a> {
    toks: Vec<(usize, Tok)>,
    i: usize,
    src: &'a str,
}

impl P<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|(_, t)| t)
    }
    fn off(&self) -> usize {
        self.toks.get(self.i).map(|(o, _)| *o).unwrap_or(self.src.len())
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.i).map(|(_, t)| t.clone());
        self.i += 1;
        t
    }
    fn or(&mut self) -> Result<Expr, ExprError> {
        let mut l = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.i += 1;
            let r = self.and()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Expr, ExprError> {
        let mut l = self.unary()?;
        while self.peek() == Some(&Tok::And) {
            self.i += 1;
            let r = self.unary()?;
            l = Expr::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<Expr, ExprError> {
        if self.peek() == Some(&Tok::Not) {
            self.i += 1;
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Expr, ExprError> {
        let l = self.operand()?;
        if let Some(Tok::Op(op)) = self.peek().cloned() {
            let at = self.off();
            self.i += 1;
            let op = match op {
                "==" => CmpOp::Eq,
                "!=" => CmpOp::Ne,
                "=~" => CmpOp::Match,
                "!~" => CmpOp::NotMatch,
                "in" => CmpOp::In,
                "<" => CmpOp::Lt,
                "<=" => CmpOp::Le,
                ">" => CmpOp::Gt,
                _ => CmpOp::Ge,
            };
            let r = self.operand()?;
            if matches!(op, CmpOp::Match | CmpOp::NotMatch) {
                match &r {
                    Expr::Regex(_) | Expr::Lit(Value::Str(_)) | Expr::Path(_) => {}
                    _ => return err(at, "right side of =~ must be a /regex/ or string"),
                }
            }
            if op == CmpOp::In && !matches!(r, Expr::List(_) | Expr::Path(_) | Expr::Lit(Value::Str(_))) {
                return err(at, "right side of `in` must be a list [..]");
            }
            return Ok(Expr::Cmp(Box::new(l), op, Box::new(r)));
        }
        Ok(l)
    }
    fn operand(&mut self) -> Result<Expr, ExprError> {
        let at = self.off();
        match self.next() {
            Some(Tok::Str(s)) => Ok(Expr::Lit(Value::Str(s))),
            Some(Tok::Num(n)) => Ok(Expr::Lit(Value::Num(n))),
            Some(Tok::Regex(s, flags)) => {
                let mut pat = String::new();
                if !flags.is_empty() {
                    for f in flags.chars() {
                        if !"imsx".contains(f) {
                            return err(at, format!("unknown regex flag `{f}`"));
                        }
                    }
                    pat.push_str(&format!("(?{flags})"));
                }
                pat.push_str(&s);
                let re = Regex::new(&pat).map_err(|e| ExprError { message: format!("bad regex: {e}"), offset: at })?;
                Ok(Expr::Regex(RegexLit { src: s, re }))
            }
            Some(Tok::LParen) => {
                let e = self.or()?;
                if self.next() != Some(Tok::RParen) {
                    return err(self.off_prev(), "expected `)`");
                }
                Ok(e)
            }
            Some(Tok::LBrack) => {
                let mut items = Vec::new();
                if self.peek() == Some(&Tok::RBrack) {
                    self.i += 1;
                    return Ok(Expr::List(items));
                }
                loop {
                    items.push(self.operand()?);
                    match self.next() {
                        Some(Tok::Comma) => {
                            if self.peek() == Some(&Tok::RBrack) {
                                self.i += 1;
                                break;
                            }
                        }
                        Some(Tok::RBrack) => break,
                        _ => return err(self.off_prev(), "expected `,` or `]`"),
                    }
                }
                Ok(Expr::List(items))
            }
            Some(Tok::Ident(w)) => match w.as_str() {
                "true" => Ok(Expr::Lit(Value::Bool(true))),
                "false" => Ok(Expr::Lit(Value::Bool(false))),
                "null" | "nil" => Ok(Expr::Lit(Value::Null)),
                _ => {
                    let mut args = None;
                    if self.peek() == Some(&Tok::LParen) {
                        self.i += 1;
                        let mut a = Vec::new();
                        if self.peek() == Some(&Tok::RParen) {
                            self.i += 1;
                        } else {
                            loop {
                                a.push(self.operand()?);
                                match self.next() {
                                    Some(Tok::Comma) => {}
                                    Some(Tok::RParen) => break,
                                    _ => return err(self.off_prev(), "expected `,` or `)`"),
                                }
                            }
                        }
                        args = Some(a);
                    }
                    let mut fields = Vec::new();
                    while self.peek() == Some(&Tok::Dot) {
                        self.i += 1;
                        let fat = self.off();
                        match self.next() {
                            Some(Tok::Ident(f)) => fields.push(f),
                            Some(Tok::Num(n)) => fields.push(fmt_num(n)),
                            _ => return err(fat, "expected a field name after `.`"),
                        }
                    }
                    Ok(Expr::Path(Path { root: w, args, fields }))
                }
            },
            Some(t) => err(at, format!("unexpected {}", tok_name(&t))),
            None => err(at, "unexpected end of expression"),
        }
    }
    fn off_prev(&self) -> usize {
        self.toks.get(self.i.saturating_sub(1)).map(|(o, _)| *o).unwrap_or(self.src.len())
    }
}

fn tok_name(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Str(_) => "string".into(),
        Tok::Num(_) => "number".into(),
        Tok::Regex(..) => "regex".into(),
        Tok::Op(o) => format!("`{o}`"),
        Tok::LParen => "`(`".into(),
        Tok::RParen => "`)`".into(),
        Tok::LBrack => "`[`".into(),
        Tok::RBrack => "`]`".into(),
        Tok::Comma => "`,`".into(),
        Tok::Dot => "`.`".into(),
        Tok::Not => "`!`".into(),
        Tok::And => "`&&`".into(),
        Tok::Or => "`||`".into(),
    }
}

/// Parse an expression.
pub fn parse(src: &str) -> Result<Expr, ExprError> {
    let toks = lex(src)?;
    if toks.is_empty() {
        return err(0, "empty expression");
    }
    let mut p = P { toks, i: 0, src };
    let e = p.or()?;
    if p.i < p.toks.len() {
        let (o, t) = &p.toks[p.i];
        return err(*o, format!("unexpected {} after expression", tok_name(t)));
    }
    Ok(e)
}

// ---------------------------------------------------------------- schema

/// Allowed paths for an expression dialect. Patterns are dotted paths; `*` matches any
/// one segment; a trailing `.**` allows any sub-fields. Call-style roots are written
/// `pane()`.
#[derive(Debug, Clone)]
pub struct Schema {
    pub paths: Vec<&'static str>,
    /// Allowed string values for `focus == '...'` comparisons (prefix match on `x:`).
    pub focus_values: Vec<&'static str>,
}

impl Schema {
    /// Fields usable in keybinding `when` (§13).
    pub fn when() -> Schema {
        Schema {
            paths: vec![
                "focus",
                "pane.kind",
                "pane.program",
                "pane.title",
                "pane.host",
                "pane.worktree",
                "pane.alt_screen",
                "pane.cwd",
                "pane.branch",
                "mode",
                "workspace",
                "js.running", // f64
            ],
            focus_values: FOCUS_VALUES.to_vec(),
        }
    }
    /// `wait --for` dialect (§14): the `when` fields plus state queries.
    pub fn wait() -> Schema {
        let mut s = Schema::when();
        s.paths.extend([
            "focus.pane.**",
            "focus.panel",
            "pane().**",
            "host().**",
            "hosts.**",
            "idle",
            "palette.**",
            "inspector.**",
            "toast.**",
            "workspace.**",
            "tab.**",
            "driving",
            "prefix_pending",
            "element().**",
            "state.**",
        ]);
        s
    }

    /// `[[hook]] when` (docs/hooks.md): the `wait` fields + the event's `host`, `event` and `away` (seconds).
    pub fn hook() -> Schema {
        let mut s = Schema::wait();
        s.paths.extend(["host", "event", "away"]);
        s
    }

    fn allows(&self, p: &Path) -> bool {
        let mut segs: Vec<String> = vec![if p.args.is_some() { format!("{}()", p.root) } else { p.root.clone() }];
        segs.extend(p.fields.iter().cloned());
        self.paths.iter().any(|pat| {
            let ps: Vec<&str> = pat.split('.').collect();
            let mut i = 0;
            for (k, pseg) in ps.iter().enumerate() {
                if *pseg == "**" {
                    return k == ps.len() - 1;
                }
                if i >= segs.len() {
                    return false;
                }
                if *pseg != "*" && *pseg != segs[i] {
                    return false;
                }
                i += 1;
            }
            i == segs.len()
        })
    }
}

/// Values `focus` can take.
pub const FOCUS_VALUES: &[&str] =
    &["pane", "sidebar", "git-panel", "palette", "picker", "inspector", "inspector:*", "plugin:*", "sheet", "which-key"];

/// Validate an expression against a schema. Returns the first error with its offset
/// (offsets are approximate: start of the expression for semantic errors located in
/// sub-expressions without position info).
pub fn check(e: &Expr, schema: &Schema) -> Result<(), String> {
    match e {
        Expr::Lit(_) | Expr::Regex(_) => Ok(()),
        Expr::List(v) => v.iter().try_for_each(|x| check(x, schema)),
        Expr::Path(p) => {
            if !schema.allows(p) {
                return Err(format!(
                    "unknown field `{}` (allowed: {})",
                    p.dotted(),
                    schema.paths.iter().filter(|p| !p.contains('*') && !p.contains('(')).cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            if let Some(a) = &p.args {
                a.iter().try_for_each(|x| check(x, schema))?;
            }
            Ok(())
        }
        Expr::Not(a) => check(a, schema),
        Expr::And(a, b) | Expr::Or(a, b) => {
            check(a, schema)?;
            check(b, schema)
        }
        Expr::Cmp(a, op, b) => {
            check(a, schema)?;
            check(b, schema)?;
            // focus value domain
            if let (Expr::Path(p), CmpOp::Eq | CmpOp::Ne) = (&**a, op) {
                if p.root == "focus" && p.fields.is_empty() && p.args.is_none() {
                    if let Expr::Lit(Value::Str(v)) = &**b {
                        let ok = schema.focus_values.iter().any(|f| match f.strip_suffix('*') {
                            Some(pre) => v.starts_with(pre) && v.len() > pre.len(),
                            None => f == v,
                        });
                        if !ok {
                            return Err(format!(
                                "focus is never '{v}' (one of: {})",
                                schema.focus_values.join(", ")
                            ));
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

/// Parse + check in one go (load-time validation).
pub fn compile(src: &str, schema: &Schema) -> Result<Expr, ExprError> {
    let e = parse(src)?;
    check(&e, schema).map_err(|m| ExprError { message: m, offset: 0 })?;
    Ok(e)
}

/// Specificity for "most specific first" ordering: number of comparisons/paths.
pub fn specificity(e: &Expr) -> u32 {
    match e {
        Expr::Lit(_) | Expr::Regex(_) => 0,
        Expr::List(_) => 0,
        Expr::Path(_) => 1,
        Expr::Not(a) => specificity(a),
        Expr::And(a, b) => specificity(a) + specificity(b),
        Expr::Or(a, b) => specificity(a).min(specificity(b)),
        Expr::Cmp(..) => 1,
    }
}

// ---------------------------------------------------------------- eval

/// Resolves paths. `args` are already evaluated.
pub trait Context {
    fn resolve(&self, root: &str, args: Option<&[Value]>, fields: &[String]) -> Value;
}

/// A simple map-backed context (tests, ctl): keys are dotted paths, `pane(x).text`
/// style keys are `pane(x).text`.
#[derive(Debug, Clone, Default)]
pub struct MapContext(pub std::collections::BTreeMap<String, Value>);

impl MapContext {
    pub fn set(&mut self, k: &str, v: impl Into<Value>) -> &mut Self {
        self.0.insert(k.into(), v.into());
        self
    }
}

impl Context for MapContext {
    fn resolve(&self, root: &str, args: Option<&[Value]>, fields: &[String]) -> Value {
        let mut k = root.to_string();
        if let Some(a) = args {
            k.push('(');
            k.push_str(&a.iter().map(|v| v.to_text()).collect::<Vec<_>>().join(","));
            k.push(')');
        }
        for f in fields {
            k.push('.');
            k.push_str(f);
        }
        self.0.get(&k).cloned().unwrap_or(Value::Null)
    }
}

pub fn eval(e: &Expr, ctx: &dyn Context) -> Value {
    match e {
        Expr::Lit(v) => v.clone(),
        Expr::Regex(r) => Value::Str(r.src.clone()),
        Expr::List(v) => Value::List(v.iter().map(|x| eval(x, ctx)).collect()),
        Expr::Path(p) => {
            let args: Option<Vec<Value>> = p.args.as_ref().map(|a| a.iter().map(|x| eval(x, ctx)).collect());
            ctx.resolve(&p.root, args.as_deref(), &p.fields)
        }
        Expr::Not(a) => Value::Bool(!eval(a, ctx).truthy()),
        Expr::And(a, b) => Value::Bool(eval(a, ctx).truthy() && eval(b, ctx).truthy()),
        Expr::Or(a, b) => Value::Bool(eval(a, ctx).truthy() || eval(b, ctx).truthy()),
        Expr::Cmp(a, op, b) => {
            let l = eval(a, ctx);
            let r = match &**b {
                Expr::Regex(_) => Value::Null,
                b => eval(b, ctx),
            };
            Value::Bool(match op {
                CmpOp::Eq => loose_eq(&l, &r),
                CmpOp::Ne => !loose_eq(&l, &r),
                CmpOp::Match | CmpOp::NotMatch => {
                    let m = match &**b {
                        Expr::Regex(re) => !matches!(l, Value::Null) && re.re.is_match(&l.to_text()),
                        _ => match (&l, r.as_str()) {
                            (Value::Null, _) | (_, None) => false,
                            (l, Some(p)) => Regex::new(p).map(|re| re.is_match(&l.to_text())).unwrap_or(false),
                        },
                    };
                    if *op == CmpOp::Match {
                        m
                    } else {
                        !m
                    }
                }
                CmpOp::In => match &r {
                    Value::List(items) => items.iter().any(|x| loose_eq(&l, x)),
                    Value::Str(s) => l.as_str().is_some_and(|x| s.contains(x)),
                    _ => false,
                },
                CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => match (num(&l), num(&r)) {
                    (Some(x), Some(y)) => match op {
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        _ => x >= y,
                    },
                    _ => false,
                },
            })
        }
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => s.parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Str(s)) | (Value::Str(s), Value::Num(x)) => s.parse::<f64>().is_ok_and(|y| y == *x),
        (Value::Bool(x), Value::Str(s)) | (Value::Str(s), Value::Bool(x)) => s == if *x { "true" } else { "false" },
        _ => a == b,
    }
}

pub fn eval_bool(e: &Expr, ctx: &dyn Context) -> bool {
    eval(e, ctx).truthy()
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Lit(Value::Str(s)) => write!(f, "'{}'", s.replace('\'', "\\'")),
            Expr::Lit(Value::Null) => f.write_str("null"),
            Expr::Lit(Value::Bool(b)) => write!(f, "{b}"),
            Expr::Lit(Value::Num(n)) => f.write_str(&fmt_num(*n)),
            Expr::Lit(Value::List(_)) => f.write_str("[..]"),
            Expr::Regex(r) => write!(f, "/{}/", r.src),
            Expr::List(v) => {
                f.write_str("[")?;
                for (i, x) in v.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{x}")?;
                }
                f.write_str("]")
            }
            Expr::Path(p) => {
                f.write_str(&p.root)?;
                if let Some(a) = &p.args {
                    f.write_str("(")?;
                    for (i, x) in a.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{x}")?;
                    }
                    f.write_str(")")?;
                }
                for fl in &p.fields {
                    write!(f, ".{fl}")?;
                }
                Ok(())
            }
            Expr::Not(a) => write!(f, "!({a})"),
            Expr::And(a, b) => write!(f, "({a} && {b})"),
            Expr::Or(a, b) => write!(f, "({a} || {b})"),
            Expr::Cmp(a, op, b) => {
                let o = match op {
                    CmpOp::Eq => "==",
                    CmpOp::Ne => "!=",
                    CmpOp::Match => "=~",
                    CmpOp::NotMatch => "!~",
                    CmpOp::In => "in",
                    CmpOp::Lt => "<",
                    CmpOp::Le => "<=",
                    CmpOp::Gt => ">",
                    CmpOp::Ge => ">=",
                };
                write!(f, "{a} {o} {b}")
            }
        }
    }
}
