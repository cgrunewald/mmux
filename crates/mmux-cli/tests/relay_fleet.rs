//! Bead f58: the headless relay (`mmux relay run`, no app) as the fleet's control-node relay.
//! Every run gets a temp HOME / XDG_* under /tmp; nothing touches the real home.
//!
//! ```text
//!   mmux daemon serve ×3: mac (local node), alpha, beta (config.toml command connectors)
//!   fleet: $XDG_CONFIG_HOME/mmux/fleet/fleet.key + $XDG_DATA_HOME/mmux/fleet/docs/<kind>.signed
//!          (as `mmux fleet … --headless` and the app write them)
//!   mmux relay run --json ──► JSON events; stderr: "fleet sha256:… · roster v1 · …" | "REFUSED …"
//!   probes: mmux signal <topic> [--wait] --to beta|role:… on alpha
//!   the app's relay, same inputs: in-process mmux_relay::Relay + FleetDocs built as
//!          mmux-ffi apps::Live::sync builds them (Controller::new(..).roster()/policy()/…)
//!   lock: a second `mmux relay run`, and the app (mmux_ffi Core, live mode) vs `mmux relay run`
//! ```

mod support;

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mmux_fleet::{
    signed::{doc_file, encode_body, sign_doc, unsigned_doc},
    AppPlacement, DocKind, DocStore, End, FleetKey, FleetPolicy, FleetRule, Machine, MachineKey, Placement, RolePlacement, Roster,
};
use serde_json::{json, Value};
use support::mmux_bin;

const T: Duration = Duration::from_secs(20);

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 }

/// Wait for `f` (≤ `t`), else panic with `what()`.
fn until(what: impl Fn() -> String, t: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < t, "timed out: {}", what());
        std::thread::sleep(Duration::from_millis(30));
    }
}

// ------------------------------------------------------------------ home + daemons

/// A temp home: HOME, XDG_CONFIG_HOME, XDG_DATA_HOME, relay.toml and config.toml inside it.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home { Home { dir: tempfile::Builder::new().prefix("mf").tempdir_in("/tmp").unwrap() } }
    fn p(&self) -> &Path { self.dir.path() }
    fn keys(&self) -> PathBuf { self.p().join("cfg/mmux/fleet") }
    fn state(&self) -> PathBuf { self.p().join("data/mmux/fleet") }
    fn docs(&self) -> PathBuf { self.state().join("docs") }
    fn env(&self) -> Vec<(&'static str, String)> {
        let s = |p: PathBuf| p.display().to_string();
        vec![
            ("HOME", s(self.p().to_owned())),
            ("XDG_CONFIG_HOME", s(self.p().join("cfg"))),
            ("XDG_DATA_HOME", s(self.p().join("data"))),
            ("XDG_CACHE_HOME", s(self.p().join("cache"))),
            ("MMUX_RELAY_CONFIG", s(self.p().join("cfg/mmux/relay.toml"))),
            ("MMUX_CONFIG", s(self.p().join("config.toml"))),
            ("MMUX_BOOTSTRAP", "never".into()),
            ("MMUX_AGENTS_TTY", "0".into()),
        ]
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(mmux_bin());
        c.args(args).stdin(Stdio::null());
        for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUXD_SOCKET", "MMUX_SOCKET", "MMUX_KEYS", "MMUX_CTL", "MMUX_FLEET_NEGATIVE", "MMUX_RELAY_NEGATIVE"] {
            c.env_remove(k);
        }
        for (k, v) in self.env() {
            c.env(k, v);
        }
        c
    }
}

