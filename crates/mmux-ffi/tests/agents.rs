//! a09: the app's per-host agent feed (harness/agents/CONTRACTS.md §3 versioning, §6, §8).
//!
//! Two in-process test daemons on unix sockets (fixture hosts with `socket`): `atlas` has the
//! `agents` cap (Full), `oldbox` only answers `pane.label.list` (an h10 daemon → Legacy). Each runs
//! a "fake claude --osc": atlas reports it in `agent.list` / `agent.state` (source osc), oldbox as
//! the pane's OSC 7501 `agent_status`. Plus the agents fixture loaded to a golden view.

mod common;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::until;
use mmux_ffi::{Core, CoreMode, Observer};
use mmux_proto::agents::{AgentConfigureResult, AgentInfo, AgentListResult, AgentSource, AgentState, AgentStateEvent};
use mmux_proto::envelope::{Envelope, Event, Response};
use mmux_proto::error::{ErrorCode, RpcError};
use mmux_proto::frame::{Frame, FrameKind};
use mmux_proto::handshake::{caps, Welcome, PROTO_VERSION};
use mmux_proto::ids::{HostId, PaneId};
use mmux_proto::ChannelId;
use mmux_proto::labels::{AgentStatus, PaneLabelListResult, PaneLabels};
use mmux_proto::methods::{Empty, SessionListResult};
use mmux_proto::value::to_value;
use serde_json::{json, Value};

// ------------------------------------------------------------ test daemon

#[derive(Default)]
struct DState {
    /// (method, params as JSON)
    calls: Vec<(String, Value)>,
    agents: Vec<AgentInfo>,
    rev: u64,
    labels: Vec<PaneLabels>,
    conns: Vec<Arc<Mutex<UnixStream>>>,
}

/// A daemon that speaks just enough mmux-proto: hello, host.subscribe, session.list, and
/// `agent.*` (when `full`) or `pane.label.list` (legacy). Everything else: unknown_method.
#[derive(Clone)]
struct TestDaemon {
    full: bool,
    host_id: HostId,
    st: Arc<Mutex<DState>>,
    refuse: Arc<AtomicBool>,
}

impl TestDaemon {
    fn start(sock: &Path, full: bool) -> TestDaemon {
        let d = TestDaemon { full, host_id: HostId::new(), st: Arc::default(), refuse: Arc::default() };
        let l = UnixListener::bind(sock).unwrap();
        let me = d.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { return };
                if me.refuse.load(Ordering::SeqCst) {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                    continue;
                }
                let w = Arc::new(Mutex::new(s.try_clone().unwrap()));
                me.st.lock().unwrap().conns.push(w.clone());
                let me = me.clone();
                std::thread::spawn(move || me.serve(s, w));
            }
        });
        d
    }

    fn serve(&self, mut r: UnixStream, w: Arc<Mutex<UnixStream>>) {
        loop {
            let mut len = [0u8; 4];
            if r.read_exact(&mut len).is_err() {
                return;
            }
            let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
            if r.read_exact(&mut buf).is_err() {
                return;
            }
            let Ok(kind) = FrameKind::try_from(buf[0]) else { continue };
            let ch = ChannelId(u32::from_be_bytes(buf[1..5].try_into().unwrap()));
            let f = Frame::new(kind, ch, buf[5..].to_vec());
            let Ok(Envelope::Request(req)) = f.envelope() else { continue };
            let params = serde_json::to_value(&req.params).unwrap_or(Value::Null);
            self.st.lock().unwrap().calls.push((req.method.clone(), params));
            let ok = |v: mmux_proto::Value| Response::ok_raw(req.id, v);
            let resp = match req.method.as_str() {
                "hello" => {
                    let mut c = vec![];
                    if self.full {
                        c.push(caps::AGENTS.to_string());
                    }
                    ok(to_value(&Welcome {
                        proto: PROTO_VERSION,
                        daemon_version: "0.1.0-test".into(),
                        host_id: self.host_id,
                        os: "linux".into(),
                        arch: "x86_64".into(),
                        caps: c,
                        ghostty_rev: "test".into(),
                    })
                    .unwrap())
                }
                "host.subscribe" => ok(to_value(&Empty {}).unwrap()),
                "session.list" => ok(to_value(&SessionListResult { sessions: vec![] }).unwrap()),
                "agent.configure" if self.full => ok(to_value(&AgentConfigureResult { apps: vec!["claude".into()] }).unwrap()),
                "agent.list" if self.full => {
                    let s = self.st.lock().unwrap();
                    ok(to_value(&AgentListResult { agents: s.agents.clone(), rev: s.rev }).unwrap())
                }
                "pane.label.list" if !self.full => {
                    ok(to_value(&PaneLabelListResult { panes: self.st.lock().unwrap().labels.clone() }).unwrap())
                }
                m => Response::err(req.id, RpcError::new(ErrorCode::UnknownMethod, m)),
            };
            let b = Frame::ctrl(&Envelope::Response(resp)).unwrap().to_bytes().unwrap();
            if w.lock().unwrap().write_all(&b).is_err() {
                return;
            }
        }
    }

    fn emit(&self, topic: &str, data: &impl serde::Serialize) {
        let e = Event { topic: topic.into(), data: to_value(data).unwrap() };
        let b = Frame::ctrl(&Envelope::Event(e)).unwrap().to_bytes().unwrap();
        for c in &self.st.lock().unwrap().conns {
            let _ = c.lock().unwrap().write_all(&b);
        }
    }

    /// Network loss: every live connection closes (the client reconnects).
    fn drop_connections(&self) {
        for c in self.st.lock().unwrap().conns.drain(..) {
            let _ = c.lock().unwrap().shutdown(std::net::Shutdown::Both);
        }
    }

    /// The daemon goes away for good.
    fn stop(&self) {
        self.refuse.store(true, Ordering::SeqCst);
        self.drop_connections();
    }

    fn calls(&self, m: &str) -> Vec<Value> {
        self.st.lock().unwrap().calls.iter().filter(|(x, _)| x == m).map(|(_, v)| v.clone()).collect()
    }
}

