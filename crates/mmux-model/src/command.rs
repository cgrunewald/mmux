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
    /// GH #29: `focus pane hints`: number the tab's panes (tmux `display-panes`); a digit focuses one.
    Hints,
    /// GH #29: `focus index <n>`: the tab's Nth pane in layout order (the number pane hints draw).
    Index(usize),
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
    /// f62: `session open <name>`: the sidebar row: focus its pane (step through its views), or
    /// switch to its workspace and attach.
    Open(String),
    /// GH #29: `session select <n>`: the current workspace's Nth sidebar row (the rows `tab next|prev` step:
    /// sessions and app panels with a row of their own), opened like a click on it.
    Select(usize),
    /// GH #29: `session switch`: the palette listing every sidebar row of every workspace, most recent first.
    Switch,
    /// GH #29: `session back-and-forth`: the previously focused session (or panel row), in any workspace.
    BackAndForth,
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
    /// f62: `inspector tab <n>`: select tab n (1-based).
    Tab(usize),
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
    /// f62: `agents focus <key>`: an Agents row / agent notification: focus its pane.
    Focus(String),
    /// f62: `agents filter <all|needs|working|done|…>`: the Agents tab's state filter.
    Filter(String),
    /// `agents attach <session> [--workspace W] [--background] [--split right|down|left|up]`: show a
    /// managed session's pane as a tab in W (default: the first workspace showing its machine), focused
    /// unless `background`; `--split`: beside the focused pane in its tab instead (an app page that
    /// started the agent keeps it in view).
    Attach { session: String, workspace: Option<String>, background: bool, split: Option<crate::layout::SplitDir> },
    /// GH #28: `agents select +n|-n|<key>`: the sidebar footer's Agents list selection (j/k, ↑/↓).
    Select(String),
    /// GH #28: `agents enter [<key>]`: open the selected (or the given) footer row: focus its pane, or attach
    /// a managed session no Mac workspace shows.
    Enter(Option<String>),
}

/// `apps open` · `apps restart|rollback <app>` · `apps logs <app>[/<role>@<node>]`
/// (harness/apps/CONTRACTS.md §12.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppsCmd {
    /// Open / focus the Apps inspector tab.
    Open,
    /// `<app>` or (f62) `<app>/<role>@<node>`.
    Restart(String),
    Rollback(String),
    /// `<app>` or `<app>/<role>@<node>`.
    Logs(String),
    /// f62: `apps rm <app>`.
    Rm(String),
    /// f62: `apps panel <app>[/<panel>]`: open the app's (first) web panel.
    Panel(String),
    /// f62: `apps consent approve|cancel|toggle <node>:<grant>`.
    Consent(ConsentCmd),
    /// f43: `apps select +n|-n|<app>|<app>/<role>@<node>`: the Apps tab's selection (↑/↓, a click on a row).
    Select(String), // f43
    /// f43: `apps toggle <app>`: expand / collapse an app's instances.
    Toggle(String), // f43
    /// f43: `apps enter`: the selected app expands / collapses, the selected instance's logs open / close.
    Enter, // f43
    /// f43: `apps ask rm|rollback <app>`: arm the inline confirm (the button's first click).
    Ask(String, String), // f43
    /// f43: `apps cancel`: close the inline confirm.
    Cancel, // f43
    /// f43: `apps back`: Esc on the Apps tab: close the inline confirm, else back to the pane.
    Back, // f43
    /// fu-ui: `apps rm --undoable <app>`: the Remove confirm: an undo toast, `apps rm` after its window.
    RmUndoable(String),
    /// fu-ui: `apps undo [<app>]`: cancel a Remove still in its undo window (empty = every one pending).
    Undo(String),
    /// `apps settings <app>`: open / close the app's Settings section (live `[config]`).
    Settings(String),
    /// `apps scope <app> <*|machine|next>`: the machine the Settings form shows and edits.
    Scope(String, String),
    /// `apps edit <app>/<key>`: a click on a setting: a bool flips, an enum takes its next value,
    /// anything else asks for the value (`apps set …`).
    Edit(String),
    /// `apps set <app> <*|machine> <key> <value>`: a live setting (`mmux apps config <app> k=v [--on m]`).
    Set(String, String, String, String),
    /// `apps unset <app> <*|machine> <key>`: drop that override.
    Unset(String, String, String),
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

/// `palette close|accept [<n>]|move <±n>`: the open palette (default keys in `[mode.palette]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteCmd {
    Close,
    /// Run the selected row, or row `n` (0-based, as `palette.item:<n>`).
    Accept(Option<usize>),
    Move(i32),
}

/// `picker close|accept [<n>]|move <±n>|host <name>|all`: the resource picker (`[mode.picker]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickerCmd {
    Close,
    Accept(Option<usize>),
    Move(i32),
    /// Host chip (`None` = all machines).
    Host(Option<String>),
}

/// `connect submit <text>|cancel|remember on|off`: the connect sheet (`[mode.sheet]`).
/// A submitted secret is never recorded (history, `repeat`) nor logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectCmd {
    Submit(String),
    Cancel,
    Remember(bool),
}

/// `apps consent approve|cancel|toggle <node>:<grant>`: the open consent sheet (`[mode.consent]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentCmd {
    Approve,
    Cancel,
    Toggle(String),
}

/// `hooks run <name>` · `hooks press <button>` · `hooks show <name>`: lifecycle hooks (docs/hooks.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HooksCmd {
    /// Run a `[[hook]]` now (its sheet / toast as configured).
    Run(String),
    /// A hook sheet button (`sheet.hook.button:<key>`): cancel | retry | skip | done | a JS sheet's own.
    Press(String),
    /// Open the sheet of a hook running or just finished as a toast / with no UI (its output).
    Show(String),
}

/// `pair-phone [toggle <host> | label [text] | regenerate | close]`: the "Pair a phone…" sheet (docs/mobile.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairCmd {
    /// Open the sheet (connected hosts checked, label "iPhone") and ask for tokens.
    Open,
    /// Tick / untick a host (`sheet.pair.host:<name>`); new tokens.
    Toggle(String),
    /// Rename the phone (new tokens); no text asks in the palette.
    Label(Option<String>),
    /// New tokens for the checked hosts.
    Regenerate,
    /// Close the sheet (its tokens expire on their own).
    Close,
}

/// Web panes (a fleet-app web panel as a tile in the pane layout; docs/apps.md §8):
/// `web-pane open app:<app>/<panel> [--split right|down|left|up]` (= `open app:<app>/<panel> [--split …]`),
/// `web-pane tile [right|down|left|up]` (the active inspector panel tab → a tile), `web-pane dock` (the focused
/// web pane → an inspector tab), or `web-pane reload` (refresh the focused panel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebPaneCmd {
    Open { uri: String, dir: SplitDir },
    Tile(SplitDir),
    Dock,
    Reload,
}

/// `right` | `down` | `left` | `up`.
pub fn split_dir_name(d: SplitDir) -> &'static str {
    match d {
        SplitDir::Right => "right",
        SplitDir::Down => "down",
        SplitDir::Left => "left",
        SplitDir::Up => "up",
    }
}

fn parse_split_dir(s: Option<&str>, usage: &str) -> Result<SplitDir, CommandError> {
    Ok(match s {
        Some("right") | None => SplitDir::Right,
        Some("down") => SplitDir::Down,
        Some("left") => SplitDir::Left,
        Some("up") => SplitDir::Up,
        Some(_) => return cerr(format!("usage: {usage}")),
    })
}

fn web_pane_open(uri: &str, dir: Option<&str>, usage: &str) -> Result<Command, CommandError> {
    if crate::apps::parse_panel_uri(uri).is_none() {
        return cerr(format!("usage: {usage} (a panel is app:<app>/<panel>)"));
    }
    Ok(Command::WebPane(WebPaneCmd::Open { uri: uri.to_owned(), dir: parse_split_dir(dir, usage)? }))
}

/// `plugin action <n> [--values <json>]` · `plugin reload`: the active plugin view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginViewCmd {
    /// Action `n` of the view (`plugin.act:<n>`); a form submit carries its field values (JSON object).
    Action { index: usize, values: Option<String> },
    /// Reload the view (the invalid-view card's "reload").
    Reload,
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
    /// GH #28: `sidebar footer agents|hosts|toggle` (None = toggle): the sidebar footer's tab.
    SidebarFooter(Option<crate::view::SidebarFootTab>),
    Mode(String),
    ReloadConfig,
    /// R-SINGLE: copy the bundled `mmux` to ~/.local/bin (+ `mmuxd` link).
    InstallCli,
    /// herdr-app layouts and themes: `herdr layout <name>|off`, `herdr theme <name>`, `herdr reload`; skins:
    /// `herdr enable|disable|toggle <skin>`, `herdr skins` (re-read the installed skins).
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
    // ---- f62 (CONTRACTS §19): every user-reachable action is a command
    /// `palette close|accept|move`.
    PaletteOp(PaletteCmd),
    /// `picker close|accept|move|host`.
    Picker(PickerCmd),
    /// `connect submit|cancel|remember`.
    Connect(ConnectCmd),
    /// `toast dismiss <id>`.
    ToastDismiss(u64),
    /// `host reconnect <name>`: retry an offline machine now.
    HostReconnect(String),
    /// `plugin action <n>` · `plugin reload`.
    PluginView(PluginViewCmd),
    /// `press <keys>`: feed keys (ctl notation, `<C-s>h`) to the keymap as if typed.
    Press(String),
    /// `copy <text>`: put text on the Mac clipboard.
    Copy(String),
    /// `open <target> [--pane <ref>]`: open a path / URL from a pane on its machine (= ⌘-click).
    Open { target: String, pane: Option<String> },
    /// `open-url <https-url>`: open an https link in the Mac's browser (f63; apps can run it with `ui.commands`).
    OpenUrl(String), // f63
    /// `send-keys --pane <ref> <keys>`: keys to a given pane.
    SendKeysTo { pane: String, keys: String },
    /// `nvim open [hunk|file] --keep-focus`: open in nvim, the keyboard stays where it is.
    NvimOpenKeepFocus(Option<GitUnit>),
    /// `say --ttl <ms> <text>`: a status line that expires.
    SayTtl { text: String, ttl_ms: u64 },
    /// `notify --system <text>`: always the system notification (whatever `ui.toast` says).
    NotifySystem(String),
    /// `talk <text>`: deliver a message to the waiting assistant (`ctl wait-message`).
    TalkText(String),
    /// `about`: the About panel.
    About,
    /// `quit`: quit the app.
    Quit,
    /// A runtime-registered command (`<app>.<name> args…`, `<plugin>.<id>`, user): see
    /// [`crate::registry::Registry`]. Parsed from any dotted verb; resolved when run.
    Run { name: String, args: Vec<String> },
    /// `js '<snippet>'` · `js-file <path>` · `js-cancel` · `js-answer <op> <text>` (f64, CONTRACTS §19.5).
    Js(JsCmd), // f64
    /// `hooks run|press|show …`: lifecycle hooks (docs/hooks.md).
    Hooks(HooksCmd),
    /// `pair-phone …`: the "Pair a phone…" sheet (docs/mobile.md).
    PairPhone(PairCmd),
    /// `web-pane open|tile|dock|reload`: app web panels as panes ([`WebPaneCmd`]).
    WebPane(WebPaneCmd),
}

