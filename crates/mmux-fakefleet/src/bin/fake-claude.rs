//! `fake-claude` / `fake-codex` (bead f50): stand-ins for Claude Code and Codex in tests.
//! They parse the flags the mmux harness adapters pass, run the injected hooks / notify
//! with realistic JSON (shapes from code.claude.com/docs/en/hooks and the Codex `notify`
//! docs), speak MCP as a client to the configured servers, draw a permission prompt
//! and react to the adapters' keys, and honour resume. Nothing is written under `$HOME`.
//!
//! ```text
//!  fake-claude --mcp-config F --settings F [--model M] [--resume ID] [-p]
//!  fake-codex [resume] -c notify=[…] -c mcp_servers.<n>.command=… -c mcp_servers.<n>.args=[…] [-m M] [exec] [ID]
//!  fake-claude --mcp-echo-server             a tiny MCP server (tool `echo`) for the fakes' own tests
//!
//!  env  FAKE_LOG=<file>       one line per thing that happened (start, hook, prompt, approved, …)
//!       FAKE_SCRIPT=<steps>   each turn: `tool:Read,perm:Bash,sleep:500,msg:all done` (default `msg:ok`);
//!                             f53: `mcp:<tool>[:<json>]` calls an MCP tool in the turn; a prompt
//!                             holding `fake-script=<steps>` uses those steps for its turn; `%XX` in
//!                             an mcp step's JSON decodes (`%2C` a comma, `%20` a space)
//!       FAKE_MCP_CALL=<tool>:<json args>   after tools/list, call one tool
//!       FAKE_VERSION=<text>   what --version prints
//!       FAKE_START_DELAY_MS=<ms>  f43: wait this long before SessionStart and drop what was typed meanwhile
//!       FAKE_TRUST=1          draw Claude Code's "trust this folder?" dialog first (real text; no hooks
//!                             until it is answered): ↓ selects Yes, ↑ No, Enter confirms (default No:
//!                             exits 1, as the real one), a lone Esc cancels (exits); logs `trust yes|no`
//!       FAKE_DROP_PROMPTS=<n>  #23: ignore the first n submitted prompts (no turn, no hook; logs `dropped-prompt len=N`)
//!       FAKE_NO_HOOKS=1       #23: run no hooks at all (as if they were not installed)
//!  log  fu-agents: `settings-reload` + its `allow <rule>` lines when the --settings file changes
//!
//!  keys (raw tty): bracketed paste / typing + Enter = a prompt; in a permission prompt
//!       claude `1` or Enter = yes, codex `y` or Enter = yes, Esc = no; Esc while working =
//!       interrupt; other keys in a prompt are ignored (logged `key`); Ctrl-D / EOF = exit
//! ```

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, IsTerminal, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value as Json};

#[allow(dead_code)] // also compiled into fake-codex as a module
fn main() { run(Kind::Claude) }

#[allow(dead_code)] // fake-claude never builds a Codex, fake-codex never a Claude
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Claude => "fake-claude",
            Kind::Codex => "fake-codex",
        }
    }
}

#[derive(Default)]
struct Opts {
    print: bool,
    settings: Option<String>,
    mcp_configs: Vec<String>,
    resume: Option<String>,
    model: Option<String>,
    /// codex `-c key=value`
    overrides: Vec<(String, String)>,
    flags: Vec<String>,
}

fn log_line(line: &str) {
    if let Some(p) = std::env::var_os("FAKE_LOG").filter(|v| !v.is_empty()) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            // Append the newline with the record. Separate formatting writes can
            // splice an MCP notification into a concurrent settings reload.
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
    }
}

fn out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.replace('\n', "\r\n").as_bytes());
    let _ = o.flush();
}

fn now_ms() -> u128 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0) }

