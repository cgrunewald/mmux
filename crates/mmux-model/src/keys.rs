//! Keys, chords and key notation (§13).
//!
//! Notations accepted:
//! - herdr: `ctrl+alt+h`, `prefix+h`, `cmd+k`, `ctrl+alt+1..9` (range)
//! - aerospace: `ctrl-alt-h`, `alt-shift-semicolon`, `prefix-r`
//! - sequences: whitespace separated chords, `prefix+w n`, `g g`
//! - ctl / vim-ish: `<C-s>h`, `<D-k>spl<CR>` ([`parse_ctl_keys`])

use std::fmt;

use serde::{Deserialize, Serialize};

/// Modifier set. Serialised as a list of names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Mods(pub u8);

impl Mods {
    pub const NONE: Mods = Mods(0);
    pub const CTRL: Mods = Mods(1);
    pub const ALT: Mods = Mods(2);
    pub const SHIFT: Mods = Mods(4);
    pub const CMD: Mods = Mods(8);

    pub const fn contains(self, o: Mods) -> bool {
        self.0 & o.0 == o.0
    }
    pub const fn union(self, o: Mods) -> Mods {
        Mods(self.0 | o.0)
    }
    pub const fn without(self, o: Mods) -> Mods {
        Mods(self.0 & !o.0)
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn ctrl(self) -> bool {
        self.contains(Self::CTRL)
    }
    pub fn alt(self) -> bool {
        self.contains(Self::ALT)
    }
    pub fn shift(self) -> bool {
        self.contains(Self::SHIFT)
    }
    pub fn cmd(self) -> bool {
        self.contains(Self::CMD)
    }
    pub fn names(self) -> Vec<&'static str> {
        let mut v = vec![];
        if self.ctrl() {
            v.push("ctrl");
        }
        if self.alt() {
            v.push("alt");
        }
        if self.shift() {
            v.push("shift");
        }
        if self.cmd() {
            v.push("cmd");
        }
        v
    }
    pub fn from_name(s: &str) -> Option<Mods> {
        Some(match s.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "c" => Self::CTRL,
            "alt" | "opt" | "option" | "a" | "m" | "meta" => Self::ALT,
            "shift" | "s" => Self::SHIFT,
            "cmd" | "command" | "super" | "d" => Self::CMD,
            _ => return None,
        })
    }
}

impl std::ops::BitOr for Mods {
    type Output = Mods;
    fn bitor(self, o: Mods) -> Mods {
        self.union(o)
    }
}

impl Serialize for Mods {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.names().serialize(s)
    }
}
impl<'de> Deserialize<'de> for Mods {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v: Vec<String> = Vec::deserialize(d)?;
        let mut m = Mods::NONE;
        for n in v {
            m = m | Mods::from_name(&n).ok_or_else(|| serde::de::Error::custom(format!("bad modifier {n}")))?;
        }
        Ok(m)
    }
}

/// A non-modifier key. Printable keys are stored as their unshifted lowercase char.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Esc,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

impl Key {
    /// Parse a key name (both notations). Returns None for unknown names.
    pub fn from_name(s: &str) -> Option<Key> {
        let l = s.to_ascii_lowercase();
        let k = match l.as_str() {
            "space" | "spc" => Key::Space,
            "enter" | "return" | "cr" | "ret" => Key::Enter,
            "esc" | "escape" => Key::Esc,
            "tab" => Key::Tab,
            "backspace" | "bs" => Key::Backspace,
            "delete" | "del" | "forwarddelete" => Key::Delete,
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" => Key::PageUp,
            "pagedown" | "pgdn" => Key::PageDown,
            "backslash" => Key::Char('\\'),
            "minus" => Key::Char('-'),
            "equal" | "equals" => Key::Char('='),
            "plus" => Key::Char('+'),
            "comma" => Key::Char(','),
            "period" | "dot" => Key::Char('.'),
            "slash" => Key::Char('/'),
            "semicolon" => Key::Char(';'),
            "quote" | "apostrophe" => Key::Char('\''),
            "backtick" | "grave" | "backquote" => Key::Char('`'),
            "leftsquarebracket" | "bracketleft" | "leftbracket" | "lbracket" => Key::Char('['),
            "rightsquarebracket" | "bracketright" | "rightbracket" | "rbracket" => Key::Char(']'),
            "lt" => Key::Char('<'),
            _ => {
                if let Some(n) = l.strip_prefix('f') {
                    if let Ok(n) = n.parse::<u8>() {
                        if (1..=20).contains(&n) {
                            return Some(Key::F(n));
                        }
                    }
                }
                let mut it = s.chars();
                let c = it.next()?;
                if it.next().is_some() {
                    return None;
                }
                if c.is_whitespace() || c.is_control() {
                    return None;
                }
                Key::Char(c.to_ascii_lowercase())
            }
        };
        Some(k)
    }

