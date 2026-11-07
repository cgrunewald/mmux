//! A tiny HTTP CONNECT proxy on loopback for tests (CONTRACTS §5.3.6; bead f14).
//! Test support only: binds `127.0.0.1:0` and tunnels only to loopback targets.

use std::{
    io,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use base64::Engine;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// What the proxy saw, and switches to refuse.
#[derive(Debug, Default)]
pub struct ProxyCounters {
    /// CONNECTs that got a tunnel (200).
    pub connects: AtomicU64,
    /// Bytes carried through tunnels, both directions.
    pub bytes: AtomicU64,
    /// When set, CONNECT → 403.
    pub deny: AtomicBool,
    /// When set to `user:pass`, CONNECT without matching Basic auth → 407.
    pub require_auth: Mutex<Option<String>>,
    /// CONNECTs answered with 403 / 407.
    pub refused: AtomicU64,
}

impl ProxyCounters {
    pub fn connects(&self) -> u64 { self.connects.load(Ordering::SeqCst) }

    pub fn bytes(&self) -> u64 { self.bytes.load(Ordering::SeqCst) }

    pub fn refused(&self) -> u64 { self.refused.load(Ordering::SeqCst) }

    pub fn set_deny(&self, on: bool) { self.deny.store(on, Ordering::SeqCst) }

    pub fn set_auth(&self, user_pass: Option<&str>) { *self.require_auth.lock().unwrap_or_else(|p| p.into_inner()) = user_pass.map(str::to_string) }
}

/// The proxy.
pub struct CONNECTProxy;

impl CONNECTProxy {
    /// Bind `127.0.0.1:0` and serve until the runtime ends.
    pub async fn start() -> io::Result<(SocketAddr, Arc<ProxyCounters>)> {
        let l = TcpListener::bind("127.0.0.1:0").await?;
        let addr = l.local_addr()?;
        let counters = Arc::new(ProxyCounters::default());
        let c = counters.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                tokio::spawn(serve(s, c.clone()));
            }
        });
        Ok((addr, counters))
    }
}

async fn reply(s: &mut TcpStream, status: &str) { let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await; }

async fn serve(mut s: TcpStream, c: Arc<ProxyCounters>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte).await {
            Ok(1) if head.len() < 16 * 1024 => head.push(byte[0]),
            _ => return,
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default().to_string());
    if method != "CONNECT" {
        return reply(&mut s, "405 Method Not Allowed").await;
    }
    if c.deny.load(Ordering::SeqCst) {
        c.refused.fetch_add(1, Ordering::SeqCst);
        return reply(&mut s, "403 Forbidden").await;
    }
    let want = c.require_auth.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(want) = want {
        let expect = format!("basic {}", base64::engine::general_purpose::STANDARD.encode(want));
        let ok = lines.any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("proxy-authorization") && v.trim().eq_ignore_ascii_case(&expect)));
        if !ok {
            c.refused.fetch_add(1, Ordering::SeqCst);
            return reply(&mut s, "407 Proxy Authentication Required").await;
        }
    }
    // Loopback targets only: this proxy must never reach off the machine.
    let up = match tokio::net::lookup_host(&target).await.ok().and_then(|mut a| a.find(|a| a.ip().is_loopback())) {
        Some(a) => TcpStream::connect(a).await,
        None => return reply(&mut s, "403 Forbidden").await,
    };
    let up = match up {
        Ok(u) => u,
        Err(_) => return reply(&mut s, "502 Bad Gateway").await,
    };
    if s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.is_err() {
        return;
    }
    c.connects.fetch_add(1, Ordering::SeqCst);
    let (cr, cw) = s.into_split();
    let (ur, uw) = up.into_split();
    tokio::join!(pump(cr, uw, c.clone()), pump(ur, cw, c));
}

async fn pump(mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, c: Arc<ProxyCounters>) {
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