/// A v4-looking UUID (no RNG crate: time + pid + a counter).
fn uuid() -> String {
    static N: Mutex<u64> = Mutex::new(0);
    let n = {
        let mut g = N.lock().unwrap();
        *g += 1;
        *g
    };
    let mut x = now_ms() ^ ((std::process::id() as u128) << 64) ^ ((n as u128) << 96);
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835);
    let h = format!("{x:032x}");
    format!("{}-{}-4{}-8{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

pub fn run(kind: Kind) -> ! {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--mcp-echo-server") {
        mcp_echo_server();
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "--version") {
        let def = match kind {
            Kind::Claude => "2.1.339 (Claude Code)",
            Kind::Codex => "codex-cli 0.173.0",
        };
        println!("{}", std::env::var("FAKE_VERSION").unwrap_or_else(|_| def.into()));
        std::process::exit(0);
    }
    let o = match kind {
        Kind::Claude => parse_claude(&args),
        Kind::Codex => parse_codex(&args),
    };
    let tty = std::io::stdin().is_terminal();
    let interactive = !o.print && tty;
    let session = o.resume.clone().unwrap_or_else(uuid);
    log_line(&format!(
        "start {} interactive={} tty={} resume={} session={session} model={} flags={}",
        kind.name(),
        u8::from(interactive),
        u8::from(tty),
        o.resume.as_deref().unwrap_or("-"),
        o.model.as_deref().unwrap_or("-"),
        o.flags.join(" ")
    ));
    if !interactive {
        out("non-interactive mode: not a session\n");
        std::process::exit(0);
    }
    let mut f = Fake { kind, session, hooks: Json::Null, notify: Vec::new(), cwd: std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(), model: o.model.clone().unwrap_or_else(|| "fake-model".into()), turn: 0, children: Arc::new(Mutex::new(Vec::new())) };
    if let Some(s) = &o.settings {
        match std::fs::read(s).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Json>(&b).map_err(|e| e.to_string())) {
            Ok(v) => {
                f.hooks = v.get("hooks").cloned().unwrap_or(Json::Null);
                for r in v.pointer("/permissions/allow").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) { // f43: the session's pre-allowed tools
                    log_line(&format!("allow {r}")); // f43
                } // f43
            }
            Err(e) => log_line(&format!("settings-error {e}")),
        }
        watch_settings(s.clone()); // fu-agents: Claude Code applies settings file edits live
    }
    let mut servers: Vec<(String, String, Vec<String>)> = Vec::new();
    for c in &o.mcp_configs {
        let v: Json = std::fs::read(c).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Json::Null);
        for (name, s) in v.get("mcpServers").and_then(Json::as_object).into_iter().flatten() {
            let cmd = s.get("command").and_then(Json::as_str).unwrap_or_default().to_owned();
            let args = s.get("args").and_then(Json::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            servers.push((name.clone(), cmd, args));
        }
    }
    for (k, v) in &o.overrides {
        if k == "notify" {
            f.notify = toml_strings(v);
        } else if let Some((tool, mode)) = k.strip_prefix("mcp_servers.").and_then(|r| r.split_once(".tools.")).and_then(|(_, t)| t.strip_suffix(".approval_mode")).map(|t| (t, toml_strings(v))) { // f43: per-tool approval
            log_line(&format!("allow {tool} {}", mode.first().map(String::as_str).unwrap_or(v.as_str()))); // f43
        } else if let Some(rest) = k.strip_prefix("mcp_servers.") {
            if let Some((name, field)) = rest.rsplit_once('.') {
                let i = servers.iter().position(|s| s.0 == name).unwrap_or_else(|| {
                    servers.push((name.to_owned(), String::new(), Vec::new()));
                    servers.len() - 1
                });
                match field {
                    "command" => servers[i].1 = toml_strings(v).into_iter().next().unwrap_or_default(),
                    "args" => servers[i].2 = toml_strings(v),
                    _ => {}
                }
            }
        }
    }
    log_line("launch-read"); // f43: settings / overrides read (the `allow` lines are above)
    let raw = Command::new("stty").args(["raw", "-echo"]).stdin(Stdio::inherit()).stderr(Stdio::piped()).output();
    if !raw.as_ref().is_ok_and(|o| o.status.success()) {
        log_line(&format!("stty raw failed: {}", raw.map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned()).unwrap_or_else(|e| e.to_string())));
    }
    let mut keys = Keys::new(); // f43: reading from here on (was after SessionStart)
    if let Some(ms) = std::env::var("FAKE_START_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) { // f43: a slow TUI start
        std::thread::sleep(Duration::from_millis(ms)); // f43
        let dropped: usize = std::iter::from_fn(|| keys.rx.try_recv().ok()).map(|b| b.len()).sum(); // f43: a TUI not ready yet loses what was typed
        log_line(&format!("dropped-early bytes={dropped}")); // f43
    } // f43
    if std::env::var("FAKE_TRUST").is_ok_and(|v| v == "1") && !trust_dialog(&mut keys) {
        log_line("exit");
        let _ = Command::new("stty").arg("sane").stdin(Stdio::inherit()).status();
        std::process::exit(1);
    }
    for (name, cmd, args) in servers {
        let ch = f.children.clone();
        std::thread::spawn(move || mcp_client(&name, &cmd, &args, &ch));
    }
    let source = if o.resume.is_some() { "resume" } else { "startup" };
    f.hook("SessionStart", json!({"source": source, "model": f.model}));
    out(&format!("{} ({}) session {}\n", kind.name(), f.model, f.session));
    f.idle(&mut keys);
    f.hook("SessionEnd", json!({"reason": "prompt_input_exit"}));
    log_line("exit");
    for mut c in f.children.lock().unwrap().drain(..) {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = Command::new("stty").arg("sane").stdin(Stdio::inherit()).status();
    std::process::exit(0);
}