// ------------------------------------------------------------ core + observer

/// Records the agent callbacks the way Swift gets them (capi: `mmux-event:<kind>?<json>`).
#[derive(Default)]
struct Obs {
    alerts: Mutex<Vec<Value>>,
    badges: Mutex<Vec<Option<String>>>,
}

impl Observer for Obs {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
    fn on_agent_alert(&self, j: &str) {
        self.alerts.lock().unwrap().push(serde_json::from_str(j).unwrap());
    }
    fn on_dock_badge(&self, t: Option<&str>) {
        self.badges.lock().unwrap().push(t.map(str::to_string));
    }
}

struct H {
    core: Arc<Core>,
    obs: Arc<Obs>,
    dir: tempfile::TempDir,
}

fn start(mode: CoreMode, dir: tempfile::TempDir) -> H {
    let obs = Arc::new(Obs::default());
    let core = Arc::new(Core::new(dir.path().join("cfg"), dir.path().join("data"), mode, obs.clone()).expect("core"));
    H { core, obs, dir }
}

// ------------------------------------------------------------ helpers

fn agents(h: &H) -> Value {
    h.core.ctl(json!({"cmd": "agents", "args": {"json": true}}))["result"].clone()
}

fn row(h: &H, pane: PaneId) -> Option<Value> {
    agents(h)["agents"].as_array().unwrap().iter().find(|r| r["key"].as_str().unwrap_or("").ends_with(&pane.to_string())).cloned()
}

fn alert_events(h: &H) -> usize {
    h.core.recent_events().iter().filter(|e| e["type"] == "agent_alert").count()
}

fn sock(dir: &Path, n: &str) -> PathBuf {
    let p = dir.join(n);
    if p.as_os_str().len() < 100 {
        return p;
    }
    PathBuf::from(format!("/tmp/mmux-a09-{}-{n}", std::process::id()))
}

fn claude(pane: PaneId, state: AgentState, seq: u64) -> AgentInfo {
    AgentInfo {
        pane,
        address: "t1".into(),
        app: "claude".into(),
        label: "Claude Code".into(),
        state,
        source: AgentSource::Osc,
        seq,
        ..Default::default()
    }
}

// ------------------------------------------------------------ the feed

