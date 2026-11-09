//! Lifecycle hooks (docs/hooks.md): `[[hook]]` in config.toml, the events that fire them, and the
//! hook sheet the app draws. Pure: the I/O side (processes, the JS engine, the connect gate, the
//! queue) is mmux-ffi `hooks.rs`.
//!
//! ```toml
//! [[hook]]
//! name       = "security-key"          # optional (default: the title as a slug, else <event>-<n>)
//! on         = "resume"                # startup | resume | wake | unlock | host-connect | host-disconnect (or a list)
//! idle_after = "2h"                    # resume / wake / unlock: only after you were away this long
//! when       = "host =~ /stripe/"      # optional when-expression (`host`, `event`, `away` + the `wait` fields)
//! title      = "Touch your security key"
//! message    = "Tap the key when it blinks"
//! run        = "ssh-add -K"            # login shell ($SHELL -lc), cwd $HOME; or js = "…" / js_file = "hooks/x.js"
//! ui         = "sheet"                 # sheet | toast | none
//! dismiss    = "on-success"            # on-success | on-exit | manual
//! timeout    = "90s"
//! blocks     = "connect"               # automatic connects (and this host's connect) wait for it
//! then       = ["say key ready"]       # mmux commands after success
//! on_fail    = ["say key not unlocked"]
//! ```
//!
//! Events and who raises them:
//!
//! ```text
//! startup          app launch, after the config loaded (before the launch connects when blocks = "connect")
//! wake / unlock    Swift: NSWorkspace didWake / com.apple.screenIsUnlocked → `system wake <slept s>` / `system unlock <locked s>`
//! resume           [`Presence`]: wake (screen not locked) | unlock | `system active <idle s>` (HID idle stretch ended)
//!                  with away ≥ idle_after; ONE return fires a hook once (see [`Presence::due`])
//! host-connect     a host became connected; with blocks = "connect": before the host's connect (pre-connect gate)
//! host-disconnect  a connected host dropped
//! ```

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use toml_edit::{Item, TableLike};

use crate::config::{Diagnostic, Loc, SourceMap, Spanned};

/// Default `timeout` (seconds).
pub const DEFAULT_TIMEOUT_S: u64 = 120;
/// Longest `timeout` (seconds).
pub const MAX_TIMEOUT_S: u64 = 3600;
/// Default `idle_after` of a `resume` hook (seconds).
pub const DEFAULT_RESUME_IDLE_S: u64 = 3600;
/// Lines of output the sheet keeps (the view shows the last [`SHEET_LINES`]).
pub const KEEP_LINES: usize = 200;
/// Output lines the sheet shows.
pub const SHEET_LINES: usize = 8;
/// One output line is cut at this many chars.
pub const LINE_MAX: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookEvent {
    Startup,
    Resume,
    Wake,
    Unlock,
    HostConnect,
    HostDisconnect,
}

impl HookEvent {
    pub const ALL: [HookEvent; 6] = [HookEvent::Startup, HookEvent::Resume, HookEvent::Wake, HookEvent::Unlock, HookEvent::HostConnect, HookEvent::HostDisconnect];

    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::Startup => "startup",
            HookEvent::Resume => "resume",
            HookEvent::Wake => "wake",
            HookEvent::Unlock => "unlock",
            HookEvent::HostConnect => "host-connect",
            HookEvent::HostDisconnect => "host-disconnect",
        }
    }

    pub fn parse(s: &str) -> Option<HookEvent> {
        HookEvent::ALL.into_iter().find(|e| e.as_str() == s)
    }

    /// Events where `idle_after` means something (how long you were away).
    pub fn has_away(self) -> bool {
        matches!(self, HookEvent::Resume | HookEvent::Wake | HookEvent::Unlock)
    }

    /// Per-host events (`host` is set in `when`).
    pub fn is_host(self) -> bool {
        matches!(self, HookEvent::HostConnect | HookEvent::HostDisconnect)
    }
}

