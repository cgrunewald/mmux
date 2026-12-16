//! f52: `mmux agents` agent-session verbs (harness/apps/CONTRACTS.md §17, §18.5).
//!
//! ```text
//! mmux agents ls --sessions | --tag k=v | --harness H | --state S | --started-by K | --controller APP
//!     [--node N]… | [--all-nodes]  [--json]
//!     each machine (config.toml hosts + the local daemon, or --node) ─▶ control socket
//!     `agents.sessions.list{filter}` (the user) ─▶ merge, blocked first
//!     ─▶ MACHINE SESSION HARNESS STATE MODE BY CONTROLLER PANE AGE TAGS | JSON array (record + machine)
//! mmux agents sessions …                     = ls --sessions
//! mmux agents tag <id> k=v… [--rm k]…        `agents.tag{session, set, remove}` (users write bare keys, remove any)
//! mmux agents release <id>                   `agents.release` (human mode → auto, §17.6)
//! mmux agents events <id> [--since N] [--follow]   replay (`agents.events`) then topic `agent.event`
//! mmux agents watch --sessions | <filter>    topic `agent.session`, one line per record change
//! ```
//!
//! `<id>` verbs find the machine that has the session (every machine is asked) unless
//! `--node` names it. Unreachable machines are reported on stderr, never dropped (§18.1).
//! Exit codes (§13): 0 ok, 1 error, 2 usage / bad input, 3 denied, 4 machine unreachable,
//! 5 timeout, 6 no such session.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_core::{
    conn::{ConnError, ConnState, HostConn},
    connector::{Registry, Ui},
};
use mmux_proto::{
    agent_session::{AgentEvent, AgentSession, EventKind, EventsResult, SessionChange, SessionFilter, StartedByKind, TOPIC_EVENT, TOPIC_SESSION},
    agents::AgentState,
    error::{ErrorCode, RpcError},
    fleet::exit,
};
use serde_json::{json, Value};

use super::{age, clock, connect, host_set, now_ms, rank, ui, HOST_TIMEOUT};

/// Generic failure (no §13 code fits).
const ERROR: i32 = 1;

pub const USAGE: &str = "\
  ls --sessions | --tag k[=v] | --harness H | --state S | --started-by app|human|detected | --controller APP
     [--node N]… | --all-nodes  [--json]
                                       agent sessions (§17) on every machine: harness, state, mode,
                                       who started it, the controlling app, tags (filters AND)
  sessions […]                         = ls --sessions
  tag <id> k=v… [--rm k]… [--node N]   set / remove tags on a session (yours: bare keys)
  release <id> [--node N]              give control back to apps after you typed (human mode)
  events <id> [--since N] [--follow] [--json] [--node N]
                                       a session's events in order (replay, then live with --follow)
  watch --sessions | <filter> [--json] one line per session change
  exit: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 5 timeout · 6 no such session";

/// `ls` / `watch` take this path when any session flag is given.
pub fn wants(args: &[String]) -> bool {
    args.iter().any(|a| {
        let f = a.split_once('=').map_or(a.as_str(), |(f, _)| f);
        matches!(f, "--sessions" | "--tag" | "--harness" | "--state" | "--started-by" | "--controller")
    })
}

// ---------------------------------------------------------------- args

#[derive(Debug, Default)]
struct Args {
    json: bool,
    nodes: Vec<String>,
    all_nodes: bool,
    filter: SessionFilter,
    /// Positional words (`<id>`, `k=v`).
    words: Vec<String>,
    rm: Vec<String>,
    follow: bool,
    since: u64,
}

