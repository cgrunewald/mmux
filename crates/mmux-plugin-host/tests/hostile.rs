//! Misbehaving plugin processes (docs/fuzzing.md): garbage frames, a notification flood, and the request limits
//! (F17: rate, in-flight cap, a sustained flood stops the plugin). Existing tests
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

// ------------------------------------------------------------------------------------- request limits (F17)

const BUSY: i64 = mmux_plugin_sdk::jsonrpc::BUSY;

fn burst(method: &str, n: u64) -> Value {
    mp(serde_json::json!({"method": method, "params": {"topic": "x.y", "data": 1}, "n": n}))
}

fn err_code(v: &Value) -> Option<i64> {
    json(v)["err"]["code"].as_i64()
}

#[tokio::test]
async fn a_request_burst_over_the_rate_gets_busy() {
    let tmp = tempfile::tempdir().unwrap();
    for s in [
        Spec {
            name: "chatty",
            permissions: &["bus.publish"],
            ..Default::default()
        },
        Spec {
            name: "good",
            ..Default::default()
        },
    ] {
        write_plugin(&plugins_dir(&tmp), &s);
    }
    let mut cfg = config(&tmp);
    (cfg.request_rate, cfg.request_burst, cfg.max_in_flight) = (50, 100, 10_000);
    let e = env_with(tmp, cfg).await;
    e.host
        .enable_with_grants("chatty", &[mmux_plugin_host::Permission::BusPublish])
        .await
        .unwrap();
    e.host.enable("good").await.unwrap();
    let out = e
        .host
        .command("chatty", "chatty.burst", &burst("bus.publish", 1000), &NIL)
        .await
        .unwrap();
    assert_eq!(err_code(&out.result), Some(BUSY), "{:?}", json(&out.result));
    let s = e.host.request_stats("chatty").unwrap();
    assert!(s.accepted <= 150, "{s:?}");
    assert!(s.rejected_rate >= 850, "{s:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let published = e
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|m| *m == "bus.publish")
        .count() as u64;
    assert_eq!(
        published, s.accepted,
        "only admitted publishes reach the daemon"
    );
    // other plugins are not limited by it, and the bucket refills
    e.host
        .command("good", "good.echo", &NIL, &NIL)
        .await
        .expect("the other plugin still answers");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let out = e
        .host
        .command("chatty", "chatty.burst", &burst("bus.publish", 10), &NIL)
        .await
        .unwrap();
    assert_ne!(err_code(&out.result), Some(BUSY), "{:?}", json(&out.result));
    assert!(e.host.is_running("chatty"));
}

#[tokio::test]
async fn requests_over_the_in_flight_cap_get_busy() {
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(
        &plugins_dir(&tmp),
        &Spec {
            name: "slow",
            permissions: &["git.read"],
            ..Default::default()
        },
    );
    let mut cfg = config(&tmp);
    (cfg.request_rate, cfg.request_burst, cfg.max_in_flight) = (10_000, 10_000, 8);
    let (host, ch) = mmux_plugin_host::PluginHost::new(cfg);
    // a daemon that holds every request (never answers) until told to let go
    let held = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let h = held.clone();
    let mut req = ch.requests;
    tokio::spawn(async move {
        while let Some(r) = req.recv().await {
            h.lock().unwrap().push(r);
        }
    });
    host.load_dir().await;
    host.enable_with_grants("slow", &[mmux_plugin_host::Permission::GitRead])
        .await
        .unwrap();
    let out = host
        .command("slow", "slow.burst", &burst("git.status", 50), &NIL)
        .await
        .unwrap();
    assert_eq!(err_code(&out.result), Some(BUSY), "{:?}", json(&out.result));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        held.lock().unwrap().len(),
        8,
        "the daemon sees at most the cap"
    );
    let s = host.request_stats("slow").unwrap();
    assert_eq!((s.in_flight, s.rejected_in_flight), (8, 43), "{s:?}");
    // answered → slots free again
    held.lock().unwrap().clear();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(host.request_stats("slow").unwrap().in_flight, 0);
    let args = mp(serde_json::json!({"method": "git.status", "params": {}}));
    let out = host.command("slow", "slow.call", &args, &NIL);
    let held2 = held.clone();
    let answer = tokio::spawn(async move {
        for _ in 0..100 {
            if let Some(r) = held2.lock().unwrap().pop() {
                let _ = r.reply.send(Ok(mmux_proto::Value::Nil));
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let out = out.await.unwrap();
    answer.await.unwrap();
    assert!(
        json(&out.result).get("ok").is_some(),
        "{:?}",
        json(&out.result)
    );
}

#[tokio::test]
async fn a_sustained_flood_stops_the_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    for s in [
        Spec {
            name: "loud",
            ..Default::default()
        },
        Spec {
            name: "good",
            ..Default::default()
        },
    ] {
        write_plugin(&plugins_dir(&tmp), &s);
    }
    let mut cfg = config(&tmp);
    (cfg.request_rate, cfg.request_burst) = (50, 50);
    cfg.abuse_after = Duration::from_secs(2);
    let mut e = env_with(tmp, cfg).await;
    e.host.enable("loud").await.unwrap();
    e.host.enable("good").await.unwrap();
    let t = Instant::now();
    e.host
        .command(
            "loud",
            "loud.flood",
            &mp(serde_json::json!({"method": "notify", "secs": 60})),
            &NIL,
        )
        .await
        .unwrap();
    wait_event(&mut e.events, 20, |ev| {
        notify_text(ev) == Some("plugin loud stopped: too many requests")
    })
    .await;
    assert!(
        t.elapsed() >= Duration::from_secs(2),
        "stopped after {:?}",
        t.elapsed()
    );
    assert!(!e.host.is_running("loud"));
    let why = e.host.disabled_reason("loud").unwrap_or_default();
    assert!(why.contains("too many requests"), "{why}");
    e.host
        .command("good", "good.echo", &NIL, &NIL)
        .await
        .expect("the other plugin still answers");
    let err = e
        .host
        .command("loud", "loud.echo", &NIL, &NIL)
        .await
        .unwrap_err();
    assert!(err.message.contains("disabled"), "{err:?}");
}

#[tokio::test]
async fn a_normal_plugin_is_not_limited() {
    // default limits (200/s, burst 400, 64 in flight): a burst of 150 publishes and steady calls all pass
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(
        &plugins_dir(&tmp),
        &Spec {
            name: "steady",
            permissions: &["bus.publish"],
            ..Default::default()
        },
    );
    let cfg = config(&tmp);
    let e = env_with(tmp, cfg).await;
    e.host
        .enable_with_grants("steady", &[mmux_plugin_host::Permission::BusPublish])
        .await
        .unwrap();
    let out = e
        .host
        .command("steady", "steady.burst", &burst("bus.publish", 60), &NIL)
        .await
        .unwrap();
    assert_ne!(err_code(&out.result), Some(BUSY), "{:?}", json(&out.result));
    for _ in 0..50 {
        let out = e
            .host
            .command(
                "steady",
                "steady.call",
                &mp(serde_json::json!({"method": "bus.publish", "params": {"topic": "a.b"}})),
                &NIL,
            )
            .await
            .unwrap();
        assert_ne!(err_code(&out.result), Some(BUSY));
    }
    let s = e.host.request_stats("steady").unwrap();
    assert_eq!((s.rejected_rate, s.rejected_in_flight), (0, 0), "{s:?}");
    assert_eq!(s.accepted, 111);
}
