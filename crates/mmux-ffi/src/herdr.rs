#![allow(clippy::missing_safety_doc)] // the safety contract is the C ABI section below
//! herdr in the app (h13): the [`mmux_herdr::EngineHandle`] per core, the mmux → herdr data bridge
//! ([`Bridge`], a [`HerdrData`]), the `herdr layout|theme|reload` commands, skins on/off (`herdr
//! enable|disable|toggle <skin>`, `herdr skins`: [`on_skins`]), and the C ABI the Swift canvas (h14) draws from.
//!
//! Data mapping (CONTRACTS "The herdr module"):
//! - space = mmux session (`SessionInfo`): `{id: session id, index (1-based, sessions order), name, named,
//!   folder: cwd, machine: host name | null (local), branch, active (holds the focused pane), status,
//!   tabs: [one tab], workspace}`.
//! - web space (GH #3) = an app panel open as a web pane, after the sessions, as the mmux sidebar's web row
//!   (`AppState::web_pane_rows`): `{id: "web/<pane>", index, name: panel title, named: true, folder: "",
//!   machine: null, branch: null, active, status: "blocked" when marked else null, workspace, tabs: [],
//!   kind: "web", app, pane, detail: status text, attention}`. `space.select` on it focuses the web pane.
//!   GH #27: only a web pane in a tab without terminals is a space of its own; one in a session's tab (the tab
//!   owner: its last focused terminal's session, `AppState::tab_owner`) is part of that session: an entry of
//!   its space's `panels` (same shape, no `index`; `space.select {id: "web/<pane>"}` still focuses it), and
//!   while it is focused that session's space is the active one.
//! - tab = `{id: "tab<n>", index: 1, name: session name, named: false, active: true, status, panes,
//!   zoomed, settled: false, …, tree}`. `<n>` counts sessions in the order this app first saw them
//!   ([`TabNums`]): stable while the app runs, larger for newer ones, and free of the session id's digits
//!   (a mod may order tabs by the number in their id, newest first). `tree` (extra) is the split tree the `{tab:"active"}` block lays out:
//!   the active space gets mmux's current tab layout, others their synced session tab, else their panes in a row.
//!   The active tab's `tree` and `panes` count are the current tab's panes, which may come from other sessions
//!   and hosts: those report the active space's tab in `panes()[].tab` (a mod counting a tab's panes by
//!   `panes()` sees them all); their own session's tab still lists them in its tree and count (its sidebar
//!   row), and `agents()` / `terminals()` keep the pane's own session (space, tab).
//! - pane `pane` id = mmux pane key `<host ulid>/<pane ulid>` (also `Slot::Pane.pane`); `terminal` address =
//!   the daemon's `t<n>` (`pane.label.list`), `<machine>/t<n>` for remote hosts (fallback when the daemon has no
//!   labels: `t<i>` by pane order on that host); `labels` and `name` (`herdr.name`) from the daemon's labels.
//! - agents (a16, harness/agents/CONTRACTS.md §6): [`AgentsModel::rows`](mmux_model::agents::AgentsModel::rows)
//!   is the only source. A pane is an agent iff it has a row (process table, OSC 7501, hooks or screen, all
//!   decided by its mmuxd); its `status` / the agent's `status` = the row's state (`working|blocked|done|idle`),
//!   `since` = the row's `since_ms` (wall clock ms), `app` = the row's app. Panes without a row have `status`
//!   null, as herdr's for a program that reports none; a space / tab status is its most urgent agent's, else
//!   null. A label `state` alone (OSC seen by an old path, no row) does not make an agent.
//! - fixture mode: the fake daemons have no agent engine, so a fixture without an `agents` list gets the rows
//!   its panes would report ([`fixture_agent_rows`]); one with `agents` is fed by `crate::agents` only.
//! - space `folder`: the session cwd, else its first pane's; a local `~/…` is expanded.
//!
//! `run` verbs (h09 `Route::Mmux`) map to mmux commands/intents (see [`Bridge::run`]); unmapped ones return
//! `Err` (the herdr module files a warning).
//!
//! C ABI (strings in: UTF-8, borrowed; strings out: free with `mmux_string_free`; status codes as
//! docs/ffi-api.md §6):
//! ```c
//! typedef void (*MmuxHerdrMeasureFn)(void *ctx, const char *text, const char *family, float size,
//!                                    uint16_t weight, bool italic, float max_w /* <0 = none */,
//!                                    float *out_w, float *out_h);
//! int32_t mmux_herdr_start(MmuxCore *core, const char *options_json /* NULL = {} */,
//!                          MmuxHerdrMeasureFn measure /* NULL = fixed advance */, void *measure_ctx,
//!                          char **err_out);
//! int32_t mmux_herdr_stop(MmuxCore *core);
//! int32_t mmux_herdr_set_layout(MmuxCore *core, const char *name /* NULL or "off" = mmux UI */, char **err_out);
//! int32_t mmux_herdr_set_theme(MmuxCore *core, const char *name, char **err_out);
//! int32_t mmux_herdr_reload(MmuxCore *core, char **err_out);
//! char   *mmux_herdr_input(MmuxCore *core, const char *input_json);  // → effects JSON array; NULL = error
//! char   *mmux_herdr_frame(MmuxCore *core, uint64_t now_ms);        // → frame JSON; NULL = not running/missed
//! char   *mmux_herdr_state(MmuxCore *core);                         // → {running, layout, theme, diags}
//! void    mmux_herdr_resend_svgs(MmuxCore *core);                   // next frame re-sends every svg
//! ```
//! Frame JSON: `{layout, items: [DisplayItem], svgs: {"<id>": SvgPaths}, drag_regions, cursor,
//! traffic_lights: [x,y]|null, traffic_lights_hidden: bool (the layout left them no room: hide until hovered), next_wake_ms, effects: [Effect], diags: [Diag], focus: u64|null}`.
//! `focus` = the herdr focus handle holding the keyboard (an input or `track_focus` element), null = none
//! (the app's key routing, h14). DisplayItems are the mmux-herdr serde shapes (`t` tag) except `svg`, which
//! carries `svg_id` instead of `paths`; an id's paths arrive once in `svgs` (the first frame that uses it; again
//! after `mmux_herdr_resend_svgs`). `diags` = new diagnostics since the last frame.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use mmux_herdr::formats::programs::ProgramsFile;
use mmux_herdr::layout::{PaneNode, PaneTree, SplitAxis};
use mmux_herdr::{
    DataSnapshot, Diag, DisplayItem, EngineHandle, ExecReq, ExecResult, FontSpec, Frame, HerdrData,
    Home, Input, MonoMeasure, SvgPaths, TextMeasure,
};
use mmux_model::layout::{Axis, LayoutNode, PaneRef};
use mmux_model::store::{AppState, ConnState, Effect, Intent};
use mmux_model::view::Status;
use mmux_proto::agents::{AgentInfo, AgentListResult, AgentSource};
use mmux_proto::ids::SessionId;
use mmux_proto::labels::AgentState;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use crate::capi::MmuxCore;
use crate::core::{pane_key, Core, Inner};

/// The defaults seeded into a new herdr home (`FILES`, `seed`), embedded from `crates/mmux-herdr/defaults/`.
pub mod defaults {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../mmux-herdr/defaults/seed.rs"
    ));
}

/// The per-core engine slot (`Inner::herdr`).
pub type Slot = Mutex<Option<Arc<Running>>>;

/// The mmux verbs [`Bridge::run`] implements (h09 `Route::Mmux`); every other verb answers "not available"
/// (tests/herdr.rs keeps the two in sync).
pub const MAPPED_VERBS: &[&str] = &[
    "session new", "session select", "session rename", "session next", "session prev", "session close",
    "tab new", "tab close", "tab rename", "tab select", "tab next", "tab prev",
    "split", "pane close", "pane kill", "pane rename", "zoom", "focus pane", "focus", "swap",
    "focus agent next", "focus agent prev", "palette", "herdr layout", "herdr theme",
    "terminal copy", "terminal select-all", "terminal paste", "terminal paste-image",
    "app zoom-in", "app zoom-out", "app zoom-reset", "app quit", "app hide", "app hide-others",
    "window close", "window minimize", "window maximize",
];

/// Whether the herdr command `name` does something in mmux (an engine / overlay command, a mod's command,
/// or a mapped mmux verb).
pub fn command_supported(name: &str) -> bool {
    use mmux_herdr::api::commands::{Route, COMMANDS};
    match COMMANDS.iter().find(|c| c.name == name).map(|c| c.route) {
        Some(Route::Mmux(v)) => MAPPED_VERBS.contains(&v),
        _ => true,
    }
}

/// The chords herdr takes while a terminal has the keyboard: keys.json bindings (`layout:<name>`,
/// `global`, `terminal`) whose command mmux can run. Every other key goes to the terminal (frame `keys`).
pub fn terminal_chords(e: &mut mmux_herdr::Engine) -> Vec<String> {
    e.bound_chords()
        .into_iter()
        .filter(|(_, cmd)| command_supported(cmd))
        .map(|(k, _)| k)
        .collect()
}

/// The daemon label that holds a pane's herdr name (`pane.rename`): `name` of panes/terminals, `pane_name` of
/// agents.
pub const PANE_NAME_LABEL: &str = "herdr.name";

/// How often the bridge re-reads pane labels from every connected daemon (also on `pane.labels` events).
pub const LABEL_POLL: Duration = Duration::from_millis(1500);

// ------------------------------------------------------------------------------------------------ start

/// `mmux_herdr_start` options.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct StartOptions {
    /// Home folder; default `$MMUX_HERDR_HOME`, else `~/.config/mmux/herdr`.
    pub home: Option<String>,
    /// Layout to show; default the most recent explicit choice (`<home>/picks.json`, see [`start_layout`]).
    /// `"off"` = mmux's own UI.
    pub layout: Option<String>,
    pub theme: Option<String>,
    /// Fixed clock (UI tests): every frame runs at this host time, so motion and timers stand still.
    pub clock_ms: Option<u64>,
    /// Write the shipped defaults into the home first (never overwrites). Default true.
    pub seed: Option<bool>,
}

/// One running engine.
pub struct Running {
    pub handle: EngineHandle,
    pub bridge: Arc<Bridge>,
    pub home: PathBuf,
    svgs: Mutex<SvgTable>,
    clock: Option<u64>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Frames the engine finished after `frame_json` stopped waiting: the next call returns the newest and
    /// every effect and diag of all of them, so nothing is lost to a missed frame.
    late: Arc<Mutex<Vec<Drawn>>>,
    /// The bound chords last sent in a frame's `keys` (sent again only when they change).
    sent_keys: Mutex<Option<Vec<String>>>,
}

type Drawn = (
    Frame,
    Option<String>,
    Vec<mmux_herdr::Effect>,
    Vec<Diag>,
    Option<u64>,
    Vec<String>,
);

