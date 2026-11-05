//! `hc`: the herdr-core CLI subset Pixel HQ and herdr mods call, over mmuxd.
//!
//! ```text
//! hc ls [--json] [--on <machine>]          terminals of one daemon (default: this machine's)
//! hc get [<addr>] [--json]                 one terminal (default $HC_TERMINAL_ID)
//! hc label [<addr>] k=v… [k=] [--json]     set labels; `k=` removes k
//! hc send <addr> <text>                    type text, then Enter
//! hc machine ls [--json] [--no-probe]      remote hosts from the mmux config
//! hc machine add <target>|--via <target> [--name N] [--connect C] [--json]
//! hc machine rename <from> <to> [--json]
//! hc machine rm <name> [--json]
//! ```
//! Addresses: `t<n>` (this machine), `<machine>/t<n>` (that host's daemon,
//! reached like `mmux` reaches hosts). Exit: 0 ok, 1 error, 2 usage.
//! JSON shapes: `docs/hc.md`.

pub mod addr;
pub mod machine;
pub mod proc;

use std::{collections::HashMap, sync::Arc, time::Duration};

use mmux_core::{
    bootstrap::BootstrapOpts,
    conn::{ConnectOpts, HostConn},
    connector::{ui::NullUi, Registry, Ui},
};
use mmux_proto::{
    labels::{m as lm, PaneLabelSetParams, PaneLabels, PaneSel},
    methods::{m, Empty, Method, PaneWriteParams},
    model::Session,
};
use serde_json::{json, Value};

use addr::Address;

const USAGE: &str = "usage:
  hc ls [--json] [--on <machine>]
  hc get [<addr>] [--json]
  hc label [<addr>] k=v... [k=] [--json]
  hc send <addr> <text>
  hc machine ls [--json] [--no-probe]
  hc machine add <target> | --via <target> [--name N] [--connect C] [--json]
  hc machine rename <from> <to> [--json]
  hc machine rm <name> [--json]
addresses: t<n> (this machine) or <machine>/t<n>; <addr> defaults to $HC_TERMINAL_ID";

/// How long a connect + call may take before `hc` gives up.
const TIMEOUT: Duration = Duration::from_secs(20);
/// `machine ls` probe per host.
const PROBE: Duration = Duration::from_secs(3);
/// Between the text and the Enter of `hc send` (a TUI that sees both in one
/// read takes the Enter as part of a paste).
const SEND_GAP: Duration = Duration::from_millis(60);

#[derive(Debug)]
pub enum Fail {
    Usage(String),
    Err(String),
}

impl<E: std::fmt::Display> From<E> for Fail {
    fn from(e: E) -> Self { Fail::Err(e.to_string()) }
}

fn usage<T>(msg: impl Into<String>) -> Result<T, Fail> { Err(Fail::Usage(msg.into())) }
fn err<T>(msg: impl Into<String>) -> Result<T, Fail> { Err(Fail::Err(msg.into())) }

/// Parsed flags and positional words.
struct Args {
    words: Vec<String>,
    json: bool,
    flags: HashMap<&'static str, String>,
    switches: Vec<&'static str>,
}

/// `value` flags take the next word; `switch` flags take none. `--` ends flags.
fn parse_args(args: &[String], value: &[&'static str], switch: &[&'static str]) -> Result<Args, Fail> {
    let mut a = Args { words: Vec::new(), json: false, flags: HashMap::new(), switches: Vec::new() };
    let mut it = args.iter();
    while let Some(w) = it.next() {
        if w == "--" {
            a.words.extend(it.by_ref().cloned());
            break;
        }
        if w == "--json" {
            a.json = true;
        } else if let Some(f) = value.iter().find(|f| **f == w) {
            let Some(v) = it.next() else { return usage(format!("{w} needs a value")) };
            a.flags.insert(f, v.clone());
        } else if let Some(f) = switch.iter().find(|f| **f == w) {
            a.switches.push(f);
        } else if w.starts_with("--") || (w.starts_with('-') && w.len() > 1 && !w.contains('=')) {
            return usage(format!("unknown option {w}"));
        } else {
            a.words.push(w.clone());
        }
    }
    Ok(a)
}

