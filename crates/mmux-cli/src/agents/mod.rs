//! `mmux agents` (harness/agents/CONTRACTS.md §3, §6, §13.5; a13 hooks, a14 the rest).
//!
//! ```text
//! mmux agents ls [--json] [--host H]… [--direct]
//!     app's ctl socket answers ─▶ `ctl agents` aggregate (rows filtered by --host)
//!     else ─▶ local daemon (if its socket exists) + config.toml hosts, like `mmux ls`
//!             agent.list each (no `agents` cap / UnknownMethod ─▶ legacy pane.label.list)
//!     ─▶ merge, blocked first ─▶ STATE APP MACHINE SESSION PANE AGE DETAIL | JSON array
//! mmux agents json …                   = ls --json
//! mmux agents watch [--json] [--host H]…   agent.state on the same hosts, one line per change, reconnects
//! mmux agents report --from claude|codex [--state S] [--ended] [--event E] [--detail D] [JSON]
//!     (hooks) JSON = last argv (Codex notify) else stdin ─▶ hooks::map_event
//!     ─▶ agent.report{pane: $MMUX_PANE} on $MMUXD_SOCKET. Silent on stdout, always exit 0, ≤ 300 ms (200 ms budget).
//!     no $MMUX_PANE, or no daemon answered ─▶ OSC 7501 to the agent's terminal (/dev/tty, else the
//!     nearest ancestor's tty; tmux / screen DCS-wrapped): through ssh it reaches the pane on the other
//!     end, whose mmuxd reads it. MMUX_AGENTS_TTY=0 turns that off.
//! mmux agents hooks install|uninstall|status [claude|codex] [--dry-run]
//! ```

pub mod hooks;
#[path = "../agents_sessions.rs"]
pub mod sessions; // f52: agent-session verbs (§17)

use std::{
    io::{IsTerminal, Read, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mmux_core::{
    bootstrap::BootstrapOpts,
    conn::{ConnError, ConnState, ConnectOpts, HostConn},
    connector::{ui::TerminalUi, Registry, Ui},
};
use mmux_proto::{
    agents::{m as am, t as at, AgentInfo, AgentReportParams, AgentSource, AgentState},
    error::ErrorCode,
    events::Topic,
    handshake::caps,
    ids::{PaneId, SessionId},
    labels::{m as lm, t as lt, PaneLabels},
    methods::{m, Empty},
    model::Session,
};
use serde_json::{json, Value};

const USAGE: &str = "\
usage: mmux agents <verb>
  ls [--json] [--host H]… [--direct]   coding agents on every machine, blocked first
                                       (the app's view when it runs; --direct asks each host)
  json [--host H]…                     = ls --json
  watch [--json] [--host H]…           one line per state change, across machines; reconnects
                                       (--node N = --host N; --all-nodes: every machine, the default)
  report --from claude|codex [--state S] [--ended] [--event E] [--detail D] [JSON]
                                       (agent hooks, inside a pane) tell this pane's mmuxd;
                                       JSON = last argument, else stdin; never fails
  hooks install|uninstall|status [claude|codex] [--dry-run]
                                       wire Claude Code / Codex hooks to `report`";

/// `report` gives up after this (the hook must never slow the agent down).
const REPORT_BUDGET: Duration = Duration::from_millis(200);
/// A SessionStart report also fetches the apps' start context, once per session: it may take this
/// long (the installed hooks' timeout is 3 s).
const START_BUDGET: Duration = Duration::from_millis(1_500);
/// Of [`REPORT_BUDGET`], at most this long waiting for stdin.
const STDIN_BUDGET: Duration = Duration::from_millis(100);
/// Hook payloads larger than this are dropped (no report).
const STDIN_MAX: u64 = 8 << 20;
/// One host's connect + list in `ls`.
const HOST_TIMEOUT: Duration = Duration::from_secs(20);

/// `args` start after `agents`. Exit code.
pub fn run(args: &[String]) -> i32 {
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("hooks") => hooks::run(rest),
        Some("report") => report(rest),
        Some("ls") if sessions::wants(rest) => with_rt(|| sessions::ls(rest, false)), // f52
        Some("json") if sessions::wants(rest) => with_rt(|| sessions::ls(rest, true)), // f52
        Some("sessions") => with_rt(|| sessions::ls(rest, false)), // f52
        Some("watch") if sessions::wants(rest) => with_rt(|| sessions::watch(rest)), // f52
        Some("tag") => with_rt(|| sessions::tag(rest)), // f52
        Some("release") => with_rt(|| sessions::release(rest)), // f52
        Some("events") => with_rt(|| sessions::events(rest)), // f52
        Some("ls") => with_rt(|| ls(rest, false)),
        Some("json") => with_rt(|| ls(rest, true)),
        Some("watch") => with_rt(|| watch(rest)),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}\n{}", sessions::USAGE); // f52
            0
        }
        Some(v) => {
            eprintln!("mmux agents: unknown verb `{v}`\n{USAGE}\n{}", sessions::USAGE); // f52
            2
        }
        None => {
            eprintln!("{USAGE}");
            2
        }
    }
}

