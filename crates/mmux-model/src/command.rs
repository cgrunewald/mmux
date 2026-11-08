//! The command language (§13 "Command language"): one string syntax used by key
//! bindings, the palette, `mmux <cmd>` and plugins. Hand-written parser over a
//! static registry (the registry also feeds `mmux keys --list`, the palette and
//! `config check`, so they never disagree).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::layout::{Axis, Dir, SplitDir};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusTarget {
    Dir(Dir),
    Next,
    Prev,
    Last,
    Pane(String),
    Panel(String),
    AgentNext,
    AgentPrev,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeTarget {
    Dir(Dir),
    Smart,
    SmartOpposite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutArg {
    Tiles,
    Accordion,
    Horizontal,
    Vertical,
    HTiles,
    VTiles,
    HAccordion,
    VAccordion,
}

impl LayoutArg {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "tiles" => Self::Tiles,
            "accordion" => Self::Accordion,
            "horizontal" => Self::Horizontal,
            "vertical" => Self::Vertical,
            "h_tiles" => Self::HTiles,
            "v_tiles" => Self::VTiles,
            "h_accordion" => Self::HAccordion,
            "v_accordion" => Self::VAccordion,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Tiles => "tiles",
            Self::Accordion => "accordion",
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
            Self::HTiles => "h_tiles",
            Self::VTiles => "v_tiles",
            Self::HAccordion => "h_accordion",
            Self::VAccordion => "v_accordion",
        }
    }
    /// (axis, accordion) this arg sets.
    pub fn effect(self) -> (Option<Axis>, Option<bool>) {
        match self {
            Self::Tiles => (None, Some(false)),
            Self::Accordion => (None, Some(true)),
            Self::Horizontal => (Some(Axis::H), None),
            Self::Vertical => (Some(Axis::V), None),
            Self::HTiles => (Some(Axis::H), Some(false)),
            Self::VTiles => (Some(Axis::V), Some(false)),
            Self::HAccordion => (Some(Axis::H), Some(true)),
            Self::VAccordion => (Some(Axis::V), Some(true)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabCmd {
    New,
    Next,
    Prev,
    Close,
    Rename(Option<String>),
    Select(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneCmd {
    New { host: Option<String>, kind: Option<String>, cmd: Option<String> },
    Close,
    Kill,
    Respawn,
    Detach,
    Mark(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCmd {
    New { name: Option<String>, host: Option<String> },
    Attach(String),
    Rename(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitUnit {
    Hunk,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitCmd {
    Stage(GitUnit),
    Unstage(GitUnit),
    Commit { prompt: bool, message: Option<String> },
    /// `git discard hunk|file`: drop worktree changes (G8).
    Discard(GitUnit),
    /// `git stage all` / `git unstage all`: every file of the Changes diff.
    StageAll,
    UnstageAll,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorCmd {
    Toggle,
    Picker,
    Next,
    Prev,
    Pin,
    Close,
    /// `inspector open <kind> <host>:<uri>`
    Open { kind: String, target: String },
    /// `inspector follow`: toggle follow-focus of the active tab (unpins it).
    Follow,
    /// `inspector select hunk:<id>|file:<path>|next|prev`: the diff cursor (G8).
    Select(String),
    /// `inspector layout unified|split|toggle`: diff display (G8).
    Layout(String),
}

/// `relay open|config` · `relay kill-bridge <id>` (docs/relay.html).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayCmd {
    /// Open / focus the Relay inspector tab.
    Open,
    /// Close a bridge's live connections.
    KillBridge(String),
    /// Open relay.toml.
    Config,
}

/// `agents open|next` · `agents alerts on|off|toggle` (harness/agents/CONTRACTS.md §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsCmd {
    /// Open / focus the Agents inspector tab.
    Open,
    /// Focus the next agent that needs you, then the next done one.
    Next,
    /// Alerts on (`Some(true)`), off (`Some(false)`) or toggle (`None`).
    Alerts(Option<bool>),
    /// f52: `agents release <sid>`: end human mode (CONTRACTS §17.6). // f52
    Release(String), // f52
    /// f52: `agents tag <sid> k=v …` (no tags: ask for them). // f52
    Tag(String, Vec<String>), // f52
    /// f52: `agents untag <sid> <k> …`. // f52
    Untag(String, Vec<String>), // f52
    /// f52: `agents tagfilter <k>=<v>|<k>|clear`: the Agents tab's tag filter. // f52
    TagFilter(Option<String>), // f52
}

/// `apps open` · `apps restart|rollback <app>` · `apps logs <app>[/<role>@<node>]`
/// (harness/apps/CONTRACTS.md §12.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppsCmd {
    /// Open / focus the Apps inspector tab.
    Open,
    Restart(String),
    Rollback(String),
    /// `<app>` or `<app>/<role>@<node>`.
    Logs(String),
}

/// `paste image` · `paste clipboard-bridge on|off` (harness/agents/CONTRACTS.md §8, §11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteCmd {
    /// Paste the clipboard's image/files into the focused pane (= ⌘V with an image).
    Image,
    /// Clipboard bridge for this run: on / off.
    ClipboardBridge(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", content = "args", rename_all = "snake_case")]
pub enum Command {
    Focus(FocusTarget),
    Move(Dir),
    Swap(Dir),
    JoinWith(Dir),
    Split { dir: SplitDir, host: Option<String>, cmd: Option<String> },
    Resize { target: ResizeTarget, amount: i32 },
    BalanceSizes,
    Zoom,
    FlattenTab,
    Layout(Vec<LayoutArg>),
    Workspace(String),
    WorkspaceBackAndForth,
    /// `workspace rename [name]`: no name asks in the palette; an empty name goes back to the number.
    WorkspaceRename(Option<String>),
    MovePaneToWorkspace(String),
    Tab(TabCmd),
    Pane(PaneCmd),
    Session(SessionCmd),
    SendKeys(String),
    SendPrefix,
    WorktreeNew { branch: Option<String>, base: Option<String>, prompt: bool },
    Git(GitCmd),
    NvimOpen(Option<GitUnit>),
    Palette,
    PanelToggle(String),
    Mode(String),
    ReloadConfig,
    /// R-SINGLE: copy the bundled `mmux` to ~/.local/bin (+ `mmuxd` link).
    InstallCli,
    /// herdr-app layouts and themes: `herdr layout <name>|off`, `herdr theme <name>`, `herdr reload`.
    Herdr(Vec<String>),
    ExecAndForget(String),
    /// R-AUTOCONNECT: `system wake|network`, posted by the app on NSWorkspace
    /// didWake / an NWPathMonitor change: retry offline hosts now.
    System(String),
    Notify(String),
    Plugin { id: String, cmd: String, args: Vec<String> },
    Inspector(InspectorCmd),
    Relay(RelayCmd),
    Agents(AgentsCmd),
    Apps(AppsCmd),
    Paste(PasteCmd),
    Repeat,
    Talk,
    Say(String),
    /// Cancel / take back control (Esc while an agent drives, close popovers).
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct CommandError {
    pub message: String,
}

fn cerr<T>(m: impl Into<String>) -> Result<T, CommandError> {
    Err(CommandError { message: m.into() })
}

/// Shell-like tokenizer: whitespace separated, '..' and ".." quoting, backslash escapes.
pub fn tokenize(s: &str) -> Result<Vec<String>, CommandError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' | '"' => {
                have = true;
                let q = c;
                let mut closed = false;
                while let Some(d) = it.next() {
                    if d == q {
                        closed = true;
                        break;
                    }
                    if d == '\\' && q == '"' {
                        if let Some(e) = it.next() {
                            cur.push(e);
                        }
                        continue;
                    }
                    cur.push(d);
                }
                if !closed {
                    return cerr("unterminated quote");
                }
            }
            '\\' => {
                have = true;
                if let Some(e) = it.next() {
                    cur.push(e);
                }
            }
            c if c.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            ';' => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
                out.push(";".into());
            }
            c => {
                have = true;
                cur.push(c);
            }
        }
    }
    if have {
        out.push(cur);
    }
    Ok(out)
}

pub fn quote_arg(s: &str) -> String {
    quote(s)
}

fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:~@+=,%<>".contains(c)) {
        s.to_string()
    } else if !s.contains('\'') {
        format!("'{s}'")
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Small flag parser: positional + `--flag value` + `--switch`.
struct Args {
    pos: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

fn split_args(toks: &[String], value_flags: &[&str], switch_flags: &[&str]) -> Result<Args, CommandError> {
    let mut pos = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if let Some(f) = t.strip_prefix("--") {
            let (name, inline) = match f.split_once('=') {
                Some((a, b)) => (a, Some(b.to_string())),
                None => (f, None),
            };
            if value_flags.contains(&name) {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        toks.get(i).cloned().ok_or_else(|| CommandError { message: format!("--{name} needs a value") })?
                    }
                };
                flags.push((name.to_string(), Some(v)));
            } else if switch_flags.contains(&name) {
                flags.push((name.to_string(), None));
            } else {
                return cerr(format!("unknown flag --{name}"));
            }
        } else {
            pos.push(t.clone());
        }
        i += 1;
    }
    Ok(Args { pos, flags })
}

impl Args {
    fn flag(&self, n: &str) -> Option<String> {
        self.flags.iter().rev().find(|(k, _)| k == n).and_then(|(_, v)| v.clone())
    }
    fn switch(&self, n: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == n)
    }
}

fn dir_arg(v: Option<&String>, usage: &str) -> Result<Dir, CommandError> {
    v.and_then(|s| Dir::parse(s)).ok_or_else(|| CommandError { message: format!("usage: {usage}") })
}

fn no_more(a: &Args, n: usize, usage: &str) -> Result<(), CommandError> {
    if a.pos.len() > n {
        return cerr(format!("unexpected `{}` (usage: {usage})", a.pos[n]));
    }
    Ok(())
}

/// Parse one command string.
pub fn parse(s: &str) -> Result<Command, CommandError> {
    let toks = tokenize(s)?;
    parse_tokens(&toks)
}

/// Parse a chain. `;` separates commands inside one string.
pub fn parse_chain(s: &str) -> Result<Vec<Command>, CommandError> {
    let toks = tokenize(s)?;
    let mut out = Vec::new();
    for part in toks.split(|t| t == ";") {
        if !part.is_empty() {
            out.push(parse_tokens(part)?);
        }
    }
    if out.is_empty() {
        return cerr("empty command");
    }
    Ok(out)
}

pub fn parse_tokens(toks: &[String]) -> Result<Command, CommandError> {
    let Some(verb) = toks.first() else { return cerr("empty command") };
    let rest = &toks[1..];
    let verb = verb.as_str();
    // herdr alias as a command name (`focus_pane_left`, `switch_workspace 3`)
    if let Some(a) = herdr_alias(verb).filter(|_| verb.contains('_')) {
        let arg = rest.first().map(|s| s.as_str());
        if a.takes_arg && arg.is_none() {
            return cerr(format!("{verb} needs an argument"));
        }
        let s = a.expand(arg);
        let mut c = parse(&s)?;
        if !a.takes_arg && !rest.is_empty() {
            // allow trailing args only for aliases whose command takes them
            let mut t = tokenize(&s)?;
            t.extend(rest.iter().cloned());
            c = parse_tokens(&t)?;
        }
        return Ok(c);
    }
    let c = match verb {
        "focus" => {
            let a = split_args(rest, &[], &[])?;
            let u = "focus left|down|up|right|next|prev|last | focus pane <ref> | focus panel <name>";
            match a.pos.first().map(|s| s.as_str()) {
                Some("pane") => {
                    let r = a.pos.get(1).ok_or_else(|| CommandError { message: "focus pane <ref>".into() })?;
                    no_more(&a, 2, u)?;
                    Command::Focus(FocusTarget::Pane(r.clone()))
                }
                Some("panel") => {
                    let r = a.pos.get(1).ok_or_else(|| CommandError { message: "focus panel <name>".into() })?;
                    no_more(&a, 2, u)?;
                    Command::Focus(FocusTarget::Panel(r.clone()))
                }
                Some("agent") => {
                    let t = match a.pos.get(1).map(|s| s.as_str()) {
                        Some("next") => FocusTarget::AgentNext,
                        Some("prev") => FocusTarget::AgentPrev,
                        _ => return cerr("usage: focus agent next|prev"),
                    };
                    Command::Focus(t)
                }
                Some("next") => {
                    no_more(&a, 1, u)?;
                    Command::Focus(FocusTarget::Next)
                }
                Some("prev") => {
                    no_more(&a, 1, u)?;
                    Command::Focus(FocusTarget::Prev)
                }
                Some("last") => {
                    no_more(&a, 1, u)?;
                    Command::Focus(FocusTarget::Last)
                }
                _ => {
                    no_more(&a, 1, u)?;
                    Command::Focus(FocusTarget::Dir(dir_arg(a.pos.first(), u)?))
                }
            }
        }
        "move" | "swap" | "join-with" => {
            let a = split_args(rest, &[], &[])?;
            let u = format!("{verb} left|down|up|right");
            no_more(&a, 1, &u)?;
            let d = dir_arg(a.pos.first(), &u)?;
            match verb {
                "move" => Command::Move(d),
                "swap" => Command::Swap(d),
                _ => Command::JoinWith(d),
            }
        }
        "split" => {
            let a = split_args(rest, &["host", "cmd"], &[])?;
            let u = "split right|down|left|up [--host h] [--cmd …]";
            no_more(&a, 1, u)?;
            let dir = match a.pos.first().map(|s| s.as_str()) {
                Some("right") | None => SplitDir::Right,
                Some("down") => SplitDir::Down,
                Some("left") => SplitDir::Left,
                Some("up") => SplitDir::Up,
                Some(_) => return cerr(format!("usage: {u}")),
            };
            Command::Split { dir, host: a.flag("host"), cmd: a.flag("cmd") }
        }
        "resize" => {
            let u = "resize left|down|up|right|smart|smart-opposite ±n";
            let t = rest.first().ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            let target = match t.as_str() {
                "smart" => ResizeTarget::Smart,
                "smart-opposite" => ResizeTarget::SmartOpposite,
                d => ResizeTarget::Dir(Dir::parse(d).ok_or_else(|| CommandError { message: format!("usage: {u}") })?),
            };
            let n = rest.get(1).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            let amount: i32 = n.trim_start_matches('+').parse().map_err(|_| CommandError { message: format!("bad amount `{n}` (usage: {u})") })?;
            if rest.len() > 2 {
                return cerr(format!("unexpected `{}` (usage: {u})", rest[2]));
            }
            Command::Resize { target, amount }
        }
        "balance-sizes" => simple(rest, Command::BalanceSizes)?,
        "zoom" => simple(rest, Command::Zoom)?,
        "flatten-tab" | "flatten-workspace-tree" => simple(rest, Command::FlattenTab)?,
        "layout" => {
            if rest.is_empty() {
                return cerr("usage: layout tiles|accordion|horizontal|vertical …");
            }
            let mut v = Vec::new();
            for t in rest {
                v.push(LayoutArg::parse(t).ok_or_else(|| CommandError { message: format!("unknown layout `{t}`") })?);
            }
            Command::Layout(v)
        }
        "workspace" => {
            let a = split_args(rest, &["position"], &[])?;
            if let Some(p) = a.flag("position") {
                Command::Workspace(p)
            } else {
                match a.pos.first().map(|s| s.as_str()) {
                    Some("focus") => {
                        let n = a.pos.get(1).ok_or_else(|| CommandError { message: "usage: workspace <n|name>".into() })?;
                        Command::Workspace(n.clone())
                    }
                    Some("back-and-forth") => Command::WorkspaceBackAndForth,
                    Some("rename") => Command::WorkspaceRename((a.pos.len() > 1).then(|| a.pos[1..].join(" "))),
                    Some(n) => {
                        no_more(&a, 1, "workspace <n|name>")?;
                        Command::Workspace(n.to_string())
                    }
                    None => return cerr("usage: workspace <n|name>"),
                }
            }
        }
        "workspace-back-and-forth" => simple(rest, Command::WorkspaceBackAndForth)?,
        "move-pane-to-workspace" | "move-node-to-workspace" => {
            let n = rest.first().ok_or_else(|| CommandError { message: "usage: move-pane-to-workspace <n>".into() })?;
            Command::MovePaneToWorkspace(n.clone())
        }
        "tab" => {
            let u = "tab new|next|prev|close|rename [name]|<n>";
            match rest.first().map(|s| s.as_str()) {
                Some("new") => Command::Tab(TabCmd::New),
                Some("next") => Command::Tab(TabCmd::Next),
                Some("prev") | Some("previous") => Command::Tab(TabCmd::Prev),
                Some("close") => Command::Tab(TabCmd::Close),
                Some("rename") => Command::Tab(TabCmd::Rename(join_rest(&rest[1..]))),
                Some(n) if n.parse::<usize>().is_ok_and(|n| n >= 1) => Command::Tab(TabCmd::Select(n.parse().unwrap_or(1))),
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "pane" => {
            let u = "pane new [--host h] [--kind k] [--cmd c] | close | kill | respawn | detach | mark <program>";
            match rest.first().map(|s| s.as_str()) {
                Some("new") => {
                    let a = split_args(&rest[1..], &["host", "kind", "cmd"], &[])?;
                    no_more(&a, 0, u)?;
                    if let Some(k) = a.flag("kind") {
                        if !["shell", "nvim", "command", "plugin"].contains(&k.as_str()) {
                            return cerr(format!("unknown pane kind `{k}` (shell|nvim|command|plugin)"));
                        }
                    }
                    Command::Pane(PaneCmd::New { host: a.flag("host"), kind: a.flag("kind"), cmd: a.flag("cmd") })
                }
                Some("close") => Command::Pane(PaneCmd::Close),
                Some("kill") => Command::Pane(PaneCmd::Kill),
                Some("respawn") => Command::Pane(PaneCmd::Respawn),
                Some("detach") => Command::Pane(PaneCmd::Detach),
                Some("mark") => {
                    let p = rest.get(1).ok_or_else(|| CommandError { message: "usage: pane mark <program>".into() })?;
                    Command::Pane(PaneCmd::Mark(p.clone()))
                }
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "session" => {
            let u = "session new [name] [--host h] | attach <name> | rename [name]";
            match rest.first().map(|s| s.as_str()) {
                Some("new") => {
                    let a = split_args(&rest[1..], &["host"], &[])?;
                    no_more(&a, 1, u)?;
                    Command::Session(SessionCmd::New { name: a.pos.first().cloned(), host: a.flag("host") })
                }
                Some("attach") => Command::Session(SessionCmd::Attach(
                    rest.get(1).cloned().ok_or_else(|| CommandError { message: "usage: session attach <name>".into() })?,
                )),
                Some("rename") => Command::Session(SessionCmd::Rename(join_rest(&rest[1..]))),
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "send-keys" => {
            if rest.is_empty() {
                return cerr("usage: send-keys <keys>");
            }
            let s = rest.join(" ");
            crate::keys::parse_ctl_keys(&s).map_err(|e| CommandError { message: format!("send-keys: {e}") })?;
            Command::SendKeys(s)
        }
        "send-prefix" => simple(rest, Command::SendPrefix)?,
        "worktree" => {
            let u = "worktree new [--branch b] [--base ref] [--prompt]";
            if rest.first().map(|s| s.as_str()) != Some("new") {
                return cerr(format!("usage: {u}"));
            }
            let a = split_args(&rest[1..], &["branch", "base"], &["prompt"])?;
            no_more(&a, 0, u)?;
            Command::WorktreeNew { branch: a.flag("branch"), base: a.flag("base"), prompt: a.switch("prompt") }
        }
        "git" => {
            let u = "git stage|unstage|discard hunk|file | git stage|unstage all | git commit [--prompt] [-m msg]";
            match rest.first().map(|s| s.as_str()) {
                Some("stage") if rest.get(1).map(|s| s.as_str()) == Some("all") && rest.len() == 2 => Command::Git(GitCmd::StageAll),
                Some("unstage") if rest.get(1).map(|s| s.as_str()) == Some("all") && rest.len() == 2 => Command::Git(GitCmd::UnstageAll),
                Some("discard") => match rest.get(1).map(|s| s.as_str()) {
                    Some("hunk") if rest.len() == 2 => Command::Git(GitCmd::Discard(GitUnit::Hunk)),
                    Some("file") if rest.len() == 2 => Command::Git(GitCmd::Discard(GitUnit::File)),
                    _ => return cerr(format!("usage: {u}")),
                },
                Some(v @ ("stage" | "unstage")) => {
                    let unit = match rest.get(1).map(|s| s.as_str()) {
                        Some("hunk") => GitUnit::Hunk,
                        Some("file") => GitUnit::File,
                        _ => return cerr(format!("usage: {u}")),
                    };
                    if v == "stage" {
                        Command::Git(GitCmd::Stage(unit))
                    } else {
                        Command::Git(GitCmd::Unstage(unit))
                    }
                }
                Some("commit") => {
                    let a = split_args(&rest[1..], &["message", "m"], &["prompt"])?;
                    no_more(&a, 0, u)?;
                    Command::Git(GitCmd::Commit { prompt: a.switch("prompt"), message: a.flag("message").or(a.flag("m")) })
                }
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "nvim" => {
            let u = "nvim open [hunk|file]";
            if rest.first().map(|s| s.as_str()) != Some("open") {
                return cerr(format!("usage: {u}"));
            }
            let unit = match rest.get(1).map(|s| s.as_str()) {
                None => None,
                Some("hunk") => Some(GitUnit::Hunk),
                Some("file") => Some(GitUnit::File),
                _ => return cerr(format!("usage: {u}")),
            };
            Command::NvimOpen(unit)
        }
        "palette" => simple(rest, Command::Palette)?,
        "panel" => {
            if rest.first().map(|s| s.as_str()) != Some("toggle") || rest.len() != 2 {
                return cerr("usage: panel toggle <name>");
            }
            Command::PanelToggle(rest[1].clone())
        }
        "mode" => {
            if rest.len() != 1 {
                return cerr("usage: mode <name>");
            }
            Command::Mode(rest[0].clone())
        }
        "reload-config" => simple(rest, Command::ReloadConfig)?,
        "install-cli" => simple(rest, Command::InstallCli)?,
        "exec-and-forget" => {
            if rest.is_empty() {
                return cerr("usage: exec-and-forget <sh>");
            }
            Command::ExecAndForget(rest.join(" "))
        }
        "herdr" => match rest.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
            ["layout", _] | ["theme", _] | ["reload"] => Command::Herdr(rest.to_vec()),
            _ => return cerr("usage: herdr layout <name>|off | herdr theme <name> | herdr reload"),
        },
        "system" => match rest.first().map(|s| s.as_str()) {
            Some(e @ ("wake" | "network")) if rest.len() == 1 => Command::System(e.into()),
            _ => return cerr("usage: system wake|network"),
        },
        "notify" => {
            if rest.is_empty() {
                return cerr("usage: notify <text>");
            }
            Command::Notify(rest.join(" "))
        }
        "say" => {
            if rest.is_empty() {
                return cerr("usage: say <text>");
            }
            Command::Say(rest.join(" "))
        }
        "plugin" => {
            let u = "plugin <id>.<cmd> [args]";
            let t = rest.first().ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            let (id, cmd) = t.split_once('.').filter(|(a, b)| !a.is_empty() && !b.is_empty()).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            Command::Plugin { id: id.into(), cmd: cmd.into(), args: rest[1..].to_vec() }
        }
        "inspector" => {
            let u = "inspector toggle|picker|next|prev|pin|close | inspector open <kind> <host>:<uri>";
            match rest.first().map(|s| s.as_str()) {
                Some("toggle") => Command::Inspector(InspectorCmd::Toggle),
                Some("picker") => Command::Inspector(InspectorCmd::Picker),
                Some("next") => Command::Inspector(InspectorCmd::Next),
                Some("prev") => Command::Inspector(InspectorCmd::Prev),
                Some("pin") => Command::Inspector(InspectorCmd::Pin),
                Some("close") => Command::Inspector(InspectorCmd::Close),
                Some("follow") if rest.len() == 1 => Command::Inspector(InspectorCmd::Follow),
                Some("select") if rest.len() == 2 => {
                    let t = &rest[1];
                    if !(t == "next" || t == "prev" || t.starts_with("hunk:") || t.starts_with("file:")) {
                        return cerr("usage: inspector select hunk:<id>|file:<path>|next|prev");
                    }
                    Command::Inspector(InspectorCmd::Select(t.clone()))
                }
                Some("layout") if rest.len() == 2 && ["unified", "split", "toggle"].contains(&rest[1].as_str()) => {
                    Command::Inspector(InspectorCmd::Layout(rest[1].clone()))
                }
                Some("open") => {
                    let kind = rest.get(1).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
                    let k = kind.as_str();
                    if !(["diff", "page", "file", "log", "url", "pr"].contains(&k) || k.starts_with("plugin:") || k == crate::apps::APP_PANEL_KIND) { // f36: apps' open_panel
                        return cerr(format!("unknown resource kind `{k}` (diff|page|file|log|url|pr|plugin:<view>)"));
                    }
                    let target = rest.get(2).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
                    Command::Inspector(InspectorCmd::Open { kind: kind.clone(), target: target.clone() })
                }
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "relay" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["open"] => Command::Relay(RelayCmd::Open),
            ["config"] => Command::Relay(RelayCmd::Config),
            ["kill-bridge", id] => Command::Relay(RelayCmd::KillBridge(id.to_owned())),
            _ => return cerr("usage: relay open|config | relay kill-bridge <id>"),
        },
        "agents" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["open"] => Command::Agents(AgentsCmd::Open),
            ["next"] => Command::Agents(AgentsCmd::Next),
            ["alerts", "on"] => Command::Agents(AgentsCmd::Alerts(Some(true))),
            ["alerts", "off"] => Command::Agents(AgentsCmd::Alerts(Some(false))),
            ["alerts", "toggle"] => Command::Agents(AgentsCmd::Alerts(None)),
            ["release", sid] => Command::Agents(AgentsCmd::Release(sid.to_owned())), // f52
            ["tag", sid, ref kv @ ..] => Command::Agents(AgentsCmd::Tag(sid.to_owned(), kv.iter().map(|s| (*s).to_owned()).collect())), // f52
            ["untag", sid, ref ks @ ..] if !ks.is_empty() => Command::Agents(AgentsCmd::Untag(sid.to_owned(), ks.iter().map(|s| (*s).to_owned()).collect())), // f52
            ["tagfilter", "clear"] => Command::Agents(AgentsCmd::TagFilter(None)), // f52
            ["tagfilter", t] => Command::Agents(AgentsCmd::TagFilter(Some(t.to_owned()))), // f52
            _ => return cerr("usage: agents open|next | agents alerts on|off|toggle | agents release|tag|untag <session> … | agents tagfilter <k=v>|clear"), // f52: + release/tag/untag/tagfilter
        },
        "apps" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["open"] => Command::Apps(AppsCmd::Open),
            ["restart", app] => Command::Apps(AppsCmd::Restart(app.to_owned())),
            ["rollback", app] => Command::Apps(AppsCmd::Rollback(app.to_owned())),
            ["logs", t] => Command::Apps(AppsCmd::Logs(t.to_owned())),
            _ => return cerr("usage: apps open | apps restart|rollback <app> | apps logs <app>[/<role>@<node>]"),
        },
        "paste" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["image"] => Command::Paste(PasteCmd::Image),
            ["clipboard-bridge", "on"] => Command::Paste(PasteCmd::ClipboardBridge(true)),
            ["clipboard-bridge", "off"] => Command::Paste(PasteCmd::ClipboardBridge(false)),
            _ => return cerr("usage: paste image | paste clipboard-bridge on|off"),
        },
        "repeat" => simple(rest, Command::Repeat)?,
        "talk" => simple(rest, Command::Talk)?,
        "cancel" => simple(rest, Command::Cancel)?,
        other => return cerr(format!("unknown command `{other}` (see `mmux keys --list`)")),
    };
    Ok(c)
}

fn simple(rest: &[String], c: Command) -> Result<Command, CommandError> {
    if let Some(x) = rest.first() {
        return cerr(format!("unexpected `{x}`"));
    }
    Ok(c)
}

fn join_rest(r: &[String]) -> Option<String> {
    if r.is_empty() {
        None
    } else {
        Some(r.join(" "))
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use Command::*;
        match self {
            Focus(t) => match t {
                FocusTarget::Dir(d) => write!(f, "focus {}", d.name()),
                FocusTarget::Next => f.write_str("focus next"),
                FocusTarget::Prev => f.write_str("focus prev"),
                FocusTarget::Last => f.write_str("focus last"),
                FocusTarget::Pane(r) => write!(f, "focus pane {}", quote(r)),
                FocusTarget::Panel(r) => write!(f, "focus panel {}", quote(r)),
                FocusTarget::AgentNext => f.write_str("focus agent next"),
                FocusTarget::AgentPrev => f.write_str("focus agent prev"),
            },
            Move(d) => write!(f, "move {}", d.name()),
            Swap(d) => write!(f, "swap {}", d.name()),
            JoinWith(d) => write!(f, "join-with {}", d.name()),
            Split { dir, host, cmd } => {
                let d = match dir {
                    SplitDir::Right => "right",
                    SplitDir::Down => "down",
                    SplitDir::Left => "left",
                    SplitDir::Up => "up",
                };
                write!(f, "split {d}")?;
                if let Some(h) = host {
                    write!(f, " --host {}", quote(h))?;
                }
                if let Some(c) = cmd {
                    write!(f, " --cmd {}", quote(c))?;
                }
                Ok(())
            }
            Resize { target, amount } => {
                let t = match target {
                    ResizeTarget::Dir(d) => d.name(),
                    ResizeTarget::Smart => "smart",
                    ResizeTarget::SmartOpposite => "smart-opposite",
                };
                if matches!(target, ResizeTarget::Dir(_)) {
                    write!(f, "resize {t} {amount}")
                } else {
                    write!(f, "resize {t} {amount:+}")
                }
            }
            BalanceSizes => f.write_str("balance-sizes"),
            Zoom => f.write_str("zoom"),
            FlattenTab => f.write_str("flatten-tab"),
            Layout(v) => write!(f, "layout {}", v.iter().map(|a| a.name()).collect::<Vec<_>>().join(" ")),
            Workspace(n) => write!(f, "workspace {}", quote(n)),
            WorkspaceBackAndForth => f.write_str("workspace-back-and-forth"),
            WorkspaceRename(None) => f.write_str("workspace rename"),
            WorkspaceRename(Some(n)) => write!(f, "workspace rename {}", quote(n)),
            MovePaneToWorkspace(n) => write!(f, "move-pane-to-workspace {}", quote(n)),
            Tab(t) => match t {
                TabCmd::New => f.write_str("tab new"),
                TabCmd::Next => f.write_str("tab next"),
                TabCmd::Prev => f.write_str("tab prev"),
                TabCmd::Close => f.write_str("tab close"),
                TabCmd::Rename(None) => f.write_str("tab rename"),
                TabCmd::Rename(Some(n)) => write!(f, "tab rename {}", quote(n)),
                TabCmd::Select(n) => write!(f, "tab {n}"),
            },
            Pane(p) => match p {
                PaneCmd::New { host, kind, cmd } => {
                    f.write_str("pane new")?;
                    if let Some(h) = host {
                        write!(f, " --host {}", quote(h))?;
                    }
                    if let Some(k) = kind {
                        write!(f, " --kind {}", quote(k))?;
                    }
                    if let Some(c) = cmd {
                        write!(f, " --cmd {}", quote(c))?;
                    }
                    Ok(())
                }
                PaneCmd::Close => f.write_str("pane close"),
                PaneCmd::Kill => f.write_str("pane kill"),
                PaneCmd::Respawn => f.write_str("pane respawn"),
                PaneCmd::Detach => f.write_str("pane detach"),
                PaneCmd::Mark(p) => write!(f, "pane mark {}", quote(p)),
            },
            Session(s) => match s {
                SessionCmd::New { name, host } => {
                    f.write_str("session new")?;
                    if let Some(n) = name {
                        write!(f, " {}", quote(n))?;
                    }
                    if let Some(h) = host {
                        write!(f, " --host {}", quote(h))?;
                    }
                    Ok(())
                }
                SessionCmd::Attach(n) => write!(f, "session attach {}", quote(n)),
                SessionCmd::Rename(None) => f.write_str("session rename"),
                SessionCmd::Rename(Some(n)) => write!(f, "session rename {}", quote(n)),
            },
            SendKeys(k) => write!(f, "send-keys {}", quote(k)),
            SendPrefix => f.write_str("send-prefix"),
            WorktreeNew { branch, base, prompt } => {
                f.write_str("worktree new")?;
                if let Some(b) = branch {
                    write!(f, " --branch {}", quote(b))?;
                }
                if let Some(b) = base {
                    write!(f, " --base {}", quote(b))?;
                }
                if *prompt {
                    f.write_str(" --prompt")?;
                }
                Ok(())
            }
            Git(g) => match g {
                GitCmd::Stage(u) => write!(f, "git stage {}", unit(*u)),
                GitCmd::Unstage(u) => write!(f, "git unstage {}", unit(*u)),
                GitCmd::Discard(u) => write!(f, "git discard {}", unit(*u)),
                GitCmd::StageAll => f.write_str("git stage all"),
                GitCmd::UnstageAll => f.write_str("git unstage all"),
                GitCmd::Commit { prompt, message } => {
                    f.write_str("git commit")?;
                    if *prompt {
                        f.write_str(" --prompt")?;
                    }
                    if let Some(m) = message {
                        write!(f, " --message {}", quote(m))?;
                    }
                    Ok(())
                }
            },
            NvimOpen(None) => f.write_str("nvim open"),
            NvimOpen(Some(u)) => write!(f, "nvim open {}", unit(*u)),
            Palette => f.write_str("palette"),
            PanelToggle(n) => write!(f, "panel toggle {}", quote(n)),
            Mode(m) => write!(f, "mode {}", quote(m)),
            ReloadConfig => f.write_str("reload-config"),
            InstallCli => f.write_str("install-cli"),
            ExecAndForget(s) => write!(f, "exec-and-forget {}", quote(s)),
            Notify(s) => write!(f, "notify {}", quote(s)),
            System(e) => write!(f, "system {e}"),
            Say(s) => write!(f, "say {}", quote(s)),
            Plugin { id, cmd, args } => {
                write!(f, "plugin {id}.{cmd}")?;
                for a in args {
                    write!(f, " {}", quote(a))?;
                }
                Ok(())
            }
            Inspector(i) => match i {
                InspectorCmd::Toggle => f.write_str("inspector toggle"),
                InspectorCmd::Picker => f.write_str("inspector picker"),
                InspectorCmd::Next => f.write_str("inspector next"),
                InspectorCmd::Prev => f.write_str("inspector prev"),
                InspectorCmd::Pin => f.write_str("inspector pin"),
                InspectorCmd::Close => f.write_str("inspector close"),
                InspectorCmd::Open { kind, target } => write!(f, "inspector open {} {}", quote(kind), quote(target)),
                InspectorCmd::Follow => f.write_str("inspector follow"),
                InspectorCmd::Select(t) => write!(f, "inspector select {}", quote(t)),
                InspectorCmd::Layout(l) => write!(f, "inspector layout {l}"),
            },
            Relay(RelayCmd::Open) => f.write_str("relay open"),
            Relay(RelayCmd::Config) => f.write_str("relay config"),
            Relay(RelayCmd::KillBridge(id)) => write!(f, "relay kill-bridge {}", quote(id)),
            Agents(AgentsCmd::Open) => f.write_str("agents open"),
            Agents(AgentsCmd::Next) => f.write_str("agents next"),
            Agents(AgentsCmd::Alerts(Some(true))) => f.write_str("agents alerts on"),
            Agents(AgentsCmd::Alerts(Some(false))) => f.write_str("agents alerts off"),
            Agents(AgentsCmd::Alerts(None)) => f.write_str("agents alerts toggle"),
            Agents(AgentsCmd::Release(s)) => write!(f, "agents release {}", quote(s)), // f52
            Agents(AgentsCmd::Tag(s, kv)) => write!(f, "agents tag {}{}", quote(s), kv.iter().map(|x| format!(" {}", quote(x))).collect::<String>()), // f52
            Agents(AgentsCmd::Untag(s, ks)) => write!(f, "agents untag {}{}", quote(s), ks.iter().map(|x| format!(" {}", quote(x))).collect::<String>()), // f52
            Agents(AgentsCmd::TagFilter(None)) => f.write_str("agents tagfilter clear"), // f52
            Agents(AgentsCmd::TagFilter(Some(t))) => write!(f, "agents tagfilter {}", quote(t)), // f52
            Apps(AppsCmd::Open) => f.write_str("apps open"),
            Apps(AppsCmd::Restart(a)) => write!(f, "apps restart {}", quote(a)),
            Apps(AppsCmd::Rollback(a)) => write!(f, "apps rollback {}", quote(a)),
            Apps(AppsCmd::Logs(t)) => write!(f, "apps logs {}", quote(t)),
            Paste(PasteCmd::Image) => f.write_str("paste image"),
            Paste(PasteCmd::ClipboardBridge(true)) => f.write_str("paste clipboard-bridge on"),
            Paste(PasteCmd::ClipboardBridge(false)) => f.write_str("paste clipboard-bridge off"),
            Repeat => f.write_str("repeat"),
            Talk => f.write_str("talk"),
            Cancel => f.write_str("cancel"),
            Herdr(a) => write!(f, "herdr {}", a.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")),
        }
    }
}

fn unit(u: GitUnit) -> &'static str {
    match u {
        GitUnit::Hunk => "hunk",
        GitUnit::File => "file",
    }
}

impl Command {
    /// Registry entry name (verb or verb+subverb) for grouping/listing.
    pub fn spec_name(&self) -> &'static str {
        use Command::*;
        match self {
            Focus(FocusTarget::Pane(_)) => "focus pane",
            Focus(FocusTarget::Panel(_)) => "focus panel",
            Focus(FocusTarget::AgentNext | FocusTarget::AgentPrev) => "focus agent",
            Focus(_) => "focus",
            Move(_) => "move",
            Swap(_) => "swap",
            JoinWith(_) => "join-with",
            Split { .. } => "split",
            Resize { .. } => "resize",
            BalanceSizes => "balance-sizes",
            Zoom => "zoom",
            FlattenTab => "flatten-tab",
            Layout(_) => "layout",
            Workspace(_) => "workspace",
            WorkspaceBackAndForth => "workspace-back-and-forth",
            WorkspaceRename(_) => "workspace",
            MovePaneToWorkspace(_) => "move-pane-to-workspace",
            Tab(_) => "tab",
            Pane(_) => "pane",
            Session(_) => "session",
            SendKeys(_) => "send-keys",
            SendPrefix => "send-prefix",
            WorktreeNew { .. } => "worktree new",
            Git(_) => "git",
            NvimOpen(_) => "nvim open",
            Palette => "palette",
            PanelToggle(_) => "panel toggle",
            Mode(_) => "mode",
            ReloadConfig => "reload-config",
            InstallCli => "install-cli",
            ExecAndForget(_) => "exec-and-forget",
            Notify(_) => "notify",
            System(_) => "system",
            Say(_) => "say",
            Plugin { .. } => "plugin",
            Inspector(_) => "inspector",
            Relay(_) => "relay",
            Agents(_) => "agents",
            Apps(_) => "apps",
            Paste(_) => "paste",
            Repeat => "repeat",
            Talk => "talk",
            Cancel => "cancel",
            Herdr(_) => "herdr",
        }
    }

    /// Which-key / palette group.
    pub fn group(&self) -> Group {
        registry().iter().find(|s| s.name == self.spec_name()).map(|s| s.group).unwrap_or(Group::Other)
    }

    /// Short human title for which-key/palette (sentence case).
    pub fn title(&self) -> String {
        use Command::*;
        match self {
            Focus(FocusTarget::Dir(d)) => format!("Focus {}", d.name()),
            Focus(FocusTarget::Next) => "Focus next pane".into(),
            Focus(FocusTarget::Prev) => "Focus previous pane".into(),
            Focus(FocusTarget::Last) => "Focus last pane".into(),
            Focus(FocusTarget::Pane(r)) => format!("Focus pane {r}"),
            Focus(FocusTarget::Panel(p)) => format!("Focus {p}"),
            Focus(FocusTarget::AgentNext) => "Next agent".into(),
            Focus(FocusTarget::AgentPrev) => "Previous agent".into(),
            Move(d) => format!("Move pane {}", d.name()),
            Swap(d) => format!("Swap pane {}", d.name()),
            JoinWith(d) => format!("Join with {}", d.name()),
            Split { dir, host, .. } => {
                let d = match dir {
                    SplitDir::Right => "right",
                    SplitDir::Down => "down",
                    SplitDir::Left => "left",
                    SplitDir::Up => "up",
                };
                match host {
                    Some(h) => format!("Split {d} on {h}"),
                    None => format!("Split {d}"),
                }
            }
            Resize { target: ResizeTarget::Dir(d), amount } => format!("Resize {} {amount}", d.name()),
            Resize { amount, .. } => format!("Resize {amount:+}"),
            BalanceSizes => "Balance sizes".into(),
            Zoom => "Zoom pane".into(),
            FlattenTab => "Flatten tab".into(),
            Layout(v) => format!("Layout {}", v.iter().map(|a| a.name()).collect::<Vec<_>>().join(" / ")),
            Workspace(n) => format!("Workspace {n}"),
            WorkspaceBackAndForth => "Previous workspace".into(),
            WorkspaceRename(_) => "Rename workspace".into(),
            MovePaneToWorkspace(n) => format!("Move pane to workspace {n}"),
            Tab(TabCmd::New) => "New session".into(),
            Tab(TabCmd::Next) => "Next session".into(),
            Tab(TabCmd::Prev) => "Previous session".into(),
            Tab(TabCmd::Close) => "Close session".into(),
            Tab(TabCmd::Rename(_)) => "Rename session".into(),
            Tab(TabCmd::Select(n)) => format!("Tab {n}"),
            Pane(PaneCmd::New { .. }) => "New pane".into(),
            Pane(PaneCmd::Close) => "Close pane".into(),
            Pane(PaneCmd::Kill) => "Kill pane".into(),
            Pane(PaneCmd::Respawn) => "Respawn pane".into(),
            Pane(PaneCmd::Detach) => "Detach pane".into(),
            Pane(PaneCmd::Mark(p)) => format!("Mark pane as {p}"),
            Session(SessionCmd::New { .. }) => "New session".into(),
            Session(SessionCmd::Attach(n)) => format!("Attach session {n}"),
            Session(SessionCmd::Rename(_)) => "Rename session".into(),
            SendKeys(k) => format!("Send keys {k}"),
            SendPrefix => "Send prefix to pane".into(),
            WorktreeNew { .. } => "New worktree".into(),
            Git(GitCmd::Stage(u)) => format!("Stage {}", unit(*u)),
            Git(GitCmd::Unstage(u)) => format!("Unstage {}", unit(*u)),
            Git(GitCmd::Commit { .. }) => "Commit".into(),
            Git(GitCmd::Discard(u)) => format!("Discard {}", unit(*u)),
            Git(GitCmd::StageAll) => "Stage all".into(),
            Git(GitCmd::UnstageAll) => "Unstage all".into(),
            NvimOpen(None) => "Open in nvim".into(),
            NvimOpen(Some(u)) => format!("Open {} in nvim", unit(*u)),
            Palette => "Command palette".into(),
            PanelToggle(n) => format!("Toggle {n}"),
            Mode(m) => format!("{} mode", capitalize(m)),
            ReloadConfig => "Reload config".into(),
            InstallCli => "Install command-line tool".into(),
            ExecAndForget(s) => format!("Run {s}"),
            Notify(s) => format!("Notify {s}"),
            System(e) => format!("System {e}: reconnect offline hosts"),
            Say(s) => format!("Say {s}"),
            Plugin { id, cmd, .. } => format!("{id}: {cmd}"),
            Inspector(InspectorCmd::Toggle) => "Show or hide inspector".into(),
            Inspector(InspectorCmd::Picker) => "Open resource".into(),
            Inspector(InspectorCmd::Next) => "Next inspector tab".into(),
            Inspector(InspectorCmd::Prev) => "Previous inspector tab".into(),
            Inspector(InspectorCmd::Pin) => "Pin inspector tab".into(),
            Inspector(InspectorCmd::Close) => "Close inspector tab".into(),
            Inspector(InspectorCmd::Open { kind, target }) => format!("Open {kind} {target}"),
            Inspector(InspectorCmd::Follow) => "Inspector follows focus".into(),
            Inspector(InspectorCmd::Select(t)) => format!("Select {t}"),
            Inspector(InspectorCmd::Layout(l)) => format!("Diff layout {l}"),
            Relay(RelayCmd::Open) => "Relay: open".into(),
            Relay(RelayCmd::Config) => "Relay: edit relay.toml".into(),
            Relay(RelayCmd::KillBridge(id)) => format!("Relay: kill bridge {id}"),
            Agents(AgentsCmd::Open) => "Agents: open".into(),
            Agents(AgentsCmd::Next) => "Agents: next that needs you".into(),
            Agents(AgentsCmd::Alerts(Some(true))) => "Agents: alerts on".into(),
            Agents(AgentsCmd::Alerts(Some(false))) => "Agents: alerts off".into(),
            Agents(AgentsCmd::Alerts(None)) => "Agents: toggle alerts".into(),
            Agents(AgentsCmd::Release(_)) => "Agents: release control".into(), // f52
            Agents(AgentsCmd::Tag(..)) => "Agents: tag session".into(), // f52
            Agents(AgentsCmd::Untag(..)) => "Agents: remove tag".into(), // f52
            Agents(AgentsCmd::TagFilter(_)) => "Agents: filter by tag".into(), // f52
            Apps(AppsCmd::Open) => "Apps: open".into(),
            Apps(AppsCmd::Restart(a)) => format!("Apps: restart {a}"),
            Apps(AppsCmd::Rollback(a)) => format!("Apps: roll back {a}"),
            Apps(AppsCmd::Logs(t)) => format!("Apps: logs of {t}"),
            Paste(PasteCmd::Image) => "Paste image".into(),
            Paste(PasteCmd::ClipboardBridge(true)) => "Paste: clipboard bridge on".into(),
            Paste(PasteCmd::ClipboardBridge(false)) => "Paste: clipboard bridge off".into(),
            Repeat => "Repeat last command".into(),
            Talk => "Message the assistant".into(),
            Cancel => "Cancel".into(),
            Herdr(a) => format!("herdr {}", a.join(" ")),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Which-key / palette groups (§13: focus, layout, tabs, inspector, modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Focus,
    Layout,
    Tabs,
    Panes,
    Inspector,
    Git,
    Modes,
    Other,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Focus => "Focus",
            Group::Layout => "Layout",
            Group::Tabs => "Tabs",
            Group::Panes => "Panes",
            Group::Inspector => "Inspector",
            Group::Git => "Git",
            Group::Modes => "Modes",
            Group::Other => "Other",
        }
    }
}

/// One entry of the command registry.
#[derive(Debug, Clone, Serialize)]
pub struct CommandSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub group: Group,
    pub description: &'static str,
    /// Example invocations (each must parse — a test checks this).
    pub examples: &'static [&'static str],
}

macro_rules! spec {
    ($n:expr, $u:expr, $g:ident, $d:expr, [$($e:expr),*]) => {
        CommandSpec { name: $n, usage: $u, group: Group::$g, description: $d, examples: &[$($e),*] }
    };
}

static REGISTRY: &[CommandSpec] = &[
    spec!("focus", "focus left|down|up|right|next|prev|last", Focus, "Move focus to a neighbouring pane", ["focus left", "focus down", "focus up", "focus right", "focus next", "focus prev", "focus last"]),
    spec!("focus pane", "focus pane <ref>", Focus, "Focus a pane by ref (host/pane-id or host:name)", ["focus pane atlas/01JD7"]),
    spec!("focus panel", "focus panel <name>", Focus, "Focus a panel (sidebar, inspector, git-panel)", ["focus panel sidebar"]),
    spec!("focus agent", "focus agent next|prev", Focus, "Cycle through sessions running an agent", ["focus agent next", "focus agent prev"]),
    spec!("move", "move left|down|up|right", Layout, "Move the pane in the layout tree", ["move left", "move right"]),
    spec!("swap", "swap left|down|up|right", Layout, "Swap the pane with its neighbour", ["swap up"]),
    spec!("join-with", "join-with left|down|up|right", Layout, "Put the pane and its neighbour under a new split", ["join-with right"]),
    spec!("split", "split right|down [--host h] [--cmd …]", Layout, "Split the focused pane", ["split right", "split down --host forge", "split right --cmd htop"]),
    spec!("resize", "resize left|down|up|right|smart ±n", Layout, "Resize the focused pane (cells)", ["resize left 2", "resize smart -5", "resize smart +5"]),
    spec!("balance-sizes", "balance-sizes", Layout, "Give every split equal sizes", ["balance-sizes"]),
    spec!("zoom", "zoom", Layout, "Toggle zoom of the focused pane", ["zoom"]),
    spec!("flatten-tab", "flatten-tab", Layout, "Flatten the tab's split tree", ["flatten-tab"]),
    spec!("layout", "layout tiles|accordion horizontal|vertical", Layout, "Set the parent split's layout (first value that differs applies)", ["layout tiles horizontal vertical", "layout accordion"]),
    spec!("workspace", "workspace <n|name>|rename [name]", Tabs, "Switch or rename a workspace", ["workspace 1", "workspace a", "workspace rename"]),
    spec!("workspace-back-and-forth", "workspace-back-and-forth", Tabs, "Switch to the previous workspace", ["workspace-back-and-forth"]),
    spec!("move-pane-to-workspace", "move-pane-to-workspace <n>", Tabs, "Move the focused pane to another workspace", ["move-pane-to-workspace 2"]),
    spec!("tab", "tab new|next|prev|close|rename [name]|<n>", Tabs, "Tab operations", ["tab next", "tab prev", "tab close", "tab rename build", "tab 2"]),
    spec!("pane", "pane new [--host h] [--kind nvim] | close | kill | respawn | detach | mark <program>", Panes, "Pane operations", ["pane new", "pane new --host forge --kind nvim", "pane close", "pane kill", "pane respawn", "pane detach", "pane mark herdr"]),
    spec!("session", "session new [name] [--host h] | attach <name> | rename [name]", Panes, "Session operations", ["session new", "session attach main", "session rename api"]),
    spec!("send-keys", "send-keys <keys>", Panes, "Write keys straight to the focused pane", ["send-keys '<C-c>'"]),
    spec!("send-prefix", "send-prefix", Panes, "Send the prefix key to the pane", ["send-prefix"]),
    spec!("worktree new", "worktree new [--branch b] [--base ref] [--prompt]", Git, "Create a git worktree", ["worktree new --prompt", "worktree new --branch fix --base main"]),
    spec!("git", "git stage|unstage|discard hunk|file · git stage|unstage all · git commit --prompt", Git, "Git actions on the focused worktree / Changes tab", ["git stage hunk", "git unstage file", "git discard hunk", "git stage all", "git unstage all", "git commit --prompt"]),
    spec!("nvim open", "nvim open [hunk|file]", Git, "Open the selection in nvim", ["nvim open", "nvim open hunk"]),
    spec!("palette", "palette", Other, "Open the command palette", ["palette"]),
    spec!("panel toggle", "panel toggle <name>", Other, "Show or hide a panel", ["panel toggle sidebar", "panel toggle git"]),
    spec!("mode", "mode <name>", Modes, "Switch key mode", ["mode resize", "mode main"]),
    spec!("reload-config", "reload-config", Other, "Reload config.toml", ["reload-config"]),
    spec!("install-cli", "install-cli", Other, "Install the mmux command-line tool in ~/.local/bin", ["install-cli"]),
    spec!("exec-and-forget", "exec-and-forget <sh>", Other, "Run a shell command on the Mac", ["exec-and-forget open ."]),
    spec!("notify", "notify <text>", Other, "Show a notification", ["notify done"]),
    spec!("say", "say <text>", Other, "Show one line in the status bar", ["say hello"]),
    spec!("plugin", "plugin <id>.<cmd> [args]", Other, "Run a plugin command", ["plugin todo.add milk"]),
    spec!("inspector", "inspector toggle|picker|next|prev|pin|close|follow · inspector open <kind> <host>:<uri> · inspector select hunk:<id>|file:<path>|next|prev · inspector layout unified|split|toggle", Inspector, "Inspector tabs and the Changes diff", ["inspector toggle", "inspector picker", "inspector next", "inspector prev", "inspector pin", "inspector close", "inspector follow", "inspector open page forge:~/src/mmux/docs/design.html", "inspector select next", "inspector select file:src/main.rs", "inspector layout split"]),
    spec!("relay", "relay open|config · relay kill-bridge <id>", Inspector, "The relay: its inspector tab, bridges and relay.toml", ["relay open", "relay config"]),
    spec!("agents", "agents open|next · agents alerts on|off|toggle", Inspector, "Coding agents on every machine: the Agents tab, the next that needs you, notifications", ["agents open", "agents next", "agents alerts on", "agents alerts off", "agents alerts toggle"]),
    spec!("apps", "apps open · apps restart|rollback <app> · apps logs <app>[/<role>@<node>]", Inspector, "Fleet apps: the Apps tab, restart, roll back, instance logs", ["apps open"]),
    spec!("paste", "paste image · paste clipboard-bridge on|off", Panes, "Paste the clipboard's image or files into the pane, on its machine; the xclip/wl-paste bridge", ["paste image", "paste clipboard-bridge on", "paste clipboard-bridge off"]),
    spec!("repeat", "repeat", Other, "Repeat the last command", ["repeat"]),
    spec!("talk", "talk", Other, "Send a message to a connected assistant", ["talk"]),
    spec!("cancel", "cancel", Other, "Close popovers / take back control", ["cancel"]),
    spec!("herdr", "herdr layout <name>|off · herdr theme <name> · herdr reload", Other, "herdr-app layouts, themes and mods (layout off = mmux's own UI)", ["herdr layout pixel-hq", "herdr layout off", "herdr theme graphite", "herdr reload"]),
];

pub fn registry() -> &'static [CommandSpec] {
    REGISTRY
}

/// A herdr-style action name → command template. `{}` is replaced by a range key.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct HerdrAlias {
    pub name: &'static str,
    pub template: &'static str,
    pub takes_arg: bool,
}

impl HerdrAlias {
    pub fn expand(&self, arg: Option<&str>) -> String {
        match arg {
            Some(a) if self.takes_arg => self.template.replace("{}", a),
            _ => self.template.to_string(),
        }
    }
}

macro_rules! alias {
    ($n:expr, $t:expr) => {
        HerdrAlias { name: $n, template: $t, takes_arg: false }
    };
    ($n:expr, $t:expr, arg) => {
        HerdrAlias { name: $n, template: $t, takes_arg: true }
    };
}

static HERDR_ALIASES: &[HerdrAlias] = &[
    alias!("focus_pane_left", "focus left"),
    alias!("focus_pane_down", "focus down"),
    alias!("focus_pane_up", "focus up"),
    alias!("focus_pane_right", "focus right"),
    alias!("focus_next_pane", "focus next"),
    alias!("focus_previous_pane", "focus prev"),
    alias!("focus_last_pane", "focus last"),
    alias!("move_pane_left", "move left"),
    alias!("move_pane_down", "move down"),
    alias!("move_pane_up", "move up"),
    alias!("move_pane_right", "move right"),
    alias!("swap_pane_left", "swap left"),
    alias!("swap_pane_down", "swap down"),
    alias!("swap_pane_up", "swap up"),
    alias!("swap_pane_right", "swap right"),
    alias!("switch_workspace", "workspace {}", arg),
    alias!("move_pane_to_workspace", "move-pane-to-workspace {}", arg),
    alias!("previous_workspace", "workspace-back-and-forth"),
    // Workspace › Session › Pane: the tab a person opens is a session
    alias!("new_tab", "session new"),
    alias!("next_tab", "tab next"),
    alias!("previous_tab", "tab prev"),
    alias!("close_tab", "tab close"),
    alias!("rename_tab", "tab rename"),
    alias!("switch_tab", "tab {}", arg),
    alias!("split_right", "split right"),
    alias!("split_down", "split down"),
    alias!("zoom_pane", "zoom"),
    alias!("close_pane", "pane close"),
    alias!("kill_pane", "pane kill"),
    alias!("detach_pane", "pane detach"),
    alias!("new_pane", "pane new"),
    alias!("palette", "palette"),
    alias!("command_palette", "palette"),
    alias!("next_agent", "focus agent next"),
    alias!("previous_agent", "focus agent prev"),
    alias!("resize_mode", "mode resize"),
    alias!("balance_panes", "balance-sizes"),
    alias!("reload_config", "reload-config"),
    alias!("install_cli", "install-cli"),
    alias!("toggle_sidebar", "panel toggle sidebar"),
    alias!("toggle_inspector", "inspector toggle"),
    alias!("open_resource", "inspector picker"),
    alias!("next_inspector_tab", "inspector next"),
    alias!("previous_inspector_tab", "inspector prev"),
    alias!("send_prefix", "send-prefix"),
    alias!("repeat_last", "repeat"),
    alias!("talk", "talk"),
    alias!("new_session", "session new"),
    alias!("new_worktree", "worktree new --prompt"),
];

pub fn herdr_aliases() -> &'static [HerdrAlias] {
    HERDR_ALIASES
}

pub fn herdr_alias(name: &str) -> Option<&'static HerdrAlias> {
    HERDR_ALIASES.iter().find(|a| a.name == name)
}
