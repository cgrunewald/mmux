//! `mmux logs` (docs/logging.md): read every mmux process's log on this machine,
//! change log levels without a restart, and bundle logs for a bug report.
//!
//! ```text
//! mmux logs [mmuxd|app|cli|relay …] [-f] [--since 10m|ISO] [--until …] [--level warn]
//!           [--grep RE] [--target T] [-n N] [--json] [--color|--no-color]
//!     <logs_dir>/<component>.jsonl[.N] ─► mmux_log::read::tail (merged by ts) ─► pretty | JSON lines
//!     -f ─► read::poll every 250 ms (rotation followed by inode)
//! mmux logs path                       the log directory and each component's files
//! mmux logs level [FILTER] [--daemon|--app]
//!     daemon: control socket `logs.level{filter}` · app: ctl `log-level{filter}`
//! mmux logs bundle [-o FILE]           .tar.gz: logs, mmuxd.log, version, net status, hosts,
//!                                      redacted config.toml / daemon.toml, OS info
//! ```

use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use mmux_core::{
    conn::{ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_log::read::{self, Cursor, Filter, Matcher, Record};
use serde_json::{json, Value};

pub const USAGE: &str = "\
usage: mmux logs [mmuxd|app|cli|relay …] [-f] [--since 10m|2h|ISO] [--until …] [--level L]
                 [--grep REGEX] [--target T] [-n N] [--json] [--color|--no-color]
       mmux logs path
       mmux logs level [FILTER] [--daemon|--app]
       mmux logs bundle [-o FILE]

  read      every component merged by time; default the last 200 records (-n 0: all;
            with --since/--until: all in range). -f follows new records.
  path      where the log files are
  level     show or change the running daemon's and app's log filter (EnvFilter syntax:
            debug, info,mmuxd::apps=trace) without a restart; MMUX_LOG sets it at start
  bundle    a .tar.gz for a bug report (logs + version, net status, hosts, redacted config, OS)

  docs/logging.md";

/// Default `-n` without a time range.
const DEFAULT_TAIL: usize = 200;
/// Follow poll period.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
struct Args {
    filter: Filter,
    n: Option<usize>,
    follow: bool,
    json: bool,
    color: Option<bool>,
    out: Option<PathBuf>,
    daemon_only: bool,
    app_only: bool,
    words: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let now = mmux_log::time::now_ms();
    let mut it = args.iter().cloned().peekable();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut val = |name: &str| inline.clone().or_else(|| it.next()).ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "-f" | "--follow" => a.follow = true,
            "--json" => a.json = true,
            "--color" => a.color = Some(true),
            "--no-color" => a.color = Some(false),
            "--since" => a.filter.since = Some(mmux_log::time::parse_bound(&val("--since")?, now)?),
            "--until" => a.filter.until = Some(mmux_log::time::parse_bound(&val("--until")?, now)?),
            "--level" | "-l" => a.filter.level = Some(val("--level")?),
            "--grep" | "-g" => a.filter.grep = Some(val("--grep")?),
            "--target" | "-t" => a.filter.target = Some(val("--target")?),
            "-n" | "--lines" => a.n = Some(val("-n")?.parse().map_err(|_| "-n wants a number".to_owned())?),
            "-o" | "--out" | "--output" => a.out = Some(PathBuf::from(val("-o")?)),
            "--daemon" => a.daemon_only = true,
            "--app" => a.app_only = true,
            "-h" | "--help" => return Err(String::new()),
            f if f.starts_with('-') && f.len() > 1 && f.parse::<i64>().is_err() => return Err(format!("unknown flag {f}")),
            _ => a.words.push(arg),
        }
    }
    Ok(a)
}

/// `mmux logs …` (args after `logs`). Exit: 0 ok, 1 error, 2 usage.
pub fn run(args: &[String]) -> i32 {
    let verb = args.first().map(String::as_str);
    let rest = if matches!(verb, Some("path" | "level" | "bundle" | "help")) { &args[1..] } else { args };
    let a = match parse(rest) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("mmux logs: {e}\n{USAGE}");
            return 2;
        }
    };
    match verb {
        Some("help") => {
            println!("{USAGE}");
            0
        }
        Some("path") => path(),
        Some("level") => with_runtime(level(a)),
        Some("bundle") => with_runtime(bundle(a)),
        _ => read_local(a),
    }
}