fn with_rt<F: std::future::Future<Output = i32>>(f: impl FnOnce() -> F) -> i32 {
    match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt.block_on(f()),
        Err(e) => {
            eprintln!("mmux agents: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------- report

/// `mmux agents report …`: always 0, nothing on stdout.
fn report(args: &[String]) -> i32 {
    let t0 = Instant::now();
    let verbose = std::env::var_os("MMUX_VERBOSE").is_some();
    let say = |m: &str| {
        if verbose {
            eprintln!("mmux agents report: {m}");
        }
    };
    let r = match parse_report(args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux agents report: {e}");
            return 0;
        }
    };
    if r.help {
        println!("{USAGE}");
        return 0;
    }
    let pane = std::env::var("MMUX_PANE").ok().and_then(|p| p.trim().parse::<PaneId>().ok());
    let Some(mut params) = r.params(|| read_stdin(STDIN_BUDGET)) else {
        say("nothing to report");
        return 0;
    };
    // Not in an mmux pane of this machine (e.g. at the other end of `ssh`): the terminal carries it.
    let Some(pane) = pane else {
        say("not inside an mmux pane ($MMUX_PANE): OSC 7501 to the terminal");
        tty_report(&params, &say);
        return 0;
    };
    params.pane = pane;
    // a new session (Claude Code / Codex SessionStart): what the apps on this machine want it to know
    let start = params.event.as_deref() == Some("SessionStart");
    let sock = mmuxd::open::cli_socket();
    let left = (if start { START_BUDGET } else { REPORT_BUDGET }).saturating_sub(t0.elapsed());
    // f41: finding the fallback terminal may run `ps -A` (~110 ms on a busy Mac). Started after half
    // the budget, so a live daemon never pays for it and a hung one is not waited for twice.
    // The thread waits for the outcome: answered → nothing; failed (or half the budget gone) → look.
    let (outcome, rx) = std::sync::mpsc::channel::<bool>();
    let fallback = std::thread::spawn(move || match rx.recv_timeout(left / 2) {
        Ok(true) => None,
        _ => Some(tty_target()),
    });
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return 0 };
    let sent = rt.block_on(async {
        tokio::time::timeout(left, async {
            let mut c = mmuxd::testclient::TestClient::connect(&sock).await.map_err(|e| format!("{}: {e}", sock.display()))?;
            c.hello().await.map_err(|e| e.message)?;
            let a = c.call::<am::AgentReport>(&params).await.map_err(|e| e.to_string())?.map_err(|e| e.message)?;
            let context = if start { start_context(&mut c, params.cwd.as_deref()).await } else { None };
            Ok((a, context))
        })
        .await
        .map_err(|_| "timed out".to_string())
        .and_then(|r| r)
    });
    let _ = outcome.send(sent.is_ok()); // f41
    match sent {
        Ok((a, context)) => {
            say(&format!("{} {} ({})", a.app, a.state.as_str(), a.source.as_str()));
            if let Some(text) = context {
                say(&format!("start context: {} characters", text.chars().count()));
                println!("{}", start_context_output(&text));
            }
        }
        Err(e) => {
            say(&format!("{e}: OSC 7501 to the terminal"));
            let target = fallback.join().ok().flatten().unwrap_or_else(tty_target); // f41
            tty_write(&params, target, &say);
        }
    }
    0
}

/// The apps' start-of-session context from the daemon (`agents.context.get`) for a session started
/// in `cwd` (the hook's: an app may say something else per dir); `None`: none, or an old daemon.
/// Never fails the hook.
async fn start_context(c: &mut mmuxd::testclient::TestClient, cwd: Option<&str>) -> Option<String> {
    let p = match cwd.filter(|c| c.starts_with('/')) {
        Some(cwd) => serde_json::json!({"cwd": cwd}),
        None => serde_json::json!({}),
    };
    let v = c.call_raw("agents.context.get", mmux_proto::value::to_value(&p).ok()?).await.ok()?.ok()?;
    let v: serde_json::Value = mmux_proto::value::from_value(&v).ok()?;
    v.get("text").and_then(serde_json::Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned)
}

/// What a SessionStart hook prints so the agent gets `text` as context, the same JSON for Claude
/// Code and Codex (`hookSpecificOutput.additionalContext`; code.claude.com/docs/en/hooks,
/// learn.chatgpt.com/docs/hooks).
pub fn start_context_output(text: &str) -> String {
    serde_json::json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}).to_string()
}