impl std::fmt::Display for HookEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookUi {
    /// The hook sheet: title, message, live output, Cancel / Retry / Skip.
    #[default]
    Sheet,
    /// A progress toast (its Show button opens the sheet with the output).
    Toast,
    /// Nothing while it runs; a failure still posts an error toast.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dismiss {
    /// The sheet closes when the hook succeeds; a failure keeps it open (Retry / Skip).
    #[default]
    OnSuccess,
    /// The sheet closes when the hook ends, whatever the result (a failure toasts).
    OnExit,
    /// The sheet stays until you press Done (or Retry / Skip after a failure).
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Blocks {
    #[default]
    Nothing,
    /// Automatic host connects wait until the hook finished (success, skip, cancel or failure).
    Connect,
}

/// What a hook runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum HookAction {
    /// `run = "<sh>"`: the login shell (`$SHELL -lc`), cwd `$HOME`.
    Run(String),
    /// `js = "<snippet>"`: the key bindings' JS engine (same budget).
    Js(String),
    /// `js_file = "<path under the config dir>"`.
    JsFile(String),
    /// Only `then` (the old `[hooks]` lists are this).
    Commands,
}

impl HookAction {
    pub fn kind(&self) -> &'static str {
        match self {
            HookAction::Run(_) => "run",
            HookAction::Js(_) => "js",
            HookAction::JsFile(_) => "js_file",
            HookAction::Commands => "then",
        }
    }
}

/// One `[[hook]]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    pub name: String,
    pub on: Vec<HookEvent>,
    /// Seconds away before a resume / wake / unlock hook fires (None: resume = 1 h, others = 0).
    pub idle_after: Option<u64>,
    pub when: Option<Spanned>,
    pub title: String,
    pub message: String,
    pub action: HookAction,
    pub ui: HookUi,
    pub dismiss: Dismiss,
    /// Seconds; 0 = none.
    pub timeout: u64,
    pub blocks: Blocks,
    pub then: Vec<Spanned>,
    pub on_fail: Vec<Spanned>,
    pub loc: Loc,
}

impl HookSpec {
    /// `idle_after` in effect for `ev` (seconds).
    pub fn away_needed(&self, ev: HookEvent) -> u64 {
        match (self.idle_after, ev) {
            (Some(s), _) => s,
            (None, HookEvent::Resume) => DEFAULT_RESUME_IDLE_S,
            (None, _) => 0,
        }
    }

    /// Title for the sheet / toasts (the name when there is none).
    pub fn display_title(&self) -> String {
        if self.title.is_empty() {
            format!("Hook {}", self.name)
        } else {
            self.title.clone()
        }
    }

    /// The pre-connect form: `on = "host-connect"` + `blocks = "connect"`.
    pub fn pre_connect(&self) -> bool {
        self.blocks == Blocks::Connect && self.on.contains(&HookEvent::HostConnect)
    }
}

type Span = Option<Range<usize>>;

/// `"90"`, `"90s"`, `"2h"`, `"1h30m"`, or an integer (seconds).
fn secs(it: &Item) -> Option<u64> {
    if let Some(i) = it.as_integer() {
        return u64::try_from(i).ok();
    }
    crate::config::parse_secs(it.as_str()?)
}

/// `foo bar!` → `foo-bar`.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(40).collect::<String>().trim_end_matches('-').to_string()
}