/// fu-agents: like Claude Code, which applies edits to its settings files while it runs ("settings
/// file changes take effect immediately"): every 50 ms, when the `--settings` file's bytes changed,
/// log `settings-reload` then one `allow <rule>` per `permissions.allow` entry (none: no lines).
fn watch_settings(path: String) {
    let mut last = std::fs::read(&path).unwrap_or_default();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        let Ok(now) = std::fs::read(&path) else { continue }; // mid-rename or gone at exit
        if now == last {
            continue;
        }
        last = now;
        let Ok(v) = serde_json::from_slice::<Json>(&last) else { continue };
        let rules: Vec<String> = v.pointer("/permissions/allow").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).map(|r| format!("allow {r}")).collect();
        let mut text = String::from("settings-reload");
        for r in rules {
            text.push('\n');
            text.push_str(&r);
        }
        log_line(&text); // one write: the lines stay together
    });
}

fn parse_claude(args: &[String]) -> Opts {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let val = |i: usize| args.get(i + 1).cloned();
        match a {
            "-p" | "--print" => o.print = true,
            "--settings" => {
                o.settings = val(i);
                i += 1;
            }
            "--mcp-config" => {
                while args.get(i + 1).is_some_and(|n| !n.starts_with('-')) {
                    o.mcp_configs.push(args[i + 1].clone());
                    i += 1;
                }
            }
            "-r" | "--resume" => {
                o.resume = val(i);
                i += 1;
            }
            "--model" => {
                o.model = val(i);
                i += 1;
            }
            _ => {}
        }
        if a.starts_with('-') {
            o.flags.push(a.to_owned());
        }
        i += 1;
    }
    o
}

fn parse_codex(args: &[String]) -> Opts {
    let mut o = Opts::default();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-c" | "--config" => {
                if let Some((k, v)) = args.get(i + 1).and_then(|kv| kv.split_once('=')) {
                    o.overrides.push((k.to_owned(), v.to_owned()));
                }
                i += 1;
            }
            "-m" | "--model" => {
                o.model = args.get(i + 1).cloned();
                i += 1;
            }
            a if a.starts_with('-') => {}
            a => positional.push(a.to_owned()),
        }
        if a.starts_with('-') {
            o.flags.push(a.to_owned());
        }
        i += 1;
    }
    match positional.first().map(String::as_str) {
        Some("exec" | "e") => o.print = true,
        Some("resume") => o.resume = positional.get(1).cloned(),
        _ => {}
    }
    o
}

/// The strings of a TOML basic string or array of basic strings.
fn toml_strings(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c != '"' {
            continue;
        }
        let mut s = String::new();
        while let Some(c) = it.next() {
            match c {
                '"' => break,
                '\\' => match it.next() {
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('u') => {
                        let hex: String = (0..4).filter_map(|_| it.next()).collect();
                        s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some(o) => s.push(o),
                    None => {}
                },
                c => s.push(c),
            }
        }
        out.push(s);
    }
    out
}

// ------------------------------------------------------------------ keys

enum Key {
    Paste(String),
    Enter,
    Esc,
    Byte(u8),
    Eof,
}

struct Keys {
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
    eof: bool,
}

