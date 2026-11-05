//! `mmux signal` / `mmux listen` (docs/relay.html "CLI"), on any node, against
//! `$MMUXD_SOCKET` (see [`crate::open::cli_socket`]).
//!
//! ```text
//! mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]
//!     exit 0 ok (prints the reply JSON with --wait); 3 denied, 4 relay down, 5 timeout, 6 no handler, 2 usage
//! mmux listen <pattern>... [--once] [--json]     # JSON lines: {"id","topic","from","kind","data"}
//! ```
//!
//! `signal` = one `bus.publish` (`--wait` makes it a request; `hops` from
//! `$MMUX_BUS_HOPS`, which hooks get); `listen` =
//! `bus.listen` then print each `bus.inbound` event. Data is JSON on the
//! command line and msgpack on the wire ([`mmux_plugin_host::convert`]).

use std::{io::Read, time::Duration};

use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, ProtoError, RpcError},
    events::t,
    frame::FrameKind,
    methods::{m, Method},
    relay::{BusKind, BusListenParams, BusMsg, BusPublishParams, BusPublishResult, DEFAULT_REQUEST_TIMEOUT_MS},
    Envelope, Frame, Request,
};

use crate::{open::cli_socket, testclient::TestClient};

pub const SIGNAL_USAGE: &str = "usage: mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]";
pub const LISTEN_USAGE: &str = "usage: mmux listen <pattern>... [--once] [--json]";

/// Exit code for an RPC error (CONTRACTS "CLI").
pub fn exit_code(e: &RpcError) -> i32 {
    match e.code {
        ErrorCode::PermissionDenied => 3,
        ErrorCode::RelayDown => 4,
        ErrorCode::Timeout => 5,
        ErrorCode::NotFound => 6,
        ErrorCode::InvalidParams => 2,
        _ => 1,
    }
}

/// `10m`, `30s`, `500ms`, `1h`, or bare milliseconds.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let ms = match unit {
        "" | "ms" => n,
        "s" => n.checked_mul(1000)?,
        "m" => n.checked_mul(60_000)?,
        "h" => n.checked_mul(3_600_000)?,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())
}

async fn connect() -> Result<TestClient, String> {
    let sock = cli_socket();
    let mut c = TestClient::connect(&sock).await.map_err(|e| format!("{}: {e}", sock.display()))?;
    c.hello().await.map_err(|e| e.to_string())?;
    Ok(c)
}

/// Parsed `mmux signal` arguments.
#[derive(Debug, Default, PartialEq)]
struct SignalArgs {
    topic: String,
    data: Option<String>,
    to: Option<String>,
    durable: bool,
    ttl: Option<Duration>,
    wait: bool,
    timeout: Option<Duration>,
}

fn parse_signal(args: &[String]) -> Result<SignalArgs, String> {
    let mut a = SignalArgs::default();
    let mut pos = Vec::new();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let mut val = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match x.as_str() {
            "--to" => a.to = Some(val("--to")?),
            "--durable" => a.durable = true,
            "--wait" => a.wait = true,
            "--ttl" => a.ttl = Some(parse_duration(&val("--ttl")?).ok_or("bad --ttl")?),
            "--timeout" => a.timeout = Some(parse_duration(&val("--timeout")?).ok_or("bad --timeout")?),
            "-h" | "--help" => return Err(String::new()),
            "-" => pos.push(x.clone()),
            f if f.starts_with("--") => return Err(format!("unknown flag {f}")),
            _ => pos.push(x.clone()),
        }
    }
    match pos.len() {
        1 | 2 => {
            a.topic = pos.remove(0);
            a.data = pos.pop();
        }
        _ => return Err("expected <topic> [<json> | -]".into()),
    }
    if a.timeout.is_some() && !a.wait {
        return Err("--timeout needs --wait".into());
    }
    Ok(a)
}

/// `$MMUX_BUS_HOPS` (set for hooks): the hops of the message being handled,
/// so a hook's `mmux signal` carries them on and a republish loop dies at
/// `MAX_HOPS`. Unset or unparsable → 0 (a fresh message).
pub fn env_hops() -> u8 { std::env::var("MMUX_BUS_HOPS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0) }

/// `mmux signal …` (args after `signal`): exit code.
pub fn signal(args: &[String]) -> i32 {
    let a = match parse_signal(args) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("mmux signal: {e}");
            }
            eprintln!("{SIGNAL_USAGE}");
            return 2;
        }
    };
    let text = match a.data.as_deref() {
        None => None,
        Some("-") => {
            let mut s = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut s) {
                eprintln!("mmux signal: stdin: {e}");
                return 2;
            }
            Some(s)
        }
        Some(s) => Some(s.to_owned()),
    };
    let data = match text.map(|t| serde_json::from_str::<serde_json::Value>(&t)) {
        None => mmux_proto::Value::Nil,
        Some(Ok(j)) => json_to_mp(&j),
        Some(Err(e)) => {
            eprintln!("mmux signal: data is not JSON: {e}");
            return 2;
        }
    };
    let ms = |d: Option<Duration>| d.map(|d| d.as_millis() as u64).unwrap_or(0);
    let p = BusPublishParams {
        topic: a.topic,
        kind: if a.wait { BusKind::Request } else { BusKind::Signal },
        to: a.to,
        data,
        durable: a.durable,
        ttl_ms: ms(a.ttl),
        timeout_ms: ms(a.timeout),
        hops: env_hops(),
        ..Default::default()
    };
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux signal: {e}");
            return 1;
        }
    };
    // The daemon bounds a request by its timeout; wait a little longer for its answer.
    let wait_for = Duration::from_millis(if p.timeout_ms > 0 { p.timeout_ms } else if p.ttl_ms > 0 { p.ttl_ms } else { DEFAULT_REQUEST_TIMEOUT_MS }) + Duration::from_secs(5);
    let r = rt.block_on(async {
        let mut c = connect().await.map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
        publish(&mut c, &p, wait_for).await
    });
    match r {
        Ok(res) => {
            if a.wait {
                println!("{}", mp_to_json(&res.reply.unwrap_or(mmux_proto::Value::Nil)));
            } else if res.queued {
                eprintln!("mmux signal: queued {} (no relay attached)", res.id);
            }
            0
        }
        Err(e) => {
            eprintln!("mmux signal: {}", e.message);
            exit_code(&e)
        }
    }
}

