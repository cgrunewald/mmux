//! Review-2 regressions in the plugin host: F1 (a wedged plugin never blocks
//! event fan-out), F2 (events gated by permission, default deny), F6
//! (`pane.write` / `pane.read` permissions reach their methods).

mod common;

use std::time::{Duration, Instant};

use common::*;
use mmux_plugin_host::PluginHost;
use mmux_proto::{EventData, Value};
use serde_json::json;

const NIL: Value = Value::Nil;

async fn call(host: &PluginHost, plugin: &str, method: &str, params: serde_json::Value) -> serde_json::Value {
    let r = host.command(plugin, &format!("{plugin}.call"), &mp(json!({"method": method, "params": params})), &NIL).await;
    json(&r.unwrap().result)
}

async fn events_of(host: &PluginHost, plugin: &str) -> Vec<String> {
    let r = host.command(plugin, &format!("{plugin}.events"), &NIL, &NIL).await.unwrap();
    serde_json::from_value(json(&r.result)).unwrap()
}

/// F1: one plugin stops reading stdin (stuck in a handler). dispatch_event
/// must stay fast, other plugins must get every event, the stuck plugin is
/// marked lagging, and after `write_timeout` it is killed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wedged_plugin_never_blocks_event_fanout() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["wedge", "spy"] {
        write_plugin(&plugins_dir(&tmp), &Spec { name, activation: &["startup"], permissions: &["pane.read"], ..Default::default() });
    }
    let mut cfg = config(&tmp);
    cfg.rpc_timeout = Duration::from_millis(500);
    cfg.write_timeout = Duration::from_secs(3);
    cfg.event_queue = 64;
    let mut e = env_with(tmp, cfg).await;
    e.host.enable("wedge").await.unwrap();
    e.host.enable("spy").await.unwrap();
    assert!(e.host.is_running("wedge") && e.host.is_running("spy"));

    // wedge blocks in a command handler and stops reading its stdin
    let h = e.host.clone();
    tokio::spawn(async move {
        let _ = h.command("wedge", "wedge.hang", &NIL, &NIL).await;
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    let pad = "x".repeat(4096);
    let mut slowest = Duration::ZERO;
    for i in 0..300 {
        let t = Instant::now();
        e.host.dispatch_event("pane.title", &mp(json!({"pane": "P", "title": format!("{i} {pad}")}))).await;
        slowest = slowest.max(t.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let t = Instant::now();
    e.host.dispatch_event("pane.bell", &mp(json!({"pane": "AFTER-WEDGE"}))).await;
    slowest = slowest.max(t.elapsed());
    assert!(slowest < Duration::from_millis(250), "dispatch_event blocked for {slowest:?}");

    let st = e.host.event_stats("wedge").expect("wedge still running before write_timeout");
    assert!(st.lagging && st.dropped > 0, "{st:?}");
    assert!(st.queued <= 64, "{st:?}");

    // the spy saw everything, including the event after the wedge
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got = events_of(&e.host, "spy").await;
        if got.len() == 301 {
            assert_eq!(got.last().map(String::as_str), Some("pane.bell"));
            break;
        }
        assert!(Instant::now() < deadline, "spy got {} of 301 events", got.len());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(e.host.event_stats("spy").unwrap().dropped, 0);

    // the wedged plugin is killed after write_timeout and the user is told
    let n = wait_event(&mut e.events, 10, |ev| matches!(ev, EventData::PluginNotify(n) if n.plugin == "wedge" && n.text.contains("wedged"))).await;
    assert!(notify_text(&n).unwrap().contains("crashed"), "{n:?}");
    assert!(!e.host.is_running("wedge"));
    assert!(e.host.is_running("spy"));
}

/// F2: a plugin with no permissions subscribed to `*` receives nothing; a
/// plugin with every permission never receives `resource.*`, `plugin.*`,
/// `snapshot.*`, `host.*` or unknown families.
#[tokio::test]
async fn events_are_gated_by_permission_default_deny() {
    let all = ["git.read", "git.write", "pane.read", "pane.write", "pane.spawn", "fs.read", "net"];
    let e = env(&[
        Spec { name: "none", activation: &["startup"], permissions: &[], ..Default::default() },
        Spec { name: "all", activation: &["startup"], permissions: &all, ..Default::default() },
        Spec { name: "git", activation: &["startup"], permissions: &["git.read"], ..Default::default() },
    ])
    .await;
    for n in ["none", "all", "git"] {
        e.host.enable(n).await.unwrap();
    }
    let secret = json!({"id": "01RES", "content": {"inline": {"mime": "text/plain", "bytes": [65, 61, 49]}}});
    let topics = [
        ("resource.changed", secret),
        ("session.changed", json!({"id": "S"})),
        ("plugin.notify", json!({"plugin": "other", "level": "info", "text": "hi"})),
        ("plugin.view_updated", json!({"plugin": "other", "view": "v"})),
        ("nvim.attached", json!({"pane": "P", "socket": "/s"})),
        ("snapshot.chunk", json!({})),
        ("host.events_lagged", json!({"dropped": 1})),
        ("made.up", json!({})),
        ("pane.bell", json!({"pane": "P"})),
        ("git.changed", json!({"worktree": "W"})),
        ("worktree.changed", json!({"id": "W"})),
    ];
    for (t, d) in &topics {
        e.host.dispatch_event(t, &mp(d.clone())).await;
    }
    assert_eq!(events_of(&e.host, "none").await, Vec::<String>::new());
    assert_eq!(events_of(&e.host, "git").await, vec!["git.changed", "worktree.changed"]);
    assert_eq!(events_of(&e.host, "all").await, vec!["session.changed", "nvim.attached", "pane.bell", "git.changed", "worktree.changed"]);
}

/// F6: `pane.write` (input) needs and is allowed by the `pane.write`
/// permission; `pane.attach` (output stream) by `pane.read`.
#[tokio::test]
async fn pane_write_and_read_permissions_reach_their_methods() {
    let e = env(&[
        Spec { name: "w", permissions: &["pane.write"], ..Default::default() },
        Spec { name: "r", permissions: &["pane.read"], ..Default::default() },
    ])
    .await;
    e.host.enable("w").await.unwrap();
    e.host.enable("r").await.unwrap();
    // granted: forwarded to the daemon (the fake daemon answers NotFound)
    let r = call(&e.host, "w", "pane.write", json!({"pane": "P", "bytes": [104, 105]})).await;
    assert_eq!(r["err"]["code"], json!(-32003), "{r}");
    let r = call(&e.host, "r", "pane.attach", json!({"pane": "P"})).await;
    assert_eq!(r["err"]["code"], json!(-32003), "{r}");
    // not granted: denied before reaching the daemon
    let r = call(&e.host, "r", "pane.write", json!({"pane": "P", "bytes": [104]})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
    let r = call(&e.host, "w", "pane.attach", json!({"pane": "P"})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
    assert_eq!(*e.log.lock().unwrap(), vec!["pane.write".to_string(), "pane.attach".to_string()]);
}
