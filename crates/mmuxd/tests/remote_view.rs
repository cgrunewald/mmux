//! Remote view (docs/briefs/remote-view.md): R-PORTFWD (mmux-core's loopback
//! forwarder against a real in-process mmuxd) and R-OPEN (`pane.open`, OSC
//! 1337;MmuxOpen, `mmux open` via the argv[0] link, page live reload).

mod common;

use std::{sync::Arc, time::Duration};

use common::*;
use mmux_core::{
    conn::{Backoff, ConnState, ConnectOpts, HostConn, PortForward},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_proto::{
    error::ErrorCode,
    events::t,
    frame::{Frame, FrameKind},
    methods::{m, PaneOpenParams, PaneSpawnParams, ResourceContent, ResourceOpenParams, StreamKind},
    model::{PaneKind, ResourceKind, Size},
    stream::FetchMsg,
    Event,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

async fn host_conn(env: &Env) -> HostConn {
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(env.sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: "remote-view-test".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    HostConn::connect("atlas", c, ui, opts).await.unwrap()
}

/// TCP echo server; returns its port. Echoes until the peer closes.
async fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

fn pattern(seed: u32, n: usize) -> Vec<u8> { (0..n as u32).map(|i| (i.wrapping_mul(2654435761).wrapping_add(seed) >> 13) as u8).collect() }

/// Write `data` and read the same number of bytes back concurrently.
async fn roundtrip(port: u16, data: Vec<u8>) -> Vec<u8> {
    let s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut r, mut w) = s.into_split();
    let n = data.len();
    let wr = tokio::spawn(async move {
        w.write_all(&data).await.unwrap();
        w
    });
    let mut got = vec![0u8; n];
    tokio::time::timeout(T, r.read_exact(&mut got)).await.expect("echo timed out").unwrap();
    drop(wr.await.unwrap());
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn portfwd_bytes_both_ways_many_conns_and_close() {
    let env = start().await;
    let hc = host_conn(&env).await;
    let port = echo_server().await;
    let fwd = PortForward::start(hc.clone(), port).await.unwrap();
    assert_ne!(fwd.local_port(), port);
    assert_eq!(fwd.url(""), format!("http://127.0.0.1:{}/", fwd.local_port()));

    // 1. one big transfer: 3 MiB each way (> the 512 KiB windows: CREDIT both ways)
    let big = pattern(7, 3 << 20);
    assert!(roundtrip(fwd.local_port(), big.clone()).await == big, "3 MiB echoed intact");

    // 2. many concurrent connections, each its own channel, no cross-talk
    let mut js = Vec::new();
    for i in 0..24u32 {
        let lp = fwd.local_port();
        js.push(tokio::spawn(async move {
            let d = pattern(i, 64 * 1024 + i as usize * 997);
            (roundtrip(lp, d.clone()).await == d, i)
        }));
    }
    for j in js {
        let (ok, i) = j.await.unwrap();
        assert!(ok, "connection {i} mixed up");
    }
    let s = fwd.stats();
    assert_eq!(s.accepted, 25);
    assert_eq!(s.failed, 0);
    assert!(s.bytes_up >= 3 << 20 && s.bytes_down >= 3 << 20, "{s:?}");
    // channels close with their sockets
    for _ in 0..100 {
        if fwd.stats().active == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fwd.stats().active, 0, "every channel closed");

    // 3. the remote side closing ends the local socket (EOF)
    let one_shot = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            s.write_all(b"bye").await.unwrap();
        });
        p
    };
    let f2 = PortForward::start(hc.clone(), one_shot).await.unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", f2.local_port())).await.unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(T, s.read_to_end(&mut got)).await.expect("EOF after remote close").unwrap();
    assert_eq!(got, b"bye");

    // 4. nothing listening on the host → a readable 502, not a reset
    let dead = { TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port() };
    let f3 = PortForward::start(hc.clone(), dead).await.unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", f3.local_port())).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut got = String::new();
    tokio::time::timeout(T, s.read_to_string(&mut got)).await.unwrap().unwrap();
    assert!(got.starts_with("HTTP/1.1 502"), "{got}");
    assert!(got.contains(&format!("127.0.0.1:{dead} on atlas")), "{got}");
    assert_eq!(f3.stats().failed, 1);

    // 5. close: listener stops accepting
    let lp = fwd.local_port();
    fwd.close();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let r = TcpStream::connect(("127.0.0.1", lp)).await;
    assert!(r.is_err(), "listener closed after close()");
    hc.close();
}

