//! C1: client connection layer against the in-process fake daemon and a
//! hand-driven protocol peer (exact CREDIT accounting, out-of-order DATA).

use std::time::Duration;

use bytes::Bytes;
use mmux_core::conn::{fake::FakeDaemon, fake::FakeOpts, ChanMsg, Client, ClientOpts, ConnError};
use mmux_proto::{
    envelope::{Envelope, Response},
    events::t,
    frame::{Frame, FrameKind},
    handshake::{Hello, Welcome},
    harness,
    ids::{ClientId, PaneId},
    methods::{m, AttachStart, Empty, PaneAttachResult, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
    ChannelId, ErrorCode, PROTO_VERSION,
};

fn hello() -> Hello { Hello::new("test", ClientId::new(), &["resume"]) }

async fn connect(d: &FakeDaemon, opts: ClientOpts) -> Client {
    let (a, b) = tokio::io::duplex(64 * 1024);
    d.serve(b);
    Client::connect(a, hello(), opts).await.unwrap().0
}

async fn read_until(ch: &mut mmux_core::conn::PaneChannel, needle: &str, seq: &mut u64, all: &mut Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !String::from_utf8_lossy(all).contains(needle) {
            match ch.recv().await.unwrap() {
                ChanMsg::Data { seq: s, bytes } => {
                    assert_eq!(s, *seq, "DATA seq must be contiguous");
                    *seq += bytes.len() as u64;
                    all.extend_from_slice(&bytes);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {needle:?}; got {:?}", String::from_utf8_lossy(all)));
}

#[tokio::test]
async fn handshake_and_incompatible() {
    let d = FakeDaemon::default();
    let (a, b) = tokio::io::duplex(4096);
    d.serve(b);
    let (c, w) = Client::connect(a, hello(), ClientOpts::default()).await.unwrap();
    assert_eq!(w.proto, PROTO_VERSION);
    assert_eq!(w.host_id, d.host_id);
    assert_eq!(c.welcome().unwrap().daemon_version, "0.1.0-fake");
    let info = c.call::<m::HostInfo>(&Empty {}).await.unwrap();
    assert_eq!(info.host_id, d.host_id);

    let d2 = FakeDaemon::new(FakeOpts { proto: PROTO_VERSION + 1, ..Default::default() });
    let (a, b) = tokio::io::duplex(4096);
    d2.serve(b);
    match Client::connect(a, hello(), ClientOpts::default()).await {
        Err(ConnError::Incompatible(e)) => assert_eq!(e.code, ErrorCode::Incompatible),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("connected to incompatible daemon"),
    }
}

#[tokio::test]
async fn concurrent_requests_correlate() {
    let d = FakeDaemon::default();
    let c = connect(&d, ClientOpts::default()).await;
    let futs = (0..50).map(|i| {
        let c = c.clone();
        async move {
            let s = c.call::<m::SessionCreate>(&SessionCreateParams { name: format!("s{i}"), worktree: None, cwd: None }).await.unwrap();
            assert_eq!(s.name, format!("s{i}"));
        }
    });
    futures::future::join_all(futs).await;
    let l = c.call::<m::SessionList>(&Empty {}).await.unwrap();
    assert_eq!(l.sessions.len(), 50);
    // error responses map to ConnError::Rpc
    let e = c.call::<m::PaneAttach>(&mmux_proto::methods::PaneAttachParams { pane: PaneId::new(), resume_seq: None }).await;
    assert!(matches!(e, Err(ConnError::Rpc(ref r)) if r.code == ErrorCode::NotFound), "{e:?}");
    let e = c.call_raw("no.such.method", mmux_proto::Value::Nil).await;
    assert!(matches!(e, Err(ConnError::Rpc(ref r)) if r.code == ErrorCode::UnknownMethod));
}

#[tokio::test]
async fn events_follow_subscription() {
    let d = FakeDaemon::default();
    let c = connect(&d, ClientOpts::default()).await;
    let mut ev = c.events();
    c.subscribe(&["session.*".into()]).await.unwrap();
    let s = c.call::<m::SessionCreate>(&SessionCreateParams { name: "evt".into(), worktree: None, cwd: None }).await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(2), ev.recv()).await.unwrap().unwrap();
    let data = e.decode::<t::SessionChanged>().unwrap();
    assert_eq!(data.session.unwrap().name, "evt");
    // pane.spawned is not subscribed: must not arrive
    let (_r, _ch) = c
        .pane_spawn(&PaneSpawnParams { session: s.id, kind: PaneKind::Shell, argv: None, cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await
        .unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(150), ev.recv()).await.is_err(), "unsubscribed event delivered");
}

#[tokio::test]
async fn pane_io_seq_and_close() {
    let d = FakeDaemon::default();
    let c = connect(&d, ClientOpts::default()).await;
    let s = c.call::<m::SessionCreate>(&SessionCreateParams { name: "io".into(), worktree: None, cwd: None }).await.unwrap();
    let (r, mut ch) = c
        .pane_spawn(&PaneSpawnParams { session: s.id, kind: PaneKind::Shell, argv: None, cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await
        .unwrap();
    let (mut seq, mut all) = (0u64, Vec::new());
    read_until(&mut ch, "$ ", &mut seq, &mut all).await;
    ch.input().send(b"echo hello\r").await.unwrap();
    read_until(&mut ch, "hello\r\n$ ", &mut seq, &mut all).await;

    // second client attaches: snapshot at the current seq, then live data
    let c2 = connect(&d, ClientOpts::default()).await;
    let (ar, mut ch2) = c2.pane_attach(r.pane.id, None).await.unwrap();
    let AttachStart::Snapshot(snap) = ar.start else { panic!("want snapshot") };
    assert_eq!(snap.seq, seq);
    assert!(String::from_utf8_lossy(&snap.bytes).contains("hello"));
    // resume from an older seq replays exactly the missing bytes
    let c3 = connect(&d, ClientOpts::default()).await;
    let (ar3, mut ch3) = c3.pane_attach(r.pane.id, Some(2)).await.unwrap();
    assert_eq!(ar3.start, AttachStart::Resumed { seq: 2 });
    let (mut s3, mut all3) = (2u64, Vec::new());
    read_until(&mut ch3, "hello\r\n$ ", &mut s3, &mut all3).await;
    assert_eq!(all3, all[2..]);

    ch.input().send(b"exit\r").await.unwrap();
    let (mut s2, mut all2) = (snap.seq, Vec::new());
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ch2.recv()).await.unwrap().unwrap() {
            ChanMsg::Data { seq, bytes } => {
                assert_eq!(seq, s2);
                s2 += bytes.len() as u64;
                all2.extend_from_slice(&bytes);
            }
            ChanMsg::Close(r) => {
                assert_eq!(r.code, None);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(String::from_utf8_lossy(&all2).contains("exit"));
}

#[tokio::test]
async fn bulk_output_needs_credit_topups() {
    // 3 MiB through a 64 KiB window: only possible if CREDIT is topped up.
    let d = FakeDaemon::new(FakeOpts { replay_cap: 8 << 20, ..Default::default() });
    let c = connect(&d, ClientOpts { window: 64 * 1024, ..Default::default() }).await;
    let s = c.call::<m::SessionCreate>(&SessionCreateParams { name: "bulk".into(), worktree: None, cwd: None }).await.unwrap();
    let n = 3 * 1024 * 1024;
    let (_r, mut ch) = c
        .pane_spawn(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["sh".into(), "-c".into(), format!("head -c {n} /dev/zero | tr '\\0' x")]),
            cwd: None,
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        })
        .await
        .unwrap();
    let mut got = 0usize;
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ch.recv()).await.expect("stalled: credit not granted").unwrap() {
            ChanMsg::Data { seq, bytes } => {
                assert_eq!(seq as usize, got);
                got += bytes.len();
            }
            ChanMsg::Close(_) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(got, n);
}

/// Exact CREDIT accounting and DATA that races the attach response.
#[tokio::test]
async fn credit_grants_and_out_of_order_data() {
    let (ca, sa) = tokio::io::duplex(1 << 20);
    let client_task = tokio::spawn(async move { Client::connect(ca, hello(), ClientOpts { window: 4096, ..Default::default() }).await });
    let mut srv = harness::Peer::new(harness::framed(sa));
    let req = srv.next_request().await.unwrap();
    assert_eq!(req.method, "hello");
    srv.respond::<m::Hello>(req.id, Ok(&Welcome { proto: PROTO_VERSION, ..Default::default() })).await.unwrap();
    let (client, _) = client_task.await.unwrap().unwrap();

    let pane = PaneId::new();
    let c2 = client.clone();
    let attach = tokio::spawn(async move { c2.pane_attach(pane, Some(0)).await });
    let req = srv.next_request().await.unwrap();
    assert_eq!(req.method, "pane.attach");
    let ch = ChannelId(7);
    // DATA before the response: the client must hold it for the channel.
    srv.send(Frame::data(ch, 0, b"early")).await.unwrap();
    srv.send_env(&Envelope::Response(Response::ok::<m::PaneAttach>(req.id, &PaneAttachResult { channel: ch, start: AttachStart::Resumed { seq: 0 } }).unwrap()))
        .await
        .unwrap();
    let (_r, mut pc) = attach.await.unwrap().unwrap();
    // initial window grant
    let f = srv.recv().await.unwrap();
    assert_eq!((f.kind, f.channel, f.as_credit()), (FrameKind::Credit, ch, Some(4096)));
    assert_eq!(pc.recv().await.unwrap(), ChanMsg::Data { seq: 0, bytes: Bytes::from_static(b"early") });

    // send 4096 more bytes in 512-byte frames; consume; grants must sum to consumed
    let mut seq = 5u64;
    for _ in 0..8 {
        srv.send(Frame::data(ch, seq, &[b'y'; 512])).await.unwrap();
        seq += 512;
    }
    for _ in 0..8 {
        assert!(matches!(pc.recv().await.unwrap(), ChanMsg::Data { .. }));
    }
    let mut granted = 0u32;
    while granted < 4101 {
        let f = tokio::time::timeout(Duration::from_secs(1), srv.recv()).await.unwrap().unwrap();
        granted += f.as_credit().expect("credit");
    }
    // 5 + 4096 consumed; grants are issued per window/4 = 1024 bytes
    assert_eq!(granted, 4101);
    assert!(tokio::time::timeout(Duration::from_millis(100), srv.recv()).await.is_err(), "over-granted");

    // INPUT frames go out on the channel
    pc.input().send(b"keys").await.unwrap();
    let f = srv.recv().await.unwrap();
    assert_eq!((f.kind, f.channel, &f.payload[..]), (FrameKind::Input, ch, &b"keys"[..]));

    // connection loss: pending calls fail, channels get Lost, closed() resolves
    let c3 = client.clone();
    let pending = tokio::spawn(async move { c3.call::<m::HostInfo>(&Empty {}).await });
    let _ = srv.next_request().await.unwrap();
    drop(srv);
    assert!(matches!(pending.await.unwrap(), Err(ConnError::Closed(_))));
    assert!(matches!(pc.recv().await.unwrap(), ChanMsg::Lost(_)));
    assert_eq!(client.closed().await, "EOF");
}

/// mmuxd's `pane.resync` (extra `channel` + `snapshot` keys) reaches the
/// channel in order with DATA.
#[tokio::test]
async fn resync_is_routed_in_order() {
    use mmux_proto::{envelope::Event, methods::Snapshot, value::to_value};
    let (ca, sa) = tokio::io::duplex(1 << 20);
    let client_task = tokio::spawn(async move { Client::connect(ca, hello(), ClientOpts::default()).await });
    let mut srv = harness::Peer::new(harness::framed(sa));
    let req = srv.next_request().await.unwrap();
    srv.respond::<m::Hello>(req.id, Ok(&Welcome { proto: PROTO_VERSION, ..Default::default() })).await.unwrap();
    let (client, _) = client_task.await.unwrap().unwrap();
    let mut ev = client.events();
    let pane = PaneId::new();
    let c2 = client.clone();
    let attach = tokio::spawn(async move { c2.pane_attach(pane, Some(0)).await });
    let req = srv.next_request().await.unwrap();
    let ch = ChannelId(3);
    srv.send_env(&Envelope::Response(Response::ok::<m::PaneAttach>(req.id, &PaneAttachResult { channel: ch, start: AttachStart::Resumed { seq: 0 } }).unwrap()))
        .await
        .unwrap();
    let (_r, mut pc) = attach.await.unwrap().unwrap();
    srv.send(Frame::data(ch, 0, b"aaa")).await.unwrap();
    let snap = Snapshot { seq: 100, size: Size { cols: 80, rows: 24 }, bytes: b"SNAP".to_vec() , ..Default::default() };
    let data = to_value(&mmux_proto::events::PaneResync { pane, seq: 100, channel: ch, snapshot: Some(snap.clone()) }).unwrap();
    srv.send_env(&Envelope::Event(Event { topic: "pane.resync".into(), data })).await.unwrap();
    srv.send(Frame::data(ch, 100, b"bbb")).await.unwrap();
    assert_eq!(pc.recv().await.unwrap(), ChanMsg::Data { seq: 0, bytes: Bytes::from_static(b"aaa") });
    assert_eq!(pc.recv().await.unwrap(), ChanMsg::Resync(snap));
    assert_eq!(pc.recv().await.unwrap(), ChanMsg::Data { seq: 100, bytes: Bytes::from_static(b"bbb") });
    assert_eq!(ev.recv().await.unwrap().topic, "pane.resync");
}
