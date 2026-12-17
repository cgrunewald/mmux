//! f62 (harness/apps/CONTRACTS.md §19): the command registry, typed, with a runtime layer, and the
//! tables that make every user-reachable action a [`Command`].
//!
//! - [`Registry`]: builtin specs ([`crate::command::registry`]) + commands registered at run time by
//!   apps (`app:<name>`), plugins (`plugin:<id>`) and the user (`user`). The palette, which-key,
//!   `mmux keys --list`, SKILL.md and `mmux commands [--json] [--source …]` read it.
//! - [`ROUTES`]: the click router. Every element id the app's router handles maps to commands here
//!   (`mmux-ffi` `click_element_n` only looks ids up in this table).
//! - [`FIELD_MODES`]: the keys of the palette, the resource picker and the sheets are bindings in a
//!   key mode of the same name (`[mode.palette.binding]`, defaults = today's keys), so they rebind.
//! - [`ALLOWED`]: the few intercepts that are not commands (text editing, pointer drags), each with
//!   its reason. `tests/command_coverage.rs` fails on anything else.
//!
//! # Runtime API (f63 apps, f64 JS)
//!
//! ```text
//! let mut r = Registry::default();                       // AppState.commands
//! r.register(CommandSpec::new("gh-prs.refresh", Source::App("gh-prs".into()))
//!     .title("Refresh pull requests")
//!     .handler(Handler::Bus { app: "gh-prs".into(), role: "server".into(), topic: "refresh".into() }))?;
//! r.unregister_source(&Source::App("gh-prs".into()));    // app removed / plugin unloaded / config reload
//! ```
//! Running: the command string `gh-prs.refresh a b` parses to `Command::Run { name, args }`; the
//! model looks the name up and emits `Effect::RunRegistered { name, source, handler, args, context }`
//! (`context` = the focused pane / host / workspace / inspector resource, [`crate::store::AppState::plugin_context`]).
//! Unknown names toast an error. The I/O layer runs the handler (plugin: `plugin.call`; bus: f63; js: f64).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::command::{self, valid_run_name, ArgType, BuiltinSpec, Command, Group};
use crate::keys::{Chord, KeyEvent};
use crate::store::{AppState, StateCtx};

// =================================================================== runtime registry

/// Who provides a command.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    Builtin,
    /// A fleet app (`[[commands]]` in app.toml; f63).
    App(String),
    /// A plugin's `[[contributes.commands]]` (f63).
    Plugin(String),
    /// The user's config (`[[keys.command]]`, JS; f64).
    User,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Builtin => f.write_str("builtin"),
            Source::App(a) => write!(f, "app:{a}"),
            Source::Plugin(p) => write!(f, "plugin:{p}"),
            Source::User => f.write_str("user"),
        }
    }
}

impl std::str::FromStr for Source {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "builtin" => Ok(Source::Builtin),
            "user" => Ok(Source::User),
            _ => match s.split_once(':') {
                Some(("app", a)) if !a.is_empty() => Ok(Source::App(a.into())),
                Some(("plugin", p)) if !p.is_empty() => Ok(Source::Plugin(p.into())),
                _ => Err(format!("bad source `{s}` (builtin | app:<name> | plugin:<id> | user)")),
            },
        }
    }
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Argument type (CONTRACTS §19.1: string | int | dir | ref | enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArgKind {
    #[default]
    String,
    Int,
    Dir,
    Ref,
    Enum,
}

/// One argument of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ArgSpec {
    /// `--name` = a flag.
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ArgKind,
    /// `enum` values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    pub required: bool,
    /// A flag without a value.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub switch: bool,
    /// Takes the remaining words.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rest: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ArgSpec {
    pub fn new(name: &str, kind: ArgKind) -> Self {
        ArgSpec { name: name.into(), kind, required: true, ..Default::default() }
    }

    /// Check one positional value against the type.
    pub fn check(&self, v: &str) -> Result<(), String> {
        match self.kind {
            ArgKind::String | ArgKind::Ref => Ok(()),
            ArgKind::Int => v.trim_start_matches('+').parse::<i64>().map(|_| ()).map_err(|_| format!("{}: `{v}` is not a number", self.name)),
            ArgKind::Dir => crate::layout::Dir::parse(v).map(|_| ()).ok_or_else(|| format!("{}: `{v}` is not left|down|up|right", self.name)),
            ArgKind::Enum => {
                if self.values.iter().any(|x| x == v || (x == "<n>" && v.parse::<u64>().is_ok())) {
                    Ok(())
                } else {
                    Err(format!("{}: `{v}` is not one of {}", self.name, self.values.join("|")))
                }
            }
        }
    }
}

impl From<&command::Arg> for ArgSpec {
    fn from(a: &command::Arg) -> Self {
        let (kind, values) = match a.kind {
            ArgType::String => (ArgKind::String, vec![]),
            ArgType::Int => (ArgKind::Int, vec![]),
            ArgType::Dir => (ArgKind::Dir, vec![]),
            ArgType::Ref => (ArgKind::Ref, vec![]),
            ArgType::Enum(v) => (ArgKind::Enum, v.iter().map(|s| s.to_string()).collect()),
        };
        ArgSpec { name: a.name.into(), kind, values, required: a.required, switch: a.switch, rest: a.rest, description: None }
    }
}

/// What runs a runtime command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Handler {
    /// A builtin [`Command`] (only builtin specs).
    #[default]
    Builtin,
    /// A bus request to `role` of `app` on `topic` with the parsed args (f63, §19.4).
    Bus { app: String, role: String, topic: String },
    /// `plugin.call` of `command` on `plugin` (works today: `Effect::PluginCall`).
    Plugin { plugin: String, command: String },
    /// A JS snippet or file run by the UI process's Boa context (f64, §19.5).
    Js { source: String },
    /// A chain of builtin command strings (a user macro).
    Commands { commands: Vec<String> },
}