    /// Canonical name (herdr notation).
    pub fn name(&self) -> String {
        match self {
            Key::Char(c) => match c {
                '\\' => "backslash".into(),
                '-' => "minus".into(),
                '=' => "equal".into(),
                '+' => "plus".into(),
                ',' => "comma".into(),
                '.' => "period".into(),
                '/' => "slash".into(),
                ';' => "semicolon".into(),
                '\'' => "quote".into(),
                '`' => "backtick".into(),
                '[' => "bracketleft".into(),
                ']' => "bracketright".into(),
                c => c.to_string(),
            },
            Key::Space => "space".into(),
            Key::Enter => "enter".into(),
            Key::Esc => "esc".into(),
            Key::Tab => "tab".into(),
            Key::Backspace => "backspace".into(),
            Key::Delete => "delete".into(),
            Key::Up => "up".into(),
            Key::Down => "down".into(),
            Key::Left => "left".into(),
            Key::Right => "right".into(),
            Key::Home => "home".into(),
            Key::End => "end".into(),
            Key::PageUp => "pageup".into(),
            Key::PageDown => "pagedown".into(),
            Key::F(n) => format!("f{n}"),
        }
    }

    /// macOS-style glyph (⌃S h, ⌘K).
    pub fn glyph(&self) -> String {
        match self {
            Key::Char(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase().to_string(),
            Key::Char(c) => c.to_string(),
            Key::Space => "space".into(),
            Key::Enter => "↩".into(),
            Key::Esc => "esc".into(),
            Key::Tab => "⇥".into(),
            Key::Backspace => "⌫".into(),
            Key::Delete => "⌦".into(),
            Key::Up => "↑".into(),
            Key::Down => "↓".into(),
            Key::Left => "←".into(),
            Key::Right => "→".into(),
            Key::Home => "↖".into(),
            Key::End => "↘".into(),
            Key::PageUp => "⇞".into(),
            Key::PageDown => "⇟".into(),
            Key::F(n) => format!("F{n}"),
        }
    }
}

/// One key press: modifiers + key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Chord {
    pub mods: Mods,
    pub key: Key,
}

impl Chord {
    pub const fn new(mods: Mods, key: Key) -> Self {
        Chord { mods, key }
    }
    pub const fn plain(key: Key) -> Self {
        Chord { mods: Mods::NONE, key }
    }
    pub fn ch(c: char) -> Self {
        let (c, shift) = unshift(c);
        Chord { mods: if shift { Mods::SHIFT } else { Mods::NONE }, key: Key::Char(c) }
    }
    /// Canonical herdr notation `ctrl+alt+h`.
    pub fn notation(&self) -> String {
        let mut parts: Vec<String> = self.mods.names().into_iter().map(String::from).collect();
        parts.push(self.key.name());
        parts.join("+")
    }
    /// Short glyph form used in the UI: `⌃S`, `⌃⌥H`, `⌘K`, `h` (plain letters stay lowercase).
    pub fn glyph(&self) -> String {
        let mut s = String::new();
        if self.mods.ctrl() {
            s.push('⌃');
        }
        if self.mods.alt() {
            s.push('⌥');
        }
        if self.mods.shift() {
            s.push('⇧');
        }
        if self.mods.cmd() {
            s.push('⌘');
        }
        if self.mods.is_empty() {
            match self.key {
                Key::Char(c) => s.push(c),
                k => s.push_str(&k.glyph()),
            }
        } else {
            s.push_str(&self.key.glyph());
        }
        s
    }