impl Drop for Running {
    fn drop(&mut self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

fn default_home() -> PathBuf {
    if let Some(h) = Home::from_env() {
        return h.root().to_path_buf();
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".config/mmux/herdr")
}

/// `<home>/picks.json`: the last explicit `layout` / `theme` choice. One file for every chooser: the app's
/// `herdr layout|theme` (palette, keys, `mmux app herdr …`) and `mmux herdr use|theme` (mmux-cli `PICKS_FILE`)
/// both write it, so the most recent choice wins, at the next start and (the CLI also tells a running app)
/// live. `layout: "off"` = mmux's own UI.
pub const PICKS_FILE: &str = "picks.json";

/// `<data_dir>/herdr.json`: where the app kept its choices before `picks.json` (read only as a fallback).
fn legacy_prefs_path(i: &Inner) -> PathBuf {
    i.data_dir.join("herdr.json")
}

fn read_obj(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Records an explicit choice in `<home>/picks.json` (keeps the file's other keys and their order).
pub fn write_pick(home: &Path, key: &str, v: Value) {
    edit_picks(home, |m| {
        m.insert(key.into(), v);
    });
}

fn edit_picks(home: &Path, f: impl FnOnce(&mut Map<String, Value>)) {
    let path = home.join(PICKS_FILE);
    let mut m = read_obj(&path);
    f(&mut m);
    let mut text = serde_json::to_string_pretty(&Value::Object(m)).unwrap_or_default();
    text.push('\n');
    if let Err(e) = mmux_herdr::api::shared::atomic_write(&path, text.as_bytes()) {
        tracing::warn!(path = %path.display(), err = %e, "herdr: picks.json not written");
    }
}

/// The layout to open with when no option names one: `picks.json` (`"off"` = none); with no pick yet (a
/// home from before picks.json), the app's old `<data_dir>/herdr.json`, else `shared.json` `layout`.
pub fn start_layout(home: &Path, legacy_prefs: &Path) -> Option<String> {
    let pick = |m: &Map<String, Value>| m.get("layout").and_then(Value::as_str).map(str::to_string);
    let layout = match pick(&read_obj(&home.join(PICKS_FILE))) {
        Some(l) => Some(l),
        // as before picks.json (no pick yet): the app's old choice, else the home's shared.json (a mod's
        // setShared rewrites shared.json, so its mtime says nothing about when the layout was chosen)
        None => pick(&read_obj(legacy_prefs)).or_else(|| {
            mmux_herdr::api::shared::SharedStore::load(home)
                .get("layout")
                .and_then(Value::as_str)
                .map(str::to_string)
        }),
    };
    layout.filter(|l| l != "off" && !l.is_empty())
}

/// The theme to open with when no option names one: `picks.json`, else the app's old `herdr.json`.
pub fn start_theme(home: &Path, legacy_prefs: &Path) -> Option<String> {
    let pick = |m: &Map<String, Value>| m.get("theme").and_then(Value::as_str).map(str::to_string);
    pick(&read_obj(&home.join(PICKS_FILE))).or_else(|| pick(&read_obj(legacy_prefs)))
}

/// Starts (or restarts) the engine for `core`.
pub fn start(core: &Core, opts: StartOptions, measure: Arc<dyn TextMeasure>) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let r = start_in(core, opts, measure);
    match &r {
        Ok(()) => tracing::info!(dur_ms = t0.elapsed().as_millis() as u64, "herdr: engine started"),
        Err(e) => tracing::error!(err = %e, dur_ms = t0.elapsed().as_millis() as u64, "herdr: engine did not start"),
    }
    r
}

fn start_in(core: &Core, opts: StartOptions, measure: Arc<dyn TextMeasure>) -> Result<(), String> {
    let i = &core.inner;
    stop_inner(i);
    let root = opts
        .home
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(default_home);
    std::fs::create_dir_all(&root).map_err(|e| format!("herdr home {}: {e}", root.display()))?;
    if opts.seed.unwrap_or(true) {
        defaults::seed(&root).map_err(|e| format!("seed {}: {e}", root.display()))?;
    }
    let home = Home::new(&root);
    let bridge = Arc::new(Bridge::new(i, &home));
    // fixture rows before the engine's first snapshot
    bridge.fixture_agents();
    let handle = EngineHandle::spawn(home.clone(), bridge.clone(), measure)
        .map_err(|e| format!("herdr thread: {e}"))?;
    // mod-audit: only approved bundles (and mmux's own seeded mods) may exec / hc / fetch / write files
    mmux_herdr::audit::gate::install(&handle, &root, defaults::FILES);
    let run = Arc::new(Running {
        handle,
        bridge: bridge.clone(),
        home: root.clone(),
        svgs: Mutex::default(),
        clock: opts.clock_ms,
        tasks: Mutex::default(),
        late: Arc::default(),
        sent_keys: Mutex::default(),
    });
    // the first layout / theme: options, else the most recent explicit choice (picks.json)
    let legacy = legacy_prefs_path(i);
    let layout = match opts.layout.clone() {
        Some(l) => Some(l).filter(|l| l != "off" && !l.is_empty()),
        None => start_layout(&root, &legacy),
    };
    let theme = opts.theme.clone().or_else(|| start_theme(&root, &legacy));
    if let Some(l) = layout {
        if let Err(ds) = run.handle.set_layout(Some(l.clone())) {
            tracing::warn!(layout = %l, err = %diag_line(&ds), "herdr: start layout refused");
            i.toast_pub(format!("herdr layout {l}: {}", diag_line(&ds)), "error");
        }
    }
    if let Some(t) = theme {
        if let Err(ds) = run.handle.set_theme(t.clone()) {
            tracing::warn!(theme = %t, err = %diag_line(&ds), "herdr: start theme refused");
            i.toast_pub(format!("herdr theme {t}: {}", diag_line(&ds)), "warn");
        }
    }
    watch(i, &run);
    // skins: the palette's rows for them (and which one shows)
    let (wi, home) = (Arc::downgrade(i), root.clone());
    run.handle.post(move |e| {
        if let Some(i) = wi.upgrade() {
            publish_skins(&i, &home, e.layout_name());
        }
    });
    *i.herdr.lock().unwrap() = Some(run);
    Ok(())
}

/// Sends the installed skins (with a layout) to the model: the palette offers `herdr layout <l>` /
/// `herdr disable <s>` for one that is on, `herdr enable <s>` for one that is off.
pub fn publish_skins(i: &Arc<Inner>, home: &Path, showing: Option<&str>) {
    let st = mmux_herdr::audit::state::load(home).ok().flatten().unwrap_or_default();
    let off = mmux_herdr::skins::disabled(home).unwrap_or_default();
    let seeded = mmux_herdr::skins::seeded_layouts(defaults::FILES);
    let skins = mmux_herdr::skins::skins(home, &st, &off, &seeded)
        .into_iter()
        .filter(|s| !s.layouts.is_empty())
        .map(|s| mmux_model::store::HerdrSkin {
            showing: showing.is_some_and(|l| s.layouts.iter().any(|x| x == l)),
            name: s.name,
            enabled: s.enabled,
            layouts: s.layouts,
        })
        .collect();
    i.apply(Intent::HerdrSkins { skins });
}

/// `herdr enable|disable|toggle <skin>` and `herdr skins` (the palette, keys, or `mmux herdr enable|disable|rm|
/// restore` over the ctl socket): writes `.state/skins.json` (merge-on-write, so a CLI write already there is a
/// no-op), then on the engine thread: the showing layout, when a skin that is off (or gone) hid it, gives way to
/// mmux's own UI (`picks.json` layout off, like `herdr layout off`), a picked theme it hid is dropped, and the
/// palette rows are sent again. The engine itself re-reads the store at its next layout / mod open.
pub fn on_skins(i: &Arc<Inner>, run: &Arc<Running>, op: &str, arg: Option<&str>) {
    let home = run.home.clone();
    let mut note: Option<String> = None;
    if let Some(arg) = arg {
        let st = mmux_herdr::audit::state::load(&home).ok().flatten().unwrap_or_default();
        let off = match mmux_herdr::skins::disabled(&home) {
            Ok(o) => o,
            Err(e) => return i.toast_pub(format!("herdr {op}: {e}"), "error"),
        };
        let seeded = mmux_herdr::skins::seeded_layouts(defaults::FILES);
        let all = mmux_herdr::skins::skins(&home, &st, &off, &seeded);
        let s = match mmux_herdr::skins::resolve(&all, arg) {
            Ok(s) => s.clone(),
            Err(e) => return i.toast_pub(format!("herdr {op}: {e}"), "error"),
        };
        let on = match op {
            "enable" => true,
            "disable" => false,
            _ => !s.enabled,
        };
        if let Err(e) = mmux_herdr::skins::set_enabled(&home, &s.name, on) {
            tracing::warn!(skin = %s.name, on, err = %e, "herdr: skin state not written");
            return i.toast_pub(format!("herdr {op}: {e}"), "error");
        }
        tracing::info!(skin = %s.name, on, "herdr: skin toggled");
        note = Some(format!("skin {} {}", s.name, if on { "on" } else { "off" }));
    }
    let wi = Arc::downgrade(i);
    let what = op.to_string();
    run.handle.post(move |e| {
        let Some(i) = wi.upgrade() else { return };
        let hidden = mmux_herdr::skins::hidden_in(&home);
        let gone = e
            .layout_name()
            .map(str::to_string)
            .filter(|l| hidden.layout(l).is_some() || !home.join("layouts").join(format!("{l}.json")).is_file());
        if let Some(l) = &gone {
            let _ = e.set_layout(None);
            write_pick(&home, "layout", Value::from("off"));
            note = Some(format!("{}; {l} was showing: back to mmux's own UI", note.as_deref().unwrap_or("herdr")));
        }
        if e.drop_hidden_theme() {
            edit_picks(&home, |m| {
                m.remove("theme");
            });
        }
        publish_skins(&i, &home, e.layout_name());
        i.emit_event(json!({"type": "herdr", "what": what, "layout": e.layout_name(), "theme": e.theme_name()}));
        if let Some(n) = note {
            i.toast_pub(n, "info");
        }
    });
}

/// Stops the engine (joins its thread). Never call from the herdr thread.
pub fn stop(core: &Core) {
    stop_inner(&core.inner);
}

pub fn stop_inner(i: &Inner) {
    let r = i.herdr.lock().unwrap().take();
    if r.is_some() {
        tracing::info!("herdr: engine stopped");
    }
    drop(r);
}

impl Running {
    /// Whether herdr takes `c` while a terminal has the keyboard (a bound chord of the last frame's `keys`).
    pub fn takes_chord(&self, c: &mmux_model::keys::Chord) -> bool {
        let n = model_chord_name(c);
        self.sent_keys.lock().unwrap().as_ref().is_some_and(|k| k.contains(&n))
    }
}

/// A model chord as Swift names key events for herdr (`HerdrInput.chordName`: `ctrl-alt-shift-cmd-key`).
pub fn model_chord_name(c: &mmux_model::keys::Chord) -> String {
    use mmux_model::keys::Key;
    let mut s = String::new();
    for (on, n) in [(c.mods.ctrl(), "ctrl-"), (c.mods.alt(), "alt-"), (c.mods.shift(), "shift-"), (c.mods.cmd(), "cmd-")] {
        if on {
            s.push_str(n);
        }
    }
    let k = match c.key {
        Key::Char(ch) => ch.to_lowercase().to_string(),
        Key::Space => "space".into(),
        Key::Enter => "enter".into(),
        Key::Esc => "escape".into(),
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
    };
    s + &k
}

/// The running engine of `core`.
pub fn running(core: &Core) -> Option<Arc<Running>> {
    core.inner.herdr.lock().unwrap().clone()
}

fn diag_line(ds: &[Diag]) -> String {
    ds.first()
        .map(|d| d.to_string())
        .unwrap_or_else(|| "failed".into())
}

/// State changes and daemon label events → `data_changed` (coalesced by the engine); labels polled.
fn watch(i: &Arc<Inner>, run: &Arc<Running>) {
    let w = Arc::downgrade(run);
    let mut seq = i.state_seq.subscribe();
    let t1 = i.rt.spawn(async move {
        while seq.changed().await.is_ok() {
            let Some(r) = w.upgrade() else { return };
            // fixture mode: rows as soon as the fixture's panes exist, not at the next label poll (a race
            // with UI-test shots); a no-op when unchanged, so its own state bump ends here
            r.bridge.fixture_agents();
            r.handle.data_changed();
        }
    });
    let (w, wi) = (Arc::downgrade(run), Arc::downgrade(i));
    let t2 = i.rt.spawn(async move {
        let mut subs: HashMap<
            mmux_proto::ids::HostId,
            tokio::sync::broadcast::Receiver<mmux_proto::Event>,
        > = HashMap::new();
        loop {
            let (Some(r), Some(i)) = (w.upgrade(), wi.upgrade()) else {
                return;
            };
            let hosts: Vec<_> = i.hosts.lock().unwrap().values().cloned().collect();
            for h in &hosts {
                subs.entry(h.id).or_insert_with(|| h.conn.events());
            }
            if r.bridge.refresh_labels(&hosts).await {
                r.handle.data_changed();
            }
            drop((r, i));
            // wake early on a label / agent-status event from any host
            let mut woke = false;
            let deadline = tokio::time::Instant::now() + LABEL_POLL;
            while !woke && tokio::time::Instant::now() < deadline {
                for rx in subs.values_mut() {
                    while let Ok(e) = rx.try_recv() {
                        woke |= e.topic == "pane.labels" || e.topic == "pane.agent_status";
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    });
    run.tasks.lock().unwrap().extend([t1, t2]);
}

/// `herdr layout <name>|off`, `herdr theme <name>`, `herdr reload` (model `Effect::Herdr`). Runs on the
/// engine thread (posted), so it is safe from any thread, including the engine's own.
pub fn on_command(i: &Arc<Inner>, args: Vec<String>) {
    let Some(run) = i.herdr.lock().unwrap().clone() else {
        i.toast_pub("herdr: the engine is not running".into(), "error");
        return;
    };
    let wi = Arc::downgrade(i);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        [op @ ("enable" | "disable" | "toggle"), n] => return on_skins(i, &run, op, Some(n)),
        ["skins"] => return on_skins(i, &run, "skins", None),
        _ => {}
    }
    let (what, arg) = match a.as_slice() {
        ["layout", n] => ("layout", Some(n.to_string())),
        ["theme", n] => ("theme", Some(n.to_string())),
        ["reload"] => ("reload", None),
        _ => {
            i.toast_pub(format!("herdr {}: bad arguments", args.join(" ")), "error");
            return;
        }
    };
    let home = run.home.clone();
    run.handle.post(move |e| {
        let r = match (what, arg.as_deref()) {
            ("layout", Some("off")) => e.set_layout(None),
            ("layout", Some(n)) => e.set_layout(Some(n)),
            ("theme", Some(n)) => e.set_theme(n),
            _ => e.reload(),
        };
        let Some(i) = wi.upgrade() else { return };
        match r {
            Ok(()) => {
                if what != "reload" {
                    write_pick(&home, what, Value::from(arg.clone()));
                }
                if what == "layout" {
                    publish_skins(&i, &home, e.layout_name());
                }
                i.emit_event(json!({"type": "herdr", "what": what, "name": arg, "layout": e.layout_name(), "theme": e.theme_name()}));
            }
            Err(ds) => i.toast_pub(format!("herdr {what}: {}", diag_line(&ds)), "error"),
        }
    });
}

// ------------------------------------------------------------------------------------------------ text measure

/// Swift's CoreText measurer (`MmuxHerdrMeasureFn`), called on the herdr thread.
pub type MeasureFn = extern "C" fn(
    ctx: *mut c_void,
    text: *const c_char,
    family: *const c_char,
    size: f32,
    weight: u16,
    italic: bool,
    max_w: f32,
    out_w: *mut f32,
    out_h: *mut f32,
);

struct CMeasure {
    f: MeasureFn,
    ctx: usize,
}

impl TextMeasure for CMeasure {
    fn measure(&self, text: &str, font: &FontSpec, max_w: Option<f32>) -> (f32, f32) {
        let t = cs(text);
        let fam = cs(&font.family);
        let (mut w, mut h) = (0.0f32, 0.0f32);
        (self.f)(
            self.ctx as *mut c_void,
            t.as_ptr(),
            fam.as_ptr(),
            font.size,
            font.weight,
            font.italic,
            max_w.unwrap_or(-1.0),
            &mut w,
            &mut h,
        );
        (w, h)
    }
}

// ------------------------------------------------------------------------------------------------ bridge

/// Labels of one pane, from mmuxd `pane.label.list`. Only `address` and `labels` reach herdr; the OSC
/// fields (`state`, `app`, `at`) are kept as reported but never make an agent (agents come from
/// [`AgentsModel`](mmux_model::agents::AgentsModel) rows only).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LabelRow {
    pub address: String,
    pub labels: BTreeMap<String, String>,
    /// `working|blocked|idle|done` (informational).
    pub state: Option<String>,
    pub app: Option<String>,
    pub at: Option<u64>,
    pub pid: Option<u32>,
}

#[derive(Default)]
struct Cache {
    key: Option<(u64, u64)>,
    snap: DataSnapshot,
    addr: HashMap<String, PaneRef>,
}

/// mmux → herdr: the live data of one core.
pub struct Bridge {
    inner: Weak<Inner>,
    programs: ProgramsFile,
    labels: Mutex<HashMap<PaneRef, LabelRow>>,
    labels_gen: AtomicU64,
    cache: Mutex<Cache>,
    /// h16: app-level effects from mapped commands (`window minimize`, `app quit`, `terminal copy` …), handed
    /// to the app with the next input reply or frame.
    app_fx: Mutex<Vec<mmux_herdr::Effect>>,
    diag_gate: Mutex<DiagGate>,
    tab_nums: Mutex<TabNums>,
    /// Fixture mode: the rows last fed for fixture panes ([`Bridge::fixture_agents`]).
    fx_agents: Mutex<Option<BTreeMap<mmux_proto::ids::HostId, Vec<AgentInfo>>>>,
    /// Wall clock (epoch ms) at app clock 0: `since` = row `since_ms` + this.
    wall_base: u64,
}

/// Tab ids `tab<n>`: each session gets the next number the first time a snapshot sees it.
#[derive(Debug, Default, Clone)]
pub struct TabNums {
    next: u64,
    of: HashMap<(mmux_proto::ids::HostId, SessionId), u64>,
}

impl TabNums {
    /// Numbers the sessions not seen before, in `app.sessions` order.
    pub fn see(&mut self, app: &AppState) {
        for s in &app.sessions {
            let next = &mut self.next;
            self.of.entry((s.host_id, s.id)).or_insert_with(|| {
                *next += 1;
                *next
            });
        }
    }
    pub fn id(&self, host: mmux_proto::ids::HostId, sid: SessionId) -> String {
        format!("tab{}", self.of.get(&(host, sid)).copied().unwrap_or(0))
    }
    /// `tab<n>` → its session.
    pub fn session(&self, id: &str) -> Option<(mmux_proto::ids::HostId, SessionId)> {
        let n: u64 = id.strip_prefix("tab")?.parse().ok()?;
        self.of.iter().find(|(_, v)| **v == n).map(|(k, _)| *k)
    }
}

/// h16: herdr diagnostics → mmux toasts, at most one per [`DIAG_TOAST_EVERY`]; the ones in between are
/// counted into the next toast (`herdr: <first> (+N more)`).
#[derive(Default)]
struct DiagGate {
    last: Option<std::time::Instant>,
    pending: Vec<Diag>,
}

/// Minimum time between two diagnostic toasts.
pub const DIAG_TOAST_EVERY: Duration = Duration::from_secs(4);

impl Bridge {
    pub fn new(i: &Arc<Inner>, home: &Home) -> Self {
        Bridge {
            inner: Arc::downgrade(i),
            programs: home.load_programs().map(|p| p.value).unwrap_or_default(),
            labels: Mutex::default(),
            labels_gen: AtomicU64::new(0),
            cache: Mutex::default(),
            app_fx: Mutex::default(),
            diag_gate: Mutex::default(),
            tab_nums: Mutex::default(),
            fx_agents: Mutex::default(),
            wall_base: epoch_ms().saturating_sub(i.now_ms()),
        }
    }

    /// Fixture mode, fixture without an `agents` list: feed the model the rows the fixture's panes would get
    /// from a real mmuxd ([`fixture_agent_rows`]) through the same `AgentsList` intent the live feed uses.
    /// Applied when they change. No-op outside fixture mode (live hosts feed themselves, `crate::agents`).
    pub fn fixture_agents(&self) {
        let Ok(i) = self.inner() else { return };
        let rows = {
            let f = i.fixture.lock().unwrap();
            let Some(f) = f.as_ref() else { return };
            if f.fx.agents.is_some() {
                return;
            }
            let st = i.st.lock().unwrap();
            fixture_agent_rows(&f.fx, &f.panes, &st.app, &self.programs)
        };
        let mut last = self.fx_agents.lock().unwrap();
        if last.as_ref() == Some(&rows) {
            return;
        }
        let gone: Vec<_> = last
            .as_ref()
            .map(|l| l.keys().filter(|h| !rows.contains_key(h)).copied().collect())
            .unwrap_or_default();
        *last = Some(rows.clone());
        drop(last);
        i.apply(Intent::Tick { now_ms: i.now_ms() });
        for h in gone {
            i.apply(Intent::AgentsList { host_id: h, list: AgentListResult::default() });
        }
        for (h, agents) in rows {
            let rev = agents.len() as u64;
            i.apply(Intent::AgentsList { host_id: h, list: AgentListResult { agents, rev } });
        }
    }

    /// New engine diagnostics (warnings and errors) → a rate-limited mmux toast. Also flushes ones held back
    /// by the rate limit once it allows (call it every frame, with or without new ones).
    pub fn toast_diags(&self, ds: &[Diag]) {
        // mod-audit: the one-time mod review notice is a toast of its own (info, as written, not rate limited)
        for d in ds.iter().filter(|d| d.file == mmux_herdr::audit::gate::NOTICE_FILE) {
            if let Ok(i) = self.inner() {
                i.toast_pub(d.msg.clone(), if d.level >= mmux_herdr::Level::Warn { "warn" } else { "info" });
            }
        }
        let mut g = self.diag_gate.lock().unwrap();
        g.pending
            .extend(ds.iter().filter(|d| d.level >= mmux_herdr::Level::Warn).cloned());
        if g.pending.is_empty() || g.last.is_some_and(|t| t.elapsed() < DIAG_TOAST_EVERY) {
            return;
        }
        let Ok(i) = self.inner() else { return };
        let worst = g.pending.iter().map(|d| d.level).max().unwrap_or(mmux_herdr::Level::Warn);
        let first = g
            .pending
            .iter()
            .find(|d| d.level == worst)
            .map(|d| d.to_string())
            .unwrap_or_default();
        let more = g.pending.len() - 1;
        let text = if more > 0 {
            format!("herdr: {first} (+{more} more)")
        } else {
            format!("herdr: {first}")
        };
        g.pending.clear();
        g.last = Some(std::time::Instant::now());
        drop(g);
        let level = if worst == mmux_herdr::Level::Error { "error" } else { "warn" };
        if worst == mmux_herdr::Level::Error {
            tracing::error!(diags = more + 1, "{text}");
        } else {
            tracing::warn!(diags = more + 1, "{text}");
        }
        i.toast_pub(text, level);
    }

    /// App effects queued by mapped commands since the last call.
    pub fn take_app_effects(&self) -> Vec<mmux_herdr::Effect> {
        std::mem::take(&mut *self.app_fx.lock().unwrap())
    }

    fn app(&self, fx: mmux_herdr::Effect) -> Result<Value, String> {
        self.app_fx.lock().unwrap().push(fx);
        Ok(Value::Null)
    }

    /// The pane a command names (`pane` / `terminal` arg), else the focused one.
    fn target_pane(&self, i: &Arc<Inner>, args: &Value) -> Result<PaneRef, String> {
        self.pane_of(i, args.get("pane").and_then(Value::as_str))
            .or_else(|| self.pane_of(i, args.get("terminal").and_then(Value::as_str)))
            .or_else(|| i.focused_pane())
            .ok_or_else(|| "no pane".to_string())
    }

    /// Replaces the labels of every pane (tests; the app polls the daemons).
    pub fn set_labels(&self, rows: HashMap<PaneRef, LabelRow>) {
        let mut l = self.labels.lock().unwrap();
        if *l != rows {
            *l = rows;
            self.labels_gen.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Reads `pane.label.list` from every connected host. True when anything changed.
    pub async fn refresh_labels(&self, hosts: &[Arc<crate::core::HostHandle>]) -> bool {
        let mut rows = HashMap::new();
        for h in hosts {
            // params `{}` (mmuxd rejects nil: "expected struct Empty")
            let params = mmux_proto::value::to_value(&BTreeMap::<String, String>::new())
                .unwrap_or_else(|_| mmux_proto::value::nil());
            let call = h.conn.call_raw("pane.label.list", params);
            let Ok(Ok(v)) = tokio::time::timeout(Duration::from_secs(2), call).await else {
                continue;
            };
            let Ok(list) =
                mmux_proto::value::from_value::<mmux_proto::labels::PaneLabelListResult>(&v)
            else {
                continue;
            };
            for p in list.panes {
                let st = p.agent_status.as_ref().and_then(|s| {
                    serde_json::to_value(s.state)
                        .ok()?
                        .as_str()
                        .map(str::to_string)
                });
                rows.insert(
                    PaneRef::new(h.id, p.pane),
                    LabelRow {
                        address: p.address,
                        labels: p.labels,
                        state: st,
                        app: p.agent_status.as_ref().and_then(|s| s.app.clone()),
                        at: p.agent_status.as_ref().map(|s| s.at),
                        pid: p.pid,
                    },
                );
            }
        }
        // fixture panes carry their herdr report themselves (the fake daemon has no labels)
        if let Ok(i) = self.inner() {
            if let Some(f) = i.fixture.lock().unwrap().as_ref() {
                for (key, p) in &f.panes {
                    let Some(fp) = f.fx.panes.get(key) else { continue };
                    if fp.report.is_none() && fp.app.is_none() && fp.labels.is_empty() {
                        continue;
                    }
                    rows.entry(*p).or_insert_with(|| LabelRow {
                        labels: fp.labels.clone(),
                        state: fp.report.clone(),
                        app: fp.app.clone(),
                        ..LabelRow::default()
                    });
                }
            }
        }
        self.fixture_agents();
        let before = self.labels_gen.load(Ordering::SeqCst);
        self.set_labels(rows);
        self.labels_gen.load(Ordering::SeqCst) != before
    }

    fn inner(&self) -> Result<Arc<Inner>, String> {
        self.inner
            .upgrade()
            .ok_or_else(|| "mmux core is gone".to_string())
    }

    /// The pane a herdr pane id (`<host>/<pane>` key) or terminal address (`t3`, `atlas/t3`) names.
    fn pane_of(&self, i: &Inner, v: Option<&str>) -> Option<PaneRef> {
        let v = v?;
        if let Some(p) = self.cache.lock().unwrap().addr.get(v).copied() {
            return Some(p);
        }
        i.resolve_pane(v)
    }

    fn session_of(
        &self,
        i: &Inner,
        args: &Value,
    ) -> Result<(mmux_proto::ids::HostId, SessionId, String), String> {
        let st = i.st.lock().unwrap();
        let app = &st.app;
        let id = args.get("id").and_then(Value::as_str).map(str::to_string);
        let tab = id.as_deref().and_then(|t| self.tab_nums.lock().unwrap().session(t));
        let idx = args.get("index").and_then(Value::as_u64);
        let found = match (id, idx) {
            (Some(_), _) if tab.is_some() => app.sessions.iter().find(|s| Some((s.host_id, s.id)) == tab),
            (Some(id), _) => app.sessions.iter().find(|s| s.id.to_string() == id),
            (None, Some(n)) => app.sessions.get((n as usize).saturating_sub(1)),
            (None, None) => {
                let f = app.focused_info();
                app.sessions
                    .iter()
                    .find(|s| f.is_some_and(|f| f.session_id == Some(s.id)))
            }
        };
        found
            .map(|s| (s.host_id, s.id, s.name.clone()))
            .ok_or_else(|| "no such space".to_string())
    }

    /// GH #3: the sidebar row id (`sidebar.session:web/<pane>`) of the web-pane space `args` names: by
    /// `id` (`web/<pane>`) or by an `index` past the sessions (web spaces follow them, see [`build_snapshot`]).
    fn web_space_of(&self, i: &Inner, args: &Value) -> Option<String> {
        let st = i.st.lock().unwrap();
        let app = &st.app;
        let rows = app.web_pane_rows();
        let row = match (args.get("id").and_then(Value::as_str), args.get("index").and_then(Value::as_u64)) {
            // GH #27: a panel nested in a session space (its `panels[].id`) is selected by id too
            (Some(id), _) => rows.own.into_iter().chain(rows.nested.into_iter().map(|x| x.1)).find(|r| r.pane.as_deref() == Some(id)),
            (None, Some(n)) => (n as usize).checked_sub(app.sessions.len() + 1).and_then(|k| rows.own.into_iter().nth(k)),
            (None, None) => None,
        };
        row.map(|r| r.id)
    }

    fn cmd(i: &Arc<Inner>, text: impl Into<String>) -> Result<Value, String> {
        i.apply(Intent::Command { text: text.into() });
        Ok(Value::Null)
    }

    fn focus(&self, i: &Arc<Inner>, args: &Value) {
        let p = self
            .pane_of(i, args.get("pane").and_then(Value::as_str))
            .or_else(|| self.pane_of(i, args.get("terminal").and_then(Value::as_str)));
        if let Some(pane) = p {
            if i.focused_pane() != Some(pane) {
                i.apply(Intent::Focus { pane });
            }
        }
    }

    /// Snapshot of the core's state in herdr shapes (see the module docs).
    pub fn build(
        &self,
        app: &AppState,
        generation: u64,
    ) -> (DataSnapshot, HashMap<String, PaneRef>) {
        let labels = self.labels.lock().unwrap().clone();
        let tabs = {
            let mut t = self.tab_nums.lock().unwrap();
            t.see(app);
            t.clone()
        };
        build_snapshot(app, &labels, &self.programs, &tabs, generation, self.wall_base)
    }
}

const QUOTE_OK: &str = "-_./:~@+=,%";

fn q(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || QUOTE_OK.contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

impl HerdrData for Bridge {
    fn snapshot(&self) -> DataSnapshot {
        let Ok(i) = self.inner() else {
            return self.cache.lock().unwrap().snap.clone();
        };
        let key = (
            *i.state_seq.borrow(),
            self.labels_gen.load(Ordering::SeqCst),
        );
        let mut c = self.cache.lock().unwrap();
        if c.key == Some(key) {
            return c.snap.clone();
        }
        let (mut snap, addr) = {
            let st = i.st.lock().unwrap();
            self.build(&st.app, c.snap.generation)
        };
        let same = {
            let a = DataSnapshot {
                generation: 0,
                ..snap.clone()
            };
            let b = DataSnapshot {
                generation: 0,
                ..c.snap.clone()
            };
            a == b
        };
        if !same {
            snap.generation = c.snap.generation + 1;
            c.snap = snap;
            c.addr = addr;
        }
        c.key = Some(key);
        c.snap.clone()
    }

    /// h09 `Route::Mmux` verbs → mmux. Mapped:
    /// `session new|select|rename|next|prev`, `tab new|close|rename|select|next|prev`, `split`, `pane close`,
    /// `zoom`, `focus pane`, `focus`, `swap`, `pane kill`, `focus agent next|prev`, `herdr layout`,
    /// `herdr theme`, `palette`, `terminal copy|select-all|paste|paste-image`, `app …`, `window …`. Everything else is
    /// `Err` (unmapped).
    fn run(&self, verb: &str, args: Value) -> Result<Value, String> {
        let i = self.inner()?;
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
        match verb {
            "session new" | "tab new" => {
                let mut t = "session new".to_string();
                if let Some(n) = s("name").filter(|n| !n.is_empty()) {
                    t += &format!(" {}", q(&n));
                }
                if let Some(h) = s("host").filter(|h| !h.is_empty()) {
                    t += &format!(" --host {}", q(&h));
                }
                Self::cmd(&i, t)
            }
            "session select" | "tab select" => {
                // GH #3: a web pane's space (`web/<pane>`, or its index after the sessions) focuses that pane
                if let Some(row) = self.web_space_of(&i, &args) {
                    i.click_element(&row);
                    return Ok(Value::Null);
                }
                let (host, sid, name) = self.session_of(&i, &args)?;
                // its last focused pane (names repeat across machines, so not the sidebar's by-name click)
                let pane = {
                    let st = i.st.lock().unwrap();
                    let app = &st.app;
                    app.session_tabs()
                        .into_iter()
                        .find(|(h, s, ..)| *h == host && *s == sid)
                        .map(|t| t.5)
                        .filter(|p| app.panes.contains_key(p))
                        .or_else(|| {
                            app.all_panes().into_iter().find(|p| {
                                p.host_id == host
                                    && app.panes.get(p).is_some_and(|x| x.session_id == Some(sid))
                            })
                        })
                };
                match pane {
                    Some(pane) => i.apply(Intent::Focus { pane }),
                    // not open in mmux yet: the sidebar row attaches it
                    None => i.click_element(&format!("sidebar.session:{name}")),
                }
                Ok(Value::Null)
            }
            "session rename" | "tab rename" => {
                let (host_id, sid, _) = self.session_of(&i, &args)?;
                let name = s("name").unwrap_or_default();
                i.run_effects(vec![Effect::SessionRename {
                    host_id,
                    session: Some(sid),
                    name,
                }]);
                Ok(Value::Null)
            }
            "session next" | "tab next" => Self::cmd(&i, "tab next"),
            "session prev" | "tab prev" => Self::cmd(&i, "tab prev"),
            "tab close" => Self::cmd(&i, "tab close"),
            "split" => {
                self.focus(&i, &args);
                let dir = s("direction").unwrap_or_else(|| "right".into());
                if !["right", "down", "left", "up"].contains(&dir.as_str()) {
                    return Err(format!("split: bad direction {dir:?}"));
                }
                let mut t = format!("split {dir}");
                if let Some(argv) = args.get("argv").and_then(Value::as_array) {
                    let words: Vec<String> = argv.iter().filter_map(Value::as_str).map(q).collect();
                    if !words.is_empty() {
                        t += &format!(" --cmd {}", q(&words.join(" ")));
                    }
                }
                Self::cmd(&i, t)
            }
            "pane close" => {
                self.focus(&i, &args);
                Self::cmd(&i, "pane close")
            }
            "pane kill" => {
                self.focus(&i, &args);
                Self::cmd(&i, "pane kill")
            }
            "zoom" => {
                self.focus(&i, &args);
                Self::cmd(&i, "zoom")
            }
            "focus pane" => {
                let p = self
                    .pane_of(&i, s("pane").as_deref())
                    .or_else(|| self.pane_of(&i, s("terminal").as_deref()))
                    .ok_or_else(|| "no such pane".to_string())?;
                i.apply(Intent::Focus { pane: p });
                Ok(Value::Null)
            }
            "focus" | "swap" => match s("direction").as_deref() {
                Some(d @ ("left" | "right" | "up" | "down")) => {
                    Self::cmd(&i, format!("{verb} {d}"))
                }
                _ => Err(format!("{verb}: needs a direction")),
            },
            "focus agent next" | "focus agent prev" | "palette" => Self::cmd(&i, verb),
            "herdr layout" => {
                let n = s("name")
                    .or_else(|| s("layout"))
                    .ok_or("herdr layout: no name")?;
                Self::cmd(&i, format!("herdr layout {}", q(&n)))
            }
            "herdr theme" => {
                let n = s("name").ok_or("herdr theme: no name")?;
                Self::cmd(&i, format!("herdr theme {}", q(&n)))
            }
            // h16: the rest of the verbs with an mmux equivalent
            "session close" => {
                let (host_id, sid, _) = self.session_of(&i, &args)?;
                let panes: Vec<PaneRef> = {
                    let st = i.st.lock().unwrap();
                    st.app
                        .panes
                        .iter()
                        .filter(|(p, x)| p.host_id == host_id && x.session_id == Some(sid))
                        .map(|(p, _)| *p)
                        .collect()
                };
                i.run_effects(panes.into_iter().map(|pane| Effect::KillPane { pane }).collect());
                let i2 = i.clone();
                i.rt.spawn(async move {
                    if let Some(h) = i2.host(&host_id) {
                        if let Err(e) = h
                            .conn
                            .call::<mmux_proto::methods::m::SessionKill>(
                                &mmux_proto::methods::SessionRef { session: sid },
                            )
                            .await
                        {
                            tracing::warn!(host = %h.name, session = %sid, err = %e, "herdr: session.kill failed");
                        }
                    }
                    i2.mutate(move |app| {
                        app.sessions
                            .retain(|s| !(s.host_id == host_id && s.id == sid))
                    });
                });
                Ok(Value::Null)
            }
            "pane rename" => {
                // a pane's name lives in its daemon labels (`herdr.name`), so every client and `hc` see it
                let p = self.target_pane(&i, &args)?;
                let name = s("name").filter(|n| !n.trim().is_empty());
                let mut set = BTreeMap::new();
                set.insert(PANE_NAME_LABEL.to_string(), name);
                let i2 = i.clone();
                i.rt.spawn(async move {
                    if let Some(h) = i2.host(&p.host_id) {
                        let r = h
                            .conn
                            .call::<mmux_proto::labels::m::PaneLabelSet>(
                                &mmux_proto::labels::PaneLabelSetParams {
                                    pane: p.pane_id,
                                    address: None,
                                    set,
                                },
                            )
                            .await;
                        if let Err(e) = r {
                            tracing::warn!(host = %h.name, pane = %p.pane_id, err = %e, "herdr: pane rename failed");
                            i2.toast_pub(format!("pane rename: {e}"), "error");
                        }
                    }
                });
                Ok(Value::Null)
            }
            "terminal copy" => {
                let p = self.target_pane(&i, &args)?;
                let text = i
                    .pane(&p)
                    .and_then(|h| h.term.lock().unwrap().selection_text())
                    .filter(|t| !t.is_empty())
                    .ok_or("terminal copy: nothing selected")?;
                self.app(mmux_herdr::Effect::Clipboard(text))
            }
            "terminal select-all" => {
                let p = self.target_pane(&i, &args)?;
                let h = i.pane(&p).ok_or("terminal select-all: pane not attached")?;
                {
                    let mut t = h.term.lock().unwrap();
                    let (cols, rows) = (t.term.cols().max(1), t.term.rows().max(1));
                    t.selecting = false;
                    t.set_selection(Some(((0, 0), (cols - 1, rows - 1))));
                }
                i.frame_notify.notify_one();
                Ok(Value::Null)
            }
            "terminal paste" => self.app(mmux_herdr::Effect::App("paste".into())),
            // p09: the pasteboard's image/files go up to the pane's machine (Swift PasteBridge → `mmux_paste`);
            // the named pane (if any) gets focus first, as Swift pastes into the focused one
            "terminal paste-image" => {
                self.focus(&i, &args);
                self.app(mmux_herdr::Effect::App("paste_image".into()))
            }
            "app zoom-in" => self.app(mmux_herdr::Effect::App("zoom_in".into())),
            "app zoom-out" => self.app(mmux_herdr::Effect::App("zoom_out".into())),
            "app zoom-reset" => self.app(mmux_herdr::Effect::App("zoom_reset".into())),
            "app quit" => self.app(mmux_herdr::Effect::App("quit".into())),
            "app hide" => self.app(mmux_herdr::Effect::App("hide".into())),
            "app hide-others" => self.app(mmux_herdr::Effect::App("hide_others".into())),
            "window close" => self.app(mmux_herdr::Effect::App("close_window".into())),
            "window minimize" => self.app(mmux_herdr::Effect::App("minimize".into())),
            "window maximize" => self.app(mmux_herdr::Effect::Maximize),
            _ => Err(format!("`{verb}` is not available in mmux yet")),
        }
    }

    fn exec(&self, req: ExecReq) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run_exec(&req));
        });
        rx
    }

    /// `hc` = `$MMUX_HC`, else the `hc` beside the app binary, else `hc` on the login PATH. It runs with the
    /// login env plus this process's `MMUX_*` / `HC_*` variables, so it talks to the daemon and config the app
    /// uses (`MMUX_SOCKET`, `MMUX_CONFIG`), not whatever the login shell would pick.
    fn hc(&self, args: Vec<String>) -> oneshot::Receiver<ExecResult> {
        let bin = std::env::var("MMUX_HC")
            .ok()
            .filter(|p| !p.is_empty())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|e| e.parent().map(|d| d.join("hc")))
                    .filter(|p| p.is_file())
                    .map(|p| p.display().to_string())
            })
            .unwrap_or_else(|| "hc".into());
        let req = ExecReq {
            command: bin,
            args,
            cwd: None,
            on: None,
            timeout_ms: mmux_herdr::api::HC_TIMEOUT_MS,
        };
        let extra: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| k.starts_with("MMUX_") || k.starts_with("HC_"))
            .collect();
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let _ = tx.send(run_exec_env(&req, &extra));
        });
        rx
    }
}

