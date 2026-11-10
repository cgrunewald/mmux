//! Process plugins on the bus (docs/relay.html "Plugin bus"): lazy `signal:`
//! activation, `[bus] serve` requests, the `bus.publish` permission gate,
//! crash / hang during a request, and the sink set following enable/disable.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use mmux_plugin_host::{BusPlugin, PluginHost};
use mmux_proto::methods::Call;
use mmux_proto::relay::{BusKind, BusMsg, BusPublishParams, BusPublishResult};
use mmux_proto::{ErrorCode, EventData, Value};
use serde_json::json;

const NIL: Value = Value::Nil;

fn msg(topic: &str, kind: BusKind, data: serde_json::Value) -> BusMsg {
    BusMsg { id: "01JTEST".into(), topic: topic.into(), kind, from: "atlas".into(), data: mp(data), ..Default::default() }
}

/// Typed `bus.publish` calls the fake daemon received.
type Published = Arc<Mutex<Vec<BusPublishParams>>>;

struct BusEnv {
    _tmp: tempfile::TempDir,
    host: PluginHost,
    events: tokio::sync::mpsc::UnboundedReceiver<EventData>,
    published: Published,
}

/// Host + a fake daemon that answers `bus.publish` (decoded as the daemon would)
/// with `{id:"P1"}` and a request's reply `{"pong": data}`.
async fn bus_env(specs: &[Spec<'_>], rpc_timeout: Duration) -> BusEnv {
    let tmp = tempfile::tempdir().unwrap();
    for s in specs {
        write_plugin(&plugins_dir(&tmp), s);
    }
    let mut cfg = config(&tmp);
    cfg.rpc_timeout = rpc_timeout;
    let (host, ch) = PluginHost::new(cfg);
    let published: Published = Arc::default();
    let p = published.clone();
    let mut req = ch.requests;
    tokio::spawn(async move {
        while let Some(r) = req.recv().await {
            let res = match r.call() {
                Ok(Call::BusPublish(bp)) => {
                    let reply = (bp.kind == BusKind::Request).then(|| mp(json!({"pong": json(&bp.data)})));
                    p.lock().unwrap().push(bp);
                    Ok(mmux_proto::value::to_value(&BusPublishResult { id: "P1".into(), queued: false, reply }).unwrap())
                }
                _ => Err(mmux_proto::RpcError::new(ErrorCode::NotFound, format!("fake daemon: {}", r.method))),
            };
            let _ = r.reply.send(res);
        }
    });
    host.load_dir().await;
    for s in specs {
        host.enable(s.name).await.unwrap();
    }
    BusEnv { _tmp: tmp, host, events: ch.events, published }
}

async fn call(host: &PluginHost, plugin: &str, method: &str, params: serde_json::Value) -> serde_json::Value {
    let r = host.command(plugin, &format!("{plugin}.call"), &mp(json!({"method": method, "params": params})), &NIL).await.unwrap();
    json(&r.result)
}

#[tokio::test]
async fn signal_activation_starts_a_lazy_plugin_and_delivers() {
    let mut e = bus_env(&[Spec { name: "sub", activation: &["signal:deploy.*"], ..Default::default() }], Duration::from_secs(5)).await;
    assert!(!e.host.is_running("sub"), "lazy: not started by enable");
    assert_eq!(e.host.bus_plugins(), vec![BusPlugin { name: "sub".into(), on: vec!["deploy.*".into()], serve: vec![] }]);

    // A topic the manifest does not subscribe to neither starts nor reaches it.
    let err = e.host.bus_signal("sub", &msg("deploy.a.b", BusKind::Signal, json!(1))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(!e.host.is_running("sub"));

    e.host.bus_signal("sub", &msg("deploy.done", BusKind::Signal, json!({"sha": "abc"}))).await.unwrap();
    assert!(e.host.is_running("sub"), "first matching signal starts it");
    wait_event(&mut e.events, 5, |ev| notify_text(ev) == Some(r#"signal deploy.done from atlas {"sha":"abc"}"#)).await;
    let got = json(&e.host.command("sub", "sub.events", &NIL, &NIL).await.unwrap().result);
    assert!(got.as_array().unwrap().contains(&json!("signal:deploy.done")), "{got}");
}

#[tokio::test]
async fn serve_request_round_trip_and_errors() {
    let e = bus_env(&[Spec { name: "srv", serve: &["echo.**", "fail.x"], ..Default::default() }], Duration::from_secs(5)).await;
    assert!(!e.host.is_running("srv"));
    let r = e.host.bus_request("srv", &msg("echo.a.b", BusKind::Request, json!({"n": [1, 2]}))).await.unwrap();
    assert_eq!(json(&r), json!({"echo": {"n": [1, 2]}, "topic": "echo.a.b", "from": "atlas"}));
    assert!(e.host.is_running("srv"), "lazy activation on the first request");

    let err = e.host.bus_request("srv", &msg("fail.x", BusKind::Request, json!(0))).await.unwrap_err();
    assert_eq!((err.code, err.message.as_str()), (ErrorCode::NotFound, "fixture refuses fail.x"), "plugin error → RpcError");

    let err = e.host.bus_request("srv", &msg("db.migrate", BusKind::Request, json!(0))).await.unwrap_err();
    assert_eq!((err.code, err.message.as_str()), (ErrorCode::NotFound, "no handler for db.migrate"));
}

#[tokio::test]
async fn crash_during_request_is_an_error_not_a_hang() {
    let e = bus_env(&[Spec { name: "c", serve: &["crash.*", "echo.*"], ..Default::default() }], Duration::from_secs(120)).await;
    // started first: the timed window is the crash, not a (possibly slow) process start
    e.host.bus_request("c", &msg("echo.first", BusKind::Request, json!(1))).await.unwrap();
    let t = Instant::now();
    let err = e.host.bus_request("c", &msg("crash.now", BusKind::Request, json!(0))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal, "{err}");
    assert!(err.message.contains("plugin exited"), "{}", err.message);
    assert!(t.elapsed() < Duration::from_secs(60), "answered on exit, not on the 120 s timeout: {:?}", t.elapsed());
    // the next request starts a fresh process
    let r = e.host.bus_request("c", &msg("echo.again", BusKind::Request, json!(7))).await.unwrap();
    assert_eq!(json(&r)["echo"], json!(7));
}

#[tokio::test]
async fn hung_request_times_out_at_the_shorter_of_rpc_timeout_and_ttl() {
    let e = bus_env(&[Spec { name: "h", serve: &["hang.*", "echo.*"], ..Default::default() }], Duration::from_secs(120)).await;
    // started first: the timed window is the hung request, not a (possibly slow) process start
    e.host.bus_request("h", &msg("echo.first", BusKind::Request, json!(1))).await.unwrap();
    let mut m = msg("hang.x", BusKind::Request, json!(0));
    m.ttl_ms = 300;
    let t = Instant::now();
    let err = e.host.bus_request("h", &m).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout, "{err}");
    assert!(t.elapsed() < Duration::from_secs(60), "the 300 ms ttl, not the 120 s rpc timeout: {:?}", t.elapsed());
}

#[tokio::test]
async fn bus_publish_needs_the_permission() {
    let e = bus_env(
        &[Spec { name: "nopub", ..Default::default() }, Spec { name: "pub", permissions: &["bus.publish"], ..Default::default() }],
        Duration::from_secs(5),
    )
    .await;
    let params = json!({"topic": "deploy.done", "data": {"sha": "abc"}, "to": "forge", "durable": true});
    let r = call(&e.host, "nopub", "bus.publish", params.clone()).await;
    assert_eq!(r["err"]["code"], json!(mmux_plugin_sdk::jsonrpc::PERMISSION_DENIED), "{r}");
    assert!(r["err"]["message"].as_str().unwrap().contains("bus.publish"), "{r}");
    assert!(e.published.lock().unwrap().is_empty(), "refused before reaching the daemon");

    let r = call(&e.host, "pub", "bus.publish", params).await;
    assert_eq!(r["ok"]["id"], json!("P1"), "{r}");
    let r = call(&e.host, "pub", "bus.publish", json!({"topic": "db.migrate", "kind": "request", "to": "forge", "data": 3})).await;
    assert_eq!(r["ok"]["reply"], json!({"pong": 3}), "{r}");
    let got = e.published.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    assert_eq!((got[0].topic.as_str(), got[0].to.as_deref(), got[0].durable), ("deploy.done", Some("forge"), true));
    assert_eq!(json(&got[0].data), json!({"sha": "abc"}));
    assert_eq!(got[1].kind, BusKind::Request);

    // The relay's / CLI's own bus methods stay closed even with bus.publish.
    for m in ["bus.deliver", "bus.reply", "bus.listen", "relay.attach"] {
        let r = call(&e.host, "pub", m, json!({})).await;
        assert_eq!(r["err"]["code"], json!(mmux_plugin_sdk::jsonrpc::PERMISSION_DENIED), "{m}: {r}");
    }
}

#[tokio::test]
async fn disabled_plugin_leaves_the_bus_and_changed_bumps() {
    let e = bus_env(
        &[
            Spec { name: "a", activation: &["signal:x.*"], ..Default::default() },
            Spec { name: "b", serve: &["y.z"], ..Default::default() },
            Spec { name: "plain", activation: &["command:plain.*"], ..Default::default() },
        ],
        Duration::from_secs(5),
    )
    .await;
    let names = |h: &PluginHost| h.bus_plugins().into_iter().map(|p| p.name).collect::<Vec<_>>();
    assert_eq!(names(&e.host), vec!["a", "b"], "plugins with no bus patterns are not sinks");
    let mut ch = e.host.changed();
    ch.borrow_and_update();
    e.host.disable("a").await.unwrap();
    assert!(ch.has_changed().unwrap(), "disable bumps changed()");
    assert_eq!(names(&e.host), vec!["b"]);
    let err = e.host.bus_signal("a", &msg("x.y", BusKind::Signal, json!(0))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied, "a stale sink cannot start a disabled plugin");
    assert!(!e.host.is_running("a"));
    ch.borrow_and_update();
    e.host.enable("a").await.unwrap();
    assert!(ch.has_changed().unwrap(), "enable bumps changed()");
    assert_eq!(names(&e.host), vec!["a", "b"]);
}
