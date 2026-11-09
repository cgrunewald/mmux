//! f43: pre-allowed agent tools (harness/apps/CONTRACTS.md §17.7: "Pre-allowing the app's tools in
//! the harness's permission settings needs `agents.approve`"). An app's `agents.start{tools}` puts
//! the tools its role declares in `[[agent_tools]]` into THIS session's own launch only, and only
//! when the app holds `agents.approve` on the node:
//!
//! ```text
//!  app (role declares bead_done, bead_note; grants + agents.approve) ── agents.start{claude, tools}
//!     └─ <session dir>/claude-settings.json  permissions.allow = ["mcp__mmux__mmux__<app>__bead_done"]
//!        fake-claude logs `allow <rule>` for each one it read
//!  codex: -c mcp_servers.mmux.tools.mmux__<app>__bead_done.approval_mode="approve"
//!  no agents.approve / a role that declares nothing ─► no permissions at all
//! ```
//!
//! The real CLIs never run (fake-claude / fake-codex); the temp HOME's ~/.claude / ~/.codex
//! stay byte-identical. The fleet harness is a trimmed copy of agent_mcp.rs's.

mod common;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{config, fakes::fakes, tmpdir, T};
use mmux_app_sdk::{App, AppError};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, talk, AppManifest, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, Placement, RolePlacement, Roster};
use mmux_proto::fleet::{m as fm, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundlePutParams, FleetEnrollParams, FleetPushParams};
use mmux_relay::{FleetDocs, Nodes, Relay, StaticNodes};
use mmuxd::{
    apps::bundles::{sha256_hex, tree_sha},
    server,
    testclient::TestClient,
    Daemon,
};
use serde_json::{json, Value as Json};

const NODE: &str = "omarchy";
/// fu-agents: what the `yes` app's sessions pre-allow in Claude (both declared tools).
const CLAUDE_YES: [&str; 2] = ["mcp__mmux__mmux__yes__bead_done", "mcp__mmux__mmux__yes__bead_note"];

/// `name` with a worker role that declares two tools (or none with `declare = false`).
fn manifest(name: &str, declare: bool) -> String {
    let decl = if declare {
        "\n[[roles.worker.agent_tools]]\nname = \"bead_done\"\ndescription = \"Finish the bead\"\n\n[[roles.worker.agent_tools]]\nname = \"bead_note\"\ndescription = \"Note progress\"\n"
    } else {
        ""
    };
    format!("name = \"{name}\"\nversion = \"0.1.0\"\n\n[roles.worker]\nplace = {{ every = true, where = [\"node:{NODE}\"] }}\nservice = {{ exec = [\"/bin/sleep\", \"60\"] }}\nserve = [\"agent.tool.*\"]\ngrants = [\"agents.read\", \"agents.spawn\", \"agents.control\", \"agents.tools\", \"agents.approve\"]\n{decl}")
}

fn grants(approve: bool) -> Vec<Grant> {
    let mut g = vec![Grant::AgentsRead, Grant::AgentsSpawn, Grant::AgentsControl, Grant::AgentsTools];
    if approve {
        g.push(Grant::AgentsApprove);
    }
    g
}

async fn client(sock: &Path) -> TestClient {
    let mut c = TestClient::connect(sock).await.unwrap();
    c.hello().await.unwrap();
    c
}

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

#[derive(Default)]
struct Docs {
    roster: (u64, Roster),
    policy: (u64, FleetPolicy),
    placement: (u64, Placement),
    manifests: BTreeMap<String, AppManifest>,
}

struct Fleet {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    relay: Relay,
    key: FleetKey,
    docs: Mutex<Docs>,
}