/// The login shell's environment, captured once (`$SHELL -l -c env`, 5 s cap).
fn login_env() -> &'static Vec<(String, String)> {
    static ENV: OnceLock<Vec<(String, String)>> = OnceLock::new();
    ENV.get_or_init(|| {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let out = run_with_timeout(
            std::process::Command::new(shell).args(["-l", "-c", "env -0"]),
            Duration::from_secs(5),
        );
        match out {
            Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .split('\0')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            _ => std::env::vars().collect(),
        }
    })
}

fn run_with_timeout(cmd: &mut std::process::Command, t: Duration) -> Option<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let ro = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut so, &mut b);
        b
    });
    let re = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut se, &mut b);
        b
    });
    let end = std::time::Instant::now() + t;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                tracing::warn!(dur_ms = t.as_millis() as u64, "herdr: exec timed out; killed");
                let _ = child.kill();
                let s = child.wait().ok()?;
                let _ = (ro.join(), re.join());
                return Some(std::process::Output {
                    status: s,
                    stdout: Vec::new(),
                    stderr: b"timed out".to_vec(),
                });
            }
        }
    };
    Some(std::process::Output {
        status,
        stdout: ro.join().unwrap_or_default(),
        stderr: re.join().unwrap_or_default(),
    })
}

fn run_exec(req: &ExecReq) -> ExecResult {
    run_exec_env(req, &[])
}