/// The report as OSC 7501 on the agent's terminal: `/dev/tty`, else the tty of
/// the nearest ancestor that has one (Claude Code runs hooks without a
/// controlling terminal; the agent itself has one). Wrapped for tmux (`$TMUX`)
/// or GNU screen (`$STY`). Best effort, silent.
fn tty_report(p: &AgentReportParams, say: &dyn Fn(&str)) { tty_write(p, tty_target(), say) }

/// f41: where [`tty_report`] writes: `/dev/tty` if it opens, else the nearest ancestor's terminal
/// (with the pid it came from); `None`: disabled (`MMUX_AGENTS_TTY=0`) or no terminal.
type TtyTarget = Option<(String, Option<u32>)>;

fn tty_target() -> TtyTarget {
    if std::env::var("MMUX_AGENTS_TTY").is_ok_and(|v| v == "0") {
        return None;
    }
    if std::fs::OpenOptions::new().write(true).open("/dev/tty").is_ok() {
        return Some(("/dev/tty".into(), None));
    }
    let mut pid = std::os::unix::process::parent_id();
    let mut ps_table = None;
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        let (tty, ppid) = proc_tty(pid, &mut ps_table);
        if let Some(t) = tty.filter(|t| !matches!(t.as_str(), "?" | "??")) {
            return Some((if t.starts_with("/dev/") { t } else { format!("/dev/{t}") }, Some(pid)));
        }
        match ppid {
            Some(pp) => pid = pp,
            None => break,
        }
    }
    None
}

/// The OSC 7501 report written to `target` ([`tty_target`]). Best effort, silent.
fn tty_write(p: &AgentReportParams, target: TtyTarget, say: &dyn Fn(&str)) {
    let Some((path, from)) = target else {
        say("no terminal to write to");
        return;
    };
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let state = p.state.unwrap_or(AgentState::Idle);
    let app = p.app.as_deref().filter(|a| a.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))).unwrap_or("agent");
    let tmux = set("TMUX");
    let seq = hooks::osc_bytes(state, app, p.ended, tmux, !tmux && set("STY"));
    if std::fs::OpenOptions::new().write(true).open(&path).and_then(|mut f| f.write_all(&seq)).is_ok() {
        say(&match from {
            Some(pid) => format!("wrote {path} (pid {pid})"),
            None => format!("wrote {path}"),
        });
    }
}

/// pid → (tty, ppid) for every process, from one `ps -A` (macOS, BSD).
type PsTable = std::collections::HashMap<u32, (Option<String>, Option<u32>)>;

/// The terminal and parent of `pid`: from `/proc/<pid>/fd/{0,1,2}` and
/// `/proc/<pid>/stat` where there is a `/proc` (Linux; BusyBox `ps` has no
/// `-p`), else from one `ps -A -o pid=,ppid=,tty=` read on first use (macOS, BSD):
/// two `ps` spawns per ancestor took the hook well past [`REPORT_BUDGET`] on a slow Mac.
fn proc_tty(pid: u32, ps_table: &mut Option<PsTable>) -> (Option<String>, Option<u32>) {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // pid (comm) state ppid …: comm may hold spaces and parens
        let ppid = stat.rsplit_once(") ").and_then(|(_, r)| r.split_whitespace().nth(1)?.parse().ok());
        let tty = (0..3).find_map(|fd| {
            let l = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()?;
            let l = l.to_string_lossy().into_owned();
            (l.starts_with("/dev/pts/") || (l.starts_with("/dev/tty") && l.len() > "/dev/tty".len())).then_some(l)
        });
        return (tty, ppid);
    }
    let table = ps_table.get_or_insert_with(|| {
        let Ok(o) = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid=,tty="]).stderr(std::process::Stdio::null()).output() else {
            return PsTable::new();
        };
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let pid = f.next()?.parse().ok()?;
                let ppid = f.next().and_then(|p| p.parse().ok());
                Some((pid, (f.next().map(str::to_string), ppid)))
            })
            .collect()
    });
    table.get(&pid).cloned().unwrap_or((None, None))
}

