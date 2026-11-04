//! `keys.json` (+ `keys.macos.json`) (INVENTORY §1.6, AG:712-763).
//!
//! `{ "global"|"terminal"|"layout:<name>"|"mod:<name>": { "<keystroke>": action } }`.
//! Actions: `"name"`, `"name:value"` (value fills the first argument), `"send:<text>"`, `"terminal"`, or
//! `{ "command", "args"? }`. `"<mod>.<command>"` strings parse as [`Action::Command`] too: telling a mod
//! command from an app command needs the command table, so the dispatcher decides (h09).
//!
//! Keystrokes: GPUI spelling, `ctrl-shift-t`, `cmd-alt-]`, `cmd--`; space-separated chords form a sequence.
//! Decisions: an unknown section is kept and warned; a bad keystroke or action is an error.
//! [`KeysFile::merge`]: a later file (the macOS one) replaces equal (section, keystroke) bindings.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json::J;
use super::{object_value, parse_doc, Ctx, ParseResult};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Global,
    Terminal,
    Layout(String),
    Mod(String),
    /// Not a documented section; kept so nothing is lost, never matched.
    Other(String),
}

impl Scope {
    pub fn parse(s: &str) -> Scope {
        match s {
            "global" => Scope::Global,
            "terminal" => Scope::Terminal,
            _ => match s.split_once(':') {
                Some(("layout", n)) if !n.is_empty() => Scope::Layout(n.to_string()),
                Some(("mod", n)) if !n.is_empty() => Scope::Mod(n.to_string()),
                _ => Scope::Other(s.to_string()),
            },
        }
    }