/// One command in the registry (builtin or runtime).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    /// Builtins: the verb (`split`, `focus pane`); runtime: `<source>.<name>` (`gh-prs.refresh`).
    pub name: String,
    pub source: Source,
    /// Palette / which-key title (runtime commands; builtins title each parsed command).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default)]
    pub usage: String,
    #[serde(default = "group_other")]
    pub group: Group,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub args: Vec<ArgSpec>,
    #[serde(default)]
    pub examples: Vec<String>,
    /// A `when` expression (same language as key bindings): shown / runnable only when true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Listed in the palette.
    #[serde(default = "yes")]
    pub palette: bool,
    #[serde(default)]
    pub handler: Handler,
}

fn group_other() -> Group {
    Group::Other
}
fn yes() -> bool {
    true
}

impl CommandSpec {
    /// A runtime command with defaults (palette row titled by its name, no args).
    pub fn new(name: &str, source: Source) -> Self {
        CommandSpec {
            name: name.into(),
            source,
            title: String::new(),
            usage: name.into(),
            group: Group::Other,
            description: String::new(),
            args: vec![],
            examples: vec![],
            when: None,
            palette: true,
            handler: Handler::Builtin,
        }
    }
    pub fn title(mut self, t: &str) -> Self {
        self.title = t.into();
        self
    }
    pub fn description(mut self, d: &str) -> Self {
        self.description = d.into();
        self
    }
    pub fn arg(mut self, a: ArgSpec) -> Self {
        self.args.push(a);
        self
    }
    pub fn when(mut self, w: &str) -> Self {
        self.when = Some(w.into());
        self
    }
    pub fn handler(mut self, h: Handler) -> Self {
        self.handler = h;
        self
    }

    /// Title for the palette / which-key: the given title, else the name.
    pub fn display_title(&self) -> String {
        if self.title.is_empty() {
            self.name.clone()
        } else {
            self.title.clone()
        }
    }

    /// Check positional args against `args` (count, types). Flags are passed through.
    pub fn check_args(&self, args: &[String]) -> Result<(), String> {
        let pos: Vec<&ArgSpec> = self.args.iter().filter(|a| !a.name.starts_with("--")).collect();
        let words: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
        let mut i = 0;
        for a in &pos {
            if a.rest {
                if a.required && i >= words.len() {
                    return Err(format!("{}: missing <{}>", self.name, a.name));
                }
                for w in &words[i.min(words.len())..] {
                    a.check(w)?;
                }
                return Ok(());
            }
            match words.get(i) {
                Some(w) => a.check(w)?,
                None if a.required => return Err(format!("{}: missing <{}>", self.name, a.name)),
                None => {}
            }
            i += 1;
        }
        if words.len() > i {
            return Err(format!("{}: unexpected `{}`", self.name, words[i]));
        }
        Ok(())
    }
}

impl From<&BuiltinSpec> for CommandSpec {
    fn from(b: &BuiltinSpec) -> Self {
        CommandSpec {
            name: b.name.into(),
            source: Source::Builtin,
            title: String::new(),
            usage: b.usage.into(),
            group: b.group,
            description: b.description.into(),
            args: b.args.iter().map(ArgSpec::from).collect(),
            examples: b.examples.iter().map(|s| s.to_string()).collect(),
            when: None,
            palette: b.palette,
            handler: Handler::Builtin,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    #[error("bad command name `{0}` (want <source>.<name>, [a-z0-9_-])")]
    BadName(String),
    #[error("`{name}` must start with `{want}.` (its source is {owner})")]
    WrongNamespace { name: String, want: String, owner: Source },
    #[error("`{0}` is a builtin command")]
    Builtin(String),
    #[error("`{name}` is already registered by {by}")]
    Taken { name: String, by: Source },
    #[error("a runtime command cannot have source builtin")]
    BuiltinSource,
}

/// Builtins + runtime commands. `AppState.commands` holds the app's; `Registry::default()` has
/// every builtin and no runtime command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Registry {
    runtime: Vec<CommandSpec>,
}

impl Registry {
    /// Every builtin spec (static, typed).
    pub fn builtins() -> &'static [BuiltinSpec] {
        command::registry()
    }

    /// Add or replace (same name, same source) a runtime command. Names are namespaced:
    /// `app:<a>` → `<a>.<x>`, `plugin:<p>` → `<p>.<x>`, `user` → any `<x>.<y>` nobody else owns.
    pub fn register(&mut self, spec: CommandSpec) -> Result<(), RegistryError> {
        if !valid_run_name(&spec.name) {
            return Err(RegistryError::BadName(spec.name));
        }
        if Self::builtins().iter().any(|b| b.name == spec.name) {
            return Err(RegistryError::Builtin(spec.name));
        }
        let ns = spec.name.split('.').next().unwrap_or_default().to_string();
        match &spec.source {
            Source::Builtin => return Err(RegistryError::BuiltinSource),
            Source::App(a) | Source::Plugin(a) if *a != ns => {
                return Err(RegistryError::WrongNamespace { name: spec.name.clone(), want: a.clone(), owner: spec.source.clone() })
            }
            _ => {}
        }
        if let Some(i) = self.runtime.iter().position(|c| c.name == spec.name) {
            if self.runtime[i].source != spec.source {
                return Err(RegistryError::Taken { name: spec.name, by: self.runtime[i].source.clone() });
            }
            self.runtime[i] = spec;
            return Ok(());
        }
        self.runtime.push(spec);
        Ok(())
    }

