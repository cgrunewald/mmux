//! Paste, pure decisions (CONTRACTS §11): the `[paste]` config, shell-quoting
//! the pasted paths, what a paste into a given pane does, and the progress
//! toasts.
//!
//! ```text
//! ⌘V / drop / ctl paste-image ─▶ ffi paste_files (p04) ─▶ decide(target) ─▶ Path | CtrlV | Refuse
//!                                     │ begin(id, bytes, now) ─▶ Intent::PasteProgress ─▶ on_progress ─▶ toast key `paste:<id>`
//!                                     └ paste_text(paths) ─▶ typed into the pane
//! ```
//!
//! ```toml
//! [paste]
//! enabled = true
//! max_edge = 0              # px; downscale images to this long edge (0 = keep)
//! clipboard_bridge = false  # serve xclip / wl-paste image reads on Linux hosts (§12)
//! agent_ctrl_v = false      # claude on a bridged Linux host: stage the image, send Ctrl+V
//! ctrl_v_window_ms = 3000   # a Ctrl+V opens the clipboard bridge this long (1..=30000)
//! image_every_ms = 2000     # the bridge serves ≤ 1 image per pane per this long (0..=30000)
//! stall_timeout_ms = 30000  # an upload call unanswered this long fails the paste (100..=600000)
//! ```
//!
//! Progress toast lifecycle (one toast per paste id, key `paste:<id>`):
//!
//! ```text
//! begin / first PasteProgress ─▶ hidden ──(total ≥ 512 KiB, or > 400 ms since start)──▶ shown
//!   shown: every PasteProgress replaces it in place (`Uploading 2 images to atlas · 63%`)
//!   done  ─▶ final text; Tick at done + 2 s removes it      (never shown → nothing, ever)
//!   error ─▶ error-level toast, always shown, normal error ttl
//! ```
//!
//! The model clock is `AppState::now_ms` (moved by `Intent::Tick`). The I/O
//! layer applies a `Tick` before progress it wants timed, and schedules one at
//! [`PasteState::next_deadline`].

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use toml_edit::{Item, TableLike};

use crate::{
    config::{Diagnostic, SourceMap},
    store::AppState,
};

/// Progress toasts show at once for pastes at least this big (bytes, total).
pub const SHOW_BYTES: u64 = 512 * 1024;
/// … else once the paste has run longer than this (ms).
pub const SHOW_AFTER_MS: u64 = 400;
/// A finished paste's toast stays this long (ms).
pub const LINGER_MS: u64 = 2_000;
/// Default `[paste] ctrl_v_window_ms`: a Ctrl+V opens the clipboard bridge this long. // f48
pub const CTRL_V_WINDOW_MS: u64 = 3_000; // f48
/// Default `[paste] image_every_ms`: at most one bridge image per pane per this long. // f48
pub const IMAGE_EVERY_MS: u64 = 2_000; // f48
/// Default `[paste] stall_timeout_ms` (= the connection's call timeout): an upload call // f48
/// unanswered this long fails the paste ("<host> isn't responding"). // f48
pub const STALL_TIMEOUT_MS: u64 = 30_000; // f48

/// `[paste]` in config.toml. (`keep_days` lives in daemon.toml.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteConfig {
    pub enabled: bool,
    /// Downscale images to this long edge, px; 0 = keep.
    pub max_edge: u32,
    /// Serve `xclip` / `wl-paste` image reads (Linux hosts, gated, §12).
    pub clipboard_bridge: bool,
    /// claude on a Linux host with the bridge on: stage the image, send `\x16`.
    pub agent_ctrl_v: bool,
    /// The clipboard bridge's Ctrl+V window, ms ([`CTRL_V_WINDOW_MS`]). // f48
    pub ctrl_v_window_ms: u64, // f48
    /// The clipboard bridge's per-pane image rate limit, ms ([`IMAGE_EVERY_MS`]). // f48
    pub image_every_ms: u64, // f48
    /// An unanswered upload call fails the paste after this long, ms ([`STALL_TIMEOUT_MS`]). // f48
    pub stall_timeout_ms: u64, // f48
}

impl Default for PasteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_edge: 0,
            clipboard_bridge: false,
            agent_ctrl_v: false,
            ctrl_v_window_ms: CTRL_V_WINDOW_MS, // f48
            image_every_ms: IMAGE_EVERY_MS,     // f48
            stall_timeout_ms: STALL_TIMEOUT_MS, // f48
        }
    }
}

type Span = Option<Range<usize>>;

