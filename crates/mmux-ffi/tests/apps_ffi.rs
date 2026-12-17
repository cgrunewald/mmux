//! f34: the Mac app is the fleet's control plane (harness/apps/CONTRACTS.md §9.9, §12).
//!
//! ```text
//!  live:    Core(Live, MMUX_KEYS=file:) ── local host = mmuxd "mac" ($MMUX_SOCKET) ─┐ Controller (DirectLink over Inner.hosts)
//!                                       └─ [hosts.atlas] = mmuxd atlas (command)    ┘ + Relay("mac") with the controller's docs
//!           ctl apps install <echo-b> ─► consent sheet ─► ctl apps consent cancel ─► nothing installed
//!           ctl apps install <echo-a> ─► consent approve ─► server@atlas running in `ctl apps`
//!           ctl apps panel echo-a/board call {request server echo.hi} ─► app.ui.request ─► atlas ─► reply
//!           echo-b's panel claiming app echo-a ─► still sent as echo-b ─► fleet policy: denied
//!           undeclared topic ─► denied, nothing on the bus · 150 calls ─► 50 busy · ../ file ─► refused
//!  fixture: apps.json ─► 2 apps, fixture replies through the bridge, panel files, scripted changes
//!           panel `context` (workspace / focused pane / worktree) ─► watch ─► focus + workspace
//!           changes pushed as `{panel, event: {context}}`, a burst coalesced, nothing when unchanged
//! ```
//!
//! Daemons are real `mmuxd serve` processes (as tests/relay.rs) with the fake fleet's
//! `fake-service` as the app service; the process env (HOME, MMUX_*) is per test, under [`env_lock`].
//! f59: `mmuxd` is `tests/common`'s `bin` (built once per nextest run, not a `cargo build` per test
//! process), `fake-service` is built next to it only when stale, and every daemon runs under f41's
//! watchdog with the reaper's leftover assertion at the end.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::ctl_client::Client;
use mmux_ffi::CoreMode;
use serde_json::{json, Value};

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The live test's `mmuxd` (f59: [`common::bin`], built at most once per nextest run).
fn mmuxd_bin() -> PathBuf {
    bin("mmuxd")
}

/// f59: `$FAKE_SERVICE_BIN`, else the workspace run's own `fake-service` when fresh
/// ([`mmux_testkit::workspace_bin`]), else mmux-fakefleet's `fake-service` in `tests/common`'s bins dir
/// (`<target>/ffi-bins`, under its lock): no cargo at all when the binary is newer than every source
/// its dep-info names and every manifest (a no-op `cargo build` costs 7–15 s on a loaded machine and
/// queues on cargo's lock). Call it before the test changes HOME (cargo needs the real toolchain).
fn fake_service_bin() -> PathBuf {
    if let Some(b) = std::env::var_os("FAKE_SERVICE_BIN") {
        return PathBuf::from(b);
    }
    // a workspace run linked it for mmux-fakefleet's own tests: no cargo
    if let Some(b) = mmux_testkit::workspace_bin("fake-service") {
        return b;
    }
    let root = manifest().join("../..");
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target")).join("ffi-bins");
    std::fs::create_dir_all(&target).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join(".lock")).unwrap();
    // SAFETY: a valid open fd; the lock is released when `lock` drops (end of this fn).
    assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0, "flock");
    let out = target.join("debug/fake-service");
    if !mmux_testkit::cargo_bin_fresh(&out) {
        let t = Instant::now();
        let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "-q", "-p", "mmux-fakefleet", "--bin", "fake-service", "--target-dir"])
            .arg(&target)
            .current_dir(&root)
            .status()
            .expect("cargo build fake-service");
        assert!(st.success(), "cargo build -p mmux-fakefleet --bin fake-service failed");
        eprintln!("f59: built fake-service into {} in {:.1}s", target.display(), t.elapsed().as_secs_f64());
    }
    out.canonicalize().unwrap()
}

/// A real `mmuxd serve` on a temp socket, HOME = its own dir.
struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
    watch: reap::Watchdog, // f59 (f41): killed with the test process, whatever kills it
}

impl Daemon {
    fn start(root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmuxd_bin(), home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let log = home.join("mmuxd.log");
        let mut cmd = clean(Command::new(mmuxd_bin()), &home);
        cmd.args(["serve", "--socket"]).arg(&sock).stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(&log).unwrap());
        // watchdog + ≤ 60 s socket wait (ps state + log on a stall or an early exit)
        let (child, watch) = spawn_daemon(cmd, &home, &sock, &log);
        eprintln!("mmuxd {name} up");
        Daemon { home, sock, child, watch }
    }
}

impl Drop for Daemon {
    /// SIGTERM (mmuxd stops its app instances), then SIGKILL; then anything still running
    /// from this daemon's home (its supervised `fake-service`s) — even on a panic.
    fn drop(&mut self) {
        let _ = Command::new("kill").arg("-TERM").arg(self.child.id().to_string()).status();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        kill_daemon(&mut self.child, &mut self.watch);
        reap::kill_under(&self.home);
    }
}

use reap::procs_under;

/// Last line of defence on a panic: nothing started under the test's temp root survives it
/// (f59: f41's `assert_none_under`, which only kills while the thread is already panicking).
struct Reaper(PathBuf);

impl Drop for Reaper {
    fn drop(&mut self) {
        reap::assert_none_under(&self.0);
    }
}

fn clean(mut c: Command, home: &Path) -> Command {
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k == "TERM_PROGRAM" {
            c.env_remove(k);
        }
    }
    c.env("HOME", home).env("SHELL", "/bin/sh").env_remove("XDG_RUNTIME_DIR").env_remove("XDG_STATE_HOME").env_remove("XDG_CONFIG_HOME").env_remove("XDG_DATA_HOME").env_remove("XDG_CACHE_HOME");
    c
}

/// What `mmux fleet enroll <node> --headless` does: a Controller with the CLI's file key and
/// state dirs under `home`, straight to the node's daemon socket.
fn headless_enroll(home: &Path, sock: &Path, node: &str) {
    use mmux_core::conn::{Backoff, ConnectOpts, HostConn};
    use mmux_core::connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui};
    use mmux_fleetctl::{Controller, DirectLink, FileKeyProvider, FileSecrets};
    use std::sync::Arc;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let connector: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_path_buf()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts { client_name: "mmux-cli-test".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_secs(1)), ..Default::default() };
        let conn = HostConn::connect(node, connector, ui, opts).await.expect("connect");
        let direct = Arc::new(DirectLink::new());
        direct.add(node, Arc::new(conn));
        let keys = home.join(".config/mmux/fleet");
        let ctl = Controller::new(direct, Arc::new(FileKeyProvider::new(keys.clone())), Arc::new(FileSecrets::new(keys)), &home.join(".local/share/mmux/fleet")).unwrap();
        ctl.enroll(node).await.expect("headless enroll");
        assert!(ctl.roster().is_some_and(|r| r.1.machines.contains_key(node)));
    });
}

