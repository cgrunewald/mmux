//! What `mmux apps|net|fleet` share (bead f30): the controller choice, the
//! headless controller, exit codes, args and output helpers.
//!
//! ```text
//!  --headless? ── no ─► $MMUX_CTL / default ctl socket answers? ── yes ─► Mode::Ctl: `apps.*` ctl verbs (the app's controller, f34)
//!       │                                                    └── no ──┐
//!       └──────────────────────────────────────────────────────────────┴─► Mode::Headless:
//!           Controller::new(MultiLink{DirectLink over config.toml hosts, BusLink via the local daemon},
//!                           FileKeyProvider + FileSecrets at $XDG_CONFIG_HOME/mmux/fleet/,
//!                           state (signed docs, stage cache, install records) at $XDG_DATA_HOME/mmux/fleet/)
//!           connect(): one HostConn per node (as `mmux relay run`), concurrently, ≤ CONNECT_TIMEOUT each
//! ```
//!
//! Exit codes (CONTRACTS §13): 0 ok, 1 error, 2 usage, 3 denied, 4 relay/hub
//! down (unreachable), 5 timeout, 6 no instance, 7 consent declined, 8
//! verification failed.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_core::{
    conn::{ConnectOpts, HostConn},
    connector::{
        ui::{NullUi, TerminalUi},
        Registry, Ui,
    },
};
use mmux_fleetctl::{
    docs::CtlConfig, BusLink, Controller, CtlError, DirectLink, FileKeyProvider, FileSecrets, FleetLink, MultiLink,
};
use mmux_proto::fleet::{exit, reason};
use serde_json::Value;

/// Generic failure.
pub const ERROR: i32 = 1;
/// One host connect (prepare + stream + handshake).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// f58: one bus probe of a node with no direct connection.
pub const BUS_PROBE: Duration = Duration::from_secs(5);
/// f58: the longest a headless fleet command (`mmux apps|fleet|net … --headless`) may run;
/// `MMUX_CTL_DEADLINE=<seconds>` sets it, `0` turns it off.
pub const DEADLINE: Duration = Duration::from_secs(600);

/// f58: the headless command deadline ([`DEADLINE`], `MMUX_CTL_DEADLINE`).
pub fn deadline() -> Option<Duration> {
    match std::env::var("MMUX_CTL_DEADLINE").ok().and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(s) => Some(Duration::from_secs(s)),
        None => Some(DEADLINE),
    }
}

/// f58: every headless command ends: a watchdog thread (outside the runtime, so a worker
/// blocked in a system call cannot hold it up) exits with `timeout` (5) and says so once the
/// deadline passes. Each call already has its own bound; this one covers what they cannot.
fn arm_deadline() {
    static ARMED: std::sync::Once = std::sync::Once::new();
    let Some(d) = deadline() else { return };
    ARMED.call_once(|| {
        let _ = std::thread::Builder::new().name("mmux-deadline".into()).spawn(move || {
            std::thread::sleep(d);
            eprintln!(
                "mmux: no answer within {} s: giving up (a machine or its bridge stopped responding; `mmux host test <host>`; MMUX_CTL_DEADLINE=<seconds> sets this bound)",
                d.as_secs()
            );
            // the bridges (own sessions, so not our group) die with us: no exit runs their drops
            if let Ok(out) = std::process::Command::new("pgrep").arg("-P").arg(std::process::id().to_string()).output() {
                for pid in String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|p| p.parse::<i32>().ok()) {
                    // SAFETY: plain kill(2) on our own children's process groups (setsid: pgid = pid) and on them.
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
            std::process::exit(exit::TIMEOUT);
        });
    });
}

// ------------------------------------------------------------------ paths

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => mmux_core::connector::config::home().join(fallback),
    }
}

/// `$XDG_CONFIG_HOME/mmux/fleet/`: the fleet key (`fleet.key`) and secret values (`secrets.json`).
pub fn fleet_dir() -> PathBuf { xdg("XDG_CONFIG_HOME", ".config").join("mmux/fleet") }