fn parse(args: &[String], verb: &str) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let (flag, inline) = match x.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (x.as_str(), None),
        };
        let mut val = |name: &str| inline.clone().or_else(|| it.next().cloned()).ok_or(format!("{name} needs a value"));
        match flag {
            "--json" => a.json = true,
            "--sessions" => {}
            "--node" | "--host" | "-H" => a.nodes.push(val(flag)?),
            "--all-nodes" => a.all_nodes = true,
            "--tag" if matches!(verb, "ls" | "watch") => {
                let t = val(flag)?;
                let (k, v) = t.split_once('=').unwrap_or((t.as_str(), "*"));
                a.filter.tags.insert(k.to_string(), v.to_string());
            }
            "--harness" if matches!(verb, "ls" | "watch") => a.filter.harness = Some(val(flag)?),
            "--state" if matches!(verb, "ls" | "watch") => {
                let s = val(flag)?;
                a.filter.state = Some(AgentState::parse(&s).ok_or(format!("bad state `{s}` (working, blocked, idle, done)"))?);
            }
            "--started-by" if matches!(verb, "ls" | "watch") => {
                a.filter.started_by = Some(match val(flag)?.as_str() {
                    "app" => StartedByKind::App,
                    "human" => StartedByKind::Human,
                    "detected" => StartedByKind::Detected,
                    k => return Err(format!("bad --started-by `{k}` (app, human, detected)")),
                })
            }
            "--controller" if matches!(verb, "ls" | "watch") => a.filter.controller_app = Some(val(flag)?),
            "--rm" if verb == "tag" => a.rm.push(val(flag)?),
            "--follow" | "-f" if verb == "events" => a.follow = true,
            "--since" if verb == "events" => {
                let s = val(flag)?;
                a.since = s.parse().map_err(|_| format!("bad --since `{s}` (a seq number)"))?;
            }
            _ if x.starts_with('-') => return Err(format!("unexpected `{x}`")),
            _ => a.words.push(x.clone()),
        }
    }
    if a.all_nodes && !a.nodes.is_empty() {
        return Err("--all-nodes and --node name different machines: pass one".into());
    }
    Ok(a)
}

fn usage(verb: &str, e: &str) -> i32 {
    eprintln!("mmux agents {verb}: {e}\nusage: mmux agents <verb>\n{USAGE}");
    exit::USAGE
}

// ---------------------------------------------------------------- errors

/// A failure on one machine, with its §13 exit code.
#[derive(Debug, Clone)]
struct Fail {
    code: i32,
    msg: String,
}

impl Fail {
    fn new(code: i32, msg: impl Into<String>) -> Fail { Fail { code, msg: msg.into() } }

    fn unreachable(e: String) -> Fail { Fail::new(exit::RELAY_DOWN, format!("unreachable: {e}")) }

    fn conn(e: ConnError) -> Fail {
        match e {
            ConnError::Rpc(r) | ConnError::Incompatible(r) => Fail::rpc(&r),
            ConnError::Timeout(w) => Fail::new(exit::TIMEOUT, format!("timed out waiting for {w}")),
            ConnError::Closed(w) => Fail::unreachable(format!("connection closed: {w}")),
            e => Fail::new(ERROR, e.to_string()),
        }
    }

    fn rpc(r: &RpcError) -> Fail {
        let reason = reason_of(r);
        let by_reason = reason.as_deref().map_or(ERROR, crate::apps::ctx::reason_exit);
        let code = if by_reason != ERROR {
            by_reason
        } else {
            match r.code {
                ErrorCode::PermissionDenied => exit::DENIED,
                ErrorCode::NotFound => exit::NO_INSTANCE,
                ErrorCode::InvalidParams => exit::USAGE,
                ErrorCode::RelayDown => exit::RELAY_DOWN,
                ErrorCode::Timeout => exit::TIMEOUT,
                _ => ERROR,
            }
        };
        let msg = if r.code == ErrorCode::UnknownMethod { "mmuxd too old for agent sessions; update it".to_string() } else { r.message.clone() };
        Fail { code, msg: match reason {
            Some(w) => format!("{msg} (reason {w})"),
            None => msg,
        } }
    }
}

fn reason_of(r: &RpcError) -> Option<String> { mp_to_json(r.data.as_ref()?).get("reason")?.as_str().map(str::to_string) }

/// The exit code when every machine failed (the most specific one), else 0.
fn worst(fails: &[Fail], total: usize) -> i32 {
    if total == 0 || fails.len() < total {
        return exit::OK;
    }
    fails.iter().map(|f| f.code).find(|c| *c != ERROR).unwrap_or(ERROR)
}

// ---------------------------------------------------------------- machines

struct Machines {
    reg: Arc<Registry>,
    ui: Ui,
    hosts: Vec<String>,
}

