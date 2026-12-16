//! `mmux-ctl <cmd> ...` / `mmux ctl <cmd> ...` (R-SINGLE: the single `mmux` binary runs
//! [`run`]): drive the running app over its socket.
//! Prints the JSON result; exit 1 on error. `--socket P` overrides `$MMUX_CTL`.

use std::io::Read;
use std::time::Duration;

use crate::ctl::COMMANDS;
use crate::ctl_client::{default_socket, Client};
use serde_json::{json, Map, Value};

fn usage() -> ! {
    eprintln!("usage: mmux-ctl [--socket P] [--agent NAME] <command> ...\n");
    for (_, u) in COMMANDS {
        eprintln!("  {u}");
    }
    std::process::exit(2)
}

fn dur_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(v) = s.strip_suffix("ms") {
        return v.parse().ok();
    }
    if let Some(v) = s.strip_suffix('s') {
        return v.parse::<f64>().ok().map(|x| (x * 1000.0) as u64);
    }
    if let Some(v) = s.strip_suffix('m') {
        return v.parse::<f64>().ok().map(|x| (x * 60_000.0) as u64);
    }
    s.parse::<f64>().ok().map(|x| (x * 1000.0) as u64)
}

/// argv → (cmd, args JSON).
fn parse(cmd: &str, rest: &[String]) -> Result<Value, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut a = Map::new();
    let mut it = rest.iter().peekable();
    let flags_bool = ["visible", "follow", "right", "double", "marks", "os", "json", "yes"]; // f34: + json, yes (`apps [--json]`, `apps install <src> --yes`)
    while let Some(x) = it.next() {
        if let Some(k) = x.strip_prefix("--") {
            let k = k.replace('-', "_");
            if flags_bool.contains(&k.as_str()) {
                a.insert(k, json!(true));
            } else {
                let v = it.next().ok_or_else(|| format!("--{k} needs a value"))?;
                a.insert(k, json!(v));
            }
        } else {
            pos.push(x.clone());
        }
    }
    let num = |s: &str| -> Result<Value, String> {
        s.parse::<f64>()
            .map(|f| json!(f))
            .map_err(|_| format!("not a number: {s}"))
    };
    match cmd {
        "find" => {
            a.insert("query".into(), json!(pos.join(" ")));
        }
        "apps" => {
            // f34: `apps install <src>`, `apps consent approve`, `apps panel <a>/<p> call <json>`
            // GH #8: `apps panel <a>/<p> eval '<js>' [--timeout 10s]`
            a.insert("words".into(), json!(pos));
            if let Some(t) = a.remove("timeout") {
                a.insert("timeout_ms".into(), json!(dur_ms(t.as_str().unwrap_or("10s")).ok_or("bad --timeout")?));
            }
        }
        "read-pane" => {
            a.insert("pane".into(), json!(pos.first().ok_or("read-pane <ref>")?));
            if let Some(v) = a.get("scrollback").cloned() {
                a.insert("scrollback".into(), num(v.as_str().unwrap_or("0"))?);
            }
        }
        "run" => {
            a.insert("command".into(), json!(pos.join(" ")));
        }
        "keys" => {
            a.insert("keys".into(), json!(pos.join(" ")));
        }
        "type" => {
            a.insert("text".into(), json!(pos.join(" ")));
        }
        "send-keys" => {
            a.insert(
                "pane".into(),
                json!(pos.first().ok_or("send-keys <pane> <keys>")?),
            );
            a.insert("keys".into(), json!(pos[1..].join(" ")));
        }
        "click" | "hover" | "move" if pos.len() >= 2 => {
            a.insert("x".into(), num(&pos[0])?);
            a.insert("y".into(), num(&pos[1])?);
        }
        "drag" if pos.len() >= 4 => {
            for (k, v) in ["x", "y", "to_x", "to_y"].iter().zip(&pos) {
                a.insert((*k).into(), num(v)?);
            }
        }
        "scroll" if pos.len() >= 4 => {
            for (k, v) in ["x", "y", "dx", "dy"].iter().zip(&pos) {
                a.insert((*k).into(), num(v)?);
            }
        }
        "shot" => {
            let out = pos.first().ok_or("shot <out.png>")?;
            let p = std::path::Path::new(out);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir().map_err(|e| e.to_string())?.join(p)
            };
            a.insert("out".into(), json!(abs.display().to_string()));
            if let Some(v) = a.get("scale").cloned() {
                a.insert("scale".into(), num(v.as_str().unwrap_or("2"))?);
            }
        }
        "wait" => {
            if let Some(t) = a.remove("timeout") {
                a.insert(
                    "timeout_ms".into(),
                    json!(dur_ms(t.as_str().unwrap_or("10s")).ok_or("bad --timeout")?),
                );
            }
        }
        "wait-message" => {
            if let Some(t) = a.remove("timeout") {
                a.insert(
                    "timeout_ms".into(),
                    json!(dur_ms(t.as_str().unwrap_or("0")).ok_or("bad --timeout")?),
                );
            }
        }
        "events" => {
            if let Some(t) = a.remove("topics") {
                let v: Vec<&str> = t
                    .as_str()
                    .unwrap_or("")
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .collect();
                a.insert("topics".into(), json!(v));
            }
        }
        _ => {}
    }
    if let Some(w) = a.get("window").cloned() {
        if let Some(s) = w.as_str() {
            a.insert(
                "window".into(),
                json!(s.parse::<u64>().map_err(|_| "bad --window")?),
            );
        }
    }
    for k in ["dx", "dy"] {
        if let Some(Value::String(s)) = a.get(k).cloned() {
            a.insert(k.into(), num(&s)?);
        }
    }
    Ok(Value::Object(a))
}

