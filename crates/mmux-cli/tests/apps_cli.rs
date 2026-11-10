//! Bead f30: `mmux apps | net | fleet` as the built `mmux` binary, headless,
//! with a temp HOME / XDG / config.toml per test (nothing touches the real home).
//!
//! ```text
//!  test process: 3 in-process mmuxd (atlas, forge, gamma) on /tmp sockets + the Mac relay (StaticNodes)
//!                relay docs ◄─ load_docs(atlas) every 300 ms (what the app's relay gets from its controller)
//!  temp config.toml: [hosts.X] command connector `mmux daemon bridge --socket <X's socket>`
//!  mmux fleet enroll atlas forge gamma ─► the CLI's own controller (fleet key in $XDG_CONFIG_HOME/mmux/fleet)
//!  mmux apps install echo (no tty, no --yes) ─► exit 7, nothing installed
//!  mmux apps install echo --yes ─► 0 ─► status --json running ─► logs echo/server ─► v2 ─► rollback ─► v1
//!  mmux apps secret set (stdin; argv refused) · apps new demo --ts ─► install --yes ─► running · rm echo ─► gone
//!  net path from the design's network doc (no daemons, no hubs)
//! ```

mod support;

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_relay::{Nodes, Relay, StaticNodes};
use mmuxd::{server, Config, Daemon};
use serde_json::Value;
use support::mmux_bin;

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// The HOME this process started with (f65: the nested `cargo build` needs the real toolchain
/// config: under a temp HOME the sccache/mise rustc wrapper refuses an untrusted config).
static ORIG_HOME: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

