//! The Mac-side relay CLI (docs/relay.html "CLI"; harness/CONTRACTS.md "CLI").
//!
//! ```text
//! mmux relay [run] [--hosts a,b] [--config PATH] [--json]   headless relay (foreground)
//! mmux relay allow '<rule>' | deny '<rule>' | list | check <from> <to> <topic|port:N>
//! mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | rm <id> | list
//! mmux push <dir> --hosts a,b | push rm <dir> --hosts a,b
//! ```
//!
//! ```text
//!   config.toml hosts ─(Registry, as `mmux new <host>`)─► HostConn ─┐
//!   local daemon ($MMUX_SOCKET / default socket) ── "local" ─────────┼─► StaticNodes ─► Relay::start(.., "mac")
//!   relay.toml ─ poll 1 s ─► policy::load ─► set_config | config_error ┘        │
//!   SIGINT / SIGTERM ─► Relay::stop, close conns, exit 0       events ─► one line each (--json: JSON lines)
//!
//!   allow / deny ─► policy::edit_allow     bridge add / rm ─► policy::edit_bridge
//!   push ─► read_bundle (validate) ─► policy::edit_push: [push] <host> += <abs dir>   push rm ─► [push] <host> -= dir
//! ```
//!
//! The local daemon is node `local` (policy alias `mac`); `--hosts` limits the
//! `config.toml` hosts, the local node is always included.
//!
//! Fleet mode (bead f58): the headless relay is the control node's relay without the app.
//!
//! ```text
//!  $XDG_CONFIG_HOME/mmux/fleet/fleet.key (or MMUX_KEYS=file:<dir>)  ─┐  as the app (mmux-ffi apps.rs):
//!  $XDG_DATA_HOME/mmux/fleet/docs/<kind>.signed, fleet.pub, apps.json ┴► Controller::new(…).roster()/policy()/
//!        placement()/network() ─► every held doc verified against fleet.key's public key
//!        (a doc from another key, an unsigned or tampered doc → the whole set refused, held set kept)
//!        ─► Relay::set_fleet (the router's fleet.rs: signatures, roles, policy) + exposes::sync
//!  docs dir polled every POLL: a new version is loaded the same way
//!  local node = --node | the roster's control machine | `local`
//!  <fleet state dir>/relay.lock (mmux_relay::lock, a listening socket): the app's relay or this one, never both
//! ```
//!
//! What the app's control node does besides the relay, and where it lives headless:
//! `mmux.secret.get` = the control node's mmuxd (f46 secretserve); app exposes = here
//! (`exposes::sync`); `bus.listen` for `[ui]` badges/notifications = UI only (no UI here);
//! the controller tick (failover, re-push) = the app or `mmux apps|fleet --headless` (this
//! relay never signs docs).
//!
//! Exit codes: 0 ok, 1 error (also: another relay holds the lock), 2 usage / bad rule, 3 `check` denied.

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_core::{
    bootstrap::BootstrapOpts,
    conn::{ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::TerminalUi, Registry, Ui},
};
use mmux_proto::relay::topic_valid;
use mmux_fleet::{AppManifest, DocKind};
use mmux_fleetctl::{Controller, DirectLink, FileKeyProvider, FileSecrets, FleetLink, KeyProvider};
use mmux_relay::{
    lock::{LockError, RelayLock},
    policy::{self, parse_rule},
    read_bundle, BridgeSpec, FleetDocs, Nodes, Policy, Relay, RelayConfig, RelayEvent, StaticNodes,
};

pub const USAGE: &str = "usage: mmux relay [run] [--hosts a,b] [--node NAME] [--config PATH] [--json] | relay allow|deny '<rule>' | relay list | relay check <from> <to> <topic|port:N>
       mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | bridge rm <id> | bridge list
       mmux push <dir> --hosts a,b | push rm <dir> --hosts a,b
       (every form takes --config PATH; default $MMUX_RELAY_CONFIG or ~/.config/mmux/relay.toml)";

/// The local daemon's node name (what `mac` means in rules).
pub const LOCAL_NODE: &str = "local";
/// The relay's own name (`relay.attach{relay}`).
pub const RELAY_NAME: &str = "mac";
/// relay.toml poll interval.
pub const POLL: Duration = Duration::from_secs(1);