/// `$XDG_DATA_HOME/mmux/fleet/`: the headless controller's state (signed docs, stage cache, records).
pub fn state_dir() -> PathBuf { xdg("XDG_DATA_HOME", ".local/share").join("mmux/fleet") }

// ------------------------------------------------------------------ args

/// Flags + positionals of one `mmux apps|net|fleet` command line.
#[derive(Debug, Default, Clone)]
pub struct Args {
    pub pos: Vec<String>,
    pub json: bool,
    pub headless: bool,
    pub yes: bool,
    pub follow: bool,
    pub rm: bool,
    pub purge: bool,
    pub ts: bool,
    pub rust: bool,
    pub verbose: bool,
    pub help: bool,
    /// `--on a,b` (repeatable, comma lists).
    pub on: Vec<String>,
    /// `--all-nodes`: every machine (the default when no `--on`/`--node`; refuses both). // f55
    pub all_nodes: bool, // f55
    /// `--role r` (repeatable).
    pub roles: Vec<String>,
    pub dir: Option<PathBuf>,
    /// `--template cli-tool` (`apps new`). // f61
    pub template: Option<String>, // f61
    /// `--unset k` (repeatable, `apps config`): reset a live setting.
    pub unsets: Vec<String>,
    /// `--set k=v` (repeatable, `apps install`): config overrides. // f43
    pub sets: Vec<(String, String)>, // f43
    /// `--fabric f` (repeatable, comma lists; `net wait`).
    pub fabrics: Vec<String>,
    /// `--timeout 30s` (`net wait`).
    pub timeout: Option<String>,
    /// `apps jobs --history`: the durable run history.
    pub history: bool,
    /// `apps jobs <app>.<role> --log [run-id|last]`: a run's stored output (`last` when bare).
    pub log: Option<String>,
    /// `-n N` (`apps jobs --history`): the newest N runs per job and machine.
    pub n: Option<u32>,
    /// `--label <text>` (hidden; `mmux install`): what the consent plan names as the source
    /// (`owner/repo@<short sha> (<tag>)`) instead of the checkout folder it stages from.
    pub label: Option<String>,
}

/// Parse flags anywhere on the line; `--` ends flags.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter().peekable();
    let mut flags = true;
    while let Some(s) = it.next() {
        if !flags || !s.starts_with('-') || s == "-" {
            a.pos.push(s.clone());
            continue;
        }
        let mut val = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match s.as_str() {
            "--" => flags = false,
            "--json" => a.json = true,
            "--headless" => a.headless = true,
            "-y" | "--yes" => a.yes = true,
            "-f" | "--follow" => a.follow = true,
            "--rm" => a.rm = true,
            "--purge" => a.purge = true,
            "--ts" => a.ts = true,
            "--rust" => a.rust = true,
            "-v" | "--verbose" => a.verbose = true,
            "-h" | "--help" => a.help = true,
            "--on" => a.on.extend(val("--on")?.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)),
            "--node" => a.on.extend(val("--node")?.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)), // f55: = --on
            "--all-nodes" => a.all_nodes = true, // f55
            "--role" => a.roles.push(val("--role")?),
            "--dir" => a.dir = Some(PathBuf::from(val("--dir")?)),
            "--template" => a.template = Some(val("--template")?), // f61
            "--fabric" => a.fabrics.extend(val("--fabric")?.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)),
            "--timeout" => a.timeout = Some(val("--timeout")?),
            "--set" => a.sets.push(mmux_fleetctl::stage::parse_set(&val("--set")?)?), // f43
            "--unset" => a.unsets.push(val("--unset")?),
            "--history" => a.history = true,
            "--label" => a.label = Some(val("--label")?),
            "-n" => a.n = Some(val("-n")?.parse().map_err(|_| "-n wants a number of runs".to_owned())?),
            "--log" => {
                // optional value: a run id or `last` (a following flag or nothing = `last`)
                let v = it.next_if(|n| !n.starts_with('-') && (n.as_str() == "last" || n.len() >= 20)).cloned();
                a.log = Some(v.unwrap_or_else(|| "last".into()));
            }
            f => return Err(format!("unknown flag {f}")),
        }
    }
    if a.all_nodes && !a.on.is_empty() { // f55
        return Err("--all-nodes and --on/--node name different machines: pass one".into()); // f55
    } // f55
    Ok(a)
}

