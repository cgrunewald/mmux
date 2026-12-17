//! Fixture mode (Z7 core part): fake hosts / sessions / panes / connectors from a JSON
//! file, played through the same code paths as live hosts — each host is an in-process
//! mmux-core `FakeDaemon` reached by `HostConn` over a `FakeConnector`; panes are spawned
//! with `pane.spawn`, their scripted output is pushed by the fake daemon and arrives
//! as DATA frames; layouts go through `Intent::Restore`; connect sheets through
//! `Intent::ConnectProgress` / `Effect::ConnectAnswer`.
//!
//! Schema (fixtures/three-hosts.json is the reference):
//! ```text
//! { "base": "<fixture file, relative to this one>"?,
//!   "viewport": {w,h,cell_w,cell_h}, "config": "<toml>"?,
//!   "hosts": [{name, local?, latency_ms?, state?: "connected"|"disconnected"|"failed",
//!              socket?: "<unix socket of a real/test daemon instead of a fake one>",
//!              connect?: {connector, steps:[{name,state}], prompt?, secret?, answer_steps?:[..]}}],
//!   "sessions": [{host, name, branch?, status?, workspace?: "<index or name>", attention?, cwd?}],
//!   "panes": {"<key>": {host, session?, cwd?, branch?, worktree?, program?, title?, status?, agent?,
//!                       kind?, ahead?, behind?, output?: "<text, \n → \r\n>", script?: [{after_ms, text}],
//!                       report?: "working|blocked|idle|done", app?, labels?: {k: v}}},
//!   "resources": [{host, kind, uri, branch?, staged?,
//!                  diff?: [{path, status?, added?, deleted?, hunks: [{header, lines: ["<+|-| ><new no?>|<text>"]}]}],
//!                  text?, mime?, url?, html?: "<page served at url>", view?: <plugin SDK view JSON>}],
//!   "workspaces": [{index, name, active_tab?, tabs: [{name, focused, zoomed?, layout}],
//!                   inspector?: {active?, tabs: [{host, kind, uri, title, pinned?, follow?}]}}],
//!   "picker": [{host, kind, title, path?, uri?}],
//!   "focus": "<pane key>"?, "workspace": "<index>"?, "agent": "<default ctl agent name>"?,
//!   "switches": {"<name>": [{close?: "<inspector tab title>", open?: {host, kind, uri, title},
//!                select?: "<tab title>", host?: "<name>", host_state?: "connected"|"reconnecting"|
//!                "disconnected"|"failed", pane?: "<key>", exit?: <code>, signal?: <n>, dead?: "<reason>"}]},
//!   // agents (harness/agents/CONTRACTS.md §6; fed by `crate::agents::load_fixture` through the same
//!   // intents as live hosts: AgentsSupport, AgentsList per host, then AgentEvent per script step)
//!   "agents": [{pane: "<key>", app?: "claude", label?, state: "working|blocked|idle|done",
//!               source?: "osc|hook|screen|process" (default osc), age_ms?, detail?}],
//!   "script": [{after_ms, pane: "<key>", state?, source?, detail?, gone?}],
//!   "legacy_hosts": ["<host name>"],   // these hosts get Support::Legacy (banner, rows legacy)
//!   "apps": [..] }   // fleet apps (harness/apps/CONTRACTS.md §12; schema at the top of `crate::apps`)
//! Switches are applied at run time with the test-only ctl command `fixture {"switch": "<name>"}`
//! (ui-test states the start-up fixture can't show: plugin tabs, A6 stale/dead/exited/reconnecting).
//! Hosts are ranked in the sidebar in fixture order; `connect.connector` (or `connector`)
//! labels a signed-out host (`corp · signed out`).
//! layout = {"pane": "<key>"} | {"split": "h"|"v", "ratios": [..], "children": [layout..]}
//! ```
//! `base`: the base fixture is loaded first (recursively) and this file is laid over it: objects
//! (`panes`, `switches`, `viewport`) merge key by key; arrays of named things replace the base entry
//! with the same identity (`hosts`/`picker` by name, `sessions` by host+name, `workspaces` by index,
//! `resources` by host+kind+uri) and append the rest; anything else replaces the base value.
//! Fixture pane ids are the fake daemon's (random): ui-tests address panes by `find`/fixture key.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mmux_core::conn::fake::{FakeConnector, FakeDaemon};
use mmux_core::conn::ConnectOpts;
use mmux_model::layout::{Axis, LayoutNode, PaneRef};
use mmux_model::store::{
    ConnState, ConnectStep, InspectorState, InspectorTab, Intent, PaneInfo, Persisted, PickerEntry,
    Resource, ResourceBody, Tab, TabId, Viewport, Window, WindowId, Workspace,
};
use mmux_model::view::Status;
use mmux_proto::ids::{HostId, SessionId};
use mmux_proto::methods::GitDiffResult;
use mmux_proto::model::{ChangeKind, DiffLine, FileDiff, Hunk, HunkId, LineKind, PaneKind};
use serde::Deserialize;
use serde_json::json;

use crate::core::{host_id_for, Inner};