/// Parsed flags + positionals.
#[derive(Default)]
struct Args {
    pos: Vec<String>,
    hosts: Option<Vec<String>>,
    config: Option<PathBuf>,
    id: Option<String>,
    /// f58: the local daemon's node name (default: the roster's control machine, else `local`).
    node: Option<String>,
    json: bool,
    verbose: bool,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(s) = it.next() {
        let mut val = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match s.as_str() {
            "--hosts" => a.hosts = Some(val("--hosts")?.split(',').map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned).collect()),
            "--config" => a.config = Some(PathBuf::from(val("--config")?)),
            "--id" => a.id = Some(val("--id")?),
            "--node" => a.node = Some(val("--node")?),
            "--json" => a.json = true,
            "-v" | "--verbose" => a.verbose = true,
            "-h" | "--help" => return Err(String::new()),
            f if f.starts_with("--") => return Err(format!("unknown flag {f}")),
            _ => a.pos.push(s.clone()),
        }
    }
    Ok(a)
}

fn usage(msg: &str) -> i32 {
    if !msg.is_empty() {
        eprintln!("mmux: {msg}");
    }
    eprintln!("{USAGE}");
    2
}

/// `args[0]` is the verb (`relay`, `bridge` or `push`): exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(verb) = args.first() else { return usage("") };
    let a = match parse_args(&args[1..]) {
        Ok(a) => a,
        Err(m) => return usage(&m),
    };
    let path = a.config.clone().unwrap_or_else(policy::default_path);
    let pos: Vec<&str> = a.pos.iter().map(String::as_str).collect();
    match (verb.as_str(), pos.as_slice()) {
        ("relay", [] | ["run"]) => run_relay(&a, &path),
        ("relay", ["allow", rule]) => edit_rule(&path, rule, true),
        ("relay", ["deny", rule]) => edit_rule(&path, rule, false),
        ("relay", ["list"]) => list(&path),
        ("relay", ["check", from, to, what]) => check(&path, from, to, what),
        ("bridge", ["add", from, to]) => bridge_add(&path, from, to, a.id.as_deref()),
        ("bridge", ["rm", id]) => bridge_rm(&path, id),
        ("bridge", ["list"]) => bridge_list(&path),
        ("push", ["rm", dir]) => match &a.hosts {
            Some(h) if !h.is_empty() => push_rm(&path, Path::new(dir), h),
            _ => usage("push rm needs --hosts a,b"),
        },
        ("push", [dir]) => match &a.hosts {
            Some(h) if !h.is_empty() => push(&path, Path::new(dir), h),
            _ => usage("push needs --hosts a,b"),
        },
        _ => usage(""),
    }
}

fn load(path: &Path) -> Result<RelayConfig, i32> {
    policy::load(path).map_err(|e| {
        eprintln!("mmux: {}: {e}", path.display());
        1
    })
}

// ------------------------------------------------------------------ rules

fn edit_rule(path: &Path, rule: &str, add: bool) -> i32 {
    if let Err(m) = parse_rule(rule) {
        eprintln!("mmux: bad rule {rule:?}: {m}");
        return 2;
    }
    match policy::edit_allow(path, rule, add) {
        Ok(true) => println!("{} {}: {}", if add { "allowed" } else { "removed" }, rule.trim(), path.display()),
        Ok(false) => println!("{}: {}", if add { "already allowed" } else { "no such rule" }, rule.trim()),
        Err(e) => {
            eprintln!("mmux: {}: {e}", path.display());
            return 1;
        }
    }
    0
}

fn list(path: &Path) -> i32 {
    let cfg = match load(path) {
        Ok(c) => c,
        Err(c) => return c,
    };
    println!("{}", path.display());
    let builtin = cfg.builtin_rules();
    if cfg.allow.is_empty() && builtin.is_empty() {
        println!("allow: none (everything between nodes is denied)");
    } else {
        println!("allow:");
        for r in &cfg.allow {
            println!("  {}", r.text);
        }
        for r in &builtin {
            println!("  {}  (built-in; opt out: builtin = {{ agents = false }})", r.text);
        }
    }
    if !cfg.bridges.is_empty() {
        println!("bridges:");
        print_bridges(&cfg);
    }
    if !cfg.push.is_empty() {
        println!("push:");
        for (node, dirs) in &cfg.push {
            for d in dirs {
                println!("  {node}  {}", d.display());
            }
        }
    }
    0
}