#[test]
fn full_and_legacy_daemons_feed_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let (sa, sb) = (sock(dir.path(), "a.sock"), sock(dir.path(), "b.sock"));
    let _ = (std::fs::remove_file(&sa), std::fs::remove_file(&sb));
    let atlas = TestDaemon::start(&sa, true);
    let oldbox = TestDaemon::start(&sb, false);
    // fake claude --osc on each
    let (p1, p2, p3) = (PaneId::new(), PaneId::new(), PaneId::new());
    {
        let mut s = atlas.st.lock().unwrap();
        s.agents = vec![claude(p1, AgentState::Working, 1)];
        s.rev = 1;
    }
    oldbox.st.lock().unwrap().labels = vec![PaneLabels {
        pane: p2,
        address: "t1".into(),
        agent_status: Some(AgentStatus { state: AgentState::Working, app: Some("claude".into()), at: 1 }),
        ..Default::default()
    }];
    // config.toml (watched: no `config` in the fixture)
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("config.toml"), "[agents.programs.claude]\nblocked = [\"Do you want to proceed?\"]\n").unwrap();
    let fx = dir.path().join("fx.json");
    std::fs::write(
        &fx,
        json!({"hosts": [{"name": "atlas", "socket": sa}, {"name": "oldbox", "socket": sb}]}).to_string(),
    )
    .unwrap();
    let h = start(CoreMode::fixture(fx.display().to_string()).with_ctl(None, false), dir);

    // 1. both agents show up, with the right legacy flag
    until("both agents", Duration::from_secs(10), || row(&h, p1).is_some() && row(&h, p2).is_some());
    let (r1, r2) = (row(&h, p1).unwrap(), row(&h, p2).unwrap());
    assert_eq!((r1["host"].as_str(), r1["app"].as_str(), r1["legacy"].as_bool()), (Some("atlas"), Some("claude"), Some(false)), "{r1}");
    assert_eq!((r2["host"].as_str(), r2["app"].as_str(), r2["legacy"].as_bool()), (Some("oldbox"), Some("claude"), Some(true)), "{r2}");
    assert_eq!((r2["state"].as_str(), r2["source"].as_str()), (Some("working"), Some("osc")));
    let a = agents(&h);
    assert_eq!(a["hosts"], json!({"atlas": "full", "oldbox": "legacy"}));
    assert_eq!(a["status"], "● 2 working");
    // configure before list, with the config.toml table; never on the legacy daemon
    let conf = atlas.calls("agent.configure");
    assert_eq!(conf.len(), 1);
    assert_eq!(conf[0]["table"]["programs"]["claude"]["blocked"], json!(["Do you want to proceed?"]));
    let order: Vec<String> = atlas.st.lock().unwrap().calls.iter().map(|c| c.0.clone()).filter(|m| m.starts_with("agent.")).collect();
    assert_eq!(order, ["agent.configure", "agent.list"]);
    assert!(oldbox.calls("agent.configure").is_empty() && !oldbox.calls("pane.label.list").is_empty());

    // 2. a state change reaches the store and produces exactly one alert
    assert_eq!(alert_events(&h), 0);
    atlas.emit(
        "agent.state",
        &AgentStateEvent { agent: AgentInfo { detail: Some("permission: Bash".into()), ..claude(p1, AgentState::Blocked, 2) }, prev: Some(AgentState::Working), gone: false },
    );
    until("p1 blocked", Duration::from_secs(5), || row(&h, p1).is_some_and(|r| r["state"] == "blocked"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(alert_events(&h), 1, "one agent_alert ctl event");
    let a = agents(&h);
    assert_eq!(a["alerts"].as_array().unwrap().len(), 1);
    assert_eq!(a["alerts"][0]["title"], "Claude Code needs you");
    assert_eq!(a["badge"], "1");
    // and to Swift: Out::AgentAlert (capi → `mmux-event:agent_alert?…`), Out::DockBadge
    h.core.flush();
    let sent = h.obs.alerts.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!((sent[0]["state"].as_str(), sent[0]["key"].as_str()), (Some("blocked"), r1["key"].as_str()));
    assert_eq!(h.obs.badges.lock().unwrap().last(), Some(&Some("1".to_string())));
    // an event already in the list (seq <= rev) is not replayed
    atlas.emit("agent.state", &AgentStateEvent { agent: claude(p1, AgentState::Idle, 1), prev: None, gone: false });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(row(&h, p1).unwrap()["state"], "blocked");

    // 3. legacy: program names through agents_match (Process, idle), OSC status changes as events
    oldbox.emit("pane.program", &mmux_proto::events::PaneProgram { pane: p3, program: Some("codex".into()) });
    until("p3 codex", Duration::from_secs(5), || row(&h, p3).is_some());
    let r3 = row(&h, p3).unwrap();
    assert_eq!((r3["app"].as_str(), r3["state"].as_str(), r3["source"].as_str(), r3["legacy"].as_bool()), (Some("codex"), Some("idle"), Some("process"), Some(true)));
    oldbox.emit(
        "pane.agent_status",
        &PaneLabels { pane: p2, address: "t1".into(), agent_status: Some(AgentStatus { state: AgentState::Done, app: Some("claude".into()), at: 2 }), ..Default::default() },
    );
    until("p2 done", Duration::from_secs(5), || row(&h, p2).is_some_and(|r| r["state"] == "done"));
    oldbox.emit("pane.program", &mmux_proto::events::PaneProgram { pane: p3, program: None });
    until("p3 gone", Duration::from_secs(5), || row(&h, p3).is_none());

    // 4. config reload re-sends agent.configure to the Full host only
    std::fs::write(h.dir.path().join("cfg/config.toml"), "[agents.programs.my-agent]\nmatch = [\"my-agent\"]\nlabel = \"My Agent\"\n").unwrap();
    until("configure after reload", Duration::from_secs(10), || atlas.calls("agent.configure").len() == 2);
    assert_eq!(atlas.calls("agent.configure")[1]["table"]["programs"]["my-agent"]["label"], "My Agent");
    assert!(oldbox.calls("agent.configure").is_empty());

    // 5. reconnect: agent.configure + agent.list again
    let lists = atlas.calls("agent.list").len();
    atlas.drop_connections();
    until("reconfigured after reconnect", Duration::from_secs(15), || atlas.calls("agent.configure").len() == 3);
    until("relisted after reconnect", Duration::from_secs(5), || atlas.calls("agent.list").len() > lists && row(&h, p1).is_some());

    // 6. host disconnect drops its rows (and only its rows)
    oldbox.stop();
    until("oldbox rows gone", Duration::from_secs(10), || row(&h, p2).is_none());
    assert!(row(&h, p1).is_some(), "atlas keeps its rows");
    assert_eq!(agents(&h)["hosts"], json!({"atlas": "full"}));
}

// ------------------------------------------------------------ the fixture

/// The Agents tab for fixtures/agents.json: ids use fixture pane keys, ages are elided
/// (the store clock starts at launch, so ages older than the app clamp: see the a09 note).
const GOLDEN: &str = r#"{
  "empty": null,
  "filter": "all",
  "filters": [
    {"active": true, "count": 6, "filter": "all", "id": "insp.agents.filter:all", "label": "All 6"},
    {"active": false, "count": 1, "filter": "needs", "id": "insp.agents.filter:needs", "label": "Needs you 1"},
    {"active": false, "count": 2, "filter": "working", "id": "insp.agents.filter:working", "label": "Working 2"},
    {"active": false, "count": 1, "filter": "done", "id": "insp.agents.filter:done", "label": "Done 1"},
    {"active": false, "count": 2, "filter": "idle", "id": "insp.agents.filter:idle", "label": "Idle 2"}
  ],
  "header": "Agents · 6 on 3 machines",
  "legacy": [{"host": "forge", "id": "insp.agents.legacy:forge", "text": "forge: limited detection · update mmuxd"}],
  "rows": [
    {"detail": "pty fan-out · atlas · feat/fanout", "glyph": "◆", "heuristic": false, "host": "atlas", "id": "insp.agents.row:atlas/test", "key": "atlas/test", "label": "Claude Code", "legacy": false, "machine": "atlas", "note": "permission: Bash", "pane": "atlas/test", "place": "feat/fanout", "seen": false, "session": "pty fan-out", "state": "blocked", "status": "needs you", "title": "cargo test", "workspace": {"index": "1", "key": "⌃⌥1", "name": "mmux"}},
    {"detail": "proto codec · forge · splice-bench", "glyph": "✓", "heuristic": false, "host": "forge", "id": "insp.agents.row:forge/bench", "key": "forge/bench", "label": "Claude Code", "legacy": true, "machine": "forge", "note": "turn complete", "pane": "forge/bench", "place": "splice-bench", "seen": false, "session": "proto codec", "state": "done", "status": "done", "title": "bench", "workspace": {"index": "1", "key": "⌃⌥1", "name": "mmux"}},
    {"detail": "main · atlas · main", "glyph": "●", "heuristic": false, "host": "atlas", "id": "insp.agents.row:atlas/ledger", "key": "atlas/ledger", "label": "Codex", "legacy": false, "machine": "atlas", "note": null, "pane": "atlas/ledger", "place": "main", "seen": false, "session": "main", "state": "working", "status": "working", "title": "main", "workspace": {"index": "2", "key": "⌃⌥2", "name": "ledger-api"}},
    {"detail": "shell · mbp · ~/.config", "glyph": "●", "heuristic": true, "host": "mbp", "id": "insp.agents.row:mbp/dots", "key": "mbp/dots", "label": "Gemini CLI", "legacy": false, "machine": "mbp", "note": null, "pane": "mbp/dots", "place": "~/.config", "seen": false, "session": "shell", "state": "working", "status": "working", "title": "shell", "workspace": {"index": "3", "key": "⌃⌥3", "name": "dotfiles"}},
    {"detail": "migrate invoices · forge · chore/invoices-v2", "glyph": "○", "heuristic": false, "host": "forge", "id": "insp.agents.row:forge/invoices", "key": "forge/invoices", "label": "Aider", "legacy": true, "machine": "forge", "note": null, "pane": "forge/invoices", "place": "chore/invoices-v2", "seen": false, "session": "migrate invoices", "state": "idle", "status": "idle", "title": "migrate invoices", "workspace": {"index": "2", "key": "⌃⌥2", "name": "ledger-api"}},
    {"detail": "shell · mbp · ~/.config", "glyph": "○", "heuristic": false, "host": "mbp", "id": "insp.agents.row:mbp/notes", "key": "mbp/notes", "label": "OpenCode", "legacy": false, "machine": "mbp", "note": null, "pane": "mbp/notes", "place": "~/.config", "seen": false, "session": "shell", "state": "idle", "status": "idle", "title": "shell", "workspace": {"index": "3", "key": "⌃⌥3", "name": "dotfiles"}}
  ]
}"#;

