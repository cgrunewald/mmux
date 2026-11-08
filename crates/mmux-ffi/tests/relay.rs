//! Bead 15: the relay inside the app (docs/relay.html "UI").
//!
//! ```text
//!  live:    Core(Live) ── local host  = mmuxd A ($MMUX_SOCKET)          ┐
//!                      └─ [hosts.beta] = mmuxd B (command connector:     ├─ AppNodes ─► Relay("mac")
//!                                        `mmuxd bridge --socket B`)      ┘
//!           mmuxd signal (on B) ─► relay ─► A (mmuxd listen) · store feed + status item
//!           relay kill-bridge ─► Relay::kill_bridge · relay.toml edits ─► set_config / config_error
//!  fixture: three-hosts.json + "relay": fixtures/relay.json ─► golden Relay tab view
//! ```
//!
//! Tests share process env (HOME, MMUX_*): each takes [`ENV`] first.

mod common;
#[path = "support/reap.rs"]
mod reap; // f41: no orphaned mmuxd (watchdog), 60 s start wait, nothing left under the test root

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration; // f41: Instant moved into support/reap.rs

use common::*;
use mmux_ffi::CoreMode;
use mmux_model::relay::RelayView;
use mmux_model::view::{InspectorContentView, ViewModel};
use serde_json::{json, Value};

static ENV: Mutex<()> = Mutex::new(());

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn vm(h: &H) -> ViewModel {
    h.core.with_state(|s| s.view())
}

/// The Relay tab body (opens it if needed).
fn relay_view(h: &H) -> Option<RelayView> {
    match vm(h).inspector.content {
        Some(InspectorContentView::Relay(r)) => Some(r),
        _ => None,
    }
}

// ================================================================ fixture

/// three-hosts.json naming `fixtures/relay.json` (absolute), in `dir`.
fn relay_fixture(dir: &Path) -> PathBuf {
    let mut fx: Value = serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    fx["relay"] = json!(manifest().join("fixtures/relay.json").display().to_string());
    let p = dir.join("fx.json");
    std::fs::write(&p, serde_json::to_string(&fx).unwrap()).unwrap();
    p
}

/// The fixture speaks the relay's real types: the snapshot is a `RelayState`,
/// every feed / scripted event a `RelayEvent` (a typo'd tag or field fails here).
#[test]
fn fixture_is_made_of_real_relay_types() {
    let fx: Value = serde_json::from_str(&std::fs::read_to_string(manifest().join("fixtures/relay.json")).unwrap()).unwrap();
    let st: mmux_relay::RelayState = serde_json::from_value(fx["snapshot"].clone()).unwrap();
    assert_eq!((st.nodes.len(), st.bridges.len(), st.feed.len()), (3, 2, 11));
    for e in fx["events"].as_array().unwrap() {
        let _: mmux_relay::RelayEvent = serde_json::from_value(e["event"].clone()).unwrap_or_else(|err| panic!("{e}: {err}"));
    }
    let parsed = mmux_ffi::relay::load_fixture(&relay_fixture(tempfile::tempdir().unwrap().path())).unwrap().unwrap();
    assert_eq!(parsed.events.len(), 2);
    assert_eq!(parsed.snapshot.utc_offset_min, -420);
}

/// `RelayState` → `RelaySnapshot` keeps every field the tab draws.
#[test]
fn snapshot_conversion_keeps_every_field() {
    use mmux_relay::{BridgeState, FeedEntry, NodeState, RelayEvent, RelayState};
    let st = RelayState {
        nodes: vec![NodeState { name: "atlas".into(), attached: true, queued: 2, local: false }],
        bridges: vec![BridgeState { id: "pg".into(), from: "atlas:5432".into(), to: "forge:5432".into(), up: true, active: 1, total: 3, bytes_up: 10, bytes_down: 20, error: Some("e".into()) }],
        feed: vec![FeedEntry { t_ms: 1_796_418_060_000, event: RelayEvent::NodeDetached { node: "atlas".into() } }],
        rules: vec!["* -> * topic:a.**".into()],
        config_error: Some("relay.toml:1: bad".into()),
    };
    let s = mmux_ffi::relay::snapshot(&st, -420);
    assert_eq!(s.utc_offset_min, -420);
    assert_eq!(serde_json::to_value(&s.nodes).unwrap(), serde_json::to_value(&st.nodes).unwrap());
    assert_eq!(serde_json::to_value(&s.bridges).unwrap(), serde_json::to_value(&st.bridges).unwrap());
    assert_eq!((s.feed[0].t_ms, s.feed[0].event.clone()), (st.feed[0].t_ms, json!({"type": "node_detached", "node": "atlas"})));
    assert_eq!((s.rules.clone(), s.config_error.clone()), (st.rules.clone(), st.config_error.clone()));
}