/// One `bus.publish` round trip, waiting up to `wait_for` for the response
/// (`TestClient::call` gives up after 20 s; a request may wait longer).
async fn publish(c: &mut TestClient, p: &BusPublishParams, wait_for: Duration) -> Result<BusPublishResult, RpcError> {
    const ID: u64 = 1 << 32;
    let internal = |e: ProtoError| RpcError::new(ErrorCode::Internal, e.to_string());
    let params = mmux_proto::value::to_value(p).map_err(|e| e.to_rpc())?;
    let req = Request { id: ID, method: m::BusPublish::NAME.into(), params };
    c.send(Frame::ctrl(&Envelope::Request(req)).map_err(internal)?).await.map_err(internal)?;
    let deadline = tokio::time::Instant::now() + wait_for;
    loop {
        let f = match tokio::time::timeout_at(deadline, c.recv()).await {
            Ok(f) => f.map_err(internal)?,
            Err(_) => return Err(RpcError::new(ErrorCode::Timeout, "no answer from mmuxd")),
        };
        if f.kind != FrameKind::Ctrl {
            continue;
        }
        if let Ok(Envelope::Response(r)) = f.envelope() {
            if r.id == ID {
                return mmux_proto::value::from_params(&r.result?).map_err(|e| e.to_rpc());
            }
        }
    }
}

/// One `bus.inbound` message as a JSON line.
pub fn msg_json(m: &BusMsg) -> serde_json::Value {
    let kind = match m.kind {
        BusKind::Signal => "signal",
        BusKind::Request => "request",
    };
    serde_json::json!({ "id": m.id, "topic": m.topic, "from": m.from, "kind": kind, "data": mp_to_json(&m.data) })
}

/// `mmux listen …` (args after `listen`): exit code.
pub fn listen(args: &[String]) -> i32 {
    let (mut once, mut json, mut patterns) = (false, false, Vec::new());
    for a in args {
        match a.as_str() {
            "--once" => once = true,
            "--json" => json = true,
            f if f.starts_with('-') => {
                if f != "-h" && f != "--help" {
                    eprintln!("mmux listen: unknown flag {f}");
                }
                eprintln!("{LISTEN_USAGE}");
                return 2;
            }
            p => patterns.push(p.to_owned()),
        }
    }
    if patterns.is_empty() {
        eprintln!("{LISTEN_USAGE}");
        return 2;
    }
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux listen: {e}");
            return 1;
        }
    };
    rt.block_on(async {
        let mut c = match connect().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("mmux listen: {e}");
                return 1;
            }
        };
        match c.call::<m::BusListen>(&BusListenParams { patterns }).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                eprintln!("mmux listen: {}", e.message);
                return exit_code(&e);
            }
            Err(e) => {
                eprintln!("mmux listen: {e}");
                return 1;
            }
        }
        const WAIT: Duration = Duration::from_secs(3600);
        loop {
            while let Some(e) = c.events.pop_front() {
                let Ok(msg) = e.decode::<t::BusInbound>() else { continue };
                if json {
                    println!("{}", msg_json(&msg));
                } else {
                    println!("{} {} {}", msg.from, msg.topic, mp_to_json(&msg.data));
                }
                if once {
                    return 0;
                }
            }
            let start = tokio::time::Instant::now();
            if !c.wait_until(WAIT, |c| !c.events.is_empty()).await && start.elapsed() < WAIT {
                eprintln!("mmux listen: connection closed");
                return 1;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn parses_signal_args() {
        let a = parse_signal(&s(&["demo.ping", "{\"n\":1}", "--to", "beta", "--ttl", "10m"])).unwrap();
        assert_eq!((a.topic.as_str(), a.data.as_deref(), a.to.as_deref()), ("demo.ping", Some("{\"n\":1}"), Some("beta")));
        assert_eq!(a.ttl, Some(Duration::from_secs(600)));
        assert!(parse_signal(&s(&["a", "b", "c"])).is_err());
        assert!(parse_signal(&s(&["a", "--timeout", "1s"])).is_err(), "--timeout without --wait");
        assert!(parse_signal(&s(&["a", "--ttl"])).is_err());
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("1x"), None);
    }
}
