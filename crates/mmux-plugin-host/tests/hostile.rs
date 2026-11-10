//! Misbehaving plugin processes (docs/fuzzing.md): garbage frames and a notification flood. Existing tests
//! cover a hang (`rpc_timeout`), crashes and crash loops, memory and CPU hogs and a wedged plugin during event
//! fan-out. Invariants: the host never panics, the bad plugin fails alone and is reported, other plugins keep
//! answering.

mod common;

use std::time::{Duration, Instant};

use common::*;
use mmux_proto::Value;

const NIL: Value = Value::Nil;

#[tokio::test]
async fn garbage_frames_fail_that_plugin_only() {
    let mut e = env(&[Spec { name: "bad", mode: "garbage", ..Default::default() }, Spec { name: "good", ..Default::default() }]).await;
    e.host.enable("bad").await.unwrap();
    e.host.enable("good").await.unwrap();
    let t = Instant::now();
    let err = e.host.command("bad", "bad.echo", &NIL, &NIL).await.unwrap_err();
    assert!(t.elapsed() < Duration::from_secs(10), "garbage took {:?}", t.elapsed());
    assert!(!err.message.is_empty());
    wait_event(&mut e.events, 10, |ev| notify_text(ev).is_some_and(|t| t.contains("Plugin `bad`"))).await;
    e.host.command("good", "good.echo", &NIL, &NIL).await.expect("the other plugin still answers");
}

#[tokio::test]
async fn a_notification_flood_does_not_wedge_the_host() {
    let e = env(&[Spec { name: "loud", mode: "flood", ..Default::default() }, Spec { name: "good", ..Default::default() }]).await;
    e.host.enable("loud").await.unwrap();
    e.host.enable("good").await.unwrap();
    let t = Instant::now();
    let _ = e.host.command("loud", "loud.echo", &NIL, &NIL).await;
    e.host.command("good", "good.echo", &NIL, &NIL).await.expect("the other plugin still answers");
    assert!(t.elapsed() < Duration::from_secs(30), "flood took {:?}", t.elapsed());
}