impl Machines {
    fn load(nodes: &[String]) -> Result<Machines, i32> {
        let reg = match Registry::load_default() {
            Ok(r) => Arc::new(r),
            Err(e) => {
                eprintln!("mmux agents: config: {e}");
                return Err(ERROR);
            }
        };
        let hosts = host_set(&reg, nodes);
        if hosts.is_empty() {
            eprintln!("mmux agents: no machines (no local daemon, no hosts in config.toml)");
            return Err(exit::RELAY_DOWN);
        }
        Ok(Machines { reg, ui: ui(), hosts })
    }

    /// `method(params)` on every machine at once, each under [`HOST_TIMEOUT`].
    async fn call_all(&self, method: &str, params: Value) -> Vec<(String, Result<Value, Fail>)> {
        let tasks: Vec<_> = self
            .hosts
            .iter()
            .map(|h| {
                let (reg, ui, h, method, params) = (self.reg.clone(), self.ui.clone(), h.clone(), method.to_string(), params.clone());
                tokio::spawn(async move {
                    let r = tokio::time::timeout(HOST_TIMEOUT, async {
                        let hc = connect(&reg, &h, &ui, false).await.map_err(Fail::unreachable)?;
                        let r = call(&hc, &method, &params).await;
                        hc.close();
                        r
                    })
                    .await
                    .unwrap_or_else(|_| Err(Fail::new(exit::TIMEOUT, "timed out")));
                    (h, r)
                })
            })
            .collect();
        let mut out = Vec::new();
        for t in tasks {
            match t.await {
                Ok(r) => out.push(r),
                Err(e) => out.push((String::new(), Err(Fail::new(ERROR, e.to_string())))),
            }
        }
        out
    }

    /// The machine holding session `id` (`--node`, else whichever answers `agents.sessions.get`),
    /// connected. `Err` = exit code (printed).
    async fn find(&self, verb: &str, id: &str) -> Result<(String, HostConn), i32> {
        let got = self.call_all("agents.sessions.get", json!({"session": id})).await;
        let mut fails = Vec::new();
        for (h, r) in got {
            match r {
                Ok(_) => {
                    return match tokio::time::timeout(HOST_TIMEOUT, connect(&self.reg, &h, &self.ui, false)).await {
                        Ok(Ok(hc)) => Ok((h, hc)),
                        Ok(Err(e)) => Err(report(verb, &h, &Fail::unreachable(e))),
                        Err(_) => Err(report(verb, &h, &Fail::new(exit::TIMEOUT, "timed out"))),
                    };
                }
                Err(f) => fails.push((h, f)),
            }
        }
        // not found anywhere: say why per machine that could not answer
        let mut down = 0;
        for (h, f) in &fails {
            if f.code != exit::NO_INSTANCE {
                down += 1;
                eprintln!("mmux agents {verb}: {h}: {}", f.msg);
            }
        }
        let n = fails.len();
        if down == n && n > 0 {
            return Err(fails.iter().map(|(_, f)| f.code).find(|c| *c != ERROR).unwrap_or(ERROR));
        }
        eprintln!("mmux agents {verb}: no agent session {id} on {}", if self.hosts.len() == 1 { self.hosts[0].clone() } else { format!("any of {} machines", self.hosts.len()) });
        Err(exit::NO_INSTANCE)
    }
}

/// serde JSON ↔ the wire's msgpack value.
fn json_to_mp(v: &Value) -> mmux_proto::Value { mmux_proto::value::to_value(v).unwrap_or(mmux_proto::Value::Nil) }

fn mp_to_json(v: &mmux_proto::Value) -> Value { mmux_proto::value::from_value::<Value>(v).unwrap_or(Value::Null) }

async fn call(hc: &HostConn, method: &str, params: &Value) -> Result<Value, Fail> {
    hc.call_raw(method, json_to_mp(params)).await.map(|v| mp_to_json(&v)).map_err(Fail::conn)
}

fn report(verb: &str, host: &str, f: &Fail) -> i32 {
    eprintln!("mmux agents {verb}: {host}: {}", f.msg);
    f.code
}