/// Parse the `[paste]` item of config.toml (`sm` locates diagnostics).
/// Always returns a usable config: every key that fails keeps its default.
/// Bad value = error; unknown key = warning; `keep_days` = warning (daemon.toml).
pub fn parse(item: &Item, sm: &SourceMap) -> (PasteConfig, Vec<Diagnostic>) {
    let mut c = PasteConfig::default();
    let mut diags = vec![];
    let at = |span: &Span| sm.loc(span.as_ref().map(|s| s.start).unwrap_or(0));
    let Some(t): Option<&dyn TableLike> = item.as_table_like() else {
        diags.push(Diagnostic::error(at(&item.span()), "[paste] must be a table"));
        return (c, diags);
    };
    for (k, it) in t.iter() {
        let ks: Span = t.get_key_value(k).and_then(|(key, _)| key.span());
        let vs: Span = it.span().or_else(|| ks.clone());
        let flag = |dst: &mut bool, diags: &mut Vec<Diagnostic>| match it.as_bool() {
            Some(b) => *dst = b,
            None => diags.push(Diagnostic::error(at(&vs), format!("paste.{k} must be true or false"))),
        };
        match k {
            "enabled" => flag(&mut c.enabled, &mut diags),
            "clipboard_bridge" => flag(&mut c.clipboard_bridge, &mut diags),
            "agent_ctrl_v" => flag(&mut c.agent_ctrl_v, &mut diags),
            "max_edge" => match it.as_integer().and_then(|i| u32::try_from(i).ok()) {
                Some(n) => c.max_edge = n,
                None => diags.push(Diagnostic::error(at(&vs), "paste.max_edge must be a non-negative integer (px, 0 = keep)")),
            },
            // f48: the bridge / upload timers (tests shorten them; out of range keeps the default)
            "ctrl_v_window_ms" | "image_every_ms" | "stall_timeout_ms" => {
                let (dst, lo, hi) = match k {
                    "ctrl_v_window_ms" => (&mut c.ctrl_v_window_ms, 1, 30_000),
                    "image_every_ms" => (&mut c.image_every_ms, 0, 30_000),
                    _ => (&mut c.stall_timeout_ms, 100, 600_000),
                };
                match it.as_integer().and_then(|i| u64::try_from(i).ok()).filter(|n| (lo..=hi).contains(n)) {
                    Some(n) => *dst = n,
                    None => diags.push(Diagnostic::error(at(&vs), format!("paste.{k} must be an integer from {lo} to {hi} (ms)"))),
                }
            }
            "keep_days" => diags.push(Diagnostic::warning(
                at(&ks),
                "paste.keep_days is ignored here: set in daemon.toml `[paste] keep_days` on each host",
            )),
            _ => diags.push(Diagnostic::warning(at(&ks), format!("unknown key `paste.{k}`"))),
        }
    }
    (c, diags)
}

/// Characters a path keeps unquoted.
fn safe(c: char) -> bool { c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '~' | '+' | '-') }

/// One path as the shell should see it: unchanged when it only has safe
/// characters (`[A-Za-z0-9._/~+-]`), else single-quoted (`'` → `'\''`).
/// A backslash goes outside the quotes as `\\` (`'\\'`): fish reads `\\` and
/// `\'` as escapes even inside single quotes; sh, bash, zsh and fish all read
/// `'a'\\'b'` as `a\b`.
pub fn quote_path(p: &str) -> String {
    if !p.is_empty() && p.chars().all(safe) {
        return p.to_owned();
    }
    let mut q = String::with_capacity(p.len() + 2);
    q.push('\'');
    for c in p.chars() {
        match c {
            '\'' => q.push_str(r"'\''"),
            '\\' => q.push_str(r"'\\'"),
            c => q.push(c),
        }
    }
    q.push('\'');
    q
}

/// Quoted paths joined by spaces, no newline.
pub fn paste_text(paths: &[String]) -> String { paths.iter().map(|p| quote_path(p)).collect::<Vec<_>>().join(" ") }

/// What a path paste types: [`paste_text`] plus one trailing space, so a second paste (or what the
/// user types next) stays a separate word, as Terminal.app and iTerm2 do for a dropped file. Empty
/// for no paths. The space is part of the paste (inside the brackets when the pane asked for them).
/// Text ⌘V and the Ctrl+V-staged clipboard path (`\x16` only) never get it.
pub fn path_input(paths: &[String]) -> String {
    match paths {
        [] => String::new(),
        _ => format!("{} ", paste_text(paths)),
    }
}

/// What the paste goes into.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteTarget {
    /// Host name, for messages (`atlas`).
    pub host: String,
    /// The pane's agent app (`claude`, `codex`), from `AgentsModel`.
    pub agent_app: Option<String>,
    /// The pane's foreground program (`ssh`, `vim`).
    pub foreground: Option<String>,
    pub host_is_local: bool,
    /// The host's daemon has `caps::FILES`.
    pub host_has_files: bool,
    /// `linux`, `macos`, … (`Welcome::os`).
    pub host_os: String,
    /// `[paste]` of the active config, with `clipboard_bridge` already
    /// resolved through [`PasteState::bridge_on`] (the `paste clipboard-bridge` override).
    pub config: PasteConfig,
}