    /// Remove one runtime command. False when it isn't registered.
    pub fn unregister(&mut self, name: &str) -> bool {
        let n = self.runtime.len();
        self.runtime.retain(|c| c.name != name);
        self.runtime.len() != n
    }

    /// Remove every command of `source` (app removed, plugin unloaded, config reloaded); returns how many.
    pub fn unregister_source(&mut self, source: &Source) -> usize {
        let n = self.runtime.len();
        self.runtime.retain(|c| &c.source != source);
        n - self.runtime.len()
    }

    /// Replace every command of `source` with `specs` (atomic: nothing changes on an error).
    pub fn replace_source(&mut self, source: &Source, specs: Vec<CommandSpec>) -> Result<(), RegistryError> {
        let mut next = self.clone();
        next.unregister_source(source);
        for s in specs {
            if &s.source != source {
                return Err(RegistryError::WrongNamespace { name: s.name.clone(), want: source.to_string(), owner: s.source });
            }
            next.register(s)?;
        }
        *self = next;
        Ok(())
    }

    /// A runtime command by name.
    pub fn runtime(&self, name: &str) -> Option<&CommandSpec> {
        self.runtime.iter().find(|c| c.name == name)
    }

    /// Runtime commands (registration order).
    pub fn runtime_all(&self) -> &[CommandSpec] {
        &self.runtime
    }

    /// Every command, builtins first, optionally only one source.
    pub fn list(&self, source: Option<&Source>) -> Vec<CommandSpec> {
        let mut out: Vec<CommandSpec> = Vec::new();
        if source.is_none_or(|s| *s == Source::Builtin) {
            out.extend(Self::builtins().iter().map(CommandSpec::from));
        }
        out.extend(self.runtime.iter().filter(|c| source.is_none_or(|s| *s == c.source)).cloned());
        out
    }

    /// The spec a parsed command belongs to (builtin by verb, runtime by name).
    pub fn spec_of(&self, c: &Command) -> Option<CommandSpec> {
        match c {
            Command::Run { name, .. } => self.runtime(name).cloned(),
            c => Self::builtins().iter().find(|b| b.name == c.spec_name()).map(CommandSpec::from),
        }
    }
}

// =================================================================== keys

/// Key modes that hold the keys of a popover / sheet while it has the keyboard: (mode, what).
/// `mmux-ffi` `native_field_key` runs the mode's binding for the key before any text editing.
pub const FIELD_MODES: &[(&str, &str)] = &[
    ("palette", "the command palette"),
    ("picker", "the resource picker"),
    ("sheet", "the connect sheet"),
    ("consent", "the apps consent sheet"),
    ("apps", "the Apps inspector tab while it has the keyboard"), // f43
    ("agents", "the sidebar's Agents list while it has the keyboard (`focus panel agents`)"), // GH #28
];

/// A field mode is not a keymap mode one can enter (`mode palette` would trap the keyboard).
pub fn is_field_mode(m: &str) -> bool {
    FIELD_MODES.iter().any(|(n, _)| *n == m)
}

/// The commands `ev` is bound to in field mode `mode` (single-chord bindings; `when` honoured).
pub fn field_key_commands(app: &AppState, mode: &str, ev: &KeyEvent) -> Option<Vec<Command>> {
    let km = &app.active.keymap;
    let chord = ev.to_chord(km.layout)?;
    let ctx = StateCtx { s: app, ext: None };
    km.bindings
        .iter()
        .filter(|b| b.mode == mode && b.seq.len() == 1 && b.seq[0] == chord)
        .filter(|b| b.when.as_ref().is_none_or(|w| crate::expr::eval_bool(w, &ctx)))
        .max_by_key(|b| (b.user, b.specificity))
        .map(|b| b.commands.clone())
}

/// `<ctrl-s>`: a chord in `press` / `send-keys` notation.
pub fn chord_keys(c: &Chord) -> String {
    let mut parts: Vec<String> = c.mods.names().into_iter().map(String::from).collect();
    parts.push(c.key.name());
    format!("<{}>", parts.join("-"))
}

// =================================================================== click router

/// One element-id route of the click router.
pub struct Route {
    /// Element id prefix (`toast:`) or, with `exact`, the whole id.
    pub prefix: &'static str,
    pub exact: bool,
    /// Registry names of the commands it can dispatch (coverage test: non-empty, all registered).
    pub commands: &'static [&'static str],
    /// An id that exercises it (coverage test; resolved against a test state).
    pub sample: &'static str,
    /// Recorded in the palette's history like a typed command (every route did before f62 except
    /// the diff's, which ran typed commands directly). Never for an answer / secret.
    pub history: bool,
    /// The commands for the clicked id (`rest` = id without the prefix), `count` = click count.
    /// None = the element is inert right now (stale id, nothing selected).
    pub resolve: fn(&AppState, &str, u8) -> Option<Vec<Command>>,
}

impl Route {
    pub fn matches(&self, id: &str) -> bool {
        if self.exact {
            id == self.prefix
        } else {
            id.starts_with(self.prefix)
        }
    }
}

fn p(s: &str) -> Option<Vec<Command>> {
    command::parse_chain(s).ok()
}

fn diff_focus() -> Command {
    Command::Focus(command::FocusTarget::Panel("inspector:diff".into()))
}

fn diff_cmds(sel: Option<String>, then: Vec<Command>) -> Option<Vec<Command>> {
    let mut v = vec![diff_focus()];
    if let Some(s) = sel {
        v.push(Command::Inspector(command::InspectorCmd::Select(s)));
    }
    v.extend(then);
    Some(v)
}