fn out(s: &str) -> bool {
    let mut o = std::io::stdout().lock();
    o.write_all(s.as_bytes()).and_then(|_| o.flush()).is_ok()
}

// ---------------------------------------------------------------- ls

/// One session as listed: the record plus the machine (config host) it came from.
fn row_json(machine: &str, s: &AgentSession) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        m.insert("machine".into(), json!(machine));
    }
    v
}

fn by(s: &AgentSession) -> String {
    match (&s.started_by.app, &s.started_by.role) {
        (Some(a), Some(r)) => format!("app:{a}/{r}"),
        (Some(a), None) => format!("app:{a}"),
        _ => s.started_by.kind.as_str().to_string(),
    }
}

fn controller(s: &AgentSession) -> String { s.controller.as_ref().map(|c| format!("{}/{}@{}", c.app, c.role, c.node)).unwrap_or_else(|| "-".into()) }

fn tags(s: &AgentSession) -> String { s.tags.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ") }

fn state_word(s: &AgentSession) -> String {
    match &s.exited {
        Some(e) => format!("exited({})", e.code.map_or("-".into(), |c| c.to_string())),
        None => s.state.as_str().to_string(),
    }
}

fn table(rows: &[(String, AgentSession)]) -> String {
    let head = ["MACHINE", "SESSION", "HARNESS", "STATE", "MODE", "BY", "CONTROLLER", "PANE", "AGE", "TAGS"];
    let now = now_ms();
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|(m, s)| {
            vec![m.clone(), s.id.to_string(), s.harness.clone(), state_word(s), s.mode.as_str().into(), by(s), controller(s), s.address.clone(), age(now.saturating_sub(s.updated_ms)), tags(s)]
        })
        .collect();
    let mut w: Vec<usize> = head.iter().map(|h| h.len()).collect();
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
    let mut o = line(&head.map(String::from));
    for c in &cells {
        o.push_str(&line(c));
    }
    o
}

/// `mmux agents ls <session flags>`.
pub async fn ls(args: &[String], json_alias: bool) -> i32 {
    let a = match parse(args, "ls") {
        Ok(a) => a,
        Err(e) => return usage("ls", &e),
    };
    if let Some(w) = a.words.first() {
        return usage("ls", &format!("unexpected `{w}`"));
    }
    let m = match Machines::load(&a.nodes) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let params = serde_json::to_value(&a.filter).unwrap_or_else(|_| json!({}));
    let mut rows: Vec<(String, AgentSession)> = Vec::new();
    let mut fails = Vec::new();
    for (h, r) in m.call_all("agents.sessions.list", params).await {
        match r.and_then(|v| serde_json::from_value::<Vec<AgentSession>>(v).map_err(|e| Fail::new(ERROR, format!("bad reply: {e}")))) {
            Ok(list) => rows.extend(list.into_iter().map(|s| (h.clone(), s))),
            Err(f) => {
                report("ls", &h, &f);
                fails.push(f);
            }
        }
    }
    // live first, blocked first, then machine and start
    rows.sort_by(|(ma, a), (mb, b)| (a.exited.is_some(), rank(a.state), ma, a.created_ms, a.id.as_str()).cmp(&(b.exited.is_some(), rank(b.state), mb, b.created_ms, b.id.as_str())));
    let text = if a.json || json_alias {
        Value::Array(rows.iter().map(|(m, s)| row_json(m, s)).collect()).to_string() + "\n"
    } else if rows.is_empty() {
        "no agent sessions\n".to_string()
    } else {
        table(&rows)
    };
    out(&text);
    worst(&fails, m.hosts.len())
}

// ---------------------------------------------------------------- tag / release

/// `mmux agents tag <id> k=v… [--rm k]…`.
pub async fn tag(args: &[String]) -> i32 {
    let a = match parse(args, "tag") {
        Ok(a) => a,
        Err(e) => return usage("tag", &e),
    };
    let Some((id, kvs)) = a.words.split_first() else { return usage("tag", "which session? (mmux agents tag <id> k=v… [--rm k]…)") };
    let mut set = BTreeMap::new();
    for kv in kvs {
        let Some((k, v)) = kv.split_once('=') else { return usage("tag", &format!("`{kv}`: want k=v (remove with --rm k)")) };
        set.insert(k.to_string(), v.to_string());
    }
    if set.is_empty() && a.rm.is_empty() {
        return usage("tag", "nothing to change: give k=v and/or --rm k");
    }
    one(&a, "tag", id, "agents.tag", json!({"session": id, "set": set, "remove": a.rm})).await
}