fn fixture_agents() -> H {
    let dir = tempfile::tempdir().unwrap();
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/agents.json");
    start(CoreMode::fixture(p.display().to_string()).with_ctl(None, false), dir)
}

/// The view with host/pane ids → `<host name>/<fixture key>`, ages elided, rows in view order.
fn normalized_view(h: &H) -> Value {
    let (v, names) = h.core.with_state(|s| {
        let v = serde_json::to_value(s.agents.view(s, mmux_model::agents::AgentFilter::All)).unwrap();
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        for (p, info) in &s.panes {
            names.insert(format!("{}/{}", p.host_id, p.pane_id), format!("{}/{}", s.host_name(p.host_id), info.title));
        }
        (v, names)
    });
    // title → fixture key (the fixture's titles are unique per pane)
    let key_of = |t: &str| -> String {
        let (host, title) = t.split_once('/').unwrap();
        let k = match title {
            "cargo test" => "test",
            "bench" => "bench",
            "codex" => "ledger",
            "aider" => "invoices",
            "gemini" => "dots",
            "opencode" => "notes",
            x => x,
        };
        format!("{host}/{k}")
    };
    let mut s = serde_json::to_string(&v).unwrap();
    for (id, t) in &names {
        s = s.replace(id, &key_of(t));
    }
    let mut v: Value = serde_json::from_str(&s).unwrap();
    for r in v["rows"].as_array_mut().unwrap() {
        let o = r.as_object_mut().unwrap();
        o.remove("age");
        let st = o["status"].as_str().unwrap().split(" · ").next().unwrap().to_string();
        o.insert("status".into(), json!(st));
        let pane = o["key"].clone();
        o.insert("pane".into(), pane);
    }
    v
}

#[test]
fn fixture_loads_to_the_golden_view_and_its_script_alerts_once() {
    let h = fixture_agents();
    until("six agents", Duration::from_secs(10), || h.core.with_state(|s| s.agents.rows.len()) == 6);
    let got = normalized_view(&h);
    let want: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(got, want, "got:\n{}", serde_json::to_string_pretty(&got).unwrap());
    assert_eq!(agents(&h)["badge"], "1");
    // 800 ms: the script flips `ledger` to blocked → one alert, badge 2
    until("ledger blocked", Duration::from_secs(5), || {
        normalized_view(&h)["rows"].as_array().unwrap().iter().any(|r| r["key"] == "atlas/ledger" && r["state"] == "blocked")
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(alert_events(&h), 1);
    let a = agents(&h);
    assert_eq!(a["badge"], "2");
    assert_eq!(a["alerts"][0]["title"], "Codex needs you");
    assert!(a["alerts"][0]["body"].as_str().unwrap().starts_with("main · atlas"), "{}", a["alerts"][0]);
}