/// Entry point: argv without the program name. Returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        if args.is_empty() {
            eprintln!("{USAGE}");
            return 2;
        }
        println!("{USAGE}");
        return 0;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("hc (mmux) {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("hc: {e}");
            return 1;
        }
    };
    let r = rt.block_on(async { tokio::time::timeout(TIMEOUT, run(&args)).await.unwrap_or_else(|_| err("timed out")) });
    rt.shutdown_background();
    match r {
        Ok(()) => 0,
        Err(Fail::Usage(m)) => {
            if json {
                println!("{}", json!({"error": {"code": "usage", "message": m}}));
            }
            eprintln!("hc: {m}\n{USAGE}");
            2
        }
        Err(Fail::Err(m)) => {
            if json {
                println!("{}", json!({"error": {"code": "error", "message": m}}));
            }
            eprintln!("hc: {m}");
            1
        }
    }
}

async fn run(args: &[String]) -> Result<(), Fail> {
    let rest = &args[1..];
    match args[0].as_str() {
        "ls" => {
            let a = parse_args(rest, &["--on"], &[])?;
            if !a.words.is_empty() {
                return usage("ls takes no arguments");
            }
            let machine = a.flags.get("--on").filter(|m| m.as_str() != "local").cloned();
            if let Some(m) = &machine {
                if !addr::valid_machine(m) {
                    return usage(format!("bad machine name {m:?}"));
                }
            }
            let rows = list(machine.as_deref()).await?;
            if a.json {
                println!("{}", json!({ "terminals": rows }));
            } else {
                for r in &rows {
                    println!("{}", text_row(r));
                }
            }
            Ok(())
        }
        "get" => {
            let a = parse_args(rest, &[], &[])?;
            let ad = match a.words.as_slice() {
                [] => env_address()?,
                [w] => addr::parse(w).or_else(usage)?,
                _ => return usage("get takes one address"),
            };
            let row = get(&ad).await?;
            if a.json {
                println!("{row}");
            } else {
                print_get(&row);
            }
            Ok(())
        }
        "label" => {
            let a = parse_args(rest, &[], &[])?;
            let (ad, pairs) = match a.words.split_first() {
                Some((w, more)) if !w.contains('=') => (addr::parse(w).or_else(usage)?, more),
                _ => (env_address()?, a.words.as_slice()),
            };
            if pairs.is_empty() {
                return usage("label needs k=v (or k= to remove)");
            }
            let mut set = std::collections::BTreeMap::new();
            for p in pairs {
                let Some((k, v)) = p.split_once('=') else { return usage(format!("{p:?} isn't k=v")) };
                set.insert(k.to_owned(), (!v.is_empty()).then(|| v.to_owned()));
            }
            let (conn, machine) = connect_for(&ad).await?;
            let l = call::<lm::PaneLabelSet>(&conn, &PaneLabelSetParams { pane: Default::default(), address: Some(ad.term.clone()), set }).await;
            let l = l.map_err(|e| Fail::Err(format!("{ad}: {e}")));
            let row = match l {
                Ok(l) if a.json => Some(row_for(&conn, &l, machine.as_deref()).await),
                Ok(_) => None,
                Err(e) => {
                    conn.close();
                    return Err(e);
                }
            };
            conn.close();
            if let Some(row) = row {
                println!("{row}");
            }
            Ok(())
        }
        "send" => {
            let a = parse_args(rest, &[], &[])?;
            let (w, text) = match a.words.split_first() {
                Some((w, t)) if !t.is_empty() => (w, t.join(" ")),
                _ => return usage("send needs <addr> <text>"),
            };
            let ad = addr::parse(w).or_else(usage)?;
            let (conn, _) = connect_for(&ad).await?;
            let r = async {
                let l = conn.call::<lm::PaneLabelGet>(&PaneSel { pane: Default::default(), address: Some(ad.term.clone()) }).await.map_err(|e| e.to_string())?;
                conn.call::<m::PaneWrite>(&PaneWriteParams { pane: l.pane, bytes: text.into_bytes() }).await.map_err(|e| e.to_string())?;
                tokio::time::sleep(SEND_GAP).await;
                conn.call::<m::PaneWrite>(&PaneWriteParams { pane: l.pane, bytes: b"\r".to_vec() }).await.map_err(|e| e.to_string())?;
                Ok::<_, String>(())
            }
            .await;
            conn.close();
            r.map_err(|e| Fail::Err(format!("{ad}: {e}")))?;
            if a.json {
                println!("{}", json!({"sent": true, "address": ad.to_string()}));
            }
            Ok(())
        }
        "machine" => machine_cmd(rest).await,
        other => usage(format!("unknown command {other:?}")),
    }
}

