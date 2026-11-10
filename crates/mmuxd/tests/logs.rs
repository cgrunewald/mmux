//! Logging instrumentation (docs/logging.md): the events a debugging session leans on
//! exist, carry their shared fields, and never name a secret. Each test fails if its event
//! is removed. Capture: `common::logcap` (process-global; filtered by unique field values).

mod common;

use std::{path::Path, sync::Arc};

use common::logcap;
use mmux_proto::relay::{BusKind, BusMsg};
use mmuxd::{bus::BusSink, hooks::Hooks};
use tracing::Level;

fn write_hook(data: &Path, name: &str, script: &str, timeout_ms: u64) {
    use std::os::unix::fs::PermissionsExt;
    let dir = data.join("hooks").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!("name = \"{name}\"\non = [\"deploy.**\"]\nserve = [\"ask.*\"]\nrun = [\"/bin/sh\", \"run.sh\"]\ntimeout_ms = {timeout_ms}\n");
    std::fs::write(dir.join("hook.toml"), manifest).unwrap();
    std::fs::write(dir.join("run.sh"), script).unwrap();
    std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn msg(id: &str) -> BusMsg { BusMsg { id: id.into(), topic: "ask.status".into(), kind: BusKind::Request, from: "atlas".into(), ..Default::default() } }

fn sink(hooks: &Hooks, name: &str) -> Arc<dyn BusSink> { hooks.sinks().into_iter().find(|s| s.name() == format!("hook:{name}")).expect("sink") }

/// A hook that outlives its timeout: one warn `hook: timed out` inside the `hook` span
/// (hook, req, topic) with timeout_ms and dur_ms.
#[tokio::test]
async fn hook_timeout_is_a_warn_with_hook_and_dur_ms() {
    logcap::install();
    let d = common::tmpdir();
    write_hook(d.path(), "logslow", "#!/bin/sh\nsleep 30\n", 300);
    let hooks = Hooks::load(d.path());
    sink(&hooks, "logslow").request(&msg("LOGREQ-TIMEOUT")).await.unwrap_err();
    let e = logcap::wait_for(5, "hook timed out", |e| e.message == "hook: timed out; process group killed" && e.field("hook") == Some("logslow")).await;
    assert_eq!(e.level, Level::WARN);
    assert_eq!(e.field("req"), Some("LOGREQ-TIMEOUT"));
    assert_eq!(e.field("topic"), Some("ask.status"));
    assert_eq!(e.field("timeout_ms"), Some("300"));
    assert!(e.field("dur_ms").and_then(|v| v.parse::<u64>().ok()).is_some_and(|ms| ms >= 300), "{e:?}");
}

/// A clean run: info `hook: finished` with exit 0, bytes and dur_ms; a failing one: warn with the exit code
/// and never the stderr text.
#[tokio::test]
async fn hook_finish_and_failure_are_logged_without_output() {
    logcap::install();
    let d = common::tmpdir();
    write_hook(d.path(), "logok", "#!/bin/sh\necho '{\"ok\":true}'\n", 10_000);
    write_hook(d.path(), "logfail", "#!/bin/sh\necho STDERR-SECRET-MARK >&2\nexit 7\n", 10_000);
    let hooks = Hooks::load(d.path());
    sink(&hooks, "logok").request(&msg("LOGREQ-OK")).await.unwrap();
    sink(&hooks, "logfail").request(&msg("LOGREQ-FAIL")).await.unwrap_err();
    let ok = logcap::wait_for(5, "hook finished", |e| e.message == "hook: finished" && e.field("hook") == Some("logok")).await;
    assert_eq!(ok.level, Level::INFO);
    assert_eq!(ok.field("exit"), Some("0"));
    assert!(ok.field("dur_ms").is_some() && ok.field("bytes").is_some(), "{ok:?}");
    let bad = logcap::wait_for(5, "hook failed", |e| e.message == "hook: failed" && e.field("hook") == Some("logfail")).await;
    assert_eq!(bad.level, Level::WARN);
    assert_eq!(bad.field("exit"), Some("Some(7)"));
    assert!(logcap::find(|e| format!("{e:?}").contains("STDERR-SECRET-MARK")).is_empty(), "stderr text reached the log");
}

/// No tracing call anywhere in the workspace names a field token / password / secret / otp
/// (values of those never belong in a log; log a count or the name of the thing instead).
#[test]
fn no_tracing_field_names_a_secret() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let banned = ["token", "password", "passwd", "secret", "otp", "api_key", "apikey"];
    let mut bad = vec![];
    let mut stack = vec![root.canonicalize().unwrap()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    stack.push(p);
                }
                continue;
            }
            if !name.ends_with(".rs") {
                continue;
            }
            // mmux-log's own tests log secret-named fields on purpose: they prove the sink redacts them
            if p.components().any(|c| c.as_os_str() == "mmux-log") && p.components().any(|c| c.as_os_str() == "tests") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            for call in tracing_calls(&text) {
                for f in field_names(&call) {
                    let lower = f.to_ascii_lowercase();
                    if banned.iter().any(|b| lower == *b || lower.ends_with(&format!("_{b}")) || lower.starts_with(&format!("{b}_"))) {
                        bad.push(format!("{}: field `{f}` in {}", p.display(), call.lines().next().unwrap_or("")));
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "tracing fields that name a secret:\n{}", bad.join("\n"));
}

/// The argument text of every `error!/warn!/info!/debug!/trace!/…_span!(…)` call (balanced parens).
fn tracing_calls(src: &str) -> Vec<String> {
    let mut out = vec![];
    for mac in ["error!(", "warn!(", "info!(", "debug!(", "trace!(", "error_span!(", "warn_span!(", "info_span!(", "debug_span!(", "trace_span!(", "span!(", "event!(", "instrument("] {
        let mut from = 0;
        while let Some(i) = src[from..].find(mac) {
            let start = from + i + mac.len();
            let (mut depth, mut end) = (1usize, start);
            for (j, c) in src[start..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    end = start + j;
                    break;
                }
            }
            out.push(src[start..end].to_owned());
            from = start;
        }
    }
    out
}

/// Field names of a tracing call: `name = …`, `name = %…`, `%name`, `?name`, and bare `name,`
/// before the message string (string literals are skipped).
fn field_names(call: &str) -> Vec<String> {
    let mut names = vec![];
    let mut depth = 0i32;
    let mut in_str = false;
    let mut cur = String::new();
    let mut parts = vec![];
    let mut prev = ' ';
    for c in call.chars() {
        if in_str {
            if c == '"' && prev != '\\' {
                in_str = false;
            }
            prev = c;
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            _ if depth == 0 => cur.push(c),
            _ => {}
        }
        prev = c;
    }
    parts.push(cur);
    for p in parts {
        let p = p.trim();
        let lhs = match p.split_once('=') {
            Some((l, r)) if !r.starts_with('=') && !l.ends_with(['!', '<', '>']) => l.trim(),
            _ => p,
        };
        let lhs = lhs.trim_start_matches(['%', '?']).trim();
        if !lhs.is_empty() && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') && !lhs.chars().next().unwrap().is_ascii_digit() {
            names.push(lhs.rsplit('.').next().unwrap().to_owned());
        }
    }
    names
}
