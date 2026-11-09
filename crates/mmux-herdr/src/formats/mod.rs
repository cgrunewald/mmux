//! herdr-app file formats (INVENTORY §1). Owned by h02.
//!
//! Every parser takes `(file, text)` — `file` is the label diagnostics carry, normally the path relative to
//! the home (`layouts/pixel-hq.json`) — and returns [`Parsed`]: the typed value plus warnings, or every
//! diagnostic when the file has an error (the caller keeps the last good version, AG:55-57).
//!
//! Rules shared by all formats:
//! - Lines are 1-based and point at the offending key (or value, for array items and syntax errors).
//! - Unknown keys are kept in the struct's `extra` map and warned once per (object kind, key) per file.
//! - A wrong type or an invalid value of a known key is an error. Duplicate keys: the last wins, with a warning.

pub mod json;
pub mod keys;
pub mod layout;
pub mod modjson;
pub mod programs;
pub mod settings;
pub mod theme;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::types::{Diag, Rgba};
use json::{Member, J, JV};

/// A file that parsed: the value plus non-fatal diagnostics (warnings).
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed<T> {
    pub value: T,
    pub warnings: Vec<Diag>,
}

/// `Ok` = usable value (maybe with warnings); `Err` = every diagnostic, at least one an error.
pub type ParseResult<T> = Result<Parsed<T>, Vec<Diag>>;

/// A color in a layout or settings: a theme token name (`border`, `accent`, …) or a literal `#rgb[a]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorRef {
    Hex(Rgba),
    Token(String),
}

impl ColorRef {
    /// `#…` parses as hex; a `[a-z][a-z0-9_]*` word is a token name; anything else is `None`.
    pub fn parse(s: &str) -> Option<ColorRef> {
        if s.starts_with('#') {
            return Rgba::parse(s).ok().map(ColorRef::Hex);
        }
        let mut b = s.bytes();
        let ok = b.next().is_some_and(|c| c.is_ascii_lowercase())
            && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
        ok.then(|| ColorRef::Token(s.to_string()))
    }
}

/// Theme by name, or one per appearance (`{"light": "paper", "dark": "graphite"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeRef {
    Name(String),
    ByAppearance { light: String, dark: String },
}

/// Parses with the shared JSON reader and turns syntax errors into a `file:line` diagnostic.
pub(crate) fn parse_doc<T>(
    file: &str,
    text: &str,
    f: impl FnOnce(&mut Ctx, &J) -> Option<T>,
) -> ParseResult<T> {
    let doc = match json::parse(text) {
        Ok(d) => d,
        Err(e) => {
            return Err(vec![
                Diag::error(file, format!("invalid JSON: {}", e.msg)).at(e.line)
            ])
        }
    };
    let mut ctx = Ctx::new(file);
    let value = f(&mut ctx, &doc);
    ctx.finish(value)
}

/// Diagnostic sink for one file.
pub(crate) struct Ctx {
    pub file: String,
    pub diags: Vec<Diag>,
    warned: HashSet<String>,
}

impl Ctx {
    pub fn new(file: &str) -> Self {
        Ctx {
            file: file.to_string(),
            diags: Vec::new(),
            warned: HashSet::new(),
        }
    }

    pub fn error(&mut self, line: u32, msg: impl Into<String>) {
        self.diags.push(Diag::error(&self.file, msg).at(line));
    }

    pub fn warn(&mut self, line: u32, msg: impl Into<String>) {
        self.diags.push(Diag::warn(&self.file, msg).at(line));
    }

    /// Warns at most once per `dedupe` key in this file.
    pub fn warn_once(&mut self, dedupe: String, line: u32, msg: impl Into<String>) {
        if self.warned.insert(dedupe) {
            self.warn(line, msg);
        }
    }

    pub fn has_errors(&self) -> bool {
        self.diags.iter().any(Diag::is_error)
    }

    fn finish<T>(self, value: Option<T>) -> ParseResult<T> {
        match value {
            Some(value) if !self.has_errors() => Ok(Parsed {
                value,
                warnings: self.diags,
            }),
            _ => {
                let mut d = self.diags;
                if !d.iter().any(Diag::is_error) {
                    d.push(Diag::error(&self.file, "could not be read"));
                }
                Err(d)
            }
        }
    }

    // ---- typed readers: each reports a wrong type as an error and returns None ----

    pub fn expect(&mut self, key: &str, j: &J, want: &str) {
        self.error(
            j.line,
            format!("{key:?}: expected {want}, got {}", j.kind()),
        );
    }

    pub fn str(&mut self, key: &str, j: &J) -> Option<String> {
        match j.as_str() {
            Some(s) => Some(s.to_string()),
            None => {
                self.expect(key, j, "a string");
                None
            }
        }
    }