    pub fn name(&self) -> String {
        match self {
            Scope::Global => "global".into(),
            Scope::Terminal => "terminal".into(),
            Scope::Layout(n) => format!("layout:{n}"),
            Scope::Mod(n) => format!("mod:{n}"),
            Scope::Other(s) => s.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyMods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    pub function: bool,
}

/// One keystroke: modifiers + key name (`t`, `]`, `-`, `enter`, `f5`, `pageup`, …), key lowercased.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Chord {
    pub mods: KeyMods,
    pub key: String,
}

impl Chord {
    /// `ctrl-shift-t` → {ctrl, shift} + `t`. Modifier aliases: `alt`/`option`, `cmd`/`super`/`win`/`meta`, `fn`.
    pub fn parse(s: &str) -> Option<Chord> {
        let mut mods = KeyMods::default();
        let mut rest = s;
        while let Some((head, tail)) = rest.split_once('-') {
            if tail.is_empty() {
                break; // `cmd--`'s last `-` is the key
            }
            match head.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" | "option" => mods.alt = true,
                "shift" => mods.shift = true,
                "cmd" | "super" | "win" | "meta" | "platform" => mods.cmd = true,
                "fn" | "function" => mods.function = true,
                _ => break,
            }
            rest = tail;
        }
        if rest.is_empty() || rest.chars().any(char::is_whitespace) {
            return None;
        }
        // `cmd-shift-x`, not a modifier word left over as a key with its own `-` (e.g. `ctrl-bogus-x`).
        if rest.len() > 1 && rest.contains('-') {
            return None;
        }
        Some(Chord {
            mods,
            key: rest.to_ascii_lowercase(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// `"tab.new"` / `"pane.split:right"` (`arg` fills the first argument) / `"tmux-prefix.send-prefix"`.
    Command { name: String, arg: Option<String> },
    /// `{ "command", "args" }`.
    CommandArgs {
        name: String,
        args: Map<String, Value>,
    },
    /// `"send:<text>"`: typed into the terminal.
    Send(String),
    /// `"terminal"`: the program gets the key.
    Terminal,
}

impl Action {
    pub fn parse_str(s: &str) -> Option<Action> {
        if s == "terminal" {
            return Some(Action::Terminal);
        }
        if let Some(t) = s.strip_prefix("send:") {
            return Some(Action::Send(t.to_string()));
        }
        let (name, arg) = match s.split_once(':') {
            Some((n, a)) => (n, Some(a.to_string())),
            None => (s, None),
        };
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return None;
        }
        Some(Action::Command {
            name: name.to_string(),
            arg,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    /// As written (`cmd-shift-]`).
    pub keys: String,
    /// One chord, or a sequence for space-separated keystrokes.
    pub chords: Vec<Chord>,
    pub action: Action,
    /// Line in the file it came from (0 = unknown).
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub scope: Scope,
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct KeysFile {
    /// File order.
    pub sections: Vec<Section>,
}

impl KeysFile {
    pub fn section(&self, scope: &Scope) -> Option<&Section> {
        self.sections.iter().find(|s| &s.scope == scope)
    }

    /// The action bound to `chords` in `scope`.
    pub fn lookup(&self, scope: &Scope, chords: &[Chord]) -> Option<&Action> {
        self.section(scope)?
            .bindings
            .iter()
            .find(|b| b.chords == chords)
            .map(|b| &b.action)
    }

    /// `top` over `self`: same (scope, chords) → replaced in place; new ones appended.
    pub fn merge(&mut self, top: &KeysFile) {
        for ts in &top.sections {
            let idx = match self.sections.iter().position(|s| s.scope == ts.scope) {
                Some(i) => i,
                None => {
                    self.sections.push(Section {
                        scope: ts.scope.clone(),
                        bindings: Vec::new(),
                    });
                    self.sections.len() - 1
                }
            };
            let sec = &mut self.sections[idx];
            for b in &ts.bindings {
                match sec.bindings.iter_mut().find(|x| x.chords == b.chords) {
                    Some(x) => *x = b.clone(),
                    None => sec.bindings.push(b.clone()),
                }
            }
        }
    }
}

pub fn parse_chords(keys: &str) -> Option<Vec<Chord>> {
    let v: Option<Vec<Chord>> = keys
        .split(' ')
        .filter(|s| !s.is_empty())
        .map(Chord::parse)
        .collect();
    v.filter(|v| !v.is_empty())
}

pub fn parse(file: &str, text: &str) -> ParseResult<KeysFile> {
    parse_doc(file, text, |ctx, doc| {
        let Some(members) = doc.members() else {
            ctx.expect("keys", doc, "an object of sections");
            return None;
        };
        let mut f = KeysFile::default();
        for m in members {
            let scope = Scope::parse(&m.key);
            if let Scope::Other(s) = &scope {
                ctx.warn_once(
                    format!("section\u{0}{s}"),
                    m.line,
                    format!("unknown section {s:?} (want global, terminal, layout:<name> or mod:<name>; kept, ignored)"),
                );
            }
            let Some(bms) = m.value.members() else {
                ctx.expect(&m.key, &m.value, "an object of key bindings");
                continue;
            };
            let mut bindings: Vec<Binding> = Vec::new();
            for b in bms {
                let Some(chords) = parse_chords(&b.key) else {
                    ctx.error(
                        b.line,
                        format!("invalid keystroke {:?} (want e.g. \"ctrl-shift-t\")", b.key),
                    );
                    continue;
                };
                let Some(action) = action(ctx, &b.key, &b.value) else {
                    continue;
                };
                if let Some(old) = bindings.iter_mut().find(|x| x.chords == chords) {
                    ctx.warn(
                        b.line,
                        format!(
                            "{:?} is bound twice in {:?}: the last one wins",
                            b.key, m.key
                        ),
                    );
                    *old = Binding {
                        keys: b.key.clone(),
                        chords,
                        action,
                        line: b.line,
                    };
                } else {
                    bindings.push(Binding {
                        keys: b.key.clone(),
                        chords,
                        action,
                        line: b.line,
                    });
                }
            }
            match f.sections.iter_mut().find(|s| s.scope == scope) {
                Some(s) => {
                    ctx.warn(
                        m.line,
                        format!(
                            "duplicate section {:?}: merged, the last binding wins",
                            m.key
                        ),
                    );
                    let top = KeysFile {
                        sections: vec![Section {
                            scope: scope.clone(),
                            bindings,
                        }],
                    };
                    let mut tmp = KeysFile {
                        sections: vec![s.clone()],
                    };
                    tmp.merge(&top);
                    *s = tmp.sections.remove(0);
                }
                None => f.sections.push(Section { scope, bindings }),
            }
        }
        Some(f)
    })
}

fn action(ctx: &mut Ctx, key: &str, j: &J) -> Option<Action> {
    if let Some(s) = j.as_str() {
        let a = Action::parse_str(s);
        if a.is_none() {
            ctx.error(j.line, format!("{key:?}: invalid action {s:?}"));
        }
        return a;
    }
    if j.members().is_none() {
        ctx.expect(key, j, "an action string or {\"command\", \"args\"}");
        return None;
    }
    let mut o = ctx.obj(key, j, "binding")?;
    let name = match o.take("command") {
        Some(c) => ctx.nonempty_str("command", c),
        None => {
            ctx.error(j.line, format!("{key:?}: binding object needs \"command\""));
            None
        }
    };
    let args = match o.take("args") {
        Some(a) => object_value(ctx, "args", a),
        None => Some(Map::new()),
    };
    o.finish(ctx);
    Some(Action::CommandArgs {
        name: name?,
        args: args?,
    })
}