/// `check <from> <to> <topic|topic:T|port:N>`: 0 allowed, 3 denied.
fn check(path: &Path, from: &str, to: &str, what: &str) -> i32 {
    let cfg = match load(path) {
        Ok(c) => c,
        Err(c) => return c,
    };
    // `mac` in rules means the local node; accept it in queries too.
    let node = |n: &str| if n == "mac" { LOCAL_NODE.to_owned() } else { n.to_owned() };
    let (f, t) = (node(from), node(to));
    let p = Policy::new(&cfg, Some(LOCAL_NODE));
    let (ok, hint, cap) = if let Some(port) = what.strip_prefix("port:") {
        let Ok(port) = port.parse::<u16>().map_err(|_| ()).and_then(|p| if p == 0 { Err(()) } else { Ok(p) }) else {
            return usage(&format!("bad port {what:?}"));
        };
        (p.allows_port(&f, &t, port), Policy::allow_hint_port(from, to, port), format!("port:{port}"))
    } else {
        let topic = what.strip_prefix("topic:").unwrap_or(what);
        if !topic_valid(topic) {
            return usage(&format!("bad topic {topic:?}"));
        }
        (p.allows_topic(&f, &t, topic), Policy::allow_hint_topic(from, to, topic), format!("topic:{topic}"))
    };
    if ok {
        println!("allowed: {from} -> {to} {cap}");
        0
    } else {
        println!("denied: {from} -> {to} {cap}\n  allow it: {hint}");
        3
    }
}

// ------------------------------------------------------------------ bridges

fn endpoint(s: &str) -> Result<(String, u16), String> {
    let (n, p) = s.rsplit_once(':').ok_or_else(|| format!("bad endpoint {s:?} (want node:port)"))?;
    let port = p.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| format!("bad port in {s:?}"))?;
    if n.is_empty() {
        return Err(format!("bad endpoint {s:?} (want node:port)"));
    }
    Ok((n.to_owned(), port))
}

fn bridge_add(path: &Path, from: &str, to: &str, id: Option<&str>) -> i32 {
    let ((from_node, from_port), (to_node, to_port)) = match (endpoint(from), endpoint(to)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(m), _) | (_, Err(m)) => return usage(&m),
    };
    let mut spec = BridgeSpec { id: id.unwrap_or_default().to_owned(), from_node, from_port, to_node, to_port };
    match policy::edit_bridge(path, Some(&spec), None) {
        Ok(changed) => {
            if spec.id.is_empty() {
                spec.id = spec.default_id();
            }
            let what = if changed { "added bridge" } else { "bridge already present" };
            println!("{what} {}: {}:{} -> {}:{}", spec.id, spec.from_node, spec.from_port, spec.to_node, spec.to_port);
            if let Ok(cfg) = policy::load(path) {
                if !Policy::new(&cfg, Some(LOCAL_NODE)).allows_port(&spec.from_node, &spec.to_node, spec.to_port) {
                    println!("  it stays down until allowed: {}", Policy::allow_hint_port(&spec.from_node, &spec.to_node, spec.to_port));
                }
            }
            0
        }
        Err(e) => {
            eprintln!("mmux: {}: {e}", path.display());
            1
        }
    }
}

fn bridge_rm(path: &Path, id: &str) -> i32 {
    match policy::edit_bridge(path, None, Some(id)) {
        Ok(true) => {
            println!("removed bridge {id}");
            0
        }
        Ok(false) => {
            eprintln!("mmux: no bridge {id:?} in {}", path.display());
            1
        }
        Err(e) => {
            eprintln!("mmux: {}: {e}", path.display());
            1
        }
    }
}

fn print_bridges(cfg: &RelayConfig) {
    for b in &cfg.bridges {
        println!("  {}  {}:{} -> {}:{}", b.id, b.from_node, b.from_port, b.to_node, b.to_port);
    }
}