/// HTTP upgrade + websocket frames both ways over one long-lived channel
/// (HMR shape): the forwarder is raw TCP, so the upgrade just works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn portfwd_websocket_upgrade_echo() {
    let env = start().await;
    let hc = host_conn(&env).await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).await.unwrap();
            req.push(b[0]);
        }
        assert!(String::from_utf8_lossy(&req).contains("Upgrade: websocket"));
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
        // server push before any client frame (HMR "connected")
        s.write_all(&ws_frame(b"{\"type\":\"connected\"}", None)).await.unwrap();
        loop {
            let Some(msg) = read_ws(&mut s).await else { return };
            let mut reply = b"echo:".to_vec();
            reply.extend(msg);
            s.write_all(&ws_frame(&reply, None)).await.unwrap();
        }
    });
    let fwd = PortForward::start(hc.clone(), port).await.unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", fwd.local_port())).await.unwrap();
    s.write_all(b"GET /hmr HTTP/1.1\r\nHost: localhost:5173\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        tokio::time::timeout(T, s.read_exact(&mut b)).await.unwrap().unwrap();
        head.push(b[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&head));
    assert_eq!(read_ws(&mut s).await.unwrap(), b"{\"type\":\"connected\"}");
    for i in 0..50 {
        let m = format!("update {i}");
        s.write_all(&ws_frame(m.as_bytes(), Some([1, 2, 3, 4]))).await.unwrap();
        let back = tokio::time::timeout(T, read_ws(&mut s)).await.unwrap().unwrap();
        assert_eq!(back, format!("echo:{m}").into_bytes());
    }
    assert_eq!(fwd.stats().active, 1, "one long-lived channel");
    hc.close();
}

fn ws_frame(payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut f = vec![0x81u8];
    let mbit = if mask.is_some() { 0x80 } else { 0 };
    if payload.len() < 126 {
        f.push(mbit | payload.len() as u8);
    } else {
        f.push(mbit | 126);
        f.extend((payload.len() as u16).to_be_bytes());
    }
    match mask {
        Some(k) => {
            f.extend(k);
            f.extend(payload.iter().enumerate().map(|(i, b)| b ^ k[i % 4]));
        }
        None => f.extend(payload),
    }
    f
}

async fn read_ws(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await.ok()?;
    let masked = h[1] & 0x80 != 0;
    let mut n = (h[1] & 0x7f) as usize;
    if n == 126 {
        let mut l = [0u8; 2];
        s.read_exact(&mut l).await.ok()?;
        n = u16::from_be_bytes(l) as usize;
    }
    let mut k = [0u8; 4];
    if masked {
        s.read_exact(&mut k).await.ok()?;
    }
    let mut p = vec![0u8; n];
    s.read_exact(&mut p).await.ok()?;
    if masked {
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= k[i % 4];
        }
    }
    Some(p)
}

/// Net cut: the listener survives a dropped connection; a connection made
/// after (or during) the reconnect is forwarded on the resumed connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn portfwd_listener_survives_reconnect() {
    let env = start().await;
    let hc = host_conn(&env).await;
    let port = echo_server().await;
    let fwd = PortForward::start(hc.clone(), port).await.unwrap();
    assert_eq!(roundtrip(fwd.local_port(), b"before".to_vec()).await, b"before");
    // cut the live connection (as a network drop would)
    let mut st = hc.state();
    hc.client().unwrap().shutdown("test: net cut");
    // connect immediately, while reconnecting: it waits for the resumed connection
    let lp = fwd.local_port();
    let during = tokio::spawn(async move { roundtrip(lp, b"during".to_vec()).await });
    let mut saw_reconnecting = false;
    let _ = tokio::time::timeout(T, async {
        loop {
            match &*st.borrow_and_update() {
                ConnState::Reconnecting { .. } => saw_reconnecting = true,
                ConnState::Connected(_) if saw_reconnecting => return,
                _ => {}
            }
            if st.changed().await.is_err() {
                return;
            }
        }
    })
    .await;
    assert!(saw_reconnecting, "the cut was seen");
    assert_eq!(tokio::time::timeout(T, during).await.unwrap().unwrap(), b"during");
    assert_eq!(roundtrip(fwd.local_port(), b"after".to_vec()).await, b"after");
    assert!(fwd.is_open());
    assert_eq!(fwd.stats().failed, 0);
    // host connection closed for good → listener stops
    hc.close();
    for _ in 0..50 {
        if !fwd.is_open() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!fwd.is_open(), "closed host stops the forwarder");
}

