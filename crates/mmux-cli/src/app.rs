//! K3: `mmux <command>` drives the running app over its ctl socket (`$MMUX_CTL`, else
//! `~/Library/Application Support/mmux/ctl.sock`), and Z8: `mmux skill install`.
//!
//! `mmux split right --host forge` → `{"cmd":"run","args":{"command":"split right --host forge"}}`.
//! The command is parsed locally first (mmux-model's command language) so typos fail
//! fast with the same message the app would give.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_CTL") {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    home.join("Library/Application Support/mmux/ctl.sock")
}

/// Quote one word for the command language (tokenizer: '..' / "..", backslashes).
pub fn quote(w: &str) -> String {
    if !w.is_empty() && !w.chars().any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\' | ';')) {
        return w.to_string();
    }
    if !w.contains('\'') {
        return format!("'{w}'");
    }
    format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\""))
}

/// argv words → one command-language string (a lone `;` word chains commands).
pub fn join(words: &[String]) -> String {
    words.iter().map(|w| if w == ";" { ";".to_string() } else { quote(w) }).collect::<Vec<_>>().join(" ")
}

// A single shell argument is a complete command line, like ctl run.
fn command_text(words: &[String]) -> String {
    match words {
        [line] => line.clone(),
        _ => join(words),
    }
}

#[test]
fn app_accepts_lines_and_preserves_argv_boundaries() {
    let line = "open app:factory/board --split right";
    for words in [vec![line.into()], line.split_whitespace().map(String::from).collect()] {
        let text = command_text(&words);
        assert_eq!(text, line);
        mmux_model::command::parse_chain(&text).unwrap();
    }
    assert_eq!(command_text(&["rename".into(), "a b; c".into()]), "rename 'a b; c'");
}

/// One request/reply on the ctl socket.
pub fn ctl_call(sock: &Path, cmd: &str, args: Value) -> Result<Value> {
    ctl_call_timeout(sock, cmd, args, Duration::from_secs(30))
}

/// [`ctl_call`] that waits up to `timeout` for the reply (`mmux hooks run` waits for the hook).
pub fn ctl_call_timeout(sock: &Path, cmd: &str, args: Value, timeout: Duration) -> Result<Value> {
    let s = UnixStream::connect(sock).with_context(|| format!("no running mmux app at {} (is the app open? set $MMUX_CTL)", sock.display()))?;
    s.set_read_timeout(Some(timeout)).ok();
    let mut w = s.try_clone()?;
    let agent = std::env::var("MMUX_AGENT").unwrap_or_else(|_| "mmux-cli".into());
    writeln!(w, "{}", json!({"id": 1, "cmd": cmd, "args": args, "agent": agent}))?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    let v: Value = serde_json::from_str(&line).context("bad reply from the app")?;
    if v.get("ok").and_then(|o| o.as_bool()) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(anyhow!("{}", v.get("error").and_then(|e| e.as_str()).unwrap_or("app error")))
    }
}

/// `mmux <command words…>` → run in the app. Prints `state_after` with `--json`.
pub fn run_app_command(words: &[String], sock: Option<&Path>) -> Result<i32> {
    let mut json_out = false;
    let words: Vec<String> = words.iter().filter(|w| if *w == "--json" { json_out = true; false } else { true }).cloned().collect();
    if words.is_empty() {
        bail!("usage: mmux <command> (e.g. `mmux split right --host forge`; see `mmux skill install --print`)");
    }
    let text = command_text(&words);
    mmux_model::command::parse_chain(&text).map_err(|e| anyhow!("{e}"))?;
    let sock = sock.map(Path::to_path_buf).unwrap_or_else(default_socket);
    let r = ctl_call(&sock, "run", json!({"command": text}))?;
    if json_out {
        println!("{}", r.get("state_after").cloned().unwrap_or(r));
    }
    Ok(0)
}

/// Default skill location (Claude Code personal skills).
pub fn default_skill_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".claude/skills/mmux")
}

/// `mmux skill install [--dir D] [--print]` → writes `<D>/SKILL.md`.
pub fn skill_install(dir: Option<PathBuf>, print: bool) -> Result<i32> {
    let md = mmux_model::skill::skill_md(env!("CARGO_PKG_VERSION"));
    if print {
        print!("{md}");
        return Ok(0);
    }
    let dir = dir.unwrap_or_else(default_skill_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let p = dir.join("SKILL.md");
    std::fs::write(&p, md).with_context(|| format!("write {}", p.display()))?;
    println!("wrote {}", p.display());
    Ok(0)
}