fn env_address() -> Result<Address, Fail> {
    match std::env::var("HC_TERMINAL_ID") {
        Ok(v) if !v.is_empty() => addr::parse(&v).or_else(|e| usage(format!("$HC_TERMINAL_ID: {e}"))),
        _ => usage("no address and $HC_TERMINAL_ID isn't set"),
    }
}

fn registry() -> Result<Registry, Fail> { Registry::load_default().map_err(|e| Fail::Err(format!("config: {e}"))) }

/// Connect to `host` (`local` = this machine) the way `mmux` does.
async fn connect(reg: &Registry, host: &str) -> Result<HostConn, Fail> {
    let h = reg.host(host);
    let connector = reg.connector_for(&h).map_err(|f| Fail::Err(format!("{host}: {f}")))?;
    let opts = ConnectOpts { client_name: "hc".into(), bootstrap: Some(BootstrapOpts::default()), reconnect: false, initial_attempts: 1, ..Default::default() };
    let ui: Ui = Arc::new(NullUi);
    HostConn::connect(host, connector, ui, opts).await.map_err(|f| Fail::Err(format!("{host}: {f}")))
}

/// A remote machine must be a host of the mmux config (a typo shouldn't ssh somewhere).
async fn connect_machine(machine: Option<&str>) -> Result<HostConn, Fail> {
    let reg = registry()?;
    match machine {
        None => connect(&reg, "local").await,
        Some(m) if reg.config.hosts.contains_key(m) => connect(&reg, m).await,
        Some(m) => err(format!("no machine {m} (hc machine ls)")),
    }
}

async fn connect_for(ad: &Address) -> Result<(HostConn, Option<String>), Fail> { Ok((connect_machine(ad.machine.as_deref()).await?, ad.machine.clone())) }

/// A `pane.label.*` result plus the pane's root pid when the daemon reports one.
struct Labels {
    l: PaneLabels,
    pid: Option<i32>,
}

impl Labels {
    fn from_json(v: Value) -> Result<Labels, String> {
        let pid = v.get("pid").and_then(Value::as_i64).and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 0);
        Ok(Labels { l: serde_json::from_value(v).map_err(|e| format!("bad reply: {e}"))?, pid })
    }
}

/// A label method, untyped so fields newer than this build's proto (`pid`) survive.
async fn call_json<M: Method>(conn: &HostConn, p: &M::Params) -> Result<Value, String> {
    let params = mmux_proto::value::to_value(p).map_err(|e| e.to_string())?;
    let r = conn.call_raw(M::NAME, params).await.map_err(|e| e.to_string())?;
    mmux_proto::value::from_value::<Value>(&r).map_err(|e| e.to_string())
}

async fn call<M: Method>(conn: &HostConn, p: &M::Params) -> Result<Labels, String> { Labels::from_json(call_json::<M>(conn, p).await?) }

/// Sessions by pane id.
async fn sessions(conn: &HostConn) -> HashMap<String, Session> {
    let list = conn.call::<m::SessionList>(&Empty {}).await.map(|r| r.sessions).unwrap_or_default();
    let mut by = HashMap::new();
    for s in list {
        for p in &s.panes {
            by.insert(p.to_string(), s.clone());
        }
    }
    by
}

/// One terminal as `hc ls/get --json` describes it (docs/hc.md).
fn row(x: &Labels, machine: Option<&str>, sess: Option<&Session>, procs: Option<&proc::Table>) -> Value {
    let l = &x.l;
    let address = match machine {
        Some(m) => format!("{m}/{}", l.address),
        None => l.address.clone(),
    };
    let pane = l.pane.to_string();
    let pp = procs.and_then(|t| t.pane(&pane, x.pid));
    // known pid, process gone: exited (without a pid "not found" proves nothing)
    let state = match (procs, x.pid) {
        (Some(t), Some(pid)) if !t.alive(pid) => "exited",
        _ => "live",
    };
    let fg = pp.as_ref().map(|p| &p.foreground);
    let cwd = fg.and_then(|f| f.cwd.clone()).or_else(|| pp.as_ref().and_then(|p| p.cwd.clone())).or_else(|| sess.map(|s| s.cwd.clone()));
    json!({
        "address": address,
        "pane": pane,
        "machine": machine,
        "state": state,
        "status": l.agent_status.as_ref().map(|s| s.state.as_str()),
        "agent": l.agent_status.as_ref().and_then(|s| s.app.clone()),
        "status_at": l.agent_status.as_ref().map(|s| s.at),
        "session": sess.map(|s| s.id.to_string()),
        "session_name": sess.map(|s| s.name.clone()),
        "name": Value::Null,
        "parent": Value::Null,
        "cwd": cwd,
        "pid": pp.as_ref().map(|p| p.pid),
        "argv": pp.as_ref().map(|p| p.argv.clone()),
        "foreground": fg.map(|f| json!({"pid": f.pid, "name": f.name, "argv": f.argv, "cwd": f.cwd})),
        "labels": l.labels,
    })
}