fn git(rest: &str, unit: &str, g: command::GitCmd) -> Option<Vec<Command>> {
    diff_cmds(Some(format!("{unit}:{rest}")), vec![Command::Git(g)])
}

/// `insp.apps.action:<kind>:<target>` → the `apps` command.
fn apps_action(rest: &str) -> Option<Vec<Command>> {
    use command::AppsCmd;
    let (kind, target) = rest.split_once(':')?;
    let t = target.to_string();
    Some(vec![Command::Apps(match kind {
        "restart" => AppsCmd::Restart(t),
        "logs" => AppsCmd::Logs(t),
        "rollback" | "rm" => AppsCmd::Ask(kind.to_owned(), t), // f43: the first click arms the inline confirm
        "panel" => AppsCmd::Panel(t),
        "settings" => AppsCmd::Settings(t),
        _ => return None,
    })])
}

/// f43: `insp.apps.confirm:<rm|rollback>:<app>` → the real `apps rm|rollback <app>`.
fn apps_confirm(rest: &str) -> Option<Vec<Command>> { // f43
    use command::AppsCmd; // f43
    let (kind, app) = rest.split_once(':')?; // f43
    Some(vec![Command::Apps(match kind { "rm" => AppsCmd::RmUndoable(app.to_owned()), "rollback" => AppsCmd::Rollback(app.to_owned()), _ => return None })]) // f43; fu-ui: rm with an undo window
} // f43

fn agents_click(s: &AppState, id: &str) -> Option<Vec<Command>> {
    use crate::agent_sessions::Click;
    match s.agents.sessions.click(id)? {
        Click::Command(text) => p(&text),
        Click::TagFilter(Some((k, v))) => p(&format!("agents tagfilter {}", command::quote_arg(&format!("{k}={v}")))),
        Click::TagFilter(None) => p("agents tagfilter clear"),
    }
}

/// The pane-ref form of an element's `<HOST_ULID>/<PANE_ULID>`.
fn pane_cmds(r: &str, then: &str) -> Option<Vec<Command>> {
    let mut v = vec![Command::Focus(command::FocusTarget::Pane(r.to_string()))];
    v.extend(p(then)?);
    Some(v)
}

