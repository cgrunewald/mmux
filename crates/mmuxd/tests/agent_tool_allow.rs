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

/// With `agents.approve`: the declared tools the start passes are pre-allowed (claude settings +
/// codex `-c`), nothing else; without the grant, or with nothing declared: no permissions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declared_tools_are_pre_allowed_only_with_agents_approve() {
    let (claude, codex) = fakes().clone();
    let f = Fleet::start().await;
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

    f.install(&manifest("yes", true), grants(true)).await;
    f.install(&manifest("noapprove", true), grants(false)).await;
    f.install(&manifest("legacy", false), grants(true)).await;
    let (yes, noapprove, legacy) = (f.app("yes").await, f.app("noapprove").await, f.app("legacy").await);

    // granted + declared: bead_done (the one started) is allowed; bead_note (not started) is not
    let (_, settings, allow) = start(&f, &yes, "claude", &["bead_done"], &log).await;
    assert_eq!(settings["permissions"], json!({"allow": ["mcp__mmux__mmux__yes__bead_done"]}), "{settings}");
    assert_eq!(allow, ["allow mcp__mmux__mmux__yes__bead_done"], "fake-claude read the rule from --settings");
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
