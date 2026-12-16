//! gh-47m (GH #5, #6): `mmux fleet` fails clearly on a machine that never
//! enrolled, says why `apps install` finds no candidate, and recovers a fleet
//! whose controller key was lost (`fleet enroll --replace-key`), headless, as
//! the built `mmux` binary with a temp HOME / XDG / config.toml.
//!
//! ```text
//!  test process: 2 in-process mmuxd (atlas, forge) on /tmp sockets + the Mac relay (node names)
//!  temp config.toml: [hosts.X] command connector `mmux daemon bridge --socket <X's socket>`
//!  label on an unenrolled host ─► exit 1 "<host> is not enrolled: run mmux fleet enroll <host>"
//!  enroll atlas forge ─► install a `label:gpu` app ─► no_candidate (… enrolled: atlas, forge)
//!  install echo ─► running ─► lose the fleet key ─► enroll: fleet_mismatch + "--replace-key"
//!  --replace-key without a tty and --yes ─► exit 7, nothing changed
//!  --replace-key --yes ─► same daemons (no restart): new pin, old docs + placed apps gone ─► install echo ─► running
//!  GH #13: apps stop echo/worker --node forge ─► stopped (held) ─► re-install keeps it ─► apps start ─► running
//! ```

mod support;

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::fleet::{exit, InstanceState};
use mmux_relay::{Nodes, Relay, StaticNodes};
use mmuxd::{server, Config, Daemon};
use serde_json::Value;
use support::mmux_bin;

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// The ceiling of a wait on a condition a loaded machine only slows down.
const LOAD: Duration = Duration::from_secs(45);

/// The HOME this process started with (a nested `cargo build` needs the real toolchain config).
static ORIG_HOME: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

/// Services started by the in-process daemons inherit this process's env: a temp HOME / XDG once.
fn isolate_process_home() {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    ORIG_HOME.get_or_init(|| std::env::var_os("HOME"));
    HOME.get_or_init(|| {
        let d = tmp("mrh");
        for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
            let p = d.path().join(sub);
            std::fs::create_dir_all(&p).unwrap();
            std::env::set_var(k, p);
        }
        d
    });
}

/// A temp home for the CLI: config.toml, fleet key, controller state.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home { Home { dir: tmp("mrc") } }
    fn p(&self) -> &Path { self.dir.path() }
    /// `$XDG_CONFIG_HOME/mmux/fleet`: the fleet key.
    fn key_dir(&self) -> PathBuf { self.p().join("cfg/mmux/fleet") }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(mmux_bin());
        c.args(args).current_dir(self.p());
        for k in ["MMUXD_SOCKET", "MMUX_SOCKET", "MMUX_VERBOSE", "MMUX_FLEET_CONTROL"] {
            c.env_remove(k);
        }
        let p = self.p();
        for (k, v) in [
            ("HOME", p.to_path_buf()),
            ("XDG_CONFIG_HOME", p.join("cfg")),
            ("XDG_DATA_HOME", p.join("data")),
            ("XDG_STATE_HOME", p.join("state")),
            ("XDG_CACHE_HOME", p.join("cache")),
            ("XDG_RUNTIME_DIR", p.join("run")),
            ("CLAUDE_CONFIG_DIR", p.join("claude")),
            ("CODEX_HOME", p.join("codex")),
            ("MMUX_CONFIG", p.join("config.toml")),
            ("MMUX_RELAY_CONFIG", p.join("cfg/mmux/relay.toml")),
            // no app is running: its ctl socket does not answer → headless
            ("MMUX_CTL", p.join("no-app.sock")),
        ] {
            c.env(k, v);
        }
        c.env("MMUX_BOOTSTRAP", "never");
        c
    }
    /// (exit code, stdout, stderr); stdin = /dev/null: never a tty.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.cmd(args).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()).output().unwrap();
        let r = (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
        eprintln!("$ mmux {}\n-> {}\n{}{}", args.join(" "), r.0, r.1, r.2);
        r
    }
}