/// `mmux daemon serve` on a /tmp socket with its own HOME.
struct Daemon {
    dir: tempfile::TempDir,
    child: Child,
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tempfile::Builder::new().prefix("md").tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("d.sock");
        std::fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmux_bin(), dir.path().join(".local/bin/mmuxd")).unwrap();
        let mut cmd = Command::new(mmux_bin());
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
                cmd.env_remove(k);
            }
        }
        let child = cmd
            .args(["daemon", "serve", "--socket"])
            .arg(&sock)
            .env("HOME", dir.path())
            .env("MMUX_AGENTS_TTY", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        until(|| "mmuxd did not start".into(), T, || std::os::unix::net::UnixStream::connect(&sock).is_ok());
        Daemon { dir, child }
    }
    fn sock(&self) -> PathBuf { self.dir.path().join("d.sock") }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let t = Instant::now();
        while self.child.try_wait().ok().flatten().is_none() {
            if t.elapsed() > Duration::from_secs(3) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// mac (the local node), alpha, beta + a home whose config.toml names alpha and beta.
struct Net {
    home: Home,
    mac: Daemon,
    alpha: Daemon,
    beta: Daemon,
}

impl Net {
    fn start() -> Net {
        let (home, mac, alpha, beta) = (Home::new(), Daemon::start(), Daemon::start(), Daemon::start());
        let host = |n: &str, d: &Daemon| {
            format!(
                "[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n",
                mmux_bin().display(),
                d.sock().display(),
                d.dir.path().display()
            )
        };
        std::fs::write(home.p().join("config.toml"), format!("{}{}", host("alpha", &alpha), host("beta", &beta))).unwrap();
        Net { home, mac, alpha, beta }
    }

    /// `mmux relay run --json` with the local node on `self.mac`; waits for the three nodes.
    fn relay(&self) -> RelayProc {
        let r = self.relay_spawn("relay.err");
        for n in ["alpha", "beta"] {
            r.wait(&format!("{n} attached"), |e| e["type"] == "node_attached" && e["node"] == n);
        }
        // the local daemon: `mac` (the roster's control machine) with docs, `local` without
        r.wait("the local node attached", |e| e["type"] == "node_attached" && (e["node"] == "mac" || e["node"] == "local"));
        r
    }

    fn relay_spawn(&self, err: &str) -> RelayProc {
        let err = self.home.p().join(err);
        let mut c = self.home.cmd(&["relay", "run", "--json"]);
        c.env("MMUX_SOCKET", self.mac.sock()).stdout(Stdio::piped()).stderr(std::fs::File::create(&err).unwrap());
        let mut child = c.spawn().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let (out, l) = (child.stdout.take().unwrap(), lines.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                l.lock().unwrap().push(serde_json::from_str::<Value>(&line).unwrap_or_else(|_| panic!("not JSON: {line}")));
            }
        });
        RelayProc { child: Some(child), lines, err }
    }

    /// `mmux signal …` on alpha: exit code.
    fn signal(&self, args: &[&str]) -> i32 {
        let o = self.home.cmd(&[&["signal"], args].concat()).env("MMUXD_SOCKET", self.alpha.sock()).output().unwrap();
        assert!(o.status.code() != Some(2), "usage: {}", String::from_utf8_lossy(&o.stderr));
        o.status.code().unwrap_or(-1)
    }
}

struct RelayProc {
    child: Option<Child>,
    lines: Arc<Mutex<Vec<Value>>>,
    err: PathBuf,
}

impl RelayProc {
    fn stderr(&self) -> String { std::fs::read_to_string(&self.err).unwrap_or_default() }

    fn find(&self, f: impl Fn(&Value) -> bool) -> Option<Value> { self.lines.lock().unwrap().iter().find(|e| f(e)).cloned() }