/// f64: the JS commands. The snippet / path is run by the UI process's Boa context (mmux-js).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] // f64
pub enum JsCmd { // f64
    /// `js '<snippet>'`: the body of an async function (`await`, `return`). Quote it as one word.
    Run(String), // f64
    /// `js-file <path>`: a file under the config dir (no `..`, not absolute).
    File(String), // f64
    /// `js-cancel`: stop the running snippet (Esc while one runs).
    Cancel, // f64
    /// `js-answer <op> <text>`: the palette's answer to `mmux.prompt` (the palette runs it).
    Answer { op: u64, text: String }, // f64
} // f64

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

/// Like [`quote_arg`], but text that would read as a flag (`--x`) is always quoted too.
fn quote_any(s: &str) -> String {
    if s.starts_with('-') {
        if !s.contains('\'') {
            return format!("'{s}'");
        }
        return format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    }
    quote(s)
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
    // f62: a dotted verb is a runtime-registered command (`gh-prs.refresh`, `todo.add`)
    if verb.contains('.') {
        if !valid_run_name(verb) {
            return cerr(format!("bad command name `{verb}` (want <source>.<name>, [a-z0-9_-])"));
        }
        return Ok(Command::Run { name: verb.to_string(), args: rest.to_vec() });
    }
    let c = match verb {
        "focus" => {
            let a = split_args(rest, &[], &[])?;
            let u = "focus left|down|up|right|next|prev|last | focus pane <ref> | focus pane hints | focus index <n> | focus panel <name>";
            match a.pos.first().map(|s| s.as_str()) {
                Some("pane") if a.pos.get(1).is_some_and(|r| r == "hints") => {
                    no_more(&a, 2, u)?;
                    Command::Focus(FocusTarget::Hints)
                }
                Some("pane") => {
                    let r = a.pos.get(1).ok_or_else(|| CommandError { message: "focus pane <ref>".into() })?;
                    no_more(&a, 2, u)?;
                    Command::Focus(FocusTarget::Pane(r.clone()))
                }
                Some("index") => {
                    no_more(&a, 2, u)?;
                    Command::Focus(FocusTarget::Index(index1_arg(a.pos.get(1), "focus index <n> (1-based)")?))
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
            let u = "session new [name] [--host h] | attach <name> | rename [name] | open <name> | select <n> | switch | back-and-forth";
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
                Some("open") if rest.len() == 2 => Command::Session(SessionCmd::Open(rest[1].clone())),
                Some("select") if rest.len() <= 2 => Command::Session(SessionCmd::Select(index1_arg(rest.get(1), "session select <n> (1-based)")?)),
                Some("switch") if rest.len() == 1 => Command::Session(SessionCmd::Switch),
                Some("back-and-forth") if rest.len() == 1 => Command::Session(SessionCmd::BackAndForth),
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "send-keys" if rest.first().is_some_and(|t| t == "--pane" || t.starts_with("--pane=")) => {
            // f62: `send-keys --pane <ref> <keys>`
            let (pane, keys) = match rest[0].strip_prefix("--pane=") {
                Some(p) => (p.to_string(), &rest[1..]),
                None => (rest.get(1).cloned().ok_or_else(|| CommandError { message: "--pane needs a value".into() })?, rest.get(2..).unwrap_or(&[])),
            };
            if keys.is_empty() || pane.is_empty() {
                return cerr("usage: send-keys --pane <ref> <keys>");
            }
            let s = keys.join(" ");
            crate::keys::parse_ctl_keys(&s).map_err(|e| CommandError { message: format!("send-keys: {e}") })?;
            Command::SendKeysTo { pane, keys: s }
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
            let u = "nvim open [hunk|file] [--keep-focus]";
            if rest.first().map(|s| s.as_str()) != Some("open") {
                return cerr(format!("usage: {u}"));
            }
            let a = split_args(&rest[1..], &[], &["keep-focus"])?;
            no_more(&a, 1, u)?;
            let unit = match a.pos.first().map(|s| s.as_str()) {
                None => None,
                Some("hunk") => Some(GitUnit::Hunk),
                Some("file") => Some(GitUnit::File),
                _ => return cerr(format!("usage: {u}")),
            };
            if a.switch("keep-focus") {
                Command::NvimOpenKeepFocus(unit)
            } else {
                Command::NvimOpen(unit)
            }
        }
        "palette" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => Command::Palette,
            ["close"] => Command::PaletteOp(PaletteCmd::Close),
            ["accept"] => Command::PaletteOp(PaletteCmd::Accept(None)),
            ["accept", n] => Command::PaletteOp(PaletteCmd::Accept(Some(index_arg(n, "palette accept [<n>]")?))),
            ["move", n] => Command::PaletteOp(PaletteCmd::Move(delta_arg(n, "palette move <±n>")?)),
            _ => return cerr("usage: palette | palette close|accept [<n>]|move <±n>"),
        },
        "picker" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["close"] => Command::Picker(PickerCmd::Close),
            ["accept"] => Command::Picker(PickerCmd::Accept(None)),
            ["accept", n] => Command::Picker(PickerCmd::Accept(Some(index_arg(n, "picker accept [<n>]")?))),
            ["move", n] => Command::Picker(PickerCmd::Move(delta_arg(n, "picker move <±n>")?)),
            ["host", h] => Command::Picker(PickerCmd::Host(Some(h.to_owned()))),
            ["all"] => Command::Picker(PickerCmd::Host(None)),
            _ => return cerr("usage: picker close|accept [<n>]|move <±n>|host <name>|all"),
        },
        "connect" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["submit", t] => Command::Connect(ConnectCmd::Submit(t.to_owned())),
            ["cancel"] => Command::Connect(ConnectCmd::Cancel),
            ["remember", "on"] => Command::Connect(ConnectCmd::Remember(true)),
            ["remember", "off"] => Command::Connect(ConnectCmd::Remember(false)),
            _ => return cerr("usage: connect submit <text>|cancel|remember on|off"),
        },
        "toast" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["dismiss", id] => Command::ToastDismiss(id.parse().map_err(|_| CommandError { message: format!("bad toast id `{id}` (usage: toast dismiss <id>)") })?),
            _ => return cerr("usage: toast dismiss <id>"),
        },
        "host" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["reconnect", h] => Command::HostReconnect(h.to_owned()),
            _ => return cerr("usage: host reconnect <name>|--all"),
        },
        "press" => {
            if rest.is_empty() {
                return cerr("usage: press <keys>");
            }
            let s = rest.join(" ");
            crate::keys::parse_ctl_keys(&s).map_err(|e| CommandError { message: format!("press: {e}") })?;
            Command::Press(s)
        }
        "copy" => {
            if rest.is_empty() {
                return cerr("usage: copy <text>");
            }
            Command::Copy(rest.join(" "))
        }
        "open" => {
            let a = split_args(rest, &["pane", "split"], &[])?;
            let u = "open <path|url> [--pane <ref>] · open app:<app>/<panel> [--split right|down|left|up]";
            no_more(&a, 1, u)?;
            let target = a.pos.first().cloned().ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            if target.starts_with("app:") {
                // an app web panel opens as a pane next to the focused one (web panes)
                if a.flag("pane").is_some() {
                    return cerr("open app:<app>/<panel>: --pane is for paths and URLs; use --split right|down|left|up");
                }
                return web_pane_open(&target, a.flag("split").as_deref(), "open app:<app>/<panel> [--split right|down|left|up]");
            }
            if a.flag("split").is_some() {
                return cerr("open: --split is for app panels (open app:<app>/<panel> --split right)");
            }
            Command::Open { target, pane: a.flag("pane") }
        }
        "web-pane" => {
            let u = "web-pane open app:<app>/<panel> [--split right|down|left|up] | web-pane tile [right|down|left|up] | web-pane dock | web-pane reload";
            match rest.first().map(String::as_str) {
                Some("open") => {
                    let a = split_args(&rest[1..], &["split"], &[])?;
                    no_more(&a, 1, u)?;
                    let uri = a.pos.first().cloned().ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
                    return web_pane_open(&uri, a.flag("split").as_deref(), u);
                }
                Some("tile") if rest.len() <= 2 => Command::WebPane(WebPaneCmd::Tile(parse_split_dir(rest.get(1).map(String::as_str), u)?)),
                Some("reload") if rest.len() == 1 => Command::WebPane(WebPaneCmd::Reload),
                Some("dock") if rest.len() == 1 => Command::WebPane(WebPaneCmd::Dock),
                _ => return cerr(format!("usage: {u}")),
            }
        }
        "open-url" => match rest { // f63
            [u] => Command::OpenUrl(valid_https_url(u).map_err(|m| CommandError { message: m })?.to_owned()), // f63
            _ => return cerr("usage: open-url <https-url>"), // f63
        }, // f63
        "js" => match rest { // f64
            [snippet] => Command::Js(JsCmd::Run(snippet.clone())), // f64
            _ => return cerr("usage: js '<snippet>' (quote the snippet as one word)"), // f64
        }, // f64
        "js-file" => match rest { // f64
            [p] => Command::Js(JsCmd::File(p.clone())), // f64
            _ => return cerr("usage: js-file <path under the config dir>"), // f64
        }, // f64
        "js-cancel" => simple(rest, Command::Js(JsCmd::Cancel))?, // f64
        "js-answer" => match rest { // f64
            [op, text @ ..] if !text.is_empty() => Command::Js(JsCmd::Answer { op: op.parse().map_err(|_| CommandError { message: format!("js-answer: `{op}` is not a prompt id") })?, text: text.join(" ") }), // f64
            _ => return cerr("usage: js-answer <op> <text>"), // f64
        }, // f64
        "about" => simple(rest, Command::About)?,
        "quit" => simple(rest, Command::Quit)?,
        // GH #28: the sidebar footer's tab
        "sidebar" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["footer", "toggle"] => Command::SidebarFooter(None),
            ["footer", t] => match crate::view::SidebarFootTab::parse(t) {
                Some(t) => Command::SidebarFooter(Some(t)),
                None => return cerr(format!("sidebar footer: no tab `{t}` (want agents, hosts or toggle)")),
            },
            _ => return cerr("usage: sidebar footer agents|hosts|toggle"),
        },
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
            ["layout", _] | ["theme", _] | ["reload"] | ["skins"] => Command::Herdr(rest.to_vec()),
            ["enable" | "disable" | "toggle", _] => Command::Herdr(rest.to_vec()),
            _ => return cerr("usage: herdr layout <name>|off | herdr theme <name> | herdr enable|disable|toggle <skin> | herdr reload"),
        },
        "system" => match rest.first().map(|s| s.as_str()) {
            Some(e @ ("wake" | "network" | "lock")) if rest.len() == 1 => Command::System(e.into()),
            // hooks (docs/hooks.md): how long the Mac slept / was locked / sat idle, in seconds
            Some(e @ ("wake" | "unlock" | "active")) if rest.len() == 2 && rest[1].parse::<f64>().is_ok_and(|n| n >= 0.0) => Command::System(format!("{e} {}", rest[1])),
            Some("unlock") if rest.len() == 1 => Command::System("unlock".into()),
            _ => return cerr("usage: system wake [<slept s>]|unlock [<locked s>]|lock|active <idle s>|network"),
        },
        "notify" if rest.first().is_some_and(|t| t == "--system") => {
            if rest.len() < 2 {
                return cerr("usage: notify --system <text>");
            }
            Command::NotifySystem(rest[1..].join(" "))
        }
        "notify" => {
            if rest.is_empty() {
                return cerr("usage: notify <text>");
            }
            Command::Notify(rest.join(" "))
        }
        "say" => match rest.first().map(String::as_str) {
            None => return cerr("usage: say <text> | say --ttl <ms> <text> | say --clear"),
            Some("--clear") if rest.len() == 1 => Command::Say(String::new()),
            Some("--ttl") => {
                let u = "say --ttl <ms> <text>";
                let ms = rest.get(1).and_then(|n| n.parse::<u64>().ok()).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
                if rest.len() < 3 {
                    return cerr(format!("usage: {u}"));
                }
                Command::SayTtl { text: rest[2..].join(" "), ttl_ms: ms }
            }
            _ => Command::Say(rest.join(" ")),
        },
        "plugin" if rest.first().is_some_and(|t| t == "reload") => simple(&rest[1..], Command::PluginView(PluginViewCmd::Reload))?,
        "plugin" if rest.first().is_some_and(|t| t == "action") => {
            let u = "plugin action <n> [--values <json object>]";
            let a = split_args(&rest[1..], &["values"], &[])?;
            no_more(&a, 1, u)?;
            let index = index_arg(a.pos.first().map(String::as_str).unwrap_or(""), u)?;
            let values = a.flag("values");
            if let Some(v) = &values {
                if !serde_json::from_str::<serde_json::Value>(v).is_ok_and(|v| v.is_object()) {
                    return cerr(format!("--values must be a JSON object (usage: {u})"));
                }
            }
            Command::PluginView(PluginViewCmd::Action { index, values })
        }
        "plugin" => {
            let u = "plugin <id>.<cmd> [args] | plugin action <n> | plugin reload";
            let t = rest.first().ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            let (id, cmd) = t.split_once('.').filter(|(a, b)| !a.is_empty() && !b.is_empty()).ok_or_else(|| CommandError { message: format!("usage: {u}") })?;
            Command::Plugin { id: id.into(), cmd: cmd.into(), args: rest[1..].to_vec() }
        }
        "inspector" => {
            let u = "inspector toggle|picker|next|prev|pin|close | inspector open <kind> <host>:<uri>";
            match rest.first().map(|s| s.as_str()) {
                Some("tab") if rest.len() == 2 => Command::Inspector(InspectorCmd::Tab(rest[1].parse().ok().filter(|n| *n >= 1).ok_or_else(|| CommandError { message: "usage: inspector tab <n> (1-based)".into() })?)),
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
            ["focus", key] => Command::Agents(AgentsCmd::Focus(key.to_owned())),
            ["select", t] => Command::Agents(AgentsCmd::Select(t.to_owned())), // GH #28
            ["enter"] => Command::Agents(AgentsCmd::Enter(None)), // GH #28
            ["enter", key] => Command::Agents(AgentsCmd::Enter(Some(key.to_owned()))), // GH #28
            ["filter", f] => Command::Agents(AgentsCmd::Filter(f.to_owned())),
            ["attach", sid, ref opts @ ..] => {
                let (mut workspace, mut background, mut split, mut it) = (None, false, None, opts.iter());
                while let Some(o) = it.next() {
                    match *o {
                        "--background" => background = true,
                        "--split" => {
                            split = Some(match it.next().copied() {
                                Some("right") => crate::layout::SplitDir::Right,
                                Some("down") => crate::layout::SplitDir::Down,
                                Some("left") => crate::layout::SplitDir::Left,
                                Some("up") => crate::layout::SplitDir::Up,
                                _ => return cerr("agents attach: --split right|down|left|up"),
                            })
                        }
                        "--workspace" => workspace = Some(it.next().ok_or_else(|| CommandError { message: "agents attach: --workspace <index>".into() })?.to_string()),
                        x => return cerr(format!("agents attach: unknown option `{x}` (want --workspace <index>, --background or --split <dir>)")),
                    }
                }
                Command::Agents(AgentsCmd::Attach { session: sid.to_owned(), workspace, background, split })
            }
            _ => return cerr("usage: agents open|next | agents alerts on|off|toggle | agents release|tag|untag <session> … | agents tagfilter <k=v>|clear | agents focus <key> | agents filter <state> | agents attach <session> [--workspace W] [--background] [--split <dir>] | agents select +n|-n|<key> | agents enter [<key>]"), // f52: + release/tag/untag/tagfilter; GH #28: + select/enter
        },
        "apps" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["open"] => Command::Apps(AppsCmd::Open),
            ["restart", app] => Command::Apps(AppsCmd::Restart(app.to_owned())),
            ["rollback", app] => Command::Apps(AppsCmd::Rollback(app.to_owned())),
            ["logs", t] => Command::Apps(AppsCmd::Logs(t.to_owned())),
            ["rm", "--undoable", app] => Command::Apps(AppsCmd::RmUndoable(app.to_owned())), // fu-ui
            ["rm", app] => Command::Apps(AppsCmd::Rm(app.to_owned())),
            ["undo"] => Command::Apps(AppsCmd::Undo(String::new())), // fu-ui
            ["undo", app] => Command::Apps(AppsCmd::Undo(app.to_owned())), // fu-ui
            ["panel", t] => Command::Apps(AppsCmd::Panel(t.to_owned())),
            ["consent", "approve"] => Command::Apps(AppsCmd::Consent(ConsentCmd::Approve)),
            ["consent", "cancel"] => Command::Apps(AppsCmd::Consent(ConsentCmd::Cancel)),
            ["consent", "toggle", ng] if ng.contains(':') => Command::Apps(AppsCmd::Consent(ConsentCmd::Toggle(ng.to_owned()))),
            ["select", t] => Command::Apps(AppsCmd::Select(t.to_owned())), // f43
            ["toggle", a] => Command::Apps(AppsCmd::Toggle(a.to_owned())), // f43
            ["enter"] => Command::Apps(AppsCmd::Enter), // f43
            ["ask", k, a] if k == "rm" || k == "rollback" => Command::Apps(AppsCmd::Ask(k.to_owned(), a.to_owned())), // f43
            ["ask", k] if k == "rm" || k == "rollback" => Command::Apps(AppsCmd::Ask(k.to_owned(), String::new())), // f43: the selected app
            ["panel"] => Command::Apps(AppsCmd::Panel(String::new())), // f43: the selected app's first panel
            ["cancel"] => Command::Apps(AppsCmd::Cancel), // f43
            ["back"] => Command::Apps(AppsCmd::Back), // f43
            ["restart"] => Command::Apps(AppsCmd::Restart(String::new())), // f43: the selected row
            ["logs"] => Command::Apps(AppsCmd::Logs(String::new())), // f43: the selected row
            ["settings", a] => Command::Apps(AppsCmd::Settings(a.to_owned())),
            ["scope", a, s] => Command::Apps(AppsCmd::Scope(a.to_owned(), s.to_owned())),
            ["edit", t] if t.contains('/') => Command::Apps(AppsCmd::Edit(t.to_owned())),
            ["set", a, s, k, ref v @ ..] if !v.is_empty() => Command::Apps(AppsCmd::Set(a.to_owned(), s.to_owned(), k.to_owned(), v.join(" "))),
            ["unset", a, s, k] => Command::Apps(AppsCmd::Unset(a.to_owned(), s.to_owned(), k.to_owned())),
            _ => return cerr("usage: apps open | apps restart|logs [<app>[/<role>@<node>]] | apps rollback|rm <app> | apps panel <app>[/<panel>] | apps consent approve|cancel|toggle <node>:<grant> | apps select +n|-n|<target> | apps toggle <app> | apps enter | apps ask rm|rollback <app> | apps cancel | apps back | apps rm --undoable <app> | apps undo [<app>] | apps settings <app> | apps scope <app> <*|machine|next> | apps edit <app>/<key> | apps set <app> <*|machine> <key> <value> | apps unset <app> <*|machine> <key>"), // f43: + select/toggle/enter/ask/cancel/back
        },
        "paste" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["image"] => Command::Paste(PasteCmd::Image),
            ["clipboard-bridge", "on"] => Command::Paste(PasteCmd::ClipboardBridge(true)),
            ["clipboard-bridge", "off"] => Command::Paste(PasteCmd::ClipboardBridge(false)),
            _ => return cerr("usage: paste image | paste clipboard-bridge on|off"),
        },
        "hooks" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["run", n] => Command::Hooks(HooksCmd::Run(n.to_owned())),
            ["press", b] => Command::Hooks(HooksCmd::Press(b.to_owned())),
            ["show", n] => Command::Hooks(HooksCmd::Show(n.to_owned())),
            _ => return cerr("usage: hooks run <name> | hooks press cancel|retry|skip|done|<button> | hooks show <name>"),
        },
        "pair-phone" => match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => Command::PairPhone(PairCmd::Open),
            ["toggle", h] => Command::PairPhone(PairCmd::Toggle(h.to_owned())),
            ["label"] => Command::PairPhone(PairCmd::Label(None)),
            ["label", ..] => Command::PairPhone(PairCmd::Label(Some(rest[1..].join(" ")))),
            ["regenerate"] => Command::PairPhone(PairCmd::Regenerate),
            ["close"] => Command::PairPhone(PairCmd::Close),
            _ => return cerr("usage: pair-phone | pair-phone toggle <host> | pair-phone label [text] | pair-phone regenerate | pair-phone close"),
        },
        "repeat" => simple(rest, Command::Repeat)?,
        "talk" if !rest.is_empty() => Command::TalkText(rest.join(" ")),
        "talk" => Command::Talk,
        "cancel" => simple(rest, Command::Cancel)?,
        other => return cerr(format!("unknown command `{other}` (see `mmux keys --list`)")),
    };
    Ok(c)
}