impl Keys {
    fn new() -> Keys {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut b = [0u8; 4096];
            loop {
                match stdin.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(b[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Keys { rx, buf: VecDeque::new(), eof: false }
    }

    /// More bytes within `t`?
    fn fill(&mut self, t: Duration) -> bool {
        if self.eof {
            return false;
        }
        match self.rx.recv_timeout(t) {
            Ok(b) => {
                self.buf.extend(b);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => {
                self.eof = true;
                false
            }
        }
    }

    fn starts(&self, p: &[u8]) -> bool { self.buf.len() >= p.len() && self.buf.iter().take(p.len()).eq(p.iter()) }

    /// The next key within `t` (`None` = nothing yet).
    fn next(&mut self, t: Duration) -> Option<Key> {
        if self.buf.is_empty() && !self.fill(t) {
            return self.eof.then_some(Key::Eof);
        }
        let b = self.buf.pop_front()?;
        Some(match b {
            0x1b => {
                if self.buf.is_empty() {
                    self.fill(Duration::from_millis(30));
                }
                if self.buf.front() != Some(&b'[') {
                    return Some(Key::Esc);
                }
                let end = Instant::now() + Duration::from_secs(2);
                while self.buf.len() < 5 && Instant::now() < end && self.fill(Duration::from_millis(50)) {}
                if self.starts(b"[200~") {
                    self.buf.drain(..5);
                    let mut text = Vec::new();
                    loop {
                        if self.starts(b"\x1b[201~") {
                            self.buf.drain(..6);
                            break;
                        }
                        // the end marker split across two reads (a ~1 KB paste: the tty hands over
                        // TTYHOG at a time): wait for the rest before calling it text
                        let part = self.buf.len().min(5);
                        if part > 0 && self.buf.len() < 6 && self.buf.iter().eq(b"\x1b[201~"[..part].iter()) && Instant::now() <= end && self.fill(Duration::from_millis(100)) {
                            continue;
                        }
                        if let Some(c) = self.buf.pop_front() {
                            text.push(c);
                        } else if Instant::now() > end || (!self.fill(Duration::from_millis(100)) && self.eof) {
                            break;
                        }
                    }
                    return Some(Key::Paste(String::from_utf8_lossy(&text).into_owned()));
                }
                // another CSI: skip it
                self.buf.pop_front();
                while let Some(c) = self.buf.pop_front() {
                    if (0x40..=0x7e).contains(&c) {
                        break;
                    }
                }
                return self.next(t);
            }
            b'\r' | b'\n' => Key::Enter,
            0x04 => Key::Eof,
            b => Key::Byte(b),
        })
    }
}

// ------------------------------------------------------------------ the session

struct Fake {
    kind: Kind,
    session: String,
    hooks: Json,
    notify: Vec<String>,
    cwd: String,
    model: String,
    turn: u64,
    children: Arc<Mutex<Vec<Child>>>,
}

enum Turn {
    Done(String),
    Denied,
    Interrupted,
    Exit,
}

impl Fake {
    /// Run the settings' command hooks for `event` with the common fields + `extra` on stdin.
    fn hook(&self, event: &str, extra: Json) {
        if self.kind != Kind::Claude || std::env::var("FAKE_NO_HOOKS").is_ok_and(|v| v == "1") { // #23: FAKE_NO_HOOKS
            return;
        }
        let mut p = json!({
            "session_id": self.session,
            "transcript_path": format!("/nonexistent/fake-claude/{}.jsonl", self.session),
            "cwd": self.cwd,
            "permission_mode": "default",
            "hook_event_name": event,
        });
        if let (Some(m), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        let tool = p.get("tool_name").and_then(Json::as_str).unwrap_or("").to_owned();
        let groups = self.hooks.get(event).and_then(Json::as_array).cloned().unwrap_or_default();
        for g in groups {
            let m = g.get("matcher").and_then(Json::as_str).unwrap_or("");
            if !(m.is_empty() || m == "*" || m == tool) {
                continue;
            }
            for h in g.get("hooks").and_then(Json::as_array).into_iter().flatten() {
                let (Some("command"), Some(cmd)) = (h.get("type").and_then(Json::as_str), h.get("command").and_then(Json::as_str)) else { continue };
                let timeout = Duration::from_secs(h.get("timeout").and_then(Json::as_u64).unwrap_or(600));
                let (code, stdout) = run_cmd(Command::new("/bin/sh").args(["-c", cmd]), Some(p.to_string().as_bytes()), timeout);
                log_line(&format!("hook {event} exit={code} stdout={stdout}"));
            }
        }
    }

    fn notify_turn(&self, input: &str, last: &str) {
        if self.kind != Kind::Codex || self.notify.is_empty() {
            return;
        }
        let p = json!({"type": "agent-turn-complete", "thread-id": self.session, "turn-id": format!("turn-{}", self.turn), "cwd": self.cwd, "input-messages": [input], "last-assistant-message": last});
        let mut c = Command::new(&self.notify[0]);
        c.args(&self.notify[1..]).arg(p.to_string());
        let (code, stdout) = run_cmd(&mut c, None, Duration::from_secs(10));
        log_line(&format!("notify exit={code} stdout={stdout}"));
    }

    fn idle(&mut self, keys: &mut Keys) {
        let mut line = String::new();
        let mut drop = std::env::var("FAKE_DROP_PROMPTS").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0); // #23
        out("> ");
        loop {
            let Some(k) = keys.next(Duration::from_secs(3600)) else { continue };
            match k {
                Key::Eof => return,
                Key::Paste(t) => {
                    out(&t);
                    line.push_str(&t);
                }
                Key::Byte(b) => {
                    if b == 0x7f {
                        line.pop();
                    } else if b >= 0x20 {
                        line.push(b as char);
                        out(&(b as char).to_string());
                    }
                }
                Key::Esc => line.clear(),
                Key::Enter => {
                    let text = std::mem::take(&mut line);
                    out("\n");
                    if text.trim() == "/exit" {
                        return;
                    }
                    if text.is_empty() {
                        out("> ");
                        continue;
                    }
                    if drop > 0 { // #23: a TUI that lost the submit
                        drop -= 1;
                        log_line(&format!("dropped-prompt len={}", text.len()));
                        out("> ");
                        continue;
                    }
                    match self.turn(&text, keys) {
                        Turn::Exit => return,
                        Turn::Done(m) => {
                            out(&format!("⏺ {m}\n"));
                            log_line("turn-done");
                        }
                        Turn::Denied => out("  ⎿ denied: tell me what to do differently\n"),
                        Turn::Interrupted => out("  ⎿ Interrupted by user\n"),
                    }
                    out("> ");
                }
            }
        }
    }

    fn turn(&mut self, text: &str, keys: &mut Keys) -> Turn {
        self.turn += 1;
        log_line(&format!("prompt len={} text={text}", text.len()));
        self.hook("UserPromptSubmit", json!({"prompt": text}));
        let script = prompt_script(text).unwrap_or_else(|| std::env::var("FAKE_SCRIPT").unwrap_or_else(|_| "msg:ok".into())); // f53: a prompt's own `fake-script=…`
        let mut last = "ok".to_owned();
        for step in script.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (op, arg) = step.split_once(':').unwrap_or((step, ""));
            match op {
                "tool" => self.tool(arg, &format!("toolu_{}", uuid().replace('-', "")), json!({"file_path": "/w/README.md"})),
                "perm" => {
                    let id = format!("toolu_{}", uuid().replace('-', ""));
                    let input = json!({"command": "rm -rf build", "description": "Remove the build dir"});
                    self.hook("PreToolUse", json!({"tool_name": arg, "tool_input": input, "tool_use_id": id}));
                    self.hook("PermissionRequest", json!({"tool_name": arg, "tool_input": input, "permission_suggestions": []}));
                    self.hook("Notification", json!({"message": format!("Claude needs your permission to use {arg}"), "notification_type": "permission_prompt"}));
                    let yes = if self.kind == Kind::Claude { b'1' } else { b'y' };
                    match self.kind {
                        Kind::Claude => out(&format!("\n {arg} command\n   rm -rf build\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again\n   3. No, and tell Claude what to do differently (esc)\n")),
                        Kind::Codex => out(&format!("\n Allow command?  {arg}: rm -rf build\n ❯ Yes, proceed (y)\n   No, and tell Codex what to do differently (esc)\n")),
                    }
                    log_line(&format!("permission {arg}"));
                    loop {
                        match keys.next(Duration::from_secs(3600)) {
                            None => continue,
                            Some(Key::Eof) => return Turn::Exit,
                            Some(Key::Esc) => {
                                log_line(&format!("denied {arg}"));
                                return Turn::Denied;
                            }
                            Some(Key::Enter) => {
                                log_line(&format!("approved {arg} key=enter"));
                                break;
                            }
                            Some(Key::Byte(b)) if b == yes => {
                                log_line(&format!("approved {arg} key={}", b as char));
                                break;
                            }
                            Some(Key::Byte(b)) => log_line(&format!("key {b}")),
                            Some(Key::Paste(t)) => log_line(&format!("key paste len={}", t.len())),
                        }
                    }
                    self.hook("PostToolUse", json!({"tool_name": arg, "tool_input": input, "tool_response": {"stdout": "", "stderr": "", "interrupted": false}, "tool_use_id": id, "duration_ms": 7}));
                }
                "sleep" => {
                    let end = Instant::now() + Duration::from_millis(arg.parse().unwrap_or(500));
                    out("✻ Working… (esc to interrupt)\n");
                    log_line("working");
                    while let Some(left) = end.checked_duration_since(Instant::now()) {
                        match keys.next(left.min(Duration::from_millis(50))) {
                            Some(Key::Esc) => {
                                log_line("interrupted");
                                return Turn::Interrupted;
                            }
                            Some(Key::Eof) => return Turn::Exit,
                            Some(_) | None => {}
                        }
                    }
                }
                "msg" => last = arg.to_owned(),
                "mcp" => mcp_step(arg), // f53: call an MCP tool during the turn
                _ => {}
            }
        }
        self.hook("Stop", json!({"stop_hook_active": false, "last_assistant_message": last, "background_tasks": [], "session_crons": []}));
        self.notify_turn(text, &last);
        Turn::Done(last)
    }

    fn tool(&self, name: &str, id: &str, input: Json) {
        self.hook("PreToolUse", json!({"tool_name": name, "tool_input": input, "tool_use_id": id}));
        out(&format!("⏺ {name}(…)\n"));
        self.hook("PostToolUse", json!({"tool_name": name, "tool_input": input, "tool_response": {"type": "text", "file": {"numLines": 3}}, "tool_use_id": id, "duration_ms": 3}));
    }
}

/// Claude Code's first-run folder dialog (text of the real CLI, 2.1), before any hook runs. Raw bytes:
/// `ESC [ B` / `ESC [ A` move, `\r` confirms the selection, a lone ESC cancels. → trusted.
fn trust_dialog(keys: &mut Keys) -> bool {
    let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
    let draw = |yes: bool| {
        out(&format!(
            "\x1b[2J\x1b[H────────────────────────────────────────\n Accessing workspace:\n\n {cwd}\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a\n well-known open source project, or work from your team). If not, take a moment to review\n what's in this folder first.\n\n Claude Code'll be able to read, edit, and execute files here.\n\n Security guide\n\n {} No, exit\n {} Yes, I trust this folder\n\n Enter to confirm · Esc to cancel\n",
            if yes { " " } else { "❯" },
            if yes { "❯" } else { " " },
        ))
    };
    let mut yes = false;
    draw(yes);
    log_line("trust dialog");
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let Ok(chunk) = keys.rx.recv() else { return false };
        pending.extend_from_slice(&chunk);
        while !pending.is_empty() {
            if pending.starts_with(b"\x1b[B") {
                pending.drain(..3);
                if !yes { yes = true; draw(yes); }
            } else if pending.starts_with(b"\x1b[A") {
                pending.drain(..3);
                if yes { yes = false; draw(yes); }
            } else if pending == b"\x1b" {
                log_line("trust no (esc)");
                return false;
            } else if pending[0] == b'\r' {
                log_line(if yes { "trust yes" } else { "trust no" });
                if !yes {
                    out("\nClaude Code didn't start because this folder isn't trusted.\nRun claude again and choose Yes, or run it in another folder.\n");
                }
                return yes;
            } else {
                pending.remove(0); // anything else (a pasted prompt's text) does nothing here
            }
        }
    }
}

/// Run `c` (stdin = `input`), wait ≤ `t` → (exit code or -1, stdout bytes).
fn run_cmd(c: &mut Command, input: Option<&[u8]>, t: Duration) -> (i32, usize) {
    c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = c.spawn() else { return (-1, 0) };
    if let (Some(mut i), Some(b)) = (child.stdin.take(), input) {
        let _ = i.write_all(b);
    }
    let mut so = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(o) = so.as_mut() {
            let _ = o.read_to_end(&mut v);
        }
        v.len()
    });
    let end = Instant::now() + t;
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code().unwrap_or(-1),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break -1;
            }
        }
    };
    (code, reader.join().unwrap_or(0))
}