fn bridge_list(path: &Path) -> i32 {
    let cfg = match load(path) {
        Ok(c) => c,
        Err(c) => return c,
    };
    if cfg.bridges.is_empty() {
        println!("no bridges in {}", path.display());
    }
    print_bridges(&cfg);
    0
}

// ------------------------------------------------------------------ push

fn push(path: &Path, dir: &Path, hosts: &[String]) -> i32 {
    let (name, kind, files) = match read_bundle(dir) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("mmux: {}: {e}", dir.display());
            return 1;
        }
    };
    let abs = match dir.canonicalize() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mmux: {}: {e}", dir.display());
            return 1;
        }
    };
    for h in hosts {
        match policy::edit_push(path, h, Some(&abs), None) {
            Ok(true) => println!("push {kind:?} {name} ({} files) -> {h}: {}", files.len(), abs.display()),
            Ok(false) => println!("already pushing {name} -> {h}"),
            Err(e) => {
                eprintln!("mmux: {}: {e}", path.display());
                return 1;
            }
        }
    }
    println!("a running relay installs it on each host's next (re)connect and on relay.toml reload");
    0
}

/// `push rm <dir> --hosts a,b`: drop `dir` from each host's `[push]` list. The dir need not
/// exist any more; a relative path is taken from the cwd. Hosts keep what was installed.
fn push_rm(path: &Path, dir: &Path, hosts: &[String]) -> i32 {
    let abs = dir.canonicalize().unwrap_or_else(|_| std::env::current_dir().map(|c| c.join(dir)).unwrap_or_else(|_| dir.to_owned()));
    let mut changed = false;
    for h in hosts {
        match policy::edit_push(path, h, None, Some(&abs)) {
            Ok(true) => {
                changed = true;
                println!("no longer pushing {} -> {h}", abs.display());
            }
            Ok(false) => println!("not pushing {} -> {h}", abs.display()),
            Err(e) => {
                eprintln!("mmux: {}: {e}", path.display());
                return 1;
            }
        }
    }
    if changed {
        println!("bundles already installed stay on the hosts");
    }
    0
}

// ------------------------------------------------------------------ fleet (f58)

/// Where the fleet key lives: `MMUX_KEYS=file:<dir>` (as the app), else `$XDG_CONFIG_HOME/mmux/fleet/`.
/// `MMUX_KEYS=keychain` is the app's opt-in Keychain store, which the CLI cannot read.
pub fn keys_dir() -> Result<PathBuf, String> {
    let env = std::env::var("MMUX_KEYS").unwrap_or_default();
    if env == "keychain" {
        return Err("MMUX_KEYS=keychain: the fleet key is in the app's Keychain, which `mmux relay run` cannot read (use the default file key, or MMUX_KEYS=file:<dir>)".into());
    }
    Ok(env.strip_prefix("file:").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(crate::apps::ctx::fleet_dir))
}

/// The verified fleet docs + the registered app manifests (exposes).
#[derive(Debug, Clone, PartialEq)]
pub struct Fleet {
    pub docs: FleetDocs,
    pub manifests: Vec<AppManifest>,
    /// `sha256:<hex>` of the fleet key.
    pub fingerprint: String,
}

impl Fleet {
    /// `roster v2 · policy v3 · placement v4 · network v1`.
    pub fn versions(&self) -> String {
        let v = |o: Option<u64>| o.map_or("-".to_owned(), |v| format!("v{v}"));
        let d = &self.docs;
        format!(
            "roster {} · policy {} · placement {} · network {}",
            v(d.roster.as_ref().map(|x| x.0)),
            v(d.policy.as_ref().map(|x| x.0)),
            v(d.placement.as_ref().map(|x| x.0)),
            v(d.network.as_ref().map(|x| x.0))
        )
    }
}