/// Process info only for this machine's panes, and only where the OS lets us look.
fn local_procs(machine: Option<&str>) -> Option<proc::Table> { (machine.is_none() && proc::SUPPORTED).then(proc::Table::read) }

async fn row_for(conn: &HostConn, x: &Labels, machine: Option<&str>) -> Value {
    let s = sessions(conn).await;
    row(x, machine, s.get(&x.l.pane.to_string()), local_procs(machine).as_ref())
}

async fn list(machine: Option<&str>) -> Result<Vec<Value>, Fail> {
    let conn = connect_machine(machine).await?;
    let r = call_json::<lm::PaneLabelList>(&conn, &Empty {}).await;
    let s = sessions(&conn).await;
    conn.close();
    let r = r.map_err(|e| Fail::Err(format!("{}: {e}", machine.unwrap_or("local"))))?;
    let panes = match r.get("panes") {
        Some(Value::Array(a)) => a.iter().cloned().map(Labels::from_json).collect::<Result<Vec<_>, _>>()?,
        _ => Vec::new(),
    };
    let procs = local_procs(machine);
    Ok(panes.iter().map(|x| row(x, machine, s.get(&x.l.pane.to_string()), procs.as_ref())).collect())
}

async fn get(ad: &Address) -> Result<Value, Fail> {
    let (conn, machine) = connect_for(ad).await?;
    let r = call::<lm::PaneLabelGet>(&conn, &PaneSel { pane: Default::default(), address: Some(ad.term.clone()) }).await;
    let row = match r {
        Ok(l) => Ok(row_for(&conn, &l, machine.as_deref()).await),
        Err(e) => Err(Fail::Err(format!("{ad}: {e}"))),
    };
    conn.close();
    row
}