impl Fleet {
    async fn start() -> Fleet {
        let dir = tmpdir();
        let cfg = config(dir.path());
        let sock = cfg.socket.clone();
        let daemon = Daemon::new(cfg);
        let l = server::bind(&sock).unwrap();
        tokio::spawn(server::serve(daemon.clone(), l));
        let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts { client_name: "allow-test".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
        let conn = HostConn::connect(NODE, c, ui, opts).await.unwrap();
        let set = StaticNodes::new();
        set.insert(NODE, conn);
        let ns: Arc<dyn Nodes> = Arc::new(set);
        let relay = Relay::start(ns, mmux_relay::policy::parse("").unwrap(), "mac");
        assert!(wait_for(|| daemon.bus.relay_conn().is_some() && daemon.bus.node() == NODE).await, "never attached");
        let f = Fleet { _dir: dir, sock, daemon, relay, key: FleetKey::generate().unwrap(), docs: Mutex::default() };
        let id = client(&f.sock).await.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: NODE.into(), fleet_pub: f.key.public().as_b64().to_owned() }).await;
        {
            let mut d = f.docs.lock().unwrap();
            d.roster.1.fleet = f.key.public().as_b64().to_owned();
            d.roster.1.machines.insert(NODE.into(), Machine { sign_pub: id.sign_pub, enrolled_ms: mmuxd::now_ms(), ..Default::default() });
            d.roster.0 += 1;
        }
        f.push(&[DocKind::Roster]).await;
        f
    }

    async fn push(&self, kinds: &[DocKind]) {
        let docs: Vec<mmux_proto::fleet::SignedDocWire> = {
            let d = self.docs.lock().unwrap();
            let now = mmuxd::now_ms();
            kinds
                .iter()
                .map(|k| {
                    match k {
                        DocKind::Roster => sign_doc(*k, d.roster.0, &d.roster.1, &self.key, now),
                        DocKind::Policy => sign_doc(*k, d.policy.0, &d.policy.1, &self.key, now),
                        DocKind::Placement => sign_doc(*k, d.placement.0, &d.placement.1, &self.key, now),
                        DocKind::Network => unreachable!(),
                    }
                    .unwrap()
                    .into()
                })
                .collect()
        };
        let r = client(&self.sock).await.ok::<fm::FleetPush>(&FleetPushParams { docs }).await;
        assert!(r.docs.iter().all(|o| o.error.is_none()), "{r:?}");
        let d = self.docs.lock().unwrap();
        let some = |v: u64| v > 0;
        self.relay.set_fleet(FleetDocs {
            fleet_pub: self.key.public().as_b64().to_owned(),
            roster: some(d.roster.0).then(|| d.roster.clone()),
            policy: some(d.policy.0).then(|| d.policy.clone()),
            placement: some(d.placement.0).then(|| d.placement.clone()),
            network: None,
        });
    }

    /// Bundle `toml` here, consent `grants` on this node, place its worker role here.
    async fn install(&self, toml: &str, grants: Vec<Grant>) {
        let dir = tmpdir();
        std::fs::write(dir.path().join("app.toml"), toml).unwrap();
        let manifest = mmux_fleet::manifest::load_any(dir.path()).unwrap();
        let bytes = toml.as_bytes().to_vec();
        let sha = sha256_hex(&bytes);
        let files = vec![BundleEntry { path: "app.toml".into(), mode: 0o644, size: bytes.len() as u64, chunks: vec![sha.clone()] }];
        let tree = tree_sha(&files);
        let mut c = client(&self.sock).await;
        if !c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: vec![sha.clone()] }).await.missing.is_empty() {
            c.ok::<fm::BundlePut>(&BundlePutParams { sha: sha.clone(), bytes }).await;
        }
        c.ok::<fm::BundleCommit>(&BundleCommitParams { app: manifest.name.clone(), version: manifest.version.clone(), files: files.clone(), tree: tree.clone() }).await;
        c.ok::<fm::BundleActivate>(&BundleActivateParams { app: manifest.name.clone(), tree: tree.clone() }).await;
        {
            let mut d = self.docs.lock().unwrap();
            let roles = [("worker".to_owned(), RolePlacement { nodes: vec![NODE.into()], ..Default::default() })].into();
            d.placement.1.apps.insert(manifest.name.clone(), AppPlacement { bundle: tree, roles, ..Default::default() });
            d.placement.0 += 1;
            d.manifests.insert(manifest.name.clone(), manifest.clone());
            let mut rules = talk::builtin_rules(true);
            for m in d.manifests.values() {
                rules.extend(talk::compile_talk(m));
            }
            let mut consent = d.policy.1.consent.clone();
            consent.insert(manifest.name.clone(), Consent { app: manifest.name.clone(), version: manifest.version.clone(), grants: [(NODE.to_owned(), grants.into_iter().collect())].into(), ..Default::default() });
            d.policy = (d.policy.0 + 1, FleetPolicy { rules, consent });
        }
        self.push(&[DocKind::Policy, DocKind::Placement]).await;
        let p = self.daemon.apps.socket_path(&manifest.name, "worker");
        // the socket accepts (not just exists: the bind→listen gap, as apps_state.rs accepting())
        assert!(wait_for(|| std::os::unix::net::UnixStream::connect(&p).is_ok()).await, "{} socket never accepted", manifest.name);
    }

    async fn app(&self, name: &str) -> Arc<App> {
        let path = self.daemon.apps.socket_path(name, "worker");
        tokio::task::spawn_blocking(move || Arc::new(App::connect(&path).unwrap())).await.unwrap()
    }

    async fn shutdown(&self) {
        self.daemon.apps.supervisor.shutdown_all().await;
        self.relay.stop().await;
    }
}