#[derive(Debug, Clone, Deserialize)]
pub struct Fixture {
    #[serde(default)]
    pub viewport: Option<Vp>,
    #[serde(default)]
    pub config: Option<String>,
    pub hosts: Vec<FHost>,
    #[serde(default)]
    pub sessions: Vec<FSession>,
    #[serde(default)]
    pub panes: BTreeMap<String, FPane>,
    #[serde(default)]
    pub workspaces: Vec<FWorkspace>,
    #[serde(default)]
    pub focus: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub resources: Vec<FResource>,
    /// Default ctl agent name (requests without `agent`), e.g. `claude`.
    #[serde(default)]
    pub agent: Option<String>,
    /// Inspector picker catalog.
    #[serde(default)]
    pub picker: Vec<FPick>,
    /// Named run-time state switches (ctl `fixture`).
    #[serde(default)]
    pub switches: BTreeMap<String, Vec<FSwitch>>,
    /// Agents on fixture panes (harness/agents/CONTRACTS.md §6), read by `crate::agents::load_fixture`.
    #[serde(default)]
    pub agents: Option<serde_json::Value>,
    /// Agent state changes played at `after_ms` (`crate::agents::load_fixture`).
    #[serde(default)]
    pub script: Vec<serde_json::Value>,
    /// Hosts shown as legacy daemons (limited detection).
    #[serde(default)]
    pub legacy_hosts: Vec<String>,
    /// f52: agent session records on fixture panes (`crate::agent_sessions::load_fixture`). // f52
    #[serde(default)] // f52
    pub agent_sessions: Option<serde_json::Value>, // f52
    /// Fleet apps (harness/apps/CONTRACTS.md §12; schema in `crate::apps`), read by `crate::apps::load_fixture`.
    #[serde(default)]
    pub apps: Option<serde_json::Value>,
}

/// Read a fixture file, resolving `base` (see the module doc).
pub fn read_fixture(path: &Path) -> Result<serde_json::Value, String> {
    read_fixture_depth(path, 0)
}

fn read_fixture_depth(path: &Path, depth: u32) -> Result<serde_json::Value, String> {
    if depth > 8 {
        return Err(format!("fixture {}: `base` nested too deep", path.display()));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("fixture {}: {e}", path.display()))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("fixture {}: {e}", path.display()))?;
    let base = v.as_object_mut().and_then(|o| o.remove("base"));
    let Some(base) = base else { return Ok(v) };
    let name = base.as_str().ok_or_else(|| format!("fixture {}: `base` must be a file name", path.display()))?;
    let bp = path.parent().unwrap_or(Path::new(".")).join(name);
    let mut b = read_fixture_depth(&bp, depth + 1)?;
    overlay(&mut b, v);
    Ok(b)
}

/// Identity of an array element of `key` for `base` overlays.
fn identity(key: &str, e: &serde_json::Value) -> Option<String> {
    let f = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    match key {
        "hosts" | "picker" => Some(f("name") + &f("title")),
        "sessions" => Some(f("host") + "\0" + &f("name")),
        "workspaces" => Some(f("index")),
        "resources" => Some(f("host") + "\0" + &f("kind") + "\0" + &f("uri")),
        _ => None,
    }
}

fn overlay(base: &mut serde_json::Value, over: serde_json::Value) {
    use serde_json::Value;
    let (Value::Object(b), Value::Object(o)) = (base, over) else { return };
    for (k, v) in o {
        match (b.get_mut(&k), v) {
            (Some(Value::Object(bo)), Value::Object(oo)) if matches!(k.as_str(), "panes" | "switches" | "viewport") => {
                for (kk, vv) in oo {
                    bo.insert(kk, vv);
                }
            }
            (Some(Value::Array(ba)), Value::Array(oa)) if identity(&k, &Value::Null).is_some() => {
                for e in oa {
                    let id = identity(&k, &e);
                    match ba.iter().position(|x| identity(&k, x) == id) {
                        Some(n) => ba[n] = e,
                        None => ba.push(e),
                    }
                }
            }
            (_, v) => {
                b.insert(k, v);
            }
        }
    }
}

/// One step of a fixture switch; the set fields apply in field order.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FSwitch {
    /// Close the active workspace's inspector tab with this title.
    #[serde(default)]
    pub close: Option<String>,
    /// Open (and select) an inspector tab, as the picker / `inspector open` would.
    #[serde(default)]
    pub open: Option<FInspTab>,
    /// Select the inspector tab with this title.
    #[serde(default)]
    pub select: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub host_state: Option<String>,
    #[serde(default)]
    pub pane: Option<String>,
    /// The pane exited with this status (`pane.exited`).
    #[serde(default)]
    pub exit: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    /// The pane is gone on its host, for this reason.
    #[serde(default)]
    pub dead: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FPick {
    pub host: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub uri: Option<String>,
}

