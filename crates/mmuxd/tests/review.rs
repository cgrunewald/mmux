//! Regression tests for REVIEW-1 daemon findings: F1 (oversize snapshots /
//! writer failure), F7 (CTRL rate limit, bounded queues), F8 (bounded input).

mod common;

use std::time::Duration;

use common::*;
use mmux_proto::{
    envelope::{Envelope, Event, Request},
    error::ErrorCode,
    frame::{Frame, FrameKind, MAX_FRAME_LEN},
    methods::{m, AttachStart, Empty, PaneAttachParams, PaneRef},
    Value,
};
use mmuxd::{outq, pane::INPUT_CAP};

/// A full 400x120 screen of truecolor cells: ~2 MB of snapshot.
fn truecolor_fill() -> Vec<String> {
    sh(r#"awk 'BEGIN{for(y=0;y<120;y++){l="";for(x=0;x<400;x++){l=l sprintf("\033[38;2;%d;%d;%dm\033[48;2;%d;%d;%dm%c",x%256,y*2,(x*y)%256,(y*7)%256,x%200,(x+y)%256,65+(x+y)%26)};printf "%s",l}; printf "\033[0m"; fflush(); system("sleep 600")}'"#)
}

#[tokio::test(flavor = "multi_thread")]
async fn f1_big_snapshot_is_chunked_and_connection_stays_usable() {
    let env = start().await;
    let mut a = env.client().await;
    let s = session(&mut a, Some("/tmp")).await;
    let r = spawn(&mut a, s, truecolor_fill(), (400, 120)).await;
    assert!(a.wait_until(T, |c| c.chan(r.channel).data.len() > 1_500_000).await, "fill output");
    tokio::time::sleep(Duration::from_millis(300)).await;

    // a second client attaches: snapshot > 1 MiB must arrive whole
    let mut b = env.client().await;
    let at = b.ok::<m::PaneAttach>(&PaneAttachParams { pane: r.pane.id, resume_seq: None }).await;
    let AttachStart::Snapshot(snap) = at.start else { panic!("expected snapshot") };
    assert!(snap.bytes.len() > MAX_FRAME_LEN, "snapshot {} B > frame cap", snap.bytes.len());
    assert!(b.chunk_events >= 1, "snapshot.chunk events used");
    let mut vt = mmux_vt::Terminal::new(400, 120, 0).unwrap();
    vt.feed(&snap.bytes);
    let text = vt.text(mmux_vt::TextRange::Viewport);
    assert!(text.contains("ABCDEFGHIJ"), "reassembled snapshot renders");
    // the connection still answers
    let _ = tokio::time::timeout(Duration::from_secs(3), b.ok::<m::HostInfo>(&Empty {})).await.expect("host.info after big attach");

    // pane.snapshot too
    let snap2 = tokio::time::timeout(Duration::from_secs(5), b.ok::<m::PaneSnapshot>(&PaneRef { pane: r.pane.id })).await.unwrap();
    assert_eq!(snap2.bytes.len(), snap.bytes.len());
    let _ = tokio::time::timeout(Duration::from_secs(3), a.ok::<m::HostInfo>(&Empty {})).await.expect("first client alive");
}

#[tokio::test(flavor = "multi_thread")]
async fn f1_writer_failure_closes_connection() {
    let env = start().await;
    let mut c = env.client().await;
    let stats = env.daemon.conn_stats();
    assert_eq!(stats.len(), 1);
    let out = env.daemon.conn_out(stats[0].0).unwrap();
    // a frame the codec refuses (over 1 MiB)
    let data = Value::Map(vec![("x".into(), Value::Binary(vec![0; MAX_FRAME_LEN + 10]))]);
    out.push_ctrl(Frame::ctrl(&Envelope::Event(Event { topic: "x".into(), data })).unwrap());
    let r = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if c.recv().await.is_err() {
                return;
            }
        }
    })
    .await;
    assert!(r.is_ok(), "socket closed (EOF) instead of wedging");
}

#[tokio::test(flavor = "multi_thread")]
async fn f7_ctrl_rate_limited_and_queues_bounded() {
    let env = start_with(|c| c.ctrl_rate = (20, 40)).await;
    let mut c = env.client().await;
    let n = 300u64;
    for id in 1000..1000 + n {
        let f = Frame::ctrl(&Envelope::Request(Request { id, method: "host.info".into(), params: Value::Map(vec![]) })).unwrap();
        c.send(f).await.unwrap();
    }
    let (mut ok, mut busy) = (0, 0);
    while ok + busy < n {
        let f = tokio::time::timeout(Duration::from_secs(5), c.recv()).await.unwrap().unwrap();
        if f.kind != FrameKind::Ctrl {
            continue;
        }
        if let Envelope::Response(r) = f.envelope().unwrap() {
            match r.result {
                Ok(_) => ok += 1,
                Err(e) if e.code == ErrorCode::Busy => busy += 1,
                Err(e) => panic!("{e}"),
            }
        }
    }
    assert!(busy > 0 && ok >= 40, "ok={ok} busy={busy}");
    assert!(ok < n, "rate limit applied");
}

#[test]
fn f7_event_queue_cap_and_lagged_marker() {
    let (o, _rx) = outq::ConnOut::new(1);
    let ev = |n: usize| Frame::ctrl(&Envelope::Event(Event { topic: "pane.title".into(), data: Value::Binary(vec![1; n]) })).unwrap();
    let mut accepted = 0;
    for _ in 0..40 {
        if o.push_event(ev(512 * 1024)) {
            accepted += 1;
        }
    }
    let (bytes, dropped) = o.ctrl_stats();
    assert!(bytes <= outq::CTRL_EVENT_CAP && dropped > 0 && accepted < 40, "{bytes} {dropped}");
    let batch = o.take_batch();
    assert_eq!(batch.len(), accepted);
    assert!(o.push_event(ev(10)));
    let next = o.take_batch();
    let Envelope::Event(m) = next[0].envelope().unwrap() else { panic!() };
    assert_eq!(m.topic, outq::EVENTS_LAGGED, "client told it missed events");
    // responses past the hard cap close the connection instead of growing
    for _ in 0..100 {
        o.push_ctrl(ev(512 * 1024));
    }
    assert!(o.is_closed());
}

#[tokio::test(flavor = "multi_thread")]
async fn f8_pane_input_queue_bounded() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &[]).await;
    let s = session(&mut c, Some("/tmp")).await;
    // raw mode, never reads stdin: the tty input buffer fills, then the master blocks
    let r = spawn(&mut c, s, sh("stty raw -echo; echo READY; exec sleep 600"), (80, 24)).await;
    assert!(c.wait_until(T, |c| c.text(r.channel).contains("READY")).await);
    let chunk = vec![b'x'; 512 * 1024];
    for _ in 0..6 {
        c.input(r.channel, &chunk).await.unwrap();
    }
    assert!(
        c.wait_until(Duration::from_secs(20), |c| c.events.iter().any(|e| e.topic == mmuxd::server::INPUT_DROPPED)).await,
        "input dropped after backpressure"
    );
    let h = env.daemon.pane(r.pane.id).unwrap();
    let q = h.input_queued.load(std::sync::atomic::Ordering::Relaxed);
    assert!(q <= INPUT_CAP + chunk.len(), "queued {q}");
    // the connection is still usable
    let _ = c.ok::<m::HostInfo>(&Empty {}).await;
}