fn with_runtime(f: impl std::future::Future<Output = i32>) -> i32 {
    match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt.block_on(f),
        Err(e) => {
            eprintln!("mmux logs: runtime: {e}");
            1
        }
    }
}

// ------------------------------------------------------------------ read

/// Components named as words (`mmux logs mmuxd app`).
fn components(a: &mut Args) -> Result<(), String> {
    for w in std::mem::take(&mut a.words) {
        if mmux_log::Component::parse(&w).is_none() {
            return Err(format!("unknown component {w:?} (mmuxd, app, cli, relay)"));
        }
        a.filter.components.push(w);
    }
    Ok(())
}

fn tail_n(a: &Args) -> usize { a.n.unwrap_or(if a.filter.since.is_some() || a.filter.until.is_some() { 0 } else { DEFAULT_TAIL }) }

/// Output: JSON lines or pretty (colour on a terminal unless told otherwise).
struct Out {
    json: bool,
    color: bool,
}

impl Out {
    fn new(a: &Args) -> Out { Out { json: a.json, color: a.color.unwrap_or_else(|| std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()) } }

    /// `false` = stdout closed (a pipe's reader went away).
    fn print(&self, recs: &[Record], node: Option<&str>) -> bool {
        let mut o = std::io::stdout().lock();
        for r in recs {
            let line = if self.json {
                let mut r = r.clone();
                if let Some(n) = node {
                    r.entry("node").or_insert_with(|| Value::String(n.to_owned()));
                }
                Value::Object(r).to_string()
            } else {
                read::pretty(r, self.color, node)
            };
            if writeln!(o, "{line}").is_err() {
                return false;
            }
        }
        o.flush().is_ok()
    }
}

fn read_local(mut a: Args) -> i32 {
    if let Err(e) = components(&mut a) {
        eprintln!("mmux logs: {e}");
        return 2;
    }
    let m = match a.filter.compile() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("mmux logs: {e}");
            return 2;
        }
    };
    let dir = mmux_log::logs_dir();
    let out = Out::new(&a);
    let (recs, cur) = read::tail(&dir, &m, tail_n(&a));
    if !out.print(&recs, None) {
        return 0;
    }
    if !a.follow {
        if recs.is_empty() && !dir.is_dir() {
            eprintln!("mmux logs: no logs yet in {}", dir.display());
        }
        return 0;
    }
    follow_local(&dir, &m, cur, &out)
}

fn follow_local(dir: &Path, m: &Matcher, mut cur: Cursor, out: &Out) -> i32 {
    loop {
        let (recs, more) = read::poll(dir, m, &mut cur, 1000, 1 << 20);
        if !out.print(&recs, None) {
            return 0;
        }
        if !more {
            std::thread::sleep(FOLLOW_EVERY);
        }
    }
}

// ------------------------------------------------------------------ path

fn path() -> i32 {
    let dir = mmux_log::logs_dir();
    println!("{}", dir.display());
    for c in mmux_log::Component::ALL {
        let files = mmux_log::rotate::files(&c.file(&dir));
        let size: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        println!("  {:<6} {} ({} file{}, {} KiB)", c.name(), c.file(&dir).display(), files.len(), if files.len() == 1 { "" } else { "s" }, size / 1024);
    }
    let stderr_log = mmux_log::state_dir().join("mmuxd.log");
    if stderr_log.exists() {
        println!("  {:<6} {} (the daemonized daemon's stderr)", "stderr", stderr_log.display());
    }
    0
}

// ------------------------------------------------------------------ level

/// The local daemon's socket, if one is there (never starts a daemon).
fn local_socket() -> Option<PathBuf> { mmux_core::connector::local::socket_candidates().into_iter().find(|p| std::os::unix::net::UnixStream::connect(p).is_ok()) }