#[derive(Default)]
struct ReportArgs {
    from: Option<String>,
    state: Option<AgentState>,
    ended: bool,
    event: Option<String>,
    detail: Option<String>,
    /// JSON payload from argv (Codex `notify` appends it as the last argument).
    payload: Option<Value>,
    help: bool,
}

fn parse_report(args: &[String]) -> Result<ReportArgs, String> {
    let mut r = ReportArgs::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut val = |name: &str| inline.clone().or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"));
        match flag {
            "--from" | "--app" => r.from = Some(val(flag)?),
            "--state" => {
                let s = val(flag)?;
                r.state = Some(AgentState::parse(&s).ok_or(format!("bad state `{s}` (working, blocked, idle, done)"))?);
            }
            "--event" => r.event = Some(val(flag)?),
            "--detail" => r.detail = Some(val(flag)?),
            "--ended" => r.ended = true,
            "-h" | "--help" => r.help = true,
            _ if a.trim_start().starts_with('{') => r.payload = serde_json::from_str(a).ok(),
            _ => match AgentState::parse(a) {
                Some(s) if r.state.is_none() => r.state = Some(s),
                _ => return Err(format!("unexpected `{a}`")),
            },
        }
    }
    Ok(r)
}

impl ReportArgs {
    /// The report to send; `stdin` is read only when the hook JSON is needed.
    fn params(self, stdin: impl FnOnce() -> Option<Vec<u8>>) -> Option<AgentReportParams> {
        if self.state.is_some() || self.ended {
            return Some(AgentReportParams {
                state: self.state,
                ended: self.ended,
                app: self.from,
                event: self.event,
                detail: self.detail,
                ..Default::default()
            });
        }
        let app = self.from?;
        let payload = match self.payload {
            Some(p) => p,
            None => serde_json::from_slice(&stdin()?).ok()?,
        };
        let mut p = hooks::map_event(&app, &payload)?;
        if self.detail.is_some() {
            p.detail = self.detail;
        }
        Some(p)
    }
}

/// Stdin to EOF, if it isn't a terminal, within `budget` and [`STDIN_MAX`].
fn read_stdin(budget: Duration) -> Option<Vec<u8>> {
    if std::io::stdin().is_terminal() {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let r = std::io::stdin().lock().take(STDIN_MAX + 1).read_to_end(&mut buf);
        let _ = tx.send(r.ok().filter(|_| buf.len() as u64 <= STDIN_MAX).map(|_| buf));
    });
    rx.recv_timeout(budget).ok().flatten()
}

// ---------------------------------------------------------------- rows

/// One agent on one machine: what `ls` prints and `--json` emits.
#[derive(Debug, Clone, Default)]
struct Row {
    machine: String,
    session: String,
    session_id: Option<String>,
    /// `t7` (or the pane id when the address is unknown).
    pane: String,
    pane_id: Option<String>,
    app: String,
    label: String,
    state: AgentState,
    source: AgentSource,
    age_ms: u64,
    detail: Option<String>,
    cwd: Option<String>,
    pid: Option<u32>,
    legacy: bool,
    /// The remote machine of an agent seen through ssh from this pane.
    via: Option<String>,
    /// watch only.
    prev: Option<AgentState>,
    gone: bool,
}

impl Row {
    fn from_info(machine: &str, a: &AgentInfo, sessions: &Sessions) -> Row {
        let pane = if a.address.is_empty() { a.pane.to_string() } else { a.address.clone() };
        let session = sessions.name(a.session).unwrap_or_else(|| a.session.to_string());
        Row {
            machine: machine.into(),
            session,
            session_id: Some(a.session.to_string()),
            pane,
            pane_id: Some(a.pane.to_string()),
            app: a.app.clone(),
            label: a.label.clone(),
            state: a.state,
            source: a.source,
            age_ms: a.age_ms,
            detail: a.detail.clone(),
            cwd: a.cwd.clone(),
            pid: a.pid,
            via: a.via.clone(),
            ..Default::default()
        }
    }

    /// Legacy daemon (labels only): the pane's OSC agent status.
    fn from_labels(machine: &str, p: &PaneLabels, sessions: &Sessions) -> Option<Row> {
        let st = p.agent_status.as_ref()?;
        let app = st.app.clone().unwrap_or_else(|| "agent".into());
        let s = sessions.of_pane(p.pane);
        Some(Row {
            machine: machine.into(),
            session: s.map(|s| s.name.clone()).unwrap_or_default(),
            session_id: s.map(|s| s.id.to_string()),
            pane: if p.address.is_empty() { p.pane.to_string() } else { p.address.clone() },
            pane_id: Some(p.pane.to_string()),
            label: app.clone(),
            app,
            state: st.state,
            source: AgentSource::Osc,
            age_ms: now_ms().saturating_sub(st.at),
            pid: p.pid,
            legacy: true,
            ..Default::default()
        })
    }