/// A valid hook name: `[a-z0-9_-]+`.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Parse `[[hook]]` (`item` = the array of tables). Bad values are errors (the hook is dropped),
/// unknown keys warnings.
pub fn parse(item: &Item, sm: &SourceMap) -> (Vec<HookSpec>, Vec<Diagnostic>) {
    let mut out: Vec<HookSpec> = Vec::new();
    let mut diags = vec![];
    let at = |span: &Span| sm.loc(span.as_ref().map(|s| s.start).unwrap_or(0));
    let str_at = |span: &Span| sm.loc(span.as_ref().map(|s| s.start + 1).unwrap_or(0));
    let Some(aot) = item.as_array_of_tables() else {
        diags.push(Diagnostic::error(at(&item.span()), "hook must be an array of tables: write [[hook]]"));
        return (out, diags);
    };
    for (n, tb) in aot.iter().enumerate() {
        let t: &dyn TableLike = tb;
        let loc = at(&tb.span());
        let start = diags.len();
        let mut name: Option<(String, Span)> = None;
        let mut on: Vec<HookEvent> = vec![];
        let mut on_span: Span = None;
        let mut idle_after = None;
        let mut idle_span: Span = None;
        let mut when = None;
        let (mut title, mut message) = (String::new(), String::new());
        let mut actions: Vec<(HookAction, Span)> = vec![];
        let mut ui: Option<HookUi> = None;
        let mut dismiss = Dismiss::default();
        let mut timeout = DEFAULT_TIMEOUT_S;
        let mut blocks = Blocks::default();
        let mut blocks_span: Span = None;
        let mut then = vec![];
        let mut on_fail = vec![];
        for (k, it) in t.iter() {
            let ks: Span = t.get_key_value(k).and_then(|(key, _)| key.span());
            let vs: Span = it.span().or_else(|| ks.clone());
            let s = |diags: &mut Vec<Diagnostic>| match it.as_str() {
                Some(v) => Some(v.to_string()),
                None => {
                    diags.push(Diagnostic::error(at(&vs), format!("hook.{k} must be a string")));
                    None
                }
            };
            let list = |diags: &mut Vec<Diagnostic>| -> Option<Vec<Spanned>> {
                if let Some(v) = it.as_str() {
                    return Some(vec![Spanned { value: v.into(), loc: str_at(&vs) }]);
                }
                let Some(a) = it.as_array() else {
                    diags.push(Diagnostic::error(at(&vs), format!("hook.{k} must be a string or an array of strings")));
                    return None;
                };
                let mut v = vec![];
                for x in a.iter() {
                    match x.as_str() {
                        Some(c) => v.push(Spanned { value: c.into(), loc: str_at(&x.span()) }),
                        None => {
                            diags.push(Diagnostic::error(at(&x.span()), format!("hook.{k}: every element must be a string")));
                            return None;
                        }
                    }
                }
                Some(v)
            };
            match k {
                "name" => {
                    if let Some(v) = s(&mut diags) {
                        if !valid_name(&v) {
                            diags.push(Diagnostic::error(str_at(&vs), format!("hook name `{v}`: use a-z, 0-9, - and _")));
                        }
                        name = Some((v, vs.clone()));
                    }
                }
                "on" => {
                    on_span = vs.clone();
                    if let Some(l) = list(&mut diags) {
                        for e in l {
                            match HookEvent::parse(&e.value) {
                                Some(ev) if !on.contains(&ev) => on.push(ev),
                                Some(_) => {}
                                None => diags.push(Diagnostic::error(
                                    e.loc,
                                    format!("unknown hook event `{}` (startup | resume | wake | unlock | host-connect | host-disconnect)", e.value),
                                )),
                            }
                        }
                    }
                }
                "idle_after" => {
                    idle_span = vs.clone();
                    match secs(it) {
                        Some(v) => idle_after = Some(v),
                        None => diags.push(Diagnostic::error(at(&vs), "hook.idle_after: a duration (\"30m\", \"2h\", or seconds)")),
                    }
                }
                "when" => {
                    if let Some(v) = s(&mut diags) {
                        let sp = Spanned { value: v, loc: str_at(&vs) };
                        if let Err(e) = crate::expr::compile(&sp.value, &crate::expr::Schema::hook()) {
                            let mut l = sp.loc.clone();
                            l.col += e.offset;
                            diags.push(Diagnostic::error(l, format!("hook.when: {}", e.message)));
                        }
                        when = Some(sp);
                    }
                }
                "title" => title = s(&mut diags).unwrap_or_default(),
                "message" => message = s(&mut diags).unwrap_or_default(),
                "run" => {
                    if let Some(v) = s(&mut diags) {
                        if v.trim().is_empty() {
                            diags.push(Diagnostic::error(at(&vs), "hook.run is empty"));
                        }
                        actions.push((HookAction::Run(v), vs.clone()));
                    }
                }
                "js" => {
                    if let Some(v) = s(&mut diags) {
                        actions.push((HookAction::Js(v), vs.clone()));
                    }
                }
                "js_file" => {
                    if let Some(v) = s(&mut diags) {
                        if v.starts_with('/') || v.split('/').any(|p| p == "..") {
                            diags.push(Diagnostic::error(str_at(&vs), "hook.js_file: a path under the config dir (not absolute, no `..`)"));
                        }
                        actions.push((HookAction::JsFile(v), vs.clone()));
                    }
                }
                "ui" => match it.as_str() {
                    Some("sheet") => ui = Some(HookUi::Sheet),
                    Some("toast") => ui = Some(HookUi::Toast),
                    Some("none") => ui = Some(HookUi::None),
                    _ => diags.push(Diagnostic::error(at(&vs), "hook.ui: sheet | toast | none")),
                },
                "dismiss" => match it.as_str() {
                    Some("on-success") => dismiss = Dismiss::OnSuccess,
                    Some("on-exit") => dismiss = Dismiss::OnExit,
                    Some("manual") => dismiss = Dismiss::Manual,
                    _ => diags.push(Diagnostic::error(at(&vs), "hook.dismiss: on-success | on-exit | manual")),
                },
                "timeout" => match secs(it) {
                    Some(v) if v <= MAX_TIMEOUT_S => timeout = v,
                    Some(_) => diags.push(Diagnostic::error(at(&vs), format!("hook.timeout: at most {} (1h); 0 = none", MAX_TIMEOUT_S))),
                    None => diags.push(Diagnostic::error(at(&vs), "hook.timeout: a duration (\"90s\", \"2m\", or seconds; 0 = none)")),
                },
                "blocks" => {
                    blocks_span = vs.clone();
                    match it.as_str() {
                        Some("connect") => blocks = Blocks::Connect,
                        Some("none") | Some("") => blocks = Blocks::Nothing,
                        _ => diags.push(Diagnostic::error(at(&vs), "hook.blocks: \"connect\" (or \"none\")")),
                    }
                }
                "then" => then = list(&mut diags).unwrap_or_default(),
                "on_fail" => on_fail = list(&mut diags).unwrap_or_default(),
                other => diags.push(Diagnostic::warning(at(&ks), format!("unknown key `hook.{other}`"))),
            }
        }
        // commands are checked like the old [hooks] lists: parse errors here, not at fire time
        for c in then.iter().chain(on_fail.iter()) {
            if let Err(e) = crate::command::parse_chain(&c.value) {
                diags.push(Diagnostic::error(c.loc.clone(), format!("hook command `{}`: {}", c.value, e.message)));
            }
        }
        if on.is_empty() && !diags[start..].iter().any(|d| d.is_error() && d.message.starts_with("unknown hook event")) {
            diags.push(Diagnostic::error(if on_span.is_some() { at(&on_span) } else { loc.clone() }, "hook needs `on` (startup | resume | wake | unlock | host-connect | host-disconnect)"));
        }
        if actions.len() > 1 {
            diags.push(Diagnostic::error(at(&actions[1].1), "hook: run, js and js_file are mutually exclusive (pick one)"));
        }
        let action = actions.into_iter().next().map(|(a, _)| a).unwrap_or(HookAction::Commands);
        if action == HookAction::Commands && then.is_empty() {
            diags.push(Diagnostic::error(loc.clone(), "hook does nothing: give it run, js, js_file or then"));
        }
        if idle_after.is_some() && !on.iter().any(|e| e.has_away()) && !on.is_empty() {
            diags.push(Diagnostic::warning(at(&idle_span), "hook.idle_after only applies to resume, wake and unlock"));
        }
        if blocks == Blocks::Connect && on.iter().all(|e| *e == HookEvent::HostDisconnect) && !on.is_empty() {
            diags.push(Diagnostic::error(at(&blocks_span), "hook.blocks = \"connect\" can't apply to host-disconnect"));
        }
        let name = match name {
            Some((n, _)) => n,
            None => {
                let s = slug(&title);
                if s.is_empty() || !valid_name(&s) {
                    format!("{}-{}", on.first().map(|e| e.as_str()).unwrap_or("hook"), n + 1)
                } else {
                    s
                }
            }
        };
        if let Some(prev) = out.iter().find(|h| h.name == name) {
            diags.push(Diagnostic::error(loc.clone(), format!("duplicate hook name `{name}` (give one a `name`)")).with_related(prev.loc.clone(), "first defined here"));
        }
        let ui = ui.unwrap_or(match action {
            HookAction::Run(_) => HookUi::Sheet,
            _ => HookUi::None,
        });
        if diags[start..].iter().any(|d| d.is_error()) {
            continue;
        }
        out.push(HookSpec { name, on, idle_after, when, title, message, action, ui, dismiss, timeout, blocks, then, on_fail, loc });
    }
    (out, diags)
}