/// ctl call → `result` (panics on a transport error; `Err(error)` on a ctl error).
fn ctl(c: &mut Client, args: Value) -> Result<Value, String> {
    let r = c.call("apps", args).expect("ctl transport");
    if r["ok"] == true {
        Ok(r["result"].clone())
    } else {
        Err(r["error"].as_str().unwrap_or_default().to_owned())
    }
}

/// One of f30's `apps.*` ctl verbs (what `mmux apps|net|fleet` sends to the running app).
fn verb(c: &mut Client, cmd: &str, args: Value) -> Result<Value, String> {
    let r = c.call(cmd, args).expect("ctl transport");
    if r["ok"] == true {
        Ok(r["result"].clone())
    } else {
        Err(r["error"].as_str().unwrap_or_default().to_owned())
    }
}

/// Wait until `target`'s own output says it serves (`serving echo.*`, fake-service's line after
/// `bus.serve`). `running` in the status is not readiness: the supervisor sets it when the
/// process is spawned (mmuxd apps/supervisor.rs), before the service has said `app.hello` or
/// registered `bus.serve`; until then the bus answers `no handler`. Prints how long it took
/// (spawn → serving); on a timeout, the supervisor's and the service's lines and the status.
fn wait_serving(c: &mut Client, target: &str, limit: Duration) {
    let t = Instant::now();
    loop {
        let logs = verb(c, "apps.logs", json!({"target": target}));
        let lines: Vec<Value> = logs.as_ref().ok().and_then(|v| v["logs"][0]["lines"].as_array().cloned()).unwrap_or_default();
        let at = |needle: &str| lines.iter().find(|l| l["text"].as_str().is_some_and(|x| x.contains(needle))).and_then(|l| l["t_ms"].as_u64());
        if let Some(served) = at("serving echo.*") {
            let spawned = at("started pid").unwrap_or(served);
            eprintln!("{target}: serving {} ms after its spawn (waited {:?})", served.saturating_sub(spawned), t.elapsed());
            return;
        }
        if t.elapsed() > limit {
            panic!("{target} never said `serving echo.*` in {limit:?}\nlogs: {logs:?}\nstatus: {:?}", verb(c, "apps.status", json!({})));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// f63: until `apps.plan` of `source` places every role: the roster lists a node (from the CLI's
/// enroll) before the app's link to it is up, and a plan then fails `no apps cap: <node>`.
fn wait_placeable(c: &mut Client, source: &str) {
    let t = Instant::now();
    loop {
        match verb(c, "apps.plan", json!({"source": source})) {
            Ok(_) => return,
            Err(e) if t.elapsed() < Duration::from_secs(30) && e.contains("no apps cap") => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => panic!("{source} never placeable: {e}"),
        }
    }
}

fn words(w: &[&str]) -> Value {
    json!({ "words": w })
}

fn app_row<'a>(list: &'a Value, app: &str) -> Option<&'a Value> {
    list["apps"].as_array()?.iter().find(|a| a["name"] == app)
}

fn instance_state(list: &Value, app: &str, key: &str) -> Option<String> {
    app_row(list, app)?["instances"].as_array()?.iter().find(|i| i["key"] == key).and_then(|i| i["state"].as_str()).map(str::to_owned)
}

/// The relay tab's feed as text.
fn relay_feed(h: &H) -> String {
    h.core.with_state(|s| serde_json::to_string(&s.relay.snapshot).unwrap_or_default())
}

#[test]
fn live_install_consent_and_panel_bridge() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mma").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let _reaper = Reaper(root.clone()); // dropped after the daemons, before the temp dir
    let fake = fake_service_bin();
    let mac = Daemon::start(&root, "m");
    let atlas = Daemon::start(&root, "atlas");
    let local = mmux_ffi::hosts::local_name();

    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
    std::env::remove_var("MMUX_KEYS"); // the default: the CLI's $XDG_CONFIG_HOME/mmux/fleet/
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml")); // none: app traffic obeys the signed policy only
    let cfg = root.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.atlas]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n",
            bin = mmuxd_bin().display(),
            sock = atlas.sock.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);

    // the terminal first: `mmux fleet enroll atlas --headless` (FileKeyProvider + state at the
    // CLI's XDG paths); the app must sign with that same key, or atlas answers fleet_mismatch
    let key_file = home.join(".config/mmux/fleet/fleet.key");
    headless_enroll(&home, &atlas.sock, "atlas");
    let key0 = std::fs::read(&key_file).expect("the CLI's fleet key");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let cdir = tempfile::Builder::new().prefix("mmac").tempdir_in("/tmp").unwrap();
    let sock = cdir.path().join("c.sock");
    let h = start(CoreMode::Live { ctl_socket: Some(sock.display().to_string()), ctl: true, connect: true }, cdir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(180)));

    // both daemons enrolled by the app's controller (file keys), the Mac is the control node
    let t = Instant::now();
    loop {
        let l = ctl(&mut c, json!({})).unwrap();
        let nodes: Vec<String> = serde_json::from_value(l["fleet"]["nodes"].clone()).unwrap_or_default();
        if nodes.contains(&local) && nodes.contains(&"atlas".to_string()) {
            assert_eq!(l["fleet"]["keys"], "file");
            assert_eq!(l["fleet"]["control"], local.as_str());
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "not enrolled: {l}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read(&key_file).unwrap(), key0, "the app signs with the CLI's fleet key");

    let echo_a = mmux_fakefleet::stage(&manifest().join("fixtures/apps/test/echo-a"), &[("bin/fake-service", &fake)]).unwrap();
    let echo_b = mmux_fakefleet::stage(&manifest().join("fixtures/apps/test/echo-b"), &[("bin/fake-service", &fake)]).unwrap();
    let src = |d: &tempfile::TempDir| d.path().display().to_string();

    wait_placeable(&mut c, &src(&echo_b)); // f63: atlas in the roster (headless enroll) ≠ the app connected to it yet
    // ---- cancel → nothing installed
    let p = ctl(&mut c, words(&["install", &src(&echo_b)])).unwrap();
    assert_eq!((p["pending"].clone(), p["consent"]["app"].clone()), (json!(true), json!("echo-b")), "{p}");
    assert!(p["consent"]["machines"]["atlas"]["roles"].as_array().unwrap().contains(&json!("server")), "{p}");
    until("consent sheet in the model", Duration::from_secs(5), || h.core.with_state(|s| s.apps.consent.is_some()));
    let r = ctl(&mut c, words(&["consent", "cancel"])).unwrap();
    assert_eq!(r["approved"], false, "{r}");
    let l = ctl(&mut c, json!({})).unwrap();
    assert!(app_row(&l, "echo-b").is_none(), "cancelled install shows up: {l}");
    assert!(l["consent"].is_null() && l["fleet"]["pending"].as_array().unwrap().is_empty(), "{l}");
    assert!(ctl(&mut c, words(&["consent", "approve"])).is_err(), "no sheet open any more");

    // ---- approve → running
    let p = ctl(&mut c, words(&["install", &src(&echo_a)])).unwrap();
    assert_eq!(p["consent"]["app"], "echo-a");
    let rep = ctl(&mut c, words(&["consent", "approve"])).unwrap();
    assert_eq!(rep["nodes"]["atlas"]["ok"], true, "{rep}");
    let key = "echo-a/server@atlas";
    let t = Instant::now();
    loop {
        let l = ctl(&mut c, words(&["--json"])).unwrap();
        if instance_state(&l, "echo-a", key).as_deref() == Some("running") {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "{key} not running in ctl apps: {l}");
        std::thread::sleep(Duration::from_millis(100));
    }
    // readiness = the service's own line, not the spawn; 60 s: on this shared machine a fresh
    // exec has been seen to stall > 30 s under memory pressure (`mmuxd … did not start`)
    wait_serving(&mut c, "echo-a/server", Duration::from_secs(60));
    // echo-b with --yes (no sheet): its server runs next to echo-a's
    let rep = ctl(&mut c, words(&["install", &src(&echo_b), "--yes"])).unwrap();
    assert_eq!(rep["nodes"]["atlas"]["ok"], true, "{rep}");

    // ---- the panel bridge (what the JS bridge sends)
    let call = |c: &mut Client, panel: &str, msg: Value| ctl(c, words(&["panel", panel, "call", &msg.to_string()])).unwrap();
    // a service that is (re)starting answers not_found until it serves again (SDKs retry it too)
    let t = Instant::now();
    let r = loop {
        let r = call(&mut c, "echo-a/board", json!({"id": 1, "op": "request", "args": ["server", "echo.hi", {"n": 1}]}));
        if r["ok"] == true || t.elapsed() > Duration::from_secs(10) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if r["ok"] != true {
        let log = std::fs::read_to_string(atlas.home.join("mmuxd.log")).unwrap_or_default();
        eprintln!("atlas mmuxd.log (tail):\n{}", log.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"));
        // the service's own output and the supervisor's view, to tell crash-loop / not serving / misrouted apart
        eprintln!("echo-a/server logs: {:?}", verb(&mut c, "apps.logs", json!({"target": "echo-a/server"})));
        eprintln!("echo-a status: {:?}", verb(&mut c, "apps.status", json!({"app": "echo-a"})));
        eprintln!("relay feed: {}", relay_feed(&h));
        eprintln!("processes under the root:\n{}", procs_under(&root));
    }
    eprintln!("first panel request answered after {:?}", t.elapsed());
    assert_eq!((r["id"].clone(), r["ok"].clone()), (json!(1), json!(true)), "{r}");
    assert_eq!((r["value"]["node"].clone(), r["value"]["data"]["n"].clone()), (json!("atlas"), json!(1)), "{r}");

    // echo-b's panel claims echo-a: still sent as echo-b, which may not talk to its server
    let r = call(&mut c, "echo-b/board", json!({"id": 2, "op": "request", "app": "echo-a", "args": ["server", "echo.hi", {"app": "echo-a"}]}));
    assert_eq!((r["ok"].clone(), r["value"]["code"].clone()), (json!(false), json!("denied")), "claimed app must not be used: {r}");
    // the relay's signed policy: echo-a's talk rule is scoped to echo-a, and the call came as echo-b
    let m = r["value"]["message"].as_str().unwrap();
    assert!(m.contains("relay policy denies") && m.contains("app_scope") && m.contains("app echo-b cannot use it"), "a policy denial for echo-b: {r}");

    // undeclared topic: denied by the bridge, nothing on the bus
    let r = call(&mut c, "echo-a/board", json!({"id": 3, "op": "request", "args": ["server", "secret.dump", {}]}));
    assert_eq!(r["value"]["code"], "denied", "{r}");
    assert!(r["value"]["message"].as_str().unwrap().contains("does not declare"), "{r}");
    std::thread::sleep(Duration::from_millis(400));
    let feed = relay_feed(&h);
    assert!(feed.contains("echo.hi"), "the relay feed shows routed requests: {feed}");
    assert!(!feed.contains("secret.dump"), "an undeclared topic reached the bus: {feed}");

    // 150 calls in under a second: 100 pass, 50 busy
    let t = Instant::now();
    let mut busy = 0;
    for n in 0..150 {
        let r = call(&mut c, "echo-a/rate", json!({"id": n, "op": "status"}));
        if r["value"]["code"] == "busy" {
            busy += 1;
        }
    }
    assert!(t.elapsed() < Duration::from_secs(1), "150 calls took {:?}", t.elapsed());
    assert_eq!(busy, 50);
    // the limit is per panel
    assert_eq!(call(&mut c, "echo-a/board", json!({"id": 9, "op": "status"}))["ok"], true);

    // panel files come from the controller's staged copy; ../ is refused
    let f = ctl(&mut c, words(&["file", "echo-a", "web/index.html"])).unwrap();
    assert!(f["text"].as_str().unwrap().contains("echo-a board"), "{f}");
    for bad in ["../../../../etc/hosts", "web/../../echo-b/web/index.html", "/etc/hosts"] {
        assert!(ctl(&mut c, words(&["file", "echo-a", bad])).is_err(), "{bad} served");
    }

    // ---- f30's CLI verbs over ctl (`mmux apps …` while the app runs)
    let st = verb(&mut c, "apps.status", json!({"app": "echo-a"})).unwrap();
    assert_eq!(st["apps"][0]["name"], "echo-a", "{st}");
    let lg = verb(&mut c, "apps.logs", json!({"target": "echo-a/server", "on": ["atlas"], "follow": false})).unwrap();
    assert_eq!(lg["logs"][0]["node"], "atlas", "{lg}");
    assert!(verb(&mut c, "apps.logs", json!({"target": "nope"})).unwrap_err().contains("no_instance"));
    let d = verb(&mut c, "apps.fleet.docs", json!({})).unwrap();
    assert!(d["roster"]["machines"]["atlas"].is_object(), "{d}");
    assert!(verb(&mut c, "apps.net.path", json!({"from": "mac", "to": "atlas"})).is_err(), "no network doc yet");
    let sec = verb(&mut c, "apps.secret.set", json!({"app": "echo-a", "name": "token", "value": "s3cr3t-value"})).unwrap();
    assert!(sec["bytes"] == 12 && !sec.to_string().contains("s3cr3t"), "{sec}");
    // GH #13: `mmux apps stop|start` while the app runs: a hold on the whole role, shown as held, then lifted
    let stop = verb(&mut c, "apps.stop", json!({"target": "echo-a/server"})).unwrap();
    assert!(stop["held"] == true && stop["replaced"]["version"].as_u64().unwrap_or(0) > 0, "{stop}");
    let st = verb(&mut c, "apps.status", json!({"app": "echo-a"})).unwrap();
    assert!(st.to_string().contains("held"), "{st}");
    assert!(verb(&mut c, "apps.stop", json!({"target": "echo-a"})).unwrap_err().contains("<app>/<role>"));
    assert!(verb(&mut c, "apps.stop", json!({"target": "echo-a/nope"})).unwrap_err().contains("no role nope"));
    let start = verb(&mut c, "apps.start", json!({"target": "echo-a/server"})).unwrap();
    assert!(start["held"] == false && start["replaced"]["version"].as_u64().unwrap_or(0) > 0, "{start}");
    verb(&mut c, "apps.rm", json!({"app": "echo-b"})).unwrap();
    assert!(verb(&mut c, "apps.status", json!({"app": "echo-b"})).unwrap_err().contains("no_instance"));
    // the plan asks; install without approve:true never installs (the app does not approve for the CLI)
    let plan = verb(&mut c, "apps.plan", json!({"source": src(&echo_b)})).unwrap();
    assert_eq!((plan["app"].clone(), plan["consent"]["needs_prompt"].clone()), (json!("echo-b"), json!(true)), "{plan}");
    for args in [json!({"source": src(&echo_b)}), json!({"source": src(&echo_b), "approve": false})] {
        let e = verb(&mut c, "apps.install", args).unwrap_err();
        assert!(e.contains("consent_required"), "{e}");
    }
    assert!(verb(&mut c, "apps.status", json!({"app": "echo-b"})).is_err(), "installed without approve");
    assert!(h.core.with_state(|s| s.apps.consent.is_none()), "no sheet for a CLI install");
    let rep = verb(&mut c, "apps.install", json!({"source": src(&echo_b), "approve": true})).unwrap();
    assert_eq!((rep["approved"].clone(), rep["report"]["nodes"]["atlas"]["ok"].clone()), (json!(true), json!(true)), "{rep}");
    assert!(verb(&mut c, "apps.nope", json!({})).is_err());

    // ---- fu-agents: `--set` through the running app (the UX-pass gap "`--set` via running app
    // refused"). The CLI's ctl path (apps.plan/apps.install `set`) and the consent sheet (`apps install
    // … --set`) stage exactly the bundle the headless controller stages: the same tree sha (the bundle's
    // bytes, its app.toml [config] defaults included) and the same config values.
    let sets = [("workers".to_owned(), "5".to_owned()), ("loud".to_owned(), "true".to_owned())];
    let set_words = json!(["workers=5", "loud=true"]);
    let cfg_app = |name: &str| {
        let d = mmux_fakefleet::stage(&manifest().join("fixtures/apps/test/echo-b"), &[("bin/fake-service", &fake)]).unwrap();
        let toml = std::fs::read_to_string(d.path().join("app.toml")).unwrap().replace("name = \"echo-b\"", &format!("name = \"{name}\""));
        std::fs::write(d.path().join("app.toml"), format!("{toml}\n[config]\nworkers = {{ type = \"int\", default = 2, min = 1, max = 8 }}\nloud = {{ type = \"bool\", default = false }}\n")).unwrap();
        d
    };
    let direct = |d: &tempfile::TempDir| {
        // the headless path (`mmux apps install --set --headless`): its own controller's stage_with
        let st = tempfile::Builder::new().prefix("mmd").tempdir_in("/tmp").unwrap();
        let ctl = mmux_fleetctl::Controller::new(
            std::sync::Arc::new(mmux_fleetctl::DirectLink::default()),
            std::sync::Arc::new(mmux_fleetctl::FileKeyProvider::new(st.path().join("keys"))),
            std::sync::Arc::new(mmux_fleetctl::FileSecrets::new(st.path().join("secrets"))),
            &st.path().join("ctl"),
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let staged = rt.block_on(ctl.stage_with(&src(d), &sets)).unwrap();
        let config: serde_json::Map<String, Value> = staged.manifest.config.iter().filter_map(|(k, f)| Some((k.clone(), f.default.clone()?))).collect();
        (staged.tree, Value::Object(config))
    };
    let placed_tree = |c: &mut Client, app: &str| verb(c, "apps.fleet.docs", json!({})).unwrap()["placement"]["apps"][app]["bundle"].as_str().map(str::to_owned);
    let echo_c = cfg_app("echo-c");
    let (want_tree, want_config) = direct(&echo_c);
    assert_eq!(want_config, json!({"workers": 5, "loud": true}));
    let plan = verb(&mut c, "apps.plan", json!({"source": src(&echo_c), "set": set_words})).unwrap();
    assert_eq!((&plan["tree"], &plan["config"]), (&json!(want_tree), &want_config), "ctl plan with set = the headless stage: {plan}");
    let plain = verb(&mut c, "apps.plan", json!({"source": src(&echo_c)})).unwrap();
    assert_ne!(plain["tree"], plan["tree"], "the values are part of the bundle");
    assert_eq!(plain["config"], json!({"workers": 2, "loud": false}));
    // approved for one tree, asked to install another (other values): refused, nothing installed
    let e = verb(&mut c, "apps.install", json!({"source": src(&echo_c), "approve": true, "set": ["workers=6"], "tree": want_tree})).unwrap_err();
    assert!(e.contains("consent_required") && e.contains("plan again"), "{e}");
    assert!(verb(&mut c, "apps.status", json!({"app": "echo-c"})).is_err(), "installed another tree than approved");
    let rep = verb(&mut c, "apps.install", json!({"source": src(&echo_c), "approve": true, "set": set_words, "tree": want_tree})).unwrap();
    assert_eq!(rep["report"]["nodes"]["atlas"]["ok"], true, "{rep}");
    assert_eq!(placed_tree(&mut c, "echo-c").as_deref(), Some(want_tree.as_str()), "the CLI's ctl path installs the headless bundle");
    // the consent sheet: `ctl apps install <src> --set …` shows the values, approve installs that tree
    let echo_d = cfg_app("echo-d");
    let (want_tree, want_config) = direct(&echo_d);
    assert!(ctl(&mut c, words(&["status", "--set", "workers=5"])).unwrap_err().contains("--set applies to `apps install` only"));
    let p = ctl(&mut c, words(&["install", &src(&echo_d), "--set", "workers=5", "--set=loud=true"])).unwrap();
    assert_eq!(p["pending"], true, "{p}");
    assert_eq!((&p["consent"]["tree"], &p["consent"]["config"]), (&json!(want_tree), &want_config), "the sheet's plan: {p}");
    until("consent sheet in the model", Duration::from_secs(5), || h.core.with_state(|s| s.apps.consent.is_some()));
    let rep = ctl(&mut c, words(&["consent", "approve"])).unwrap();
    assert_eq!(rep["nodes"]["atlas"]["ok"], true, "{rep}");
    assert_eq!(placed_tree(&mut c, "echo-d").as_deref(), Some(want_tree.as_str()), "the sheet installs the headless bundle");
    // live settings while the app runs (`mmux apps config` = apps.config / apps.config.set; the Apps tab's
    // Settings form = core's `apps set` → AppAction config): in the signed placement, on top of the bundle's values
    let v = verb(&mut c, "apps.config", json!({"app": "echo-c"})).unwrap();
    let workers = v["fields"].as_array().unwrap().iter().find(|f| f["key"] == "workers").cloned().unwrap();
    assert_eq!((&workers["default"], &workers["effective"]["atlas"], &v["machines"]), (&json!(5), &json!(5), &json!(["atlas"])), "{v}");
    let ch = verb(&mut c, "apps.config.set", json!({"app": "echo-c", "on": "atlas", "set": ["workers=7"]})).unwrap();
    assert_eq!((&ch["changed"], &ch["applies"]["atlas"]), (&json!(true), &json!(["workers 5 → 7"])), "{ch}");
    let e = verb(&mut c, "apps.config.set", json!({"app": "echo-c", "set": ["workers=99", "loud=false"]})).unwrap_err();
    assert!(e.starts_with("invalid:") && e.contains("above max 8"), "{e}");
    let cfg = |h: &H, k: &str| h.core.with_state(|s| s.apps.app("echo-c").and_then(|a| a.config.clone()).and_then(|c| c.fields.into_iter().find(|f| f.key == k)));
    until("the model has atlas's value", Duration::from_secs(10), || cfg(&h, "workers").is_some_and(|f| f.on.get("atlas") == Some(&json!(7))));
    assert!(cfg(&h, "loud").is_some_and(|f| f.app.is_none()), "a refused change keeps nothing");
    h.core.dispatch(mmux_model::store::Intent::Command { text: "apps set echo-c '*' loud false".into() });
    until("the form's change reached the controller", Duration::from_secs(10), || cfg(&h, "loud").is_some_and(|f| f.app == Some(json!(false))));
    assert_eq!(verb(&mut c, "apps.fleet.docs", json!({})).unwrap()["placement"]["apps"]["echo-c"]["config"], json!({"loud": false}));
    verb(&mut c, "apps.rm", json!({"app": "echo-c"})).unwrap();
    verb(&mut c, "apps.rm", json!({"app": "echo-d"})).unwrap();

    drop(c);
    drop(h);
    drop((mac, atlas));
    // leak check: no daemon or app instance from this run is left (≤ 10 s for stragglers)
    reap::assert_none_under(&root);
}

#[test]
fn fixture_apps_feed_the_model_and_the_bridge() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmaf").tempdir_in("/tmp").unwrap();
    let s = dir.path().join("c.sock").display().to_string();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = manifest().join("fixtures/apps.json");
    let h = start(CoreMode::fixture(fx.display().to_string()).with_ctl(Some(s), true), dir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(20)));

    until("fixture apps in the model", Duration::from_secs(10), || h.core.with_state(|s| s.apps.apps.len() == 2));
    let l = ctl(&mut c, json!({})).unwrap();
    assert!(app_row(&l, "beads-fleet").is_some() && app_row(&l, "fleet-health").is_some(), "{l}");
    assert_eq!(instance_state(&l, "fleet-health", "fleet-health/probe@forge").as_deref(), Some("failed"));
    assert!(l["status_items"].as_array().unwrap().iter().any(|i| i["id"] == "status.app:beads-fleet"), "{l}");

    // the bridge answers from the fixture's replies, as the panel's app only
    let call = |c: &mut Client, panel: &str, msg: Value| ctl(c, words(&["panel", panel, "call", &msg.to_string()])).unwrap();
    let r = call(&mut c, "beads-fleet/board", json!({"id": 1, "op": "request", "args": ["server", "board.list", {}]}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["value"]["columns"][0]["name"], "ready");
    let r = call(&mut c, "fleet-health/x", json!({"id": 2, "op": "request", "app": "beads-fleet", "args": ["server", "board.list", {}]}));
    assert_eq!(r["value"]["code"], "denied", "fleet-health declares no server role: {r}");
    let r = call(&mut c, "beads-fleet/board", json!({"id": 3, "op": "status"}));
    assert_eq!(r["value"]["instances"].as_array().unwrap().len(), 3, "{r}");

    // panel files from fixtures/apps/board/
    let f = ctl(&mut c, words(&["file", "beads-fleet", "index.html"])).unwrap();
    assert!(f["text"].as_str().unwrap().contains("board.js"), "{f}");
    assert!(ctl(&mut c, words(&["file", "beads-fleet", "board.js"])).unwrap()["text"].as_str().unwrap().contains("mmux.app.request"));
    assert!(ctl(&mut c, words(&["file", "beads-fleet", "../apps.json"])).is_err(), "../ served");

    // blob URLs (docs/apps.md §16): `mmux-app://beads-fleet/_blob/<id>` serves the blob whose bytes
    // hash to id (fixtures/apps/board-blobs/shot.png), whole or a Range; other apps / bad ids get nothing
    const SHOT: &str = "sha256-76e8238997badc8a87761fcc7ae35d82c1995713b7981c3a20dbe1b2d31fe90d";
    let b = ctl(&mut c, words(&["file", "beads-fleet", &format!("_blob/{SHOT}")])).unwrap();
    assert_eq!((b["size"].as_u64(), b["total"].as_u64(), b["type"].as_str(), b["status"].as_u64()), (Some(3040), Some(3040), Some("image/png"), Some(200)), "{b}");
    assert_eq!(format!("sha256-{}", b["sha256"].as_str().unwrap()), SHOT, "the bytes hash to the id");
    let b = ctl(&mut c, words(&["file", "beads-fleet", &format!("_blob/{SHOT}"), "bytes=1000-1999"])).unwrap();
    assert_eq!((b["size"].as_u64(), b["offset"].as_u64(), b["status"].as_u64()), (Some(1000), Some(1000), Some(206)), "{b}");
    let b = ctl(&mut c, words(&["file", "beads-fleet", &format!("_blob/{SHOT}"), "bytes=3000-"])).unwrap();
    assert_eq!((b["size"].as_u64(), b["offset"].as_u64()), (Some(40), Some(3000)), "an open range ends at the blob's end: {b}");
    assert!(ctl(&mut c, words(&["file", "beads-fleet", &format!("_blob/{SHOT}"), "bytes=4000-"])).is_err(), "past the end");
    assert!(ctl(&mut c, words(&["file", "fleet-health", &format!("_blob/{SHOT}")])).is_err(), "another app's blob");
    assert!(ctl(&mut c, words(&["file", "beads-fleet", &format!("_blob/sha256-{}", "0".repeat(64))])).is_err(), "unknown blob");
    assert!(ctl(&mut c, words(&["file", "beads-fleet", "_blob/../apps.json"])).is_err(), "bad id");

    // logs from the fixture
    let r = ctl(&mut c, words(&["logs", "beads-fleet", "worker@forge"])).unwrap();
    assert!(r["lines"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("claimed mr-4kq")), "{r}");

    // scripted instance changes arrive (backoff at 1.5 s, running again at 3 s)
    let st = |h: &H| h.core.with_state(|s| s.apps.app("beads-fleet").and_then(|a| a.instances.iter().find(|i| i.key == "beads-fleet/worker@forge").map(|i| i.state.clone())));
    until("worker@forge backoff", Duration::from_secs(10), || st(&h).as_deref() == Some("backoff"));
    until("worker@forge running again", Duration::from_secs(10), || st(&h).as_deref() == Some("running"));

    // consent over ctl answers the fixture sheet
    h.core.dispatch(mmux_model::store::Intent::AppConsent { plan: json!({"app": "fleet-health", "version": "1.0.2", "machines": {}}) });
    until("sheet", Duration::from_secs(5), || h.core.with_state(|s| s.apps.consent.is_some()));
    let r = ctl(&mut c, words(&["consent", "approve"])).unwrap();
    assert_eq!(r["approved"], true, "{r}");
    assert!(h.core.with_state(|s| s.apps.consent.is_none()));
}

/// The fixture fleet records the panel requests it answers (`ctl apps requests [<app>]`, oldest first, the
/// last 64): how scripts/os-e2e.sh reads back what a real keyboard typed into the typer panel's fields.
#[test]
fn fixture_records_panel_requests() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmar").tempdir_in("/tmp").unwrap();
    let s = dir.path().join("c.sock").display().to_string();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = manifest().join("fixtures/apps-typer.json");
    let h = start(CoreMode::fixture(fx.display().to_string()).with_ctl(Some(s), true), dir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(20)));
    until("typer in the model", Duration::from_secs(10), || h.core.with_state(|s| s.apps.app("typer").is_some()));
    let call = |c: &mut Client, msg: Value| ctl(c, words(&["panel", "typer/form", "call", &msg.to_string()])).unwrap();
    for (n, v) in ["B", "Bu", "Buy milk 42!"].iter().enumerate() {
        let r = call(&mut c, json!({"id": n, "op": "request", "args": ["echo", "typed", {"field": "title", "value": v}]}));
        assert_eq!(r["ok"], true, "{r}");
    }
    // a topic the app does not serve is refused by the bridge before the fleet: not recorded
    let r = call(&mut c, json!({"id": 9, "op": "request", "args": ["echo", "other", {}]}));
    assert_eq!(r["value"]["code"], "denied", "{r}");
    let log = ctl(&mut c, words(&["requests", "typer"])).unwrap();
    let vals: Vec<&str> = log.as_array().unwrap().iter().map(|r| r["data"]["value"].as_str().unwrap()).collect();
    assert_eq!(vals, ["B", "Bu", "Buy milk 42!"], "{log}");
    assert_eq!(log[0]["role"], "echo");
    assert_eq!(log[0]["topic"], "typed");
    assert!(ctl(&mut c, words(&["requests", "nope"])).unwrap().as_array().unwrap().is_empty());
    // the panel's page and script are served from fixtures/apps/typer/
    let f = ctl(&mut c, words(&["file", "typer", "web/typer.js"])).unwrap();
    assert!(f["text"].as_str().unwrap().contains("\"typed\""), "{f}");
}

/// The `{panel, event: {context}}` pushes Swift got for `panel`.
fn context_pushes(h: &H, panel: &str) -> Vec<Value> {
    h.core.flush();
    h.obs.rec.lock().unwrap().panel_replies.iter().filter(|r| r["panel"] == panel).filter_map(|r| r["event"].get("context").cloned()).collect()
}

/// The panel bridge's `context` op and its pushes (§12.2): computed in the core from the model,
/// for the window showing the panel; only changes, coalesced, only while the page watches.
#[test]
fn panel_context_follows_workspace_and_focus() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmac").tempdir_in("/tmp").unwrap();
    let s = dir.path().join("c.sock").display().to_string();
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    let fx = manifest().join("fixtures/apps.json");
    let h = start(CoreMode::fixture(fx.display().to_string()).with_ctl(Some(s), true), dir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(20)));
    until("fixture apps in the model", CAP, || h.core.with_state(|s| s.apps.apps.len() == 2));
    let panel = "beads-fleet/board";
    use mmux_testkit::CAP;
    let call = |c: &mut Client, msg: Value| ctl(c, words(&["panel", panel, "call", &msg.to_string()])).unwrap();
    let cmd = |text: &str| h.core.dispatch(mmux_model::store::Intent::Command { text: text.into() });
    // the model's own answer: workspace 1 (mmux), its focused pane `test` on atlas in feat-fanout
    let focused = || h.core.with_state(|s| s.focused_pane().map(|p| (s.host_name(p.host_id), p.pane_id.to_string())));
    let (node, pane) = focused().expect("fixture focus");

    // one-shot read: what the window shows, nothing private
    let r = call(&mut c, json!({"id": 1, "op": "context", "app": "fleet-health"}));
    assert_eq!(r["ok"], true, "{r}");
    let v = &r["value"];
    assert_eq!(v["workspace"], json!({"id": "1", "index": "1", "name": "mmux"}), "{v}");
    assert_eq!(v["pane"], json!({"node": node, "pane": pane}), "{v}");
    assert_eq!(v["worktree"], json!({"node": "atlas", "path": "~/src/mmux.worktrees/feat-fanout", "branch": "feat/fanout"}), "{v}");
    assert_eq!(v["panel"], json!({"app": "beads-fleet", "panel": "board"}), "the panel's app, never the page's claim: {v}");
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["pane", "panel", "workspace", "worktree"], "{v}");
    assert!(v["pane"].as_object().unwrap().len() == 2 && v["worktree"].get("cwd").is_none(), "{v}");
    // not watching: a workspace switch pushes nothing
    cmd("workspace 2");
    until("workspace 2", CAP, || h.core.with_state(|s| s.ws_index() == "2"));
    cmd("workspace 1");
    until("workspace 1", CAP, || h.core.with_state(|s| s.ws_index() == "1"));
    let r = call(&mut c, json!({"id": 2, "op": "status"}));
    assert_eq!(r["ok"], true);
    assert!(context_pushes(&h, panel).is_empty(), "pushed without a watch");

    // watch, then a focus move: one push with the new pane
    let r = call(&mut c, json!({"id": 3, "op": "context", "args": [{"watch": true}]}));
    assert_eq!(r["value"]["pane"]["pane"], json!(pane), "{r}");
    cmd("focus right");
    until("focus moved", CAP, || focused().is_some_and(|f| f.1 != pane));
    let (node2, pane2) = focused().unwrap();
    until("a context push for the new pane", CAP, || context_pushes(&h, panel).last().is_some_and(|c| c["pane"] == json!({"node": node2, "pane": pane2})));
    let n = context_pushes(&h, panel).len();
    assert_eq!(n, 1, "{:?}", context_pushes(&h, panel));
    assert_ne!(context_pushes(&h, panel)[0]["worktree"]["node"], "atlas", "the new pane's worktree");

    // a burst of workspace switches ends on workspace 2 (no tabs): coalesced, ends on the final state
    for _ in 0..10 {
        cmd("workspace 2");
        cmd("workspace 1");
    }
    cmd("workspace 2");
    until("workspace 2 pushed", CAP, || context_pushes(&h, panel).last().is_some_and(|c| c["workspace"]["id"] == "2"));
    let last = context_pushes(&h, panel).last().cloned().unwrap();
    assert_eq!((&last["workspace"]["name"], &last["pane"], &last["worktree"]), (&json!("ledger-api"), &Value::Null, &Value::Null), "{last}");
    let burst = context_pushes(&h, panel).len() - n;
    assert!(burst < 21, "21 changes coalesced into {burst} pushes");
    // an unrelated state change, then a real one: exactly one more push (pushes are in order, so
    // a push for the unrelated change would come first)
    let before = context_pushes(&h, panel).len();
    cmd("panel toggle sidebar");
    cmd("workspace 3");
    until("workspace 3 pushed", CAP, || context_pushes(&h, panel).last().is_some_and(|c| c["workspace"]["id"] == "3"));
    assert_eq!(context_pushes(&h, panel).len(), before + 1, "{:?}", context_pushes(&h, panel));

    // watch off: no more pushes (another watching panel is the witness: both are pushed together)
    let before = context_pushes(&h, panel).len();
    call(&mut c, json!({"id": 5, "op": "context", "args": [{"watch": false}]}));
    let witness = "fleet-health/x";
    let r = ctl(&mut c, words(&["panel", witness, "call", &json!({"id": 6, "op": "context", "args": [{"watch": true}]}).to_string()])).unwrap();
    assert_eq!(r["value"]["panel"], json!({"app": "fleet-health", "panel": "x"}), "{r}");
    cmd("workspace 1");
    until("the witness saw workspace 1", CAP, || context_pushes(&h, witness).last().is_some_and(|c| c["workspace"]["id"] == "1"));
    assert_eq!(context_pushes(&h, panel).len(), before, "pushed after watch: false");
}