async fn call(a: &Arc<App>, method: &str, params: Json) -> Result<Json, AppError> {
    let (a, method) = (a.clone(), method.to_owned());
    tokio::task::spawn_blocking(move || a.call(&method, params)).await.unwrap()
}

fn tool(name: &str) -> Json { json!({"name": name, "description": format!("the {name} tool"), "input_schema": {"type": "object"}}) }

/// Start a session of `harness` for `app` with `tools`; its session dir's settings (claude) and
/// the fake's log lines from its start on.
async fn start(f: &Fleet, a: &Arc<App>, harness: &str, tools: &[&str], log: &Path) -> (String, Json, Vec<String>) {
    let before = std::fs::read_to_string(log).unwrap_or_default().len();
    let r = call(a, "agents.start", json!({"harness": harness, "tools": tools.iter().map(|t| tool(t)).collect::<Vec<_>>()})).await.unwrap_or_else(|e| panic!("agents.start {harness}: {e:?}"));
    let id = r["id"].as_str().unwrap().to_owned();
    let dir = mmuxd::agents::harness::session_dir(&f.sock, &id.parse().unwrap());
    let settings = if harness == "claude" { serde_json::from_slice(&std::fs::read(dir.join("claude-settings.json")).unwrap()).unwrap() } else { Json::Null };
    // the fake read its launch: `launch-read` comes after its `allow` lines
    let fake = if harness == "claude" { "fake-claude" } else { "fake-codex" };
    let mut lines = Vec::new();
    assert!(
        wait_for(|| {
            let l = std::fs::read_to_string(log).unwrap_or_default();
            lines = l.get(before..).unwrap_or_default().lines().map(str::to_owned).collect();
            lines.iter().any(|x| x.starts_with(&format!("start {fake}"))) && lines.iter().any(|x| x == "launch-read")
        })
        .await,
        "{fake} never started: {lines:?}"
    );
    call(a, "agents.stop", json!({"session": id})).await.unwrap();
    (id, settings, lines.into_iter().filter(|l| l.starts_with("allow ")).collect())
}

fn snapshot(home: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut v: Vec<_> = walk(home);
    v.sort();
    v
}

fn walk(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push((p.clone(), std::fs::read(&p).unwrap_or_default()));
        }
    }
    out
}

/// fu-agents (moved out of the first test): the fakes as `claude` / `codex`, a temp HOME with a
/// user's ~/.claude / ~/.codex, the fakes' log; → (home, log, the HOME's snapshot).
/// The fakes read FAKE_LOG & co from the process env: under `cargo test` (one process, many
/// threads) two tests would point each other's fakes at the wrong log. Each test holds this.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fake_env(f: &Fleet) -> (PathBuf, PathBuf, Vec<(PathBuf, Vec<u8>)>) {
    let (claude, codex) = fakes().clone();
    let home = f._dir.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".claude/settings.json"), br#"{"permissions": {"allow": ["Read"]}}"#).unwrap();
    std::fs::write(home.join(".codex/config.toml"), b"model = \"the user's\"\n").unwrap();
    let log = f._dir.path().join("fake.log");
    // nextest: one process per test, so this env reaches only this daemon and its panes
    std::env::set_var("MMUX_CLAUDE_BIN", &claude);
    std::env::set_var("MMUX_CODEX_BIN", &codex);
    std::env::set_var("MMUX_HANDOFF_EXE", env!("CARGO_BIN_EXE_mmuxd"));
    std::env::set_var("FAKE_LOG", &log);
    std::env::set_var("FAKE_SCRIPT", "msg:ok");
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    std::env::remove_var("FAKE_VERSION");
    let before = snapshot(&home);
    (home, log, before)
}

