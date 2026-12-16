//! a15: `agent.state` on the bus (CONTRACTS §5): local hooks and `bus.listen`
//! always, the Mac only through a relay rule, ≤ 10 signals/s per daemon.
//!
//! ```text
//!   fake claude (--osc) ─▶ mmuxd engine ─▶ publish_state ─▶ dispatch_local ─▶ hook (stdin = JSON) + bus.listen
//!   atlas mmuxd ═══╗
//!                  ╠══ Relay("mac", built-in `* -> mac topic:agent.*`) ─▶ mac mmuxd bus.listen
//!   mac   mmuxd ═══╝      (builtin = { agents = false }: Denied in the feed)
//!   studio = the Mac's own node by hostname: its agent.state is local once, never echoed back
//! ```
//!
//! Real daemons on temp sockets, real hook processes, the real
//! `mmux_relay::Relay` over `HostConn`, and the real `mmux signal` (the
//! mmuxd binary under the argv0 name `mmux`) for the example bundle.

mod common;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use common::*;
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    agents::{AgentInfo, AgentState, AgentStateEvent},
    events::t,
    ids::PaneId,
    methods::m,
    relay::{bundle_sha256, BundleFile, BundleKind, BusListenParams, BusMsg, HookInstallParams},
    value::from_value,
};
use mmux_relay::{policy, read_bundle, Nodes, Relay, RelayEvent, StaticNodes};
use mmuxd::{agents::bus::publish_state, server, testclient::TestClient, Daemon};
use tokio::sync::broadcast;

/// The example bundle shipped with this bead.
fn example_dir() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/agent-notify") }

/// `fake-agent.py` linked as `<dir>/bin/<name>` (a symlink, not a copy: macOS assesses every
/// new executable file on its first exec, and right after a rebuild that queue holds every
/// freshly linked test binary, so a per-test copy could wait seconds before it ran at all).
fn fake_agent(dir: &Path, name: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dst = bin.join(name);
    let _ = std::fs::remove_file(&dst); // a second agent of the same name: relink, as the copy overwrote
    std::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/fake-agent.py"), &dst).unwrap();
    dst
}

/// `<dir>/mmux` → the mmuxd binary: argv0 `mmux` runs the `mmux signal` CLI.
fn mmux_link(dir: &Path) -> PathBuf {
    let link = dir.join("mmux");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mmuxd"), &link).unwrap();
    link
}

async fn listen<S: IO>(c: &mut TestClient<S>, pattern: &str) { c.ok::<m::BusListen>(&BusListenParams { patterns: vec![pattern.into()] }).await; }

/// `agent.state` signals this listener got, decoded, in arrival order.
fn agent_msgs<S>(c: &TestClient<S>) -> Vec<(BusMsg, AgentStateEvent)> {
    c.events
        .iter()
        .filter_map(|e| e.decode::<t::BusInbound>().ok())
        .filter(|m| m.topic == "agent.state")
        .filter_map(|m| from_value::<AgentStateEvent>(&m.data).ok().map(|ev| (m, ev)))
        .collect()
}

fn ev(pane: PaneId, state: AgentState, seq: u64) -> AgentStateEvent {
    AgentStateEvent { agent: AgentInfo { pane, address: "t9".into(), app: "claude".into(), state, seq, ..Default::default() }, prev: None, gone: false }
}

