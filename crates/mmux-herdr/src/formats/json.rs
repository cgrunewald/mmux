//! A small JSON reader that keeps what `serde_json::Value` drops: the 1-based line of every value and key, and
//! the file order of object members (the workspace's serde_json has no `preserve_order`). Layout options are
//! shown in file order, and every diagnostic points at a line, so the format parsers read this tree.
//!
//! Strict RFC 8259: no comments, no trailing commas, one top-level value. Duplicate keys are kept in order;
//! [`J::get`] returns the last one (as serde_json would) and the format parsers warn about the duplicate.

use serde_json::{Map, Number, Value};

/// One JSON value with the line it starts on.
#[derive(Debug, Clone, PartialEq)]
pub struct J {
    pub line: u32,
    pub v: JV,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JV {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<J>),
    /// Members in file order.
    Obj(Vec<Member>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub key: String,
    pub line: u32,
    pub value: J,
}

/// A syntax error: 1-based line and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub line: u32,
    pub msg: String,
}

impl J {
    /// The JSON type name, for messages: `null`, `boolean`, `number`, `string`, `array`, `object`.
    pub fn kind(&self) -> &'static str {
        match self.v {
            JV::Null => "null",
            JV::Bool(_) => "boolean",
            JV::Num(_) => "number",
            JV::Str(_) => "string",
            JV::Arr(_) => "array",
            JV::Obj(_) => "object",
        }
    }

    /// Last member named `key` (objects only).
    pub fn get(&self, key: &str) -> Option<&J> {
        match &self.v {
            JV::Obj(m) => m.iter().rev().find(|e| e.key == key).map(|e| &e.value),
            _ => None,
        }
    }

    pub fn members(&self) -> Option<&[Member]> {
        match &self.v {
            JV::Obj(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.v {
            JV::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match &self.v {
            JV::Num(n) => n.as_f64(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.v {
            JV::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[J]> {
        match &self.v {
            JV::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self.v, JV::Null)
    }

    /// Plain serde value (duplicate keys: last wins; order lost).
    pub fn to_value(&self) -> Value {
        match &self.v {
            JV::Null => Value::Null,
            JV::Bool(b) => Value::Bool(*b),
            JV::Num(n) => Value::Number(n.clone()),
            JV::Str(s) => Value::String(s.clone()),
            JV::Arr(a) => Value::Array(a.iter().map(J::to_value).collect()),
            JV::Obj(m) => {
                let mut out = Map::new();
                for e in m {
                    out.insert(e.key.clone(), e.value.to_value());
                }
                Value::Object(out)
            }
        }
    }
}

/// Parses one JSON document (a leading UTF-8 BOM is allowed).
pub fn parse(text: &str) -> Result<J, SyntaxError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = P {
        s: text.as_bytes(),
        i: 0,
        line: 1,
        depth: 0,
    };
    p.ws();
    if p.i >= p.s.len() {
        return Err(p.err("empty file: expected a JSON value"));
    }
    let v = p.value()?;
    p.ws();
    if p.i < p.s.len() {
        return Err(p.err("trailing characters after the JSON value"));
    }
    Ok(v)
}

const MAX_DEPTH: u32 = 256;

struct P<'a> {
    s: &'a [u8],
    i: usize,
    line: u32,
    depth: u32,
}

impl P<'_> {
    fn err(&self, msg: impl Into<String>) -> SyntaxError {
        SyntaxError {
            line: self.line,
            msg: msg.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while let Some(c) = self.peek() {
            match c {
                b'\n' => self.line += 1,
                b' ' | b'\t' | b'\r' => {}
                _ => break,
            }
            self.i += 1;
        }
    }

    fn value(&mut self) -> Result<J, SyntaxError> {
        let line = self.line;
        let v = match self.peek() {
            None => return Err(self.err("unexpected end of file")),
            Some(b'{') => self.object()?,
            Some(b'[') => self.array()?,
            Some(b'"') => JV::Str(self.string()?),
            Some(b't') => self.lit("true", JV::Bool(true))?,
            Some(b'f') => self.lit("false", JV::Bool(false))?,
            Some(b'n') => self.lit("null", JV::Null)?,
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number()?,
            Some(c) => return Err(self.err(format!("unexpected character {:?}", c as char))),
        };
        Ok(J { line, v })
    }

    fn enter(&mut self) -> Result<(), SyntaxError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("nested too deeply"));
        }
        Ok(())
    }

    fn object(&mut self) -> Result<JV, SyntaxError> {
        self.enter()?;
        self.i += 1; // {
        let mut members = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(JV::Obj(members));
        }
        loop {
            self.ws();
            match self.peek() {
                Some(b'"') => {}
                None => return Err(self.err("unexpected end of file")),
                Some(_) => return Err(self.err("expected a string key")),
            }
            let line = self.line;
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err(self.err(format!("expected ':' after key {key:?}")));
            }
            self.i += 1;
            self.ws();
            let value = self.value()?;
            members.push(Member { key, line, value });
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.ws();
                    if self.peek() == Some(b'}') {
                        return Err(self.err("trailing comma before '}'"));
                    }
                }
                Some(b'}') => {
                    self.i += 1;
                    break;
                }
                None => return Err(self.err("unexpected end of file: expected ',' or '}'")),
                Some(_) => return Err(self.err("expected ',' or '}'")),
            }
        }
        self.depth -= 1;
        Ok(JV::Obj(members))
    }

    fn array(&mut self) -> Result<JV, SyntaxError> {
        self.enter()?;
        self.i += 1; // [
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(JV::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.ws();
                    if self.peek() == Some(b']') {
                        return Err(self.err("trailing comma before ']'"));
                    }
                }
                Some(b']') => {
                    self.i += 1;
                    break;
                }
                None => return Err(self.err("unexpected end of file: expected ',' or ']'")),
                Some(_) => return Err(self.err("expected ',' or ']'")),
            }
        }
        self.depth -= 1;
        Ok(JV::Arr(items))
    }

    fn lit(&mut self, word: &str, v: JV) -> Result<JV, SyntaxError> {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(self.err("invalid literal (expected true, false or null)"))
        }
    }

    fn number(&mut self) -> Result<JV, SyntaxError> {
        let start = self.i;
        let bad = |p: &Self| p.err("invalid number");
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(c) if c.is_ascii_digit() => self.digits(),
            _ => return Err(bad(self)),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(bad(self));
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(bad(self));
            }
            self.digits();
        }
        let lexeme = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| bad(self))?;
        let n: Number = serde_json::from_str(lexeme).map_err(|_| bad(self))?;
        Ok(JV::Num(n))
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
    }

    fn hex4(&mut self) -> Result<u32, SyntaxError> {
        let h = self
            .s
            .get(self.i..self.i + 4)
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| self.err("invalid \\u escape"))?;
        self.i += 4;
        Ok(u32::from_str_radix(h, 16).expect("checked hex"))
    }

    fn string(&mut self) -> Result<String, SyntaxError> {
        self.i += 1; // "
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            out.push_str(
                std::str::from_utf8(&self.s[start..self.i])
                    .map_err(|_| self.err("invalid UTF-8 in string"))?,
            );
            match self.peek() {
                None => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let e = self.peek().ok_or_else(|| self.err("unterminated string"))?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                if !self.s[self.i..].starts_with(b"\\u") {
                                    return Err(self.err("lone surrogate in \\u escape"));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(self.err("invalid surrogate pair in \\u escape"));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(self.err("lone surrogate in \\u escape"));
                            } else {
                                hi
                            };
                            out.push(
                                char::from_u32(cp).ok_or_else(|| self.err("invalid \\u escape"))?,
                            );
                        }
                        _ => return Err(self.err("invalid escape in string")),
                    }
                }
                Some(b'\n') => return Err(self.err("unescaped newline in string")),
                Some(_) => return Err(self.err("unescaped control character in string")),
            }
        }
    }
}