    pub fn nonempty_str(&mut self, key: &str, j: &J) -> Option<String> {
        let s = self.str(key, j)?;
        if s.is_empty() {
            self.error(j.line, format!("{key:?}: must not be empty"));
            return None;
        }
        Some(s)
    }

    pub fn bool(&mut self, key: &str, j: &J) -> Option<bool> {
        match j.as_bool() {
            Some(b) => Some(b),
            None => {
                self.expect(key, j, "true or false");
                None
            }
        }
    }

    pub fn num(&mut self, key: &str, j: &J) -> Option<f32> {
        match j.as_f64() {
            Some(n) => Some(n as f32),
            None => {
                self.expect(key, j, "a number");
                None
            }
        }
    }

    /// A number ≥ 0.
    pub fn px(&mut self, key: &str, j: &J) -> Option<f32> {
        let n = self.num(key, j)?;
        if n < 0.0 {
            self.error(j.line, format!("{key:?}: must be ≥ 0, got {n}"));
            return None;
        }
        Some(n)
    }

    /// A number in `lo..=hi`; out of range is clamped with a warning (the docs say these values are clamped).
    pub fn clamped(&mut self, key: &str, j: &J, lo: f32, hi: f32) -> Option<f32> {
        let n = self.num(key, j)?;
        if n < lo || n > hi {
            let c = n.clamp(lo, hi);
            self.warn(
                j.line,
                format!("{key:?}: {n} is outside {lo}..{hi}, using {c}"),
            );
            return Some(c);
        }
        Some(n)
    }

    pub fn rgba(&mut self, key: &str, j: &J) -> Option<Rgba> {
        let s = self.str(key, j)?;
        match Rgba::parse(&s) {
            Ok(c) => Some(c),
            Err(_) => {
                self.error(
                    j.line,
                    format!("{key:?}: invalid color {s:?} (want #rgb, #rrggbb or #rrggbbaa)"),
                );
                None
            }
        }
    }

    pub fn color_ref(&mut self, key: &str, j: &J) -> Option<ColorRef> {
        let s = self.str(key, j)?;
        match ColorRef::parse(&s) {
            Some(c) => Some(c),
            None => {
                self.error(
                    j.line,
                    format!(
                        "{key:?}: invalid color {s:?} (want a theme color name or #rrggbb[aa])"
                    ),
                );
                None
            }
        }
    }

    pub fn str_list(&mut self, key: &str, j: &J) -> Option<Vec<String>> {
        let Some(a) = j.as_array() else {
            self.expect(key, j, "an array of strings");
            return None;
        };
        let mut out = Vec::with_capacity(a.len());
        let mut ok = true;
        for item in a {
            match item.as_str() {
                Some(s) => out.push(s.to_string()),
                None => {
                    self.expect(key, item, "a string item");
                    ok = false;
                }
            }
        }
        ok.then_some(out)
    }

    /// `[a, b]` of numbers ≥ 0.
    pub fn pair(&mut self, key: &str, j: &J) -> Option<[f32; 2]> {
        match j.as_array() {
            Some([a, b]) => Some([self.px(key, a)?, self.px(key, b)?]),
            _ => {
                self.expect(key, j, "[a, b] (two numbers)");
                None
            }
        }
    }

    /// `n` (all sides) or `[vertical, horizontal]`.
    pub fn pad(&mut self, key: &str, j: &J) -> Option<[f32; 2]> {
        if j.as_array().is_some() {
            self.pair(key, j)
        } else if j.as_f64().is_some() {
            let n = self.px(key, j)?;
            Some([n, n])
        } else {
            self.expect(key, j, "a number or [vertical, horizontal]");
            None
        }
    }

