//! `mmux-link-pipe`: a test link driver (CONTRACTS §5.4) that carries frames
//! over plain TCP as 4-byte big-endian length + payload.
//!
//! ```text
//!  bus ⇄ newline JSON (stdin/stdout) ⇄ mmux-link-pipe ⇄ tcp [len u32 BE | bytes]… ⇄ peer pipe
//! ```
//!
//! Usage: `mmux-link-pipe [--name N] [--listen tcp://127.0.0.1:0] [--via-connect host:port]
//!         [--garble-every N] [--exit-after N] [--no-ready] [--oversize]`
//!
//! - `--listen`: bind at start, report the bound URL in `ready.listen`, add cap `listen`;
//!   inbound conns are announced (`accept`) once the bus sent `listen`. Accept ids start at 2³².
//! - `--via-connect`: dial through an HTTP CONNECT proxy (a dial's own `proxy` field also works;
//!   `"env"` = `$HTTPS_PROXY`).
//! - Misbehaviour for tests: `--garble-every N` sends every Nth inbound frame of a conn as
//!   invalid base64; `--exit-after N` exits (code 3) once N frames passed in either direction
//!   (bus → tcp counted after the write);
//!   `--no-ready` never answers `hello`; `--oversize` replaces the first inbound frame of each
//!   conn with a line over 2 MiB.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};

const MAX_FRAME: usize = 1 << 20;

#[derive(Default, Clone)]
struct Opts {
    name: String,
    listen: Option<String>,
    via: Option<String>,
    garble_every: u64,
    exit_after: u64,
    no_ready: bool,
    oversize: bool,
}

#[derive(Deserialize)]
struct Cmd {
    op: String,
    #[serde(default)]
    conn: u64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    b64: String,
    #[serde(default)]
    proxy: Option<String>,
}

type Out = mpsc::UnboundedSender<String>;
type Conns = Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<Option<Vec<u8>>>>>>;

struct Ctx {
    opts: Opts,
    out: Out,
    conns: Conns,
    frames: AtomicU64,
}

impl Ctx {
    fn count_frame(&self) {
        let n = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
        if self.opts.exit_after > 0 && n >= self.opts.exit_after {
            eprintln!("mmux-link-pipe: exiting after {n} frames (--exit-after)");
            std::process::exit(3);
        }
    }
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts { name: "pipe".into(), ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--name" => o.name = val()?,
            "--listen" => o.listen = Some(val()?),
            "--via-connect" => o.via = Some(val()?),
            "--garble-every" => o.garble_every = val()?.parse().map_err(|e| format!("--garble-every: {e}"))?,
            "--exit-after" => o.exit_after = val()?.parse().map_err(|e| format!("--exit-after: {e}"))?,
            "--no-ready" => o.no_ready = true,
            "--oversize" => o.oversize = true,
            _ => return Err(format!("unknown flag {a}")),
        }
    }
    Ok(o)
}

fn host_port(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("tcp://").ok_or_else(|| format!("{url}: want tcp://host:port"))?;
    Ok(rest.trim_end_matches('/').to_owned())
}

fn proxy_addr(p: &str) -> Result<String, String> {
    let p = if p == "env" { std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")).map_err(|_| "proxy=env but HTTPS_PROXY unset".to_owned())? } else { p.to_owned() };
    Ok(p.trim_start_matches("http://").trim_end_matches('/').to_owned())
}

async fn connect(target: &str, proxy: Option<&str>) -> Result<TcpStream, String> {
    let Some(proxy) = proxy else { return TcpStream::connect(target).await.map_err(|e| e.to_string()) };
    let mut s = TcpStream::connect(proxy_addr(proxy)?).await.map_err(|e| format!("proxy: {e}"))?;
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).await.map_err(|e| format!("proxy: {e}"))?;
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 || s.read(&mut b).await.map_err(|e| format!("proxy: {e}"))? == 0 {
            return Err("proxy: bad CONNECT response".into());
        }
        head.push(b[0]);
    }
    let status = String::from_utf8_lossy(&head);
    let line = status.lines().next().unwrap_or_default();
    if line.split_whitespace().nth(1) != Some("200") {
        return Err(format!("proxy: {line}"));
    }
    Ok(s)
}