/// A connection to the local daemon.
pub async fn local_daemon() -> Result<HostConn, String> {
    let sock = local_socket().ok_or("no local mmuxd is running")?;
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: "mmux-logs".into(), bootstrap: None, reconnect: false, initial_attempts: 1, ..Default::default() };
    tokio::time::timeout(Duration::from_secs(5), HostConn::connect("local", c, ui, opts)).await.map_err(|_| "the local mmuxd did not answer".to_owned())?.map_err(|f| f.to_string())
}

/// One daemon method on the local daemon, JSON in and out.
pub async fn daemon_call(hc: &HostConn, method: &str, params: Value) -> Result<Value, String> {
    let p = mmux_fleetctl::link::json_to_value(&params).map_err(|e| e.to_string())?;
    match tokio::time::timeout(Duration::from_secs(30), hc.call_raw(method, p)).await {
        Ok(Ok(v)) => Ok(mmux_fleetctl::link::value_to_json(&v)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("{method}: no reply within 30 s")),
    }
}

async fn level(a: Args) -> i32 {
    if a.words.len() > 1 {
        eprintln!("mmux logs level: one filter (quote it: 'info,mmuxd::apps=debug')\n{USAGE}");
        return 2;
    }
    let filter = a.words.first().cloned().unwrap_or_default();
    let params = json!({"filter": filter});
    let (want_daemon, want_app) = match (a.daemon_only, a.app_only) {
        (true, false) => (true, false),
        (false, true) => (false, true),
        _ => (true, true),
    };
    let mut code = 0;
    let mut reached = 0;
    if want_daemon {
        let r = match local_daemon().await {
            Ok(hc) => {
                let r = daemon_call(&hc, "logs.level", params.clone()).await;
                hc.close();
                r
            }
            Err(e) => Err(e),
        };
        match r {
            Ok(v) => {
                reached += 1;
                print_level("mmuxd", &v);
            }
            Err(e) if a.daemon_only => {
                eprintln!("mmux logs level: daemon: {e}");
                code = 1;
            }
            Err(e) => eprintln!("mmux logs level: daemon: {e}"),
        }
    }
    if want_app {
        let sock = crate::app::default_socket();
        let p = params.clone();
        let r = tokio::task::spawn_blocking(move || crate::app::ctl_call(&sock, "log-level", p)).await.map_err(|e| anyhow::anyhow!("{e}")).and_then(|r| r);
        match r {
            Ok(v) => {
                reached += 1;
                print_level("app", &v);
            }
            Err(e) if a.app_only => {
                eprintln!("mmux logs level: app: {e}");
                code = 1;
            }
            Err(_) => {} // the app is not running: nothing to change
        }
    }
    if reached == 0 && code == 0 {
        eprintln!("mmux logs level: neither the daemon nor the app is running (MMUX_LOG=<filter> sets the level at start)");
        code = 1;
    }
    code
}

fn print_level(who: &str, v: &Value) {
    let f = v.get("filter").and_then(Value::as_str).unwrap_or("");
    match v.get("previous").and_then(Value::as_str) {
        Some(p) => println!("{who}: {p} -> {f}"),
        None => println!("{who}: {f}"),
    }
}

// ------------------------------------------------------------------ bundle