async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_and_listener_get_a_fake_agents_blocked_without_any_relay() {
    let env = start().await;
    let mut c = env.client().await;
    let mut l = env.client().await;
    listen(&mut l, "agent.*").await;

    // a hook on agent.state that appends its stdin (one JSON event) per run
    let log = env.dir.path().join("hook.log");
    let script = format!("data=$(cat)\nprintf '%s\\n' \"$MMUX_BUS_TOPIC $data\" >> '{}'\n", log.display());
    let f = |path: &str, mode: u32, body: &str| BundleFile { path: path.into(), mode, bytes: body.as_bytes().to_vec() };
    let files = vec![
        f("hook.toml", 0o644, "name = \"agentlog\"\non = [\"agent.state\"]\nrun = [\"/bin/sh\", \"run.sh\"]\ntimeout_ms = 30000\n"),
        f("run.sh", 0o755, &script),
    ];
    c.ok::<m::HookInstall>(&HookInstallParams { name: "agentlog".into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files }).await;
    assert_eq!(env.daemon.bus.relay_conn(), None, "no relay in this test");

    let claude = fake_agent(env.dir.path(), "claude");
    let s = session(&mut c, None).await;
    let argv = vec![claude.to_string_lossy().into_owned(), "--osc".into(), "--script".into(), "work:1,ask".into()];
    let pane = spawn(&mut c, s, argv, (80, 24)).await.pane.id;

    // the hook ran on the blocked transition with the event JSON on stdin
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    let blocked_line = || {
        read().lines().find_map(|l| {
            let json = l.strip_prefix("agent.state ")?;
            let v: serde_json::Value = serde_json::from_str(json).ok()?;
            (v["agent"]["state"] == "blocked" && v["gone"] == false).then_some(v)
        })
    };
    assert!(wait_for(T, || blocked_line().is_some()).await, "hook log: {:?}", read());
    let v = blocked_line().unwrap();
    assert_eq!(v["agent"]["pane"], serde_json::json!(pane.to_string()), "{v}");
    assert_eq!((v["agent"]["app"].as_str(), v["agent"]["source"].as_str(), v["prev"].as_str()), (Some("claude"), Some("osc"), Some("working")), "{v}");

    // and a `mmux listen agent.*` equivalent got it too
    let got = |c: &TestClient| agent_msgs(c).into_iter().any(|(_, e)| e.agent.pane == pane && e.agent.state == AgentState::Blocked && !e.gone);
    assert!(l.wait_until(T, got).await, "listener got {:?}", agent_msgs(&l).iter().map(|(_, e)| e.agent.state).collect::<Vec<_>>());
    let (msg, _) = agent_msgs(&l).into_iter().find(|(_, e)| e.agent.state == AgentState::Blocked).unwrap();
    assert_eq!((msg.from.as_str(), msg.to.as_deref(), msg.hops), ("", None, 0), "a local signal: {msg:?}");
}

struct Node {
    name: String,
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
}

