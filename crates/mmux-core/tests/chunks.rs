//! Wave 6 client: chunked snapshots (attach, pane.snapshot, in-band resync),
//! host.events_lagged → observer refresh, pane.input_dropped surfaced.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use mmux_core::conn::{
    fake::{FakeConnector, FakeDaemon, FakeOpts},
    host::REFRESH_TOPIC,
    Backoff, ChanMsg, Client, ClientOpts, ConnectOpts, HostConn, PaneOutput,
};
use mmux_core::connector::{ui::ScriptedUi, Ui};
use mmux_proto::{
    envelope::{Envelope, Event, Response},
    events::{t, EventData, EventsLagged, InputDropped, PaneResync, SnapshotChunk},
    frame::Frame,
    handshake::{Hello, Welcome},
    harness,
    ids::{ClientId, PaneId},
    methods::{m, AttachStart, PaneAttachResult, PaneSpawnParams, SessionCreateParams, Snapshot},
    model::{PaneKind, Size},
    value::to_value,
    ChannelId, PROTO_VERSION,
};
use std::sync::atomic::Ordering;
use mmux_proto::Topic;

fn opts() -> ConnectOpts { ConnectOpts { bootstrap: None, backoff: Backoff::new(Duration::from_millis(5), Duration::from_millis(40)), ..Default::default() } }
fn ui() -> Ui { Arc::new(ScriptedUi::default()) }

async fn spawn_big(hc: &HostConn, bytes: usize) -> PaneId {
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "big".into(), worktree: None, cwd: None }).await.unwrap();
    let script = format!("head -c {bytes} /dev/zero | tr '\\0' x; echo; echo END-OF-BIG");
    let (pane, mut ap) = hc
        .spawn(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["sh".into(), "-c".into(), script]),
            cwd: None,
            env: None,
            private: false,
            size: Size { cols: 400, rows: 120 },
        })
        .await
        .unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !String::from_utf8_lossy(&got[got.len().saturating_sub(64)..]).contains("END-OF-BIG") {
            match ap.recv().await.unwrap() {
                PaneOutput::Data { bytes, .. } => got.extend_from_slice(&bytes),
                PaneOutput::Closed(_) => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    ap.detach().await.unwrap();
    pane.id
}

/// A >1 MiB snapshot arrives chunked; attach and pane.snapshot return it whole.
#[tokio::test]
async fn chunked_snapshot_on_attach_and_snapshot() {
    let d = FakeDaemon::new(FakeOpts { snapshot_tail: 3 << 20, replay_cap: 4 << 20, chunk: Some((512 * 1024, 300 * 1024)), ..Default::default() });
    let c = Arc::new(FakeConnector::new(d.clone()));
    let hc = HostConn::connect("h", c, ui(), opts()).await.unwrap();
    let pane = spawn_big(&hc, 1_500_000).await;
    let hist = d.pane_history(pane);
    assert!(hist.len() > 1_400_000);

    // fresh attach (no resume) → Reset with the whole snapshot
    let mut ap = hc.attach(pane, None).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), ap.recv()).await.unwrap().unwrap() {
        PaneOutput::Reset(s) => {
            assert_eq!((s.chunk_id, s.total_len), (None, None));
            assert_eq!(&s.bytes[..7], b"\x1b[H\x1b[2J");
            assert_eq!(&s.bytes[7..], &hist[..], "snapshot corrupted in reassembly");
        }
        o => panic!("{o:?}"),
    }
    let sent = d.chunks_sent.load(Ordering::SeqCst);
    assert!(sent >= 3, "{sent} chunks");
    // pane.snapshot too
    let cl = hc.client().unwrap();
    let s = cl.pane_snapshot(pane).await.unwrap();
    assert_eq!(s.bytes, hist);
    // and the connection still works afterwards (ordering intact)
    hc.call::<m::HostInfo>(&mmux_proto::methods::Empty {}).await.unwrap();
}