/// Fixture mode: three-hosts + relay.json → the populated Relay tab (golden), the
/// status item, the scripted denial toast, and a kill that takes the bridge down.
#[test]
fn fixture_relay_tab_golden() {
    let _env = env_lock();
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = relay_fixture(dir.path());
    let h = start(CoreMode::fixture(fx.display().to_string()).with_ctl(None, false), dir);
    h.core.command("relay open");
    until("relay tab with 13 feed rows", Duration::from_secs(5), || relay_view(&h).is_some_and(|r| r.feed.len() == 13));
    let r = relay_view(&h).unwrap();
    let golden = json!({
        "header": "Relay · 3 nodes · 2 bridges",
        "nodes": [["mbp", "attached", true], ["atlas", "attached · 2 queued", false], ["forge", "attached", false]],
        "bridges": [
            ["atlas:5432 → forge:5432", true, "2 open · 18 total · ↑1.2 MB ↓4.0 MB", null, "insp.relay.kill:pg"],
            ["forge:6379 → atlas:6379", false, "0 open · 0 total · ↑0 B ↓0 B", "denied: mmux relay allow 'forge -> atlas port:6379'", ""]
        ],
        "feed": [
            ["14:02:11", "atlas → forge", "deploy.rollback", "denied", "denied", "mmux relay allow 'atlas -> forge topic:deploy.rollback'"],
            ["14:02:00", "forge → atlas", "deploy.done", "12 ms", "ok", null],
            ["14:01:50", "atlas → forge", "db.query", "no handler for db.query", "failed", null],
            ["14:01:40", "atlas → mbp", "notify.build", "3 ms", "ok", null],
            ["14:01:20", "atlas", "push notify", "3f9a1c0e", "ok", null],
            ["14:01:10", "forge → atlas", "deploy.started", "9 ms", "ok", null],
            ["14:01:03", "forge → atlas", "port 6379", "denied", "denied", "mmux relay allow 'forge -> atlas port:6379'"],
            ["14:01:03", "bridge redis", "down", "denied: mmux relay allow 'forge -> atlas port:6379'", "info", null],
            ["14:01:03", "bridge pg", "up", "", "info", null],
            ["14:01:02", "forge", "attached", "", "info", null],
            ["14:01:01", "atlas", "attached", "2 queued", "info", null],
            ["14:01:01", "mbp", "attached", "", "info", null],
            ["14:01:00", "relay.toml", "loaded", "3 rules · 2 bridges", "info", null]
        ],
        "rules": ["forge -> atlas topic:deploy.**", "atlas -> forge port:5432", "* -> mac topic:notify.*"],
        "config_error": null,
        "empty": false
    });
    let got = json!({
        "header": r.header,
        "nodes": r.nodes.iter().map(|n| json!([n.name, n.detail, n.local])).collect::<Vec<_>>(),
        "bridges": r.bridges.iter().map(|b| json!([b.title, b.up, b.stats, b.error, b.kill_id])).collect::<Vec<_>>(),
        "feed": r.feed.iter().map(|f| json!([f.time, f.edge, f.topic, f.detail, f.level, f.allow_hint])).collect::<Vec<_>>(),
        "rules": r.rules,
        "config_error": r.config_error,
        "empty": r.empty.is_some(),
    });
    assert_eq!(got, golden, "\n got: {}", serde_json::to_string_pretty(&got).unwrap());
    assert_eq!(vm(&h).status.relay.as_deref(), Some("⇄ 2 bridges · 4 msgs"));
    let toasts: Vec<String> = h.obs.rec.lock().unwrap().toasts.iter().map(|t| t["text"].as_str().unwrap_or("").to_string()).collect();
    assert!(
        toasts.iter().any(|t| t == "atlas → forge deploy.rollback blocked · mmux relay allow 'atlas -> forge topic:deploy.rollback'"),
        "denial toast: {toasts:?}"
    );

    // kill (fixture: scripted the way the live relay reports it)
    h.core.command("relay kill-bridge pg");
    until("pg down", Duration::from_secs(5), || relay_view(&h).is_some_and(|r| !r.bridges[0].up));
    let r = relay_view(&h).unwrap();
    assert_eq!((r.bridges[0].error.as_deref(), r.bridges[0].kill_id.as_str()), (Some("killed"), ""));
    assert_eq!((r.feed[0].edge.as_str(), r.feed[0].topic.as_str(), r.feed[0].time.as_str()), ("bridge pg", "down", "14:02:12"));
}

/// A fixture without `"relay"` leaves the relay model untouched.
#[test]
fn fixture_without_relay_has_no_relay_state() {
    let _env = env_lock();
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let h = start(CoreMode::fixture(fixture_path().display().to_string()).with_ctl(None, false), dir);
    h.core.flush();
    assert!(h.core.with_state(|s| s.relay.is_empty()));
    assert_eq!(vm(&h).status.relay, None);
}