/// This machine's bundle extras: version, net status, hosts, redacted configs, OS, filter.
pub async fn local_extras(hc: Option<&HostConn>) -> Vec<(String, Vec<u8>)> {
    let mut x: Vec<(String, Vec<u8>)> = Vec::new();
    x.push(("version.txt".into(), format!("mmux {}\nnode {}\n", mmuxd::VERSION, mmux_log::node()).into_bytes()));
    if let Some(hc) = hc {
        let status = match daemon_call(hc, "net.status", json!({})).await {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
            Err(e) => format!("{{\"error\": {}}}", json!(e)),
        };
        x.push(("net-status.json".into(), status.into_bytes()));
        if let Ok(v) = daemon_call(hc, "logs.level", json!({})).await {
            x.push(("daemon-filter.txt".into(), format!("{}\n", v.get("filter").and_then(Value::as_str).unwrap_or("")).into_bytes()));
        }
    } else {
        x.push(("net-status.json".into(), b"{\"error\": \"no local mmuxd is running\"}".to_vec()));
    }
    x.push(("hosts.txt".into(), hosts_text().into_bytes()));
    let cfg = mmux_core::connector::config::default_path();
    if let Ok(t) = std::fs::read_to_string(&cfg) {
        x.push(("config.toml".into(), mmux_log::redact::toml(&t).into_bytes()));
    }
    let daemon_toml = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| mmux_core::connector::config::home().join(".config")).join("mmux/daemon.toml");
    if let Ok(t) = std::fs::read_to_string(&daemon_toml) {
        x.push(("daemon.toml".into(), mmux_log::redact::toml(&t).into_bytes()));
    }
    x.push(("os.txt".into(), mmux_log::bundle::os_info().into_bytes()));
    x
}

/// What `mmux hosts` prints.
fn hosts_text() -> String {
    match mmux_core::connector::Registry::load_default() {
        Ok(reg) => {
            let mut s = String::new();
            for h in reg.hosts() {
                let kind = reg.config.connector(&h.connect).map(|c| c.kind()).unwrap_or("?");
                s.push_str(&format!("{:<16} {:<8} {}\n", h.name, kind, h.target));
            }
            if s.is_empty() {
                s = "no hosts\n".into();
            }
            s
        }
        Err(e) => format!("config: {e}\n"),
    }
}

fn default_bundle_name(node: &str) -> PathBuf {
    let stamp = mmux_log::time::rfc3339_ms(mmux_log::time::now_ms()).replace([':', '.'], "").replace('T', "-");
    PathBuf::from(format!("mmux-logs-{node}-{}.tar.gz", &stamp[..stamp.len().min(17)]))
}

async fn bundle(a: Args) -> i32 {
    if !a.words.is_empty() {
        eprintln!("mmux logs bundle: unexpected {:?}\n{USAGE}", a.words);
        return 2;
    }
    let node = mmux_log::node();
    let out = a.out.clone().unwrap_or_else(|| default_bundle_name(&node));
    let hc = local_daemon().await.ok();
    let extras = local_extras(hc.as_ref()).await;
    if let Some(hc) = &hc {
        hc.close();
    }
    let (logs, state) = (mmux_log::logs_dir(), mmux_log::state_dir());
    let name = format!("mmux-logs-{node}");
    match tokio::task::spawn_blocking(move || mmux_log::bundle::build(&out, &name, &[(&logs, "logs"), (&state, "state")], &extras).map(|n| (out, n))).await {
        Ok(Ok((out, n))) => {
            println!("{} ({} KiB)", out.display(), n.div_ceil(1024));
            0
        }
        Ok(Err(e)) => {
            eprintln!("mmux logs bundle: {e}");
            1
        }
        Err(e) => {
            eprintln!("mmux logs bundle: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn args() {
        let a = parse(&s(&["mmuxd", "app", "-f", "--level=warn", "--grep", "boom", "-n", "5", "--json", "--target", "mmuxd::apps"])).unwrap();
        assert_eq!(a.words, ["mmuxd", "app"]);
        assert!(a.follow && a.json);
        assert_eq!((a.filter.level.as_deref(), a.filter.grep.as_deref(), a.n, a.filter.target.as_deref()), (Some("warn"), Some("boom"), Some(5), Some("mmuxd::apps")));
        let a = parse(&s(&["--since", "10m"])).unwrap();
        assert!(a.filter.since.is_some());
        assert_eq!(tail_n(&a), 0, "a time range reads everything in it");
        assert_eq!(tail_n(&parse(&[]).unwrap()), DEFAULT_TAIL);
        assert!(parse(&s(&["--since", "soon"])).is_err());
        assert!(parse(&s(&["--bogus"])).is_err());
        assert!(parse(&s(&["-n"])).is_err());
        let mut a = parse(&s(&["nope"])).unwrap();
        assert!(components(&mut a).is_err());
    }
}