fn index_arg(n: &str, usage: &str) -> Result<usize, CommandError> {
    n.parse().map_err(|_| CommandError { message: format!("bad index `{n}` (usage: {usage})") })
}

fn delta_arg(n: &str, usage: &str) -> Result<i32, CommandError> {
    n.trim_start_matches('+').parse().map_err(|_| CommandError { message: format!("bad amount `{n}` (usage: {usage})") })
}

/// `<source>.<name>` (each part `[a-z0-9_-]+`, at least one dot): a runtime command name.
/// f63: `open-url` takes https URLs only: `https://<host>[/…]`, no spaces or control characters, ≤ 2 KiB.
pub fn valid_https_url(u: &str) -> Result<&str, String> { // f63
    let host = u.strip_prefix("https://").map(|r| r.split(['/', '?', '#']).next().unwrap_or_default()).unwrap_or_default(); // f63
    let ok = u.len() <= 2048 && !host.is_empty() && !host.contains('@') && u.chars().all(|c| !c.is_whitespace() && !c.is_control()); // f63
    if ok { Ok(u) } else { Err(format!("open-url: `{u}` is not an https URL (https://host/…)")) } // f63
} // f63

pub fn valid_run_name(s: &str) -> bool {
    s.contains('.') && s.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
}

/// A 1-based number argument (`session select 3`, `focus index 2`).
fn index1_arg(n: Option<&String>, usage: &str) -> Result<usize, CommandError> {
    n.and_then(|n| n.parse::<usize>().ok()).filter(|n| *n >= 1).ok_or_else(|| CommandError { message: format!("usage: {usage}") })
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
                FocusTarget::Hints => f.write_str("focus pane hints"),
                FocusTarget::Index(n) => write!(f, "focus index {n}"),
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
                SessionCmd::Open(n) => write!(f, "session open {}", quote(n)),
                SessionCmd::Select(n) => write!(f, "session select {n}"),
                SessionCmd::Switch => f.write_str("session switch"),
                SessionCmd::BackAndForth => f.write_str("session back-and-forth"),
            },
            SendKeys(k) => write!(f, "send-keys {}", quote(k)),
            SendKeysTo { pane, keys } => write!(f, "send-keys --pane {} {}", quote(pane), quote(keys)),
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
            NvimOpenKeepFocus(None) => f.write_str("nvim open --keep-focus"),
            NvimOpenKeepFocus(Some(u)) => write!(f, "nvim open {} --keep-focus", unit(*u)),
            Palette => f.write_str("palette"),
            PaletteOp(PaletteCmd::Close) => f.write_str("palette close"),
            PaletteOp(PaletteCmd::Accept(None)) => f.write_str("palette accept"),
            PaletteOp(PaletteCmd::Accept(Some(n))) => write!(f, "palette accept {n}"),
            PaletteOp(PaletteCmd::Move(d)) => write!(f, "palette move {d:+}"),
            Picker(PickerCmd::Close) => f.write_str("picker close"),
            Picker(PickerCmd::Accept(None)) => f.write_str("picker accept"),
            Picker(PickerCmd::Accept(Some(n))) => write!(f, "picker accept {n}"),
            Picker(PickerCmd::Move(d)) => write!(f, "picker move {d:+}"),
            Picker(PickerCmd::Host(Some(h))) => write!(f, "picker host {}", quote(h)),
            Picker(PickerCmd::Host(None)) => f.write_str("picker all"),
            Connect(ConnectCmd::Submit(t)) => write!(f, "connect submit {}", quote_any(t)),
            Connect(ConnectCmd::Cancel) => f.write_str("connect cancel"),
            Connect(ConnectCmd::Remember(on)) => write!(f, "connect remember {}", if *on { "on" } else { "off" }),
            ToastDismiss(id) => write!(f, "toast dismiss {id}"),
            HostReconnect(h) => write!(f, "host reconnect {}", quote(h)),
            PluginView(PluginViewCmd::Reload) => f.write_str("plugin reload"),
            PluginView(PluginViewCmd::Action { index, values: None }) => write!(f, "plugin action {index}"),
            PluginView(PluginViewCmd::Action { index, values: Some(v) }) => write!(f, "plugin action {index} --values {}", quote_any(v)),
            Press(k) => write!(f, "press {}", quote(k)),
            Copy(t) => write!(f, "copy {}", quote_any(t)),
            OpenUrl(u) => write!(f, "open-url {}", quote_any(u)), // f63
            Open { target, pane } => {
                write!(f, "open {}", quote_any(target))?;
                if let Some(p) = pane {
                    write!(f, " --pane {}", quote(p))?;
                }
                Ok(())
            }
            SayTtl { text, ttl_ms } => write!(f, "say --ttl {ttl_ms} {}", quote_any(text)),
            NotifySystem(t) => write!(f, "notify --system {}", quote_any(t)),
            TalkText(t) => write!(f, "talk {}", quote_any(t)),
            Js(JsCmd::Run(t)) => write!(f, "js {}", quote_any(t)), // f64
            Js(JsCmd::File(p)) => write!(f, "js-file {}", quote_any(p)), // f64
            Js(JsCmd::Cancel) => f.write_str("js-cancel"), // f64
            Hooks(HooksCmd::Run(n)) => write!(f, "hooks run {}", quote_any(n)),
            Hooks(HooksCmd::Press(b)) => write!(f, "hooks press {}", quote_any(b)),
            Hooks(HooksCmd::Show(n)) => write!(f, "hooks show {}", quote_any(n)),
            PairPhone(PairCmd::Open) => f.write_str("pair-phone"),
            PairPhone(PairCmd::Toggle(h)) => write!(f, "pair-phone toggle {}", quote_any(h)),
            PairPhone(PairCmd::Label(None)) => f.write_str("pair-phone label"),
            PairPhone(PairCmd::Label(Some(l))) => write!(f, "pair-phone label {}", quote_any(l)),
            PairPhone(PairCmd::Regenerate) => f.write_str("pair-phone regenerate"),
            PairPhone(PairCmd::Close) => f.write_str("pair-phone close"),
            WebPane(WebPaneCmd::Open { uri, dir }) => write!(f, "web-pane open {} --split {}", quote_any(uri), split_dir_name(*dir)),
            WebPane(WebPaneCmd::Tile(d)) => write!(f, "web-pane tile {}", split_dir_name(*d)),
            WebPane(WebPaneCmd::Reload) => f.write_str("web-pane reload"),
            WebPane(WebPaneCmd::Dock) => f.write_str("web-pane dock"),
            Js(JsCmd::Answer { op, text }) => write!(f, "js-answer {op} {}", quote_any(text)), // f64
            About => f.write_str("about"),
            Quit => f.write_str("quit"),
            Run { name, args } => {
                f.write_str(name)?;
                for a in args {
                    write!(f, " {}", quote_any(a))?;
                }
                Ok(())
            }
            PanelToggle(n) => write!(f, "panel toggle {}", quote(n)),
            SidebarFooter(t) => write!(f, "sidebar footer {}", t.map_or("toggle", |t| t.as_str())),
            Mode(m) => write!(f, "mode {}", quote(m)),
            ReloadConfig => f.write_str("reload-config"),
            InstallCli => f.write_str("install-cli"),
            ExecAndForget(s) => write!(f, "exec-and-forget {}", quote(s)),
            Notify(s) => write!(f, "notify {}", quote(s)),
            System(e) => write!(f, "system {e}"),
            Say(s) if s.is_empty() => f.write_str("say --clear"),
            Say(s) => write!(f, "say {}", quote_any(s)),
            Plugin { id, cmd, args } => {
                write!(f, "plugin {id}.{cmd}")?;
                for a in args {
                    write!(f, " {}", quote(a))?;
                }
                Ok(())
            }
            Inspector(i) => match i {
                InspectorCmd::Tab(n) => write!(f, "inspector tab {n}"),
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
            Agents(AgentsCmd::Focus(k)) => write!(f, "agents focus {}", quote(k)),
            Agents(AgentsCmd::Filter(x)) => write!(f, "agents filter {}", quote(x)),
            Agents(AgentsCmd::Select(t)) => write!(f, "agents select {}", quote(t)),
            Agents(AgentsCmd::Enter(None)) => f.write_str("agents enter"),
            Agents(AgentsCmd::Enter(Some(k))) => write!(f, "agents enter {}", quote(k)),
            Agents(AgentsCmd::Attach { session, workspace, background, split }) => {
                write!(f, "agents attach {}", quote(session))?;
                if let Some(w) = workspace {
                    write!(f, " --workspace {}", quote(w))?;
                }
                if *background {
                    f.write_str(" --background")?;
                }
                if let Some(d) = split {
                    f.write_str(match d {
                        crate::layout::SplitDir::Right => " --split right",
                        crate::layout::SplitDir::Down => " --split down",
                        crate::layout::SplitDir::Left => " --split left",
                        crate::layout::SplitDir::Up => " --split up",
                    })?;
                }
                Ok(())
            }
            Apps(AppsCmd::Open) => f.write_str("apps open"),
            Apps(AppsCmd::Restart(a)) if a.is_empty() => f.write_str("apps restart"), // f43
            Apps(AppsCmd::Restart(a)) => write!(f, "apps restart {}", quote(a)),
            Apps(AppsCmd::Rollback(a)) => write!(f, "apps rollback {}", quote(a)),
            Apps(AppsCmd::Logs(t)) if t.is_empty() => f.write_str("apps logs"), // f43
            Apps(AppsCmd::Logs(t)) => write!(f, "apps logs {}", quote(t)),
            Apps(AppsCmd::Rm(a)) => write!(f, "apps rm {}", quote(a)),
            Apps(AppsCmd::Panel(t)) => write!(f, "apps panel {}", quote(t)),
            Apps(AppsCmd::Consent(ConsentCmd::Approve)) => f.write_str("apps consent approve"),
            Apps(AppsCmd::Consent(ConsentCmd::Cancel)) => f.write_str("apps consent cancel"),
            Apps(AppsCmd::Consent(ConsentCmd::Toggle(ng))) => write!(f, "apps consent toggle {}", quote(ng)),
            Apps(AppsCmd::Select(t)) => write!(f, "apps select {}", quote(t)), // f43
            Apps(AppsCmd::Toggle(a)) => write!(f, "apps toggle {}", quote(a)), // f43
            Apps(AppsCmd::Enter) => f.write_str("apps enter"), // f43
            Apps(AppsCmd::Ask(k, a)) => write!(f, "apps ask {k} {}", quote(a)), // f43
            Apps(AppsCmd::Cancel) => f.write_str("apps cancel"), // f43
            Apps(AppsCmd::Back) => f.write_str("apps back"), // f43
            Apps(AppsCmd::RmUndoable(a)) => write!(f, "apps rm --undoable {}", quote(a)), // fu-ui
            Apps(AppsCmd::Undo(a)) if a.is_empty() => f.write_str("apps undo"), // fu-ui
            Apps(AppsCmd::Undo(a)) => write!(f, "apps undo {}", quote(a)), // fu-ui
            Apps(AppsCmd::Settings(a)) => write!(f, "apps settings {}", quote(a)),
            Apps(AppsCmd::Scope(a, s)) => write!(f, "apps scope {} {}", quote(a), quote(s)),
            Apps(AppsCmd::Edit(t)) => write!(f, "apps edit {}", quote(t)),
            Apps(AppsCmd::Set(a, s, k, v)) => write!(f, "apps set {} {} {} {}", quote(a), quote(s), quote(k), quote(v)),
            Apps(AppsCmd::Unset(a, s, k)) => write!(f, "apps unset {} {} {}", quote(a), quote(s), quote(k)),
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
            Focus(FocusTarget::Hints) => "focus pane hints",
            Focus(FocusTarget::Index(_)) => "focus index",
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
            Session(SessionCmd::Select(_)) => "session select",
            Session(SessionCmd::Switch) => "session switch",
            Session(SessionCmd::BackAndForth) => "session back-and-forth",
            Session(_) => "session",
            SendKeys(_) => "send-keys",
            SendPrefix => "send-prefix",
            WorktreeNew { .. } => "worktree new",
            Git(_) => "git",
            NvimOpen(_) | NvimOpenKeepFocus(_) => "nvim open",
            Palette | PaletteOp(_) => "palette",
            Picker(_) => "picker",
            Connect(_) => "connect",
            ToastDismiss(_) => "toast",
            HostReconnect(_) => "host",
            PluginView(_) => "plugin",
            Press(_) => "press",
            Copy(_) => "copy",
            Open { .. } => "open",
            OpenUrl(_) => "open-url", // f63
            SendKeysTo { .. } => "send-keys",
            SayTtl { .. } => "say",
            NotifySystem(_) => "notify",
            TalkText(_) => "talk",
            About => "about",
            Quit => "quit",
            Run { .. } => "run",
            Js(JsCmd::Run(_)) => "js", // f64
            Js(JsCmd::File(_)) => "js-file", // f64
            Js(JsCmd::Cancel) => "js-cancel", // f64
            Hooks(_) => "hooks",
            PairPhone(_) => "pair-phone",
            WebPane(_) => "web-pane",
            Js(JsCmd::Answer { .. }) => "js-answer", // f64
            PanelToggle(_) => "panel toggle",
            SidebarFooter(_) => "sidebar footer",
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

    /// f62: a palette row candidate. Commands that act on one popover / sheet / element, or that
    /// only make sense with an argument the UI supplies, are bindable but not listed.
    pub fn in_palette(&self) -> bool {
        use Command::*;
        match self {
            PaletteOp(_) | Picker(_) | Connect(_) | ToastDismiss(_) | HostReconnect(_) | PluginView(_) | Press(_) | Copy(_) | Open { .. } | OpenUrl(_) | SendKeysTo { .. } | NvimOpenKeepFocus(_) // f63: OpenUrl needs its URL
            | SayTtl { .. } | NotifySystem(_) | TalkText(_) | About | Quit | Run { .. } => false,
            Session(SessionCmd::Open(_) | SessionCmd::Select(_)) | Focus(FocusTarget::Index(_)) | Inspector(InspectorCmd::Tab(_)) | Agents(AgentsCmd::Focus(_) | AgentsCmd::Filter(_) | AgentsCmd::Attach { .. } | AgentsCmd::Select(_) | AgentsCmd::Enter(Some(_))) => false,
            Apps(AppsCmd::Rm(_) | AppsCmd::Panel(_) | AppsCmd::Consent(_) | AppsCmd::RmUndoable(_)) => false, // fu-ui: + RmUndoable (the confirm's)
            Hooks(HooksCmd::Press(_) | HooksCmd::Show(_)) => false,
            PairPhone(c) => matches!(c, PairCmd::Open), // the sheet's own controls are not rows
            _ => registry().iter().find(|s| s.name == self.spec_name()).is_none_or(|s| s.palette),
        }
    }

    /// f62: recorded for `repeat` and palette history. Navigation inside a popover / sheet,
    /// answers (a submitted password) and app-level commands are not.
    pub fn recordable(&self) -> bool {
        use Command::*;
        !matches!(
            self,
            Repeat | Mode(_) | Palette | Cancel | PaletteOp(_) | Picker(_) | Connect(_) | ToastDismiss(_) | Press(_) | Copy(_) | About | Quit | Apps(AppsCmd::Consent(_))
                | SayTtl { .. } | NotifySystem(_) | TalkText(_) | SendKeysTo { .. } | Open { .. } | HostReconnect(_) | Session(SessionCmd::Open(_))
                | Session(SessionCmd::Switch) | Focus(FocusTarget::Hints) // GH #29: they open a popover / key mode, like `palette`
                | Js(JsCmd::Answer { .. } | JsCmd::Cancel) // f64: a prompt answer / Esc
                | Hooks(HooksCmd::Press(_) | HooksCmd::Show(_)) | System(_) // a sheet button; the Mac's own reports
                | PairPhone(PairCmd::Toggle(_) | PairCmd::Label(_) | PairCmd::Regenerate | PairCmd::Close) // the pair sheet's controls
        )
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
            Focus(FocusTarget::Hints) => "Pane hints".into(),
            Focus(FocusTarget::Index(n)) => format!("Focus pane {n}"),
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
            Session(SessionCmd::Open(n)) => format!("Open session {n}"),
            Session(SessionCmd::Select(n)) => format!("Session {n}"),
            Session(SessionCmd::Switch) => "Switch session…".into(),
            // not "Previous session": that is `tab prev` (the row above)
            Session(SessionCmd::BackAndForth) => "Last session".into(),
            SendKeysTo { pane, keys } => format!("Send keys {keys} to {pane}"),
            NvimOpenKeepFocus(None) => "Open in nvim".into(),
            NvimOpenKeepFocus(Some(u)) => format!("Open {} in nvim", unit(*u)),
            PaletteOp(PaletteCmd::Close) => "Close palette".into(),
            PaletteOp(PaletteCmd::Accept(_)) => "Run palette row".into(),
            PaletteOp(PaletteCmd::Move(d)) => if *d < 0 { "Palette: previous row".into() } else { "Palette: next row".into() },
            Picker(PickerCmd::Close) => "Close resource picker".into(),
            Picker(PickerCmd::Accept(_)) => "Open picked resource".into(),
            Picker(PickerCmd::Move(d)) => if *d < 0 { "Picker: previous row".into() } else { "Picker: next row".into() },
            Picker(PickerCmd::Host(Some(h))) => format!("Picker: only {h}"),
            Picker(PickerCmd::Host(None)) => "Picker: all machines".into(),
            Connect(ConnectCmd::Submit(_)) => "Connect: answer the prompt".into(),
            Connect(ConnectCmd::Cancel) => "Connect: cancel".into(),
            Connect(ConnectCmd::Remember(on)) => if *on { "Connect: remember password".into() } else { "Connect: don't remember password".into() },
            ToastDismiss(_) => "Dismiss notification".into(),
            HostReconnect(h) => format!("Reconnect {h}"),
            PluginView(PluginViewCmd::Action { index, .. }) => format!("Plugin action {index}"),
            PluginView(PluginViewCmd::Reload) => "Reload plugin view".into(),
            Press(k) => format!("Press {k}"),
            Copy(_) => "Copy to clipboard".into(),
            OpenUrl(u) => format!("Open {u}"), // f63
            Open { target, .. } => format!("Open {target}"),
            SayTtl { text, .. } => format!("Say {text}"),
            NotifySystem(s) => format!("Notify {s}"),
            TalkText(_) => "Message the assistant".into(),
            Js(JsCmd::Run(_)) => "Run JS snippet".into(), // f64
            Js(JsCmd::File(p)) => format!("Run JS file {p}"), // f64
            Js(JsCmd::Cancel) => "Cancel the running JS snippet".into(), // f64
            Hooks(HooksCmd::Run(n)) => format!("Run hook {n}"),
            Hooks(HooksCmd::Press(b)) => format!("Hook sheet: {b}"),
            Hooks(HooksCmd::Show(n)) => format!("Show hook {n}"),
            PairPhone(PairCmd::Open) => "Pair a phone…".into(),
            PairPhone(PairCmd::Toggle(h)) => format!("Pair a phone: toggle {h}"),
            PairPhone(PairCmd::Label(_)) => "Pair a phone: rename the phone".into(),
            PairPhone(PairCmd::Regenerate) => "Pair a phone: new code".into(),
            PairPhone(PairCmd::Close) => "Close Pair a phone".into(),
            WebPane(WebPaneCmd::Open { uri, dir }) => format!("Open {} as a pane ({})", uri.strip_prefix("app:").unwrap_or(uri), split_dir_name(*dir)),
            WebPane(WebPaneCmd::Tile(_)) => "Move app panel to a pane".into(),
            WebPane(WebPaneCmd::Reload) => "Reload focused web pane".into(),
            WebPane(WebPaneCmd::Dock) => "Move web pane to the inspector".into(),
            Js(JsCmd::Answer { .. }) => "Answer the JS prompt".into(), // f64
            About => "About mmux".into(),
            Quit => "Quit mmux".into(),
            Run { name, .. } => name.clone(),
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
            SidebarFooter(Some(crate::view::SidebarFootTab::Agents)) => "Sidebar: show agents".into(),
            SidebarFooter(Some(crate::view::SidebarFootTab::Hosts)) => "Sidebar: show hosts".into(),
            SidebarFooter(None) => "Sidebar: switch agents / hosts".into(),
            Mode(m) => format!("{} mode", capitalize(m)),
            ReloadConfig => "Reload config".into(),
            InstallCli => "Install command-line tool".into(),
            ExecAndForget(s) => format!("Run {s}"),
            Notify(s) => format!("Notify {s}"),
            System(e) => format!("System {e}: reconnect offline hosts"),
            Say(s) => format!("Say {s}"),
            Plugin { id, cmd, .. } => format!("{id}: {cmd}"),
            Inspector(InspectorCmd::Tab(n)) => format!("Inspector tab {n}"),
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
            Agents(AgentsCmd::Focus(_)) => "Agents: focus the agent's pane".into(),
            Agents(AgentsCmd::Attach { background: true, .. }) => "Agents: show the agent's pane in a background tab".into(),
            Agents(AgentsCmd::Attach { .. }) => "Agents: show the agent's pane".into(),
            Agents(AgentsCmd::Filter(x)) => format!("Agents: show {x}"),
            Agents(AgentsCmd::Select(t)) => format!("Agents: select {t}"),
            Agents(AgentsCmd::Enter(_)) => "Agents: open the selected agent".into(),
            Apps(AppsCmd::Open) => "Apps: open".into(),
            Apps(AppsCmd::Restart(a)) => format!("Apps: restart {a}"),
            Apps(AppsCmd::Rollback(a)) => format!("Apps: roll back {a}"),
            Apps(AppsCmd::Logs(t)) => format!("Apps: logs of {t}"),
            Apps(AppsCmd::Rm(a)) => format!("Apps: remove {a}"),
            Apps(AppsCmd::Panel(t)) => format!("Apps: open panel {t}"),
            Apps(AppsCmd::Consent(ConsentCmd::Approve)) => "Apps: approve install".into(),
            Apps(AppsCmd::Consent(ConsentCmd::Cancel)) => "Apps: cancel install".into(),
            Apps(AppsCmd::Consent(ConsentCmd::Toggle(ng))) => format!("Apps: toggle grant {ng}"),
            Apps(AppsCmd::Select(t)) => format!("Apps: select {t}"), // f43
            Apps(AppsCmd::Toggle(a)) => format!("Apps: expand or collapse {a}"), // f43
            Apps(AppsCmd::Enter) => "Apps: expand or show logs".into(), // f43
            Apps(AppsCmd::Ask(k, a)) => format!("Apps: {} {a}…", if k == "rm" { "remove" } else { "roll back" }), // f43
            Apps(AppsCmd::Cancel) => "Apps: cancel".into(), // f43
            Apps(AppsCmd::Back) => "Apps: back".into(), // f43
            Apps(AppsCmd::RmUndoable(a)) => format!("Apps: remove {a} (with undo)"), // fu-ui
            Apps(AppsCmd::Undo(a)) if a.is_empty() => "Apps: undo remove".into(), // fu-ui
            Apps(AppsCmd::Undo(a)) => format!("Apps: undo remove of {a}"), // fu-ui
            Apps(AppsCmd::Settings(a)) => format!("Apps: settings of {a}"),
            Apps(AppsCmd::Scope(a, sc)) => format!("Apps: {a} settings on {}", if sc == "*" { "all machines" } else { sc }),
            Apps(AppsCmd::Edit(t)) => format!("Apps: edit setting {t}"),
            Apps(AppsCmd::Set(a, sc, k, v)) => format!("Apps: set {a} {k} = {v}{}", if sc == "*" { String::new() } else { format!(" on {sc}") }),
            Apps(AppsCmd::Unset(a, sc, k)) => format!("Apps: reset {a} {k}{}", if sc == "*" { String::new() } else { format!(" on {sc}") }),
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

/// f62: the type of one command argument (CONTRACTS §19.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "values")]
pub enum ArgType {
    String,
    Int,
    /// left|down|up|right
    Dir,
    /// A pane / session / resource reference (`atlas/01JD7`, `forge:~/x`).
    Ref,
    /// One of these words (`<n>` = also a number).
    Enum(&'static [&'static str]),
}

/// f62: one argument of a builtin command. `name` starting with `--` is a flag (`switch` = no value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Arg {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub kind: ArgType,
    pub required: bool,
    /// `--flag` without a value.
    pub switch: bool,
    /// Takes the rest of the words (`notify <text…>`).
    pub rest: bool,
}

