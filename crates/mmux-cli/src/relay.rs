//! The Mac-side relay CLI (docs/relay.html "CLI"; harness/CONTRACTS.md "CLI").
//!
//! ```text
//! mmux relay [run] [--hosts a,b] [--config PATH] [--json]   headless relay (foreground)
//! mmux relay allow '<rule>' | deny '<rule>' | list | check <from> <to> <topic|port:N>
//! mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | rm <id> | list
//! mmux push <dir> --hosts a,b
//! ```
//!
//! ```text
//!   config.toml hosts ─(Registry, as `mmux new <host>`)─► HostConn ─┐
//!   local daemon ($MMUX_SOCKET / default socket) ── "local" ─────────┼─► StaticNodes ─► Relay::start(.., "mac")
//!   relay.toml ─ poll 1 s ─► policy::load ─► set_config | config_error ┘        │
//!   SIGINT / SIGTERM ─► Relay::stop, close conns, exit 0       events ─► one line each (--json: JSON lines)
//!
//!   allow / deny ─► policy::edit_allow     bridge add / rm ─► policy::edit_bridge
//!   push ─► read_bundle (validate) ─► [push] <host> += <abs dir> (text edit, re-parsed before the atomic write)
//! ```
//!
//! The local daemon is node `local` (policy alias `mac`); `--hosts` limits the
//! `config.toml` hosts, the local node is always included. Only one relay should
//! hold a daemon: `relay.attach` is last-wins, so a headless relay and the app
//! relay take nodes from each other.
//!
//! Exit codes: 0 ok, 1 error, 2 usage / bad rule, 3 `check` denied.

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
use mmux_relay::{
    policy::{self, parse_rule},
    read_bundle, BridgeSpec, Nodes, Policy, Relay, RelayConfig, RelayEvent, StaticNodes,
};