// ------------------------------------------------------------------ R-OPEN

fn open_events(c: &TestClient) -> Vec<mmux_proto::methods::PaneOpenResult> {
    c.events.iter().filter(|e: &&Event| e.topic == "pane.open").filter_map(|e| e.decode::<t::PaneOpen>().ok()).collect()
}

use mmuxd::testclient::TestClient;

#[tokio::test(flavor = "multi_thread")]
async fn pane_open_resolves_emits_and_rejects() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let w = env.dir.path().join("w");
    std::fs::create_dir_all(w.join("out")).unwrap();
    std::fs::write(w.join("out/report.html"), "<h1>report</h1>").unwrap();
    std::fs::write(w.join("notes.md"), "# n").unwrap();
    let s = session(&mut c, Some(w.to_str().unwrap())).await;
    let p = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;

    // relative to the pane's cwd
    let r = c.ok::<m::PaneOpen>(&PaneOpenParams { pane: p, target: "out/report.html".into(), cwd: None, source: String::new() }).await;
    assert_eq!((r.kind.clone(), r.uri.as_str(), r.source.as_str()), (ResourceKind::Page, w.join("out/report.html").to_str().unwrap(), "cli"));
    // relative to an explicit cwd (the CLI sends its own)
    let r2 = c.ok::<m::PaneOpen>(&PaneOpenParams { pane: p, target: "report.html".into(), cwd: Some(w.join("out").display().to_string()), source: "cli".into() }).await;
    assert_eq!(r2.uri, r.uri);
    let r3 = c.ok::<m::PaneOpen>(&PaneOpenParams { pane: p, target: "notes.md".into(), cwd: None, source: "click".into() }).await;
    assert_eq!(r3.kind, ResourceKind::File);
    let r4 = c.ok::<m::PaneOpen>(&PaneOpenParams { pane: p, target: "http://localhost:5173/".into(), cwd: None, source: "click".into() }).await;
    assert_eq!(r4.kind, ResourceKind::Url);
    assert!(c.wait_until(T, |c| open_events(c).len() >= 4).await, "event reaches the client");
    let evs = open_events(&c);
    assert_eq!(evs[0], r);
    assert_eq!(evs[3].uri, "http://localhost:5173/");

    // rate limit: burst of 4 used → busy
    let e = c.call::<m::PaneOpen>(&PaneOpenParams { pane: p, target: "notes.md".into(), ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    // unknown pane, missing file
    let e = c.call::<m::PaneOpen>(&PaneOpenParams { pane: mmux_proto::ids::PaneId::new(), target: "notes.md".into(), ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let p2 = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;
    let e = c.call::<m::PaneOpen>(&PaneOpenParams { pane: p2, target: "nope.html".into(), ..Default::default() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(open_events(&c).len(), 4, "refused requests emit nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn osc_mmux_open_from_pane_output() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let w = env.dir.path().join("w");
    std::fs::create_dir_all(&w).unwrap();
    std::fs::write(w.join("report.html"), "<h1>osc</h1>").unwrap();
    let s = session(&mut c, Some(w.to_str().unwrap())).await;
    // BEL- and ST-terminated, plus a refused one (missing file) and a bogus scheme
    let p = spawn(&mut c, s, sh(r"printf 'x\033]1337;MmuxOpen=report.html\007y\033]1337;MmuxOpen=missing.html\033\\\033]1337;MmuxOpen=javascript://x\007'; sleep 5"), (80, 24)).await.pane.id;
    assert!(c.wait_until(T, |c| !open_events(c).is_empty()).await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.wait_until(Duration::from_millis(300), |_| false).await;
    let evs = open_events(&c);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!((evs[0].pane, evs[0].kind.clone(), evs[0].uri.clone(), evs[0].source.as_str()), (p, ResourceKind::Page, w.join("report.html").display().to_string(), "osc"));
}

/// `mmux open out/report.html` typed in a pane: the binary runs as `mmux`
/// (argv[0] link, as bootstrap installs it), finds the daemon through
/// $MMUXD_SOCKET + $MMUX_PANE, the client receives `pane.open`, and the page
/// fetch over FETCH returns the file's bytes. Then the file changes →
/// `resource.changed` for the page (live reload).
#[tokio::test(flavor = "multi_thread")]
async fn mmux_open_cli_in_pane_then_fetch_and_live_reload() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*", "resource.*"]).await;
    let w = env.dir.path().join("w");
    std::fs::create_dir_all(w.join("out")).unwrap();
    let html = "<!doctype html><title>r</title><h1>report from atlas</h1>";
    std::fs::write(w.join("out/report.html"), html).unwrap();
    let bin_dir = env.dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::os::unix::fs::symlink(bin(), bin_dir.join("mmux")).unwrap();
    let s = session(&mut c, Some(w.to_str().unwrap())).await;
    let script = format!("PATH={}:$PATH; mmux open out/report.html; echo rc=$?; mmux open nope.html; echo rc=$?; sleep 5", bin_dir.display());
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Command, argv: Some(sh(&script)), cwd: None, env: None, size: Size { cols: 120, rows: 24 }, private: false })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    assert!(c.wait_until(T, |c| c.text(r.channel).matches("rc=").count() >= 2).await, "{}", c.text(r.channel));
    let out = c.text(r.channel);
    if !(out.contains("mmux: opening page") && out.contains("rc=0")) {
        // GH #18 (CI only, not reproduced): `mmux open: no pane <id>`. Say which panes mmuxd knew and which
        // pane spawned, so the next failure shows whether the pane was missing, replaced or another daemon's.
        let known: Vec<String> = c.ok::<mmux_proto::methods::raw::PaneList>(&mmux_proto::methods::Empty {}).await.panes.iter().map(|p| format!("{} {:?}", p.id, p.argv)).collect();
        panic!("{out}\nspawned pane {} (session {s}), socket {}\npanes mmuxd knows: {known:?}", r.pane.id, env.sock.display());
    }
    assert!(out.contains("mmux open:") && out.contains("rc=1"), "missing file is an error: {out}");
    let evs = open_events(&c);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0].pane, r.pane.id);
    assert_eq!(evs[0].kind, ResourceKind::Page);
    let uri = evs[0].uri.clone();
    // the CLI sends its getcwd() (symlinks resolved, /tmp → /private/tmp on macOS)
    assert_eq!(std::path::Path::new(&uri).canonicalize().unwrap(), w.join("out/report.html").canonicalize().unwrap());

    // what a client does with the event: resource.open{page} + FETCH
    let o = c.ok::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::Page, uri: uri.clone() }).await;
    let ResourceContent::Stream { channel, kind: StreamKind::Fetch } = o.content else { panic!("{:?}", o.content) };
    c.send(Frame::fetch(channel, &FetchMsg::Request { req: 1, path: "report.html".into() }).unwrap()).await.unwrap();
    assert!(c.wait_until(T, |c| c.chan(channel).raw.iter().any(|f| f.kind == FrameKind::Fetch)).await);
    let f = c.chan(channel).raw.into_iter().find(|f| f.kind == FrameKind::Fetch).unwrap();
    let FetchMsg::Response { status, body, .. } = f.fetch_msg().unwrap() else { panic!() };
    assert_eq!((status, body), (200, html.as_bytes().to_vec()));

    // live reload
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::fs::write(w.join("out/report.html"), "<h1>v2</h1>").unwrap();
    assert!(
        c.wait_until(T, |c| c.events.iter().any(|e| e.topic == "resource.changed" && e.decode::<t::ResourceChanged>().is_ok_and(|r| r.id == o.id && r.content.is_none()))).await,
        "resource.changed for the page"
    );
}