/// Load the fleet the way the app's relay gets it (mmux-ffi `apps::Live`: a `Controller` over the
/// shared key + state dirs, its `roster()/policy()/placement()/network()`), and verify every held
/// doc against the fleet key. `Ok(None)`: no fleet key (no fleet yet: legacy relay).
/// `Err`: a doc that is not this fleet's (another key, unsigned, tampered) — nothing is used.
pub fn load_fleet(keys: &Path, state: &Path) -> Result<Option<Fleet>, String> {
    if !keys.join(mmux_fleetctl::keys::FLEET_KEY_FILE).exists() {
        return Ok(None);
    }
    let provider = Arc::new(FileKeyProvider::new(keys.to_owned()));
    let key = provider.fleet_key().map_err(|e| format!("fleet key {}: {e}", keys.display()))?;
    let public = key.public();
    let link: Arc<dyn FleetLink> = Arc::new(DirectLink::new());
    let ctl = Controller::new(link, provider, Arc::new(FileSecrets::new(keys.to_owned())), state).map_err(|e| format!("fleet state {}: {e}", state.display()))?;
    verify_docs(&ctl, &public, &state.join(mmux_fleetctl::docs::DOCS_DIR))?;
    let docs = FleetDocs { fleet_pub: public.as_b64().to_owned(), roster: ctl.roster(), policy: ctl.policy(), placement: ctl.placement(), network: ctl.network() };
    Ok(Some(Fleet { docs, manifests: ctl.apps().into_values().collect(), fingerprint: public.fingerprint() }))
}

/// The security boundary: every doc the controller's store holds must verify with **this
/// fleet's key** (the store itself only checks its `fleet.pub` pin, a file in the same dir), and
/// every `<kind>.signed` on disk must have been accepted (the store drops unsigned / tampered ones
/// with a warning; here that refuses the set instead of silently routing without it).
fn verify_docs(ctl: &Controller, public: &mmux_fleet::PublicKey, dir: &Path) -> Result<(), String> {
    for kind in DocKind::ALL {
        match ctl.signed_doc(kind) {
            Some(doc) => mmux_fleet::signed::verify_sig(&doc, public).map_err(|e| format!("{} v{}: {e} (not signed by this fleet's key {})", kind.as_str(), doc.version, public.fingerprint()))?,
            None if dir.join(mmux_fleet::signed::doc_file(kind)).exists() => {
                return Err(format!("{}: unsigned, tampered or signed by another key (not accepted against the pinned fleet key {})", mmux_fleet::signed::doc_file(kind), public.fingerprint()))
            }
            None => {}
        }
    }
    Ok(())
}

/// The local node's name: `--node`, else the roster's control machine, else [`LOCAL_NODE`].
pub fn local_node(flag: Option<&str>, fleet: Option<&Fleet>) -> String {
    if let Some(n) = flag.filter(|n| !n.is_empty()) {
        return n.to_owned();
    }
    fleet.and_then(|f| f.docs.roster.as_ref()).and_then(|(_, r)| r.controls().into_iter().next()).unwrap_or_else(|| LOCAL_NODE.to_owned())
}

/// Hand `f` to the relay exactly as the app does (mmux-ffi `apps::Live::sync`).
pub fn apply_fleet(relay: &Relay, f: &Fleet) {
    relay.set_fleet(f.docs.clone());
    if let Some((_, p)) = &f.docs.placement {
        mmux_relay::exposes::sync(relay, p, &f.manifests);
    }
}

/// What changes when a doc is re-signed (names, sizes, mtimes of the docs dir and the key).
fn fleet_stamp(keys: &Path, state: &Path) -> Vec<(String, u64, Option<std::time::SystemTime>)> {
    let dir = state.join(mmux_fleetctl::docs::DOCS_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect()).unwrap_or_default();
    files.push(keys.join(mmux_fleetctl::keys::FLEET_KEY_FILE));
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let m = std::fs::metadata(&p).ok();
            (p.display().to_string(), m.as_ref().map_or(0, |m| m.len()), m.and_then(|m| m.modified().ok()))
        })
        .collect()
}

/// One stderr line about the fleet docs (`held`: valid docs are already in force).
fn fleet_line(r: &Result<Option<Fleet>, String>, held: bool) -> String {
    match r {
        Ok(Some(f)) => format!("mmux relay: fleet {} · {}", f.fingerprint, f.versions()),
        Ok(None) => "mmux relay: no fleet key: legacy relay (relay.toml rules only)".into(),
        Err(e) if held => format!("mmux relay: fleet docs REFUSED, the held ones stay in force: {e}"),
        Err(e) => format!("mmux relay: fleet docs REFUSED, relay.toml rules only until valid docs arrive: {e}"),
    }
}