/// Start the two halves of one conn: tcp → bus frames, bus frames → tcp.
fn run_conn(ctx: Arc<Ctx>, id: u64, s: TcpStream) {
    let (mut rd, mut wr) = s.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
    ctx.conns.lock().unwrap().insert(id, tx);
    let wctx = ctx.clone();
    tokio::spawn(async move {
        while let Some(Some(b)) = rx.recv().await {
            let len = (b.len() as u32).to_be_bytes();
            if wr.write_all(&len).await.is_err() || wr.write_all(&b).await.is_err() || wr.flush().await.is_err() {
                break;
            }
            wctx.count_frame();
        }
        let _ = wr.shutdown().await;
    });
    tokio::spawn(async move {
        let mut n = 0u64;
        let reason = loop {
            let mut len = [0u8; 4];
            if rd.read_exact(&mut len).await.is_err() {
                break "eof".to_owned();
            }
            let len = u32::from_be_bytes(len) as usize;
            if len > MAX_FRAME {
                break "frame too large".to_owned();
            }
            let mut b = vec![0u8; len];
            if rd.read_exact(&mut b).await.is_err() {
                break "eof".to_owned();
            }
            n += 1;
            let line = if ctx.opts.oversize && n == 1 {
                json!({"op": "frame", "conn": id, "b64": "A".repeat((2 << 20) + 16)}).to_string()
            } else if ctx.opts.garble_every > 0 && n % ctx.opts.garble_every == 0 {
                json!({"op": "frame", "conn": id, "b64": "!!not base64!!"}).to_string()
            } else {
                json!({"op": "frame", "conn": id, "b64": B64.encode(&b)}).to_string()
            };
            let _ = ctx.out.send(line);
            ctx.count_frame();
        };
        if ctx.conns.lock().unwrap().remove(&id).is_some() {
            let _ = ctx.out.send(json!({"op": "closed", "conn": id, "reason": reason}).to_string());
        }
    });
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("mmux-link-pipe: {e}");
            std::process::exit(2);
        }
    };
    let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(mut l) = out_rx.recv().await {
            l.push('\n');
            if stdout.write_all(l.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                std::process::exit(0);
            }
        }
    });
    let listener = match &opts.listen {
        Some(url) => match host_port(url) {
            Ok(hp) => match TcpListener::bind(&hp).await {
                Ok(l) => Some(l),
                Err(e) => {
                    eprintln!("mmux-link-pipe: bind {hp}: {e}");
                    std::process::exit(1);
                }
            },
            Err(e) => {
                eprintln!("mmux-link-pipe: {e}");
                std::process::exit(2);
            }
        },
        None => None,
    };
    let ctx = Arc::new(Ctx { opts: opts.clone(), out: out.clone(), conns: Arc::default(), frames: AtomicU64::new(0) });
    let mut listener = listener;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(c) = serde_json::from_str::<Cmd>(&line) else {
            let _ = out.send(json!({"op": "log", "level": "warn", "msg": "unparsable line from bus"}).to_string());
            continue;
        };
        match c.op.as_str() {
            "hello" => {
                if opts.no_ready {
                    continue;
                }
                let mut caps = vec!["dial"];
                let mut ready = json!({"op": "ready", "name": opts.name});
                if let Some(l) = &listener {
                    caps.push("listen");
                    ready["listen"] = json!(format!("tcp://{}", l.local_addr().map(|a| a.to_string()).unwrap_or_default()));
                }
                ready["caps"] = json!(caps);
                let _ = out.send(ready.to_string());
            }
            "listen" => {
                let Some(l) = listener.take() else {
                    let _ = out.send(json!({"op": "log", "level": "warn", "msg": "listen without --listen"}).to_string());
                    continue;
                };
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let mut next = 1u64 << 32;
                    while let Ok((s, remote)) = l.accept().await {
                        let id = next;
                        next += 1;
                        let _ = ctx.out.send(json!({"op": "accept", "conn": id, "remote": remote.to_string()}).to_string());
                        run_conn(ctx.clone(), id, s);
                    }
                });
            }
            "dial" => {
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let proxy = c.proxy.clone().or_else(|| ctx.opts.via.clone());
                    let r = match host_port(&c.url) {
                        Ok(hp) => connect(&hp, proxy.as_deref()).await,
                        Err(e) => Err(e),
                    };
                    match r {
                        Ok(s) => {
                            let _ = ctx.out.send(json!({"op": "open", "conn": c.conn}).to_string());
                            run_conn(ctx, c.conn, s);
                        }
                        Err(reason) => {
                            let _ = ctx.out.send(json!({"op": "closed", "conn": c.conn, "reason": reason}).to_string());
                        }
                    }
                });
            }
            "frame" => {
                let tx = ctx.conns.lock().unwrap().get(&c.conn).cloned();
                match (tx, B64.decode(&c.b64)) {
                    (Some(tx), Ok(b)) => {
                        let _ = tx.send(Some(b));
                    }
                    (Some(_), Err(_)) => {
                        ctx.conns.lock().unwrap().remove(&c.conn);
                        let _ = out.send(json!({"op": "closed", "conn": c.conn, "reason": "bad b64 from bus"}).to_string());
                    }
                    (None, _) => {}
                }
            }
            "close" => {
                if let Some(tx) = ctx.conns.lock().unwrap().remove(&c.conn) {
                    let _ = tx.send(None);
                }
            }
            other => {
                let _ = out.send(json!({"op": "log", "level": "debug", "msg": format!("unknown op {other}")}).to_string());
            }
        }
    }
    // stdin closed: the bus is gone, nothing left to say.
    writer.abort();
    std::process::exit(0);
}