// ------------------------------------------------------------------ MCP (stdio, newline-delimited JSON-RPC)

const MCP_PROTOCOL: &str = "2025-06-18";

fn mcp_client(name: &str, cmd: &str, args: &[String], children: &Arc<Mutex<Vec<Child>>>) {
    let child = Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log_line(&format!("mcp {name} spawn-failed {e}"));
            return;
        }
    };
    log_line(&format!("mcp {name} spawned {}", std::iter::once(cmd).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")));
    let (w, r) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    children.lock().unwrap().push(child);
    let (tx, rx) = mpsc::channel::<Json>();
    std::thread::spawn(move || {
        for line in BufReader::new(r).lines() {
            let Ok(l) = line else { break };
            if let Ok(v) = serde_json::from_str::<Json>(&l) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut rpc = Rpc { w, rx, id: 0, name: name.to_owned() };
    let Some(init) = rpc.req("initialize", json!({"protocolVersion": MCP_PROTOCOL, "capabilities": {}, "clientInfo": {"name": "fake-harness", "version": "1"}})) else {
        log_line(&format!("mcp {name} error no initialize reply"));
        return;
    };
    log_line(&format!("mcp {name} initialized server={}", init.pointer("/result/serverInfo/name").and_then(Json::as_str).unwrap_or("?")));
    rpc.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let Some(list) = rpc.req("tools/list", json!({})) else {
        log_line(&format!("mcp {name} error no tools/list reply"));
        return;
    };
    let names: Vec<String> = list.pointer("/result/tools").and_then(Json::as_array).into_iter().flatten().filter_map(|t| t.get("name").and_then(Json::as_str).map(str::to_owned)).collect();
    log_line(&format!("mcp {name} tools={}", names.join(",")));
    if let Some((tool, a)) = std::env::var("FAKE_MCP_CALL").ok().as_deref().and_then(|c| c.split_once(':')) {
        let args: Json = serde_json::from_str(a).unwrap_or(json!({}));
        match rpc.req("tools/call", json!({"name": tool, "arguments": args})) {
            Some(r) => {
                let text = r.pointer("/result/content/0/text").and_then(Json::as_str).unwrap_or("");
                let err = r.pointer("/result/isError").and_then(Json::as_bool).unwrap_or(false) || r.get("error").is_some();
                log_line(&format!("mcp {name} call {tool} isError={err} text={text}"));
            }
            None => log_line(&format!("mcp {name} call {tool} no reply")),
        }
    }
    // keep the pipe open (the server lives as long as the session); f53: serve the turns' `mcp:` steps
    let (call_tx, call_rx) = mpsc::channel::<McpCall>(); // f53
    MCP_CALLS.lock().unwrap().get_or_insert(call_tx); // f53: the first server answers the steps
    loop {
        match call_rx.recv_timeout(Duration::from_millis(100)) { // f53
            Ok((tool, args, reply)) => { // f53
                let full = names.iter().find(|n| **n == tool || n.ends_with(&format!("__{tool}"))).cloned().unwrap_or(tool); // f53
                let line = match rpc.req("tools/call", json!({"name": full, "arguments": args})) { // f53
                    Some(r) => format!("isError={} text={}", r.pointer("/result/isError").and_then(Json::as_bool).unwrap_or(false) || r.get("error").is_some(), r.pointer("/result/content/0/text").and_then(Json::as_str).or_else(|| r.pointer("/error/message").and_then(Json::as_str)).unwrap_or("")), // f53
                    None => "no reply".to_owned(), // f53
                }; // f53
                log_line(&format!("mcp {name} call {full} session={} {line}", std::env::var("MMUX_AGENT_SESSION").unwrap_or_default())); // f53
                let _ = reply.send(line); // f53
            } // f53
            Err(RecvTimeoutError::Timeout) => match rpc.rx.try_recv() { // f53
                Err(mpsc::TryRecvError::Disconnected) => break, // f53
                Ok(v) => { // f53
                    if let Some(m) = v.get("method").and_then(Json::as_str) { // f53
                        log_line(&format!("mcp {name} notification {m}")); // f53
                    } // f53
                } // f53
                Err(mpsc::TryRecvError::Empty) => {} // f53
            }, // f53
            Err(RecvTimeoutError::Disconnected) => break, // f53
        } // f53
    } // f53
}

/// f53: a turn's `mcp:<tool>[:<json args>]` → (tool, args, where the result line goes).
type McpCall = (String, Json, mpsc::Sender<String>); // f53
static MCP_CALLS: Mutex<Option<mpsc::Sender<McpCall>>> = Mutex::new(None); // f53

/// f53: `mcp:<tool>[:<json args>]`: call the tool (exact name, or the listed name ending in
/// `__<tool>`) on the first MCP server, wait ≤ 15 s for its result (logged by the server thread).
fn mcp_step(arg: &str) { // f53
    let (tool, args) = arg.split_once(':').map_or((arg, json!({})), |(t, a)| (t, serde_json::from_str(&pct_decode(a)).unwrap_or(json!({})))); // f53; %XX: commas / spaces inside the JSON
    let shown: String = args.to_string().chars().take(60).collect();
    out(&format!("⏺ {tool}({shown})\n")); // the call on screen, as Claude draws its tool use
    let end = Instant::now() + Duration::from_secs(10); // f53: the bridge may still be connecting
    let tx = loop { // f53
        if let Some(tx) = MCP_CALLS.lock().unwrap().clone() { break Some(tx) } // f53
        if Instant::now() > end { break None } // f53
        std::thread::sleep(Duration::from_millis(50)); // f53
    }; // f53
    let Some(tx) = tx else { return log_line(&format!("mcp call {tool} no server")) }; // f53
    let (rtx, rrx) = mpsc::channel(); // f53
    if tx.send((tool.to_owned(), args, rtx)).is_err() || rrx.recv_timeout(Duration::from_secs(15)).is_err() { // f53
        log_line(&format!("mcp call {tool} no reply")); // f53
    } // f53
} // f53

/// `%2C` → `,`, `%20` → ` ` (any `%XX`): a step's JSON may hold what splits steps (`,`) and scripts (whitespace).
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && s.is_char_boundary(i + 3) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// f53: a prompt that carries `fake-script=<steps>` (up to the next whitespace) runs those steps
/// for its turn instead of `FAKE_SCRIPT` (tests give each bead its own behaviour).
fn prompt_script(text: &str) -> Option<String> { text.split_whitespace().find_map(|w| w.strip_prefix("fake-script=")).map(str::to_owned) } // f53

struct Rpc {
    w: std::process::ChildStdin,
    rx: Receiver<Json>,
    id: u64,
    name: String,
}

impl Rpc {
    fn send(&mut self, m: Json) -> Option<()> {
        writeln!(self.w, "{m}").ok()?;
        self.w.flush().ok()
    }

    /// One request → its reply (10 s); notifications meanwhile are logged.
    fn req(&mut self, method: &str, params: Json) -> Option<Json> {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let v = self.rx.recv_timeout(end.checked_duration_since(Instant::now())?).ok()?;
            if v.get("id").and_then(Json::as_u64) == Some(id) {
                return Some(v);
            }
            if let Some(m) = v.get("method").and_then(Json::as_str) {
                log_line(&format!("mcp {} notification {m}", self.name));
            }
        }
    }
}

/// `--mcp-echo-server`: one tool, `echo`, that returns its arguments as text.
fn mcp_echo_server() {
    let stdin = std::io::stdin();
    let mut o = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(l) = line else { break };
        let Ok(m) = serde_json::from_str::<Json>(&l) else { continue };
        let Some(id) = m.get("id").cloned() else { continue };
        let result = match m.get("method").and_then(Json::as_str).unwrap_or("") {
            "initialize" => json!({"protocolVersion": MCP_PROTOCOL, "capabilities": {"tools": {"listChanged": true}}, "serverInfo": {"name": "echo", "version": "1"}}),
            "tools/list" => json!({"tools": [{"name": "echo", "description": "echo the arguments", "inputSchema": {"type": "object"}}]}),
            "tools/call" => json!({"content": [{"type": "text", "text": m.pointer("/params/arguments").map(Json::to_string).unwrap_or_default()}], "isError": false}),
            _ => {
                let _ = writeln!(o, "{}", json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}));
                let _ = o.flush();
                continue;
            }
        };
        let _ = writeln!(o, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
        let _ = o.flush();
    }
}