/// Poll the shared fleet dirs every [`POLL`]; load and hand over every change.
async fn watch_fleet(relay: Relay, keys: PathBuf, state: PathBuf, mut held: Option<Fleet>) {
    let mut stamp = fleet_stamp(&keys, &state);
    loop {
        tokio::time::sleep(POLL).await;
        let now = fleet_stamp(&keys, &state);
        if now == stamp {
            continue;
        }
        stamp = now;
        let r = load_fleet(&keys, &state);
        match &r {
            Ok(Some(f)) if held.as_ref() != Some(f) => {
                apply_fleet(&relay, f);
                held = Some(f.clone());
            }
            Ok(_) => continue,
            Err(_) => {}
        }
        eprintln!("{}", fleet_line(&r, held.is_some()));
    }
}

// ------------------------------------------------------------------ run

/// One human line per event.
pub fn event_line(e: &RelayEvent) -> String {
    match e {
        RelayEvent::Routed { id, topic, kind, from, to, ok, ms, error, .. } => {
            let k = format!("{kind:?}").to_lowercase();
            match (ok, error) {
                (true, _) => format!("routed  {k} {topic}  {from} -> {to}  {ms} ms  [{id}]"),
                (false, e) => format!("failed  {k} {topic}  {from} -> {to}  {}  [{id}]", e.as_deref().unwrap_or("not delivered")),
            }
        }
        RelayEvent::Denied { id, from, to, what, allow_hint, .. } => format!("denied  {what}  {from} -> {to}  [{id}]  allow it: {allow_hint}"),
        RelayEvent::NodeAttached { node, queued } => format!("node    {node} attached ({queued} queued)"),
        RelayEvent::NodeDetached { node } => format!("node    {node} detached"),
        RelayEvent::BridgeUp { id } => format!("bridge  {id} up"),
        RelayEvent::BridgeDown { id, reason } => format!("bridge  {id} down: {reason}"),
        RelayEvent::Pushed { node, name, sha256 } => format!("push    {name} -> {node} ({})", &sha256[..sha256.len().min(12)]),
        RelayEvent::PushFailed { node, name, error } => format!("push    {name} -> {node} FAILED: {error}"),
        RelayEvent::ConfigLoaded { rules, bridges } => format!("config  loaded: {rules} rule(s), {bridges} bridge(s)"),
        RelayEvent::ConfigError { message } => format!("config  ERROR (previous rules stay active): {message}"),
    }
}

/// Read relay.toml (missing → ""); `Err` = unreadable.
fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Apply `text` to the relay: a parsed config or a config error.
fn apply(relay: &Relay, text: Result<String, String>) {
    match text.and_then(|t| policy::parse(&t).map_err(|e| e.to_string())) {
        Ok(cfg) => relay.set_config(cfg),
        Err(m) => relay.config_error(&m),
    }
}

/// Poll relay.toml every [`POLL`]; reload when its text changes.
async fn watch_config(relay: Relay, path: PathBuf, mut last: Result<String, String>) {
    loop {
        tokio::time::sleep(POLL).await;
        let now = read_text(&path);
        if now != last {
            last = now.clone();
            apply(&relay, now);
        }
    }
}

/// Connect `name` (retrying the first connect forever), then hand it to the relay.
async fn connect_node(nodes: StaticNodes, name: String, conn: mmux_core::connector::DynConnector, ui: Ui, conns: Arc<Mutex<Vec<HostConn>>>) {
    let mut delay = Duration::from_secs(1);
    loop {
        let opts = ConnectOpts { client_name: "mmux-relay".into(), bootstrap: Some(BootstrapOpts::default()), reconnect: true, ..Default::default() };
        match HostConn::connect(&name, conn.clone(), ui.clone(), opts).await {
            Ok(hc) => {
                conns.lock().unwrap().push(hc.clone());
                nodes.insert(&name, hc);
                return;
            }
            Err(f) => {
                eprintln!("mmux relay: {name}: {f} (retrying in {}s)", delay.as_secs());
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
            }
        }
    }
}