/// [`run_exec`] with `extra` set over the login env.
fn run_exec_env(req: &ExecReq, extra: &[(String, String)]) -> ExecResult {
    if let Some(m) = req.on.as_deref().filter(|m| !m.is_empty() && *m != "local") {
        return ExecResult {
            code: 127,
            stdout: String::new(),
            stderr: format!("exec on {m}: running on another machine is not supported yet"),
        };
    }
    let mut cmd = std::process::Command::new(&req.command);
    cmd.args(&req.args)
        .env_clear()
        .envs(login_env().iter().cloned())
        .envs(extra.iter().cloned());
    if let Some(c) = req.cwd.as_deref().filter(|c| !c.is_empty()) {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        cmd.current_dir(mmux_herdr::api::data::expand_path(c, &home));
    }
    let t = Duration::from_millis(
        req.timeout_ms
            .clamp(1, mmux_herdr::api::data::EXEC_MAX_TIMEOUT_MS),
    );
    match run_with_timeout(&mut cmd, t) {
        Some(o) => ExecResult {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        None => ExecResult {
            code: 127,
            stdout: String::new(),
            stderr: format!("could not start {}", req.command),
        },
    }
}

// ------------------------------------------------------------------------------------------------ snapshot

/// herdr status word of an agent state.
pub fn state_word(s: AgentState) -> &'static str {
    match s {
        AgentState::Working => "working",
        AgentState::Blocked => "blocked",
        AgentState::Done => "done",
        AgentState::Idle => "idle",
    }
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The agent rows a real mmuxd would report for a fixture's panes (fixture mode, no `agents` list): a pane
/// whose OSC 7501 `report` is set (source osc, its `app`), or one the fixture marks `agent` / `waiting`
/// (source process, state from its status: running→working, waiting→blocked, done→done, idle→idle).
/// Every row has an app ([`fixture_app`]): a pane chip never reads ` · needs you`.
pub fn fixture_agent_rows(
    fx: &crate::fixture::Fixture,
    panes: &BTreeMap<String, PaneRef>,
    app: &AppState,
    programs: &ProgramsFile,
) -> BTreeMap<mmux_proto::ids::HostId, Vec<AgentInfo>> {
    let mut out: BTreeMap<mmux_proto::ids::HostId, Vec<AgentInfo>> = BTreeMap::new();
    for (key, fp) in &fx.panes {
        let Some(p) = panes.get(key) else { continue };
        let report = fp.report.as_deref().and_then(|r| {
            serde_json::from_value::<AgentState>(Value::from(r)).ok()
        });
        if report.is_none() && !fp.agent && fp.status != Status::Waiting {
            continue;
        }
        let state = report.unwrap_or(match fp.status {
            Status::Running => AgentState::Working,
            Status::Waiting => AgentState::Blocked,
            Status::Done => AgentState::Done,
            Status::Idle => AgentState::Idle,
        });
        let info = app.panes.get(p);
        let name = fixture_app(programs, fp.app.as_deref().filter(|a| !a.trim().is_empty()).or(fp.program.as_deref()));
        let rows = out.entry(p.host_id).or_default();
        rows.push(AgentInfo {
            pane: p.pane_id,
            address: String::new(),
            session: info.and_then(|x| x.session_id).unwrap_or_default(),
            app: name.clone(),
            label: name,
            state,
            source: if report.is_some() { AgentSource::Osc } else { AgentSource::Process },
            cwd: fp.cwd.clone(),
            seq: rows.len() as u64 + 1,
            ..AgentInfo::default()
        });
    }
    out
}

/// A fixture agent row's app: the programs.json key its app/program matches, else that name, else `agent`.
fn fixture_app(t: &ProgramsFile, name: Option<&str>) -> String {
    let base = name
        .map(|n| n.rsplit('/').next().unwrap_or(n).trim_start_matches('-').trim())
        .filter(|n| !n.is_empty());
    let Some(base) = base else { return "agent".into() };
    program_key(t, base).unwrap_or_else(|| base.to_string())
}

/// The programs.json key `name` is, or that lists it in `match`.
fn program_key(t: &ProgramsFile, name: &str) -> Option<String> {
    t.programs
        .iter()
        .find(|(k, p)| k == name || p.matches.as_ref().is_some_and(|m| m.iter().any(|x| x == name)))
        .map(|(k, _)| k.clone())
}

/// A space's `folder`: the session's cwd, else its first pane's (a session made around existing panes has
/// none). herdr folders are absolute paths mods hand to `sh`/`readTextFile`, so a local `~/…` is expanded.
fn space_folder(cwd: Option<&str>, mine: &[PaneRef], app: &AppState, local: bool) -> String {
    let dir = cwd
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or_else(|| {
            mine.iter()
                .filter_map(|p| app.panes.get(p))
                .map(|i| i.cwd.clone())
                .find(|c| !c.is_empty())
        })
        .unwrap_or_default();
    if local {
        expand_home(&dir)
    } else {
        dir
    }
}

/// `~` / `~/x` → `$HOME` / `$HOME/x` (other paths unchanged).
pub fn expand_home(path: &str) -> String {
    let home = || std::env::var("HOME").ok().filter(|h| !h.is_empty());
    match path {
        "~" => home().unwrap_or_else(|| path.to_string()),
        _ => match (path.strip_prefix("~/"), home()) {
            (Some(rest), Some(h)) => format!("{}/{rest}", h.trim_end_matches('/')),
            _ => path.to_string(),
        },
    }
}

/// `(space id, space name, tab id)` of a row's session ("" when the store doesn't know it).
fn tabs_space(app: &AppState, tabs: &TabNums, r: &mmux_model::agents::AgentRow) -> (String, String, String) {
    r.session
        .and_then(|sid| app.sessions.iter().find(|s| s.host_id == r.host_id && s.id == sid))
        .map(|s| (s.id.to_string(), s.name.clone(), tabs.id(s.host_id, s.id)))
        .unwrap_or_else(|| (String::new(), r.session_name.clone(), String::new()))
}

fn urgency(w: &str) -> u8 {
    match w {
        "blocked" => 3,
        "done" => 2,
        "working" => 1,
        _ => 0,
    }
}

fn tree_of(n: &LayoutNode) -> PaneNode {
    match n {
        LayoutNode::Leaf { pane } => PaneNode::leaf(pane_key(pane)),
        LayoutNode::Split {
            dir,
            ratios,
            children,
            ..
        } => PaneNode::Split {
            axis: match dir {
                Axis::H => SplitAxis::Row,
                Axis::V => SplitAxis::Column,
            },
            ratios: ratios.iter().map(|r| *r as f32).collect(),
            children: children.iter().map(tree_of).collect(),
        },
    }
}

fn program_json(t: &ProgramsFile, app: Option<&str>, process: Option<&str>, agent: bool) -> Value {
    let find = |name: &str| program_key(t, name);
    let base = process.map(|p| {
        p.rsplit('/')
            .next()
            .unwrap_or(p)
            .trim_start_matches('-')
            .to_string()
    });
    let shell = base.as_deref().is_some_and(|b| {
        t.shells.iter().any(|s| s == b) || ["zsh", "bash", "fish", "sh"].contains(&b)
    });
    let key = match (app, &base) {
        (Some(a), _) => find(a).unwrap_or_else(|| "agent".into()),
        (None, Some(_)) if shell => "shell".into(),
        (None, Some(b)) => find(b).unwrap_or_else(|| "program".into()),
        (None, None) => "shell".into(),
    };
    let p = t.get(&key);
    let name = p
        .and_then(|p| p.name.clone())
        .or_else(|| app.map(str::to_string))
        .or_else(|| base.clone())
        .unwrap_or_else(|| key.clone());
    let icon = p
        .and_then(|p| p.icon.clone())
        .unwrap_or_else(|| match key.as_str() {
            "shell" | "agent" | "program" => format!("icons/{key}.svg"),
            _ => "icons/program.svg".into(),
        });
    json!({
        "key": key,
        "name": name,
        "icon": icon,
        "tint": p.and_then(|p| p.tint).unwrap_or(true),
        "tile": p.and_then(|p| p.tile).map(|c| c.to_hex()),
        "color": p.and_then(|p| p.color).map(|c| c.to_hex()),
        "shell": key == "shell",
        "agent": agent || app.is_some(),
    })
}

/// GH #3, #27: a web pane's row in herdr shape: a space of its own (`index` set by the caller), or an entry of
/// its session space's `panels`.
fn web_space_json(r: &mmux_model::view::SessionRow) -> Value {
    json!({
        "id": r.pane.clone().unwrap_or_default(),
        "name": r.name,
        "named": true,
        "folder": "",
        "machine": null,
        "branch": null,
        "active": r.active,
        "status": r.attention.as_ref().map(|_| "blocked"),
        "workspace": r.workspace,
        "tabs": [],
        "kind": "web",
        "app": r.app,
        "pane": r.pane,
        "detail": r.detail,
        "attention": r.attention,
    })
}

/// mmux state → herdr shapes (module docs). Returns the snapshot and `address → pane`.
pub fn build_snapshot(
    app: &AppState,
    labels: &HashMap<PaneRef, LabelRow>,
    programs: &ProgramsFile,
    tabs: &TabNums,
    generation: u64,
    wall_base: u64,
) -> (DataSnapshot, HashMap<String, PaneRef>) {
    // THE agent source (CONTRACTS §6): one row per agent pane
    let rows: HashMap<PaneRef, &mmux_model::agents::AgentRow> =
        app.agents.rows().into_iter().map(|r| (r.pane, r)).collect();
    let machine_of = |p: &PaneRef| -> Option<String> {
        app.hosts
            .get(&p.host_id)
            .filter(|h| !h.local)
            .map(|h| h.name.clone())
    };
    // panes in layout order, then the rest
    let mut order = app.all_panes();
    for p in app.panes.keys() {
        if !order.contains(p) {
            order.push(*p);
        }
    }
    order.retain(|p| app.panes.contains_key(p));
    // fallback addresses: t<i> per host in pane order (agent panes the store has no pane for count too)
    let mut per_host: HashMap<mmux_proto::ids::HostId, u32> = HashMap::new();
    let mut addr_of: HashMap<PaneRef, String> = HashMap::new();
    let mut sorted: Vec<PaneRef> = app.panes.keys().copied().collect();
    sorted.extend(rows.keys().filter(|p| !app.panes.contains_key(p)).copied());
    sorted.sort_by_key(|p| (p.host_id.to_string(), p.pane_id.to_string()));
    for p in &sorted {
        let n = per_host.entry(p.host_id).or_insert(0);
        *n += 1;
        let local = labels
            .get(p)
            .map(|l| l.address.clone())
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| format!("t{n}"));
        let a = match machine_of(p) {
            Some(m) => format!("{m}/{local}"),
            None => local,
        };
        addr_of.insert(*p, a);
    }
    let focused = app.focused_pane();
    let tab = app.tab();
    let session_key = |p: &PaneRef| {
        app.panes
            .get(p)
            .and_then(|i| i.session_id)
            .map(|s| (p.host_id, s))
    };
    // GH #27: a focused web pane is part of the session that owns its tab: that space is the active one
    let focused_session = focused.as_ref().and_then(session_key).or_else(|| {
        focused
            .filter(|p| p.is_web())
            .and_then(|_| tab.and_then(|t| app.tab_owner(t)))
            .map(|(h, sid, _)| (h, sid))
    });
    let web = app.web_pane_rows();
    let synced = app.session_tabs();
    let word = |p: &PaneRef| rows.get(p).map(|r| state_word(r.state));
    // The active space's tab shows mmux's current tab, which may hold panes of other sessions (a window tab
    // spans machines): those panes belong to that tab slot, not to their own session's tab.
    let has_active = app.sessions.iter().any(|s| focused_session == Some((s.host_id, s.id)));
    let claimed: HashSet<PaneRef> = tab
        .filter(|_| has_active)
        .map(|t| t.layout.leaves().into_iter().filter(|p| app.panes.contains_key(p)).collect())
        .unwrap_or_default();

    let mut spaces = Vec::new();
    let mut tab_of: HashMap<PaneRef, (String, String, String, String)> = HashMap::new(); // tab id, space id, space name, tab name
    let mut own_of: HashMap<PaneRef, (String, String, String, String)> = HashMap::new(); // same, its own session's
    for (idx, s) in app.sessions.iter().enumerate() {
        let sid = s.id.to_string();
        let tid = tabs.id(s.host_id, s.id);
        let active = focused_session == Some((s.host_id, s.id));
        let mine: Vec<PaneRef> = order
            .iter()
            .copied()
            .filter(|p| session_key(p) == Some((s.host_id, s.id)))
            .collect();
        for p in &mine {
            own_of.insert(*p, (tid.clone(), sid.clone(), s.name.clone(), s.name.clone()));
        }
        // the panes this space's tab shows; the current tab's panes report the active tab, whichever session
        // row also lists them
        let current = active && tab.is_some();
        let shown: Vec<PaneRef> = if current {
            order.iter().copied().filter(|p| claimed.contains(p)).collect()
        } else {
            mine.clone()
        };
        for p in shown.iter().filter(|p| current || !claimed.contains(p)) {
            tab_of.insert(
                *p,
                (tid.clone(), sid.clone(), s.name.clone(), s.name.clone()),
            );
        }
        // the most urgent agent of the tab; null without agents (herdr TabInfo.status)
        let status = shown
            .iter()
            .filter_map(word)
            .chain(
                rows.values()
                    .filter(|r| !app.panes.contains_key(&r.pane))
                    .filter(|r| r.host_id == s.host_id && r.session == Some(s.id))
                    .map(|r| state_word(r.state)),
            )
            .max_by_key(|w| urgency(w));
        let tree = if active {
            // web panes (app panels as tiles) are Mac-only: herdr layouts show the tab's terminals
            tab.and_then(|t| {
                let l = t.layout.without_web()?;
                let focused = if t.focused.is_web() { l.first_leaf() } else { t.focused };
                Some(PaneTree {
                    root: Some(tree_of(&l)),
                    focused: Some(pane_key(&focused)),
                    zoomed: t.zoomed.filter(|z| !z.is_web()).as_ref().map(pane_key),
                })
            })
        } else {
            synced
                .iter()
                .find(|(h, id, ..)| *h == s.host_id && *id == s.id)
                .map(|(_, _, _, _, layout, f)| PaneTree {
                    root: Some(tree_of(layout)),
                    focused: Some(pane_key(f)),
                    zoomed: None,
                })
        }
        .or_else(|| {
            (!shown.is_empty()).then(|| {
                let leaves: Vec<PaneNode> =
                    shown.iter().map(|p| PaneNode::leaf(pane_key(p))).collect();
                let root = if leaves.len() == 1 {
                    leaves.into_iter().next().expect("one")
                } else {
                    PaneNode::split(SplitAxis::Row, leaves)
                };
                PaneTree {
                    root: Some(root),
                    focused: Some(pane_key(&shown[0])),
                    zoomed: None,
                }
            })
        })
        .unwrap_or_default();
        let zoomed = tree.zoomed.is_some();
        let machine = app
            .hosts
            .get(&s.host_id)
            .filter(|h| !h.local)
            .map(|h| h.name.clone());
        let named = !s.name.is_empty() && !s.name.chars().all(|c| c.is_ascii_digit());
        // GH #27: the app panels mounted in this session's tabs (the sidebar row's nested panels)
        let panels: Vec<Value> = web
            .nested
            .iter()
            .filter(|(o, _)| (o.0, o.1) == (s.host_id, s.id))
            .map(|(_, r)| web_space_json(r))
            .collect();
        spaces.push(json!({
            "id": sid,
            "index": idx + 1,
            "name": s.name,
            "named": named,
            "folder": space_folder(s.cwd.as_deref(), &mine, app, machine.is_none()),
            "machine": machine,
            "branch": s.branch,
            "active": active,
            "status": status,
            "workspace": s.workspace.clone().or_else(|| app.session_workspace(s)),
            "tabs": [{
                "id": tid, "index": 1, "name": s.name, "named": false, "active": true, "status": status,
                "panes": shown.len(), "zoomed": zoomed, "settled": false, "settled_at": null,
                "changed_at": null, "working_since": null,
                "tree": serde_json::to_value(&tree).unwrap_or(Value::Null),
            }],
        }));
        if !panels.is_empty() {
            spaces.last_mut().expect("just pushed")["panels"] = Value::Array(panels);
        }
    }

    // GH #3: app panels open as web panes in a tab of their own (no session owns it, GH #27), one space each
    // after the sessions (the mmux sidebar's own web rows: same title, status text and attention). No tabs or
    // folder (nothing to lay out or run git in); `status` = "blocked" when the row is marked (a space "needs
    // you"), else null.
    for r in &web.own {
        let mut sp = web_space_json(r);
        sp["index"] = json!(spaces.len() + 1);
        spaces.push(sp);
    }

    let mut panes = Vec::new();
    let mut terminals = Vec::new();
    let mut agents = Vec::new();
    let mut seq = 0u64;
    let since = |r: &mmux_model::agents::AgentRow| r.since_ms.saturating_add(wall_base);
    let app_of = |r: &mmux_model::agents::AgentRow| (!r.app.is_empty()).then(|| r.app.clone());
    for p in &order {
        let info = &app.panes[p];
        let key = pane_key(p);
        let l = labels.get(p);
        let row = rows.get(p).copied();
        let app_name = row.and_then(app_of);
        let prog = program_json(programs, app_name.as_deref(), info.program.as_deref(), row.is_some());
        // herdr: `status` is the agent's, null for a terminal whose program reports none (d.ts PaneInfo)
        let w = row.map(|r| state_word(r.state));
        let addr = addr_of.get(p).cloned().unwrap_or_default();
        // `panes()[].tab` = the tab showing it; terminals and agents keep the pane's own session (space/tab)
        let tid = tab_of.get(p).map(|t| t.0.clone()).unwrap_or_default();
        let (own_tid, sid, sname, tname) = own_of.get(p).cloned().unwrap_or_default();
        let is_focused = focused == Some(*p);
        let zoomed = tab.is_some_and(|t| t.zoomed == Some(*p));
        let movable =
            tab.is_some_and(|t| t.layout.leaves().len() > 1 && t.layout.contains(*p)) && !zoomed;
        let cwd = (!info.cwd.is_empty()).then(|| info.cwd.clone());
        let pname = l.and_then(|l| l.labels.get(PANE_NAME_LABEL).cloned());
        panes.push(json!({
            "pane": key, "terminal": addr, "tab": tid, "title": info.title, "name": pname,
            "cwd": cwd, "branch": info.branch, "status": w, "app": app_name, "program": prog,
            "focused": is_focused, "zoomed": zoomed, "movable": movable, "scroll": null,
            "program_background": null,
            "machine": machine_of(p), "labels": l.map(|l| l.labels.clone()).unwrap_or_default(),
        }));
        // `report`: the agent's own report (OSC 7501 / hook), null when mmux inferred the state
        let report = row
            .filter(|r| matches!(r.source, AgentSource::Osc | AgentSource::Hook))
            .map(|r| state_word(r.state));
        terminals.push(json!({
            "address": addr, "pane": key, "machine": machine_of(p),
            "state": if info.exited || info.dead.is_some() { "exited" } else { "running" },
            "status": w, "agent": app_name, "report": report,
            "status_at": row.map(since), "session": sid, "session_name": info.session_name,
            "name": pname, "cwd": cwd, "pid": l.and_then(|l| l.pid), "argv": [], "foreground": null,
            "labels": l.map(|l| l.labels.clone()).unwrap_or_default(), "program": prog, "selection": null,
        }));
        if let Some(r) = row {
            seq += 1;
            agents.push(json!({
                "address": addr, "pane": key, "space": sid, "space_name": sname, "tab": own_tid, "tab_index": 1,
                "tab_name": tname, "status": state_word(r.state), "since": since(r), "app": app_name,
                "program": prog, "title": info.title, "pane_name": pname, "seq": seq, "pinned": false,
                "focused": is_focused,
            }));
        }
    }
    // rows whose pane the store doesn't list (yet): still agents, from the row alone
    for r in app.agents.rows().into_iter().filter(|r| !app.panes.contains_key(&r.pane)) {
        let p = r.pane;
        let key = pane_key(&p);
        let l = labels.get(&p);
        let app_name = app_of(r);
        let prog = program_json(programs, app_name.as_deref(), None, true);
        let addr = addr_of.get(&p).cloned().unwrap_or_default();
        let space = tabs_space(app, tabs, r);
        let pname = l.and_then(|l| l.labels.get(PANE_NAME_LABEL).cloned());
        seq += 1;
        agents.push(json!({
            "address": addr, "pane": key, "space": space.0, "space_name": space.1, "tab": space.2,
            "tab_index": 1, "tab_name": space.1, "status": state_word(r.state), "since": since(r),
            "app": app_name, "program": prog, "title": r.title, "pane_name": pname, "seq": seq,
            "pinned": false, "focused": false,
        }));
    }
    let focused_json = focused.filter(|p| app.panes.contains_key(p)).map(|p| {
        let (tid, sid, ..) = tab_of.get(&p).cloned().unwrap_or_default();
        let info = &app.panes[&p];
        let addr = addr_of.get(&p).cloned();
        let agent = rows.contains_key(&p).then(|| addr.clone());
        json!({"space": sid, "tab": tid, "pane": pane_key(&p), "terminal": addr, "shown": null,
               "agent": agent.flatten(), "cwd": (!info.cwd.is_empty()).then(|| info.cwd.clone()), "selection": null})
    });
    let machines = app
        .hosts_in_order()
        .into_iter()
        .map(|h| {
            json!({
                "name": if h.local { Value::Null } else { Value::from(h.name.clone()) },
                "layout": match h.state {
                    ConnState::Connected => "ready",
                    ConnState::Connecting => "loading",
                    _ => "unavailable",
                },
            })
        })
        .collect();
    let snap = DataSnapshot {
        generation,
        machines,
        spaces,
        agents,
        panes,
        terminals,
        focused: focused_json,
        keys: Vec::new(),
        settings: Map::new(),
        window: json!({"platform": "macos", "titlebar": "none", "buttons": false, "maximized": false,
                       "fullscreen": false, "active": true, "visible": true}),
        updates: mmux_herdr::api::data::default_updates(),
    };
    let addr = addr_of.into_iter().map(|(p, a)| (a, p)).collect();
    (snap, addr)
}

