//! Test service for the fake fleet (CONTRACTS §10.1), on the f01 SDK
//! `client.rs` (`$MMUX_APP_SOCKET`). Behaviour by `FAKE_SERVICE`:
//!
//! ```text
//!  echo    app.hello ─► bus.serve ["echo.*"] ─► every bus.request ─► bus.respond {node, role, data}
//!  worker  app.hello ─► bus.request role:<app>/server echo.hi (retried until answered, ≤ 30 s)
//!          ─► prints "reply <json>" (stdout = the instance log ring) ─► idles
//! ```
//!
//! Both exit when the app socket closes (daemon gone). Other modes
//! (`queue-server`, `crash:<n>`, `slow:<ms>`) are f38's.

use std::{process::ExitCode, time::Duration};

use mmux_app_sdk::{Client, ErrorCode};
use serde_json::{json, Value};

fn main() -> ExitCode {
    let mode = std::env::var("FAKE_SERVICE").unwrap_or_default();
    let client = match Client::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fake-service: {e}");
            return ExitCode::from(2);
        }
    };
    let notes = client.notifications().expect("first take");
    let hello = match client.call("app.hello", json!({"sdk": "fake-service", "version": env!("CARGO_PKG_VERSION")})) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("fake-service: app.hello: {e}");
            return ExitCode::from(2);
        }
    };
    let s = |k: &str| hello.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let (app, role, node) = (s("app"), s("role"), s("node"));
    println!("hello {app}/{role} on {node} mode {mode}");
    match mode.as_str() {
        "echo" => {
            if let Err(e) = client.call("bus.serve", json!({"patterns": ["echo.*"]})) {
                eprintln!("fake-service: bus.serve: {e}");
                return ExitCode::from(1);
            }
            println!("serving echo.*");
            // notifications end when the socket closes
            for n in notes {
                if n.method != "bus.request" {
                    continue;
                }
                let id = n.params.get("id").cloned().unwrap_or(Value::Null);
                let data = n.params.get("msg").and_then(|m| m.get("data")).cloned().unwrap_or(Value::Null);
                let topic = n.params.get("msg").and_then(|m| m.get("topic")).and_then(Value::as_str).unwrap_or_default().to_owned();
                println!("request {topic}");
                if let Err(e) = client.call("bus.respond", json!({"id": id, "ok": {"node": node, "role": role, "data": data}})) {
                    eprintln!("fake-service: bus.respond: {e}");
                }
            }
            ExitCode::SUCCESS
        }
        "worker" => {
            let to = format!("role:{app}/server");
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                match client.call_timeout("bus.request", json!({"to": to, "topic": "echo.hi", "data": {"from": node}, "timeout_ms": 5000}), Duration::from_secs(10)) {
                    Ok(r) => {
                        println!("reply {}", r.get("reply").cloned().unwrap_or(Value::Null));
                        break;
                    }
                    // the server may not be up yet: retry what can heal
                    Err(e) if std::time::Instant::now() < deadline && (e.is_retryable() || e.code == ErrorCode::NotFound) && !client.is_closed() => {
                        println!("retry {e}");
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Err(e) => {
                        println!("error {e}");
                        break;
                    }
                }
            }
            for _ in notes {} // idle until the socket closes
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("fake-service: unknown FAKE_SERVICE {other:?} (echo | worker)");
            ExitCode::from(2)
        }
    }
}