/// `args` without the program name. Exits the process on errors (it is a CLI).
pub fn run(args: Vec<String>) {
    let mut args = args;
    let mut socket = default_socket();
    let mut agent: Option<String> = None;
    let mut os = false;
    while let Some(f) = args.first().cloned() {
        match f.as_str() {
            // Z10: `mmux ctl --os click ...` = real system-wide input (needs [ctl] os_input + Accessibility)
            "--os" => {
                os = true;
                args.drain(..1);
            }
            "--socket" if args.len() > 1 => {
                socket = args[1].clone().into();
                args.drain(..2);
            }
            "--agent" if args.len() > 1 => {
                agent = Some(args[1].clone());
                args.drain(..2);
            }
            _ => break,
        }
    }
    let Some(cmd) = args.first().cloned() else {
        usage()
    };
    if cmd == "help" || cmd == "--help" || cmd == "-h" {
        usage();
    }
    let mut c = match Client::connect(&socket) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "mmux-ctl: can't connect to {}: {e} (is the app running?)",
                socket.display()
            );
            std::process::exit(1)
        }
    };
    if let Some(a) = agent {
        c.agent = a;
    }
    if cmd == "call" {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        let req: Value = match serde_json::from_str(&s) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("mmux-ctl call: bad JSON on stdin: {e}");
                std::process::exit(2)
            }
        };
        let _ = c.send_raw(req);
        print_reply(c.read_line());
        return;
    }
    let a = match parse(&cmd, &args[1..]) {
        Ok(Value::Object(mut a)) if os => {
            a.insert("os".into(), json!(true));
            Value::Object(a)
        }
        Ok(a) => a,
        Err(e) => {
            eprintln!("mmux-ctl {cmd}: {e}");
            std::process::exit(2)
        }
    };
    if cmd == "events" && a.get("follow").and_then(|v| v.as_bool()).unwrap_or(false) {
        let topics: Option<Vec<String>> = a
            .get("topics")
            .and_then(|t| serde_json::from_value(t.clone()).ok());
        let r = c.follow(topics, |e| {
            println!("{e}");
            true
        });
        if let Err(e) = r {
            eprintln!("mmux-ctl: {e}");
            std::process::exit(1)
        }
        return;
    }
    if cmd != "wait-message" && cmd != "wait" {
        c.set_timeout(Some(Duration::from_secs(30)));
    }
    print_reply(c.call(&cmd, a));
}

/// m11: on a terminal the result is pretty-printed and errors go to stderr. Piped
/// (scripts, the ui-test driver), every reply is exactly one JSON line on stdout: the
/// result itself (compact, so `| jq` keeps working), or `{"ok":false,"error":"…"}` on
/// failure (also on stderr; exit 1), so a caller reading one line per command never sees
/// plain text.
fn print_reply(r: std::io::Result<Value>) {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        let err = match r {
            Ok(v) if v.get("ok").and_then(|x| x.as_bool()) == Some(true) => {
                println!("{}", v.get("result").cloned().unwrap_or(Value::Null));
                return;
            }
            Ok(v) => v
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("unknown")
                .to_string(),
            Err(e) => format!("mmux-ctl: {e}"),
        };
        println!("{}", json!({"ok": false, "error": err}));
        eprintln!("error: {err}");
        std::process::exit(1)
    }
    match r {
        Ok(v) if v.get("ok").and_then(|x| x.as_bool()) == Some(true) => {
            let res = v.get("result").cloned().unwrap_or(Value::Null);
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        Ok(v) => {
            eprintln!(
                "error: {}",
                v.get("error").and_then(|e| e.as_str()).unwrap_or("unknown")
            );
            std::process::exit(1)
        }
        Err(e) => {
            eprintln!("mmux-ctl: {e}");
            std::process::exit(1)
        }
    }
}