/// What a paste does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    /// Put the files on the pane's machine and type their paths.
    Path,
    /// Stage the image for the clipboard bridge and send `\x16`.
    CtrlV,
    /// Don't paste; error toast with this text.
    Refuse(String),
}

/// [`decide`]'s answer: the mode plus a warning toast (`path is on atlas, the pane runs ssh`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteDecision {
    pub mode: PasteMode,
    pub warn: Option<String>,
}

/// Foreground programs that mean "this pane is on another machine than its host" (§11.2).
pub const NESTED_REMOTE: &[&str] = &["ssh", "mosh", "mosh-client", "et"];

/// Warning for a path paste into codex (§13.7): the public Codex docs
/// (learn.chatgpt.com/docs/image-inputs) list pasting an image and `--image`,
/// not a pasted path.
pub const CODEX_PATH_WARN: &str = "codex may not attach a pasted path as an image · its docs list image paste and `--image` only";

fn base(p: &str) -> &str { p.rsplit('/').next().unwrap_or(p) }

/// What a paste into `target` does (§11 items 2–4).
///
/// 1. `[paste] enabled = false` → Refuse.
/// 2. Remote host without `caps::FILES` → Refuse (`atlas: mmuxd can't receive files · …`).
/// 3. claude + `agent_ctrl_v` + Linux host + bridge on → CtrlV.
/// 4. Else Path. Warn when the foreground is ssh/mosh/et (the path lands on
///    the pane's host, not where the user is) or the agent is codex.
pub fn decide(target: &PasteTarget) -> PasteDecision {
    let cfg = &target.config;
    let host = &target.host;
    if !cfg.enabled {
        return PasteDecision { mode: PasteMode::Refuse("paste is off · [paste] enabled = false".into()), warn: None };
    }
    if !target.host_is_local && !target.host_has_files {
        let msg = format!("{host}: mmuxd can't receive files · update with `mmux host test {host}`");
        return PasteDecision { mode: PasteMode::Refuse(msg), warn: None };
    }
    let fg = target.foreground.as_deref().map(base);
    if let Some(fg) = fg.filter(|f| NESTED_REMOTE.contains(f)) {
        return PasteDecision { mode: PasteMode::Path, warn: Some(format!("path is on {host}, the pane runs {fg}")) };
    }
    let app = target.agent_app.as_deref().map(base);
    if app == Some("claude") && cfg.agent_ctrl_v && cfg.clipboard_bridge && target.host_os == "linux" {
        return PasteDecision { mode: PasteMode::CtrlV, warn: None };
    }
    let warn = (app == Some("codex")).then(|| CODEX_PATH_WARN.to_string());
    PasteDecision { mode: PasteMode::Path, warn }
}

/// One paste's toast bookkeeping.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Upload {
    pub started_ms: u64,
    /// Total bytes (0 = unknown → only the time rule).
    pub total: u64,
    pub shown: bool,
    /// Latest text, kept while hidden so a [`tick`] can show it.
    pub text: String,
    /// Finished at (ok or error): removed from the map at `done + LINGER_MS`.
    pub done_ms: Option<u64>,
    pub failed: bool,
}

/// Model-side paste state (progress toasts, the bridge toggle).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteState {
    /// `paste clipboard-bridge on|off` for this run; `None` = the config's.
    pub bridge: Option<bool>,
    /// Per paste id.
    pub uploads: BTreeMap<u64, Upload>,
}

impl PasteState {
    /// The clipboard bridge is on (command override, else config).
    pub fn bridge_on(&self, cfg: &PasteConfig) -> bool { self.bridge.unwrap_or(cfg.clipboard_bridge) }

    /// When the next [`tick`] has work: a hidden paste reaching 400 ms, or a
    /// finished one's 2 s linger ending.
    pub fn next_deadline(&self) -> Option<u64> {
        self.uploads
            .values()
            .filter_map(|u| match u.done_ms {
                Some(d) => Some(d + LINGER_MS),
                None if !u.shown => Some(u.started_ms + SHOW_AFTER_MS + 1),
                None => None,
            })
            .min()
    }
}

/// The toast key of paste `id`.
pub fn toast_key(id: u64) -> String { format!("paste:{id}") }

/// The element id (§8) for a toast with `key`: `paste:<n>` → `toast.paste:<n>`.
pub fn toast_element_id(key: &str) -> Option<String> { key.strip_prefix("paste:").map(|n| format!("toast.paste:{n}")) }