/// `mmux agents release <id>`.
pub async fn release(args: &[String]) -> i32 {
    let a = match parse(args, "release") {
        Ok(a) => a,
        Err(e) => return usage("release", &e),
    };
    let [id] = a.words.as_slice() else { return usage("release", "want exactly one session id") };
    one(&a, "release", id, "agents.release", json!({"session": id})).await
}

/// One method on the machine holding `id`; prints the returned record.
async fn one(a: &Args, verb: &str, id: &str, method: &str, params: Value) -> i32 {
    let m = match Machines::load(&a.nodes) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let (host, hc) = match m.find(verb, id).await {
        Ok(x) => x,
        Err(c) => return c,
    };
    let r = call(&hc, method, &params).await;
    hc.close();
    match r.and_then(|v| serde_json::from_value::<AgentSession>(v).map_err(|e| Fail::new(ERROR, format!("bad reply: {e}")))) {
        Ok(s) => {
            let text = if a.json {
                row_json(&host, &s).to_string()
            } else {
                format!("{host}  {}  {}  mode {}  {}", s.id, state_word(&s), s.mode.as_str(), if s.tags.is_empty() { "(no tags)".into() } else { tags(&s) })
            };
            out(&(text + "\n"));
            exit::OK
        }
        Err(f) => report(verb, &host, &f),
    }
}

// ---------------------------------------------------------------- events

fn event_line(e: &AgentEvent) -> String {
    let detail = match &e.kind {
        EventKind::Started { harness_session } => harness_session.clone().map(|h| format!("harness session {h}")).unwrap_or_default(),
        EventKind::Prompt { text_len, delivery } => format!("{text_len} bytes{}", delivery.as_ref().map(|d| format!(" ({d})")).unwrap_or_default()), // #23
        EventKind::Tool { name, phase, ok, ms } => {
            format!("{name} {}{}{}", serde_json::to_value(phase).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(), ok.map(|o| if o { " ok" } else { " failed" }).unwrap_or(""), ms.map(|m| format!(" {m}ms")).unwrap_or_default())
        }
        EventKind::Permission { id, tool, detail } => format!("{tool}: {detail} (id {id})"),
        EventKind::PermissionResolved { id, decision, by } => format!("{decision} by {} (id {id})", serde_json::to_value(by).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()),
        EventKind::Message { role, len } => format!("{role} {len} bytes"),
        EventKind::State { state, detail } => format!("{}{}", state.as_str(), detail.as_ref().map(|d| format!(": {d}")).unwrap_or_default()),
        EventKind::HumanInput {} => String::new(),
        EventKind::Mode { mode } => mode.as_str().to_string(),
        EventKind::Tagged { set, removed } => {
            let mut p: Vec<String> = set.iter().map(|(k, v)| format!("+{k}={v}")).collect();
            p.extend(removed.iter().map(|k| format!("-{k}")));
            p.join(" ")
        }
        EventKind::Exited { code } => code.map_or("-".into(), |c| c.to_string()),
    };
    let src = serde_json::to_value(e.source).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    format!("#{:<4} {:<19} {detail}  ({src})", e.seq, e.kind.name()).trim_end().to_string()
}