    /// Legacy terminal bytes for this chord (used by `send-keys`/`send-prefix`; real
    /// pass-through keys are encoded by libghostty-vt, which knows the pane's modes).
    pub fn legacy_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.mods.alt() {
            out.push(0x1b);
        }
        match self.key {
            Key::Char(c) => {
                if self.mods.ctrl() {
                    let b = match c {
                        'a'..='z' => (c as u8) - b'a' + 1,
                        '@' | ' ' | '2' => 0,
                        '[' | '3' => 0x1b,
                        '\\' | '4' => 0x1c,
                        ']' | '5' => 0x1d,
                        '^' | '6' => 0x1e,
                        '_' | '-' | '7' | '/' => 0x1f,
                        '8' | '?' => 0x7f,
                        c => {
                            let mut b = [0; 4];
                            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                            return out;
                        }
                    };
                    out.push(b);
                } else {
                    let c = if self.mods.shift() { shifted(c) } else { c };
                    let mut b = [0; 4];
                    out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                }
            }
            Key::Space => out.push(if self.mods.ctrl() { 0 } else { b' ' }),
            Key::Enter => out.push(b'\r'),
            Key::Esc => out.push(0x1b),
            Key::Tab => {
                if self.mods.shift() {
                    out.extend_from_slice(b"\x1b[Z")
                } else {
                    out.push(b'\t')
                }
            }
            Key::Backspace => out.push(0x7f),
            Key::Delete => out.extend_from_slice(b"\x1b[3~"),
            Key::Up => out.extend_from_slice(b"\x1b[A"),
            Key::Down => out.extend_from_slice(b"\x1b[B"),
            Key::Right => out.extend_from_slice(b"\x1b[C"),
            Key::Left => out.extend_from_slice(b"\x1b[D"),
            Key::Home => out.extend_from_slice(b"\x1b[H"),
            Key::End => out.extend_from_slice(b"\x1b[F"),
            Key::PageUp => out.extend_from_slice(b"\x1b[5~"),
            Key::PageDown => out.extend_from_slice(b"\x1b[6~"),
            Key::F(n) => {
                let s = match n {
                    1 => "\x1bOP".to_string(),
                    2 => "\x1bOQ".to_string(),
                    3 => "\x1bOR".to_string(),
                    4 => "\x1bOS".to_string(),
                    5 => "\x1b[15~".to_string(),
                    6..=8 => format!("\x1b[{}~", n + 11),
                    9..=12 => format!("\x1b[{}~", n + 11),
                    _ => String::new(),
                };
                out.extend_from_slice(s.as_bytes());
            }
        }
        out
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.notation())
    }
}

/// US-layout unshift: 'H' -> ('h', true), '!' -> ('1', true).
pub fn unshift(c: char) -> (char, bool) {
    if c.is_ascii_uppercase() {
        return (c.to_ascii_lowercase(), true);
    }
    let u = match c {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        '~' => '`',
        _ => return (c, false),
    };
    (u, true)
}

/// US-layout shift.
pub fn shifted(c: char) -> char {
    if c.is_ascii_lowercase() {
        return c.to_ascii_uppercase();
    }
    match c {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        c => c,
    }
}

/// One element of a configured key sequence: the configured prefix, or a chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeqItem {
    Prefix,
    Chord(Chord),
}

/// Which separators to accept (`[keys] key_notation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notation {
    #[default]
    Both,
    Herdr,
    Aerospace,
}

/// A parsed key spec, possibly with a trailing range (`ctrl+alt+1..9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySpec {
    /// Sequence with the ranged key left out of the last chord if `range` is set.
    pub seq: Vec<SeqItem>,
    /// For ranges: (mods of the last chord, list of keys) – one binding per key.
    pub range: Option<(Mods, Vec<char>)>,
}