/// Print `msg` (if any) and the usage to stderr: exit 2.
pub fn usage(noun: &str, usage: &str, msg: &str) -> i32 {
    if !msg.is_empty() {
        eprintln!("mmux {noun}: {msg}");
    }
    eprintln!("{usage}");
    exit::USAGE
}

// ------------------------------------------------------------------ errors

/// The `data.hint` of an error (`[talk]` line, `mmux relay allow …`), if any.
fn hint_of(e: &CtlError) -> Option<String> {
    let CtlError::Rpc { error, .. } = e else { return None };
    match error.data.as_ref()? {
        mmux_proto::Value::Map(kv) => kv.iter().find(|(k, _)| k.as_str() == Some("hint")).and_then(|(_, v)| v.as_str()).map(str::to_owned),
        _ => None,
    }
}

/// Exit code of a §13 reason (node outcomes and plan warnings carry one).
pub fn reason_exit(r: &str) -> i32 {
    match r {
        reason::BUNDLE_SHA | reason::DRIVER_SHA | reason::BAD_SIGNATURE | reason::UNSIGNED | reason::FLEET_MISMATCH | reason::VERIFY_FAILED => exit::VERIFY,
        reason::DENIED | reason::APP_SCOPE | reason::GRANT_MISSING | reason::NOT_IN_ROSTER => exit::DENIED,
        reason::NO_INSTANCE | reason::STALE_PLACEMENT => exit::NO_INSTANCE,
        reason::CONSENT_REQUIRED => exit::CONSENT_DECLINED,
        reason::NO_ROUTE | reason::RESUME_LOST | reason::PLACEMENT_FROZEN => exit::RELAY_DOWN,
        _ => ERROR,
    }
}

/// Print a controller error (reason + hint) and return its exit code.
pub fn fail(noun: &str, e: &CtlError) -> i32 {
    match e {
        CtlError::Invalid(diags) => {
            eprintln!("mmux {noun}: invalid:");
            for d in diags {
                eprintln!("  {d}");
            }
        }
        CtlError::ConsentRequired => eprintln!("mmux {noun}: consent required (reason consent_required): nothing was changed"),
        e => {
            let r = e.reason().map(|r| format!(" (reason {r})")).unwrap_or_default();
            eprintln!("mmux {noun}: {e}{r}");
        }
    }
    if let Some(h) = hint_of(e) {
        eprintln!("  allow it: {h}");
    }
    e.exit_code()
}

// ------------------------------------------------------------------ mode

/// Who runs the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// The running app (its ctl socket answered).
    Ctl(PathBuf),
    Headless,
}

/// `--headless` → headless; else the app when its ctl socket answers.
pub fn mode(headless: bool) -> Mode {
    if headless {
        return Mode::Headless;
    }
    let sock = crate::app::default_socket();
    match std::os::unix::net::UnixStream::connect(&sock) {
        Ok(_) => Mode::Ctl(sock),
        Err(_) => Mode::Headless,
    }
}

/// One `apps.*` ctl verb on the running app. `Err` = the app's error text.
pub fn ctl(sock: &Path, cmd: &str, args: Value) -> Result<Value, String> {
    crate::app::ctl_call(sock, cmd, args).map_err(|e| {
        let m = format!("{e:#}");
        if m.contains("unknown") && m.contains(cmd) {
            format!("{m} (this app does not know `{cmd}` yet: update it, or pass --headless while the app is closed)")
        } else {
            m
        }
    })
}