    /// The first JSON line matching `f`.
    fn wait(&self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let t = Instant::now();
        loop {
            if let Some(e) = self.find(&f) {
                return e;
            }
            assert!(t.elapsed() < T, "relay never printed {what}; lines: {:#?}\nstderr: {}", self.lines.lock().unwrap(), self.stderr());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn wait_err(&self, what: &str) {
        until(|| format!("relay stderr never said {what:?}: {}", self.stderr()), T, || self.stderr().contains(what));
    }

    /// Exit code once it exits on its own (≤ T).
    fn exit_code(&mut self) -> i32 {
        let c = self.child.as_mut().unwrap();
        let t = Instant::now();
        loop {
            if let Some(st) = c.try_wait().unwrap() {
                self.child = None;
                return st.code().unwrap_or(-1);
            }
            assert!(t.elapsed() < T, "relay did not exit; stderr: {}", self.stderr());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// SIGTERM: exits 0.
    fn stop(mut self) {
        let mut c = self.child.take().unwrap();
        unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
        let t = Instant::now();
        loop {
            if let Some(st) = c.try_wait().unwrap() {
                assert_eq!(st.code(), Some(0), "relay exit; stderr: {}", self.stderr());
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "relay ignored SIGTERM");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for RelayProc {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

// ------------------------------------------------------------------ fleet docs

fn rule(from: End, to: End, caps: &[&str]) -> FleetRule {
    FleetRule { app: None, from, to, caps: caps.iter().map(|c| c.to_string()).collect(), text: format!("test: {}", caps.join(",")) }
}

fn node(n: &str) -> End { End::Node(n.into()) }

/// The docs the tests sign: mac (control), alpha, beta; demo/server on beta, demo/fenced fenced.
fn roster(fleet: &FleetKey, dir: &Path) -> Roster {
    let mut machines = BTreeMap::new();
    for (n, control) in [("mac", true), ("alpha", false), ("beta", false)] {
        let k = MachineKey::load_or_create(&dir.join(format!("{n}.key"))).unwrap();
        machines.insert(n.to_owned(), Machine { sign_pub: k.public().as_b64().to_owned(), control, enrolled_ms: 1, ..Default::default() });
    }
    Roster { fleet: fleet.public().as_b64().to_owned(), machines }
}

fn placement() -> Placement {
    let mut roles = BTreeMap::new();
    roles.insert("server".to_owned(), RolePlacement { nodes: vec!["beta".into()], epoch: 1, committed: true });
    roles.insert("fenced".to_owned(), RolePlacement { nodes: vec!["beta".into()], epoch: 2, committed: false });
    let mut apps = BTreeMap::new();
    apps.insert("demo".to_owned(), AppPlacement { bundle: "t".into(), roles, ..Default::default() });
    Placement { frozen_ms: 0, apps }
}

fn policy(extra: &[FleetRule]) -> FleetPolicy {
    let mut rules = vec![
        rule(node("alpha"), node("beta"), &["ok.*"]),
        rule(node("alpha"), End::Role { app: "demo".into(), role: "server".into() }, &["demo.*"]),
        rule(node("alpha"), End::Role { app: "demo".into(), role: "fenced".into() }, &["demo.*"]),
    ];
    rules.extend_from_slice(extra);
    FleetPolicy { rules, consent: BTreeMap::new() }
}

/// The real fleet key at `<home>/cfg/mmux/fleet/fleet.key` and a signer for the docs dir.
struct Signer {
    key: FleetKey,
    store: DocStore,
    dir: PathBuf,
}

impl Signer {
    /// Pin `pin` in the docs dir (the real key unless a forger writes it) and keep `key` for signing.
    fn new(h: &Home, key: FleetKey, pin: &FleetKey) -> Signer {
        let store = DocStore::open(&h.docs()).unwrap();
        store.pin(&pin.public()).unwrap();
        Signer { key, store, dir: h.docs() }
    }
    /// Store a doc signed with `key` (pass `sign_doc(…, &s.key, …)`).
    fn put(&self, d: mmux_fleet::Result<mmux_fleet::SignedDoc>) { self.store.accept(&d.unwrap(), &self.key.public()).unwrap(); }
    /// Write a doc file directly (forged / unsigned: no store would accept it).
    /// (DocStore's encoding: rmp named.)
    fn write_raw(&self, d: &mmux_fleet::SignedDoc) { std::fs::write(self.dir.join(doc_file(d.kind)), encode_body(d).unwrap()).unwrap(); }
    fn all(&self, extra: &[FleetRule]) {
        let tmp = self.dir.parent().unwrap().join("mkeys");
        std::fs::create_dir_all(&tmp).unwrap();
        self.put(sign_doc(DocKind::Roster, 1, &roster(&self.key, &tmp), &self.key, now_ms()));
        self.put(sign_doc(DocKind::Policy, 1, &policy(extra), &self.key, now_ms()));
        self.put(sign_doc(DocKind::Placement, 1, &placement(), &self.key, now_ms()));
    }
}

fn real_key(h: &Home) -> FleetKey { FleetKey::load_or_create(&h.keys().join("fleet.key")).unwrap() }

fn forger_key(h: &Home) -> FleetKey { FleetKey::load_or_create(&h.p().join("forger/fleet.key")).unwrap() }

// ------------------------------------------------------------------ tests: docs

/// Valid docs: loaded at start (stderr names the versions), the signed policy is enforced, a
/// new version signed while the relay runs takes effect without a restart.
#[test]
fn signed_docs_are_loaded_enforced_and_followed() {
    let net = Net::start();
    let s = Signer::new(&net.home, real_key(&net.home), &real_key(&net.home));
    s.all(&[]);
    let relay = net.relay();
    relay.wait_err("· roster v1 · policy v1 · placement v1 · network -");
    assert!(!relay.stderr().contains("REFUSED"), "{}", relay.stderr());

    // allowed by the signed policy (relay.toml is empty: deny all on its own)
    assert_eq!(net.signal(&["ok.a", "--to", "beta"]), 0);
    let r = relay.wait("ok.a routed", |e| e["type"] == "routed" && e["topic"] == "ok.a");
    assert_eq!((r["from"].as_str(), r["to"].as_str(), r["ok"].as_bool()), (Some("alpha"), Some("beta"), Some(true)), "{r}");
    // not in the policy: denied with the policy's reason
    assert_eq!(net.signal(&["late.a", "--to", "beta"]), 0);
    let d = relay.wait("late.a denied", |e| e["type"] == "denied" && e["what"] == "topic:late.a");
    assert_eq!(d["reason"], "denied", "{d}");

    // policy v2 adds late.*: the running relay follows (≤ POLL + a load)
    s.put(sign_doc(DocKind::Policy, 2, &policy(&[rule(node("alpha"), node("beta"), &["late.*"])]), &s.key, now_ms()));
    relay.wait_err("policy v2");
    assert_eq!(net.signal(&["late.b", "--to", "beta"]), 0);
    let r = relay.wait("late.b routed", |e| e["type"] == "routed" && e["topic"] == "late.b");
    assert_eq!(r["ok"], true, "{r}");
    relay.stop();
}

/// The security boundary: docs signed by another key (with that key pinned in the docs dir, as
/// someone with write access to the dir could do) are refused at start, and a forged new
/// version on a running relay is refused while the held docs stay in force.
#[test]
fn forged_docs_are_refused() {
    let net = Net::start();
    let real = real_key(&net.home);
    let forger = forger_key(&net.home);
    // 1. at start: the whole docs dir is the forger's (pin + docs), allowing ok.*
    {
        let s = Signer::new(&net.home, forger_key(&net.home), &forger);
        s.all(&[]);
    }
    let relay = net.relay();
    assert_eq!(net.signal(&["ok.a", "--to", "beta"]), 0);
    until(|| format!("no event for ok.a; stderr: {}", relay.stderr()), T, || relay.find(|e| e["topic"] == "ok.a" || e["what"] == "topic:ok.a").is_some());
    assert!(relay.find(|e| e["type"] == "routed" && e["topic"] == "ok.a").is_none(), "the forged policy routed ok.a; stderr: {}", relay.stderr());
    let d = relay.wait("ok.a denied", |e| e["type"] == "denied" && e["what"] == "topic:ok.a");
    assert_eq!(d["reason"], "denied", "forged policy must not allow ok.*: {d}");
    relay.wait_err("fleet docs REFUSED");
    assert!(relay.stderr().contains("not signed by this fleet's key"), "{}", relay.stderr());
    relay.stop();

    // 2. running on the real fleet, a forged policy v2 (forger-signed, file written over v1) is refused
    std::fs::remove_dir_all(net.home.docs()).unwrap();
    let s = Signer::new(&net.home, real_key(&net.home), &real);
    s.all(&[]);
    let relay = net.relay();
    relay.wait_err("· policy v1 ·");
    let forged = sign_doc(DocKind::Policy, 2, &policy(&[rule(node("alpha"), node("beta"), &["evil.*"])]), &forger, now_ms()).unwrap();
    s.write_raw(&forged);
    relay.wait_err("fleet docs REFUSED");
    assert_eq!(net.signal(&["evil.a", "--to", "beta"]), 0);
    let d = relay.wait("evil.a denied", |e| e["type"] == "denied" && e["what"] == "topic:evil.a");
    assert_eq!(d["reason"], "denied", "{d}");
    assert_eq!(net.signal(&["ok.b", "--to", "beta"]), 0);
    relay.wait("ok.b still routed by the held v1", |e| e["type"] == "routed" && e["topic"] == "ok.b" && e["ok"] == true);
    relay.stop();
}

/// Unsigned (and tampered) docs never count: the relay says which file it refused.
#[test]
fn unsigned_and_tampered_docs_are_refused() {
    let net = Net::start();
    let real = real_key(&net.home);
    let s = Signer::new(&net.home, real_key(&net.home), &real);
    s.all(&[]);
    s.write_raw(&unsigned_doc(DocKind::Policy, 2, &policy(&[rule(node("alpha"), node("beta"), &["evil.*"])]), now_ms()).unwrap());
    let relay = net.relay();
    relay.wait_err("fleet docs REFUSED");
    assert!(relay.stderr().contains("policy.signed: unsigned, tampered or signed by another key"), "{}", relay.stderr());
    assert_eq!(net.signal(&["evil.a", "--to", "beta"]), 0);
    relay.wait("evil.a denied", |e| e["type"] == "denied" && e["what"] == "topic:evil.a");
    relay.stop();

    // tampered: a real signature over other bytes
    let mut d = sign_doc(DocKind::Policy, 3, &policy(&[]), &real, now_ms()).unwrap();
    d.body = sign_doc(DocKind::Policy, 3, &policy(&[rule(node("alpha"), node("beta"), &["evil.*"])]), &real, now_ms()).unwrap().body;
    s.write_raw(&d);
    let relay = net.relay();
    relay.wait_err("fleet docs REFUSED");
    assert_eq!(net.signal(&["evil.b", "--to", "beta"]), 0);
    relay.wait("evil.b denied", |e| e["type"] == "denied" && e["what"] == "topic:evil.b");
    relay.stop();
}

// ------------------------------------------------------------------ tests: same as the app

/// The probes: (topic, to, request?).
const PROBES: &[(&str, &str, bool)] = &[
    ("ok.a", "beta", false),            // allowed (node rule)
    ("no.a", "beta", false),            // denied: not in the policy
    ("demo.x", "role:demo/server", true), // role resolves to beta, allowed (no handler there)
    ("no.b", "role:demo/server", true), // role resolves, topic denied
    ("demo.y", "role:demo/ghost", true), // no_instance
    ("demo.z", "role:demo/fenced", true), // placement_frozen
    ("no.c", "mac", true),              // to the control node, denied
];

/// A relay event without what differs between runs.
fn norm(e: &Value) -> Value {
    let mut e = e.clone();
    for k in ["id", "ms"] {
        e.as_object_mut().unwrap().remove(k);
    }
    e
}

/// Send every probe; per probe, the CLI's exit code and the relay's event for it.
fn run_probes(net: &Net, events: &dyn Fn(&str) -> Option<Value>) -> Vec<(String, i32, Value)> {
    PROBES
        .iter()
        .map(|(topic, to, req)| {
            let mut args = vec![*topic, "--to", to];
            if *req {
                args.extend(["--wait", "--timeout", "3s"]);
            }
            let code = net.signal(&args);
            let mut ev = None;
            until(|| format!("no relay event for {topic}"), T, || {
                ev = events(topic);
                ev.is_some()
            });
            (topic.to_string(), code, norm(&ev.unwrap()))
        })
        .collect()
}

fn event_for(lines: &[Value], topic: &str) -> Option<Value> {
    lines.iter().find(|e| (e["type"] == "routed" && e["topic"] == topic) || (e["type"] == "denied" && e["what"] == format!("topic:{topic}"))).cloned()
}

/// Same daemons, same docs: `mmux relay run` and the app's relay (the router fed the way
/// mmux-ffi's apps::Live::sync feeds it) give the same outcome, reason and hint per message.
#[test]
fn outcomes_and_denial_reasons_match_the_app_relay() {
    let net = Net::start();
    let s = Signer::new(&net.home, real_key(&net.home), &real_key(&net.home));
    s.all(&[]);

    // 1. headless
    let relay = net.relay();
    relay.wait_err("· placement v1 ·");
    let lines = relay.lines.clone();
    let headless = run_probes(&net, &|t| event_for(&lines.lock().unwrap(), t));
    relay.stop();

    // 2. the app's recipe, in process (env as the app would see it)
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let app: Vec<(String, i32, Value)> = rt.block_on(async {
        use mmux_core::{
            conn::{ConnectOpts, HostConn},
            connector::{local::LocalConnector, ui::NullUi},
        };
        use mmux_fleetctl::{Controller, DirectLink, FileKeyProvider, FileSecrets};
        let nodes = mmux_relay::StaticNodes::new();
        nodes.set_local("mac");
        let relay = mmux_relay::Relay::start(Arc::new(nodes.clone()) as Arc<dyn mmux_relay::Nodes>, mmux_relay::RelayConfig::default(), "mac");
        // mmux-ffi apps.rs: Controller::new(link, keys, secrets, &fleet_state_dir()) ... Live::sync
        let ctl = Controller::new(Arc::new(DirectLink::new()), Arc::new(FileKeyProvider::new(net.home.keys())), Arc::new(FileSecrets::new(net.home.keys())), &net.home.state()).unwrap();
        let fp = ctl.keys().fleet_key().unwrap().public().as_b64().to_owned();
        relay.set_fleet(mmux_relay::FleetDocs { fleet_pub: fp, roster: ctl.roster(), policy: ctl.policy(), placement: ctl.placement(), network: ctl.network() });
        if let Some((_, p)) = ctl.placement() {
            let ms: Vec<mmux_fleet::AppManifest> = ctl.apps().into_values().collect();
            mmux_relay::exposes::sync(&relay, &p, &ms);
        }
        let lines: Arc<Mutex<Vec<Value>>> = Arc::default();
        let mut rx = relay.events();
        let l2 = lines.clone();
        tokio::spawn(async move {
            while let Ok(e) = rx.recv().await {
                l2.lock().unwrap().push(serde_json::to_value(&e).unwrap());
            }
        });
        let mut conns = Vec::new();
        for (n, d) in [("mac", &net.mac), ("alpha", &net.alpha), ("beta", &net.beta)] {
            let c = Arc::new(LocalConnector { socket: Some(d.sock()), mmuxd: None });
            let opts = ConnectOpts { client_name: "mmux-app-test".into(), bootstrap: None, ..Default::default() };
            let hc = HostConn::connect(n, c, Arc::new(NullUi), opts).await.unwrap();
            conns.push(hc.clone());
            nodes.insert(n, hc);
        }
        let l3 = lines.clone();
        tokio::task::spawn_blocking(move || until(|| "app relay: nodes attached".into(), T, || ["mac", "alpha", "beta"].iter().all(|n| l3.lock().unwrap().iter().any(|e| e["type"] == "node_attached" && e["node"] == *n)))).await.unwrap();
        let l4 = lines.clone();
        let out = tokio::task::block_in_place(|| run_probes(&net, &|t| event_for(&l4.lock().unwrap(), t)));
        relay.stop().await;
        for c in conns {
            c.close();
        }
        out
    });

    for (topic, code, ev) in &headless {
        eprintln!("{topic:8} exit {code}  {ev}");
    }
    // sanity: the probes cover the reasons the spec names
    let reasons: Vec<String> = headless.iter().map(|(_, _, e)| e["reason"].as_str().map(str::to_owned).or_else(|| e["error"].as_str().map(|x| x.split(':').next().unwrap_or("").to_owned())).unwrap_or_else(|| "ok".into())).collect();
    for want in ["denied", "no_instance", "placement_frozen"] {
        assert!(reasons.iter().any(|r| r == want), "{want} not covered: {reasons:?}\n{headless:#?}");
    }
    assert_eq!(headless[0].2["ok"], true, "{headless:#?}");
    for (h, a) in headless.iter().zip(&app) {
        assert_eq!(h, a, "headless vs app relay differ for {}", h.0);
    }
    assert_eq!(headless.len(), app.len());
}

// ------------------------------------------------------------------ tests: one relay

/// Toasts of an in-process app core.
#[derive(Default)]
struct Obs {
    toasts: Mutex<Vec<String>>,
}

impl mmux_ffi::Observer for Obs {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, j: &str) {
        let v: Value = serde_json::from_str(j).unwrap_or(json!({}));
        self.toasts.lock().unwrap().push(v["text"].as_str().unwrap_or(j).to_owned());
    }
    fn on_open_url(&self, _: &str) {}
}

/// The app (live mode, no hosts) in this process, with the home's env.
fn app_core(net: &Net, obs: &Arc<Obs>) -> mmux_ffi::Core {
    for (k, v) in net.home.env() {
        std::env::set_var(k, v);
    }
    for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUX_KEYS", "MMUX_CTL"] {
        std::env::remove_var(k);
    }
    std::env::set_var("MMUX_SOCKET", net.home.p().join("no-daemon.sock"));
    let d = net.home.p().join("app");
    mmux_ffi::Core::new(d.join("cfg"), d.join("data"), mmux_ffi::CoreMode::Live { ctl_socket: None, ctl: false, connect: false }, obs.clone() as Arc<dyn mmux_ffi::Observer>).unwrap()
}

/// Never two relays: a second `mmux relay run` refuses; the app stays off while one runs; a
/// running app keeps `mmux relay run` from starting until it quits.
#[test]
fn one_relay_per_user() {
    let net = Net::start();
    let relay = net.relay();
    let pid = relay.child.as_ref().unwrap().id();

    // headless vs headless
    let mut second = net.relay_spawn("relay2.err");
    assert_eq!(second.exit_code(), 1, "{}", second.stderr());
    assert!(second.stderr().contains(&format!("mmux relay run (pid {pid}) is already this machine's relay; not starting a second one")), "{}", second.stderr());
    assert!(second.lines.lock().unwrap().iter().all(|e| e["type"] != "node_attached"), "the second relay attached nodes");

    // headless running, then the app: its relay stays off and it says why
    let obs = Arc::new(Obs::default());
    let core = app_core(&net, &obs);
    let want = format!("relay: mmux relay run (pid {pid}) is already this machine's relay; the app's relay is off");
    until(|| format!("app toast {want:?}; toasts: {:?}", obs.toasts.lock().unwrap()), T, || obs.toasts.lock().unwrap().iter().any(|t| t.contains(&want)));
    assert!(core.with_state(|s| s.relay.snapshot.nodes.is_empty()), "the app's relay must not attach");
    drop(core);
    // the headless relay is still the relay: it routes
    let s = Signer::new(&net.home, real_key(&net.home), &real_key(&net.home));
    s.all(&[]);
    relay.wait_err("· policy v1 ·");
    assert_eq!(net.signal(&["ok.a", "--to", "beta"]), 0);
    relay.wait("ok.a routed", |e| e["type"] == "routed" && e["topic"] == "ok.a" && e["ok"] == true);
    relay.stop();

    // the app first: `mmux relay run` refuses, then starts once the app quit
    let obs = Arc::new(Obs::default());
    let core = app_core(&net, &obs);
    let mut late = net.relay_spawn("relay3.err");
    assert_eq!(late.exit_code(), 1, "{}", late.stderr());
    assert!(late.stderr().contains(&format!("the mmux app (pid {}) is already this machine's relay", std::process::id())), "{}", late.stderr());
    assert!(obs.toasts.lock().unwrap().iter().all(|t| !t.contains("already this machine's relay")), "{:?}", obs.toasts.lock().unwrap());
    drop(core);
    let relay = net.relay();
    relay.stop();
}