// ================================================================== presence (resume detection)

/// What the Mac reported (Swift SystemWatch → `system …`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `system wake [<slept s>]`.
    Wake { slept_ms: u64 },
    /// `system lock`: the screen locked.
    Lock,
    /// `system unlock [<locked s>]`.
    Unlock { locked_ms: u64 },
    /// `system active <idle s>`: input after an idle stretch this long (HID idle time).
    Active { idle_ms: u64 },
}

impl Signal {
    /// `wake 3600` / `unlock` / `lock` / `active 7200` (seconds) → signal. None: not a presence word.
    pub fn parse(event: &str) -> Option<Signal> {
        let mut w = event.split_whitespace();
        let kind = w.next()?;
        let n: u64 = match w.next() {
            Some(x) => (x.parse::<f64>().ok()?.max(0.0) * 1000.0) as u64,
            None => 0,
        };
        Some(match kind {
            "wake" => Signal::Wake { slept_ms: n },
            "lock" => Signal::Lock,
            "unlock" => Signal::Unlock { locked_ms: n },
            "active" => Signal::Active { idle_ms: n },
            _ => return None,
        })
    }
}

/// An event a signal raised, with how long the user was away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raised {
    pub event: HookEvent,
    pub away_ms: u64,
}

/// Turns the Mac's signals into hook events, and picks which hooks fire (fake clock: `now_ms`).
///
/// One return from the desk can arrive as several signals (wake, then unlock, then the first key
/// press). A hook that already fired *after the away period began* (`now - away`) is not fired
/// again for the same return: no time window to tune, and leaving again starts a new period.
#[derive(Debug, Clone, Default)]
pub struct Presence {
    pub locked: bool,
    /// Wake while locked: the sleep length, for the unlock that follows.
    pending_away_ms: u64,
    /// Hook name → when it last fired (resume).
    pub last_fire: BTreeMap<String, u64>,
}