/// Run a ctl verb and print its result (`--json`: as is; else pretty JSON or a line).
pub fn ctl_print(noun: &str, sock: &Path, cmd: &str, args: Value, json: bool) -> i32 {
    match ctl(sock, cmd, args) {
        Ok(v) => {
            print_value(&v, json);
            exit::OK
        }
        Err(e) => {
            eprintln!("mmux {noun}: {e}");
            ctl_exit(&e)
        }
    }
}

/// Exit code of an app error text that names a §13 reason.
pub fn ctl_exit(text: &str) -> i32 {
    reason::ALL.iter().find(|r| text.contains(**r)).map_or(ERROR, |r| reason_exit(r))
}

pub fn print_value(v: &Value, json: bool) {
    match v {
        Value::String(s) if !json => println!("{s}"),
        Value::Null if !json => {}
        v if json => println!("{v}"),
        v => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
    }
}

// ------------------------------------------------------------------ headless

/// The headless controller and the connections it holds.
pub struct Headless {
    pub ctl: Controller,
    direct: Arc<DirectLink>,
    bus: Arc<BusLink>, // f58: nodes with no direct path are probed over the bus (through hubs)
    reg: Registry,
    verbose: bool,
    failed: Mutex<BTreeMap<String, String>>,
}

impl Headless {
    /// Keys + secrets at [`fleet_dir`], state at [`state_dir`], hosts from `config.toml`.
    pub fn open(verbose: bool) -> Result<Headless, CtlError> {
        arm_deadline(); // f58
        let reg = Registry::load_default().map_err(|e| CtlError::Other(format!("config: {e}")))?;
        let keys = fleet_dir();
        let direct = Arc::new(DirectLink::new());
        let socket = mmux_core::connector::local::socket_candidates().into_iter().next().unwrap_or_else(|| PathBuf::from("/nonexistent/mmuxd.sock"));
        let bus = Arc::new(BusLink::new(socket));
        let link: Arc<dyn FleetLink> = Arc::new(MultiLink { direct: direct.clone(), bus: bus.clone() }); // f58
        let ctl = Controller::new(link, Arc::new(FileKeyProvider::new(keys.clone())), Arc::new(FileSecrets::new(keys)), &state_dir())?;
        // [hosts.<name>] labels = [...] (mmux fleet label overrides win)
        let mut labels = BTreeMap::new();
        for h in reg.hosts() {
            if let Some(arr) = h.table.get("labels").and_then(|l| l.as_array()) {
                labels.insert(h.name.clone(), arr.iter().filter_map(|v| v.as_str()).map(str::to_owned).collect::<BTreeSet<_>>());
            }
        }
        let control = std::env::var("MMUX_FLEET_CONTROL").ok().filter(|c| !c.is_empty());
        ctl.set_config(CtlConfig { control, labels, ..CtlConfig::default() });
        Ok(Headless { ctl, direct, bus, reg, verbose, failed: Mutex::new(BTreeMap::new()) }) // f58
    }

    /// Connect `nodes` (concurrently; already connected ones are kept).
    /// Failures are remembered ([`Headless::failures`]) and are not errors:
    /// the controller treats those nodes as unreachable.
    pub async fn connect(&self, nodes: impl IntoIterator<Item = String>) {
        let ui: Ui = if self.verbose || std::env::var_os("MMUX_VERBOSE").is_some() { Arc::new(TerminalUi::new(true)) } else { Arc::new(NullUi) };
        let mut set = tokio::task::JoinSet::new();
        let want: BTreeSet<String> = nodes.into_iter().filter(|n| self.direct.conn(n).is_none()).collect();
        for n in want {
            let h = self.reg.host(&n);
            let connector = match self.reg.connector_for(&h) {
                Ok(c) => c,
                Err(f) => {
                    self.failed.lock().unwrap().insert(n.clone(), f.to_string());
                    continue;
                }
            };
            let ui = ui.clone();
            set.spawn(async move {
                // no bootstrap: fleet commands never install mmuxd (`mmux host test <host>` does)
                let opts = ConnectOpts { client_name: "mmux-fleet".into(), bootstrap: None, reconnect: false, initial_attempts: 1, ..Default::default() };
                let r = tokio::time::timeout(CONNECT_TIMEOUT, HostConn::connect(&n, connector, ui, opts)).await;
                (n, r)
            });
        }
        while let Some(j) = set.join_next().await {
            let Ok((n, r)) = j else { continue };
            match r {
                Ok(Ok(hc)) => self.direct.add(&n, Arc::new(hc)),
                Ok(Err(f)) => {
                    self.failed.lock().unwrap().insert(n, f.to_string());
                }
                Err(_) => {
                    self.failed.lock().unwrap().insert(n, format!("no connection within {}s", CONNECT_TIMEOUT.as_secs()));
                }
            }
        }
        self.probe_bus().await; // f58
    }