impl KeySpec {
    /// Expand to (sequence, Some(range-arg)) list.
    pub fn expand(&self) -> Vec<(Vec<SeqItem>, Option<String>)> {
        match &self.range {
            None => vec![(self.seq.clone(), None)],
            Some((mods, keys)) => keys
                .iter()
                .map(|c| {
                    let mut s = self.seq.clone();
                    s.push(SeqItem::Chord(Chord::new(*mods, Key::Char(*c))));
                    (s, Some(c.to_string()))
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct KeyParseError {
    pub message: String,
    /// byte offset into the spec string where the problem is
    pub offset: usize,
}

fn kerr(offset: usize, message: impl Into<String>) -> KeyParseError {
    KeyParseError { message: message.into(), offset }
}

/// Parse a key spec: sequence of whitespace-separated chords; each chord either
/// `+`- or `-`-separated; `prefix` token allowed as first modifier-like element.
pub fn parse_key_spec(spec: &str, notation: Notation) -> Result<KeySpec, KeyParseError> {
    let mut seq = Vec::new();
    let mut range = None;
    let mut toks = Vec::new();
    // tokenize by whitespace, tracking offsets
    let mut start = None;
    for (i, c) in spec.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                toks.push((s, &spec[s..i]));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        toks.push((s, &spec[s..]));
    }
    if toks.is_empty() {
        return Err(kerr(0, "empty key"));
    }
    let n = toks.len();
    for (ti, (off, tok)) in toks.into_iter().enumerate() {
        if range.is_some() {
            return Err(kerr(off, "a range must be the last key of a sequence"));
        }
        let parts = split_chord(tok, notation).map_err(|m| kerr(off, m))?;
        let mut mods = Mods::NONE;
        let last = parts.len() - 1;
        for (pi, p) in parts.iter().enumerate() {
            if pi == last {
                if let Some((a, b)) = p.split_once("..") {
                    let (a, b) = (single_char(a), single_char(b));
                    match (a, b) {
                        (Some(a), Some(b))
                            if a <= b
                                && ((a.is_ascii_digit() && b.is_ascii_digit())
                                    || (a.is_ascii_lowercase() && b.is_ascii_lowercase())
                                    || (a.is_ascii_uppercase() && b.is_ascii_uppercase())) =>
                        {
                            let keys: Vec<char> = (a..=b).map(|c| c.to_ascii_lowercase()).collect();
                            range = Some((mods, keys));
                            let _ = ti == n - 1;
                        }
                        _ => return Err(kerr(off, format!("bad range `{p}` (use 1..9 or a..z)"))),
                    }
                } else {
                    let key = Key::from_name(p).ok_or_else(|| kerr(off, format!("unknown key `{p}`")))?;
                    let (key, extra) = match key {
                        Key::Char(_) if p.chars().count() == 1 => {
                            let (u, sh) = unshift(p.chars().next().unwrap_or(' '));
                            (Key::Char(u), if sh { Mods::SHIFT } else { Mods::NONE })
                        }
                        Key::Char(c) => {
                            let (u, sh) = unshift(c);
                            (Key::Char(u), if sh { Mods::SHIFT } else { Mods::NONE })
                        }
                        k => (k, Mods::NONE),
                    };
                    seq.push(SeqItem::Chord(Chord::new(mods | extra, key)));
                }
            } else if p.eq_ignore_ascii_case("prefix") {
                if pi != 0 || !mods.is_empty() {
                    return Err(kerr(off, "`prefix` must come first in a chord"));
                }
                seq.push(SeqItem::Prefix);
            } else {
                let m = Mods::from_name(p).filter(|_| p.len() > 1).ok_or_else(|| kerr(off, format!("unknown modifier `{p}`")))?;
                if mods.contains(m) {
                    return Err(kerr(off, format!("duplicate modifier `{p}`")));
                }
                mods = mods | m;
            }
        }
    }
    Ok(KeySpec { seq, range })
}

fn single_char(s: &str) -> Option<char> {
    let mut it = s.chars();
    let c = it.next()?;
    if it.next().is_some() {
        None
    } else {
        Some(c)
    }
}

fn split_chord(tok: &str, notation: Notation) -> Result<Vec<String>, String> {
    if tok == "prefix" {
        return Err("`prefix` needs a key after it (prefix+h)".into());
    }
    // `+` anywhere but the last char (`ctrl++` is ctrl and `+`); char-wise: a key may be any Unicode char
    let has_plus = tok.char_indices().any(|(i, c)| c == '+' && i + 1 < tok.len());
    let sep = match notation {
        Notation::Herdr => '+',
        Notation::Aerospace => '-',
        Notation::Both => {
            if has_plus {
                '+'
            } else {
                '-'
            }
        }
    };
    if tok.chars().count() == 1 {
        return Ok(vec![tok.to_string()]);
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = tok.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == sep {
            if cur.is_empty() {
                // separator char used as the key itself, e.g. `ctrl++` / `alt--`
                if i == chars.len() - 1 {
                    cur.push(c);
                    i += 1;
                    continue;
                }
                return Err(format!("empty part in `{tok}`"));
            }
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if cur.is_empty() {
        return Err(format!("`{tok}` ends with a separator"));
    }
    parts.push(cur);
    // Aerospace's `-`: a range like 1..9 contains no '-', fine.
    Ok(parts)
}

/// Parse a `mmux ctl keys` string (`<C-s>h`, `<D-k>spl<CR>`, `<lt>`).
pub fn parse_ctl_keys(s: &str) -> Result<Vec<Chord>, KeyParseError> {
    let mut out = Vec::new();
    let mut i = 0;
    let b: Vec<(usize, char)> = s.char_indices().collect();
    while i < b.len() {
        let (off, c) = b[i];
        if c == '<' {
            if let Some(j) = b[i..].iter().position(|(_, c)| *c == '>') {
                let inner: String = b[i + 1..i + j].iter().map(|(_, c)| *c).collect();
                if !inner.is_empty() {
                    out.push(parse_vim_chord(&inner).map_err(|m| kerr(off, m))?);
                    i += j + 1;
                    continue;
                }
            }
        }
        out.push(Chord::ch(c));
        i += 1;
    }
    Ok(out)
}

fn parse_vim_chord(inner: &str) -> Result<Chord, String> {
    let parts: Vec<&str> = inner.split('-').collect();
    let (key, mods) = if inner.ends_with("--") {
        ("-", &parts[..parts.len() - 2])
    } else {
        (parts[parts.len() - 1], &parts[..parts.len() - 1])
    };
    let mut m = Mods::NONE;
    for p in mods {
        m = m | Mods::from_name(p).ok_or_else(|| format!("unknown modifier `{p}` in <{inner}>"))?;
    }
    let mut k = Key::from_name(key).ok_or_else(|| format!("unknown key `{key}` in <{inner}>"))?;
    if let Key::Char(c) = k {
        let orig = if key.chars().count() == 1 { key.chars().next().unwrap_or(c) } else { c };
        let (u, s) = unshift(orig);
        k = Key::Char(u);
        if s && !m.ctrl() {
            m = m | Mods::SHIFT;
        }
    }
    Ok(Chord::new(m, k))
}

/// How a [`KeyEvent`] maps to a [`Chord`] (`[keys] layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyLayout {
    /// Match by physical position (macOS ANSI keycode), qwerty names.
    #[default]
    Keycode,
    /// Match by the produced character.
    Char,
}

/// Raw key event from Swift (`core.key_event`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyEvent {
    /// macOS virtual keycode (kVK_*).
    pub keycode: u16,
    /// `charactersIgnoringModifiers` (may be empty).
    pub chars: String,
    pub mods: Mods,
    pub repeat: bool,
}

impl KeyEvent {
    /// Build an event as the keyboard would produce it for a chord (tests, `ctl keys`).
    pub fn from_chord(c: Chord) -> KeyEvent {
        let keycode = keycode_for(c.key).unwrap_or(0xFFFF);
        let chars = match c.key {
            Key::Char(ch) => {
                if c.mods.shift() {
                    shifted(ch).to_string()
                } else {
                    ch.to_string()
                }
            }
            Key::Space => " ".into(),
            Key::Enter => "\r".into(),
            Key::Tab => "\t".into(),
            Key::Esc => "\x1b".into(),
            _ => String::new(),
        };
        KeyEvent { keycode, chars, mods: c.mods, repeat: false }
    }

    /// Map to a chord. Keycode layout looks the key up by position; falls back to chars.
    pub fn to_chord(&self, layout: KeyLayout) -> Option<Chord> {
        let by_code = key_for_keycode(self.keycode);
        let by_char = || -> Option<(Key, bool)> {
            let mut it = self.chars.chars();
            let c = it.next()?;
            if it.next().is_some() {
                return None;
            }
            match c {
                ' ' => Some((Key::Space, false)),
                '\r' | '\n' => Some((Key::Enter, false)),
                '\t' => Some((Key::Tab, false)),
                '\x1b' => Some((Key::Esc, false)),
                '\x7f' | '\x08' => Some((Key::Backspace, false)),
                c if c.is_control() => None,
                c => {
                    let (u, s) = unshift(c);
                    Some((Key::Char(u), s))
                }
            }
        };
        let (key, implied_shift) = match layout {
            KeyLayout::Keycode => match by_code {
                Some(k) => (k, false),
                None => by_char()?,
            },
            KeyLayout::Char => match by_char() {
                Some(v) => v,
                None => (by_code?, false),
            },
        };
        let mods = if implied_shift { self.mods | Mods::SHIFT } else { self.mods };
        Some(Chord::new(mods, key))
    }
}

const KEYCODES: &[(u16, Key)] = &[
    (0, Key::Char('a')),
    (1, Key::Char('s')),
    (2, Key::Char('d')),
    (3, Key::Char('f')),
    (4, Key::Char('h')),
    (5, Key::Char('g')),
    (6, Key::Char('z')),
    (7, Key::Char('x')),
    (8, Key::Char('c')),
    (9, Key::Char('v')),
    (11, Key::Char('b')),
    (12, Key::Char('q')),
    (13, Key::Char('w')),
    (14, Key::Char('e')),
    (15, Key::Char('r')),
    (16, Key::Char('y')),
    (17, Key::Char('t')),
    (18, Key::Char('1')),
    (19, Key::Char('2')),
    (20, Key::Char('3')),
    (21, Key::Char('4')),
    (22, Key::Char('6')),
    (23, Key::Char('5')),
    (24, Key::Char('=')),
    (25, Key::Char('9')),
    (26, Key::Char('7')),
    (27, Key::Char('-')),
    (28, Key::Char('8')),
    (29, Key::Char('0')),
    (30, Key::Char(']')),
    (31, Key::Char('o')),
    (32, Key::Char('u')),
    (33, Key::Char('[')),
    (34, Key::Char('i')),
    (35, Key::Char('p')),
    (36, Key::Enter),
    (37, Key::Char('l')),
    (38, Key::Char('j')),
    (39, Key::Char('\'')),
    (40, Key::Char('k')),
    (41, Key::Char(';')),
    (42, Key::Char('\\')),
    (43, Key::Char(',')),
    (44, Key::Char('/')),
    (45, Key::Char('n')),
    (46, Key::Char('m')),
    (47, Key::Char('.')),
    (48, Key::Tab),
    (49, Key::Space),
    (50, Key::Char('`')),
    (51, Key::Backspace),
    (53, Key::Esc),
    (76, Key::Enter),
    (96, Key::F(5)),
    (97, Key::F(6)),
    (98, Key::F(7)),
    (99, Key::F(3)),
    (100, Key::F(8)),
    (101, Key::F(9)),
    (103, Key::F(11)),
    (109, Key::F(10)),
    (111, Key::F(12)),
    (115, Key::Home),
    (116, Key::PageUp),
    (117, Key::Delete),
    (118, Key::F(4)),
    (119, Key::End),
    (120, Key::F(2)),
    (121, Key::PageDown),
    (122, Key::F(1)),
    (123, Key::Left),
    (124, Key::Right),
    (125, Key::Down),
    (126, Key::Up),
];

pub fn key_for_keycode(code: u16) -> Option<Key> {
    KEYCODES.iter().find(|(c, _)| *c == code).map(|(_, k)| *k)
}

pub fn keycode_for(key: Key) -> Option<u16> {
    KEYCODES.iter().find(|(_, k)| *k == key).map(|(c, _)| *c)
}

/// Render a sequence for the UI given the prefix chord: `⌃S h`, `⌃⌥H`, `⌃S w n`.
pub fn seq_glyph(seq: &[Chord]) -> String {
    seq.iter().map(|c| c.glyph()).collect::<Vec<_>>().join(" ")
}

/// Render a sequence in canonical notation: `ctrl+s h`.
pub fn seq_notation(seq: &[Chord]) -> String {
    seq.iter().map(|c| c.notation()).collect::<Vec<_>>().join(" ")
}

/// Parse a palette "key lookup" query: `⌃S h`, `ctrl+s h`, `<C-s>h`, `prefix h`.
pub fn parse_lookup_query(q: &str, prefix: Chord) -> Option<Vec<Chord>> {
    let q = q.trim();
    if q.is_empty() {
        return None;
    }
    if q.starts_with('<') {
        let v = parse_ctl_keys(q).ok()?;
        return if v.is_empty() { None } else { Some(v) };
    }
    if q.contains(['⌃', '⌥', '⌘', '⇧']) {
        let mut out = Vec::new();
        for tok in q.split_whitespace() {
            let mut mods = Mods::NONE;
            let mut rest = String::new();
            for c in tok.chars() {
                match c {
                    '⌃' => mods = mods | Mods::CTRL,
                    '⌥' => mods = mods | Mods::ALT,
                    '⌘' => mods = mods | Mods::CMD,
                    '⇧' => mods = mods | Mods::SHIFT,
                    c => rest.push(c),
                }
            }
            let key = Key::from_name(&rest)?;
            out.push(Chord::new(mods, key));
        }
        return Some(out);
    }
    // herdr/aerospace notation; requires at least one modifier or prefix to avoid
    // treating plain words as keys.
    if !(q.contains('+') || q.starts_with("prefix")) {
        return None;
    }
    let q = q.replacen("prefix ", "prefix+", 1);
    let spec = parse_key_spec(&q, Notation::Both).ok()?;
    if spec.range.is_some() {
        return None;
    }
    Some(
        spec.seq
            .into_iter()
            .map(|s| match s {
                SeqItem::Prefix => prefix,
                SeqItem::Chord(c) => c,
            })
            .collect(),
    )
}
