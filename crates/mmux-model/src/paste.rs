//! Paste, pure decisions (CONTRACTS §11): the `[paste]` config, shell-quoting
//! the pasted paths, what a paste into a given pane does, and the progress
//! toasts.
//!
//! ```text
//! ⌘V / drop / ctl paste-image ─▶ ffi paste_files (p04) ─▶ decide(target) ─▶ Path | CtrlV | Refuse
//!                                     │ Intent::PasteProgress ─▶ on_progress ─▶ toast `paste:<id>`
//!                                     └ paste_text(paths) ─▶ typed into the pane
//! ```
//!
//! ```toml
//! [paste]
//! enabled = true
//! max_edge = 0              # px; downscale images to this long edge (0 = keep)
//! clipboard_bridge = false  # serve xclip / wl-paste image reads on Linux hosts (§12)
//! agent_ctrl_v = false      # claude on a bridged Linux host: stage the image, send Ctrl+V
//! ```
//!
//! Stubs until p03 fills them (`// stub: p03`).

use serde::{Deserialize, Serialize};
use toml_edit::Item;

use crate::{
    config::{Diagnostic, SourceMap},
    store::AppState,
};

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
}

impl Default for PasteConfig {
    fn default() -> Self { Self { enabled: true, max_edge: 0, clipboard_bridge: false, agent_ctrl_v: false } }
}

/// Parse the `[paste]` item of config.toml (`sm` locates diagnostics).
/// Always returns a usable config: every key that fails keeps its default.
pub fn parse(item: &Item, sm: &SourceMap) -> (PasteConfig, Vec<Diagnostic>) {
    let _ = (item, sm);
    (PasteConfig::default(), vec![]) // stub: p03
}

/// One path as the shell should see it: unchanged when it only has safe
/// characters, else single-quoted.
pub fn quote_path(p: &str) -> String {
    p.to_owned() // stub: p03
}

/// The text typed into the pane: quoted paths joined by spaces, no newline.
pub fn paste_text(paths: &[String]) -> String {
    paths.iter().map(|p| quote_path(p)).collect::<Vec<_>>().join(" ") // stub: p03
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
    /// `[paste]` of the active config.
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

pub fn decide(target: &PasteTarget) -> PasteDecision {
    // stub: p03
    let mode = if target.host_is_local || target.host_has_files {
        PasteMode::Path
    } else {
        PasteMode::Refuse(format!("{}: mmuxd can't receive files · update with `mmux host test {}`", target.host, target.host))
    };
    PasteDecision { mode, warn: None }
}

/// Model-side paste state (progress toasts, the bridge toggle).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteState {
    /// `paste clipboard-bridge on|off` for this run; `None` = the config's.
    pub bridge: Option<bool>,
    // stub: p03 (per paste id: started, shown, done-at for the 2 s linger)
}

impl PasteState {
    /// The clipboard bridge is on (command override, else config).
    pub fn bridge_on(&self, cfg: &PasteConfig) -> bool { self.bridge.unwrap_or(cfg.clipboard_bridge) }
}

/// `Intent::PasteProgress`: one toast per paste id, replaced in place.
pub fn on_progress(s: &mut AppState, id: u64, text: String, pct: Option<u8>, done: bool, error: Option<String>) {
    // stub: p03 (≥ 512 KiB or > 400 ms before showing, gone 2 s after done)
    let _ = (pct, done);
    let key = Some(format!("paste:{id}"));
    match error {
        Some(e) => s.push_toast(e, "error", key),
        None => s.push_toast(text, "info", key),
    };
}

/// `Intent::Tick`: drop finished paste toasts after their linger.
pub fn tick(s: &mut AppState, now_ms: u64) {
    let _ = (s, now_ms); // stub: p03
}