    /// f58: a node with no direct connection may still answer over the bus (the local daemon's
    /// links, through hubs and the Mac relay): one `mmux.fleet.facts` request each marks it
    /// reachable for the controller (`BusLink::reachable`), so plan/install/status reach it.
    async fn probe_bus(&self) {
        let failed: Vec<String> = self.failed.lock().unwrap().keys().cloned().collect();
        let mut set = tokio::task::JoinSet::new();
        for n in failed {
            let bus = self.bus.clone();
            set.spawn(async move {
                let ok = matches!(tokio::time::timeout(BUS_PROBE, bus.call(&n, "fleet.facts", serde_json::json!({}))).await, Ok(Ok(_)));
                (n, ok)
            });
        }
        while let Some(Ok((n, ok))) = set.join_next().await {
            if ok {
                self.failed.lock().unwrap().remove(&n);
            }
        }
    }

    /// Connect every roster machine.
    pub async fn connect_roster(&self) {
        let nodes: Vec<String> = self.ctl.roster().map(|r| r.1.machines.keys().cloned().collect()).unwrap_or_default();
        self.connect(nodes).await;
    }

    /// node → why it could not be connected.
    pub fn failures(&self) -> BTreeMap<String, String> { self.failed.lock().unwrap().clone() }

    /// Print the connect failures (stderr).
    pub fn warn_failures(&self, noun: &str) {
        for (n, e) in self.failures() {
            eprintln!("mmux {noun}: {n} is unreachable: {e} (is mmuxd installed there? `mmux host test {n}`)");
        }
    }

    /// Close every connection.
    pub fn close(&self) {
        for n in self.direct.reachable() {
            if let Some(c) = self.direct.conn(&n) {
                c.close();
            }
        }
    }
}

/// A tokio runtime for one command; `Err` = exit 1.
pub fn runtime() -> Result<tokio::runtime::Runtime, i32> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| {
        eprintln!("mmux: runtime: {e}");
        ERROR
    })
}

// ------------------------------------------------------------------ stdin

/// Is stdin a terminal?
pub fn stdin_tty() -> bool { std::io::stdin().is_terminal() }

/// Ask `question [y/N]` on the terminal: true only for y / yes. Never called
/// without a tty (a pipe or /dev/null is never an answer).
pub fn confirm(question: &str) -> bool {
    use std::io::Write;
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// A secret value from stdin: on a tty one line without echo, else all of
/// stdin; one trailing newline is dropped.
pub fn read_secret(prompt: &str) -> std::io::Result<String> {
    let mut s = String::new();
    if stdin_tty() {
        eprint!("{prompt}");
        let fd = libc::STDIN_FILENO;
        // SAFETY: plain termios calls on stdin with a zeroed struct filled by tcgetattr.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        let have = unsafe { libc::tcgetattr(fd, &mut t) } == 0;
        if have {
            let mut quiet = t;
            quiet.c_lflag &= !libc::ECHO;
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
        }
        let r = std::io::stdin().read_line(&mut s);
        if have {
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) };
        }
        eprintln!();
        r?;
    } else {
        std::io::stdin().read_to_string(&mut s)?;
    }
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    Ok(s)
}

/// Wall clock (ms).
pub fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

/// `abcdef12…` → `abcdef12`.
pub fn short(t: &str) -> &str { &t[..t.len().min(8)] }