/// In-band pane.resync with a chunked snapshot: chunks come between the
/// event and the next DATA; the channel sees Resync then DATA, and the
/// snapshot completes.
#[tokio::test]
async fn chunked_inband_resync_then_data() {
    let (ca, sa) = tokio::io::duplex(8 << 20);
    let t = tokio::spawn(async move { Client::connect(ca, Hello::new("t", ClientId::new(), &[]), ClientOpts::default()).await });
    let mut srv = harness::Peer::new(harness::framed(sa));
    let req = srv.next_request().await.unwrap();
    srv.respond::<m::Hello>(req.id, Ok(&Welcome { proto: PROTO_VERSION, ..Default::default() })).await.unwrap();
    let (c, _) = t.await.unwrap().unwrap();

    let pane = PaneId::new();
    let ch = ChannelId(3);
    let c2 = c.clone();
    let at = tokio::spawn(async move { c2.pane_attach(pane, Some(0)).await });
    let req = srv.next_request().await.unwrap();
    srv.send_env(&Envelope::Response(Response::ok::<m::PaneAttach>(req.id, &PaneAttachResult { channel: ch, start: AttachStart::Resumed { seq: 0 } }).unwrap()))
        .await
        .unwrap();
    let (_r, mut pc) = at.await.unwrap().unwrap();

    let full: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
    let inline = 512 * 1024;
    let snap = Snapshot { seq: 500, size: Size { cols: 400, rows: 120 }, bytes: full[..inline].to_vec(), total_len: Some(full.len() as u64), chunk_id: Some(77) };
    let ev = Event { topic: t::PaneResync::NAME.into(), data: to_value(&PaneResync { pane, seq: 500, channel: ch, snapshot: Some(snap) }).unwrap() };
    srv.send_env(&Envelope::Event(ev)).await.unwrap();
    let mut off = inline;
    while off < full.len() {
        let end = (off + 768 * 1024).min(full.len());
        let e = Event {
            topic: t::SnapshotChunk::NAME.into(),
            data: to_value(&SnapshotChunk { chunk_id: 77, offset: off as u64, bytes: full[off..end].to_vec(), last: end == full.len() }).unwrap(),
        };
        srv.send_env(&Envelope::Event(e)).await.unwrap();
        off = end;
    }
    srv.send(Frame::data(ch, 500, b"after")).await.unwrap();

    let first = loop {
        match pc.recv().await.unwrap() {
            ChanMsg::Resync(s) => break s,
            ChanMsg::Data { .. } => panic!("DATA before resync"),
            _ => {}
        }
    };
    assert_eq!(first.chunk_id, Some(77));
    let whole = c.complete_snapshot(first).await.unwrap();
    assert_eq!(whole.bytes, full);
    assert_eq!(pc.recv().await.unwrap(), ChanMsg::Data { seq: 500, bytes: Bytes::from_static(b"after") });
}

/// host.events_lagged → HostConn re-lists and emits client.refresh;
/// pane.input_dropped → the attached pane sees InputDropped.
#[tokio::test]
async fn events_lagged_refresh_and_input_dropped() {
    let d = FakeDaemon::default();
    let c = Arc::new(FakeConnector::new(d.clone()));
    let hc = HostConn::connect("h", c, ui(), opts()).await.unwrap();
    let mut ev = hc.events();
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "lag".into(), worktree: None, cwd: None }).await.unwrap();
    let (pane, mut ap) = hc
        .spawn(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["sh".into(), "-c".into(), "sleep 5".into()]),
            cwd: None,
            env: None,
            private: false,
            size: Size { cols: 80, rows: 24 },
        })
        .await
        .unwrap();
    d.emit_event(EventData::HostEventsLagged(EventsLagged { dropped: 42 }));
    let e = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let e = ev.recv().await.unwrap();
            if e.topic == REFRESH_TOPIC {
                return e;
            }
        }
    })
    .await
    .expect("no client.refresh");
    let l: mmux_proto::methods::SessionListResult = mmux_proto::value::from_value(&e.data).unwrap();
    assert!(l.sessions.iter().any(|x| x.name == "lag"));
    assert_eq!(hc.stats().refreshes_lagged, 1);

    d.emit_event(EventData::PaneInputDropped(InputDropped { pane: pane.id, channel: ChannelId(1), bytes: 4096 }));
    let got = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let PaneOutput::InputDropped(n) = ap.recv().await.unwrap() {
                return n;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(got, 4096);
}