/// One entry of the builtin command registry (typed args since f62; the runtime layer with
/// app / plugin / user commands is [`crate::registry::Registry`]).
#[derive(Debug, Clone, Serialize)]
pub struct BuiltinSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub group: Group,
    pub description: &'static str,
    /// Example invocations (each must parse — a test checks this).
    pub examples: &'static [&'static str],
    /// f62: typed arguments (`mmux commands --json`).
    pub args: &'static [Arg],
    /// f62: listed in the palette. Commands that act on a popover / sheet / one UI element
    /// (`palette close`, `toast dismiss 3`) are bindable and runnable but not palette rows.
    pub palette: bool,
}

/// Old name of [`BuiltinSpec`].
pub type CommandSpec = BuiltinSpec;

macro_rules! arg {
    ($n:literal, switch) => { Arg { name: $n, kind: ArgType::String, required: false, switch: true, rest: false } };
    ($n:literal, $k:ident) => { Arg { name: $n, kind: ArgType::$k, required: true, switch: false, rest: false } };
    ($n:literal, $k:ident, opt) => { Arg { name: $n, kind: ArgType::$k, required: false, switch: false, rest: false } };
    ($n:literal, $k:ident, rest) => { Arg { name: $n, kind: ArgType::$k, required: true, switch: false, rest: true } };
    ($n:literal, $k:ident, optrest) => { Arg { name: $n, kind: ArgType::$k, required: false, switch: false, rest: true } };
    ($n:literal, [$($v:literal),*]) => { Arg { name: $n, kind: ArgType::Enum(&[$($v),*]), required: true, switch: false, rest: false } };
    ($n:literal, [$($v:literal),*], opt) => { Arg { name: $n, kind: ArgType::Enum(&[$($v),*]), required: false, switch: false, rest: false } };
}