// ------------------------------------------------------------------------------------------------ frame JSON

/// Svg ids: each distinct `SvgPaths` gets one; its paths are sent once.
#[derive(Default)]
struct SvgTable {
    by_ptr: HashMap<usize, (Weak<SvgPaths>, u64)>,
    by_json: HashMap<String, u64>,
    sent: HashSet<u64>,
    next: u64,
}

impl SvgTable {
    /// `(id, paths JSON if not sent yet)`.
    fn id(&mut self, p: &Arc<SvgPaths>) -> (u64, Option<Value>) {
        let ptr = Arc::as_ptr(p) as usize;
        let id = match self.by_ptr.get(&ptr) {
            Some((w, id)) if w.upgrade().is_some_and(|x| Arc::ptr_eq(&x, p)) => *id,
            _ => {
                let j = serde_json::to_string(&**p).unwrap_or_default();
                let id = match self.by_json.get(&j) {
                    Some(id) => *id,
                    None => {
                        self.next += 1;
                        self.by_json.insert(j, self.next);
                        self.next
                    }
                };
                self.by_ptr.insert(ptr, (Arc::downgrade(p), id));
                id
            }
        };
        let paths = self
            .sent
            .insert(id)
            .then(|| serde_json::to_value(&**p).unwrap_or(Value::Null));
        (id, paths)
    }
}

