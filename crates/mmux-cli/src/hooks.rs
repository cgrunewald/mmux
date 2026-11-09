//! `mmux hooks list|log|run` (docs/hooks.md): lifecycle hooks of the running app, or of config.toml
//! when the app isn't running.
//!
//! ```text
//! mmux hooks [list] [--json]       config hooks + their last result (from the app; config only without it)
//! mmux hooks log [--json]          the app's recent runs: time, event, result, exit code, duration (never output)
//! mmux hooks run <name> [--no-wait] [--headless]
//!                                  in the app (its sheet shows; waits for the result), else here:
//!                                  the login shell, output printed (a `js` hook needs the app)
//! ```
//! Exit: 0 ok · 2 usage · 4 the app isn't running (`log`) · run: the hook's exit code
//! (1 failed without one, 124 timeout, 130 cancelled).

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use mmux_model::hooks::{HookAction, HookSpec};
use serde_json::{json, Value};

const USAGE: &str = "usage: mmux hooks [list] [--json] | mmux hooks log [--json] | mmux hooks run <name> [--no-wait] [--headless]";

/// `mmux hooks …` (args after `hooks`).
pub fn run(args: &[String]) -> i32 {
    match go(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mmux hooks: {e:#}");
            if e.to_string().starts_with("usage") {
                2
            } else {
                1
            }
        }
    }
}

fn go(args: &[String]) -> Result<i32> {
    let json_out = args.iter().any(|a| a == "--json");
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with("--")).collect();
    let flags: Vec<&str> = args.iter().map(String::as_str).filter(|a| a.starts_with("--")).collect();
    for f in &flags {
        if !matches!(*f, "--json" | "--no-wait" | "--headless") {
            bail!("unknown flag {f} ({USAGE})");
        }
    }
    match words.as_slice() {
        [] | ["list"] => list(json_out),
        ["log"] => log(json_out),
        ["run", name] => run_one(name, flags.contains(&"--no-wait"), flags.contains(&"--headless")),
        ["-h"] | ["help"] => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => bail!("{USAGE}"),
    }
}

/// `[[hook]]` of config.toml (diagnostics to stderr).
fn config_hooks() -> Result<Vec<HookSpec>> {
    let path = mmux_core::connector::config::default_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return Ok(vec![]),
    };
    let (c, diags) = mmux_model::config::parse_config(&path.display().to_string(), &text);
    for d in diags.iter().filter(|d| d.message.contains("hook")) {
        eprintln!("{d}");
    }
    Ok(c.map(|c| c.hook).unwrap_or_default())
}

fn app(cmd_args: Value, timeout: Duration) -> Result<Value> {
    crate::app::ctl_call_timeout(&crate::app::default_socket(), "hooks", cmd_args, timeout)
}