/// The click router: element id → commands. Order matters (first match wins).
pub static ROUTES: &[Route] = &[
    // popovers
    Route { prefix: "palette.item:", exact: false, commands: &["palette"], sample: "palette.item:0", history: true, resolve: |_, r, _| Some(vec![Command::PaletteOp(command::PaletteCmd::Accept(Some(r.parse().ok()?)))]) },
    Route { prefix: "palette.input", exact: true, commands: &["focus panel"], sample: "palette.input", history: true, resolve: |_, _, _| p("focus panel palette") },
    Route { prefix: "picker.item:", exact: false, commands: &["picker"], sample: "picker.item:0", history: true, resolve: |_, r, _| Some(vec![Command::Picker(command::PickerCmd::Accept(Some(r.parse().ok()?)))]) },
    Route {
        prefix: "picker.host:",
        exact: false,
        commands: &["picker"],
        sample: "picker.host:forge", history: true,
        // the active chip again = all machines
        resolve: |s, h, _| {
            let same = s.picker.as_ref().and_then(|p| p.host).is_some_and(|c| s.host_name(c) == h);
            Some(vec![Command::Picker(command::PickerCmd::Host((!same).then(|| h.to_string())))])
        },
    },
    // which-key: an item runs its binding (= pressing its key now)
    Route {
        prefix: "whichkey.item:",
        exact: false,
        commands: &["press"],
        sample: "whichkey.item:0", history: true,
        resolve: |s, r, _| {
            let idx: usize = r.parse().ok()?;
            let vm = s.view();
            let key = vm.which_key.as_ref()?.groups.iter().flat_map(|g| g.entries.iter()).nth(idx)?.key.clone();
            let km = &s.active.keymap;
            let seq = s.engine.pending_seq()?.to_vec();
            let n = seq.len();
            let chord = km
                .bindings
                .iter()
                .filter(|b| b.seq.len() > n && b.seq[..n] == seq[..])
                .map(|b| b.seq[n])
                .chain(std::iter::once(km.prefix))
                .find(|c| c.glyph() == key)?;
            Some(vec![Command::Press(chord_keys(&chord))])
        },
    },
    // the Changes diff (N3, G8)
    Route {
        prefix: "insp.diff.hunk:",
        exact: false,
        commands: &["focus panel", "inspector", "nvim open"],
        sample: "insp.diff.hunk:h1", history: false,
        // R2 N4: a single click leaves the keyboard on the diff, a double click goes to nvim
        resolve: |_, h, n| diff_cmds(Some(format!("hunk:{h}")), vec![if n < 2 { Command::NvimOpenKeepFocus(Some(command::GitUnit::Hunk)) } else { Command::NvimOpen(Some(command::GitUnit::Hunk)) }]),
    },
    Route { prefix: "insp.diff.file:", exact: false, commands: &["focus panel", "inspector", "nvim open"], sample: "insp.diff.file:src/a.rs", history: false, resolve: |_, f, n| diff_cmds(Some(format!("file:{f}")), if n >= 2 { vec![Command::NvimOpen(Some(command::GitUnit::File))] } else { vec![] }) },
    Route { prefix: "insp.diff.stage:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.stage:h1", history: false, resolve: |_, x, _| git(x, "hunk", command::GitCmd::Stage(command::GitUnit::Hunk)) },
    Route { prefix: "insp.diff.unstage:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.unstage:h1", history: false, resolve: |_, x, _| git(x, "hunk", command::GitCmd::Unstage(command::GitUnit::Hunk)) },
    Route { prefix: "insp.diff.discard:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.discard:h1", history: false, resolve: |_, x, _| git(x, "hunk", command::GitCmd::Discard(command::GitUnit::Hunk)) },
    Route { prefix: "insp.diff.file_stage:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.file_stage:a.rs", history: false, resolve: |_, x, _| git(x, "file", command::GitCmd::Stage(command::GitUnit::File)) },
    Route { prefix: "insp.diff.file_unstage:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.file_unstage:a.rs", history: false, resolve: |_, x, _| git(x, "file", command::GitCmd::Unstage(command::GitUnit::File)) },
    Route { prefix: "insp.diff.file_discard:", exact: false, commands: &["focus panel", "inspector", "git"], sample: "insp.diff.file_discard:a.rs", history: false, resolve: |_, x, _| git(x, "file", command::GitCmd::Discard(command::GitUnit::File)) },
    Route { prefix: "insp.diff.stage_all", exact: true, commands: &["focus panel", "git"], sample: "insp.diff.stage_all", history: false, resolve: |_, _, _| diff_cmds(None, vec![Command::Git(command::GitCmd::StageAll)]) },
    Route { prefix: "insp.diff.unstage_all", exact: true, commands: &["focus panel", "git"], sample: "insp.diff.unstage_all", history: false, resolve: |_, _, _| diff_cmds(None, vec![Command::Git(command::GitCmd::UnstageAll)]) },
    // plugin views (S→R6, X4)
    Route { prefix: "plugin.reload", exact: true, commands: &["plugin"], sample: "plugin.reload", history: true, resolve: |_, _, _| p("plugin reload") },
    Route {
        prefix: "plugin.open_manifest",
        exact: true,
        commands: &["inspector"],
        sample: "plugin.open_manifest", history: true,
        // §X1: the manifest on the plugin's host
        resolve: |s, _, _| {
            let res = s.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active)).map(|t| t.resource.clone())?;
            let (plugin, _) = crate::pluginview::split_kind(&res.kind)?;
            let host = s.host_name(res.host_id);
            Some(vec![Command::Inspector(command::InspectorCmd::Open { kind: "file".into(), target: format!("{host}:~/.local/share/mmux/plugins/{plugin}/plugin.toml") })])
        },
    },
    Route { prefix: "plugin.act:", exact: false, commands: &["plugin"], sample: "plugin.act:0", history: true, resolve: |_, n, _| Some(vec![Command::PluginView(command::PluginViewCmd::Action { index: n.parse().ok()?, values: None })]) },
    Route { prefix: "plugin.item:", exact: false, commands: &["plugin"], sample: "plugin.item:x", history: true, resolve: |s, r, _| plugin_row(s, &format!("plugin.item:{r}")) },
    Route { prefix: "plugin.row:", exact: false, commands: &["plugin"], sample: "plugin.row:x", history: true, resolve: |s, r, _| plugin_row(s, &format!("plugin.row:{r}")) },
    // sidebar
    Route { prefix: "sidebar.host:", exact: false, commands: &["host"], sample: "sidebar.host:forge", history: true, resolve: |_, h, _| Some(vec![Command::HostReconnect(h.to_string())]) },
    // GH #28: the footer's tabs and Agents rows (open = focus the pane, or attach a managed session)
    Route { prefix: "sidebar.foot.tab:", exact: false, commands: &["sidebar footer"], sample: "sidebar.foot.tab:hosts", history: true, resolve: |_, t, _| crate::view::SidebarFootTab::parse(t).map(|t| vec![Command::SidebarFooter(Some(t))]) },
    Route { prefix: "sidebar.foot.agent:", exact: false, commands: &["agents"], sample: "sidebar.foot.agent:x", history: true, resolve: |_, k, _| Some(vec![Command::Agents(command::AgentsCmd::Enter(Some(k.to_string())))]) },
    Route {
        prefix: "sidebar.ws:",
        exact: false,
        commands: &["workspace"],
        sample: "sidebar.ws:1", history: true,
        // a double click renames (the first click already switched; a second `workspace n` could bounce)
        resolve: |_, n, c| if c >= 2 { p("workspace rename") } else { Some(vec![Command::Workspace(n.to_string())]) },
    },
    Route {
        prefix: "sidebar.session:",
        exact: false,
        commands: &["session"],
        sample: "sidebar.session:main", history: true,
        // a double click renames (the first click opened it)
        resolve: |_, n, c| if c >= 2 { p("session rename") } else { Some(vec![Command::Session(command::SessionCmd::Open(n.to_string()))]) },
    },
    Route { prefix: "tab:", exact: false, commands: &["tab"], sample: "tab:1", history: true, resolve: |_, n, _| p(&format!("tab {n}")) },
    // status bar
    Route {
        prefix: "status.hint:",
        exact: false,
        commands: &["press", "palette"],
        sample: "status.hint:0", history: true,
        // a hint does what its key does (`⌘K commands` → palette, `⌃S keys` → the prefix)
        resolve: |s, n, _| {
            let cmd = n.parse::<usize>().ok().and_then(|i| s.view().status.hints.get(i).and_then(|h| h.command.clone()))?;
            if cmd == "@prefix" {
                return Some(vec![Command::Press(chord_keys(&s.active.keymap.prefix))]);
            }
            p(&cmd)
        },
    },
    Route { prefix: "status.agents", exact: true, commands: &["agents"], sample: "status.agents", history: true, resolve: |_, _, _| p("agents open") },
    Route { prefix: "status.relay", exact: true, commands: &["relay"], sample: "status.relay", history: true, resolve: |_, _, _| p("relay open") },
    Route {
        prefix: "status.app:",
        exact: false,
        commands: &["apps"],
        sample: "status.app:beads-fleet", history: true,
        // f37: the app's first panel, else the Apps tab
        resolve: |s, a, _| match s.apps.app(a).is_some_and(|x| !x.panels.is_empty()) {
            true => Some(vec![Command::Apps(command::AppsCmd::Panel(a.to_string()))]),
            false => p("apps open"),
        },
    },
    // inspector chrome
    Route { prefix: "insp.close", exact: true, commands: &["inspector"], sample: "insp.close", history: true, resolve: |_, _, _| p("inspector close") },
    Route { prefix: "insp.add", exact: true, commands: &["inspector"], sample: "insp.add", history: true, resolve: |_, _, _| p("inspector picker") },
    Route { prefix: "insp.collapse", exact: true, commands: &["inspector"], sample: "insp.collapse", history: true, resolve: |_, _, _| p("inspector toggle") },
    Route { prefix: "insp.expand", exact: true, commands: &["inspector"], sample: "insp.expand", history: true, resolve: |_, _, _| p("inspector toggle") },
    Route {
        prefix: "insp.tab:",
        exact: false,
        commands: &["inspector"],
        sample: "insp.tab:0", history: true,
        resolve: |s, r, _| {
            let id = format!("insp.tab:{r}");
            let i = s.view().inspector.tabs.iter().position(|t| t.id == id)?;
            Some(vec![Command::Inspector(command::InspectorCmd::Tab(i + 1))])
        },
    },
    // relay tab (bead 16)
    Route {
        prefix: "insp.relay.kill:",
        exact: false,
        commands: &["relay"],
        sample: "insp.relay.kill:b1", history: true,
        resolve: |s, r, _| {
            let id = format!("insp.relay.kill:{r}");
            match &s.view().inspector.content {
                Some(crate::view::InspectorContentView::Relay(v)) => v.bridges.iter().find(|b| b.kill_id == id).and_then(|b| p(&b.kill_command)),
                _ => None,
            }
        },
    },
    Route {
        prefix: "insp.relay.feed:",
        exact: false,
        commands: &["copy"],
        sample: "insp.relay.feed:0", history: true,
        // a denied row: its allow command onto the clipboard
        resolve: |s, r, _| {
            let id = format!("insp.relay.feed:{r}");
            match &s.view().inspector.content {
                Some(crate::view::InspectorContentView::Relay(v)) => v.feed.iter().find(|f| f.id == id).and_then(|f| f.allow_hint.clone()).filter(|h| !h.is_empty()).map(|h| vec![Command::Copy(h)]),
                _ => None,
            }
        },
    },
    // apps (harness/apps/CONTRACTS.md §12.3)
    Route { prefix: "insp.apps.action:", exact: false, commands: &["apps"], sample: "insp.apps.action:restart:beads-fleet", history: true, resolve: |_, r, _| apps_action(r) },
    // f43: the Apps tab's rows and inline confirm are core state (were Swift-local): click = a command
    Route { prefix: "insp.apps.confirm:", exact: false, commands: &["apps"], sample: "insp.apps.confirm:rm:beads-fleet", history: true, resolve: |_, r, _| apps_confirm(r) }, // f43
    Route { prefix: "toast.undo:apps.rm:", exact: false, commands: &["apps"], sample: "toast.undo:apps.rm:beads-fleet", history: false, resolve: |_, a, _| Some(vec![Command::Apps(command::AppsCmd::Undo(a.to_owned()))]) }, // fu-ui: the undo toast's button
    Route { prefix: "insp.apps.cancel:", exact: false, commands: &["apps"], sample: "insp.apps.cancel:rm:beads-fleet", history: false, resolve: |_, _, _| Some(vec![Command::Apps(command::AppsCmd::Cancel)]) }, // f43
    Route { prefix: "insp.apps.row:", exact: false, commands: &["apps"], sample: "insp.apps.row:beads-fleet", history: false, resolve: |_, a, _| Some(vec![Command::Apps(command::AppsCmd::Toggle(a.to_owned()))]) }, // f43
    // live settings: the scope cycles (Swift pops up the list), a field edits, its reset drops the override at the scope shown
    Route { prefix: "insp.apps.settings.scope:", exact: false, commands: &["apps"], sample: "insp.apps.settings.scope:beads-fleet", history: false, resolve: |_, a, _| Some(vec![Command::Apps(command::AppsCmd::Scope(a.to_owned(), "next".into()))]) },
    Route { prefix: "insp.apps.setting:", exact: false, commands: &["apps"], sample: "insp.apps.setting:beads-fleet/workers", history: false, resolve: |_, t, _| Some(vec![Command::Apps(command::AppsCmd::Edit(t.to_owned()))]) },
    Route { prefix: "insp.apps.setting.reset:", exact: false, commands: &["apps"], sample: "insp.apps.setting.reset:beads-fleet/workers", history: true, resolve: |s, t, _| {
        let (app, key) = t.split_once('/')?;
        Some(vec![Command::Apps(command::AppsCmd::Unset(app.to_owned(), s.apps.scope(app).unwrap_or("*").to_owned(), key.to_owned()))])
    } },
    Route { prefix: "insp.apps.instance:", exact: false, commands: &["apps"], sample: "insp.apps.instance:beads-fleet/server@atlas", history: false, resolve: |_, k, _| Some(vec![Command::Apps(command::AppsCmd::Select(k.to_owned()))]) }, // f43
    Route { prefix: "sheet.consent.grant:", exact: false, commands: &["apps"], sample: "sheet.consent.grant:forge:pane.spawn", history: true, resolve: |_, ng, _| Some(vec![Command::Apps(command::AppsCmd::Consent(command::ConsentCmd::Toggle(ng.to_string())))]) },
    Route { prefix: "sheet.consent.approve", exact: true, commands: &["apps"], sample: "sheet.consent.approve", history: true, resolve: |_, _, _| p("apps consent approve") },
    Route { prefix: "sheet.consent.cancel", exact: true, commands: &["apps"], sample: "sheet.consent.cancel", history: true, resolve: |_, _, _| p("apps consent cancel") },
    // the hook sheet (docs/hooks.md)
    Route { prefix: "sheet.hook.button:", exact: false, commands: &["hooks"], sample: "sheet.hook.button:retry", history: false, resolve: |_, b, _| Some(vec![Command::Hooks(command::HooksCmd::Press(b.to_string()))]) },
    Route { prefix: "toast.hook.show:", exact: false, commands: &["hooks"], sample: "toast.hook.show:security-key", history: false, resolve: |_, n, _| Some(vec![Command::Hooks(command::HooksCmd::Show(n.to_string()))]) },
    Route { prefix: "toast.hook.retry:", exact: false, commands: &["hooks"], sample: "toast.hook.retry:security-key", history: true, resolve: |_, n, _| Some(vec![Command::Hooks(command::HooksCmd::Run(n.to_string()))]) },
    // the "Pair a phone…" sheet (docs/mobile.md)
    Route { prefix: "sheet.pair.host:", exact: false, commands: &["pair-phone"], sample: "sheet.pair.host:atlas", history: false, resolve: |_, h, _| Some(vec![Command::PairPhone(command::PairCmd::Toggle(h.to_string()))]) },
    Route { prefix: "sheet.pair.label", exact: true, commands: &["pair-phone"], sample: "sheet.pair.label", history: false, resolve: |_, _, _| p("pair-phone label") },
    Route { prefix: "sheet.pair.regenerate", exact: true, commands: &["pair-phone"], sample: "sheet.pair.regenerate", history: false, resolve: |_, _, _| p("pair-phone regenerate") },
    Route { prefix: "sheet.pair.close", exact: true, commands: &["pair-phone"], sample: "sheet.pair.close", history: false, resolve: |_, _, _| p("pair-phone close") },
    // agents (a10, a11, f52)
    Route { prefix: "insp.agents.filter:", exact: false, commands: &["agents"], sample: "insp.agents.filter:all", history: true, resolve: |_, f, _| crate::agents::AgentFilter::parse(f).map(|_| vec![Command::Agents(command::AgentsCmd::Filter(f.to_string()))]) },
    Route {
        prefix: "insp.agents.row:",
        exact: false,
        commands: &["agents"],
        sample: "insp.agents.row:x", history: true,
        resolve: |s, r, _| {
            let id = format!("insp.agents.row:{r}");
            match &s.view().inspector.content {
                Some(crate::view::InspectorContentView::Agents(v)) => v.rows.iter().find(|x| x.id == id).filter(|x| !x.key.is_empty()).map(|x| vec![Command::Agents(command::AgentsCmd::Focus(x.key.clone()))]),
                _ => None,
            }
        },
    },
    Route { prefix: "insp.agents.", exact: false, commands: &["agents"], sample: "insp.agents.tagfilter:clear", history: true, resolve: |s, r, _| agents_click(s, &format!("insp.agents.{r}")) },
    Route { prefix: "pane.agentrelease:", exact: false, commands: &["agents"], sample: "pane.agentrelease:as-x", history: true, resolve: |s, r, _| agents_click(s, &format!("pane.agentrelease:{r}")) },
    // toasts, dead panes (V6)
    Route { prefix: "toast:", exact: false, commands: &["toast"], sample: "toast:1", history: true, resolve: |_, n, _| Some(vec![Command::ToastDismiss(n.parse().ok()?)]) },
    Route { prefix: "pane.restart:", exact: false, commands: &["focus pane", "pane"], sample: "pane.restart:h/p", history: true, resolve: |_, r, _| pane_cmds(r, "pane respawn") },
    Route { prefix: "pane.close:", exact: false, commands: &["focus pane", "pane"], sample: "pane.close:h/p", history: true, resolve: |_, r, _| pane_cmds(r, "pane close") },
];