macro_rules! spec {
    ($n:expr, $u:expr, $g:ident, $d:expr, [$($e:expr),*], [$($a:expr),*]) => {
        BuiltinSpec { name: $n, usage: $u, group: Group::$g, description: $d, examples: &[$($e),*], args: &[$($a),*], palette: true }
    };
    ($n:expr, $u:expr, $g:ident, $d:expr, [$($e:expr),*], [$($a:expr),*], hidden) => {
        BuiltinSpec { name: $n, usage: $u, group: Group::$g, description: $d, examples: &[$($e),*], args: &[$($a),*], palette: false }
    };
}

const DIR4: &[&str] = &["left", "down", "up", "right"];

static REGISTRY: &[BuiltinSpec] = &[
    spec!("focus", "focus left|down|up|right|next|prev|last", Focus, "Move focus to a neighbouring pane", ["focus left", "focus down", "focus up", "focus right", "focus next", "focus prev", "focus last"], [arg!("target", ["left", "down", "up", "right", "next", "prev", "last"])]),
    spec!("focus pane", "focus pane <ref>", Focus, "Focus a pane by ref (host/pane-id or host:name)", ["focus pane atlas/01JD7"], [arg!("ref", Ref)]),
    spec!("focus panel", "focus panel <name>", Focus, "Focus a panel (sidebar, inspector, git-panel)", ["focus panel sidebar"], [arg!("name", ["pane", "sidebar", "git-panel", "palette", "picker", "inspector", "inspector:<kind>", "sheet"])]),
    spec!("focus agent", "focus agent next|prev", Focus, "Cycle through sessions running an agent", ["focus agent next", "focus agent prev"], [arg!("which", ["next", "prev"])]),
    spec!("focus pane hints", "focus pane hints", Focus, "Number the tab's panes; press a number to focus that pane (⌃S q)", ["focus pane hints"], []),
    spec!("focus index", "focus index <n>", Focus, "Focus the tab's Nth pane in layout order (the pane hints' number)", ["focus index 2"], [arg!("n", Int)], hidden),
    spec!("move", "move left|down|up|right", Layout, "Move the pane in the layout tree", ["move left", "move right"], [Arg { name: "dir", kind: ArgType::Enum(DIR4), required: true, switch: false, rest: false }]),
    spec!("swap", "swap left|down|up|right", Layout, "Swap the pane with its neighbour", ["swap up"], [arg!("dir", Dir)]),
    spec!("join-with", "join-with left|down|up|right", Layout, "Put the pane and its neighbour under a new split", ["join-with right"], [arg!("dir", Dir)]),
    spec!("split", "split right|down [--host h] [--cmd …]", Layout, "Split the focused pane", ["split right", "split down --host forge", "split right --cmd htop"], [arg!("dir", ["right", "down", "left", "up"], opt), arg!("--host", String, opt), arg!("--cmd", String, opt)]),
    spec!("resize", "resize left|down|up|right|smart ±n", Layout, "Resize the focused pane (cells)", ["resize left 2", "resize smart -5", "resize smart +5"], [arg!("target", ["left", "down", "up", "right", "smart", "smart-opposite"]), arg!("amount", Int)]),
    spec!("balance-sizes", "balance-sizes", Layout, "Give every split equal sizes", ["balance-sizes"], []),
    spec!("zoom", "zoom", Layout, "Toggle zoom of the focused pane", ["zoom"], []),
    spec!("flatten-tab", "flatten-tab", Layout, "Flatten the tab's split tree", ["flatten-tab"], []),
    spec!("layout", "layout tiles|accordion horizontal|vertical", Layout, "Set the parent split's layout (first value that differs applies)", ["layout tiles horizontal vertical", "layout accordion"], [Arg { name: "layout", kind: ArgType::Enum(&["tiles", "accordion", "horizontal", "vertical", "h_tiles", "v_tiles", "h_accordion", "v_accordion"]), required: true, switch: false, rest: true }]),
    spec!("workspace", "workspace <n|name>|rename [name]", Tabs, "Switch or rename a workspace", ["workspace 1", "workspace a", "workspace rename"], [arg!("workspace", String), arg!("name", String, optrest)]),
    spec!("workspace-back-and-forth", "workspace-back-and-forth", Tabs, "Switch to the previous workspace", ["workspace-back-and-forth"], []),
    spec!("move-pane-to-workspace", "move-pane-to-workspace <n>", Tabs, "Move the focused pane to another workspace", ["move-pane-to-workspace 2"], [arg!("workspace", String)]),
    spec!("tab", "tab new|next|prev|close|rename [name]|<n>", Tabs, "Tab operations", ["tab next", "tab prev", "tab close", "tab rename build", "tab 2"], [arg!("op", ["new", "next", "prev", "close", "rename", "<n>"]), arg!("name", String, optrest)]),
    spec!("pane", "pane new [--host h] [--kind nvim] [--cmd c] | close | kill | respawn | detach | mark <program>", Panes, "Pane operations", ["pane new", "pane new --host forge --kind nvim", "pane close", "pane kill", "pane respawn", "pane detach", "pane mark herdr"], [arg!("op", ["new", "close", "kill", "respawn", "detach", "mark"]), arg!("program", String, opt), arg!("--host", String, opt), arg!("--kind", ["shell", "nvim", "command", "plugin"], opt), arg!("--cmd", String, opt)]),
    spec!("session", "session new [name] [--host h] | attach <name> | rename [name] | open <name>", Panes, "Session operations (open = the sidebar row: its pane, or attach)", ["session new", "session attach main", "session rename api"], [arg!("op", ["new", "attach", "rename", "open"]), arg!("name", String, opt), arg!("--host", String, opt)]),
    spec!("session select", "session select <n>", Tabs, "Show the current workspace's Nth sidebar row: a session or an app panel with its own row (⌃S 1…9)", ["session select 1"], [arg!("n", Int)], hidden),
    spec!("session switch", "session switch", Tabs, "Switch to any session or app panel in any workspace: the palette, most recently used first", ["session switch"], []),
    spec!("session back-and-forth", "session back-and-forth", Tabs, "Go back to the previously focused session, in any workspace", ["session back-and-forth"], []),
    spec!("send-keys", "send-keys [--pane <ref>] <keys>", Panes, "Write keys straight to the focused pane (or --pane)", ["send-keys '<C-c>'", "send-keys --pane atlas/01JD7 '<C-c>'"], [arg!("--pane", Ref, opt), arg!("keys", String, rest)]),
    spec!("send-prefix", "send-prefix", Panes, "Send the prefix key to the pane", ["send-prefix"], []),
    spec!("worktree new", "worktree new [--branch b] [--base ref] [--prompt]", Git, "Create a git worktree", ["worktree new --prompt", "worktree new --branch fix --base main"], [arg!("--branch", String, opt), arg!("--base", String, opt), arg!("--prompt", switch)]),
    spec!("git", "git stage|unstage|discard hunk|file · git stage|unstage all · git commit --prompt|--message m", Git, "Git actions on the focused worktree / Changes tab", ["git stage hunk", "git unstage file", "git discard hunk", "git stage all", "git unstage all", "git commit --prompt"], [arg!("op", ["stage", "unstage", "discard", "commit"]), arg!("unit", ["hunk", "file", "all"], opt), arg!("--prompt", switch), arg!("--message", String, opt)]),
    spec!("nvim open", "nvim open [hunk|file] [--keep-focus]", Git, "Open the selection in nvim", ["nvim open", "nvim open hunk"], [arg!("unit", ["hunk", "file"], opt), arg!("--keep-focus", switch)]),
    spec!("palette", "palette · palette close|accept [<n>]|move <±n>", Other, "Open the command palette; its keys (mode palette)", ["palette"], [arg!("op", ["close", "accept", "move"], opt), arg!("n", Int, opt)]),
    spec!("picker", "picker close|accept [<n>]|move <±n>|host <name>|all", Other, "The open resource picker (mode picker)", ["picker close", "picker accept", "picker move +1", "picker host forge", "picker all"], [arg!("op", ["close", "accept", "move", "host", "all"]), arg!("arg", String, opt)], hidden),
    spec!("connect", "connect submit <text>|cancel|remember on|off", Other, "The connect sheet: answer its prompt, cancel, remember the password (mode sheet)", ["connect cancel", "connect remember on"], [arg!("op", ["submit", "cancel", "remember"]), arg!("arg", String, opt)], hidden),
    spec!("toast", "toast dismiss <id>", Other, "Dismiss a notification toast", ["toast dismiss 1"], [arg!("op", ["dismiss"]), arg!("id", Int)], hidden),
    spec!("host", "host reconnect <name>|--all", Other, "Retry offline machines now", ["host reconnect forge", "host reconnect --all"], [arg!("op", ["reconnect"]), arg!("name", String)], hidden),
    spec!("panel toggle", "panel toggle <name>", Other, "Show or hide a panel", ["panel toggle sidebar", "panel toggle git"], [arg!("name", ["sidebar", "inspector", "git"])]),
    spec!("sidebar footer", "sidebar footer agents|hosts|toggle", Other, "The sidebar footer's tab: every agent session, or the machines", ["sidebar footer agents", "sidebar footer hosts", "sidebar footer toggle"], [arg!("tab", ["agents", "hosts", "toggle"])]),
    spec!("mode", "mode <name>", Modes, "Switch key mode", ["mode resize", "mode main"], [arg!("name", String)]),
    spec!("reload-config", "reload-config", Other, "Reload config.toml", ["reload-config"], []),
    spec!("install-cli", "install-cli", Other, "Install the mmux command-line tool in ~/.local/bin", ["install-cli"], []),
    spec!("exec-and-forget", "exec-and-forget <sh>", Other, "Run a shell command on the Mac", ["exec-and-forget open ."], [arg!("sh", String, rest)]),
    spec!("notify", "notify [--system] <text>", Other, "Show a notification (--system: always the system one)", ["notify done", "notify --system done"], [arg!("--system", switch), arg!("text", String, rest)]),
    spec!("say", "say <text> · say --ttl <ms> <text> · say --clear", Other, "Show one line in the status bar", ["say hello", "say --ttl 6000 hello", "say --clear"], [arg!("--ttl", Int, opt), arg!("--clear", switch), arg!("text", String, optrest)]),
    spec!("plugin", "plugin <id>.<cmd> [args] · plugin action <n> [--values <json>] · plugin reload", Other, "Run a plugin command; the active plugin view's actions", ["plugin todo.add milk"], [arg!("command", String), arg!("args", String, optrest), arg!("--values", String, opt)]),
    spec!("inspector", "inspector toggle|picker|next|prev|pin|close|follow · inspector tab <n> · inspector open <kind> <host>:<uri> · inspector select hunk:<id>|file:<path>|next|prev · inspector layout unified|split|toggle", Inspector, "Inspector tabs and the Changes diff", ["inspector toggle", "inspector picker", "inspector next", "inspector prev", "inspector pin", "inspector close", "inspector follow", "inspector open page forge:~/src/mmux/docs/design.html", "inspector select next", "inspector select file:src/main.rs", "inspector layout split"], [arg!("op", ["toggle", "picker", "next", "prev", "pin", "close", "follow", "tab", "open", "select", "layout"]), arg!("kind", String, opt), arg!("target", Ref, opt)]),
    spec!("relay", "relay open|config · relay kill-bridge <id>", Inspector, "The relay: its inspector tab, bridges and relay.toml", ["relay open", "relay config"], [arg!("op", ["open", "config", "kill-bridge"]), arg!("id", String, opt)]),
    spec!("agents", "agents open|next · agents alerts on|off|toggle · agents focus <key> · agents filter <state> · agents attach <session> [--workspace W] [--background] [--split <dir>] · agents select +n|-n|<key> · agents enter [<key>]", Inspector, "Coding agents on every machine: the Agents tab, the next that needs you, notifications, showing a managed session's pane, the sidebar's Agents list", ["agents open", "agents next", "agents alerts on", "agents alerts off", "agents alerts toggle", "agents select +1", "agents enter"], [arg!("op", ["open", "next", "alerts", "release", "tag", "untag", "tagfilter", "focus", "filter", "attach", "select", "enter"]), arg!("arg", String, optrest)]), // GH #28: + select/enter
    spec!("apps", "apps open · apps restart [<app>[/<role>@<node>]] · apps rollback|rm <app> · apps logs [<app>[/<role>@<node>]] · apps panel [<app>[/<panel>]] · apps consent approve|cancel|toggle <node>:<grant> · apps select +n|-n|<target> · apps toggle <app> · apps enter · apps ask rm|rollback [<app>] · apps cancel · apps back", Inspector, "Fleet apps: the Apps tab (select, expand, inline confirm), restart, roll back, remove, instance logs, panels, the consent sheet", ["apps open", "apps select +1"], [arg!("op", ["open", "restart", "rollback", "rm", "logs", "panel", "consent", "select", "toggle", "enter", "ask", "cancel", "back"]), arg!("target", String, optrest)]), // f43: + tab ops
    spec!("paste", "paste image · paste clipboard-bridge on|off", Panes, "Paste the clipboard's image or files into the pane, on its machine; the xclip/wl-paste bridge", ["paste image", "paste clipboard-bridge on", "paste clipboard-bridge off"], [arg!("op", ["image", "clipboard-bridge"]), arg!("on", ["on", "off"], opt)]),
    spec!("press", "press <keys>", Other, "Press keys in mmux as if typed (`<C-s>h`): runs their binding", ["press '<C-s>h'"], [arg!("keys", String, rest)], hidden),
    spec!("copy", "copy <text>", Other, "Put text on the Mac clipboard", ["copy hello"], [arg!("text", String, rest)], hidden),
    spec!("open", "open <path|url> [--pane <ref>] · open app:<app>/<panel> [--split right|down|left|up]", Other, "Open a path or URL from a pane on its machine (= ⌘-click); an app panel opens as a web pane", ["open README.md", "open https://example.com --pane atlas/01JD7"], [arg!("target", String), arg!("--pane", Ref, opt), arg!("--split", ["right", "down", "left", "up"], opt)], hidden),
    spec!("web-pane", "web-pane open app:<app>/<panel> [--split right|down|left|up] · web-pane tile [right|down|left|up] · web-pane dock · web-pane reload", Layout, "Open a panel beside the focused pane, reload it, or move it between the layout and inspector (tile/dock)", ["web-pane tile", "web-pane dock", "web-pane reload", "web-pane open app:beads-fleet/board --split right"], [arg!("op", ["open", "tile", "dock", "reload"]), arg!("target", String, opt), arg!("--split", ["right", "down", "left", "up"], opt)]),
    spec!("open-url", "open-url <https-url>", Other, "Open an https link in the Mac's browser (apps: with the ui.commands grant)", ["open-url https://github.com/owner/repo/pull/1"], [arg!("url", String)], hidden), // f63: in the registry; no palette row (it would open the example)
    spec!("js", "js '<snippet>'", Other, "Run a JS snippet with the mmux SDK (docs/js.md; [js] budget_ms)", ["js 'await mmux.commands.run(\"split right\")'"], [arg!("snippet", String)], hidden), // f64
    spec!("js-file", "js-file <path>", Other, "Run a JS file under the config dir with the mmux SDK (docs/js.md)", ["js-file js/layout.js"], [arg!("path", String)], hidden), // f64
    spec!("js-cancel", "js-cancel", Other, "Cancel the running JS snippet (Esc while one runs)", ["js-cancel"], []), // f64
    spec!("js-answer", "js-answer <op> <text>", Other, "Answer a JS snippet's mmux.prompt (the palette runs it)", ["js-answer 1 main"], [arg!("op", Int), arg!("text", String, rest)], hidden), // f64
    spec!("hooks", "hooks run <name> · hooks press cancel|retry|skip|done|<button> · hooks show <name>", Other, "Lifecycle hooks ([[hook]], docs/hooks.md): run one now; the hook sheet's buttons", ["hooks run security-key"], [arg!("op", ["run", "press", "show"]), arg!("name", String)]),
    spec!("pair-phone", "pair-phone · pair-phone toggle <host> · pair-phone label [text] · pair-phone regenerate · pair-phone close", Other, "Pair a phone: a QR code the mmux phone app scans (one-time tokens from the checked machines, 10 min; docs/mobile.md)", ["pair-phone"], [arg!("op", ["toggle", "label", "regenerate", "close"], opt), arg!("arg", String, optrest)]),
    spec!("about", "about", Other, "Show the About panel", ["about"], [], hidden),
    spec!("quit", "quit", Other, "Quit mmux", ["quit"], [], hidden),
    spec!("run", "<source>.<name> [args]", Other, "A command an app, plugin or the user registered (`mmux commands --source …`)", ["gh-prs.refresh"], [arg!("name", String), arg!("args", String, optrest)], hidden),
    spec!("repeat", "repeat", Other, "Repeat the last command", ["repeat"], []),
    spec!("talk", "talk [text]", Other, "Send a message to a connected assistant", ["talk"], [arg!("text", String, optrest)]),
    spec!("cancel", "cancel", Other, "Close popovers / take back control", ["cancel"], []),
    spec!("herdr", "herdr layout <name>|off · herdr theme <name> · herdr enable|disable|toggle <skin> · herdr reload", Other, "herdr-app layouts, themes and mods (layout off = mmux's own UI); skins on/off (a skin = an installed bundle)", ["herdr layout pixel-hq", "herdr layout off", "herdr theme graphite", "herdr disable pixel-hq", "herdr enable pixel-hq", "herdr reload"], [arg!("op", ["layout", "theme", "reload", "enable", "disable", "toggle", "skins"]), arg!("name", String, opt)]),
];

pub fn registry() -> &'static [BuiltinSpec] {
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
    // GH #29: sessions by sidebar row, the session switcher, the last session, pane hints
    alias!("select_session", "session select {}", arg),
    alias!("switch_session", "session switch"),
    alias!("last_session", "session back-and-forth"),
    alias!("focus_pane_hints", "focus pane hints"),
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