    /// One of `allowed` (exact string).
    pub fn choice<'a>(&mut self, key: &str, j: &J, allowed: &'a [&'a str]) -> Option<&'a str> {
        let s = self.str(key, j)?;
        match allowed.iter().find(|a| **a == s) {
            Some(a) => Some(a),
            None => {
                self.error(
                    j.line,
                    format!("{key:?}: {s:?} is not one of {}", allowed.join(", ")),
                );
                None
            }
        }
    }

    pub fn theme_ref(&mut self, key: &str, j: &J) -> Option<ThemeRef> {
        if let Some(s) = j.as_str() {
            if s.is_empty() {
                self.error(j.line, format!("{key:?}: theme name must not be empty"));
                return None;
            }
            return Some(ThemeRef::Name(s.to_string()));
        }
        if j.members().is_none() {
            self.expect(key, j, "a theme name or {\"light\", \"dark\"}");
            return None;
        }
        let mut o = self.obj(key, j, "theme")?;
        if !o.has("light") || !o.has("dark") {
            self.error(
                j.line,
                format!("{key:?}: needs both \"light\" and \"dark\""),
            );
        }
        let light = o.take("light").and_then(|v| self.nonempty_str("light", v));
        let dark = o.take("dark").and_then(|v| self.nonempty_str("dark", v));
        o.finish(self);
        Some(ThemeRef::ByAppearance {
            light: light?,
            dark: dark?,
        })
    }

    /// `{token: color}`; values are hex or token names.
    pub fn color_map(&mut self, key: &str, j: &J) -> Option<Vec<(String, ColorRef)>> {
        let Some(members) = j.members() else {
            self.expect(key, j, "an object of colors");
            return None;
        };
        let mut out: Vec<(String, ColorRef)> = Vec::new();
        for m in members {
            if let Some(c) = self.color_ref(&m.key, &m.value) {
                out.retain(|(k, _)| *k != m.key);
                out.push((m.key.clone(), c));
            }
        }
        Some(out)
    }

    /// Starts reading an object: `what` names the object kind in unknown-key warnings.
    pub fn obj<'a>(&mut self, key: &str, j: &'a J, what: &'static str) -> Option<Obj<'a>> {
        match j.members() {
            Some(m) => Some(Obj::new(m, what, j.line)),
            None => {
                self.expect(key, j, "an object");
                None
            }
        }
    }
}

/// Reads an object's members, remembering which keys were used so the rest become `extra`.
pub(crate) struct Obj<'a> {
    pub members: &'a [Member],
    pub line: u32,
    used: Vec<bool>,
    /// Kept in `extra` like unknown keys, but never warned about ([`Obj::meta`]).
    quiet: Vec<bool>,
    what: &'static str,
}

/// Top-level document metadata herdr-app files carry (`"$schema"` for editors, `"version"` of the bundle):
/// kept in `extra`, never an unknown-key warning.
pub(crate) const META_KEYS: [&str; 2] = ["$schema", "version"];

impl<'a> Obj<'a> {
    pub fn new(members: &'a [Member], what: &'static str, line: u32) -> Self {
        Obj {
            members,
            line,
            used: vec![false; members.len()],
            quiet: vec![false; members.len()],
            what,
        }
    }

    /// The last member named `key`; marks every member with that name used.
    pub fn take(&mut self, key: &str) -> Option<&'a J> {
        let mut found = None;
        for (i, m) in self.members.iter().enumerate() {
            if m.key == key {
                self.used[i] = true;
                found = Some(&m.value);
            }
        }
        found
    }

    /// Marks [`META_KEYS`] as known: they stay in `extra` (`finish`) without a warning. For a document's top
    /// level only (a layout's root node, mod.json).
    pub fn meta(&mut self) {
        for (i, m) in self.members.iter().enumerate() {
            if META_KEYS.contains(&m.key.as_str()) {
                self.quiet[i] = true;
            }
        }
    }

    /// Line of the (last) member named `key`, else the object's line.
    pub fn key_line(&self, key: &str) -> u32 {
        self.members
            .iter()
            .rev()
            .find(|m| m.key == key)
            .map_or(self.line, |m| m.line)
    }

    pub fn has(&self, key: &str) -> bool {
        self.members.iter().any(|m| m.key == key)
    }

    /// Warns about duplicate keys and unknown keys (once per kind+key per file); returns the unknown ones.
    pub fn finish(self, ctx: &mut Ctx) -> Map<String, Value> {
        let mut seen = HashSet::new();
        for m in self.members.iter().rev() {
            if !seen.insert(m.key.as_str()) {
                ctx.warn(
                    m.line,
                    format!("duplicate key {:?}: the last one wins", m.key),
                );
            }
        }
        let mut extra = Map::new();
        for ((m, used), quiet) in self.members.iter().zip(&self.used).zip(&self.quiet) {
            if !used && *quiet {
                extra.insert(m.key.clone(), m.value.to_value());
            } else if !used {
                ctx.warn_once(
                    format!("{}\u{0}{}", self.what, m.key),
                    m.line,
                    format!("unknown {} key {:?} (kept, ignored)", self.what, m.key),
                );
                extra.insert(m.key.clone(), m.value.to_value());
            }
        }
        extra
    }
}

/// Helper: the value as plain JSON, for `props`/`args` blobs.
pub(crate) fn object_value(ctx: &mut Ctx, key: &str, j: &J) -> Option<Map<String, Value>> {
    match (&j.v, j.to_value()) {
        (JV::Obj(_), Value::Object(m)) => Some(m),
        _ => {
            ctx.expect(key, j, "an object");
            None
        }
    }
}