/// `mmux agents events <id> [--since N] [--follow]`.
pub async fn events(args: &[String]) -> i32 {
    let a = match parse(args, "events") {
        Ok(a) => a,
        Err(e) => return usage("events", &e),
    };
    let [id] = a.words.as_slice() else { return usage("events", "want exactly one session id") };
    let m = match Machines::load(&a.nodes) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let (host, hc) = match m.find("events", id).await {
        Ok(x) => x,
        Err(c) => return c,
    };
    // subscribe before the replay so nothing falls between them (seq dedupes the overlap)
    let mut live = hc.events();
    if a.follow {
        if let Err(e) = hc.subscribe(&[TOPIC_EVENT.to_string(), TOPIC_SESSION.to_string()]).await {
            return report("events", &host, &Fail::conn(e));
        }
    }
    let replay = match call(&hc, "agents.events", &json!({"session": id, "since_seq": a.since})).await.and_then(|v| serde_json::from_value::<EventsResult>(v).map_err(|e| Fail::new(ERROR, format!("bad reply: {e}")))) {
        Ok(r) => r,
        Err(f) => return report("events", &host, &f),
    };
    if replay.gap {
        eprintln!("mmux agents events: {host}: events after #{} were dropped from the ring (kept: the last {})", a.since, mmux_proto::agent_session::RING);
    }
    let print = |e: &AgentEvent| {
        let line = if a.json { serde_json::to_string(e).unwrap_or_default() } else { format!("{}  {}", clock_at(e.at), event_line(e)) };
        if !out(&(line + "\n")) {
            std::process::exit(0); // stdout closed (`| head`)
        }
    };
    let mut last = a.since;
    for e in &replay.events {
        print(e);
        last = last.max(e.seq);
    }
    if !a.follow {
        hc.close();
        return exit::OK;
    }
    loop {
        let ev = match live.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                eprintln!("mmux agents events: {host}: missed {n} event(s) (reading too slowly)");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return exit::RELAY_DOWN,
        };
        if ev.topic == TOPIC_EVENT {
            let Ok(e) = mmux_proto::value::from_value::<AgentEvent>(&ev.data) else { continue };
            if e.session.as_str() != id || e.seq <= last {
                continue;
            }
            last = e.seq;
            print(&e);
        } else if ev.topic == TOPIC_SESSION {
            // the session left the registry: nothing more will come
            let Ok(c) = mmux_proto::value::from_value::<SessionChange>(&ev.data) else { continue };
            if c.session.id.as_str() == id && c.removed {
                hc.close();
                return exit::OK;
            }
        }
    }
}