fn s(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn text_row(r: &Value) -> String {
    let prog = r["foreground"]["name"].as_str().unwrap_or("-");
    format!("{:<12} {:<7} {:<8} {:<12} {}", s(&r["address"]), s(&r["state"]), s(&r["status"]), prog, s(&r["cwd"]))
}

fn print_get(r: &Value) {
    for k in ["address", "pane", "machine", "state", "status", "agent", "session_name", "cwd", "pid"] {
        println!("{k}: {}", s(&r[k]));
    }
    if let Some(f) = r["foreground"].as_object() {
        println!("foreground: {} (pid {})", s(&f["name"]), s(&f["pid"]));
    }
    if let Some(l) = r["labels"].as_object() {
        for (k, v) in l {
            println!("label {k}={}", s(v));
        }
    }
}

// ---------------------------------------------------------------- machine

fn machine_json(h: &mmux_core::connector::config::HostConfig) -> Value {
    json!({ "name": h.name, "target": h.target, "connect": h.connect, "temporary": false })
}

async fn machine_cmd(args: &[String]) -> Result<(), Fail> {
    let Some((sub, rest)) = args.split_first() else { return usage("machine needs ls, add, rename or rm") };
    let path = mmux_core::connector::config::default_path();
    match sub.as_str() {
        "ls" => {
            let a = parse_args(rest, &[], &["--no-probe"])?;
            if !a.words.is_empty() {
                return usage("machine ls takes no arguments");
            }
            let reg = registry()?;
            let probe = !a.switches.contains(&"--no-probe");
            // remote machines only: this computer is not a machine line (Pixel HQ draws its own)
            let hosts: Vec<_> = reg.hosts().into_iter().filter(|h| !machine::is_this_computer(h)).collect();
            let reg = &reg;
            let probes = hosts.iter().map(|h| async move {
                if !probe {
                    return ("unknown", None, None);
                }
                let r = tokio::time::timeout(PROBE, async {
                    let c = connect(reg, &h.name).await?;
                    let info = c.call::<m::HostInfo>(&Empty {}).await.map_err(|e| Fail::Err(e.to_string()));
                    c.close();
                    info
                })
                .await;
                match r {
                    Ok(Ok(info)) => ("connected", None, Some(info.daemon_version)),
                    Ok(Err(Fail::Err(e) | Fail::Usage(e))) => ("unreachable", Some(e), None),
                    Err(_) => ("unreachable", Some(format!("no answer in {}s", PROBE.as_secs())), None),
                }
            });
            let states = futures_join(probes.collect()).await;
            let rows: Vec<Value> = hosts
                .iter()
                .zip(states)
                .map(|(h, (state, why, version))| {
                    let mut v = machine_json(h);
                    v["state"] = json!(state);
                    v["why"] = json!(why);
                    v["version"] = json!(version);
                    v
                })
                .collect();
            if a.json {
                println!("{}", json!({ "machines": rows }));
            } else {
                for r in &rows {
                    println!("{:<16} {:<12} {}{}", s(&r["name"]), s(&r["state"]), s(&r["target"]), r["why"].as_str().map(|w| format!("  ({w})")).unwrap_or_default());
                }
            }
            Ok(())
        }
        "add" => {
            let a = parse_args(rest, &["--name", "--connect", "--via", "--session"], &["--temp"])?;
            if a.switches.contains(&"--temp") || a.flags.contains_key("--session") {
                return usage("--temp and --session aren't supported by mmux machines");
            }
            let target = match (a.words.as_slice(), a.flags.get("--via")) {
                ([t], None) => t.clone(),
                ([], Some(t)) => t.clone(),
                _ => return usage("machine add needs one target (or --via <target>)"),
            };
            let name = a.flags.get("--name").cloned().unwrap_or_else(|| machine::default_name(&target));
            let h = machine::add(&path, &name, &target, a.flags.get("--connect").map(String::as_str))?;
            if a.json {
                println!("{}", json!({ "machine": machine_json(&h) }));
            } else {
                println!("added {} ({})", h.name, h.target);
            }
            Ok(())
        }
        "rename" => {
            let a = parse_args(rest, &[], &[])?;
            let [from, to] = a.words.as_slice() else { return usage("machine rename needs <from> <to>") };
            let h = machine::rename(&path, from, to)?;
            if a.json {
                println!("{}", json!({ "machine": machine_json(&h), "from": from }));
            } else {
                println!("renamed {from} to {to}");
            }
            Ok(())
        }
        "rm" => {
            let a = parse_args(rest, &[], &[])?;
            let [name] = a.words.as_slice() else { return usage("machine rm needs <name>") };
            machine::rm(&path, name)?;
            if a.json {
                println!("{}", json!({ "removed": name }));
            } else {
                println!("removed {name}");
            }
            Ok(())
        }
        other => usage(format!("unknown machine command {other:?} (ls, add, rename, rm)")),
    }
}

/// Run futures concurrently on this task, results in order.
async fn futures_join<F: std::future::Future>(fs: Vec<F>) -> Vec<F::Output> {
    // the futures borrow the registry, so poll them here rather than spawning
    let mut pinned: Vec<_> = fs.into_iter().map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = (0..pinned.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (i, f) in pinned.iter_mut().enumerate() {
            if out[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => out[i] = Some(v),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    out.into_iter().map(|o| o.expect("polled to completion")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_reply_with_and_without_pid() {
        let v = json!({"pane": "01JAAAAAAAAAAAAAAAAAAAAAAA", "address": "t2", "labels": {"a": "1"}, "agent_status": {"state": "working", "app": "claude", "at": 5}});
        let x = Labels::from_json(v.clone()).unwrap();
        assert_eq!((x.pid, x.l.address.as_str(), x.l.labels["a"].as_str()), (None, "t2", "1"));
        let mut w = v;
        w["pid"] = json!(4242);
        let x = Labels::from_json(w).unwrap();
        assert_eq!(x.pid, Some(4242));
        let r = row(&x, Some("vps"), None, None);
        assert_eq!((r["address"].as_str(), r["status"].as_str(), r["agent"].as_str(), r["state"].as_str()), (Some("vps/t2"), Some("working"), Some("claude"), Some("live")));
    }

    #[test]
    fn args() {
        let a = parse_args(&["x".into(), "--json".into(), "--on".into(), "vps".into(), "--".into(), "--json".into()], &["--on"], &[]).unwrap();
        assert!(a.json && a.flags["--on"] == "vps" && a.words == ["x", "--json"]);
        assert!(matches!(parse_args(&["--on".into()], &["--on"], &[]), Err(Fail::Usage(_))));
        assert!(matches!(parse_args(&["-x".into()], &[], &[]), Err(Fail::Usage(_))));
    }
}