    /// A row of the app's `ctl agents` (mmux-model AgentRow, serialized).
    fn from_app(v: &Value) -> Option<Row> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
        let state = AgentState::parse(v.get("state")?.as_str()?)?;
        let pane_id = v.get("pane").and_then(|p| p.get("pane_id").and_then(Value::as_str).or_else(|| p.as_str())).map(str::to_string);
        let age_ms = v.get("age_ms").and_then(Value::as_u64).or_else(|| {
            let (now, since) = (v.get("now_ms").and_then(Value::as_u64)?, v.get("since_ms").and_then(Value::as_u64)?);
            Some(now.saturating_sub(since))
        });
        Some(Row {
            machine: s("machine").or_else(|| s("host")).unwrap_or_default(),
            session: s("session_name").or_else(|| v.get("session").and_then(Value::as_str).map(str::to_string)).unwrap_or_default(),
            session_id: v.get("session").and_then(Value::as_str).map(str::to_string),
            pane: s("address").or_else(|| pane_id.clone()).unwrap_or_default(),
            pane_id,
            app: s("app").unwrap_or_default(),
            label: s("label").unwrap_or_default(),
            state,
            source: v.get("source").and_then(Value::as_str).map_or(AgentSource::Process, source_of),
            age_ms: age_ms.unwrap_or(0),
            detail: s("detail"),
            cwd: s("cwd"),
            pid: v.get("pid").and_then(Value::as_u64).map(|p| p as u32),
            legacy: v.get("legacy").and_then(Value::as_bool).unwrap_or(false),
            via: s("via"),
            ..Default::default()
        })
    }

    fn json(&self, watch: bool) -> Value {
        let mut j = json!({
            "machine": self.machine, "session": self.session, "session_id": self.session_id,
            "pane": self.pane, "pane_id": self.pane_id, "app": self.app, "label": self.label,
            "state": self.state.as_str(), "source": self.source.as_str(), "age_ms": self.age_ms,
            "detail": self.detail, "cwd": self.cwd, "pid": self.pid, "legacy": self.legacy,
        });
        if let Some(v) = &self.via {
            j["via"] = json!(v);
        }
        if watch {
            j["prev"] = json!(self.prev.map(AgentState::as_str));
            j["gone"] = json!(self.gone);
        }
        j
    }
}

fn source_of(s: &str) -> AgentSource {
    match s {
        "osc" => AgentSource::Osc,
        "hook" => AgentSource::Hook,
        "screen" => AgentSource::Screen,
        _ => AgentSource::Process,
    }
}

/// Blocked (needs you) first, then working, done, idle.
fn rank(s: AgentState) -> u8 {
    match s {
        AgentState::Blocked => 0,
        AgentState::Working => 1,
        AgentState::Done => 2,
        AgentState::Idle => 3,
    }
}

fn sort_rows(rows: &mut [Row]) {
    let addr = |p: &str| p.strip_prefix('t').and_then(|n| n.parse::<u64>().ok()).unwrap_or(u64::MAX);
    rows.sort_by(|a, b| {
        (rank(a.state), &a.machine, &a.session, addr(&a.pane), &a.pane).cmp(&(rank(b.state), &b.machine, &b.session, addr(&b.pane), &b.pane))
    });
}