/// Run a CLI command off the async runtime.
async fn cli(home: &Arc<Home>, args: &[&str]) -> (i32, String, String) {
    let (h, args): (Arc<Home>, Vec<String>) = (home.clone(), args.iter().map(|s| s.to_string()).collect());
    tokio::task::spawn_blocking(move || h.run(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
}

/// One in-process daemon, not enrolled.
struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    conn: HostConn,
}

async fn start_node(name: &str) -> Node {
    let dir = tmp("mrn");
    let mut cfg = Config::new(dir.path().join("run/mmuxd.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("data/plugins"));
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("test-relay-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { _dir: dir, sock, daemon, conn }
}

/// `[hosts.<n>]` reaching `sock` through `mmux daemon bridge`.
fn host_toml(n: &str, sock: &Path) -> String {
    format!("[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"sh -c {{cmd}}\"\n", mmux_bin().display(), sock.display())
}

/// `$FAKE_SERVICE_BIN`, else the workspace run's own `fake-service` ([`mmux_testkit::workspace_bin`]),
/// else one built into `<target>/cli-bins` (as apps_cli.rs), then one exec to warm it.
fn fake_service() -> PathBuf {
    if let Some(b) = std::env::var_os("FAKE_SERVICE_BIN") {
        return PathBuf::from(b);
    }
    let out = mmux_testkit::workspace_bin("fake-service").unwrap_or_else(build_fake_service);
    let st = Command::new(&out).env_remove("MMUX_APP_SOCKET").env("FAKE_SERVICE", "warm").stdout(Stdio::null()).stderr(Stdio::null()).status().expect("fake-service");
    assert_eq!(st.code(), Some(2), "fake-service without an app socket exits 2");
    out.canonicalize().unwrap()
}

fn build_fake_service() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = mmux_bin().parent().and_then(Path::parent).expect("<target>/debug/mmux").join("cli-bins");
    std::fs::create_dir_all(&target).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join(".lock")).unwrap();
    // SAFETY: a valid open fd; the lock is released when `lock` drops (end of this fn).
    assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0, "flock");
    let out = target.join("debug/fake-service");
    if !mmux_testkit::cargo_bin_fresh(&out) {
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        if let Some(h) = ORIG_HOME.get_or_init(|| std::env::var_os("HOME")) {
            c.env("HOME", h);
        }
        let st = c.args(["build", "-q", "-p", "mmux-fakefleet", "--bin", "fake-service", "--target-dir"]).arg(&target).current_dir(&root).status().expect("cargo build fake-service");
        assert!(st.success(), "cargo build fake-service failed");
    }
    out
}

fn echo_fixture() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mmux-fakefleet/tests/fixtures/echo-app") }

fn json(s: &str) -> Value { serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {s}")) }

/// `(app, role, node, state)` of a `status --json` output.
fn instances(status: &Value) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    for a in status["apps"].as_array().cloned().unwrap_or_default() {
        for i in a["instances"].as_array().cloned().unwrap_or_default() {
            let s = |k: &str| i[k].as_str().unwrap_or_default().to_owned();
            out.push((s("app"), s("role"), s("node"), s("state")));
        }
    }
    out
}

/// Wait (≤ [`LOAD`]) for `cond`.
async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + LOAD;
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Is an instance of `app` up (not stopped/failed) on `d`?
fn runs(d: &Daemon, app: &str) -> bool { d.apps.supervisor.status().iter().any(|s| s.app == app && matches!(s.state, InstanceState::Starting | InstanceState::Running | InstanceState::Unhealthy | InstanceState::Backoff)) }

/// GH #5: labelling a machine that never enrolled fails and stores nothing.
#[test]
fn label_on_an_unenrolled_host_exits_1() {
    let home = Home::new();
    std::fs::write(home.p().join("config.toml"), host_toml("atlas", &home.p().join("no-daemon.sock"))).unwrap();
    let (c, out, err) = home.run(&["fleet", "label", "atlas", "gpu"]);
    assert_eq!(c, 1, "{out}{err}");
    assert!(err.contains("atlas is not enrolled: run mmux fleet enroll atlas"), "{err}");
    assert!(!out.contains("applied when it enrolls"), "{out}");
    let (_, out, _) = home.run(&["fleet", "docs", "--json"]);
    assert_eq!(json(&out)["roster"]["machines"].as_object().map_or(0, |m| m.len()), 0, "{out}");
    // the flag is enroll's only
    let (c, _, err) = home.run(&["fleet", "label", "atlas", "gpu", "--replace-key"]);
    assert_eq!(c, exit::USAGE, "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_candidate_names_the_roster_and_replace_key_recovers_a_lost_fleet_key() {
    let fake = fake_service(); // before the process HOME moves (a nested cargo needs the real one)
    isolate_process_home();
    let names = ["atlas", "forge"];
    let mut nodes = Vec::new();
    for n in names {
        nodes.push(start_node(n).await);
    }
    // the Mac relay names the nodes (reconcile waits for the node name)
    let set = StaticNodes::new();
    for (n, node) in names.iter().zip(&nodes) {
        set.insert(n, node.conn.clone());
    }
    let relay = Relay::start(Arc::new(set.clone()) as Arc<dyn Nodes>, mmux_relay::RelayConfig::default(), "mac");
    for (n, node) in names.iter().zip(&nodes) {
        wait_until(&format!("{n} attached to the relay"), || node.daemon.bus.node() == *n).await;
    }
    let (atlas, forge) = (&nodes[0].daemon, &nodes[1].daemon);

    let home = Arc::new(Home::new());
    let cfg: String = names.iter().zip(&nodes).map(|(n, node)| host_toml(n, &node.sock)).collect();
    std::fs::write(home.p().join("config.toml"), &cfg).unwrap();

    // ---- enroll; labels on an enrolled machine still work
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas", "forge"]).await;
    assert_eq!(c, 0, "{out}{err}");
    let (c, out, err) = cli(&home, &["fleet", "label", "forge", "big"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("forge: labels big (roster v"), "{out}");

    // ---- GH #5: a label no machine has → no_candidate names the roster
    let gpu = mmux_fakefleet::stage(&echo_fixture(), &[("bin/fake-service", &fake)]).unwrap();
    let toml = std::fs::read_to_string(gpu.path().join("app.toml")).unwrap().replace("name = \"echo\"", "name = \"gpu-echo\"").replace("where = [\"node:atlas\"]", "where = [\"label:gpu\"]");
    std::fs::write(gpu.path().join("app.toml"), toml).unwrap();
    let (c, out, err) = cli(&home, &["apps", "install", gpu.path().to_str().unwrap(), "--yes"]).await;
    assert_ne!(c, 0, "{out}{err}");
    assert!(err.contains("no_candidate") && err.contains("(no machine in the roster has that label; enrolled: atlas, forge)"), "{err}");

    // ---- echo runs on atlas (server) and forge (worker)
    let echo = mmux_fakefleet::stage(&echo_fixture(), &[("bin/fake-service", &fake)]).unwrap();
    let echo_dir = echo.path().display().to_string();
    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir, "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    wait_until("echo up on atlas and forge", || runs(atlas, "echo") && runs(forge, "echo")).await;
    let old_fleet = atlas.apps.fleetdocs.pinned().expect("atlas pinned");

    // ---- lose the controller key (the controller's docs stay): the controller's own store refuses it
    std::fs::remove_file(home.key_dir().join("fleet.key")).unwrap();
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas"]).await;
    assert_ne!(c, 0, "{out}{err}");
    assert!(err.contains("fleet_mismatch") && err.contains("mmux fleet enroll atlas --replace-key"), "the recovery is named: {err}");

    // ---- the app set up again from scratch: a fresh controller (new key, no docs), the same machines
    let home = Arc::new(Home::new());
    std::fs::write(home.p().join("config.toml"), &cfg).unwrap();
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas"]).await;
    assert_eq!(c, exit::VERIFY, "{out}{err}");
    assert!(err.contains("fleet_mismatch"), "{err}");
    assert!(err.contains("mmux fleet enroll atlas --replace-key"), "the daemon's error names the flag: {err}");
    assert_eq!(atlas.apps.fleetdocs.pinned(), Some(old_fleet.clone()));

    // ---- --replace-key without a tty and without --yes: refused, nothing changed
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas", "--replace-key"]).await;
    assert_eq!(c, exit::CONSENT_DECLINED, "{out}{err}");
    assert!(err.contains("--yes") && err.contains("nothing was changed"), "{err}");
    assert_eq!(atlas.apps.fleetdocs.pinned(), Some(old_fleet.clone()), "still the old pin");
    assert!(atlas.apps.fleetdocs.placement().is_some() && runs(atlas, "echo"), "still the old placement");

    // ---- --replace-key --yes: the same daemon objects (no restart) take the new key
    let old_machine = atlas.apps.fleetdocs.identity("atlas", vec![]).fingerprint;
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas", "--replace-key", "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("enrolled atlas  machine key sha256:") && out.contains("roster v1: atlas"), "{out}");
    let new_fleet = atlas.apps.fleetdocs.pinned().expect("atlas pinned");
    assert_ne!(new_fleet, old_fleet, "the pin in memory is the new key");
    let pin_file = std::fs::read_to_string(atlas.apps.fleetdocs.dir().join("fleet.pub")).unwrap();
    assert_eq!(pin_file.trim(), new_fleet.as_b64(), "and on disk");
    assert_ne!(atlas.apps.fleetdocs.identity("atlas", vec![]).fingerprint, old_machine, "a new machine key");
    assert!(atlas.apps.fleetdocs.placement().is_none(), "the old placement is gone");
    assert_eq!(atlas.apps.fleetdocs.roster().map(|r| r.0), Some(1), "the new fleet's roster v1 (no stale v3 held)");
    wait_until("the old echo server stops on atlas", || !runs(atlas, "echo")).await;

    // forge: the daemon's mismatch names the flag; --replace-key --yes recovers it too
    let (c, _, err) = cli(&home, &["fleet", "enroll", "forge"]).await;
    assert_eq!(c, exit::VERIFY, "{err}");
    assert!(err.contains("mmux fleet enroll forge --replace-key"), "{err}");
    assert!(runs(forge, "echo"), "a refused enroll changes nothing");
    let (c, out, err) = cli(&home, &["fleet", "enroll", "forge", "--replace-key", "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("roster v2: atlas, forge"), "{out}");
    wait_until("the old echo worker stops on forge", || !runs(forge, "echo")).await;
    assert_eq!(forge.apps.fleetdocs.pinned(), Some(new_fleet.clone()));
    assert_eq!(atlas.apps.fleetdocs.roster().map(|r| r.0), Some(2), "atlas got the new roster");

    // the old placements are gone from status; a fresh install works
    let (c, out, _) = cli(&home, &["apps", "status", "--json"]).await;
    assert_eq!(c, 0);
    assert!(instances(&json(&out)).iter().all(|i| i.3 != "running"), "nothing of the old fleet runs: {out}");
    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir, "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("installed echo 0.1.0"), "{out}");
    wait_until("echo up again on atlas and forge", || runs(atlas, "echo") && runs(forge, "echo")).await;
    let (c, out, _) = cli(&home, &["apps", "status", "--json"]).await;
    assert_eq!(c, 0);
    let st = instances(&json(&out));
    assert!(st.iter().any(|i| i.0 == "echo" && i.1 == "server" && i.2 == "atlas" && i.3 == "running"), "{out}");

    let _ = tokio::time::timeout(Duration::from_secs(3), relay.stop()).await;
    for n in &nodes {
        n.daemon.shutdown().await;
    }
}

/// GH #13 through the built binary, headless: `apps stop echo/worker --node forge`
/// stops forge's worker only, `apps status` says `stopped (held)` (`reason: held`),
/// a re-install keeps it stopped, `apps start` brings it back. Bad targets exit 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apps_stop_and_start_hold_one_role_on_one_machine() {
    let fake = fake_service();
    isolate_process_home();
    let names = ["atlas", "forge"];
    let mut nodes = Vec::new();
    for n in names {
        nodes.push(start_node(n).await);
    }
    let set = StaticNodes::new();
    for (n, node) in names.iter().zip(&nodes) {
        set.insert(n, node.conn.clone());
    }
    let relay = Relay::start(Arc::new(set.clone()) as Arc<dyn Nodes>, mmux_relay::RelayConfig::default(), "mac");
    for (n, node) in names.iter().zip(&nodes) {
        wait_until(&format!("{n} attached to the relay"), || node.daemon.bus.node() == *n).await;
    }
    let (atlas, forge) = (&nodes[0].daemon, &nodes[1].daemon);
    let home = Arc::new(Home::new());
    let cfg: String = names.iter().zip(&nodes).map(|(n, node)| host_toml(n, &node.sock)).collect();
    std::fs::write(home.p().join("config.toml"), &cfg).unwrap();
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas", "forge"]).await;
    assert_eq!(c, 0, "{out}{err}");
    let echo = mmux_fakefleet::stage(&echo_fixture(), &[("bin/fake-service", &fake)]).unwrap();
    let echo_dir = echo.path().display().to_string();
    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir, "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    wait_until("echo up on atlas and forge", || runs(atlas, "echo") && runs(forge, "echo")).await;

    assert_eq!(cli(&home, &["apps", "stop", "echo"]).await.0, exit::USAGE, "a role is required");
    assert_eq!(cli(&home, &["apps", "stop", "echo/worker", "--node", "atlas,forge"]).await.0, exit::USAGE, "one node at a time");
    let (c, _, err) = cli(&home, &["apps", "stop", "echo/nope", "--node", "forge"]).await;
    assert_eq!(c, exit::USAGE, "{err}");
    assert!(err.contains("echo has no role nope"), "{err}");

    let (c, out, err) = cli(&home, &["apps", "stop", "echo/worker", "--node", "forge"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("stopped echo/worker on forge") && out.contains("echo/worker: stops on forge"), "{out}");
    wait_until("forge's worker stops", || !runs(forge, "echo")).await;
    assert!(runs(atlas, "echo"), "the server on atlas is untouched");
    let (c, out, _) = cli(&home, &["apps", "status", "echo"]).await;
    assert_eq!(c, 0);
    assert!(out.lines().any(|l| l.starts_with("echo/worker@forge ") && l.contains(" stopped (held) ")), "{out}");
    let (_, out, _) = cli(&home, &["apps", "status", "--json"]).await;
    let held = json(&out)["apps"][0]["instances"].as_array().cloned().unwrap_or_default().into_iter().find(|i| i["role"] == "worker" && i["node"] == "forge");
    assert_eq!(held.as_ref().map(|i| (i["state"].clone(), i["reason"].clone())), Some((Value::from("stopped"), Value::from("held"))), "{out}");

    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir, "--yes"]).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("warning [held] role worker: stopped on forge"), "{out}");
    assert!(!runs(forge, "echo"), "a re-install keeps it stopped");

    let (c, out, err) = cli(&home, &["apps", "start", "echo/worker", "--node", "forge", "--json"]).await;
    assert_eq!(c, 0, "{out}{err}");
    let v = json(&out);
    assert_eq!((v["held"].as_array().map(Vec::len), v["changes"][0]["added"][0].as_str()), (Some(0), Some("forge")), "{out}");
    wait_until("forge's worker is back", || runs(forge, "echo")).await;

    let _ = tokio::time::timeout(Duration::from_secs(3), relay.stop()).await;
    for n in &nodes {
        n.daemon.shutdown().await;
    }
}