/// `HH:MM:SS` of an epoch-ms time (local).
fn clock_at(ms: u64) -> String {
    let t = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r writes only into `tm`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "--:--:--".into();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

// ---------------------------------------------------------------- watch

/// `mmux agents watch <session flags>`: forever.
pub async fn watch(args: &[String]) -> i32 {
    let a = match parse(args, "watch") {
        Ok(a) => a,
        Err(e) => return usage("watch", &e),
    };
    if let Some(w) = a.words.first() {
        return usage("watch", &format!("unexpected `{w}`"));
    }
    let m = match Machines::load(&a.nodes) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let lock = Arc::new(Mutex::new(()));
    let filter = Arc::new(a.filter);
    let (ready_tx, mut ready_rx) = tokio::sync::mpsc::channel::<(String, bool)>(m.hosts.len());
    for h in &m.hosts {
        tokio::spawn(watch_host(m.reg.clone(), m.ui.clone(), h.clone(), a.json, filter.clone(), lock.clone(), ready_tx.clone()));
    }
    drop(ready_tx);
    let (mut up, mut seen) = (Vec::new(), 0);
    while seen < m.hosts.len() {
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
    eprintln!("mmux agents: watching sessions on {} of {} machine(s): {}", up.len(), m.hosts.len(), up.join(", "));
    std::future::pending::<i32>().await
}

async fn watch_host(reg: Arc<Registry>, ui: Ui, host: String, json: bool, filter: Arc<SessionFilter>, lock: Arc<Mutex<()>>, ready: tokio::sync::mpsc::Sender<(String, bool)>) {
    let mut ready = Some(ready);
    let mut delay = Duration::from_secs(2);
    let hc = loop {
        match connect(&reg, &host, &ui, true).await {
            Ok(hc) => break hc,
            Err(e) => {
                eprintln!("mmux agents: {host}: unreachable: {e}; retrying in {}s", delay.as_secs());
                if let Some(r) = ready.take() {
                    let _ = r.send((host.clone(), false)).await;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        }
    };
    let mut events = hc.events();
    if let Err(e) = hc.subscribe(&[TOPIC_SESSION.to_string()]).await {
        eprintln!("mmux agents: {host}: subscribe: {e}");
    }
    if let Some(r) = ready.take() {
        let _ = r.send((host.clone(), true)).await;
    }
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
    // sessions printed as matching, so one that stops matching gets a last line
    let mut shown: BTreeSet<String> = BTreeSet::new();
    loop {
        let ev = match events.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        if ev.topic != TOPIC_SESSION {
            continue;
        }
        let Ok(c) = mmux_proto::value::from_value::<SessionChange>(&ev.data) else { continue };
        let id = c.session.id.to_string();
        let matches = filter.matches(&c.session) && !c.removed;
        let was = shown.contains(&id);
        if !matches && !was {
            continue;
        }
        if matches {
            shown.insert(id);
        } else {
            shown.remove(&id);
        }
        let line = if json {
            let mut v = row_json(&host, &c.session);
            v["removed"] = json!(c.removed);
            v["matches"] = json!(matches);
            v.to_string()
        } else {
            let what = if c.removed { "removed".to_string() } else if !matches { "left the filter".to_string() } else { format!("{} · {}", state_word(&c.session), c.session.mode.as_str()) };
            format!("{}  {host}  {}  {}  {what}  {}  {}", clock(), c.session.id, c.session.harness, controller(&c.session), tags(&c.session)).trim_end().to_string()
        };
        let _g = lock.lock().unwrap();
        if !out(&(line + "\n")) {
            std::process::exit(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn session_flags_pick_the_session_path() {
        assert!(wants(&s(&["--tag", "job=7"])));
        assert!(wants(&s(&["--harness=claude"])));
        assert!(wants(&s(&["--sessions", "--json"])));
        assert!(!wants(&s(&["--json", "--node", "atlas"])));
    }

    #[test]
    fn parse_filters_nodes_and_conflicts() {
        let a = parse(&s(&["--tag", "job=7", "--tag", "team", "--harness", "claude", "--state", "blocked", "--node", "a", "--node=b", "--json"]), "ls").unwrap();
        assert_eq!(a.filter.tags, [("job".to_string(), "7".to_string()), ("team".to_string(), "*".to_string())].into());
        assert_eq!((a.filter.harness.as_deref(), a.filter.state, a.nodes.as_slice(), a.json), (Some("claude"), Some(AgentState::Blocked), &["a".to_string(), "b".to_string()][..], true));
        assert!(parse(&s(&["--all-nodes", "--node", "a"]), "ls").is_err());
        assert!(parse(&s(&["--state", "sleepy"]), "ls").is_err());
        assert!(parse(&s(&["--rm", "k"]), "ls").is_err(), "--rm is tag's");
        let t = parse(&s(&["as-1", "a=b", "--rm", "c", "--rm=d"]), "tag").unwrap();
        assert_eq!((t.words, t.rm), (s(&["as-1", "a=b"]), s(&["c", "d"])));
        let e = parse(&s(&["as-1", "--follow", "--since", "4"]), "events").unwrap();
        assert_eq!((e.follow, e.since), (true, 4));
    }

    #[test]
    fn errors_map_to_section_13_exit_codes() {
        let r = |code, reason: Option<&str>| {
            let mut e = RpcError::new(code, "m");
            e.data = reason.map(|w| json_to_mp(&json!({"reason": w})));
            Fail::rpc(&e).code
        };
        assert_eq!(r(ErrorCode::PermissionDenied, Some("not_controller")), exit::DENIED);
        assert_eq!(r(ErrorCode::PermissionDenied, Some("grant_missing")), exit::DENIED);
        assert_eq!(r(ErrorCode::NotFound, None), exit::NO_INSTANCE);
        assert_eq!(r(ErrorCode::InvalidParams, Some("bad_tag")), exit::USAGE);
        assert_eq!(r(ErrorCode::Timeout, None), exit::TIMEOUT);
        assert_eq!(r(ErrorCode::Busy, Some("human_has_control")), ERROR);
        assert_eq!(Fail::unreachable("x".into()).code, exit::RELAY_DOWN);
        assert_eq!(worst(&[Fail::new(ERROR, ""), Fail::unreachable(String::new())], 2), exit::RELAY_DOWN);
        assert_eq!(worst(&[Fail::unreachable(String::new())], 2), exit::OK, "one machine answered");
    }
}