/// With `agents.approve`: the tools the starting role declares are pre-allowed (claude settings +
/// codex `-c`), nothing else; without the grant, or with nothing declared: no permissions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declared_tools_are_pre_allowed_only_with_agents_approve() {
    let _serial = SERIAL.lock().await;
    let f = Fleet::start().await;
    let (home, log, before) = fake_env(&f); // fu-agents: shared with the tests below

    f.install(&manifest("yes", true), grants(true)).await;
    f.install(&manifest("noapprove", true), grants(false)).await;
    f.install(&manifest("legacy", false), grants(true)).await;
    let (yes, noapprove, legacy) = (f.app("yes").await, f.app("noapprove").await, f.app("legacy").await);

    // granted + declared: every tool the role declares is allowed, bead_note too although the start
    // passed only bead_done (fu-agents: it may be added later; it was not allowed before)
    let (_, settings, allow) = start(&f, &yes, "claude", &["bead_done"], &log).await;
    assert_eq!(settings["permissions"], json!({"allow": CLAUDE_YES}), "{settings}");
    assert_eq!(allow, CLAUDE_YES.map(|r| format!("allow {r}")), "fake-claude read the rules from --settings");
    assert!(settings["hooks"]["SessionStart"].is_array(), "hooks still injected: {settings}");
    let (_, _, allow) = start(&f, &yes, "codex", &["bead_done", "bead_note"], &log).await;
    assert_eq!(allow, ["allow mmux__yes__bead_done approve", "allow mmux__yes__bead_note approve"], "codex -c per-tool approval_mode");
    // an undeclared tool cannot even register (f52) — nothing is allowed for it
    let e = call(&yes, "agents.start", json!({"harness": "claude", "tools": [tool("rogue")]})).await.unwrap_err();
    assert_eq!(e.reason.as_deref(), Some("denied"), "{e:?}");

    // declared, but no agents.approve: no permissions
    let (_, settings, allow) = start(&f, &noapprove, "claude", &["bead_done"], &log).await;
    assert!(settings.get("permissions").is_none(), "{settings}");
    assert!(allow.is_empty(), "{allow:?}");
    let (_, _, allow) = start(&f, &noapprove, "codex", &["bead_done"], &log).await;
    assert!(allow.is_empty(), "{allow:?}");

    // agents.approve, but the role declares no tools (any name registers): nothing pre-allowed
    let (_, settings, allow) = start(&f, &legacy, "claude", &["anything"], &log).await;
    assert!(settings.get("permissions").is_none(), "{settings}");
    assert!(allow.is_empty(), "{allow:?}");

    assert_eq!(snapshot(&home), before, "the temp HOME's ~/.claude / ~/.codex changed");
    drop((yes, noapprove, legacy));
    f.shutdown().await;
}

/// The shipped beads-fleet manifest declares bead_done + bead_note on the worker role, and the
/// install consent plan (what the consent sheet shows) names them per machine.
#[test]
fn beads_fleet_declares_its_tools_and_the_plan_names_them() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/beads-fleet");
    let m = mmux_fleet::manifest::load_any(&dir).unwrap_or_else(|e| panic!("{e:?}"));
    let names: Vec<&str> = m.roles["worker"].agent_tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["bead_done", "bead_note"]);
    let placement = AppPlacement { roles: [("worker".to_owned(), RolePlacement { nodes: vec!["devbox-7".into()], ..Default::default() }), ("server".to_owned(), RolePlacement { nodes: vec!["atlas".into()], ..Default::default() })].into(), ..Default::default() };
    let plan = mmux_fleet::consent::plan(&m, &placement, &Roster::default(), None);
    let tools: Vec<&str> = plan.machines["devbox-7"].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(tools, ["bead_done", "bead_note"], "the consent sheet names them on the worker's machine");
    assert!(plan.machines["atlas"].tools.is_empty(), "the server role declares none");
    // the same descriptions the worker registers (lib.mjs beadJob)
    let lib = std::fs::read_to_string(dir.join("lib.mjs")).unwrap();
    for t in &m.roles["worker"].agent_tools {
        assert!(lib.contains(&format!("description: \"{}\"", t.description)), "lib.mjs registers {} with another description", t.name);
    }
}

