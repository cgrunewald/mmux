//! f64: `mmux js` — the JS runtime of key bindings, headless (harness/apps/CONTRACTS.md §19.5,
//! docs/js.md). Same engine and SDK surface as the app, minus the UI-only calls.
//!
//! ```text
//! mmux js '<snippet>' [--budget-ms N] [--json]      the snippet = the body of an async function
//! mmux js -f <file>   [--budget-ms N] [--json]
//!    mmux.machine(n).* / machines(sel) ─▶ config.toml host n (or the local daemon) ─▶ control socket
//!                                         (the user's authority, as `mmux agents …` has)
//!    mmux.commands.run ─▶ the running app over its ctl socket (`mmux ctl run`), else `no_ui`
//!    mmux.commands.list ─▶ the builtin registry       mmux.notify ─▶ stderr
//!    mmux.state / mmux.prompt / mmux.ui / mmux.sh ─▶ error `ui_only`      console.* ─▶ stderr
//!  ─▶ stdout: the return value (a string as is, anything else as JSON; nothing for undefined)
//! ```
//! Exit codes (§13): 0 ok, 1 the snippet failed, 2 usage, 5 over the CPU budget.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_core::{
    bootstrap::BootstrapOpts,
    conn::{ConnError, ConnectOpts, HostConn},
    connector::{ui::TerminalUi, Registry, Ui},
};
use mmux_js::{code, Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, Script};
use mmux_proto::{error::ErrorCode, fleet::exit};
use serde_json::{json, Value};
use tokio::sync::OnceCell;

pub const USAGE: &str = "usage: mmux js '<snippet>' | mmux js -f <file>  [--budget-ms N] [--json]   (docs/js.md)";

/// Longest wall time of one `mmux js` (CPU is bounded by the budget; this bounds waiting).
const WALL: Duration = Duration::from_secs(15 * 60);
/// Connecting to one machine.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
struct Args {
    script: Script,
    budget_ms: Option<u64>,
    json: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let (mut script, mut budget_ms, mut json) = (None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-f" | "--file" => {
                let p = it.next().ok_or("-f needs a file")?;
                let text = std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
                script = Some(Script::Inline(text));
            }
            "--budget-ms" => budget_ms = Some(it.next().and_then(|v| v.parse().ok()).filter(|v| (10..=600_000).contains(v)).ok_or("--budget-ms takes 10..=600000")?),
            "--json" => json = true,
            "-h" | "--help" => return Err(String::new()),
            f if f.starts_with('-') && f.len() > 1 => return Err(format!("unknown flag {f}")),
            s if script.is_none() => script = Some(Script::Inline(s.to_string())),
            _ => return Err("one snippet (quote it as one argument)".into()),
        }
    }
    Ok(Args { script: script.ok_or("no snippet")?, budget_ms, json })
}

/// `[js]` from config.toml (defaults when absent / unreadable).
fn config_js() -> mmux_model::config::JsConfig {
    let p = mmux_core::connector::config::default_path();
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| mmux_model::config::parse_config(&p.display().to_string(), &t).0)
        .map(|c| c.js)
        .unwrap_or_default()
}

pub fn run(args: &[String]) -> i32 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("mmux js: {e}");
            }
            eprintln!("{USAGE}");
            return exit::USAGE;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux js: {e}");
            return 1;
        }
    };
    let reg = match Registry::load_default() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("mmux js: config: {e}");
            return 1;
        }
    };
    let host = Arc::new(CliHost { reg, ui: Arc::new(TerminalUi::new(std::env::var_os("MMUX_VERBOSE").is_some())), rt: rt.handle().clone(), conns: Mutex::default() });
    let js = config_js();
    let cfg = EngineConfig { budget_ms: a.budget_ms.unwrap_or(js.budget_ms), memory_mb: js.memory_mb, config_dir: None };
    let engine = Engine::new(cfg, host.clone());
    let outcome = engine.run_wait(a.script, json!({}), WALL);
    drop(engine);
    host.close();
    rt.shutdown_timeout(Duration::from_secs(1));
    match outcome {
        Some(Outcome::Ok(v)) => {
            match (&v, a.json) {
                (Value::Null, false) => {}
                (Value::String(s), false) => println!("{s}"),
                (v, false) => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
                (v, true) => println!("{v}"),
            }
            exit::OK
        }
        Some(o @ Outcome::Killed { .. }) => {
            eprintln!("mmux js: {}", o.failure().unwrap_or_default());
            exit::TIMEOUT
        }
        Some(o) => {
            eprintln!("mmux js: {}", o.failure().unwrap_or_default());
            1
        }
        None => {
            eprintln!("mmux js: no result within {} s", WALL.as_secs());
            exit::TIMEOUT
        }
    }
}