fn age(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn table(rows: &[Row]) -> String {
    let head = ["STATE", "APP", "MACHINE", "SESSION", "PANE", "AGE", "DETAIL"];
    let cells: Vec<[String; 7]> = rows
        .iter()
        .map(|r| {
            let detail = r.detail.clone().or_else(|| r.cwd.clone()).unwrap_or_default();
            let detail = if r.legacy { format!("{detail} (limited detection: update mmuxd)").trim().to_string() } else { detail };
            [r.state.as_str().into(), r.app.clone(), r.machine.clone(), r.session.clone(), r.pane.clone(), age(r.age_ms), detail.replace(['\n', '\r'], " ")]
        })
        .collect();
    let mut w = head.map(str::len);
    for c in &cells {
        for (i, x) in c.iter().enumerate() {
            w[i] = w[i].max(x.chars().count());
        }
    }
    let line = |c: &[String]| {
        let mut s = String::new();
        for (i, x) in c.iter().enumerate() {
            if i + 1 == c.len() {
                s.push_str(x);
            } else {
                s.push_str(&format!("{x:<width$}  ", width = w[i]));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    let mut out = line(&head.map(String::from));
    for c in &cells {
        out.push_str(&line(c));
    }
    out
}

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

// ---------------------------------------------------------------- hosts

/// Session names of one host (refreshed when an unknown session shows up).
#[derive(Default, Clone)]
struct Sessions(Vec<Session>);

impl Sessions {
    async fn load(hc: &HostConn) -> Sessions { Sessions(hc.call::<m::SessionList>(&Empty {}).await.map(|r| r.sessions).unwrap_or_default()) }
    fn name(&self, id: SessionId) -> Option<String> { self.0.iter().find(|s| s.id == id).map(|s| s.name.clone()) }
    fn of_pane(&self, p: PaneId) -> Option<&Session> { self.0.iter().find(|s| s.panes.contains(&p)) }
}

struct HostArgs {
    json: bool,
    direct: bool,
    hosts: Vec<String>,
}

fn parse_hosts(args: &[String], json: bool) -> Result<HostArgs, String> {
    let mut h = HostArgs { json, direct: false, hosts: vec![] };
    let mut all_nodes = false; // f55
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => h.json = true,
            "--direct" => h.direct = true,
            "--host" | "-H" => h.hosts.push(it.next().ok_or("--host needs a name")?.clone()),
            x if x.starts_with("--host=") => h.hosts.push(x["--host=".len()..].to_string()),
            "--node" => h.hosts.push(it.next().ok_or("--node needs a name")?.clone()), // f55: = --host
            "--all-nodes" => all_nodes = true, // f55: every machine (the default)
            x => return Err(format!("unexpected `{x}`")),
        }
    }
    if all_nodes && !h.hosts.is_empty() { // f55
        return Err("--all-nodes and --host/--node name different machines: pass one".into()); // f55
    } // f55
    Ok(h)
}

/// The hosts to ask: `--host`s, else the local daemon (only if its socket is
/// there: listing must not start a daemon) + every config.toml host.
fn host_set(reg: &Registry, only: &[String]) -> Vec<String> {
    if !only.is_empty() {
        let mut v = only.to_vec();
        v.dedup();
        return v;
    }
    let mut v = Vec::new();
    if mmux_core::connector::local::socket_candidates().iter().any(|p| p.exists()) {
        v.push("local".to_string());
    }
    for h in reg.hosts() {
        if !v.contains(&h.name) {
            v.push(h.name);
        }
    }
    v
}

async fn connect(reg: &Registry, host: &str, ui: &Ui, reconnect: bool) -> Result<HostConn, String> {
    let h = reg.host(host);
    let connector = reg.connector_for(&h).map_err(|f| f.to_string())?;
    let opts = ConnectOpts { client_name: "mmux-agents".into(), bootstrap: Some(BootstrapOpts::default()), reconnect, ..Default::default() };
    HostConn::connect(host, connector, ui.clone(), opts).await.map_err(|f| f.to_string())
}

fn has_agents(hc: &HostConn) -> bool {
    matches!(&*hc.state().borrow(), ConnState::Connected(w) if w.has_cap(caps::AGENTS))
}

/// Every agent on one connected host (legacy path for old daemons, §3).
async fn host_rows(name: &str, hc: &HostConn) -> Result<Vec<Row>, String> {
    let sessions = Sessions::load(hc).await;
    if has_agents(hc) {
        match hc.call::<am::AgentList>(&Empty {}).await {
            Ok(l) => return Ok(l.agents.iter().map(|a| Row::from_info(name, a, &sessions)).collect()),
            Err(ConnError::Rpc(e)) if e.code == ErrorCode::UnknownMethod => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    match hc.call::<lm::PaneLabelList>(&Empty {}).await {
        Ok(l) => Ok(l.panes.iter().filter_map(|p| Row::from_labels(name, p, &sessions)).collect()),
        Err(ConnError::Rpc(e)) if e.code == ErrorCode::UnknownMethod => Err("mmuxd too old for agent tracking; update it".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn ui() -> Ui { Arc::new(TerminalUi::new(std::env::var_os("MMUX_VERBOSE").is_some())) }

// ---------------------------------------------------------------- ls

async fn ls(args: &[String], json_alias: bool) -> i32 {
    let a = match parse_hosts(args, json_alias) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("mmux agents ls: {e}\n{USAGE}");
            return 2;
        }
    };
    // §13.5: the app's aggregate when it answers
    if !a.direct {
        let sock = crate::app::default_socket();
        if sock.exists() {
            if let Ok(v) = tokio::task::spawn_blocking(move || crate::app::ctl_call(&sock, "agents", json!({}))).await.unwrap_or_else(|e| Err(anyhow::anyhow!("{e}"))) {
                let mut rows: Vec<Row> = v.get("agents").and_then(Value::as_array).into_iter().flatten().filter_map(Row::from_app).collect();
                if !a.hosts.is_empty() {
                    rows.retain(|r| a.hosts.contains(&r.machine));
                }
                return print_rows(rows, a.json);
            }
        }
    }
    let reg = match Registry::load_default() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("mmux agents: config: {e}");
            return 1;
        }
    };
    let hosts = host_set(&reg, &a.hosts);
    let ui = ui();
    let tasks: Vec<_> = hosts
        .iter()
        .map(|h| {
            let (reg, ui, h) = (reg.clone(), ui.clone(), h.clone());
            tokio::spawn(async move {
                let r = tokio::time::timeout(HOST_TIMEOUT, async {
                    let hc = connect(&reg, &h, &ui, false).await?;
                    let r = host_rows(&h, &hc).await;
                    hc.close();
                    r
                })
                .await
                .unwrap_or_else(|_| Err("timed out".into()));
                (h, r)
            })
        })
        .collect();
    let (mut rows, mut failed) = (Vec::new(), 0);
    for t in tasks {
        match t.await {
            Ok((_, Ok(r))) => rows.extend(r),
            Ok((h, Err(e))) => {
                failed += 1;
                eprintln!("mmux agents: {h}: {e}");
            }
            Err(e) => {
                failed += 1;
                eprintln!("mmux agents: {e}");
            }
        }
    }
    let code = print_rows(rows, a.json);
    if failed > 0 && failed == hosts.len() {
        1
    } else {
        code
    }
}

/// Drop a row seen through ssh (`via` = host) when that host lists the same app
/// itself: the same agent twice; the remote daemon's row wins (mmux-model
/// `AgentsModel::shadowed`, same rule).
fn dedupe(rows: &mut Vec<Row>) {
    let short = |h: &str| h.split('.').next().unwrap_or(h).to_ascii_lowercase();
    let own: Vec<(String, String)> = rows.iter().filter(|r| r.via.is_none()).map(|r| (short(&r.machine), r.app.clone())).collect();
    rows.retain(|r| r.via.as_deref().is_none_or(|v| !own.iter().any(|(m, a)| *m == short(v) && *a == r.app && short(&r.machine) != *m)));
}

fn print_rows(mut rows: Vec<Row>, as_json: bool) -> i32 {
    dedupe(&mut rows);
    sort_rows(&mut rows);
    let out = if as_json {
        Value::Array(rows.iter().map(|r| r.json(false)).collect()).to_string() + "\n"
    } else if rows.is_empty() {
        "no agents\n".to_string()
    } else {
        table(&rows)
    };
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(out.as_bytes()).and_then(|_| o.flush());
    0
}

// ---------------------------------------------------------------- watch

async fn watch(args: &[String]) -> i32 {
    let a = match parse_hosts(args, false) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("mmux agents watch: {e}\n{USAGE}");
            return 2;
        }
    };
    let reg = match Registry::load_default() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("mmux agents: config: {e}");
            return 1;
        }
    };
    let hosts = host_set(&reg, &a.hosts);
    if hosts.is_empty() {
        eprintln!("mmux agents watch: no machines (no local daemon, no hosts in config.toml)");
        return 1;
    }
    let ui = ui();
    let out = Arc::new(Mutex::new(()));
    let (ready_tx, mut ready_rx) = tokio::sync::mpsc::channel::<(String, bool)>(hosts.len());
    for h in &hosts {
        let (reg, ui, h, out, ready) = (reg.clone(), ui.clone(), h.clone(), out.clone(), ready_tx.clone());
        tokio::spawn(watch_host(reg, ui, h, a.json, out, ready));
    }
    drop(ready_tx);
    let mut up = Vec::new();
    let mut seen = 0;
    while seen < hosts.len() {
        match ready_rx.recv().await {
            Some((h, ok)) => {
                seen += 1;
                if ok {
                    up.push(h);
                }
            }
            None => break,
        }
    }
    eprintln!("mmux agents: watching {} of {} machine(s): {}", up.len(), hosts.len(), up.join(", "));
    std::future::pending::<i32>().await
}