impl Presence {
    /// Events this signal raises.
    pub fn observe(&mut self, sig: Signal) -> Vec<Raised> {
        match sig {
            Signal::Wake { slept_ms } => {
                let mut v = vec![Raised { event: HookEvent::Wake, away_ms: slept_ms }];
                if self.locked {
                    // the user isn't back until they unlock
                    self.pending_away_ms = self.pending_away_ms.max(slept_ms);
                } else {
                    v.push(Raised { event: HookEvent::Resume, away_ms: slept_ms });
                }
                v
            }
            Signal::Lock => {
                self.locked = true;
                vec![]
            }
            Signal::Unlock { locked_ms } => {
                self.locked = false;
                let away = locked_ms.max(std::mem::take(&mut self.pending_away_ms));
                vec![Raised { event: HookEvent::Unlock, away_ms: locked_ms }, Raised { event: HookEvent::Resume, away_ms: away }]
            }
            Signal::Active { idle_ms } if !self.locked => vec![Raised { event: HookEvent::Resume, away_ms: idle_ms }],
            Signal::Active { .. } => vec![],
        }
    }

    /// The hooks `r` fires, in config order (`when` is checked later, by the runner). Records resume fires.
    pub fn due(&mut self, hooks: &[HookSpec], r: Raised, now_ms: u64) -> Vec<String> {
        let mut out = vec![];
        for h in hooks.iter().filter(|h| h.on.contains(&r.event)) {
            if r.away_ms < h.away_needed(r.event).saturating_mul(1000) {
                continue;
            }
            if r.event == HookEvent::Resume {
                let began = now_ms.saturating_sub(r.away_ms);
                if self.last_fire.get(&h.name).is_some_and(|t| *t > began) {
                    continue; // the same return already fired it
                }
                self.last_fire.insert(h.name.clone(), now_ms);
            }
            out.push(h.name.clone());
        }
        out
    }
}

// ================================================================== the sheet (view)

/// One button of the hook sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetButton {
    /// Element id `sheet.hook.button:<key>`.
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

impl SheetButton {
    pub fn new(key: &str, label: &str, primary: bool) -> Self {
        SheetButton { id: format!("sheet.hook.button:{key}"), label: label.into(), primary }
    }
    /// `sheet.hook.button:retry` → `retry`.
    pub fn key(&self) -> &str {
        self.id.strip_prefix("sheet.hook.button:").unwrap_or(&self.id)
    }
}