fn plugin_row(s: &AppState, id: &str) -> Option<Vec<Command>> {
    use crate::pluginview::PluginBody;
    let (_, m) = s.active_plugin_view()?;
    let act = match &m.body {
        PluginBody::Tree { rows } | PluginBody::List { rows } => rows.iter().find(|r| r.id == id).and_then(|r| r.action.clone()),
        PluginBody::Table { rows, .. } => rows.iter().find(|r| r.id == id).and_then(|r| r.action.clone()),
        _ => None,
    }?;
    let index = act.strip_prefix("plugin.act:")?.parse().ok()?;
    Some(vec![Command::PluginView(command::PluginViewCmd::Action { index, values: None })])
}

/// The route for an element id.
pub fn route_of(id: &str) -> Option<&'static Route> {
    ROUTES.iter().find(|r| r.matches(id))
}

/// Click on element `id` (`count` = 2 for a double click) → the commands to run. None = nothing.
pub fn route_click(s: &AppState, id: &str, count: u8) -> Option<Vec<Command>> {
    let r = route_of(id)?;
    let rest = if r.exact { "" } else { &id[r.prefix.len()..] };
    (r.resolve)(s, rest, count)
}

// =================================================================== the allowlist

/// An input path that is deliberately not a command (CONTRACTS §19.2), with its reason.
pub struct Allowed {
    /// Element id prefix, Swift intent name (`intent:<name>`), or `<site> <key>`.
    pub what: &'static str,
    pub reason: &'static str,
    /// The command that does the same from the keyboard, if any.
    pub equivalent: Option<&'static str>,
}

