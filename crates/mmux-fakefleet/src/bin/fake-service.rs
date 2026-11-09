//! Test service for the fake fleet (CONTRACTS §10.1), on the Rust SDK
//! (`mmux_app_sdk::App`, `$MMUX_APP_SOCKET`). Behaviour by `FAKE_SERVICE`:
//!
//! ```text
//!  echo          serve echo.* ─► {node, role, data}                     (prints "request <topic>")
//!  slow:<ms>     echo, each reply after <ms>
//!  crash:<n>     echo; exits 3 after answering n requests (0: right after hello)
//!  worker        request role:<app>/server echo.hi (retried until answered, ≤ 30 s) ─► "reply <json>"
//!  queue-server  echo + serve q.put {data, key?} ─► this role's queue $FAKE_QUEUE (default jobs) ─► {id}
//!  queue-worker  loop: claim 1 from role:$FAKE_QUEUE_ROLE (default server) queue $FAKE_QUEUE
//!                ─► every non-empty claim reply appended to $MMUX_APP_STATE/seen.jsonl ─► ack
//!  idle          nothing (f43): hello, then wait
//!
//!  FAKE_HELLO_DELAY_MS=<ms>  sleep before connecting (app.hello late; f43 ready_wait counts from hello)
//!  FAKE_LOG=<text>           one SDK `app.log("warn", text)` after hello (f43: lands in app.logs)
//! ```
//!
//! Every mode serves until SIGTERM (the supervisor's stop) or the daemon goes away.

use std::{
    io::Write,
    process::ExitCode,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use mmux_app_sdk::{App, AppError, ErrorCode, ReqOpts, Target};
use serde_json::{json, Value};

fn queue_name() -> String { std::env::var("FAKE_QUEUE").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "jobs".into()) }

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

/// serve echo.* (optionally slow, optionally crashing after `crash_after` replies).
fn echo(app: &App, delay: Duration, crash_after: Option<u64>) -> Result<(), AppError> {
    let (node, role) = (app.node().to_owned(), app.role().to_owned());
    let served = Arc::new(AtomicU64::new(0));
    app.serve("echo.*", move |m| {
        println!("request {}", m.topic);
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let n = served.fetch_add(1, Ordering::SeqCst) + 1;
        let reply = json!({"node": node, "role": role, "data": m.data});
        if crash_after.is_some_and(|c| n > c) {
            println!("crash after {} requests", n - 1);
            let _ = std::io::stdout().flush();
            std::process::exit(3);
        }
        if crash_after == Some(n) {
            // answer this one, then go down
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                println!("crash");
                let _ = std::io::stdout().flush();
                std::process::exit(3);
            });
        }
        Ok(reply)
    })?;
    println!("serving echo.*");
    Ok(())
}

fn worker(app: &App) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match app.request(&Target::role("server"), "echo.hi", json!({"from": app.node()}), ReqOpts::timeout(Duration::from_secs(5))) {
            Ok(r) => {
                println!("reply {r}");
                break;
            }
            // the server may not be up yet: retry what can heal
            Err(e) if std::time::Instant::now() < deadline && (e.is_retryable() || e.code == ErrorCode::NotFound) && !app.should_stop() => {
                println!("retry {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                println!("error {e}");
                break;
            }
        }
    }
}

fn queue_server(app: &App) -> Result<(), AppError> {
    echo(app, Duration::ZERO, None)?;
    let q = app.queue(&queue_name());
    app.serve("q.put", move |m| {
        let key = m.data.get("key").and_then(Value::as_str).map(str::to_owned);
        let data = m.data.get("data").cloned().unwrap_or(m.data.clone());
        let id = q.put(data, key.as_deref())?;
        println!("put {id}");
        Ok(json!({"id": id}))
    })?;
    println!("serving q.put");
    Ok(())
}

fn queue_worker(app: &App) -> Result<(), AppError> {
    let role = std::env::var("FAKE_QUEUE_ROLE").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "server".into());
    let q = app.queue_at(&queue_name(), &role);
    let seen = std::path::PathBuf::from(std::env::var("MMUX_APP_STATE").unwrap_or_else(|_| ".".into())).join("seen.jsonl");
    println!("claiming from {role}/{}", q.name());
    app.run_loop(move |app| {
        let leases = q.claim(1, Duration::from_secs(30))?;
        if leases.is_empty() {
            app.sleep(Duration::from_millis(100));
            return Ok(());
        }
        let line = json!({"t": now_ms(), "leases": leases});
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&seen).map_err(|e| AppError::new(ErrorCode::Internal, format!("seen.jsonl: {e}")))?;
        let _ = writeln!(f, "{line}");
        for l in &leases {
            println!("claimed {} attempt {}", l.id, l.attempt);
            q.ack(&l.lease, Some(json!({"by": app.node()})))?;
        }
        Ok(())
    })
}

fn main() -> ExitCode {
    let mode = std::env::var("FAKE_SERVICE").unwrap_or_default();
    if let Some(ms) = std::env::var("FAKE_HELLO_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) { println!("delaying hello {ms} ms"); std::thread::sleep(Duration::from_millis(ms)); } // f43
    let app = match App::from_env() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("fake-service: {e}");
            return ExitCode::from(2);
        }
    };
    println!("hello {}/{} on {} mode {mode}", app.app(), app.role(), app.node());
    if let Ok(text) = std::env::var("FAKE_LOG") { let _ = app.log("warn", &text); } // f43
    if let Some(ms) = std::env::var("FAKE_SERVE_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) { println!("delaying serve {ms} ms"); std::thread::sleep(Duration::from_millis(ms)); } // f41: a service slow to serve (supervisor ready gate)
    let arg = |p: &str| mode.strip_prefix(p).and_then(|v| v.parse::<u64>().ok());
    let r = match mode.as_str() {
        "echo" => echo(&app, Duration::ZERO, None),
        m if m.starts_with("slow:") => echo(&app, Duration::from_millis(arg("slow:").unwrap_or(1000)), None),
        m if m.starts_with("crash:") => match arg("crash:").unwrap_or(0) {
            0 => {
                println!("crash");
                return ExitCode::from(3);
            }
            n => echo(&app, Duration::ZERO, Some(n)),
        },
        "worker" => {
            worker(&app);
            Ok(())
        }
        "queue-server" => queue_server(&app),
        "idle" => Ok(()), // f43
        "queue-worker" => return queue_worker(&app).map_or(ExitCode::from(1), |_| ExitCode::SUCCESS),
        other => {
            eprintln!("fake-service: unknown FAKE_SERVICE {other:?} (echo | slow:<ms> | crash:<n> | worker | queue-server | queue-worker | idle)");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = r {
        eprintln!("fake-service: {e}");
        return ExitCode::from(1);
    }
    let _ = app.run();
    ExitCode::SUCCESS
}