impl Node {
    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// atlas + `local` (the Mac's own node) behind a Relay with relay.toml `text`.
async fn net(local: &str, text: &str) -> (Vec<Node>, Relay) {
    let set = StaticNodes::new();
    set.set_local(local);
    let mut nodes = Vec::new();
    for name in ["atlas", local] {
        let dir = tmpdir();
        let cfg = config(dir.path());
        let sock = cfg.socket.clone();
        let daemon = Daemon::new(cfg);
        tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
        let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts {
            client_name: format!("agents-bus-{name}"),
            bootstrap: None,
            backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)),
            ..Default::default()
        };
        set.insert(name, HostConn::connect(name, c, ui, opts).await.unwrap());
        nodes.push(Node { name: name.into(), _dir: dir, sock, daemon });
    }
    let relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, policy::parse(text).unwrap(), "mac");
    for n in &nodes {
        let ok = wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == n.name).await;
        assert!(ok, "{} never attached", n.name);
    }
    (nodes, relay)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mac_gets_agent_state_only_with_the_relay_rule() {
    // no rule in relay.toml: the built-in `* -> mac topic:agent.*, topic:notify.agent` (CONTRACTS §13.2)
    let (nodes, relay) = net("mac", "").await;
    let (atlas, mac) = (&nodes[0], &nodes[1]);
    let mut on_mac = mac.client().await;
    listen(&mut on_mac, "agent.*").await;
    let mut on_atlas = atlas.client().await;
    listen(&mut on_atlas, "agent.*").await;
    let mut ev_rx = relay.events();

    // with the rule: atlas's change reaches the Mac's bus, from atlas
    let pane = PaneId::new();
    publish_state(&atlas.daemon, &ev(pane, AgentState::Blocked, 1));
    let has = |c: &TestClient, seq: u64| agent_msgs(c).iter().any(|(_, e)| e.agent.pane == pane && e.agent.seq == seq);
    assert!(on_mac.wait_until(T, |c| has(c, 1)).await, "mac got {:?}", agent_msgs(&on_mac));
    let (msg, got) = agent_msgs(&on_mac).into_iter().find(|(_, e)| e.agent.pane == pane).unwrap();
    assert_eq!((msg.from.as_str(), msg.to.as_deref(), got.agent.state, got.agent.app.as_str()), ("atlas", Some("mac"), AgentState::Blocked, "claude"), "{msg:?}");
    // atlas's own listeners got it locally as well, exactly once
    assert!(on_atlas.wait_until(T, |c| has(c, 1)).await);
    assert_eq!(agent_msgs(&on_atlas).len(), 1, "local copy only, no echo from the relay");

    // the example bundle's run.sh, fed that event: notify.agent reaches the Mac
    let mut notify = mac.client().await;
    listen(&mut notify, "notify.*").await;
    let bin = tmpdir();
    mmux_link(bin.path());
    let json = serde_json::to_string(&mmux_plugin_host::convert::mp_to_json(&msg.data)).unwrap();
    let run = |json: String| {
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap_or_default());
        let mut child = std::process::Command::new("/bin/sh")
            .arg("run.sh")
            .current_dir(example_dir())
            .env("PATH", path)
            .env("MMUXD_SOCKET", &atlas.sock)
            .env_remove("MMUX_BUS_HOPS")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
        child.wait().unwrap()
    };
    assert!(run(json.clone()).success());
    let notified = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).filter(|m| m.topic == "notify.agent").count();
    assert!(notify.wait_until(T, |c| notified(c) == 1).await, "notify.agent on the Mac");
    // working, or a gone agent: no notification
    assert!(run(json.replace("\"state\":\"blocked\"", "\"state\":\"working\"")).success());
    assert!(run(json.replace("\"gone\":false", "\"gone\":true")).success());
    tokio::time::sleep(Duration::from_millis(500)).await;
    notify.wait_until(Duration::from_millis(1), |_| false).await;
    assert_eq!(notified(&notify), 1, "only the live blocked event notifies");

    // built-in turned off: denied, and the relay feed says so
    relay.set_config(policy::parse("builtin = { agents = false }\n").unwrap());
    publish_state(&atlas.daemon, &ev(pane, AgentState::Done, 2));
    let denied = tokio::time::timeout(T, async {
        loop {
            match ev_rx.recv().await {
                Ok(RelayEvent::Denied { from, to, what, allow_hint, .. }) if what == "topic:agent.state" => return (from, to, allow_hint),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("relay events: {e}"),
            }
        }
    })
    .await
    .expect("a Denied event");
    assert_eq!(denied, ("atlas".to_owned(), "mac".to_owned(), "mmux relay allow 'atlas -> mac topic:agent.state'".to_owned()));
    assert!(
        relay.state().feed.iter().any(|f| matches!(&f.event, RelayEvent::Denied { what, .. } if what == "topic:agent.state")),
        "the denial is in the relay feed"
    );
    // still delivered locally on atlas; never on the Mac
    assert!(on_atlas.wait_until(T, |c| has(c, 2)).await, "local dispatch needs no rule");
    on_mac.wait_until(Duration::from_millis(300), |_| false).await;
    assert!(!has(&on_mac, 2), "denied copy reached the Mac");
    relay.stop().await;
}