fn frame_value(
    f: &Frame,
    svgs: &mut SvgTable,
    layout: Option<&str>,
    effects: &[mmux_herdr::Effect],
    diags: &[Diag],
) -> Value {
    let mut table = Map::new();
    let items: Vec<Value> = f
        .items
        .iter()
        .map(|it| match it {
            DisplayItem::Svg { rect, paths, tint, rotate_deg, opacity } => {
                let (id, fresh) = svgs.id(paths);
                if let Some(p) = fresh {
                    table.insert(id.to_string(), p);
                }
                json!({"t": "svg", "rect": rect, "svg_id": id, "tint": tint, "rotate_deg": rotate_deg, "opacity": opacity})
            }
            other => serde_json::to_value(other).unwrap_or(Value::Null),
        })
        .collect();
    json!({
        "layout": layout,
        "items": items,
        "svgs": table,
        "drag_regions": f.drag_regions,
        "cursor": f.cursor,
        "traffic_lights": f.traffic_lights,
        "traffic_lights_hidden": f.traffic_lights_hidden,
        "next_wake_ms": f.next_wake_ms,
        "effects": effects,
        "diags": diags,
    })
}

impl Running {
    /// One frame as JSON (see the module docs). `None` = the engine missed the frame.
    pub fn frame_json(&self, now_ms: u64) -> Option<String> {
        let now = self.clock.unwrap_or(now_ms);
        let late = self.late.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        self.handle.post(move |e| {
            let f = e.frame(now);
            let d = (
                f,
                e.layout_name().map(str::to_string),
                e.take_effects(),
                e.take_new_diags(),
                e.focused_handle(),
                terminal_chords(e),
            );
            late.lock().unwrap().push(d);
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(mmux_herdr::FRAME_TIMEOUT);
        let drawn: Vec<Drawn> = std::mem::take(&mut *self.late.lock().unwrap());
        let mut fx = Vec::new();
        let mut diags = Vec::new();
        let mut last = None;
        for (f, l, e, d, focus, keys) in drawn {
            fx.extend(e);
            diags.extend(d);
            last = Some((f, l, focus, keys));
        }
        self.bridge.toast_diags(&diags);
        let (frame, layout, focus, keys) = last?;
        fx.extend(self.bridge.take_app_effects());
        let mut t = self.svgs.lock().unwrap();
        let mut v = frame_value(&frame, &mut t, layout.as_deref(), &fx, &diags);
        v["focus"] = json!(focus);
        let mut sent = self.sent_keys.lock().unwrap();
        if sent.as_ref() != Some(&keys) {
            v["keys"] = json!(keys);
            *sent = Some(keys);
        }
        Some(v.to_string())
    }

    /// One input (`Input` JSON, `{t, v}`) → effects JSON array.
    pub fn input_json(&self, j: &str) -> Result<String, String> {
        let ev: Input = serde_json::from_str(j).map_err(|e| format!("bad input: {e}"))?;
        let mut fx = self.handle.input(ev);
        fx.extend(self.bridge.take_app_effects());
        Ok(serde_json::to_string(&fx).unwrap_or_else(|_| "[]".into()))
    }

    /// `{running, layout, theme, diags}`.
    pub fn state_json(&self) -> String {
        let (layout, theme, diags) = self
            .handle
            .call(
                |e| {
                    (
                        e.layout_name().map(str::to_string),
                        e.theme_name().map(str::to_string),
                        e.diags(),
                    )
                },
                Some(Duration::from_secs(2)),
            )
            .unwrap_or_default();
        json!({"running": true, "home": self.home, "layout": layout, "theme": theme, "diags": diags}).to_string()
    }

    pub fn resend_svgs(&self) {
        self.svgs.lock().unwrap().sent.clear();
        *self.sent_keys.lock().unwrap() = None;
    }
}

// ------------------------------------------------------------------------------------------------ C ABI

fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

unsafe fn arg<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        CStr::from_ptr(p).to_str().ok()
    }
}