// =================================================================== live

/// `target/debug/mmuxd` (built once, like the relay tests' nested build).
fn mmuxd_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = manifest().join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let st = Command::new(cargo).args(["build", "-q", "-p", "mmuxd", "--bin", "mmuxd"]).current_dir(&root).status().expect("cargo build mmuxd");
        assert!(st.success(), "cargo build -p mmuxd failed");
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        let bin = target.join("debug/mmuxd").canonicalize().unwrap();
        assert!(bin.exists(), "{} missing", bin.display());
        bin
    })
    .clone()
}

/// A real `mmuxd serve` on a temp socket, HOME = its own dir (with
/// `~/.local/bin/mmuxd` so the command connector's probe finds it).
struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
    watch: reap::Watchdog, // f41
}

impl Daemon {
    fn start(root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmuxd_bin(), home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let child = clean(Command::new(mmuxd_bin()), &home)
            .args(["serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(home.join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let mut child = child;
        let watch = reap::Watchdog::start(child.id(), &home); // f41: killed with the test process, whatever kills it
        reap::wait_socket(&sock, &mut child, name, &home.join("mmuxd.log")); // f41: 60 s + ps state on failure
        Daemon { home, sock, child, watch }
    }

    /// `mmuxd <args>` against this daemon (a local process on that node).
    fn cli(&self, args: &[&str]) -> Command {
        let mut c = clean(Command::new(mmuxd_bin()), &self.home);
        c.args(args).env("MMUXD_SOCKET", &self.sock);
        c
    }

    fn signal(&self, args: &[&str]) -> i32 {
        let out = self.cli(&[&["signal"], args].concat()).output().unwrap();
        out.status.code().unwrap_or(-1)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.watch.stop(); // f41
    }
}

fn clean(mut c: Command, home: &Path) -> Command {
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k == "TERM_PROGRAM" {
            c.env_remove(k);
        }
    }
    c.env("HOME", home).env("SHELL", "/bin/sh").env_remove("XDG_RUNTIME_DIR").env_remove("XDG_STATE_HOME").env_remove("XDG_CONFIG_HOME");
    c
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn relay_toml(rules: &[&str], bridge: Option<(u16, &str, u16)>) -> String {
    let list: Vec<String> = rules.iter().map(|r| format!("  {r:?},")).collect();
    let mut t = format!("# test relay.toml\nallow = [\n{}\n]\n", list.join("\n"));
    if let Some((from, to, to_port)) = bridge {
        t += &format!("\n[[bridge]]\nid = \"pg\"\nfrom = \"beta:{from}\"\nto = \"{to}:{to_port}\"\n");
    }
    t
}

/// Write so the poller sees a new mtime/size even within one second.
fn write_config(p: &Path, text: &str) {
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, p).unwrap();
}

/// Live core, local host = mmuxd A, `[hosts.beta]` = mmuxd B: the relay attaches both,
/// routes B → A, the tab + status item show it, denials toast with the allow command,
/// kill-bridge reaches the relay, relay.toml edits (good and broken) are picked up and
/// `relay config` creates + opens a missing relay.toml.
#[test]
fn live_relay_routes_and_follows_relay_toml() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmr15").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let _reap = Reap(root.clone()); // f41: runs last (declared first): nothing left under root, even on a panic
    let a = Daemon::start(&root, "a");
    let b = Daemon::start(&root, "b");
    let local = mmux_ffi::hosts::local_name();

    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &a.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    let cfg_dir = root.join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.beta]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n",
            bin = mmuxd_bin().display(),
            sock = b.sock.display(),
            home = b.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let relay_cfg = root.join("relay.toml");
    std::env::set_var("MMUX_RELAY_CONFIG", &relay_cfg);
    // a bridge beta:P → local:Q (nothing listens on Q: it only has to come up)
    let (p, q) = (free_port(), free_port());
    write_config(&relay_cfg, &relay_toml(&["* -> * topic:demo.**", &format!("beta -> {local} port:{q}")], Some((p, &local, q))));

    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    let snap = |h: &H| h.core.with_state(|s| s.relay.snapshot.clone());
    until("both nodes attached", Duration::from_secs(30), || {
        let s = snap(&h);
        let att = |n: &str| s.nodes.iter().any(|x| x.name == n && x.attached);
        att(&local) && att("beta")
    });
    // events fold first (node rows default to remote); the relay's snapshot follows ≤ 250 ms later
    until("local node flagged by the snapshot", Duration::from_secs(2), || snap(&h).nodes.iter().any(|x| x.name == local && x.local));
    let s = snap(&h);
    assert_ne!(s.utc_offset_min, i32::MIN);
    h.core.command("relay open");

    // B → A: delivered, and the tab + status item show it
    let mut listen = a.cli(&["listen", "demo.**", "--once", "--json"]).stdout(Stdio::piped()).spawn().unwrap();
    let out = listen.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(out).read_line(&mut line);
        let _ = tx.send(line);
    });
    let got = loop {
        // until the listener is registered (it races its own bus.listen)
        assert_eq!(b.signal(&["demo.hello", "{\"n\":1}", "--to", &local]), 0);
        if let Ok(l) = rx.recv_timeout(Duration::from_millis(300)) {
            break l;
        }
    };
    let _ = listen.wait();
    let msg: Value = serde_json::from_str(got.trim()).unwrap();
    assert_eq!((msg["topic"].as_str(), msg["from"].as_str(), &msg["data"]), (Some("demo.hello"), Some("beta"), &json!({"n": 1})));
    let edge = format!("beta → {local}");
    until("routed row in the tab", Duration::from_secs(5), || {
        relay_view(&h).is_some_and(|r| r.feed.iter().any(|f| f.edge == edge && f.topic == "demo.hello" && f.level == "ok"))
    });
    let status = vm(&h).status.relay.unwrap_or_default();
    assert!(status.starts_with("⇄ 1 bridge · ") && status.contains(" msg"), "status: {status}");

    // denial: feed row + toast with the exact allow command
    assert_eq!(b.signal(&["other.thing", "--to", &local, "--wait", "--timeout", "5s"]), 3, "no rule for other.** (a request reports the denial)");
    let hint = format!("mmux relay allow 'beta -> {local} topic:other.thing'");
    until("denied row", Duration::from_secs(5), || relay_view(&h).is_some_and(|r| r.feed.iter().any(|f| f.level == "denied" && f.allow_hint.as_deref() == Some(hint.as_str()))));
    until("denial toast", Duration::from_secs(5), || h.obs.rec.lock().unwrap().toasts.iter().any(|t| t["text"].as_str().is_some_and(|x| x.contains(&hint))));

    // kill-bridge reaches the relay
    until("bridge up", Duration::from_secs(10), || snap(&h).bridges.iter().any(|x| x.id == "pg" && x.up));
    h.core.command("relay kill-bridge pg");
    until("bridge killed", Duration::from_secs(5), || snap(&h).bridges.iter().any(|x| x.id == "pg" && !x.up && x.error.as_deref() == Some("killed")));
    assert!(relay_view(&h).unwrap().bridges[0].kill_id.is_empty());

    // relay.toml edit: a new rule lets other.** through
    write_config(&relay_cfg, &relay_toml(&["* -> * topic:demo.**", "beta -> * topic:other.**"], None));
    until("new rules loaded", Duration::from_secs(5), || snap(&h).rules.iter().any(|r| r == "beta -> * topic:other.**"));
    // allowed now: the request reaches A, which has no handler (6), instead of denied (3)
    assert_eq!(b.signal(&["other.thing", "--to", &local, "--wait", "--timeout", "5s"]), 6);
    // broken relay.toml: error shown, previous rules stay active
    write_config(&relay_cfg, "allow = [\"beta -> \"]\n");
    until("config error", Duration::from_secs(5), || relay_view(&h).is_some_and(|r| r.config_error.is_some()));
    assert!(vm(&h).status.relay.unwrap_or_default().ends_with(" !"));
    assert_eq!(b.signal(&["other.thing", "--to", &local, "--wait", "--timeout", "5s"]), 6, "old config still active");

    // relay config: missing file → created (commented) and opened as a file tab
    std::fs::remove_file(&relay_cfg).unwrap();
    until("removed → empty config", Duration::from_secs(5), || snap(&h).rules.is_empty() && snap(&h).config_error.is_none());
    h.core.command("relay config");
    let text = std::fs::read_to_string(&relay_cfg).unwrap();
    assert!(text.starts_with("# mmux relay") && mmux_relay::policy::parse(&text).unwrap().allow.is_empty());
    let tab = h.core.with_state(|s| s.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active).cloned())).unwrap();
    assert_eq!((tab.resource.kind.as_str(), tab.resource.uri.as_str()), ("file", relay_cfg.display().to_string().as_str()));
    assert_eq!(h.core.with_state(|s| s.hosts.get(&tab.resource.host_id).map(|x| x.name.clone())), Some(local));
    h.core.shutdown();
    drop((a, b)); // f41: then `_reap` asserts nothing is left under root
}

/// f41: on drop (after the daemons, declared before them), nothing naming the
/// test root runs any more (`pgrep -f`), else it is killed and the test fails.
struct Reap(PathBuf);

impl Drop for Reap {
    fn drop(&mut self) { reap::assert_none_under(&self.0); }
}