/// One host, forever: connect (retrying), subscribe, print every change.
/// The first attempt's outcome goes to `ready`.
async fn watch_host(reg: Arc<Registry>, ui: Ui, host: String, json: bool, out: Arc<Mutex<()>>, ready: tokio::sync::mpsc::Sender<(String, bool)>) {
    let mut ready = Some(ready);
    let mut delay = Duration::from_secs(2);
    let hc = loop {
        match connect(&reg, &host, &ui, true).await {
            Ok(hc) => break hc,
            Err(e) => {
                eprintln!("mmux agents: {host}: {e}; retrying in {}s", delay.as_secs());
                if let Some(r) = ready.take() {
                    let _ = r.send((host.clone(), false)).await;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        }
    };
    let full = has_agents(&hc);
    let topic = if full { at::AgentStateChanged::NAME } else { lt::PaneAgentStatus::NAME };
    let mut events = hc.events();
    if let Err(e) = hc.subscribe(&[topic.to_string()]).await {
        eprintln!("mmux agents: {host}: subscribe: {e}");
    }
    if let Some(r) = ready.take() {
        let _ = r.send((host.clone(), true)).await;
    }
    // connection state changes on stderr
    let mut st = hc.state();
    let h2 = host.clone();
    tokio::spawn(async move {
        while st.changed().await.is_ok() {
            match &*st.borrow_and_update() {
                ConnState::Reconnecting { reason, .. } => eprintln!("mmux agents: {h2}: reconnecting ({reason})"),
                ConnState::Connected(_) => eprintln!("mmux agents: {h2}: connected"),
                ConnState::Failed(f) => eprintln!("mmux agents: {h2}: {f}"),
                _ => {}
            }
        }
    });
    let mut sessions = Sessions::load(&hc).await;
    loop {
        let ev = match events.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let row = if ev.topic == topic && full {
            let Ok(e) = ev.decode::<at::AgentStateChanged>() else { continue };
            if sessions.name(e.agent.session).is_none() {
                sessions = Sessions::load(&hc).await;
            }
            let mut r = Row::from_info(&host, &e.agent, &sessions);
            r.prev = e.prev;
            r.gone = e.gone;
            r
        } else if ev.topic == topic {
            let Ok(p) = ev.decode::<lt::PaneAgentStatus>() else { continue };
            if sessions.of_pane(p.pane).is_none() {
                sessions = Sessions::load(&hc).await;
            }
            match Row::from_labels(&host, &p, &sessions) {
                Some(r) => r,
                None => continue,
            }
        } else {
            continue;
        };
        let line = if json { row.json(true).to_string() } else { watch_line(&row) };
        let _g = out.lock().unwrap();
        let mut o = std::io::stdout().lock();
        if writeln!(o, "{line}").and_then(|_| o.flush()).is_err() {
            std::process::exit(0); // stdout closed (`| head`)
        }
    }
}

fn watch_line(r: &Row) -> String {
    let state = if r.gone { "gone".to_string() } else { r.state.as_str().to_string() };
    let change = match r.prev {
        Some(p) if !r.gone => format!("{} → {state}", p.as_str()),
        _ => state,
    };
    let detail = r.detail.clone().unwrap_or_default().replace(['\n', '\r'], " ");
    format!("{}  {change:<18}  {}  {}  {}  {}  {detail}", clock(), r.app, r.machine, r.session, r.pane).trim_end().to_string()
}

/// Local wall clock `HH:MM:SS`.
fn clock() -> String {
    let t = (now_ms() / 1000) as libc::time_t;
    // SAFETY: localtime_r writes only into `tm`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "--:--:--".into();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(machine: &str, app: &str, via: Option<&str>) -> Row { Row { machine: machine.into(), app: app.into(), via: via.map(Into::into), ..Default::default() } }

    /// `ls --direct` merges machines: a local pane's `ssh atlas claude` and atlas's
    /// own claude are one agent (atlas's row); another app or an unlisted host stays.
    #[test]
    fn same_agent_through_ssh_listed_once() {
        let mut rows = vec![row("local", "claude", Some("atlas.lan")), row("atlas", "claude", None), row("local", "codex", Some("atlas")), row("local", "claude", Some("forge"))];
        dedupe(&mut rows);
        let got: Vec<(String, String, Option<String>)> = rows.into_iter().map(|r| (r.machine, r.app, r.via)).collect();
        assert_eq!(
            got,
            vec![("atlas".into(), "claude".into(), None), ("local".into(), "codex".into(), Some("atlas".into())), ("local".into(), "claude".into(), Some("forge".into()))]
        );
    }
}