/// Inspector resource body played into the store (`Intent::ResourceLoaded`).
#[derive(Debug, Clone, Deserialize)]
pub struct FResource {
    pub host: String,
    pub kind: String,
    pub uri: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub staged: bool,
    #[serde(default)]
    pub diff: Option<Vec<FDiffFile>>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Page body served at `url` (an `mmux://host/path` URL) by the scheme handler.
    #[serde(default)]
    pub html: Option<String>,
    /// Plugin view (SDK view JSON) for `plugin:<plugin>.<view>` tabs.
    #[serde(default)]
    pub view: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FDiffFile {
    pub path: String,
    #[serde(default)]
    pub status: Option<ChangeKind>,
    /// numstat totals when `hunks` are elided (else counted from the lines).
    #[serde(default)]
    pub added: Option<u32>,
    #[serde(default)]
    pub deleted: Option<u32>,
    #[serde(default)]
    pub hunks: Vec<FHunk>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FHunk {
    pub header: String,
    /// `"+135|text"`, `"-|text"`, `" 134|text"`: kind marker, new-side line number, `|`, text.
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Vp {
    pub w: f64,
    pub h: f64,
    pub cell_w: f64,
    pub cell_h: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FHost {
    pub name: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub latency_ms: Option<u32>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub connect: Option<FConnect>,
    #[serde(default)]
    pub connector: Option<String>,
    /// Address for the connect sheet's `via` line.
    #[serde(default)]
    pub address: Option<String>,
    /// Connect to the daemon on this unix socket (local connector, no bootstrap) instead of a fake.
    #[serde(default)]
    pub socket: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FConnect {
    #[serde(default)]
    pub connector: Option<String>,
    pub steps: Vec<ConnectStep>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub secret: bool,
    /// Steps after the prompt was answered (then the host connects).
    #[serde(default)]
    pub answer_steps: Vec<ConnectStep>,
    /// m3: the prompt wants exactly this many digits.
    #[serde(default)]
    pub digits: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FSession {
    pub host: String,
    pub name: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub status: Status,
    /// Sidebar workspace (index or name).
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub attention: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FScript {
    pub after_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FPane {
    pub host: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub agent: bool,
    #[serde(default)]
    pub kind: Option<PaneKind>,
    #[serde(default)]
    pub ahead: Option<u32>,
    #[serde(default)]
    pub behind: Option<u32>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub script: Vec<FScript>,
    /// h16: what the pane's daemon would report for herdr (the fake daemon has no `pane.label.*`): OSC 7501
    /// `state` (`working|blocked|idle|done`), its `app`, and `hc label` labels (`agent.context`, …).
    #[serde(default)]
    pub report: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum FLayout {
    Pane {
        pane: String,
    },
    Split {
        split: String,
        #[serde(default)]
        ratios: Vec<f64>,
        children: Vec<FLayout>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct FTab {
    pub name: String,
    pub layout: FLayout,
    #[serde(default)]
    pub focused: Option<String>,
    #[serde(default)]
    pub zoomed: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FInspTab {
    pub host: String,
    pub kind: String,
    pub uri: String,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub follow: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FInspector {
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub tabs: Vec<FInspTab>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FWorkspace {
    pub index: String,
    pub name: String,
    #[serde(default)]
    pub active_tab: usize,
    #[serde(default)]
    pub tabs: Vec<FTab>,
    #[serde(default)]
    pub inspector: FInspector,
}

/// Live fixture state kept by the core.
pub struct FixtureRt {
    pub fx: Fixture,
    pub daemons: HashMap<HostId, FakeDaemon>,
    /// Hosts waiting behind a connect sheet.
    pub pending_connect: HashMap<HostId, FHost>,
    /// fixture pane key → pane ref.
    pub panes: BTreeMap<String, PaneRef>,
}

/// Normalise text for a terminal (`\n` → `\r\n`).
pub fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

pub fn load(i: &Arc<Inner>, path: &Path) -> Result<(), String> {
    let fx: Fixture = serde_json::from_value(read_fixture(path)?)
        .map_err(|e| format!("fixture {}: {e}", path.display()))?;
    if let Some(c) = &fx.config {
        *i.config_text.lock().unwrap() = Some(c.clone());
        i.apply(Intent::ConfigLoaded {
            file: format!("{}#config", path.display()),
            text: c.clone(),
        });
        crate::config_watch::load_ghostty(i);
    }
    let vp = fx.viewport.unwrap_or(Vp {
        w: 1480.0,
        h: 860.0,
        cell_w: 7.5,
        cell_h: 18.75,
    });
    i.apply(Intent::Viewport {
        window: 1,
        w: vp.w,
        h: vp.h,
        cell_w: vp.cell_w,
        cell_h: vp.cell_h,
    });
    {
        let mut rt = i.fixture.lock().unwrap();
        *rt = Some(FixtureRt {
            fx: fx.clone(),
            daemons: HashMap::new(),
            pending_connect: HashMap::new(),
            panes: BTreeMap::new(),
        });
    }
    // hosts
    for h in &fx.hosts {
        let id = host_id_for(&h.name);
        let state = h.state.as_deref().unwrap_or("connected");
        if let (Some(sock), "connected") = (&h.socket, state) {
            let c = mmux_core::connector::local::LocalConnector {
                socket: Some(sock.into()),
                mmuxd: Some("/usr/bin/false".into()),
            };
            let opts = ConnectOpts {
                initial_attempts: 1,
                bootstrap: None,
                ..Default::default()
            };
            crate::hosts::connect_host(i, h.name.clone(), h.local, Arc::new(c), opts, h.latency_ms, None);
        } else if state == "connected" {
            let d = new_daemon(id);
            i.fixture
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .daemons
                .insert(id, d.clone());
            let opts = ConnectOpts {
                initial_attempts: 1,
                ..Default::default()
            };
            crate::hosts::connect_host(
                i,
                h.name.clone(),
                h.local,
                Arc::new(FakeConnector::new(d.clone())),
                opts,
                h.latency_ms,
                Some(d),
            );
        } else {
            let st = if state == "failed" {
                ConnState::Failed
            } else {
                ConnState::Disconnected
            };
            i.apply(Intent::HostUpdate {
                host_id: id,
                name: h.name.clone(),
                state: st,
                latency_ms: None,
                local: h.local,
            });
            if let Some(c) = &h.connect {
                i.fixture
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .pending_connect
                    .insert(id, h.clone());
                i.apply(Intent::ConnectProgress {
                    host_id: id,
                    steps: c.steps.clone(),
                    prompt: c.prompt.clone(),
                    secret: c.secret,
                    digits: c.digits,
                });
                i.emit_event(json!({"type": "connector", "host": h.name, "steps": c.steps}));
            }
        }
    }
    // wait for connections (in-process: fast)
    let want: Vec<HostId> = fx
        .hosts
        .iter()
        .filter(|h| h.state.as_deref().unwrap_or("connected") == "connected")
        .map(|h| host_id_for(&h.name))
        .collect();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !want.iter().all(|h| i.host(h).is_some()) {
        if std::time::Instant::now() > deadline {
            return Err("fixture: fake hosts did not connect".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    seed_services(i, &fx);
    // sidebar rank = fixture order; connector label for signed-out hosts
    for (n, h) in fx.hosts.iter().enumerate() {
        let connector = h
            .connector
            .clone()
            .or_else(|| h.connect.as_ref().and_then(|c| c.connector.clone()));
        i.apply(Intent::HostMeta {
            host_id: host_id_for(&h.name),
            connector,
            order: Some(n as u32),
            address: h.address.clone(),
        });
    }
    // sessions
    for s in &fx.sessions {
        let hid = host_id_for(&s.host);
        let sid = match i.host(&hid) {
            Some(h) => {
                i.rt.block_on({
                    let i = i.clone();
                    let name = s.name.clone();
                    async move { i.ensure_session(&h, Some(&name)).await }
                })
                .unwrap_or_else(|_| SessionId::new())
            }
            None => SessionId::new(),
        };
        let mut info = crate::core::session_info(hid, sid, &s.name, s.branch.clone(), s.status);
        info.workspace = s.workspace.as_ref().map(|w| {
            fx.workspaces
                .iter()
                .find(|x| x.name == *w)
                .map(|x| x.index.clone())
                .unwrap_or_else(|| w.clone())
        });
        info.attention = s.attention.clone();
        info.cwd = s.cwd.clone();
        i.apply(Intent::SessionUpdate { session: info });
    }
    // panes
    let g = i.st.lock().unwrap().app.grid();
    let (cols, rows) = ((g.w.max(20)) as u16, (g.h.max(5)) as u16);
    for (key, p) in &fx.panes {
        let hid = host_id_for(&p.host);
        if i.host(&hid).is_none() {
            continue;
        }
        let kind = p.kind.unwrap_or_default();
        let r = i.rt.block_on({
            let i = i.clone();
            let sess = p.session.clone();
            let cwd = p.cwd.clone();
            async move {
                i.spawn_pane(hid, kind, cwd, vec![], cols, rows, sess.as_deref())
                    .await
            }
        });
        let (pref, mut info) = r.map_err(|e| format!("fixture pane {key}: {e}"))?;
        info.session_name = p.session.clone();
        info.cwd = p.cwd.clone().unwrap_or_default();
        info.branch = p.branch.clone();
        info.worktree = p.worktree.clone().or_else(|| p.cwd.clone());
        info.program = p.program.clone();
        info.title = p.title.clone().unwrap_or_default();
        info.status = p.status;
        info.agent = p.agent;
        info.ahead = p.ahead;
        info.behind = p.behind;
        i.apply(Intent::PaneUpdate { pane: pref, info });
        let d = i
            .fixture
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .daemons
            .get(&hid)
            .cloned();
        if let Some(d) = d {
            // clear the fake shell's prompt, then the scripted screen
            let mut out = String::from("\x1b[H\x1b[2J");
            if let Some(o) = &p.output {
                out.push_str(&crlf(o));
            }
            d.pane_output(pref.pane_id, out.as_bytes());
            for s in &p.script {
                let d = d.clone();
                let t = crlf(&s.text);
                let after = Duration::from_millis(s.after_ms);
                i.spawn(async move {
                    tokio::time::sleep(after).await;
                    d.pane_output(pref.pane_id, t.as_bytes());
                });
            }
        }
        i.fixture
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .panes
            .insert(key.clone(), pref);
    }
    // layout → Restore
    let refs = i.fixture.lock().unwrap().as_ref().unwrap().panes.clone();
    let mut workspaces = BTreeMap::new();
    let mut next = 10_000u64;
    for w in &fx.workspaces {
        let mut tabs = Vec::new();
        for t in &w.tabs {
            let Some(layout) = build_layout(&t.layout, &refs) else {
                continue;
            };
            let leaves = layout.leaves();
            let focused = t
                .focused
                .as_ref()
                .and_then(|k| refs.get(k))
                .copied()
                .unwrap_or(leaves[0]);
            next += 1;
            tabs.push(Tab {
                id: TabId(next),
                name: t.name.clone(),
                layout,
                focused,
                zoomed: t.zoomed.as_ref().and_then(|k| refs.get(k)).copied(),
                mru: vec![focused],
            });
        }
        let insp = InspectorState {
            active: w.inspector.active,
            tabs: w
                .inspector
                .tabs
                .iter()
                .map(|t| InspectorTab {
                    resource: Resource {
                        host_id: host_id_for(&t.host),
                        kind: t.kind.clone(),
                        uri: t.uri.clone(),
                    },
                    title: t.title.clone(),
                    pinned: t.pinned,
                    follow: t.follow,
                    cursor: None,
                })
                .collect(),
            diff_layout: String::new(),
        };
        workspaces.insert(
            w.index.clone(),
            Workspace {
                index: w.index.clone(),
                name: w.name.clone(),
                tabs,
                active_tab: w.active_tab,
                last_focused: 0,
                inspector: insp,
            },
        );
    }
    let cur = fx
        .workspace
        .clone()
        .or_else(|| fx.workspaces.first().map(|w| w.index.clone()))
        .unwrap_or_else(|| "1".into());
    let p = Persisted {
        version: 1,
        workspaces,
        windows: vec![Window {
            id: WindowId(1),
            workspace: cur,
            previous_workspace: None,
            viewport: Viewport {
                w: vp.w,
                h: vp.h,
                cell_w: vp.cell_w,
                cell_h: vp.cell_h,
            },
        }],
        next_id: next + 1,
        web_panes: Default::default(),
        sidebar_foot: Default::default(), // GH #28: Agents (scenarios switch with `sidebar footer hosts`)
        sidebar_foot_h: None,
    };
    // inspector resource bodies (before Restore, which opens every restored tab: a body
    // already here stays when the live load can't serve it)
    for r in &fx.resources {
        if let Some(body) = resource_body(r) {
            i.apply(Intent::ResourceLoaded {
                host_id: host_id_for(&r.host),
                kind: r.kind.clone(),
                uri: r.uri.clone(),
                body,
            });
        }
    }
    i.apply(Intent::Restore {
        json: serde_json::to_string(&p).map_err(|e| e.to_string())?,
    });
    i.apply(Intent::Viewport {
        window: 1,
        w: vp.w,
        h: vp.h,
        cell_w: vp.cell_w,
        cell_h: vp.cell_h,
    });
    if let Some(f) = fx.focus.as_ref().and_then(|k| refs.get(k)) {
        i.apply(Intent::Focus { pane: *f });
    }
    // inspector picker catalog
    if !fx.picker.is_empty() {
        let entries = fx
            .picker
            .iter()
            .map(|p| PickerEntry {
                host_id: host_id_for(&p.host),
                kind: p.kind.clone(),
                uri: p.uri.clone().unwrap_or_else(|| p.title.clone()),
                title: p.title.clone(),
                path: p.path.clone(),
            })
            .collect();
        i.apply(Intent::PickerCatalog { entries });
    }
    crate::agents::load_fixture(i, fx.agents.as_ref(), &fx.script, &fx.legacy_hosts, &refs);
    crate::agent_sessions::load_fixture(i, fx.agent_sessions.as_ref(), &refs); // f52
    crate::apps::load_fixture(i, fx.apps.as_ref());
    Ok(())
}

/// B1: give each fake host the repos, worktrees, diffs and files the fixture shows, so
/// git actions (stage, discard, unstage), nvim and file/log/PR tabs work in fixture mode
/// instead of failing with "no worktree at …".
pub fn seed_services(i: &Arc<Inner>, fx: &Fixture) {
    let daemons = i
        .fixture
        .lock()
        .unwrap()
        .as_ref()
        .map(|f| f.daemons.clone())
        .unwrap_or_default();
    for (hid, d) in &daemons {
        let host = fx
            .hosts
            .iter()
            .find(|h| host_id_for(&h.name) == *hid)
            .map(|h| h.name.clone())
            .unwrap_or_default();
        seed_host(i, d, *hid, &host, fx);
    }
}

fn seed_host(i: &Arc<Inner>, d: &FakeDaemon, hid: HostId, host: &str, fx: &Fixture) {
    use mmux_proto::ids::{RepoId, WorktreeId};
    use mmux_proto::model::{Repo, Worktree};
    let mut g = d.svc.lock().unwrap();
    let ensure_wt = |g: &mut mmux_core::conn::fake::FakeServices,
                     path: &str,
                     branch: Option<String>|
     -> WorktreeId {
        if let Some(w) = g.worktrees.iter().find(|w| w.path == path) {
            return w.id;
        }
        // `~/src/mmux.worktrees/feat-fanout` belongs to the repo `~/src/mmux`
        let repo_path = match path.split_once(".worktrees/") {
            Some((r, _)) => r.to_string(),
            None => path.to_string(),
        };
        let repo = match g.repos.iter().find(|r| r.path == repo_path) {
            Some(r) => r.id,
            None => {
                let r = Repo {
                    id: RepoId::new(),
                    path: repo_path.clone(),
                    name: repo_path.rsplit('/').next().unwrap_or("").into(),
                    remotes: vec![],
                };
                let id = r.id;
                g.repos.push(r);
                id
            }
        };
        let w = Worktree {
            id: WorktreeId::new(),
            repo_id: repo,
            path: path.into(),
            branch,
            is_main: repo_path == path,
            ..Default::default()
        };
        let id = w.id;
        g.worktrees.push(w);
        g.diffs.entry(id).or_default();
        id
    };
    for r in fx.resources.iter().filter(|r| r.host == host) {
        match resource_body(r) {
            Some(ResourceBody::Diff {
                diff,
                branch,
                staged,
                stats,
            }) => {
                let id = ensure_wt(&mut g, &r.uri, branch);
                let e = g.diffs.entry(id).or_default();
                if staged {
                    e.1 = diff;
                } else {
                    e.0 = diff;
                }
                if !stats.is_empty() {
                    i.svc
                        .diff_stats
                        .lock()
                        .unwrap()
                        .entry((hid, r.uri.clone()))
                        .or_default()
                        .extend(stats);
                }
            }
            Some(ResourceBody::Text { mime, text }) => {
                g.files.insert(r.uri.clone(), (mime, text.into_bytes()));
            }
            _ => {}
        }
    }
    // every pane's worktree exists (clean when the fixture shows no diff: "No changes")
    for p in fx.panes.values().filter(|p| p.host == host) {
        // (a worktree given as a daemon id is the test's own; only paths are seeded)
        if let Some(w) = p
            .worktree
            .clone()
            .or_else(|| p.cwd.clone())
            .filter(|w| w.parse::<WorktreeId>().is_err())
        {
            ensure_wt(&mut g, &w, p.branch.clone());
        }
    }
    // R3 N13: a session's cwd is its worktree (on its branch), so a pane opened for it starts there
    for sn in fx.sessions.iter().filter(|s| s.host == host) {
        if let (Some(cwd), Some(_)) = (&sn.cwd, &sn.branch) {
            ensure_wt(&mut g, cwd, sn.branch.clone());
        }
    }
}

/// Fixture resource → store body.
pub fn resource_body(r: &FResource) -> Option<ResourceBody> {
    if let Some(files) = &r.diff {
        let mut stats = BTreeMap::new();
        let files = files
            .iter()
            .map(|f| {
                let hunks: Vec<Hunk> = f.hunks.iter().map(|h| parse_hunk(&f.path, h)).collect();
                if f.added.is_some() || f.deleted.is_some() {
                    let count = |k: LineKind| {
                        hunks
                            .iter()
                            .flat_map(|h| &h.lines)
                            .filter(|l| l.kind == k)
                            .count() as u32
                    };
                    stats.insert(
                        f.path.clone(),
                        (
                            f.added.unwrap_or_else(|| count(LineKind::Add)),
                            f.deleted.unwrap_or_else(|| count(LineKind::Del)),
                        ),
                    );
                }
                FileDiff {
                    path: f.path.clone(),
                    old_path: None,
                    status: f.status.unwrap_or_default(),
                    binary: false,
                    hunks,
                }
            })
            .collect();
        return Some(ResourceBody::Diff {
            diff: GitDiffResult {
                files,
                next_cursor: None,
            },
            branch: r.branch.clone(),
            staged: r.staged,
            stats,
        });
    }
    if let Some(v) = &r.view {
        return Some(ResourceBody::Plugin { view: v.clone() });
    }
    if let Some(t) = &r.text {
        return Some(ResourceBody::Text {
            mime: r.mime.clone().unwrap_or_else(|| "text/plain".into()),
            text: t.clone(),
        });
    }
    r.url.as_ref().map(|u| ResourceBody::Page {
        url: u.clone(),
        rev: 0,
    })
}

/// `@@ -a,b +c,d @@ ctx` + compact lines → proto hunk. Fixture hunks are elided excerpts
/// (mock), so only the given new-side numbers are kept; old-side numbers stay unknown.
pub fn parse_hunk(path: &str, h: &FHunk) -> Hunk {
    let nums: Vec<u32> = h
        .header
        .trim_start_matches("@@")
        .split("@@")
        .next()
        .unwrap_or("")
        .split_whitespace()
        .flat_map(|t| {
            t.trim_start_matches(['-', '+'])
                .split(',')
                .map(|n| n.parse().unwrap_or(0))
                .collect::<Vec<u32>>()
        })
        .collect();
    let (old_start, old_lines, new_start, new_lines) = match nums.as_slice() {
        [a, b, c, d] => (*a, *b, *c, *d),
        [a, c] => (*a, 1, *c, 1),
        _ => (0, 0, 0, 0),
    };
    // S→R1: old-side numbers. Fixture hunks are elided excerpts with explicit new-side
    // numbers, so a context line's old number is its new number shifted by the running
    // (old − new) offset; a deletion is the line after the previous old line.
    let mut delta = old_start as i64 - new_start as i64;
    let mut last_old = old_start as i64 - 1;
    let lines: Vec<DiffLine> = h
        .lines
        .iter()
        .map(|l| {
            let mut ch = l.chars();
            let kind = match ch.next() {
                Some('+') => LineKind::Add,
                Some('-') => LineKind::Del,
                _ => LineKind::Ctx,
            };
            let rest = ch.as_str();
            let (no, text) = rest.split_once('|').unwrap_or(("", rest));
            let new_no = no.trim().parse::<u32>().ok();
            let old_no = match kind {
                _ if old_start == 0 => None,
                LineKind::Add => {
                    delta -= 1;
                    None
                }
                LineKind::Del => {
                    last_old += 1;
                    delta += 1;
                    Some(last_old as u32)
                }
                LineKind::Ctx => {
                    last_old = new_no.map(|n| n as i64 + delta).unwrap_or(last_old + 1);
                    Some(last_old.max(1) as u32)
                }
            };
            DiffLine {
                kind,
                old_no,
                new_no: if kind == LineKind::Del { None } else { new_no },
                text: text.to_string(),
            }
        })
        .collect();
    Hunk {
        id: HunkId::compute(path, &h.header, &lines),
        header: h.header.clone(),
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines,
    }
}

fn new_daemon(id: HostId) -> FakeDaemon {
    let mut d = FakeDaemon::default();
    d.host_id = id;
    d
}

fn build_layout(l: &FLayout, refs: &BTreeMap<String, PaneRef>) -> Option<LayoutNode> {
    match l {
        FLayout::Pane { pane } => refs.get(pane).map(|p| LayoutNode::leaf(*p)),
        FLayout::Split {
            split,
            ratios,
            children,
        } => {
            let kids: Vec<LayoutNode> = children
                .iter()
                .filter_map(|c| build_layout(c, refs))
                .collect();
            match kids.len() {
                0 => None,
                1 => kids.into_iter().next(),
                n => {
                    let mut r: Vec<f64> = if ratios.len() == n {
                        ratios.clone()
                    } else {
                        vec![1.0 / n as f64; n]
                    };
                    let sum: f64 = r.iter().sum();
                    r.iter_mut().for_each(|x| *x /= sum);
                    Some(LayoutNode::Split {
                        dir: if split == "v" { Axis::V } else { Axis::H },
                        ratios: r,
                        children: kids,
                        accordion: false,
                    })
                }
            }
        }
    }
}

/// Fixture connector: time per answer step.
pub const CONNECT_STEP_MS: u64 = 450;

/// Connect sheet answered for a fixture host: play the answer steps, then connect it.
pub fn connect_answer(i: &Arc<Inner>, host_id: HostId, _text: String) {
    let h = i
        .fixture
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|f| f.pending_connect.remove(&host_id));
    let Some(h) = h else { return };
    let c = h.connect.clone().unwrap();
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let mut steps = c.steps.clone();
        for s in steps.iter_mut() {
            if s.state == "active" {
                s.state = "done".into();
            }
        }
        for s in &c.answer_steps {
            let Some(i) = w.upgrade() else { return };
            steps.push(ConnectStep {
                name: s.name.clone(),
                state: "active".into(),
                detail: None,
            });
            i.apply(Intent::ConnectProgress {
                host_id,
                steps: steps.clone(),
                prompt: None,
                secret: false,
                digits: None,
            });
            // m3: slow enough to read each step (a real connector takes seconds)
            tokio::time::sleep(Duration::from_millis(CONNECT_STEP_MS)).await;
            if let Some(last) = steps.last_mut() {
                last.state = s.state.clone();
            }
        }
        let Some(i) = w.upgrade() else { return };
        i.apply(Intent::ConnectProgress {
            host_id,
            steps,
            prompt: None,
            secret: false,
            digits: None,
        });
        let d = new_daemon(host_id);
        i.fixture
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .daemons
            .insert(host_id, d.clone());
        let opts = ConnectOpts {
            initial_attempts: 1,
            ..Default::default()
        };
        crate::hosts::connect_host(
            &i,
            h.name.clone(),
            h.local,
            Arc::new(FakeConnector::new(d.clone())),
            opts,
            h.latency_ms,
            Some(d),
        );
    });
}

/// `mmux://host/path` served from a fixture resource's `html` (fixture mode only).
pub fn scheme_body(i: &Inner, url: &str) -> Option<crate::types::SchemeResponse> {
    let g = i.fixture.lock().unwrap();
    let rt = g.as_ref()?;
    let want = url.split(['?', '#']).next().unwrap_or(url);
    let r = rt
        .fx
        .resources
        .iter()
        .find(|r| r.html.is_some() && r.url.as_deref() == Some(want))?;
    Some(crate::types::SchemeResponse {
        status: 200,
        mime: "text/html".into(),
        body: r.html.clone()?.into_bytes(),
    })
}

/// A fixture pane got a new size: repaint its scripted screen, like a program redrawing
/// on SIGWINCH (otherwise lines clipped at the old width stay clipped; mock `focus`).
pub fn redraw_on_resize(i: &Arc<Inner>, pane: PaneRef) {
    let (d, out) = {
        let g = i.fixture.lock().unwrap();
        let Some(rt) = g.as_ref() else { return };
        let Some((key, _)) = rt.panes.iter().find(|(_, p)| **p == pane) else {
            return;
        };
        let Some(o) = rt.fx.panes.get(key).and_then(|p| p.output.clone()) else {
            return;
        };
        let Some(d) = rt.daemons.get(&pane.host_id).cloned() else {
            return;
        };
        (d, o)
    };
    let cols =
        i.st.lock()
            .unwrap()
            .app
            .view()
            .windows
            .iter()
            .flat_map(|w| w.panes.iter())
            .find(|p| p.pane == pane)
            .map(|p| p.cols as usize);
    let out = match cols {
        Some(c) => clip_nowrap(&out, c),
        None => out,
    };
    let mut s = String::from("\x1b[H\x1b[2J");
    s.push_str(&crlf(&out));
    d.pane_output(pane.pane_id, s.as_bytes());
}

/// Scripted screens that turn autowrap off (`ESC[?7l`, an editor's nowrap view) are clipped
/// at `cols` like the program would draw them; otherwise the emulator stacks every
/// overflowing char into the last column (`self.cap {` → `self.{`). Escapes pass through.
pub fn clip_nowrap(text: &str, cols: usize) -> String {
    if !text.contains("\x1b[?7l") || cols == 0 {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let (mut w, mut it) = (0usize, line.chars().peekable());
        while let Some(c) = it.next() {
            if c == '\x1b' {
                out.push(c);
                // CSI: ESC [ params final(0x40..=0x7e); other escapes: ESC + one char
                if it.peek() == Some(&'[') {
                    out.push(it.next().unwrap());
                    for d in it.by_ref() {
                        out.push(d);
                        if ('\x40'..='\x7e').contains(&d) {
                            break;
                        }
                    }
                } else if let Some(d) = it.next() {
                    out.push(d);
                }
                continue;
            }
            if c == '\r' || w < cols {
                out.push(c);
            }
            if c != '\r' {
                w += 1;
            }
        }
    }
    out
}

/// ctl `fixture {"switch": name}`: apply a named fixture switch through the same intents
/// the live paths use (InspectorOpen / HostUpdate / PaneExited / PaneUpdate).
pub fn switch(i: &Arc<Inner>, name: &str) -> Result<serde_json::Value, String> {
    let (steps, panes, hosts) = {
        let g = i.fixture.lock().unwrap();
        let rt = g.as_ref().ok_or("fixture: not in fixture mode")?;
        let steps = rt.fx.switches.get(name).cloned().ok_or_else(|| {
            format!(
                "fixture: no switch `{name}` (have: {})",
                rt.fx
                    .switches
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        (steps, rt.panes.clone(), rt.fx.hosts.clone())
    };
    let tab_index = |title: &str| -> Result<usize, String> {
        let st = i.st.lock().unwrap();
        st.app
            .workspace()
            .and_then(|w| w.inspector.tabs.iter().position(|t| t.title == title))
            .ok_or_else(|| format!("fixture: no inspector tab `{title}`"))
    };
    for s in &steps {
        // closing a tab that an earlier switch already closed is fine (switches chain)
        if let Some(index) = s.close.as_deref().and_then(|t| tab_index(t).ok()) {
            i.apply(Intent::InspectorClose { index });
        }
        if let Some(t) = &s.open {
            i.apply(Intent::InspectorOpen {
                host_id: host_id_for(&t.host),
                kind: t.kind.clone(),
                uri: t.uri.clone(),
                title: Some(t.title.clone()),
            });
        }
        if let Some(t) = &s.select {
            let index = tab_index(t)?;
            i.apply(Intent::InspectorSelect { index });
        }
        if let (Some(h), Some(state)) = (&s.host, &s.host_state) {
            let fh = hosts
                .iter()
                .find(|x| x.name == *h)
                .ok_or_else(|| format!("fixture: no host `{h}`"))?;
            let st = match state.as_str() {
                "connected" => ConnState::Connected,
                "connecting" => ConnState::Connecting,
                "reconnecting" => ConnState::Reconnecting,
                "disconnected" => ConnState::Disconnected,
                "failed" => ConnState::Failed,
                o => return Err(format!("fixture: bad host_state `{o}`")),
            };
            i.apply(Intent::HostUpdate {
                host_id: host_id_for(h),
                name: h.clone(),
                state: st,
                latency_ms: fh.latency_ms,
                local: fh.local,
            });
        }
        if let Some(k) = &s.pane {
            let p = *panes
                .get(k)
                .ok_or_else(|| format!("fixture: no pane `{k}`"))?;
            let info = i.st.lock().unwrap().app.panes.get(&p).cloned();
            if let Some(mut info) = info {
                if s.exit.is_some() || s.signal.is_some() {
                    info.exit_code = s.exit;
                    info.exit_signal = s.signal;
                    i.apply(Intent::PaneUpdate {
                        pane: p,
                        info: info.clone(),
                    });
                    i.apply(Intent::PaneExited { pane: p });
                }
                if let Some(r) = &s.dead {
                    info.dead = Some(r.clone());
                    i.apply(Intent::PaneUpdate { pane: p, info });
                }
            }
        }
    }
    Ok(json!({"switch": name, "steps": steps.len()}))
}

/// Pane infos for tests.
pub fn info_of(i: &Inner, key: &str) -> Option<(PaneRef, PaneInfo)> {
    let r = *i.fixture.lock().unwrap().as_ref()?.panes.get(key)?;
    let info = i.st.lock().unwrap().app.panes.get(&r).cloned()?;
    Some((r, info))
}

/// R2 N9: reopen a signed-out fixture host's connect sheet (after Esc / cancel).
pub fn reopen_connect(i: &Arc<Inner>, host_id: HostId) -> bool {
    let h = i
        .fixture
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|f| f.pending_connect.get(&host_id).cloned());
    let Some(c) = h.as_ref().and_then(|h| h.connect.clone()) else {
        return false;
    };
    i.apply(Intent::ConnectProgress {
        host_id,
        steps: c.steps.clone(),
        prompt: c.prompt.clone(),
        secret: c.secret,
        digits: c.digits,
    });
    true
}