unsafe fn set_err(err_out: *mut *mut c_char, msg: &str) {
    if !err_out.is_null() {
        *err_out = cs(msg).into_raw();
    }
}

fn guard<T>(dflt: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(dflt)
}

unsafe fn core_of<'a>(p: *mut MmuxCore) -> Option<&'a Core> {
    p.as_ref().map(|c| &c.core)
}

unsafe fn with_running(p: *mut MmuxCore) -> Option<Arc<Running>> {
    core_of(p).and_then(running)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_start(
    p: *mut MmuxCore,
    options_json: *const c_char,
    measure: Option<MeasureFn>,
    measure_ctx: *mut c_void,
    err_out: *mut *mut c_char,
) -> i32 {
    let Some(core) = core_of(p) else {
        return crate::capi::MMUX_ERR_INVALID_ARG;
    };
    if core.is_shutdown() {
        return crate::capi::MMUX_ERR_SHUTDOWN;
    }
    let opts = match arg(options_json).filter(|s| !s.trim().is_empty()) {
        None => StartOptions::default(),
        Some(j) => match serde_json::from_str::<StartOptions>(j) {
            Ok(o) => o,
            Err(e) => {
                set_err(err_out, &format!("bad options_json: {e}"));
                return crate::capi::MMUX_ERR_INVALID_ARG;
            }
        },
    };
    let m: Arc<dyn TextMeasure> = match measure {
        Some(f) => Arc::new(CMeasure {
            f,
            ctx: measure_ctx as usize,
        }),
        None => Arc::new(MonoMeasure),
    };
    guard(crate::capi::MMUX_ERR_INTERNAL, || {
        match start(core, opts, m) {
            Ok(()) => crate::capi::MMUX_OK,
            Err(e) => {
                set_err(err_out, &e);
                crate::capi::MMUX_ERR_INTERNAL
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_stop(p: *mut MmuxCore) -> i32 {
    let Some(core) = core_of(p) else {
        return crate::capi::MMUX_ERR_INVALID_ARG;
    };
    guard(crate::capi::MMUX_ERR_INTERNAL, || {
        stop(core);
        crate::capi::MMUX_OK
    })
}

unsafe fn engine_result(r: Option<Result<(), Vec<Diag>>>, err_out: *mut *mut c_char) -> i32 {
    match r {
        None => crate::capi::MMUX_ERR_NOT_FOUND,
        Some(Ok(())) => crate::capi::MMUX_OK,
        Some(Err(ds)) => {
            set_err(err_out, &diag_line(&ds));
            crate::capi::MMUX_ERR_INVALID_ARG
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_set_layout(
    p: *mut MmuxCore,
    name: *const c_char,
    err_out: *mut *mut c_char,
) -> i32 {
    let name = arg(name)
        .filter(|n| *n != "off" && !n.is_empty())
        .map(str::to_string);
    let r = guard(None, || with_running(p).map(|r| r.handle.set_layout(name)));
    engine_result(r, err_out)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_set_theme(
    p: *mut MmuxCore,
    name: *const c_char,
    err_out: *mut *mut c_char,
) -> i32 {
    let Some(name) = arg(name).map(str::to_string) else {
        return crate::capi::MMUX_ERR_INVALID_ARG;
    };
    let r = guard(None, || with_running(p).map(|r| r.handle.set_theme(name)));
    engine_result(r, err_out)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_reload(p: *mut MmuxCore, err_out: *mut *mut c_char) -> i32 {
    let r = guard(None, || with_running(p).map(|r| r.handle.reload()));
    engine_result(r, err_out)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_input(
    p: *mut MmuxCore,
    input_json: *const c_char,
) -> *mut c_char {
    let Some(j) = arg(input_json) else {
        return std::ptr::null_mut();
    };
    guard(std::ptr::null_mut(), || {
        match with_running(p).map(|r| r.input_json(j)) {
            Some(Ok(s)) => cs(&s).into_raw(),
            _ => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_frame(p: *mut MmuxCore, now_ms: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        match with_running(p).and_then(|r| r.frame_json(now_ms)) {
            Some(s) => cs(&s).into_raw(),
            None => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_state(p: *mut MmuxCore) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        let s = match with_running(p) {
            Some(r) => r.state_json(),
            None => json!({"running": false}).to_string(),
        };
        cs(&s).into_raw()
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_herdr_resend_svgs(p: *mut MmuxCore) {
    guard((), || {
        if let Some(r) = with_running(p) {
            r.resend_svgs();
        }
    })
}

/// A path inside the herdr home (tests).
pub fn home_path(r: &Running, rel: &str) -> PathBuf {
    Path::new(&r.home).join(rel)
}