pub const USAGE: &str = "usage: mmux relay [run] [--hosts a,b] [--config PATH] [--json] | relay allow|deny '<rule>' | relay list | relay check <from> <to> <topic|port:N>
       mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | bridge rm <id> | bridge list
       mmux push <dir> --hosts a,b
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
    if cfg.allow.is_empty() {
        println!("allow: none (everything between nodes is denied)");
    } else {
        println!("allow:");
        for r in &cfg.allow {
            println!("  {}", r.text);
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
    let Some(abs_s) = abs.to_str() else {
        eprintln!("mmux: {}: path is not UTF-8", abs.display());
        return 1;
    };
    for h in hosts {
        match edit_push(path, h, abs_s) {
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

/// TOML key for a node name (`.` would make a dotted key).
fn toml_key(node: &str) -> String { if node.contains('.') { format!("{node:?}") } else { node.to_owned() } }

/// Add `dir` to `[push] <node>`. policy.rs has no `[push]` editor and this crate has no
/// toml_edit, so this edits the text: a line-level insert, then the result must parse to
/// exactly the old config plus `dir` before it is written (atomically). Anything the
/// line edit can't do safely (multi-line arrays, inline `push = {..}`) is an error.
pub fn edit_push(path: &Path, node: &str, dir: &str) -> Result<bool, String> {
    let old = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let cfg = policy::parse(&old).map_err(|e| e.to_string())?;
    if cfg.push.get(node).is_some_and(|v| v.iter().any(|d| d == Path::new(dir))) {
        return Ok(false);
    }
    let item = serde_json::to_string(dir).map_err(|e| e.to_string())?; // a valid TOML basic string
    let lines: Vec<&str> = old.lines().collect();
    let header = lines.iter().position(|l| l.trim() == "[push]");
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    match header {
        None => {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push("[push]".into());
            out.push(format!("{} = [{item}]", toml_key(node)));
        }
        Some(h) => {
            let end = lines.iter().enumerate().skip(h + 1).find(|(_, l)| l.trim_start().starts_with('[')).map(|(i, _)| i).unwrap_or(lines.len());
            let keys = [node.to_owned(), format!("\"{node}\""), format!("'{node}'")];
            let at = (h + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(k, _)| keys.iter().any(|w| w == k.trim())));
            match at {
                None => out.insert(h + 1, format!("{} = [{item}]", toml_key(node))),
                Some(i) => {
                    let l = lines[i];
                    let close = l.rfind(']').ok_or("multi-line [push] array: add the dir by hand")?;
                    let open = l.find('[').ok_or("multi-line [push] array: add the dir by hand")?;
                    let empty = l[open + 1..close].trim().trim_end_matches(',').trim().is_empty();
                    let body = l[..close].trim_end().trim_end_matches(',');
                    out[i] = format!("{body}{}{item}{}", if empty { "" } else { ", " }, &l[close..]);
                }
            }
        }
    }
    let mut new = out.join("\n");
    new.push('\n');
    let got = policy::parse(&new).map_err(|e| format!("could not edit [push] safely ({e}); add {dir:?} under [push] {node} by hand"))?;
    let mut want = cfg.clone();
    want.push.entry(node.to_owned()).or_default().push(PathBuf::from(dir));
    if (got.allow != want.allow) || (got.bridges != want.bridges) || (got.push != want.push) {
        return Err(format!("could not edit [push] safely; add {dir:?} under [push] {node} by hand"));
    }
    write_atomic(path, &new).map_err(|e| e.to_string())?;
    Ok(true)
}

/// tmp (0600, or the old file's mode) + fsync + rename; parent dir created.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mode = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
    let tmp = dir.join(format!(".relay.toml.{}.push.tmp", std::process::id()));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

// ------------------------------------------------------------------ run

/// One human line per event.
pub fn event_line(e: &RelayEvent) -> String {
    match e {
        RelayEvent::Routed { id, topic, kind, from, to, ok, ms, error } => {
            let k = format!("{kind:?}").to_lowercase();
            match (ok, error) {
                (true, _) => format!("routed  {k} {topic}  {from} -> {to}  {ms} ms  [{id}]"),
                (false, e) => format!("failed  {k} {topic}  {from} -> {to}  {}  [{id}]", e.as_deref().unwrap_or("not delivered")),
            }
        }
        RelayEvent::Denied { id, from, to, what, allow_hint } => format!("denied  {what}  {from} -> {to}  [{id}]  allow it: {allow_hint}"),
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
    let mut names: Vec<String> = match &a.hosts {
        Some(h) => h.clone(),
        None => reg.hosts().into_iter().map(|h| h.name).collect(),
    };
    names.retain(|n| n != LOCAL_NODE);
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
        nodes.set_local(LOCAL_NODE);
        let text = read_text(&path);
        let relay = Relay::start(Arc::new(nodes.clone()) as Arc<dyn Nodes>, RelayConfig::default(), RELAY_NAME);
        let mut events = relay.events();
        // The first config: a parse error keeps the deny-all default and is reported.
        apply(&relay, text.clone());
        let all: Vec<&str> = std::iter::once(LOCAL_NODE).chain(names.iter().map(String::as_str)).collect();
        eprintln!("mmux relay: {} · nodes {} (local = mac)", path.display(), all.join(", "));

        let conns = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = vec![tokio::spawn(watch_config(relay.clone(), path.clone(), text))];
        tasks.push(tokio::spawn(connect_node(nodes.clone(), LOCAL_NODE.into(), Arc::new(LocalConnector::default()), ui.clone(), conns.clone())));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_edits_keep_the_rest_of_the_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("relay.toml");
        std::fs::write(&p, "# rules\nallow = [\"a -> b topic:x.*\"]\n\n[push]\natlas = [] # keep\n\n[[bridge]]\nfrom = \"a:1\"\nto = \"b:2\"\n").unwrap();
        assert!(edit_push(&p, "atlas", "/h/one").unwrap());
        assert!(edit_push(&p, "atlas", "/h/two").unwrap());
        assert!(!edit_push(&p, "atlas", "/h/two").unwrap());
        assert!(edit_push(&p, "db.lan", "/h/x").unwrap());
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.contains("# rules") && t.contains("# keep"), "{t}");
        let c = policy::parse(&t).unwrap();
        assert_eq!(c.push["atlas"], vec![PathBuf::from("/h/one"), PathBuf::from("/h/two")]);
        assert_eq!(c.push["db.lan"], vec![PathBuf::from("/h/x")]);
        assert_eq!((c.allow.len(), c.bridges.len()), (1, 1));

        let q = d.path().join("new.toml");
        assert!(edit_push(&q, "forge", "/h/y").unwrap());
        assert_eq!(policy::load(&q).unwrap().push["forge"], vec![PathBuf::from("/h/y")]);

        // multi-line arrays are refused, the file is untouched
        let m = d.path().join("multi.toml");
        let text = "[push]\natlas = [\n  \"/h/a\",\n]\n";
        std::fs::write(&m, text).unwrap();
        assert!(edit_push(&m, "atlas", "/h/b").is_err());
        assert_eq!(std::fs::read_to_string(&m).unwrap(), text);
    }
}