/// The Mac's own daemon (node named by hostname, not `mac`) gets each of its
/// agent.state signals exactly once: dispatched locally, and the relayed
/// `to: mac` copy is not echoed back to its origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_macs_own_daemon_gets_exactly_one_copy() {
    let (nodes, relay) = net("studio", "").await;
    let (atlas, studio) = (&nodes[0], &nodes[1]);
    let mut on_studio = studio.client().await;
    listen(&mut on_studio, "agent.*").await;
    let mut ev_rx = relay.events();

    let (mine, theirs) = (PaneId::new(), PaneId::new());
    publish_state(&studio.daemon, &ev(mine, AgentState::Blocked, 1));
    publish_state(&atlas.daemon, &ev(theirs, AgentState::Blocked, 1));
    let count = |c: &TestClient, p: PaneId| agent_msgs(c).iter().filter(|(_, e)| e.agent.pane == p).count();
    assert!(on_studio.wait_until(T, |c| count(c, mine) >= 1 && count(c, theirs) >= 1).await, "studio got {:?}", agent_msgs(&on_studio));
    // the relay is live (atlas -> studio routed), so studio's `to: mac` copy reached it too
    let routed_atlas = tokio::time::timeout(T, async {
        loop {
            if let Ok(RelayEvent::Routed { from, to, ok: true, .. }) = ev_rx.recv().await {
                if from == "atlas" && to == "studio" {
                    return;
                }
            }
        }
    })
    .await;
    assert!(routed_atlas.is_ok(), "atlas -> studio routed");
    on_studio.wait_until(Duration::from_millis(500), |_| false).await;
    assert_eq!(count(&on_studio, mine), 1, "own agent.state exactly once: {:?}", agent_msgs(&on_studio));
    assert_eq!(count(&on_studio, theirs), 1, "atlas's exactly once");
    let (local, _) = agent_msgs(&on_studio).into_iter().find(|(_, e)| e.agent.pane == mine).unwrap();
    assert_eq!((local.from.as_str(), local.to.as_deref(), local.hops), ("studio", None, 0), "the local copy, not a relayed one: {local:?}");
    relay.stop().await;
}