/// The hook sheet as Swift draws it (`ViewModel.hook`). Only the front sheet is shown; `queued`
/// more wait behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookSheetView {
    /// `sheet.hook`.
    pub id: String,
    /// The hook's name (a JS sheet: `js`).
    pub hook: String,
    pub title: String,
    #[serde(default)]
    pub message: String,
    /// running | ok | failed | cancelled
    pub state: String,
    /// One line under the output (`Running ssh-add -K`, `Exited with status 1`).
    #[serde(default)]
    pub status: String,
    /// The last [`SHEET_LINES`] lines of output.
    #[serde(default)]
    pub output: Vec<String>,
    pub buttons: Vec<SheetButton>,
    /// More sheets waiting behind this one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queued: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Output text → clean lines: ANSI escapes and control characters out, `\r` rewrites the line,
/// each line cut at [`LINE_MAX`] chars.
#[derive(Debug, Clone, Default)]
pub struct OutputTail {
    pub lines: std::collections::VecDeque<String>,
    partial: String,
    esc: u8,
    /// A `\r` waits for the next char (`\r\n` = newline, else the line restarts).
    cr: bool,
}

impl OutputTail {
    pub fn push(&mut self, text: &str) {
        for c in text.chars() {
            if std::mem::take(&mut self.cr) && c != '\n' {
                self.partial.clear();
            }
            match (self.esc, c) {
                (1, '[') => self.esc = 2,
                (1, _) => self.esc = 0,
                (2, c) if ('@'..='~').contains(&c) => self.esc = 0,
                (2, _) => {}
                (_, '\u{1b}') => self.esc = 1,
                (_, '\n') => {
                    let l = std::mem::take(&mut self.partial);
                    self.lines.push_back(l);
                    while self.lines.len() > KEEP_LINES {
                        self.lines.pop_front();
                    }
                }
                (_, '\r') => self.cr = true,
                (_, '\t') => self.partial.push_str("  "),
                (_, c) if c.is_control() => {}
                (_, c) => {
                    if self.partial.chars().count() < LINE_MAX {
                        self.partial.push(c);
                    }
                }
            }
        }
    }

    /// The last `n` lines (the unfinished one included when it has text).
    pub fn tail(&self, n: usize) -> Vec<String> {
        let mut all: Vec<String> = self.lines.iter().cloned().collect();
        if !self.partial.is_empty() {
            all.push(self.partial.clone());
        }
        while all.last().is_some_and(|l| l.trim().is_empty()) {
            all.pop();
        }
        let skip = all.len().saturating_sub(n);
        all.split_off(skip)
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.partial.clear();
        self.esc = 0;
        self.cr = false;
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookResult {
    Ok,
    Failed,
    Timeout,
    Cancelled,
    /// Skipped after a failure (Skip on the sheet), or `when` was false.
    Skipped,
}

impl HookResult {
    pub fn as_str(self) -> &'static str {
        match self {
            HookResult::Ok => "ok",
            HookResult::Failed => "failed",
            HookResult::Timeout => "timeout",
            HookResult::Cancelled => "cancelled",
            HookResult::Skipped => "skipped",
        }
    }
}

/// One finished run (`mmux hooks log`). Never the output (it may hold secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub hook: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Unix ms.
    pub at_ms: u64,
    pub duration_ms: u64,
    pub result: HookResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default)]
    pub attempts: u32,
}

/// `when` of `h` for this firing (true without one). `host` / `event` / `away` (seconds) come
/// from the event; everything else is the `wait` dialect over the state.
pub fn when_ok(s: &crate::store::AppState, h: &HookSpec, event: HookEvent, host: Option<&str>, away_ms: u64) -> bool {
    let Some(w) = &h.when else { return true };
    let Ok(e) = crate::expr::compile(&w.value, &crate::expr::Schema::hook()) else { return false };
    let mut ext = crate::expr::MapContext::default();
    ext.set("event", crate::expr::Value::Str(event.as_str().into()));
    ext.set("away", crate::expr::Value::Num((away_ms / 1000) as f64));
    ext.set("host", host.map(|h| crate::expr::Value::Str(h.into())).unwrap_or(crate::expr::Value::Null));
    crate::expr::eval_bool(&e, &crate::store::StateCtx { s, ext: Some(&ext) })
}
