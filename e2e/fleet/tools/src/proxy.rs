//! `fleet-proxy --listen ADDR --allow HOST:PORT[,HOST:PORT…]`: the devbox egress proxy of the
//! real fleet e2e (bead f42). An HTTP CONNECT proxy like `mmux_link::testproxy` (same request
//! handling and counters), but on a container network: it listens on ADDR and tunnels only to the
//! allowed targets (the hub), never anywhere else.
//!
//! ```text
//!  devbox-8 (HTTPS_PROXY=http://proxy:3128) ── CONNECT hub:8443 ──► 200 ──► TLS + ws to the hub
//!  GET /stats ──► {"connects":N,"bytes":N,"refused":N,"clients":{"<ip>":N}}   (the e2e reads it)
//! ```
//!
//! One line per CONNECT on stdout (client, target, status); never the tunneled bytes.

use std::{
    collections::BTreeMap,
    io::Write,
    net::SocketAddr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpListener, TcpStream,
    },
};

#[derive(Default)]
struct Counters {
    connects: AtomicU64,
    bytes: AtomicU64,
    refused: AtomicU64,
    clients: Mutex<BTreeMap<String, u64>>,
}

impl Counters {
    fn json(&self) -> String {
        serde_json::json!({
            "connects": self.connects.load(Ordering::SeqCst),
            "bytes": self.bytes.load(Ordering::SeqCst),
            "refused": self.refused.load(Ordering::SeqCst),
            "clients": *self.clients.lock().unwrap_or_else(|p| p.into_inner()),
        })
        .to_string()
    }
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

async fn reply(s: &mut TcpStream, status: &str, body: &str) {
    let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
}

async fn serve(mut s: TcpStream, peer: SocketAddr, allow: Arc<Vec<String>>, c: Arc<Counters>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte).await {
            Ok(1) if head.len() < 16 * 1024 => head.push(byte[0]),
            _ => return,
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut first = text.split("\r\n").next().unwrap_or_default().split_whitespace();
    let (method, target) = (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
    if method == "GET" && target == "/stats" {
        return reply(&mut s, "200 OK", &c.json()).await;
    }
    if method != "CONNECT" {
        return reply(&mut s, "405 Method Not Allowed", "").await;
    }
    if !allow.iter().any(|a| *a == target) {
        c.refused.fetch_add(1, Ordering::SeqCst);
        say(&format!("refused {} -> {target} (not allowed)", peer.ip()));
        return reply(&mut s, "403 Forbidden", "").await;
    }
    let up = match TcpStream::connect(&target).await {
        Ok(u) => u,
        Err(e) => {
            say(&format!("502 {} -> {target}: {e}", peer.ip()));
            return reply(&mut s, "502 Bad Gateway", "").await;
        }
    };
    if s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.is_err() {
        return;
    }
    c.connects.fetch_add(1, Ordering::SeqCst);
    *c.clients.lock().unwrap_or_else(|p| p.into_inner()).entry(peer.ip().to_string()).or_default() += 1;
    say(&format!("CONNECT {} -> {target} 200", peer.ip()));
    let (cr, cw) = s.into_split();
    let (ur, uw) = up.into_split();
    tokio::join!(pump(cr, uw, c.clone()), pump(ur, cw, c));
}

async fn pump(mut r: OwnedReadHalf, mut w: OwnedWriteHalf, c: Arc<Counters>) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                c.bytes.fetch_add(n as u64, Ordering::SeqCst);
                if w.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = w.shutdown().await;
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut listen, mut allow) = (String::from("0.0.0.0:3128"), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--listen", Some(v)) => listen = v.clone(),
            ("--allow", Some(v)) => allow.extend(v.split(',').filter(|s| !s.is_empty()).map(str::to_owned)),
            _ => {
                eprintln!("usage: fleet-proxy --listen ADDR --allow HOST:PORT[,HOST:PORT…]");
                std::process::exit(2);
            }
        }
    }
    if allow.is_empty() {
        eprintln!("fleet-proxy: --allow is required (the proxy tunnels only to listed targets)");
        std::process::exit(2);
    }
    let l = match TcpListener::bind(&listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("fleet-proxy: bind {listen}: {e}");
            std::process::exit(1);
        }
    };
    say(&format!("fleet-proxy listening on {listen}, allow {}", allow.join(",")));
    let (allow, c) = (Arc::new(allow), Arc::new(Counters::default()));
    loop {
        match l.accept().await {
            Ok((s, peer)) => {
                tokio::spawn(serve(s, peer, allow.clone(), c.clone()));
            }
            Err(e) => eprintln!("fleet-proxy: accept: {e}"),
        }
    }
}