// ------------------------------------------------------------------ fu-agents

/// The JSON of session `id`'s claude settings file (`Null` when it is not there).
fn settings_of(f: &Fleet, id: &str) -> Json {
    let p = mmuxd::agents::harness::session_dir(&f.sock, &id.parse().unwrap()).join("claude-settings.json");
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Json::Null)
}

/// The fake's log lines after byte `from`.
fn log_after(log: &Path, from: usize) -> Vec<String> { std::fs::read_to_string(log).unwrap_or_default().get(from..).unwrap_or_default().lines().map(str::to_owned).collect() }

fn log_len(log: &Path) -> usize { std::fs::read_to_string(log).map(|s| s.len()).unwrap_or(0) }

/// Until the fake that started after byte `from` read its launch → its `allow` lines.
async fn launch_allow(log: &Path, from: usize, fake: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let ok = wait_for(|| {
        lines = log_after(log, from);
        lines.iter().any(|x| x.starts_with(&format!("start {fake}"))) && lines.iter().any(|x| x == "launch-read")
    })
    .await;
    assert!(ok, "{fake} never started: {lines:?}");
    let end = lines.iter().position(|x| x == "launch-read").unwrap();
    lines[..end].iter().filter(|l| l.starts_with("allow ")).cloned().collect()
}

/// Until the fake logged a `settings-reload` after byte `from` → the `allow` lines that came with it.
async fn reloaded(log: &Path, from: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let ok = wait_for(|| {
        lines = log_after(log, from);
        lines.iter().any(|x| x == "settings-reload")
    })
    .await;
    assert!(ok, "fake-claude never saw its settings change: {lines:?}");
    let at = lines.iter().position(|x| x == "settings-reload").unwrap();
    lines[at + 1..].iter().take_while(|l| l.starts_with("allow ")).cloned().collect()
}

async fn record(a: &Arc<App>, id: &str) -> Json { call(a, "agents.sessions.get", json!({"session": id})).await.unwrap() }

/// Stop `id` and wait until its record says exited.
async fn stop(a: &Arc<App>, id: &str) {
    call(a, "agents.stop", json!({"session": id})).await.unwrap();
    let mut r = Json::Null;
    let mut gone = false;
    for _ in 0..(T.as_millis() / 20) {
        r = record(a, id).await;
        if !r["exited"].is_null() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "{id} never exited: {r}");
}