/// Every input path that does not dispatch a [`Command`]: pure text editing, pointer-position
/// dependent drags, Swift-local view state, and the transports commands ride on.
pub static ALLOWED: &[Allowed] = &[
    // ---- element ids the router does not run (Swift-owned or inert)
    Allowed { what: "insp.apps.menu", reason: "Swift's popup of an app setting's choices / the Settings scope (the click opened it): the chosen item dispatches `apps set …` / `apps scope …` itself", equivalent: Some("apps set") },
    Allowed { what: "sheet.connect.submit", reason: "the answer is the Swift field's text: Swift dispatches `connect submit <text>` itself", equivalent: Some("connect submit") },
    Allowed { what: "sheet.connect.cancel", reason: "a Swift control over the panes: Swift dispatches `connect cancel` itself", equivalent: Some("connect cancel") },
    Allowed { what: "sheet.connect.remember", reason: "a Swift control over the panes: Swift dispatches `connect remember on|off` itself", equivalent: Some("connect remember") },
    Allowed { what: "sheet.connect.otp", reason: "text field: typing is text editing", equivalent: None },
    Allowed { what: "sheet.connect.step:", reason: "progress line, not a control", equivalent: None },
    Allowed { what: "sheet.hook.output", reason: "the hook's output text, not a control", equivalent: None },
    Allowed { what: "sheet.pair", reason: "the pair sheet's frame (container)", equivalent: None },
    Allowed { what: "sheet.pair.qr", reason: "the QR code (an image to scan, not a control)", equivalent: None },
    Allowed { what: "sheet.pair.hint", reason: "the pair sheet's help line (text)", equivalent: None },
    Allowed { what: "sheet.pair.expiry", reason: "the pair sheet's countdown (text; Regenerate is sheet.pair.regenerate)", equivalent: None },
    Allowed { what: "sheet.pair.failed:", reason: "a machine that issued no token (text)", equivalent: None },
    Allowed { what: "sheet.pair.error", reason: "why no QR could be made (text)", equivalent: None },
    Allowed { what: "sheet.consent.schedule:", reason: "a scheduled job's plain-words line on the consent sheet, not a control", equivalent: None },
    Allowed { what: "sheet.consent.blobs", reason: "the app's blob storage line (quota, ttl) on the consent sheet, not a control", equivalent: None },
    Allowed { what: "palette", reason: "the popover's frame (clicks inside it that hit no row do nothing)", equivalent: None },
    Allowed { what: "picker", reason: "the popover's frame", equivalent: None },
    Allowed { what: "picker.input", reason: "text field: typing is text editing", equivalent: None },
    Allowed { what: "whichkey", reason: "the popover's frame", equivalent: None },
    Allowed { what: "plugin.form.submit", reason: "the form's values are Swift's: Swift dispatches `plugin action <n> --values …`", equivalent: Some("plugin action") },
    Allowed { what: "plugin.field", reason: "plugin form controls: text editing / Swift-local values until submit", equivalent: None },
    Allowed { what: "split:", reason: "pointer-position drag of a split handle (DragSplit with x, y)", equivalent: Some("resize") },
    Allowed { what: "sidebar.foot.divider", reason: "GH #28: pointer-position drag of the sidebar footer's divider (SidebarFootResize with the height)", equivalent: None },
    Allowed { what: "sidebar.foot.empty", reason: "GH #28: the footer's \"No agents running\" line (text)", equivalent: None },
    Allowed { what: "pane:", reason: "a click in a pane focuses it and goes to the terminal (selection, mouse reporting, ⌘-click at the pointer)", equivalent: Some("focus pane") },
    // ---- ffi intercepts (crates/mmux-ffi/src/core.rs native_field_key)
    Allowed { what: "intent:palette_query", reason: "typing / ⌫ / ⌘V in the palette field is text editing (the query)", equivalent: None },
    Allowed { what: "intent:picker_query", reason: "typing / ⌫ / ⌘V in the picker field is text editing (the query)", equivalent: None },
    Allowed { what: "intent:user_input", reason: "marks real input (takes control back from a driving agent); not an action", equivalent: Some("cancel") },
    // ---- Swift transports (not user actions)
    Allowed { what: "intent:command", reason: "the command transport", equivalent: None },
    Allowed { what: "intent:commands", reason: "the typed command transport", equivalent: None },
    Allowed { what: "intent:text_field_focus", reason: "which native text field has the keyboard (routes plain keys to Swift)", equivalent: None },
    Allowed { what: "intent:selection", reason: "the terminal selection Swift owns (sent with ⌃S a)", equivalent: None },
    Allowed { what: "intent:hosted_panes", reason: "herdr layout geometry report", equivalent: None },
    Allowed { what: "intent:appearance", reason: "system dark / light report", equivalent: None },
    Allowed { what: "intent:app_active", reason: "app activation report", equivalent: None },
    Allowed { what: "intent:native_status", reason: "notification permission / dock badge report", equivalent: None },
    Allowed { what: "intent:focus", reason: "herdr canvas: the hosted pane under the pointer takes focus (pointer position)", equivalent: Some("focus pane") },
];

/// Is `what` allowlisted (exact, or a prefix entry ending in `:` / `.`)?
pub fn allowed(what: &str) -> Option<&'static Allowed> {
    ALLOWED.iter().find(|a| a.what == what || ((a.what.ends_with(':') || a.what.ends_with('.')) && what.starts_with(a.what)) || (a.what == "plugin.field" && what.starts_with("plugin.field")))
}