/// Start of paste `id` (p04, before the first byte): its total size and the
/// real clock. Optional; without it the first progress starts the clock and
/// only the 400 ms rule applies.
pub fn begin(s: &mut AppState, id: u64, total_bytes: u64, now_ms: u64) {
    s.now_ms = s.now_ms.max(now_ms);
    let u = s.paste.uploads.entry(id).or_insert_with(|| Upload { started_ms: now_ms, ..Default::default() });
    u.total = total_bytes;
}

fn visible(u: &Upload, now: u64) -> bool { u.shown || u.total >= SHOW_BYTES || now.saturating_sub(u.started_ms) > SHOW_AFTER_MS }

/// `Intent::PasteProgress`: one toast per paste id, replaced in place.
/// `text` is the base text (`Uploading 2 images to atlas`); `pct` is appended
/// as ` · 63%`.
pub fn on_progress(s: &mut AppState, id: u64, text: String, pct: Option<u8>, done: bool, error: Option<String>) {
    let now = s.now_ms;
    let key = Some(toast_key(id));
    let u = s.paste.uploads.entry(id).or_insert_with(|| Upload { started_ms: now, ..Default::default() });
    if u.done_ms.is_some() {
        return; // late event for a finished paste
    }
    if let Some(e) = error {
        u.done_ms = Some(now);
        u.failed = true;
        u.shown = true;
        s.push_toast(e, "error", key);
        return;
    }
    u.text = match pct {
        Some(p) if !done => format!("{text} · {}%", p.min(100)),
        _ => text,
    };
    let show = visible(u, now);
    if done {
        u.done_ms = Some(now);
    }
    if show {
        u.shown = true;
        let t = u.text.clone();
        s.push_toast(t, "info", key);
    } else if done {
        s.paste.uploads.remove(&id); // fast and small: never shown
    }
}

/// `Intent::Tick`: show hidden pastes that passed 400 ms; drop finished paste
/// toasts after their linger (error toasts keep their normal ttl).
pub fn tick(s: &mut AppState, now_ms: u64) {
    let mut show = vec![];
    let mut gone = vec![];
    for (id, u) in s.paste.uploads.iter_mut() {
        match u.done_ms {
            Some(d) if now_ms >= d + LINGER_MS => gone.push((*id, u.failed)),
            None if !u.shown && !u.text.is_empty() && visible(u, now_ms) => {
                u.shown = true;
                show.push((*id, u.text.clone()));
            }
            _ => {}
        }
    }
    for (id, text) in show {
        s.push_toast(text, "info", Some(toast_key(id)));
    }
    for (id, failed) in gone {
        s.paste.uploads.remove(&id);
        if !failed {
            let k = toast_key(id);
            s.toasts.retain(|t| t.key.as_deref() != Some(k.as_str()));
        }
    }
}

/// f48: the `[paste]` timers — production defaults unchanged, tests can shorten them.
#[cfg(test)]
mod f48_timer_tests {
    use super::*;

    fn parse_str(text: &str) -> (PasteConfig, Vec<Diagnostic>) {
        let (c, d) = crate::config::parse_config("config.toml", text);
        (c.expect("toml parses").paste, d)
    }

    #[test]
    fn timer_defaults_are_the_old_constants() {
        let c = PasteConfig::default();
        assert_eq!(c.ctrl_v_window_ms, 3_000, "Ctrl+V window (was clip::CTRL_V_WINDOW_MS 3000)");
        assert_eq!(c.image_every_ms, 2_000, "1 image per 2 s (was clip::IMAGE_EVERY_MS 2000)");
        assert_eq!(c.stall_timeout_ms, 30_000, "upload stall = ClientOpts call_timeout 30 s");
        let (c, d) = parse_str("[paste]\nenabled = true\n");
        assert!(d.is_empty());
        assert_eq!((c.ctrl_v_window_ms, c.image_every_ms, c.stall_timeout_ms), (3_000, 2_000, 30_000), "absent keys keep the defaults");
    }

    #[test]
    fn timers_parse_and_out_of_range_keeps_the_default() {
        let (c, d) = parse_str("[paste]\nctrl_v_window_ms = 700\nimage_every_ms = 500\nstall_timeout_ms = 4000\n");
        assert!(d.is_empty(), "{d:?}");
        assert_eq!((c.ctrl_v_window_ms, c.image_every_ms, c.stall_timeout_ms), (700, 500, 4_000));
        let (c, d) = parse_str("[paste]\nctrl_v_window_ms = 0\nimage_every_ms = -1\nstall_timeout_ms = 50\n");
        assert_eq!(d.len(), 3, "{d:?}");
        assert!(d.iter().all(|x| x.to_string().contains("must be an integer from")), "{d:?}");
        assert_eq!((c.ctrl_v_window_ms, c.image_every_ms, c.stall_timeout_ms), (3_000, 2_000, 30_000));
    }
}