/// Until session `id` knows its harness session (claude: SessionStart; codex: the first turn's notify).
async fn harness_session(a: &Arc<App>, id: &str) -> String {
    let mut r = Json::Null;
    for _ in 0..(T.as_millis() / 20) {
        r = record(a, id).await;
        if let Some(h) = r["harness_session"].as_str() {
            return h.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{id} never named its harness session: {r}");
}

/// fu-agents (UX-pass gap "tools added later / resumed sessions not pre-allowed"): the allow set is
/// the starting role's declared tools (with `agents.approve`), whatever the start passed: a start
/// with no tools pre-allows the tools the app adds later, and `agents.resume` launches with them too
/// (claude `--settings`, codex `-c`). Before the fix both had no permissions at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tools_added_later_and_resumed_sessions_are_pre_allowed() {
    let _serial = SERIAL.lock().await;
    let f = Fleet::start().await;
    let (home, log, before) = fake_env(&f);
    f.install(&manifest("yes", true), grants(true)).await;
    let yes = f.app("yes").await;
    let codex_yes = ["allow mmux__yes__bead_done approve", "allow mmux__yes__bead_note approve"];

    // claude, started with no tools; bead_note added afterwards
    let from = log_len(&log);
    let r = call(&yes, "agents.start", json!({"harness": "claude"})).await.unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    assert_eq!(settings_of(&f, &id)["permissions"], json!({"allow": CLAUDE_YES}), "a start without tools");
    assert_eq!(launch_allow(&log, from, "fake-claude").await, CLAUDE_YES.map(|r| format!("allow {r}")));
    call(&yes, "agents.tools.add", json!({"session": id, "tools": [tool("bead_note")]})).await.unwrap();
    let hs = harness_session(&yes, &id).await;
    stop(&yes, &id).await;

    // resumed: the same rules in the new session's own settings
    let from = log_len(&log);
    let r = call(&yes, "agents.resume", json!({"session": id})).await.unwrap_or_else(|e| panic!("agents.resume claude: {e:?}"));
    let nid = r["id"].as_str().unwrap().to_owned();
    assert_ne!(nid, id);
    assert_eq!(settings_of(&f, &nid)["permissions"], json!({"allow": CLAUDE_YES}), "the resumed session");
    assert_eq!(launch_allow(&log, from, "fake-claude").await, CLAUDE_YES.map(|r| format!("allow {r}")));
    assert!(log_after(&log, from).iter().any(|l| l.starts_with("start fake-claude") && l.contains(&format!("resume={hs}"))), "not a resume");
    stop(&yes, &nid).await;

    // codex: no tools at start (a turn names the thread), then resumed
    let from = log_len(&log);
    let r = call(&yes, "agents.start", json!({"harness": "codex", "prompt": "hello"})).await.unwrap();
    let id = r["id"].as_str().unwrap().to_owned();
    assert_eq!(launch_allow(&log, from, "fake-codex").await, codex_yes);
    let ts = harness_session(&yes, &id).await;
    stop(&yes, &id).await;
    let from = log_len(&log);
    let r = call(&yes, "agents.resume", json!({"session": id})).await.unwrap_or_else(|e| panic!("agents.resume codex: {e:?}"));
    let nid = r["id"].as_str().unwrap().to_owned();
    assert_eq!(launch_allow(&log, from, "fake-codex").await, codex_yes, "the resumed codex");
    assert!(log_after(&log, from).iter().any(|l| l.starts_with("start fake-codex") && l.contains(&format!("resume={ts}"))), "not a resume");
    stop(&yes, &nid).await;

    assert_eq!(snapshot(&home), before, "the temp HOME's ~/.claude / ~/.codex changed");
    drop(yes);
    f.shutdown().await;
}

/// fu-agents: a session the user started and an app attached to (then adds its tools) — the
/// session's own settings file is rewritten when its controller changes, and Claude applies it
/// while running (fake-claude watches the file as Claude Code does): attach → the app's declared
/// tools are allowed; detach → no permissions again. Before the fix the file never changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attached_claude_session_allows_what_its_controller_may() {
    let _serial = SERIAL.lock().await;
    let f = Fleet::start().await;
    let (home, log, before) = fake_env(&f);
    f.install(&manifest("yes", true), grants(true)).await;
    let yes = f.app("yes").await;
    let mut user = client(&f.sock).await;
    let user_call = async |c: &mut TestClient, m: &str, p: Json| -> Json {
        use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
        mp_to_json(&c.call_raw(m, json_to_mp(&p)).await.unwrap().unwrap_or_else(|e| panic!("{m}: {e:?}")))
    };

    let from = log_len(&log);
    let r = user_call(&mut user, "agents.start", json!({"harness": "claude"})).await;
    let id = r["id"].as_str().unwrap().to_owned();
    assert!(launch_allow(&log, from, "fake-claude").await.is_empty(), "a user's session pre-allows nothing");
    assert!(settings_of(&f, &id).get("permissions").is_none());
    assert!(settings_of(&f, &id)["hooks"]["SessionStart"].is_array());

    let from = log_len(&log);
    call(&yes, "agents.attach", json!({"session": id})).await.unwrap();
    assert_eq!(reloaded(&log, from).await, CLAUDE_YES.map(|r| format!("allow {r}")), "attach: the controller's declared tools");
    let s = settings_of(&f, &id);
    assert_eq!(s["permissions"], json!({"allow": CLAUDE_YES}), "{s}");
    assert!(s["hooks"]["SessionStart"].is_array(), "the hooks stay: {s}");
    call(&yes, "agents.tools.add", json!({"session": id, "tools": [tool("bead_done")]})).await.unwrap();

    let from = log_len(&log);
    call(&yes, "agents.detach", json!({"session": id})).await.unwrap();
    assert!(reloaded(&log, from).await.is_empty(), "detach: nothing allowed any more");
    assert!(settings_of(&f, &id).get("permissions").is_none());

    user_call(&mut user, "agents.stop", json!({"session": id})).await;
    assert_eq!(snapshot(&home), before, "the temp HOME's ~/.claude / ~/.codex changed");
    drop(yes);
    f.shutdown().await;
}