type Conn = Arc<OnceCell<Result<HostConn, String>>>;

struct CliHost {
    reg: Arc<Registry>,
    ui: Ui,
    rt: tokio::runtime::Handle,
    conns: Mutex<HashMap<String, Conn>>,
}

/// The machines `mmux agents` asks: the local daemon (only if its socket is there) + config.toml hosts.
fn all_hosts(reg: &Registry) -> Vec<String> {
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

fn conn_err(e: ConnError) -> HostError {
    match e {
        ConnError::Rpc(r) | ConnError::Incompatible(r) => {
            let c = match r.code {
                ErrorCode::PermissionDenied => code::DENIED,
                ErrorCode::NotFound | ErrorCode::UnknownMethod => code::NOT_FOUND,
                ErrorCode::InvalidParams => code::INVALID,
                ErrorCode::Timeout => code::TIMEOUT,
                ErrorCode::RelayDown => code::UNREACHABLE,
                ErrorCode::Busy => code::BUSY,
                _ => code::INTERNAL,
            };
            HostError::new(c, r.message)
        }
        ConnError::Closed(w) => HostError::new(code::UNREACHABLE, format!("connection closed: {w}")),
        ConnError::Timeout(w) => HostError::new(code::TIMEOUT, format!("timed out waiting for {w}")),
        e => HostError::new(code::INTERNAL, e.to_string()),
    }
}

impl CliHost {
    fn conn(&self, node: &str) -> Conn {
        self.conns.lock().unwrap().entry(node.to_string()).or_default().clone()
    }

    fn close(&self) {
        for c in self.conns.lock().unwrap().values() {
            if let Some(Ok(hc)) = c.get() {
                hc.close();
            }
        }
    }
}

impl Host for CliHost {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        match call {
            HostCall::CommandsList { source } => {
                let src = match source.as_deref().map(str::parse::<mmux_model::registry::Source>) {
                    Some(Err(e)) => return Err(HostError::new(code::INVALID, e)),
                    Some(Ok(s)) => Some(s),
                    None => None,
                };
                serde_json::to_value(mmux_model::registry::Registry::default().list(src.as_ref())).map_err(|e| HostError::new(code::INTERNAL, e.to_string()))
            }
            HostCall::Nodes { selector } => {
                let pick = |v: &[Value]| v.iter().map(|n| n.as_str().map(str::to_string).ok_or_else(|| HostError::new(code::INVALID, "machine names are strings"))).collect::<Result<Vec<_>, _>>();
                match &selector {
                    Value::Null => Ok(json!(all_hosts(&self.reg))),
                    Value::String(s) if s == "*" => Ok(json!(all_hosts(&self.reg))),
                    Value::String(s) => Ok(json!([s])),
                    Value::Array(v) => Ok(json!(pick(v)?)),
                    Value::Object(o) if o.get("nodes").and_then(Value::as_array).is_some() => Ok(json!(pick(o["nodes"].as_array().unwrap())?)),
                    _ => Err(HostError::new(code::INVALID, "machines(selector): \"*\", a name, [names] or {nodes: [...]}")),
                }
            }
            HostCall::Notify { title, body } => {
                eprintln!("{}", if body.is_empty() { title } else { format!("{title}: {body}") });
                Ok(Value::Null)
            }
            HostCall::State => Err(HostError::ui_only("mmux.state()")),
            HostCall::UiSheet { .. } | HostCall::UiSheetOp { .. } => Err(HostError::ui_only("mmux.ui.sheet()")),
            HostCall::UiToast { .. } => Err(HostError::ui_only("mmux.ui.toast()")),
            c => Err(HostError::new(code::INVALID, format!("{} is async", c.name()))),
        }
    }

    fn start(&self, call: HostCall, reply: Reply) {
        match call {
            HostCall::Prompt { .. } => reply.send(Err(HostError::ui_only("mmux.prompt()"))),
            // the shell is for the app's own config (hooks, keys): never a headless snippet
            HostCall::ShRun { .. } => reply.send(Err(HostError::ui_only("mmux.sh.run()"))),
            HostCall::UiSheetWait { .. } => reply.send(Err(HostError::ui_only("mmux.ui.sheet()"))),
            HostCall::CommandsRun { commands } => {
                let sock: PathBuf = crate::app::default_socket();
                if !sock.exists() {
                    return reply.send(Err(HostError::new(code::NO_UI, format!("mmux.commands.run needs the mmux app (no ctl socket at {})", sock.display()))));
                }
                self.rt.spawn_blocking(move || {
                    let mut results = Vec::new();
                    for c in &commands {
                        match crate::app::ctl_call(&sock, "run", json!({ "command": c })) {
                            Ok(_) => results.push(json!({"command": c, "ok": true})),
                            Err(e) => {
                                results.push(json!({"command": c, "ok": false, "error": format!("{e:#}")}));
                                break;
                            }
                        }
                    }
                    let ok = results.iter().all(|r| r["ok"] == json!(true));
                    reply.send(Ok(json!({"ok": ok, "results": results})));
                });
            }
            HostCall::Call { node, method, params, timeout_ms } => {
                let node = node.unwrap_or_else(|| "local".into());
                let (reg, ui, cell) = (self.reg.clone(), self.ui.clone(), self.conn(&node));
                self.rt.spawn(async move {
                    let hc = cell
                        .get_or_init(|| async {
                            let h = reg.host(&node);
                            let connector = reg.connector_for(&h).map_err(|f| f.to_string())?;
                            let opts = ConnectOpts { client_name: "mmux-js".into(), bootstrap: Some(BootstrapOpts::default()), reconnect: false, ..Default::default() };
                            match tokio::time::timeout(CONNECT_TIMEOUT, HostConn::connect(&node, connector, ui, opts)).await {
                                Ok(r) => r.map_err(|f| f.to_string()),
                                Err(_) => Err(format!("no connection within {} s", CONNECT_TIMEOUT.as_secs())),
                            }
                        })
                        .await;
                    let hc = match hc {
                        Ok(hc) => hc,
                        Err(e) => return reply.send(Err(HostError::new(code::UNREACHABLE, format!("{node}: {e}")))),
                    };
                    let p = mmux_proto::value::to_value(&params).unwrap_or(mmux_proto::Value::Nil);
                    let r = match tokio::time::timeout(Duration::from_millis(timeout_ms), hc.call_raw(&method, p)).await {
                        Err(_) => Err(HostError::new(code::TIMEOUT, format!("{node}: no answer in {timeout_ms} ms"))),
                        Ok(Err(e)) => Err(conn_err(e)),
                        Ok(Ok(v)) => Ok(mmux_proto::value::from_value::<Value>(&v).unwrap_or(Value::Null)),
                    };
                    reply.send(r);
                });
            }
            c => reply.send(Err(HostError::new(code::INVALID, format!("{} is not async", c.name())))),
        }
    }

    fn console(&self, _level: &str, text: &str) {
        eprintln!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn args() {
        let a = parse(&s(&["return 1", "--json", "--budget-ms", "300"])).unwrap();
        assert_eq!((a.script, a.budget_ms, a.json), (Script::Inline("return 1".into()), Some(300), true));
        assert!(parse(&s(&[])).is_err());
        assert!(parse(&s(&["a", "b"])).is_err());
        assert!(parse(&s(&["a", "--budget-ms", "5"])).is_err());
        assert!(parse(&s(&["-f", "/nonexistent/x.js"])).unwrap_err().contains("/nonexistent/x.js"));
    }
}