/// Services started by the in-process daemons inherit this process's env:
/// point HOME / XDG_* at a temp dir once.
fn isolate_process_home() {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    ORIG_HOME.get_or_init(|| std::env::var_os("HOME")); // f65
    HOME.get_or_init(|| {
        let d = tmp("mfh");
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
    fn new() -> Home { Home { dir: tmp("mfc") } }
    fn p(&self) -> &Path { self.dir.path() }
    fn fleet_dir(&self) -> PathBuf { self.p().join("cfg/mmux/fleet") }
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
    /// (exit code, stdout, stderr); stdin = `input` (a pipe) or /dev/null — never a tty.
    fn run_in(&self, args: &[&str], input: Option<&str>) -> (i32, String, String) {
        let mut c = self.cmd(args);
        c.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
        let mut child = c.spawn().unwrap();
        if let Some(i) = input {
            child.stdin.take().unwrap().write_all(i.as_bytes()).unwrap();
        }
        let o = child.wait_with_output().unwrap();
        let r = (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
        eprintln!("$ mmux {}\n-> {}\n{}{}", args.join(" "), r.0, r.1, r.2);
        r
    }
    fn run(&self, args: &[&str]) -> (i32, String, String) { self.run_in(args, None) }
}

/// Run a CLI command off the async runtime.
async fn cli(home: &Arc<Home>, args: &[&str], input: Option<&str>) -> (i32, String, String) {
    let (h, args, input): (Arc<Home>, Vec<String>, Option<String>) = (home.clone(), args.iter().map(|s| s.to_string()).collect(), input.map(str::to_owned));
    tokio::task::spawn_blocking(move || h.run_in(&args.iter().map(String::as_str).collect::<Vec<_>>(), input.as_deref())).await.unwrap()
}

/// One in-process daemon (as `mmux_fakefleet` builds them), not enrolled.
struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    conn: HostConn,
}

async fn start_node(name: &str) -> Node {
    let dir = tmp("mfn");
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

/// f65: the ceiling of a wait on a condition a loaded machine only slows down (each wait returns
/// as soon as its condition holds).
const LOAD: Duration = Duration::from_secs(45);

/// f65: `$FAKE_SERVICE_BIN`, else `fake-service` built into `<target>/cli-bins` (its own target dir:
/// a `-p` build never relinks the `target/debug` binaries other tests exec, nor waits on their
/// lock), with the HOME this process started with; one builder at a time (flock), cargo only when
/// the binary is older than a source its dep-info names or a manifest (as mmux-ffi's
/// tests/common `bin` + apps_ffi `fake_service_bin`, f48/f59). `MMUX_TEST_REBUILD=1` forces it.
/// Then one exec, so macOS's first-exec assessment of a fresh build is not inside a service start.
fn fake_service() -> PathBuf {
    if let Some(b) = std::env::var_os("FAKE_SERVICE_BIN") {
        return PathBuf::from(b);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = mmux_bin().parent().and_then(Path::parent).expect("<target>/debug/mmux").join("cli-bins");
    std::fs::create_dir_all(&target).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join(".lock")).unwrap();
    // SAFETY: a valid open fd; the lock is released when `lock` drops (end of this fn).
    assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0, "flock");
    let out = target.join("debug/fake-service");
    if std::env::var_os("MMUX_TEST_REBUILD").is_some() || !fresh(&root, &out) {
        let t = Instant::now();
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        if let Some(h) = ORIG_HOME.get_or_init(|| std::env::var_os("HOME")) {
            c.env("HOME", h);
        }
        let st = c.args(["build", "-q", "-p", "mmux-fakefleet", "--bin", "fake-service", "--target-dir"]).arg(&target).current_dir(&root).status().expect("cargo build fake-service");
        assert!(st.success(), "cargo build -p mmux-fakefleet --bin fake-service --target-dir {} failed", target.display());
        eprintln!("f65: built fake-service into {} in {:.1}s", target.display(), t.elapsed().as_secs_f64());
    }
    let st = Command::new(&out).env_remove("MMUX_APP_SOCKET").env("FAKE_SERVICE", "warm").stdout(Stdio::null()).stderr(Stdio::null()).status().expect("fake-service");
    assert_eq!(st.code(), Some(2), "fake-service without an app socket exits 2");
    out.canonicalize().unwrap()
}

/// `bin` exists and is newer than every path its dep-info (`<bin>.d`) names that exists, and than
/// every manifest and the lockfile (mmux-ffi tests' check, f48/f59).
fn fresh(root: &Path, bin: &Path) -> bool {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let (Some(built), Ok(d)) = (mtime(bin), std::fs::read_to_string(bin.with_extension("d"))) else { return false };
    let Some((_, deps)) = d.lines().next().and_then(|l| l.split_once(": ")) else { return false };
    let deps = deps.replace("\\ ", "\0");
    let mut paths: Vec<PathBuf> = deps.split(' ').filter(|x| !x.is_empty()).map(|x| PathBuf::from(x.replace('\0', " "))).collect();
    if paths.is_empty() {
        return false;
    }
    paths.extend([root.join("Cargo.toml"), root.join("Cargo.lock")]);
    paths.extend(std::fs::read_dir(root.join("crates")).into_iter().flatten().flatten().map(|e| e.path().join("Cargo.toml")));
    paths.iter().all(|p| !p.exists() || mtime(p).is_some_and(|m| m <= built))
}

/// f65: `mmux <args>` again (every 200 ms, ≤ [`LOAD`]) until its stdout contains `needle`
/// (a service's own line reaches its log after `running`).
async fn cli_until(home: &Arc<Home>, args: &[&str], needle: &str) -> (i32, String, String) {
    let end = Instant::now() + LOAD;
    loop {
        let r = cli(home, args, None).await;
        if r.1.contains(needle) || Instant::now() >= end {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn echo_fixture() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mmux-fakefleet/tests/fixtures/echo-app") }

fn json(s: &str) -> Value { serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {s}")) }

/// `(app, role, node) → state` of a `status --json` output.
fn instances(status: &Value) -> Vec<(String, String, String, String, String)> {
    let mut out = Vec::new();
    for a in status["apps"].as_array().cloned().unwrap_or_default() {
        for i in a["instances"].as_array().cloned().unwrap_or_default() {
            let s = |k: &str| i[k].as_str().unwrap_or_default().to_owned();
            out.push((s("app"), s("role"), s("node"), s("state"), s("version")));
        }
    }
    out
}

fn running(status: &Value, app: &str, role: &str, node: &str) -> bool { instances(status).iter().any(|i| i.0 == app && i.1 == role && i.2 == node && i.3 == "running") }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_consent_status_logs_rollback_secrets_new_rm() {
    let fake = fake_service(); // f65: before the process HOME moves (the nested cargo needs the real one)
    isolate_process_home();
    let names = ["atlas", "forge", "gamma"];
    let mut nodes = Vec::new();
    for n in names {
        nodes.push(start_node(n).await);
    }
    // the Mac relay: node names + routing for the worker → server request
    let set = StaticNodes::new();
    for (n, node) in names.iter().zip(&nodes) {
        set.insert(n, node.conn.clone());
    }
    let relay = Relay::start(Arc::new(set.clone()) as Arc<dyn Nodes>, mmux_relay::RelayConfig::default(), "mac");
    for (n, node) in names.iter().zip(&nodes) {
        let end = tokio::time::Instant::now() + LOAD; // f43: the 45 s load ceiling, was a fixed 15 s
        while node.daemon.bus.node() != *n {
            assert!(tokio::time::Instant::now() < end, "{n} never attached to the relay");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let docs_sync = {
        let (relay, conn) = (relay.clone(), nodes[0].conn.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(d) = mmux_relay::accept::load_docs(&conn).await {
                    relay.set_fleet(d);
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        })
    };

    let home = Arc::new(Home::new());
    let cfg: String = names.iter().zip(&nodes).map(|(n, node)| host_toml(n, &node.sock)).collect();
    std::fs::write(home.p().join("config.toml"), cfg).unwrap();

    // ---- enroll
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas", "forge", "gamma"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    for n in names {
        assert!(out.contains(&format!("enrolled {n}  machine key sha256:")), "{out}");
    }
    assert!(out.contains("roster v3: atlas, forge, gamma"), "{out}");
    for node in &nodes {
        assert!(node.daemon.apps.fleetdocs.roster().is_some_and(|(_, r)| r.machines.len() == 3), "every daemon holds the roster");
    }
    let key = home.fleet_dir().join("fleet.key");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600, "fleet key 0600");

    // ---- install without --yes, stdin not a tty → exit 7, nothing installed
    let echo = mmux_fakefleet::stage(&echo_fixture(), &[("bin/fake-service", &fake)]).unwrap();
    let echo_dir = echo.path().display().to_string();
    for input in [None, Some("y\n")] {
        let (c, out, err) = cli(&home, &["apps", "install", &echo_dir], input).await;
        assert_eq!(c, 7, "no tty and no --yes must decline (stdin {input:?})\n{out}{err}");
        assert!(out.contains("echo 0.1.0") && out.contains("talk worker -> server"), "the plan is printed: {out}");
        assert!(err.contains("consent required") && err.contains("--yes"), "{err}");
    }
    let (c, out, _) = cli(&home, &["apps", "status", "--json"], None).await;
    assert_eq!(c, 0);
    assert!(instances(&json(&out)).is_empty(), "nothing installed: {out}");
    let (_, out, _) = cli(&home, &["fleet", "docs", "--json"], None).await;
    let d = json(&out);
    assert!(d["placement"]["apps"].as_object().is_none_or(|a| a.is_empty()) && d["policy"]["consent"].as_object().is_none_or(|a| a.is_empty()), "no placement, no consent: {out}");
    for node in &nodes {
        assert!(node.daemon.apps.supervisor.status().is_empty(), "no instance anywhere");
    }

    // ---- install --yes: the plan, the approval line, every node ok, instances running
    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir, "--yes"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("approved with --yes: the plan above"), "{out}");
    assert!(out.contains("installed echo 0.1.0"), "{out}");
    let (c, out, _) = cli(&home, &["apps", "status", "--json"], None).await;
    assert_eq!(c, 0);
    let st = json(&out);
    assert!(running(&st, "echo", "server", "atlas"), "{out}");
    assert!(instances(&st).iter().any(|i| i.1 == "worker" && i.2 == "forge"), "{out}");
    let v1 = instances(&st).iter().find(|i| i.1 == "server").unwrap().4.clone();
    let (c, out, _) = cli(&home, &["apps", "status", "echo"], None).await;
    assert_eq!(c, 0);
    assert!(out.contains("echo/server@atlas") && out.contains("running"), "{out}");
    assert_eq!(cli(&home, &["apps", "status", "nope"], None).await.0, 6, "unknown app → no instance");

    // ---- logs: the service's own line
    let (c, out, err) = cli_until(&home, &["apps", "logs", "echo/server"], "serving echo.*").await; // f65: a condition wait
    assert_eq!(c, 0, "{err}");
    assert!(out.contains("serving echo.*"), "{out}");
    let (c, out, _) = cli_until(&home, &["apps", "logs", "echo/worker", "--on", "forge"], "hello echo/worker on forge").await; // f65
    assert_eq!(c, 0);
    assert!(out.contains("hello echo/worker on forge"), "{out}");

    // ---- v2 (no new grants or talk: no prompt needed), then rollback to v1
    let toml = std::fs::read_to_string(echo.path().join("app.toml")).unwrap().replace("version = \"0.1.0\"", "version = \"0.2.0\"");
    std::fs::write(echo.path().join("app.toml"), toml).unwrap();
    let (c, out, err) = cli(&home, &["apps", "install", &echo_dir], None).await;
    assert_eq!(c, 0, "same permissions: no consent needed\n{out}{err}");
    assert!(out.contains("no new permissions") && out.contains("installed echo 0.2.0"), "{out}");
    let (_, out, _) = cli(&home, &["apps", "status", "echo", "--json"], None).await;
    let v2 = instances(&json(&out)).iter().find(|i| i.1 == "server").unwrap().4.clone();
    assert_ne!(v1, v2);
    let (c, out, err) = cli(&home, &["apps", "rollback", "echo"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains(&format!("rolled back echo 0.1.0 (tree {v1})")), "{out}");
    let (_, out, _) = cli(&home, &["apps", "status", "echo", "--json"], None).await;
    assert!(instances(&json(&out)).iter().any(|i| i.1 == "server" && i.3 == "running" && i.4 == v1), "v1 runs again: {out}");

    // ---- secrets: stdin only
    let (c, out, err) = cli(&home, &["apps", "secret", "set", "echo", "TOKEN"], Some("s3cret-value\n")).await;
    assert_eq!(c, 0, "{err}");
    assert!(!out.contains("s3cret") && !err.contains("s3cret"), "the value is never printed");
    let store = std::fs::read_to_string(home.fleet_dir().join("secrets.json")).unwrap();
    assert!(store.contains("\"s3cret-value\""), "stored without the newline: {store}");
    let (c, _, err) = cli(&home, &["apps", "secret", "set", "echo", "TOKEN", "argv-value"], Some("x")).await;
    assert_eq!(c, 2, "{err}");
    assert!(err.contains("never from argv"), "{err}");
    assert!(!std::fs::read_to_string(home.fleet_dir().join("secrets.json")).unwrap().contains("argv-value"));

    // ---- revoke: only what was granted
    let (c, _, err) = cli(&home, &["apps", "revoke", "echo", "pane.write", "--on", "atlas"], None).await;
    assert_eq!(c, 1, "{err}");
    assert!(err.contains("was not granted pane.write on atlas"), "{err}");

    // ---- apps new demo --ts → install --yes accepts it and it runs
    let work = tmp("mfw");
    let demo = work.path().join("demo");
    let (c, out, err) = cli(&home, &["apps", "new", "demo", "--ts", "--role", "server", "--role", "worker", "--dir", demo.to_str().unwrap()], None).await;
    assert_eq!(c, 0, "{err}");
    for f in ["app.toml", "service/main.ts", "package.json", "vendor/mmux-app-sdk.mjs", ".mmuxignore"] {
        assert!(demo.join(f).is_file(), "{f}: {out}");
    }
    let (c, _, err) = cli(&home, &["apps", "new", "demo", "--dir", demo.to_str().unwrap()], None).await;
    assert_eq!(c, 2, "a non-empty dir is refused");
    assert!(err.contains("not empty"), "{err}");
    let (c, out, err) = cli(&home, &["apps", "install", demo.to_str().unwrap(), "--yes"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("installed demo 0.1.0"), "{out}");
    let (_, out, _) = cli(&home, &["apps", "status", "demo", "--json"], None).await;
    let st = json(&out);
    assert!(instances(&st).iter().any(|i| i.1 == "server" && i.3 == "running"), "{out}");
    assert_eq!(instances(&st).iter().filter(|i| i.1 == "worker" && i.3 == "running").count(), 3, "worker on every machine: {out}");
    let (c, out, _) = cli_until(&home, &["apps", "logs", "demo/server"], "serving demo.* as server").await; // f65: a condition wait
    assert_eq!(c, 0);
    assert!(out.contains("serving demo.* as server"), "{out}");

    // ---- rm → gone everywhere
    let (c, out, err) = cli(&home, &["apps", "rm", "echo"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    let (_, out, _) = cli(&home, &["apps", "status", "--json"], None).await;
    assert!(!instances(&json(&out)).iter().any(|i| i.0 == "echo"), "{out}");
    for node in &nodes {
        assert!(node.daemon.apps.supervisor.status().iter().filter(|s| s.app == "echo").all(|s| s.state == mmux_proto::fleet::InstanceState::Stopped), "echo stopped on every daemon");
    }
    assert_eq!(cli(&home, &["apps", "logs", "echo/server"], None).await.0, 6);
    assert_eq!(cli(&home, &["apps", "rm", "demo"], None).await.0, 0);

    docs_sync.abort();
    let _ = tokio::time::timeout(Duration::from_secs(3), relay.stop()).await;
    for n in &nodes {
        n.daemon.shutdown().await;
    }
}

/// `net path` from the design's network doc: no daemons, no hubs.
#[test]
fn network_doc_and_path_without_live_hubs() {
    let home = Home::new();
    let design = home.p().join("network.toml");
    std::fs::write(&design, include_str!("../../mmux-fleet/tests/fixtures/network/design.toml")).unwrap();
    let (c, _, err) = home.run(&["net", "path", "omarchy", "beads-hub"]);
    assert_eq!(c, 2, "no network doc yet");
    assert!(err.contains("fleet network"), "{err}");

    let bad = home.p().join("bad.toml");
    std::fs::write(&bad, "[[fabric]]\nname = \"home\"\nlink = \"relay-mac\"\nhub = \"mac\"\n\n[[gateway]]\non = \"mac\"\nfabrics = [\"home\", \"nowhere\"]\n").unwrap();
    let (c, _, err) = home.run(&["fleet", "network", bad.to_str().unwrap()]);
    assert_eq!(c, 2, "{err}");
    assert!(err.contains("bad.toml:") && err.contains("nothing was signed"), "{err}");

    let (c, out, err) = home.run(&["fleet", "network", design.to_str().unwrap()]);
    assert_eq!(c, 0, "{err}");
    assert!(out.contains("network v1 signed"), "{out}");
    let (c, out, _) = home.run(&["net", "path", "omarchy", "beads-hub"]);
    assert_eq!(c, 0);
    assert_eq!(out, "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops\n");
    let (c, out, _) = home.run(&["net", "path", "omarchy", "beads-hub", "--json"]);
    assert_eq!(c, 0);
    assert_eq!(json(&out)["hops"].as_array().map(Vec::len), Some(4), "{out}");
    let (c, _, err) = home.run(&["net", "path", "omarchy", "nowhere"]);
    assert_eq!(c, 4, "no route: {err}");
    // the same doc again: no new version
    let (c, out, _) = home.run(&["fleet", "network", design.to_str().unwrap()]);
    assert_eq!(c, 0);
    assert!(out.contains("network v1 unchanged"), "{out}");
}

/// Usage, help and the argv-free secret rule need no fleet.
#[test]
fn usage_help_and_scaffold_rules() {
    let home = Home::new();
    let (c, out, _) = home.run(&["apps", "--help"]);
    assert_eq!(c, 0);
    assert!(out.contains("install <dir|git+…#sha> [--yes]") && out.contains("7 consent declined"), "{out}");
    for l in ["jobs [<app>] [--node N] [--json]", "--history [--role R] [--on N] [-n 20]", "jobs <app>.<role> --log [<run-id>|last]", "run <app>.<role> [--on N]", "new <name> --template job"] {
        assert!(out.contains(l), "apps --help lists `{l}`: {out}");
    }
    assert_eq!(home.run(&["apps", "jobs", "x", "--log"]).0, 2, "--log wants <app>.<role>");
    assert_eq!(home.run(&["apps", "status", "--history"]).0, 2, "--history goes with apps jobs");
    assert_eq!(home.run(&["net", "--help"]).0, 0);
    // net wait: a node is required, the timeout must parse; an unknown node is unreachable (4)
    assert_eq!(home.run(&["net", "wait"]).0, 2);
    assert_eq!(home.run(&["net", "wait", "devbox-7", "--timeout", "soon"]).0, 2);
    let (c, _, err) = home.run(&["net", "wait", "ghost", "--timeout", "200ms"]);
    assert_eq!(c, 4, "{err}");
    assert!(err.contains("ghost"), "{err}");
    assert_eq!(home.run(&["fleet", "--help"]).0, 0);
    assert_eq!(home.run(&["apps", "frobnicate"]).0, 2);
    assert_eq!(home.run(&["apps", "install"]).0, 2);
    assert_eq!(home.run(&["apps", "revoke", "x", "bogus.grant", "--on", "a"]).0, 2);
    assert_eq!(home.run(&["apps", "rm", "x", "--purge"]).0, 2, "--purge is refused, not ignored");
    let (c, _, err) = home.run(&["apps", "secret", "set", "app", "NAME", "value"]);
    assert_eq!(c, 2);
    assert!(err.contains("never from argv"), "{err}");
    let (c, _, _) = home.run(&["apps", "new", "Bad_Name"]);
    assert_eq!(c, 2);
    let (c, out, _) = home.run(&["apps", "new", "rs-demo", "--rust", "--role", "api"]);
    assert_eq!(c, 0, "{out}");
    let d = home.p().join("rs-demo");
    assert!(d.join("Cargo.toml").is_file() && d.join("src/main.rs").is_file(), "{out}");
    let toml = std::fs::read_to_string(d.join("app.toml")).unwrap();
    assert!(toml.contains("[roles.api]") && toml.contains("exec = [\"bin/rs-demo\"]"), "{toml}");
    // no hosts and no roster: status is empty, not an error
    let (c, out, _) = home.run(&["apps", "status"]);
    assert_eq!((c, out.trim()), (0, "no apps installed"));
}

/// Scheduled jobs through the built binary (headless, one machine): install a job role,
/// `apps run` fires it, `apps jobs` shows it, `--history` lists the stored runs (also after the
/// daemon's job state is reloaded), `--log` prints a run's stored output, `apps logs` the live one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scheduled_job_run_jobs_history_and_log() {
    isolate_process_home();
    let atlas = start_node("atlas").await;
    let set = StaticNodes::new();
    set.insert("atlas", atlas.conn.clone());
    let _relay = Relay::start(Arc::new(set) as Arc<dyn Nodes>, mmux_relay::RelayConfig::default(), "mac");
    let end = tokio::time::Instant::now() + LOAD;
    while atlas.daemon.bus.node() != "atlas" {
        assert!(tokio::time::Instant::now() < end, "atlas never attached to the relay");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let home = Arc::new(Home::new());
    std::fs::write(home.p().join("config.toml"), host_toml("atlas", &atlas.sock)).unwrap();
    let (c, out, err) = cli(&home, &["fleet", "enroll", "atlas"], None).await;
    assert_eq!(c, 0, "{out}{err}");

    let app = tmp("mfj");
    std::fs::write(
        app.path().join("app.toml"),
        "name = \"nightly\"\nversion = \"0.1.0\"\n\n[roles.backup]\nplace    = { count = 1, where = [\"node:atlas\"] }\nschedule = { cron = \"0 3 * * *\", tz = \"UTC\", overlap = \"skip\" }\nrun      = { exec = [\"sh\", \"job.sh\"] }\n",
    )
    .unwrap();
    std::fs::write(app.path().join("job.sh"), "echo \"backed up ($MMUX_JOB_TRIGGER)\"\necho \"warning: 1 file skipped\" >&2\n").unwrap();
    let dir = app.path().display().to_string();
    let (c, out, err) = cli(&home, &["apps", "install", &dir, "--yes"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains("scheduled job backup: every day at 03:00 UTC on 1 machine matching node:atlas (now atlas)"), "consent says the schedule: {out}");

    // apps jobs: scheduled, never run
    let (c, out, _) = cli(&home, &["apps", "jobs", "nightly"], None).await;
    assert_eq!(c, 0);
    assert!(out.contains("nightly/backup@atlas") && out.contains("every day at 03:00 UTC") && out.contains("never"), "{out}");

    // apps run: fires now; --log before any run says so
    let (c, _, err) = cli(&home, &["apps", "jobs", "nightly.backup", "--log"], None).await;
    assert_eq!(c, 6, "no stored run yet: {err}");
    let (c, out, err) = cli(&home, &["apps", "run", "nightly.backup"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.starts_with("nightly.backup@atlas: started run "), "{out}");
    let run_id = out.trim().rsplit(' ').next().unwrap().to_owned();

    // --history (JSON): the run, finished ok, with its output stored
    let (_, out, _) = cli_until(&home, &["apps", "jobs", "nightly", "--history", "--json"], "\"result\":\"ok\"").await;
    let runs = json(&out);
    let r = &runs.as_array().unwrap()[0];
    assert_eq!((r["id"].as_str(), r["trigger"].as_str(), r["role"].as_str(), r["node"].as_str(), r["exit"].as_i64()), (Some(run_id.as_str()), Some("manual"), Some("backup"), Some("atlas"), Some(0)), "{out}");
    assert_eq!(r["log"].as_str(), Some(format!("{run_id}.log").as_str()));
    // --history (table)
    let (c, out, _) = cli(&home, &["apps", "jobs", "nightly", "--history", "-n", "5"], None).await;
    assert_eq!(c, 0);
    assert!(out.starts_with("RUN ") && out.contains(&run_id) && out.contains("nightly/backup@atlas") && out.contains("apps run") && out.contains(" ok "), "{out}");
    // --log: last and by id; stdout plain, stderr tagged
    for which in [vec!["--log"], vec!["--log", run_id.as_str()]] {
        let mut args = vec!["apps", "jobs", "nightly.backup"];
        args.extend(which.iter().copied());
        let (c, out, err) = cli(&home, &args, None).await;
        assert_eq!(c, 0, "{out}{err}");
        assert!(out.starts_with(&format!("run {run_id} of nightly/backup@atlas: ok (manual)")), "{out}");
        assert!(out.contains("\nbacked up (manual)\n") && out.contains("\nerr| warning: 1 file skipped\n"), "{out}");
    }
    // the live log still shows it (apps logs)
    let (_, out, _) = cli(&home, &["apps", "logs", "nightly/backup"], None).await;
    assert!(out.contains("backed up (manual)"), "{out}");
    // the daemon's job state goes and comes back (as after a restart): the history is still there
    atlas.daemon.apps.jobs.shutdown_all().await;
    let (_, out, _) = cli(&home, &["apps", "jobs", "nightly", "--history", "--json"], None).await;
    assert!(out.contains(&run_id), "history is on disk, not in the scheduler: {out}");
    // apps rm: history and output deleted on the machine
    let jobs_dir = atlas.daemon.apps.state_dir().join("nightly/jobs");
    assert!(jobs_dir.join("backup.runs.jsonl").exists());
    let (c, out, err) = cli(&home, &["apps", "rm", "nightly"], None).await;
    assert_eq!(c, 0, "{out}{err}");
    let end = tokio::time::Instant::now() + LOAD;
    while jobs_dir.exists() {
        assert!(tokio::time::Instant::now() < end, "rm leaves {}", jobs_dir.display());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