fn ago(at_ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let s = now.saturating_sub(at_ms) / 1000;
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

fn dur(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

fn idle(s: u64) -> String {
    if s % 3600 == 0 && s > 0 {
        format!("{}h", s / 3600)
    } else if s % 60 == 0 && s > 0 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

fn last_text(r: &Value) -> String {
    if r.is_null() {
        return "never ran".into();
    }
    let code = r["code"].as_i64().map(|c| format!(" (exit {c})")).unwrap_or_default();
    format!("{}{code} · {} · {}", r["result"].as_str().unwrap_or("?"), dur(r["duration_ms"].as_u64().unwrap_or(0)), ago(r["at_ms"].as_u64().unwrap_or(0)))
}

fn list(json_out: bool) -> Result<i32> {
    let (rows, note) = match app(json!({"op": "list"}), Duration::from_secs(10)) {
        Ok(v) => (v.as_array().cloned().unwrap_or_default(), None),
        Err(_) => {
            let rows = config_hooks()?
                .iter()
                .map(|h| json!({"name": h.name, "on": h.on, "title": h.title, "action": h.action.kind(), "ui": h.ui, "blocks": h.blocks, "idle_after": h.idle_after, "timeout": h.timeout, "when": h.when.as_ref().map(|w| w.value.clone()), "loc": h.loc.to_string(), "last": null}))
                .collect();
            (rows, Some("the app isn't running: hooks from config.toml, no results"))
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if let Some(n) = note {
        eprintln!("{n}");
    }
    if rows.is_empty() {
        println!("no [[hook]] in config.toml (docs/hooks.md)");
        return Ok(0);
    }
    for r in &rows {
        let on: Vec<String> = r["on"].as_array().map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let mut what = format!("on {}", on.join(", "));
        if let Some(s) = r["idle_after"].as_u64() {
            what.push_str(&format!(" (after {} away)", idle(s)));
        }
        if let Some(w) = r["when"].as_str() {
            what.push_str(&format!(" when {w}"));
        }
        let mut tags = vec![r["action"].as_str().unwrap_or("").to_string(), r["ui"].as_str().unwrap_or("").to_string()];
        if r["blocks"] == "connect" {
            tags.push("blocks connect".into());
        }
        if r["running"] == true {
            tags.push("RUNNING".into());
        }
        println!("{}  {what}  [{}]", r["name"].as_str().unwrap_or(""), tags.join(" · "));
        println!("    last: {}", last_text(&r["last"]));
    }
    Ok(0)
}

fn log(json_out: bool) -> Result<i32> {
    let v = match app(json!({"op": "log"}), Duration::from_secs(10)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mmux hooks log: {e:#} (the run log lives in the app)");
            return Ok(4);
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(0);
    }
    let rows = v.as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        println!("no hook runs yet");
    }
    for r in rows {
        let host = r["host"].as_str().map(|h| format!(" {h}")).unwrap_or_default();
        println!("{:>8}  {}  {}{host}  {}", ago(r["at_ms"].as_u64().unwrap_or(0)), r["hook"].as_str().unwrap_or(""), r["event"].as_str().unwrap_or(""), last_text(&r).split(" · ").take(2).collect::<Vec<_>>().join(" · "));
    }
    Ok(0)
}

fn exit_of(r: &Value) -> i32 {
    match r["result"].as_str() {
        Some("ok") => 0,
        Some("timeout") => 124,
        Some("cancelled") => 130,
        _ => r["code"].as_i64().map(|c| c as i32).filter(|c| *c != 0).unwrap_or(1),
    }
}

fn run_one(name: &str, no_wait: bool, headless: bool) -> Result<i32> {
    if !headless {
        let wait_s = 6 * 3600;
        let args = json!({"op": "run", "name": name, "wait": !no_wait, "wait_s": wait_s});
        match app(args, Duration::from_secs(wait_s + 30)) {
            Ok(r) if no_wait => {
                eprintln!("{name}: started in the app");
                let _ = r;
                return Ok(0);
            }
            Ok(r) => {
                eprintln!("{name}: {}", last_text(&r));
                return Ok(exit_of(&r));
            }
            Err(e) if e.to_string().contains("no running mmux app") => {
                eprintln!("the app isn't running: running {name} here");
            }
            Err(e) => return Err(e),
        }
    }
    headless_run(name)
}

/// The app isn't running: the hook's shell command here, output to this terminal.
fn headless_run(name: &str) -> Result<i32> {
    let hooks = config_hooks()?;
    let h = hooks.iter().find(|h| h.name == name).ok_or_else(|| anyhow!("no hook `{name}` in config.toml (hooks: {})", hooks.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(", ")))?;
    let cmd = match &h.action {
        HookAction::Run(c) => c.clone(),
        HookAction::Js(_) | HookAction::JsFile(_) => bail!("{name} is a js hook: it needs the mmux app (mmux.sh / mmux.ui)"),
        HookAction::Commands => bail!("{name} only runs mmux commands (then): it needs the mmux app"),
    };
    if !h.then.is_empty() || !h.on_fail.is_empty() {
        eprintln!("(then / on_fail are mmux commands: skipped without the app)");
    }
    let mut c = mmux_core::hookproc::ShellCmd::login(&cmd);
    if let Some(sh) = std::env::var("MMUX_HOOK_SHELL").ok().filter(|s| !s.is_empty()) {
        c.shell = sh;
    }
    c.timeout = (h.timeout > 0).then(|| Duration::from_secs(h.timeout));
    c.env = vec![("MMUX_HOOK".into(), h.name.clone()), ("MMUX_HOOK_EVENT".into(), "manual".into())];
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let token = mmux_core::hookproc::CancellationToken::new();
    let t2 = token.clone();
    let done = rt.block_on(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
            t2.cancel();
        };
        tokio::select! {
            r = mmux_core::hookproc::run(c, token.clone(), |_| {}, |s, t| {
                use std::io::Write;
                match s {
                    mmux_core::hookproc::Stream::Stdout => { let _ = std::io::stdout().write_all(t.as_bytes()); let _ = std::io::stdout().flush(); }
                    mmux_core::hookproc::Stream::Stderr => { let _ = std::io::stderr().write_all(t.as_bytes()); }
                }
            }) => r,
            _ = futures_never(ctrl_c) => unreachable!(),
        }
    })?;
    use mmux_core::hookproc::Exit;
    Ok(match done.exit {
        Exit::Code(c) => c,
        Exit::Signal(s) => 128 + s,
        Exit::Timeout => {
            eprintln!("{name}: timed out after {}s", h.timeout);
            124
        }
        Exit::Cancelled => 130,
    })
}

/// Run `f`, then never finish (the select's other branch ends the run).
async fn futures_never(f: impl std::future::Future<Output = ()>) {
    f.await;
    std::future::pending::<()>().await
}