/// a15c: `mmux signal demo.x --to mac` run on the Mac's own daemon (node named by
/// hostname) reaches that daemon's own `bus.listen` exactly once, and so does the
/// agent-notify example for the Mac's own agents. Only the agent.state copy
/// (`local_done`) skips the echo.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mmux_signal_to_mac_on_the_macs_own_daemon_arrives_once() {
    let (nodes, relay) = net("studio", "allow = [\"* -> mac topic:demo.*\"]\n").await;
    let studio = &nodes[1];
    let mut on_studio = studio.client().await;
    c_listen(&mut on_studio, &["demo.*", "notify.*", "agent.*"]).await;
    let bin = tmpdir();
    mmux_link(bin.path());
    let mmux = |args: &[&str], stdin: Option<String>| {
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap_or_default());
        let mut cmd = std::process::Command::new(if stdin.is_some() { "/bin/sh" } else { "mmux" });
        cmd.args(args).env("PATH", path).env("MMUXD_SOCKET", &studio.sock).env_remove("MMUX_BUS_HOPS").stdin(std::process::Stdio::piped());
        if stdin.is_some() {
            cmd.current_dir(example_dir());
        }
        let mut child = cmd.spawn().unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(stdin.unwrap_or_default().as_bytes()).unwrap();
        child.wait().unwrap()
    };
    let topics = |c: &TestClient, t: &str| c.events.iter().filter_map(|e| e.decode::<t::BusInbound>().ok()).filter(|m| m.topic == t).collect::<Vec<_>>();

    let st = mmux(&["signal", "demo.x", r#"{"n":1}"#, "--to", "mac"], None);
    assert!(st.success(), "mmux signal exited {st:?}");
    assert!(on_studio.wait_until(T, |c| !topics(c, "demo.x").is_empty()).await, "demo.x never reached the Mac's own listener");

    // the Mac's own agent goes blocked: local agent.state once, and run.sh's notify.agent once
    let pane = PaneId::new();
    publish_state(&studio.daemon, &ev(pane, AgentState::Blocked, 1));
    assert!(on_studio.wait_until(T, |c| !agent_msgs(c).is_empty()).await);
    let (msg, _) = agent_msgs(&on_studio).remove(0);
    let json = serde_json::to_string(&mmux_plugin_host::convert::mp_to_json(&msg.data)).unwrap();
    assert!(mmux(&["run.sh"], Some(json)).success());
    assert!(on_studio.wait_until(T, |c| !topics(c, "notify.agent").is_empty()).await, "notify.agent for the Mac's own agent");

    on_studio.wait_until(Duration::from_millis(500), |_| false).await;
    let x = topics(&on_studio, "demo.x");
    assert_eq!(x.len(), 1, "demo.x exactly once: {x:?}");
    // `to` as signed: the relay resolves `mac` for routing only (#19)
    assert_eq!((x[0].from.as_str(), x[0].to.as_deref(), x[0].local_done), ("studio", Some("mac"), false), "{:?}", x[0]);
    assert_eq!(topics(&on_studio, "notify.agent").len(), 1, "notify.agent exactly once");
    assert_eq!(agent_msgs(&on_studio).len(), 1, "own agent.state exactly once: {:?}", agent_msgs(&on_studio));
    relay.stop().await;
}

async fn c_listen(c: &mut TestClient, patterns: &[&str]) { c.ok::<m::BusListen>(&BusListenParams { patterns: patterns.iter().map(|p| p.to_string()).collect() }).await; }

#[tokio::test(flavor = "multi_thread")]
async fn a_hundred_flips_in_a_second_are_at_most_ten_signals_and_blocked_arrives() {
    let env = start().await;
    let mut l = env.client().await;
    listen(&mut l, "agent.*").await;
    let pane = PaneId::new();
    // 100 working/idle flips 9 ms apart (< 900 ms), then blocked
    let mut tick = tokio::time::interval(Duration::from_millis(9));
    for i in 0..100u64 {
        tick.tick().await;
        publish_state(&env.daemon, &ev(pane, if i % 2 == 0 { AgentState::Working } else { AgentState::Idle }, i + 1));
    }
    publish_state(&env.daemon, &ev(pane, AgentState::Blocked, 101));
    assert!(l.wait_until(T, |c| agent_msgs(c).iter().any(|(_, e)| e.agent.seq == 101)).await, "blocked never arrived");
    // nothing held is flushed after the blocked one
    l.wait_until(Duration::from_millis(400), |_| false).await;
    let seqs: Vec<u64> = agent_msgs(&l).iter().map(|(_, e)| e.agent.seq).collect();
    eprintln!("signals: {seqs:?}");
    let flips = seqs.iter().filter(|s| **s <= 100).count();
    assert!(flips <= 10, "{flips} flip signals: {seqs:?}");
    assert_eq!(seqs.last(), Some(&101), "blocked is the last word: {seqs:?}");
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "in order: {seqs:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_example_bundle_validates_and_installs() {
    // what `mmux push` checks before it lists the dir under [push]
    let (name, kind, files) = read_bundle(&example_dir()).unwrap();
    assert_eq!((name.as_str(), kind), ("agent-notify", BundleKind::Hook));
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"hook.toml") && paths.contains(&"run.sh"), "{paths:?}");
    // and the daemon accepts it (full manifest validation)
    let env = start().await;
    let mut c = env.client().await;
    let info = c.ok::<m::HookInstall>(&HookInstallParams { name: name.clone(), kind, sha256: bundle_sha256(&files), files }).await;
    assert_eq!(info.on, vec!["agent.state".to_string()]);
    assert!(env.daemon.bus.sinks().iter().any(|s| s.name() == "hook:agent-notify"));
    let readme = std::fs::read_to_string(example_dir().join("README.md")).unwrap();
    assert!(readme.contains("* -> mac topic:agent.*"), "README names the relay rule");
}