// ---------------------------------------------------------------- f63: app commands (§19.3, §19.4)

/// One JSON-RPC call on an app socket (Content-Length framing), as the instance it belongs to.
fn app_sock_call(sock: &Path, method: &str, params: Value) -> Value {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut s = std::os::unix::net::UnixStream::connect(sock).expect("app socket");
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    write!(s, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut r = BufReader::new(s);
    let mut len = 0;
    loop {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        if let Some(n) = line.trim().strip_prefix("Content-Length:") {
            len = n.trim().parse().unwrap();
        }
        if line.trim().is_empty() && len > 0 {
            break;
        }
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let p = e.path();
        if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
        if p.is_dir() && !p.is_symlink() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        }
    }
    None
}

/// f63: the Mac app runs and registers app commands. An app `uc` with role m on the Mac (grant
/// ui.commands) and `[[commands]] ping`: consent lists the command and asks ui.commands on the Mac;
/// `uc.ping` is in the registry, bound to a key, and pressing it reaches m; m's own
/// `ui.commands.run` reaches this UI through the Mac's daemon and runs (forbidden ones refused);
/// a panel's `commands.run` opens an https URL; `apps rm` drops the command, the key then says
/// "not installed" (as one bound to gh-prs.refresh does from the start).
#[test]
fn live_app_commands_register_bind_run_and_go() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmc").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let _reaper = Reaper(root.clone());
    let fake = fake_service_bin();
    let mac = Daemon::start(&root, "m");
    let atlas = Daemon::start(&root, "atlas");
    let local = mmux_ffi::hosts::local_name();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
    std::env::remove_var("MMUX_KEYS");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let cfg = root.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.atlas]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n\n[[keys.command]]\nkey = \"prefix+u\"\ncommand = \"uc.ping 3\"\n\n[[keys.command]]\nkey = \"prefix+n\"\ncommand = \"gh-prs.refresh\"\n",
            bin = mmuxd_bin().display(),
            sock = atlas.sock.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    headless_enroll(&home, &atlas.sock, "atlas");

    let cdir = tempfile::Builder::new().prefix("mmcc").tempdir_in("/tmp").unwrap();
    let sock = cdir.path().join("c.sock");
    let h = start(CoreMode::Live { ctl_socket: Some(sock.display().to_string()), ctl: true, connect: true }, cdir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(180)));
    let t = Instant::now();
    loop {
        let l = ctl(&mut c, json!({})).unwrap();
        let nodes: Vec<String> = serde_json::from_value(l["fleet"]["nodes"].clone()).unwrap_or_default();
        if nodes.contains(&local) && nodes.contains(&"atlas".to_string()) {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "not enrolled: {l}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let toast = |h: &H, needle: &str| h.core.with_state(|s| s.toasts.iter().any(|t| t.text.contains(needle)));
    let names = |c: &mut Client| -> Vec<String> { verb(c, "commands", json!({"source": "app:uc"})).unwrap().as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_owned()).collect() };

    // a key bound to an app that is not installed: valid config, "not installed"
    until("config loaded", Duration::from_secs(10), || h.core.with_state(|s| s.active.generation > 0));
    verb(&mut c, "keys", json!({"keys": "<C-s>n"})).unwrap();
    until("gh-prs.refresh: not installed", Duration::from_secs(5), || toast(&h, "gh-prs.refresh: not installed"));

    // ---- install: the sheet lists the command and asks ui.commands on the Mac (powerful)
    let src = tempfile::Builder::new().prefix("mmcu").tempdir_in("/tmp").unwrap();
    std::fs::write(
        src.path().join("app.toml"),
        format!(
            "name = \"uc\"\nversion = \"1.0.0\"\n\n[roles.m]\nplace = {{ count = 1, where = [\"node:{local}\"] }}\nservice = {{ exec = [\"bin/fake-service\"], env = {{ FAKE_SERVICE = \"echo\" }} }}\nserve = [\"echo.*\"]\ngrants = [\"ui.commands\"]\n\n[[commands]]\nname = \"ping\"\ntitle = \"Ping\"\nrole = \"m\"\ntopic = \"echo.ping\"\nargs = [{{ name = \"n\", type = \"int\", required = false }}]\n\n[talk]\n\"mac -> m\" = [\"topic:echo.*\"]\n"
        ),
    )
    .unwrap();
    let uc = mmux_fakefleet::stage(src.path(), &[("bin/fake-service", &fake)]).unwrap();
    wait_placeable(&mut c, &uc.path().display().to_string());
    let p = ctl(&mut c, words(&["install", &uc.path().display().to_string()])).unwrap();
    assert_eq!(p["consent"]["commands"], json!(["uc.ping — Ping"]), "{p}");
    assert!(p["consent"]["machines"][&local]["grants"].as_array().unwrap().contains(&json!("ui.commands")), "{p}");
    until("sheet", Duration::from_secs(5), || h.core.with_state(|s| s.apps.consent.is_some()));
    let sheet = h.core.with_state(|s| s.apps.consent_view()).unwrap();
    assert_eq!(sheet.commands.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["uc.ping — Ping"]);
    assert!(sheet.grants.iter().any(|g| g.grant == "ui.commands" && g.powerful && g.node == local), "{:?}", sheet.grants);
    assert!(names(&mut c).is_empty(), "registered before consent");
    // f43 (Diptych P0): a new powerful grant starts unticked; tick it on the sheet, then approve
    let g = sheet.grants.iter().find(|g| g.grant == "ui.commands").unwrap(); // f43
    assert!(!g.checked, "a new powerful grant starts unticked: {g:?}"); // f43
    let key = format!("{}:{}", g.node, g.grant); // f43
    h.core.dispatch_json(&json!({"intent": "commands", "commands": [{"cmd": "apps", "args": {"consent": {"toggle": key}}}]}).to_string()).unwrap(); // f43
    until("ui.commands ticked", Duration::from_secs(5), || h.core.with_state(|s| s.apps.consent_view().is_some_and(|v| v.grants.iter().any(|g| g.grant == "ui.commands" && g.checked)))); // f43
    let rep = ctl(&mut c, words(&["consent", "approve"])).unwrap();
    assert_eq!(rep["nodes"][&local]["ok"], true, "{rep}");
    wait_serving(&mut c, "uc/m", Duration::from_secs(60));

    // ---- registered, listed, bound: the key sends the typed request to m
    until("uc.ping registered", Duration::from_secs(20), || names(&mut c) == ["uc.ping"]);
    let pings = |c: &mut Client| verb(c, "apps.logs", json!({"target": "uc/m"})).ok().and_then(|v| v["logs"][0]["lines"].as_array().cloned()).unwrap_or_default().iter().filter(|l| l["text"].as_str().is_some_and(|t| t.contains("request echo.ping"))).count();
    let t = Instant::now();
    loop {
        verb(&mut c, "keys", json!({"keys": "<C-s>u"})).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        if pings(&mut c) > 0 {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "uc.ping never reached m; toasts {:?}", h.core.with_state(|s| s.toasts.iter().map(|t| t.text.clone()).collect::<Vec<_>>()));
    }

    // ---- m's ui.commands.run reaches this UI through the Mac's daemon
    let sock = find_file(&mac.home, "uc.m.sock").expect("uc/m app socket");
    let panes = |h: &H| h.core.with_state(|s| s.panes.len());
    let before = panes(&h);
    let r = app_sock_call(&sock, "ui.commands.run", json!({"commands": ["split right; focus left"], "context": {"from": "test"}}));
    assert_eq!(r["result"]["ok"], true, "{r}");
    assert_eq!(r["result"]["results"].as_array().unwrap().len(), 2, "{r}");
    until("the split's pane", Duration::from_secs(20), || panes(&h) > before);
    for bad in ["install-cli", "apps consent approve", "split right --cmd sh", "other.cmd"] {
        let r = app_sock_call(&sock, "ui.commands.run", json!({"commands": [bad]}));
        assert_eq!(r["error"]["data"]["reason"], "denied", "{bad}: {r}");
    }
    // ---- a panel's commands.run: the same grant, checked here; https only
    let call = |c: &mut Client, msg: Value| ctl(c, words(&["panel", "uc/board", "call", &msg.to_string()])).unwrap();
    let r = call(&mut c, json!({"id": 1, "op": "commands.run", "args": ["open-url https://example.com/pr/1"]}));
    assert_eq!(r["value"]["ok"], true, "{r}");
    until("the URL opened", Duration::from_secs(5), || h.obs.rec.lock().unwrap().urls.iter().any(|u| u == "https://example.com/pr/1"));
    let r = call(&mut c, json!({"id": 2, "op": "commands.run", "args": [["install-cli"]]}));
    assert_eq!(r["value"]["code"], "denied", "{r}");
    let r = call(&mut c, json!({"id": 3, "op": "commands.run", "args": ["open-url http://example.com"]}));
    assert_eq!(r["value"]["code"], "invalid", "{r}");

    // ---- apps rm: gone; the key says "not installed"
    verb(&mut c, "apps.rm", json!({"app": "uc"})).unwrap();
    until("uc.ping unregistered", Duration::from_secs(20), || names(&mut c).is_empty());
    verb(&mut c, "keys", json!({"keys": "<C-s>u"})).unwrap();
    until("uc.ping: not installed", Duration::from_secs(5), || toast(&h, "uc.ping: not installed"));

    drop(c);
    drop(h);
    drop((mac, atlas));
    reap::assert_none_under(&root);
}
