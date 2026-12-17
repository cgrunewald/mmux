//! Keymap compilation and the key engine (§13 "Engine rules", "Prefix ergonomics",
//! nested-mux passthrough).
//!
//! Both config forms compile to [`Binding`] { mode, seq, when, commands }.
//! The engine is driven by [`Engine::key_event`] and [`Engine::tick`] (explicit time).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::command::{self, Command, Group};
use crate::config::{BindingKind, Config, Diagnostic, Loc, PassthroughSpec, RawBinding};
use crate::expr::{self, Context, Expr, Schema};
use crate::keys::{self, Chord, Key, KeyEvent, KeyLayout, Mods, Notation, SeqItem};

#[derive(Debug, Clone)]
pub struct Binding {
    pub mode: String,
    pub seq: Vec<Chord>,
    pub when: Option<Arc<Expr>>,
    pub when_src: Option<String>,
    pub specificity: u32,
    pub commands: Vec<Command>,
    pub description: Option<String>,
    pub loc: Loc,
    pub user: bool,
    /// `action:<name>`, `mode`, `command`, `when`, `global`
    pub origin: String,
    /// The original key spec string as written.
    pub key_src: String,
}

impl Binding {
    pub fn title(&self) -> String {
        if let Some(d) = &self.description {
            return d.clone();
        }
        let t: Vec<String> = self.commands.iter().map(|c| c.title()).collect();
        t.join(", then ")
    }
    pub fn group(&self) -> Group {
        if self.commands.iter().any(|c| matches!(c, Command::Mode(_))) {
            return Group::Modes;
        }
        self.commands.first().map(|c| c.group()).unwrap_or(Group::Other)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PassKeys {
    AllButCmd,
    All,
    List(Vec<Chord>),
}

impl PassKeys {
    pub fn matches(&self, c: &Chord) -> bool {
        match self {
            PassKeys::All => true,
            PassKeys::AllButCmd => !c.mods.cmd(),
            PassKeys::List(v) => v.contains(c),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PassRule {
    pub mode: Option<String>,
    pub when: Arc<Expr>,
    pub when_src: String,
    pub specificity: u32,
    pub keys: PassKeys,
    pub label: Option<String>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub name: String,
    pub fallthrough: bool,
    pub repeat: bool,
}

#[derive(Debug, Clone)]
pub struct Keymap {
    pub prefix: Chord,
    pub prefix_timeout_ms: u64,
    pub which_key_delay_ms: u64,
    pub layout: KeyLayout,
    pub bindings: Vec<Binding>,
    pub passthrough: Vec<PassRule>,
    pub modes: BTreeMap<String, ModeInfo>,
    pub global: Vec<Binding>,
}

impl Default for Keymap {
    fn default() -> Self {
        compile(&crate::config::default_config(), None).0
    }
}

fn seq_key(mode: &str, seq: &[Chord], when: &Option<String>) -> (String, Vec<Chord>, Option<String>) {
    (mode.to_string(), seq.to_vec(), when.as_ref().map(|w| norm_when(w)))
}

fn norm_when(w: &str) -> String {
    match expr::parse(w) {
        Ok(e) => e.to_string(),
        Err(_) => w.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// Offset a Loc by `n` chars on the same line (for errors inside strings).
fn loc_plus(l: &Loc, n: usize) -> Loc {
    Loc { file: l.file.clone(), line: l.line, col: l.col + n }
}

struct Compiler {
    prefix: Chord,
    notation: Notation,
    diags: Vec<Diagnostic>,
    out: Vec<Binding>,
    global: Vec<Binding>,
    unbinds: Vec<(String, Vec<Chord>, Option<String>)>,
    mode_refs: Vec<(String, Loc)>,
}

impl Compiler {
    fn resolve_seq(&self, seq: &[SeqItem]) -> Vec<Chord> {
        seq.iter()
            .map(|s| match s {
                SeqItem::Prefix => self.prefix,
                SeqItem::Chord(c) => *c,
            })
            .collect()
    }

    fn parse_cmds(&mut self, rb: &RawBinding, arg: Option<&str>) -> Option<Vec<Command>> {
        let mut cmds = Vec::new();
        if let Some(action) = &rb.action {
            let Some(a) = command::herdr_alias(action) else {
                self.diags.push(Diagnostic::error(
                    rb.action_loc.clone().unwrap_or_else(|| rb.key.loc.clone()),
                    format!("unknown action `{action}` (see `mmux keys --list` for action names)"),
                ));
                return None;
            };
            if arg.is_some() && !a.takes_arg {
                self.diags.push(Diagnostic::error(rb.key.loc.clone(), format!("action `{action}` takes no argument, so a range key can't be used")));
                return None;
            }
            if arg.is_none() && a.takes_arg {
                self.diags.push(Diagnostic::error(rb.key.loc.clone(), format!("action `{action}` needs a range key like ctrl+alt+1..9")));
                return None;
            }
            match command::parse(&a.expand(arg)) {
                Ok(c) => cmds.push(c),
                Err(e) => {
                    self.diags.push(Diagnostic::error(rb.key.loc.clone(), e.message));
                    return None;
                }
            }
            return Some(cmds);
        }
        for s in &rb.commands {
            if rb.kind == BindingKind::Js { // f64: the command text is the snippet ({} = the range key)
                cmds.push(Command::Js(crate::command::JsCmd::Run(match arg { Some(a) => s.value.replace("{}", a), None => s.value.clone() }))); // f64
                continue; // f64
            } // f64
            if rb.kind == BindingKind::Shell {
                let txt = match arg {
                    Some(a) => s.value.replace("{}", a),
                    None => s.value.clone(),
                };
                cmds.push(Command::ExecAndForget(txt));
                continue;
            }
            let txt = match arg {
                Some(a) if s.value.contains("{}") => s.value.replace("{}", a),
                Some(a) => format!("{} {a}", s.value),
                None => s.value.clone(),
            };
            match command::parse_chain(&txt) {
                Ok(v) => {
                    for c in &v {
                        if let Command::Mode(m) = c {
                            self.mode_refs.push((m.clone(), s.loc.clone()));
                        }
                    }
                    cmds.extend(v)
                }
                Err(e) => {
                    self.diags.push(Diagnostic::error(s.loc.clone(), format!("`{}`: {}", s.value, e.message)));
                    return None;
                }
            }
        }
        Some(cmds)
    }

    fn add(&mut self, rb: &RawBinding, user: bool, global: bool) {
        if rb.unbind && rb.action.is_some() {
            // `action = "none"`: the action's default keys were already dropped
            return;
        }
        let spec = match keys::parse_key_spec(&rb.key.value, self.notation) {
            Ok(s) => s,
            Err(e) => {
                let l = if rb.origin.starts_with("action:") { rb.key.loc.clone() } else { loc_plus(&rb.key.loc, e.offset) };
                self.diags.push(Diagnostic::error(l, format!("bad key `{}`: {}", rb.key.value, e.message)));
                return;
            }
        };
        let mut bad = false;
        let when = match &rb.when {
            None => None,
            Some(w) => match expr::compile(&w.value, &Schema::when()) {
                Ok(e) => Some(Arc::new(e)),
                Err(e) => {
                    self.diags.push(Diagnostic::error(loc_plus(&w.loc, e.offset), format!("bad when `{}`: {}", w.value, e.message)));
                    bad = true;
                    None
                }
            },
        };
        if bad {
            // still validate the commands so every error shows up in one `config check`
            let _ = self.parse_cmds(rb, spec.expand().first().and_then(|x| x.1.as_deref()));
            return;
        }
        for (seq, arg) in spec.expand() {
            let seq = self.resolve_seq(&seq);
            if rb.unbind {
                self.unbinds.push(seq_key(&rb.mode, &seq, &rb.when.as_ref().map(|w| w.value.clone())));
                continue;
            }
            let Some(cmds) = self.parse_cmds(rb, arg.as_deref()) else { return };
            let b = Binding {
                mode: rb.mode.clone(),
                seq,
                specificity: when.as_ref().map(|w| expr::specificity(w)).unwrap_or(0),
                when: when.clone(),
                when_src: rb.when.as_ref().map(|w| w.value.clone()),
                commands: cmds,
                description: rb.description.clone(),
                loc: rb.key.loc.clone(),
                user,
                origin: rb.origin.clone(),
                key_src: rb.key.value.clone(),
            };
            if global {
                self.global.push(b);
            } else {
                self.out.push(b);
            }
        }
    }
}

fn all_raw(c: &Config) -> Vec<&RawBinding> {
    let mut v: Vec<&RawBinding> = Vec::new();
    for (_, bs) in &c.keys.actions {
        v.extend(bs.iter());
    }
    for m in &c.modes {
        v.extend(m.bindings.iter());
    }
    v.extend(c.keys.commands.iter());
    for w in &c.keys.whens {
        v.extend(w.bindings.iter());
    }
    v
}

/// Compile defaults + optional user config into a keymap. Returns diagnostics for the
/// user config (defaults are validated by tests).
pub fn compile(defaults: &Config, user: Option<&Config>) -> (Keymap, Vec<Diagnostic>) {
    let pick = |f: &dyn Fn(&Config) -> Option<u64>, d: u64| user.and_then(f).or_else(|| f(defaults)).unwrap_or(d);
    let notation = user.and_then(|u| u.keys.key_notation).or(defaults.keys.key_notation).unwrap_or_default();
    let layout = user.and_then(|u| u.keys.layout).or(defaults.keys.layout).unwrap_or_default();
    let mut diags = Vec::new();
    let prefix_spec = user.and_then(|u| u.keys.prefix.clone()).or_else(|| defaults.keys.prefix.clone());
    let mut prefix = Chord::new(Mods::CTRL, Key::Char('s'));
    if let Some(p) = &prefix_spec {
        match keys::parse_key_spec(&p.value, notation) {
            Ok(s) if s.range.is_none() && s.seq.len() == 1 => match s.seq[0] {
                SeqItem::Chord(c) => prefix = c,
                SeqItem::Prefix => diags.push(Diagnostic::error(p.loc.clone(), "prefix can't refer to itself")),
            },
            Ok(_) => diags.push(Diagnostic::error(p.loc.clone(), "prefix must be a single chord like ctrl+s")),
            Err(e) => diags.push(Diagnostic::error(loc_plus(&p.loc, e.offset), format!("bad prefix: {}", e.message))),
        }
    }
    let mut cp = Compiler { prefix, notation, diags: vec![], out: vec![], global: vec![], unbinds: vec![], mode_refs: vec![] };

    // ---- defaults, minus actions the user redefines (herdr: setting an action replaces its keys)
    let user_actions: Vec<String> = user.map(|u| u.keys.actions.iter().map(|(n, _)| n.value.clone()).collect()).unwrap_or_default();
    let user_when_srcs: Vec<String> = user.map(|u| u.keys.whens.iter().map(|w| norm_when(&w.when.value)).collect()).unwrap_or_default();
    for rb in all_raw(defaults) {
        if let Some(a) = &rb.action {
            if user_actions.contains(a) {
                continue;
            }
        }
        if let Some(w) = &rb.when {
            if user_when_srcs.contains(&norm_when(&w.value)) {
                continue;
            }
        }
        cp.add(rb, false, false);
    }
    for rb in &defaults.keys.global {
        cp.add(rb, false, true);
    }
    let n_default = cp.out.len();
    let default_diags = std::mem::take(&mut cp.diags);
    debug_assert!(default_diags.is_empty(), "default keymap diagnostics: {default_diags:?}");
    // ---- user
    if let Some(u) = user {
        for rb in all_raw(u) {
            cp.add(rb, true, false);
        }
        for rb in &u.keys.global {
            cp.add(rb, true, true);
        }
    }
    diags.append(&mut cp.diags);

    // ---- user overrides defaults with the same (mode, seq, when); explicit unbinds
    let user_keys: Vec<_> = cp.out[n_default..].iter().map(|b| seq_key(&b.mode, &b.seq, &b.when_src)).collect();
    let unbinds = std::mem::take(&mut cp.unbinds);
    let mut bindings = Vec::new();
    for (i, b) in cp.out.into_iter().enumerate() {
        let k = seq_key(&b.mode, &b.seq, &b.when_src);
        if i < n_default && user_keys.contains(&k) {
            continue;
        }
        if unbinds.contains(&k) {
            continue;
        }
        bindings.push(b);
    }

    // ---- conflicts among user bindings
    let mut seen: BTreeMap<(String, Vec<Chord>, Option<String>), usize> = BTreeMap::new();
    for (i, b) in bindings.iter().enumerate() {
        if !b.user {
            continue;
        }
        let k = seq_key(&b.mode, &b.seq, &b.when_src);
        if let Some(&j) = seen.get(&k) {
            let a = &bindings[j];
            let same = a.commands == b.commands;
            let what = format!(
                "`{}` in mode {}{} is bound twice",
                keys::seq_notation(&b.seq),
                b.mode,
                b.when_src.as_ref().map(|w| format!(" when {w}")).unwrap_or_default()
            );
            let d = if same { Diagnostic::warning(b.loc.clone(), format!("{what} (same command)")) } else { Diagnostic::error(b.loc.clone(), what) };
            diags.push(d.with_related(a.loc.clone(), format!("first bound here to `{}`", fmt_cmds(&a.commands))));
        } else {
            seen.insert(k, i);
        }
    }

    // ---- modes
    let mut modes: BTreeMap<String, ModeInfo> = BTreeMap::new();
    modes.insert("main".into(), ModeInfo { name: "main".into(), fallthrough: false, repeat: true });
    for m in defaults.modes.iter().chain(user.map(|u| u.modes.iter()).into_iter().flatten()) {
        let e = modes.entry(m.name.clone()).or_insert(ModeInfo { name: m.name.clone(), fallthrough: false, repeat: true });
        if let Some(f) = m.fallthrough {
            e.fallthrough = f;
        }
        if let Some(r) = m.repeat {
            e.repeat = r;
        }
    }
    for w in defaults.keys.whens.iter().chain(user.map(|u| u.keys.whens.iter()).into_iter().flatten()) {
        if let Some(m) = &w.mode {
            modes.entry(m.clone()).or_insert(ModeInfo { name: m.clone(), fallthrough: false, repeat: true });
        }
    }
    for b in &bindings {
        modes.entry(b.mode.clone()).or_insert(ModeInfo { name: b.mode.clone(), fallthrough: false, repeat: true });
    }
    for (m, l) in &cp.mode_refs {
        if !modes.contains_key(m) {
            diags.push(Diagnostic::error(l.clone(), format!("unknown mode `{m}` (define [mode.{m}.binding])")));
        }
    }

    // ---- passthrough rules
    let mut passthrough = Vec::new();
    let mut add_pass = |w: &crate::config::WhenBlock, diags: &mut Vec<Diagnostic>| {
        let Some(ps) = &w.passthrough else { return };
        let when = match expr::compile(&w.when.value, &Schema::when()) {
            Ok(e) => Arc::new(e),
            Err(e) => {
                diags.push(Diagnostic::error(loc_plus(&w.when.loc, e.offset), format!("bad when `{}`: {}", w.when.value, e.message)));
                return;
            }
        };
        let keys = match ps {
            PassthroughSpec::AllButCmd => PassKeys::AllButCmd,
            PassthroughSpec::All => PassKeys::All,
            PassthroughSpec::Keys(v) => {
                let mut out = Vec::new();
                for s in v {
                    match keys::parse_key_spec(&s.value, notation) {
                        Ok(spec) => {
                            for (seq, _) in spec.expand() {
                                if seq.len() != 1 || matches!(seq[0], SeqItem::Prefix) {
                                    diags.push(Diagnostic::error(s.loc.clone(), "passthrough keys must be single chords"));
                                    continue;
                                }
                                if let SeqItem::Chord(c) = seq[0] {
                                    out.push(c);
                                }
                            }
                        }
                        Err(e) => diags.push(Diagnostic::error(loc_plus(&s.loc, e.offset), format!("bad key `{}`: {}", s.value, e.message))),
                    }
                }
                PassKeys::List(out)
            }
        };
        passthrough.push(PassRule {
            mode: w.mode.clone(),
            specificity: expr::specificity(&when),
            when,
            when_src: w.when.value.clone(),
            keys,
            label: w.label.clone(),
            loc: w.loc.clone(),
        });
    };
    let mut dd = Vec::new();
    for w in &defaults.keys.whens {
        if user_when_srcs.contains(&norm_when(&w.when.value)) {
            continue;
        }
        add_pass(w, &mut dd);
    }
    debug_assert!(dd.is_empty(), "{dd:?}");
    if let Some(u) = user {
        for w in &u.keys.whens {
            add_pass(w, &mut diags);
        }
    }

    let km = Keymap {
        prefix,
        prefix_timeout_ms: pick(&|c: &Config| c.keys.prefix_timeout_ms, 0),
        which_key_delay_ms: pick(&|c: &Config| c.keys.which_key_delay_ms, 400),
        layout,
        bindings,
        passthrough,
        modes,
        global: cp.global,
    };
    (km, diags)
}

pub fn fmt_cmds(c: &[Command]) -> String {
    c.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("; ")
}

impl Keymap {
    /// Bindings that run exactly these commands (palette "shows its binding").
    pub fn bindings_for(&self, cmds: &[Command]) -> Vec<&Binding> {
        self.bindings.iter().filter(|b| b.commands == cmds).collect()
    }

    /// Display string for a command's binding: user bindings first, then main-mode
    /// bindings in config order (so the first key you listed wins); bindings inside a
    /// mode are shown chained (`⌃S r then h`).
    pub fn display_binding(&self, cmd: &Command) -> Option<String> {
        let mut best: Option<((bool, bool, usize), String)> = None;
        for (i, b) in self.bindings.iter().enumerate() {
            if b.when.is_some() || b.commands.len() != 1 || &b.commands[0] != cmd {
                continue;
            }
            let s = if b.mode == "main" {
                keys::seq_glyph(&b.seq)
            } else {
                match self.mode_entry(&b.mode) {
                    Some(entry) => format!("{} then {}", keys::seq_glyph(&entry), keys::seq_glyph(&b.seq)),
                    None => continue,
                }
            };
            let score = (!b.user, b.mode != "main", i);
            if best.as_ref().is_none_or(|(sc, _)| score < *sc) {
                best = Some((score, s));
            }
        }
        best.map(|b| b.1)
    }

    /// Main-mode sequence entering `mode`.
    pub fn mode_entry(&self, mode: &str) -> Option<Vec<Chord>> {
        self.bindings
            .iter()
            .filter(|b| b.mode == "main" && b.when.is_none() && b.commands.iter().any(|c| *c == Command::Mode(mode.into())))
            .min_by_key(|b| b.seq.len())
            .map(|b| b.seq.clone())
    }

    /// What a key sequence does in main mode (palette key lookup). Handles `X then Y`
    /// through a mode switch.
    pub fn lookup(&self, seq: &[Chord], ctx: &dyn Context) -> Option<Vec<Command>> {
        let active = |b: &&Binding| b.when.as_ref().is_none_or(|w| expr::eval_bool(w, ctx));
        if let Some(b) = self.bindings.iter().filter(|b| b.mode == "main").filter(active).filter(|b| b.seq == seq).max_by_key(|b| b.specificity) {
            return Some(b.commands.clone());
        }
        // prefix of a mode switch + key in that mode
        for i in 1..seq.len() {
            if let Some(b) = self.bindings.iter().filter(|b| b.mode == "main" && b.when.is_none()).find(|b| b.seq == seq[..i]) {
                if let Some(Command::Mode(m)) = b.commands.last() {
                    if let Some(b2) = self.bindings.iter().filter(|x| &x.mode == m).filter(active).find(|x| x.seq == seq[i..]) {
                        let mut v = b.commands.clone();
                        v.extend(b2.commands.clone());
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    /// `mmux keys --list` export: every registry command and herdr alias with its default
    /// bindings.
    pub fn list(&self) -> Vec<KeyListEntry> {
        let mut out = Vec::new();
        for spec in command::registry() {
            let mut binds = Vec::new();
            let mut aliases = Vec::new();
            for a in command::herdr_aliases() {
                let s = a.expand(Some("1"));
                if let Ok(c) = command::parse(&s) {
                    if c.spec_name() == spec.name {
                        aliases.push(a.name.to_string());
                    }
                }
            }
            for b in &self.bindings {
                if b.commands.first().is_some_and(|c| c.spec_name() == spec.name) {
                    let mut k = keys::seq_notation(&b.seq);
                    if b.mode != "main" {
                        k = format!("{k} (mode {})", b.mode);
                    }
                    if let Some(w) = &b.when_src {
                        k = format!("{k} (when {w})");
                    }
                    let entry = format!("{k} → {}", fmt_cmds(&b.commands));
                    if !binds.contains(&entry) {
                        binds.push(entry);
                    }
                }
            }
            out.push(KeyListEntry {
                name: spec.name.to_string(),
                args: spec.usage.to_string(),
                arg_specs: spec.args.iter().map(crate::registry::ArgSpec::from).collect(), // f62: typed args
                group: spec.group,
                description: spec.description.to_string(),
                herdr_aliases: aliases,
                default_bindings: binds,
            });
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyListEntry {
    pub name: String,
    pub args: String,
    /// f62: typed arguments (CONTRACTS §19.1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arg_specs: Vec<crate::registry::ArgSpec>,
    pub group: Group,
    pub description: String,
    pub herdr_aliases: Vec<String>,
    pub default_bindings: Vec<String>,
}

// ================================================================== engine

/// One entry of the which-key popover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhichKeyEntry {
    pub key: String,
    pub title: String,
    pub group: Group,
    /// More keys follow (sub-sequence).
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum KeyResult {
    /// mmux handled the key; run these commands (may be empty: cancelled sequence).
    Consumed { commands: Vec<Command> },
    /// Give the key to the pane (Swift → libghostty encodes it).
    Passthrough,
    /// A sequence is pending; which-key appears after the delay.
    Pending,
}

#[derive(Debug, Clone)]
struct Pending {
    seq: Vec<Chord>,
    started_ms: u64,
    /// Candidate bindings (indices into keymap.bindings) still matching.
    cands: Vec<usize>,
    /// Exact match to run on timeout (sequence is both complete and a prefix).
    exact: Option<usize>,
    which_key_visible: bool,
}

/// Key engine state. Pure: time is passed in.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    pub mode: String,
    pending: Option<Pending>,
    last: Option<Vec<Command>>,
}

/// Events produced by [`Engine::tick`].
#[derive(Debug, Clone, PartialEq)]
pub enum TickResult {
    Nothing,
    /// The which-key popover should now show.
    ShowWhichKey,
    /// Pending sequence timed out; run these (possibly empty) commands.
    TimedOut(Vec<Command>),
}

impl Engine {
    pub fn new() -> Self {
        Engine { mode: "main".into(), pending: None, last: None }
    }

    pub fn pending_seq(&self) -> Option<&[Chord]> {
        self.pending.as_ref().map(|p| p.seq.as_slice())
    }
    pub fn which_key_visible(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.which_key_visible)
    }
    pub fn last_commands(&self) -> Option<&[Command]> {
        self.last.as_deref()
    }
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn set_mode(&mut self, m: &str) {
        self.mode = m.to_string();
        self.pending = None;
    }

    /// Entries for the which-key popover for the current pending sequence.
    pub fn which_key(&self, km: &Keymap) -> Vec<WhichKeyEntry> {
        let Some(p) = &self.pending else { return vec![] };
        let n = p.seq.len();
        let mut out: Vec<WhichKeyEntry> = Vec::new();
        // GH #29: `session select 1..9` (⌃S 1…9) is one entry, not nine
        let mut select: Vec<(usize, String)> = Vec::new();
        for &i in &p.cands {
            let b = &km.bindings[i];
            if b.seq.len() <= n {
                continue;
            }
            let next = b.seq[n];
            let more = b.seq.len() > n + 1;
            let key = next.glyph();
            if out.iter().any(|e| e.key == key) || select.iter().any(|e| e.1 == key) {
                continue;
            }
            if let [Command::Session(crate::command::SessionCmd::Select(k))] = b.commands.as_slice() {
                if !more {
                    select.push((*k, key));
                    continue;
                }
            }
            out.push(WhichKeyEntry {
                key,
                title: if more { format!("{}…", b.title()) } else { b.title() },
                group: b.group(),
                more,
            });
        }
        select.sort();
        match select.as_slice() {
            [] => {}
            [(k, key)] => out.push(WhichKeyEntry { key: key.clone(), title: format!("Session {k}"), group: Group::Tabs, more: false }),
            [(a, ka), .., (b, kb)] => out.push(WhichKeyEntry { key: format!("{ka}…{kb}"), title: format!("Session {a}…{b} (sidebar row)"), group: Group::Tabs, more: false }),
        }
        // the literal prefix entry
        if n == 1 && p.seq[0] == km.prefix && !out.iter().any(|e| e.key == km.prefix.glyph()) {
            out.push(WhichKeyEntry { key: km.prefix.glyph(), title: "Send prefix to pane".into(), group: Group::Other, more: false });
        }
        out.sort_by(|a, b| a.group.cmp(&b.group).then(a.key.cmp(&b.key)));
        out
    }

    fn mode_info<'a>(&self, km: &'a Keymap) -> Option<&'a ModeInfo> {
        km.modes.get(&self.mode)
    }

    /// Handle one key event.
    pub fn key_event(&mut self, km: &Keymap, ev: &KeyEvent, ctx: &dyn Context, now_ms: u64) -> KeyResult {
        let Some(chord) = ev.to_chord(km.layout) else { return KeyResult::Passthrough };
        let r = self.chord(km, chord, ctx, now_ms);
        self.post(km, r)
    }

    /// Record repeat history, expand `repeat`, apply one-shot modes.
    fn post(&mut self, km: &Keymap, r: KeyResult) -> KeyResult {
        match r {
            KeyResult::Consumed { commands } => {
                let commands = self.expand_repeat(commands);
                for c in &commands {
                    if let Command::Mode(m) = c {
                        self.mode = m.clone();
                    }
                }
                let switched = commands.iter().any(|c| matches!(c, Command::Mode(_)));
                if !switched && !commands.is_empty() && self.mode != "main" && !self.mode_info(km).is_none_or(|m| m.repeat) {
                    // one-shot mode
                    self.mode = "main".into();
                }
                KeyResult::Consumed { commands }
            }
            r => r,
        }
    }

    /// `repeat` → last command list; record history.
    pub fn expand_repeat(&mut self, commands: Vec<Command>) -> Vec<Command> {
        if commands.is_empty() {
            return commands;
        }
        if commands.iter().all(|c| *c == Command::Repeat) {
            return self.last.clone().unwrap_or_default();
        }
        let rec: Vec<Command> = commands.iter().filter(|c| c.recordable()).cloned().collect(); // f62: Command::recordable
        if !rec.is_empty() {
            self.last = Some(rec);
        }
        commands
    }

    /// Record commands run from elsewhere (palette/CLI) for `repeat`.
    pub fn record(&mut self, commands: &[Command]) {
        let _ = self.expand_repeat(commands.to_vec());
    }

    fn active(b: &Binding, ctx: &dyn Context) -> bool {
        b.when.as_ref().is_none_or(|w| expr::eval_bool(w, ctx))
    }

    fn chord(&mut self, km: &Keymap, chord: Chord, ctx: &dyn Context, now: u64) -> KeyResult {
        if let Some(mut p) = self.pending.take() {
            let mut seq = p.seq.clone();
            seq.push(chord);
            let n = seq.len();
            let still: Vec<usize> = p.cands.iter().copied().filter(|&i| km.bindings[i].seq.len() >= n && km.bindings[i].seq[..n] == seq[..]).collect();
            let exact = still.iter().copied().filter(|&i| km.bindings[i].seq.len() == n).max_by_key(|&i| km.bindings[i].specificity);
            let longer = still.iter().any(|&i| km.bindings[i].seq.len() > n);
            if longer {
                p.seq = seq;
                p.cands = still;
                p.exact = exact;
                return {
                    self.pending = Some(p);
                    KeyResult::Pending
                };
            }
            if let Some(i) = exact {
                return KeyResult::Consumed { commands: km.bindings[i].commands.clone() };
            }
            // ⌃S ⌃S → the prefix goes to the pane
            if p.seq.len() == 1 && p.seq[0] == km.prefix && chord == km.prefix {
                return KeyResult::Passthrough;
            }
            // anything else cancels the sequence (Esc included)
            return KeyResult::Consumed { commands: vec![] };
        }

        let mode = self.mode.clone();
        let fall = mode != "main" && self.mode_info(km).is_some_and(|m| m.fallthrough);
        let mut layers: Vec<&str> = vec![mode.as_str()];
        if fall {
            layers.push("main");
        }
        for m in layers {
            // Rank: a when-scoped binding beats a passthrough rule of equal specificity;
            // passthrough rules beat plain bindings (nested-mux: ⌃S goes to the inner mux).
            let rank_b = |b: &Binding| if b.when.is_some() { b.specificity as i64 * 2 + 1 } else { 0 };
            let act: Vec<usize> = (0..km.bindings.len())
                .filter(|&i| {
                    let b = &km.bindings[i];
                    b.mode == m && b.seq[0] == chord && Self::active(b, ctx)
                })
                .collect();
            let best_b = act.iter().map(|&i| rank_b(&km.bindings[i])).max();
            let best_p = km
                .passthrough
                .iter()
                .filter(|r| r.mode.as_deref().unwrap_or("main") == m && r.keys.matches(&chord) && expr::eval_bool(&r.when, ctx))
                .map(|r| r.specificity as i64 * 2)
                .max();
            match (best_b, best_p) {
                (_, Some(p)) if best_b.is_none_or(|b| p > b) => return KeyResult::Passthrough,
                (Some(_), _) => return self.start(km, act, chord, now),
                _ => {}
            }
        }
        if mode != "main" && !fall {
            // m9: the prefix in a mode leaves it and arms the prefix (⌃S r … ⌃S x works)
            if chord == km.prefix {
                self.mode = "main".into();
                return self.chord(km, chord, ctx, now);
            }
            // M2: a mode without `fallthrough` owns the keyboard — unbound keys are
            // swallowed, never typed into the pane
            return KeyResult::Consumed { commands: vec![] };
        }
        KeyResult::Passthrough
    }

    fn start(&mut self, km: &Keymap, cands: Vec<usize>, chord: Chord, now: u64) -> KeyResult {
        let exact = cands.iter().copied().filter(|&i| km.bindings[i].seq.len() == 1).max_by_key(|&i| km.bindings[i].specificity);
        let longer = cands.iter().any(|&i| km.bindings[i].seq.len() > 1);
        if longer {
            self.pending = Some(Pending { seq: vec![chord], started_ms: now, cands, exact, which_key_visible: false });
            return KeyResult::Pending;
        }
        match exact {
            Some(i) => KeyResult::Consumed { commands: km.bindings[i].commands.clone() },
            None => KeyResult::Passthrough,
        }
    }

    /// Advance time: shows which-key after `which_key_delay_ms`, cancels (or runs the exact
    /// match of) a pending sequence after `prefix_timeout_ms` (0 = wait forever).
    pub fn tick(&mut self, km: &Keymap, now_ms: u64) -> TickResult {
        let Some(p) = &mut self.pending else { return TickResult::Nothing };
        let el = now_ms.saturating_sub(p.started_ms);
        if km.prefix_timeout_ms > 0 && el >= km.prefix_timeout_ms {
            let exact = p.exact;
            self.pending = None;
            let cmds = exact.map(|i| km.bindings[i].commands.clone()).unwrap_or_default();
            let r = self.post(km, KeyResult::Consumed { commands: cmds });
            return match r {
                KeyResult::Consumed { commands } => TickResult::TimedOut(commands),
                _ => TickResult::TimedOut(vec![]),
            };
        }
        if !p.which_key_visible && el >= km.which_key_delay_ms {
            p.which_key_visible = true;
            return TickResult::ShowWhichKey;
        }
        TickResult::Nothing
    }

    /// Next deadline the host should call `tick` at (ms), if any.
    pub fn next_deadline(&self, km: &Keymap) -> Option<u64> {
        let p = self.pending.as_ref()?;
        let wk = (!p.which_key_visible).then_some(p.started_ms + km.which_key_delay_ms);
        let to = (km.prefix_timeout_ms > 0).then_some(p.started_ms + km.prefix_timeout_ms);
        match (wk, to) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The passthrough rule label active for this context (e.g. "nested-mux"), used by the
    /// status bar ("keys → herdr").
    pub fn active_passthrough<'a>(&self, km: &'a Keymap, ctx: &dyn Context) -> Option<&'a PassRule> {
        km.passthrough
            .iter()
            .filter(|r| r.mode.as_deref().unwrap_or("main") == self.mode)
            .filter(|r| matches!(r.keys, PassKeys::AllButCmd | PassKeys::All))
            .find(|r| expr::eval_bool(&r.when, ctx))
    }
}