fn run_relay(a: &Args, path: &Path) -> i32 {
    let reg = match Registry::load_default() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux relay: config: {e}");
            return 1;
        }
    };
    // f58: one relay per user (the app's or this one), then the fleet docs the app would load
    let state = crate::apps::ctx::state_dir();
    let _lock = match RelayLock::acquire(&state.join(mmux_relay::lock::FILE), mmux_relay::lock::HEADLESS) {
        Ok(l) => Some(l),
        Err(LockError::Held(h)) => {
            eprintln!("mmux relay: {h}; not starting a second one (stop it first)");
            return 1;
        }
        Err(e) => {
            eprintln!("mmux relay: relay lock: {e} (starting without it)");
            None
        }
    };
    let keys = match keys_dir() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("mmux relay: {e}");
            return 1;
        }
    };
    let first = load_fleet(&keys, &state);
    eprintln!("{}", fleet_line(&first, false));
    let fleet = first.ok().flatten();
    let local = local_node(a.node.as_deref(), fleet.as_ref());
    let mut names: Vec<String> = match &a.hosts {
        Some(h) => h.clone(),
        None => reg.hosts().into_iter().map(|h| h.name).collect(),
    };
    names.retain(|n| n != LOCAL_NODE && *n != local && reg.host(n).connect != "local");
    let mut conns_for = Vec::new();
    for n in &names {
        match reg.connector_for(&reg.host(n)) {
            Ok(c) => conns_for.push((n.clone(), c)),
            Err(f) => {
                eprintln!("mmux relay: {n}: {f}");
                return 1;
            }
        }
    }
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux relay: runtime: {e}");
            return 1;
        }
    };
    let json = a.json;
    let verbose = a.verbose || std::env::var_os("MMUX_VERBOSE").is_some();
    let path = path.to_owned();
    rt.block_on(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut sigint), Ok(mut sigterm)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else {
            eprintln!("mmux relay: cannot install signal handlers");
            return 1;
        };
        let ui: Ui = Arc::new(TerminalUi::new(verbose));
        let nodes = StaticNodes::new();
        nodes.set_local(&local);
        let text = read_text(&path);
        let relay = Relay::start(Arc::new(nodes.clone()) as Arc<dyn Nodes>, RelayConfig::default(), RELAY_NAME);
        let mut events = relay.events();
        // The first config: a parse error keeps the deny-all default and is reported.
        apply(&relay, text.clone());
        if let Some(f) = &fleet {
            apply_fleet(&relay, f); // f58: before any node attaches
        }
        let all: Vec<&str> = std::iter::once(local.as_str()).chain(names.iter().map(String::as_str)).collect();
        eprintln!("mmux relay: {} · nodes {} (local = mac)", path.display(), all.join(", "));

        let conns = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = vec![tokio::spawn(watch_config(relay.clone(), path.clone(), text))];
        tasks.push(tokio::spawn(watch_fleet(relay.clone(), keys, state, fleet)));
        tasks.push(tokio::spawn(connect_node(nodes.clone(), local.clone(), Arc::new(LocalConnector::default()), ui.clone(), conns.clone())));
        for (n, c) in conns_for {
            tasks.push(tokio::spawn(connect_node(nodes.clone(), n, c, ui.clone(), conns.clone())));
        }

        let mut out = std::io::stdout();
        loop {
            tokio::select! {
                _ = sigint.recv() => break,
                _ = sigterm.recv() => break,
                ev = events.recv() => match ev {
                    Ok(ev) => {
                        let line = if json { serde_json::to_string(&ev).unwrap_or_default() } else { event_line(&ev) };
                        if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                            break; // stdout gone (pipe closed)
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => eprintln!("mmux relay: {n} events not shown (output too slow)"),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        for t in tasks {
            t.abort();
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), relay.stop()).await;
        for hc in conns.lock().unwrap().drain(..) {
            hc.close();
        }
        eprintln!("mmux relay: stopped");
        0
    })
}
