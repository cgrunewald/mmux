//! `mmuxd::busplugins` (docs/relay.html "Plugin bus"): plugin sinks built from
//! a real `PluginHost` running the `bus-echo` example (node) and a small
//! python plugin, driven through the `BusSink` trait the bus dispatches to.
//! Full bus delivery (relay → `bus.deliver` → sinks) is bead 03's; this tests
//! the sinks and the `bus.publish` permission gate up to the daemon's
//! plugin-request channel.

use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mmux_plugin_host::{convert::json_to_mp, convert::mp_to_json, HostConfig, PluginHost};
use mmux_proto::{
    relay::{BusKind, BusMsg},
    ErrorCode, EventData,
};
use mmuxd::{bus::Bus, busplugins};
use serde_json::json;

fn have(cmd: &str, arg: &str) -> bool { Command::new(cmd).arg(arg).output().is_ok_and(|o| o.status.success()) }

fn repo_root() -> std::path::PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..") }

/// A bus plugin in python: signals → `notify "signal <topic> <data>"`; serves
/// `crash.*` by exiting and `py.*` by echoing; `py.publish` publishes
/// `{topic:"deploy.done"}` and replies with the daemon's answer or error.
const PY: &str = r#"
import json, os, sys
inp, out = sys.stdin.buffer, sys.stdout.buffer
def send(m):
    b = json.dumps(m).encode(); out.write(b"Content-Length: %d\r\n\r\n" % len(b) + b); out.flush()
def recv():
    n = None
    while True:
        l = inp.readline()
        if not l: sys.exit(0)
        l = l.strip()
        if not l: break
        k, v = l.split(b":", 1)
        if k.strip().lower() == b"content-length": n = int(v)
    return json.loads(inp.read(n))
nid = [1000]
def call(method, params):
    nid[0] += 1; send({"jsonrpc": "2.0", "id": nid[0], "method": method, "params": params})
    while True:
        m = recv()
        if m.get("id") == nid[0] and "method" not in m: return m
while True:
    m = recv(); meth = m.get("method"); p = m.get("params") or {}
    if meth == "event" and p.get("topic") == "bus.message":
        d = p["data"]; send({"jsonrpc": "2.0", "method": "notify", "params": {"level": "info", "text": "signal %s %s" % (d["topic"], json.dumps(d["data"]))}})
    elif "id" in m and meth == "initialize": send({"jsonrpc": "2.0", "id": m["id"], "result": {}})
    elif "id" in m and meth == "shutdown": send({"jsonrpc": "2.0", "id": m["id"], "result": None}); sys.exit(0)
    elif "id" in m and meth == "bus.request":
        t = p["msg"]["topic"]
        if t.startswith("crash."): os._exit(9)
        if t == "py.publish":
            r = call("bus.publish", {"topic": "deploy.done", "data": {"from": "py"}, "to": "forge"})
            send({"jsonrpc": "2.0", "id": m["id"], "result": r.get("result", {"error": r.get("error")})})
        else: send({"jsonrpc": "2.0", "id": m["id"], "result": {"py": p["msg"]["data"]}})
    elif "id" in m: send({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "unknown " + str(meth)}})
"#;

fn install_py(plugins: &Path, name: &str, permissions: &[&str]) {
    let d = plugins.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("plugin.py"), PY).unwrap();
    let perms = permissions.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>().join(", ");
    std::fs::write(
        d.join("plugin.toml"),
        format!(
            "name = {name:?}\nversion = \"0.0.1\"\nexec = [\"python3\", \"plugin.py\"]\nactivation = [\"signal:deploy.*\"]\npermissions = [{perms}]\n\n[bus]\nserve = [\"py.*\", \"crash.*\"]\n"
        ),
    )
    .unwrap();
}

fn install_bus_echo(plugins: &Path) {
    let ex = repo_root().join("plugins/examples/bus-echo");
    let d = plugins.join("bus-echo");
    for f in ["plugin.toml", "dist/main.mjs", "dist/mmux-sdk.mjs"] {
        std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
        std::fs::copy(ex.join(f), d.join(f)).unwrap();
    }
}

/// `bus.publish` calls that reached the daemon side of the host.
type Reached = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

struct Env {
    _tmp: tempfile::TempDir,
    host: PluginHost,
    bus: Arc<Bus>,
    events: tokio::sync::mpsc::UnboundedReceiver<EventData>,
    reached: Reached,
}

/// Host over a temp plugins dir; every plugin enabled with all it declares.
/// The daemon side records plugin requests and answers `RelayDown` (no relay).
async fn env(setup: impl FnOnce(&Path)) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let plugins = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    setup(&plugins);
    let mut cfg = HostConfig::new(&plugins);
    cfg.rpc_timeout = Duration::from_secs(20);
    let (host, ch) = PluginHost::new(cfg);
    let reached: Reached = Arc::default();
    let r = reached.clone();
    let mut req = ch.requests;
    tokio::spawn(async move {
        while let Some(q) = req.recv().await {
            r.lock().unwrap().push((format!("{}:{}", q.plugin, q.method), mp_to_json(&q.params)));
            let _ = q.reply.send(Err(mmux_proto::RpcError::new(ErrorCode::RelayDown, "no relay attached")));
        }
    });
    let bus = Bus::new(&tmp.path().join("state"));
    busplugins::watch(&bus, &host);
    host.load_dir().await;
    for p in host.list() {
        host.enable(&p.name).await.unwrap();
    }
    Env { _tmp: tmp, host, bus, events: ch.events, reached }
}

fn msg(topic: &str, kind: BusKind, data: serde_json::Value) -> BusMsg {
    BusMsg { id: "01JBUSPLUGINS".into(), topic: topic.into(), kind, from: "atlas".into(), data: json_to_mp(&data), ..Default::default() }
}

/// Wait until the `"plugins"` sinks have the given names (the watch task runs async).
async fn sinks_are(bus: &Bus, want: &[&str]) -> Vec<Arc<dyn mmuxd::bus::BusSink>> {
    let t = Instant::now();
    loop {
        let s = bus.sinks();
        let mut names: Vec<String> = s.iter().map(|k| k.name()).collect();
        names.sort();
        if names == want {
            return s;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "sinks {names:?}, want {want:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn notify(rx: &mut tokio::sync::mpsc::UnboundedReceiver<EventData>, want: &str) {
    let r = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(e) = rx.recv().await {
            if matches!(&e, EventData::PluginNotify(n) if n.text == want) {
                return;
            }
        }
    })
    .await;
    assert!(r.is_ok(), "no notify {want:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sinks_signal_and_request_through_the_bus_sink_trait() {
    if !have("node", "--version") || !have("python3", "-V") {
        eprintln!("skip: needs node and python3");
        return;
    }
    let mut e = env(|p| {
        install_bus_echo(p);
        install_py(p, "py", &[]);
    })
    .await;
    let sinks = sinks_are(&e.bus, &["plugin:bus-echo", "plugin:py"]).await;
    let echo = sinks.iter().find(|s| s.name() == "plugin:bus-echo").unwrap();
    let py = sinks.iter().find(|s| s.name() == "plugin:py").unwrap();
    assert_eq!((echo.on(), echo.serve()), (vec!["deploy.**".to_string()], vec!["echo.**".to_string()]));
    assert_eq!((py.on(), py.serve()), (vec!["deploy.*".to_string()], vec!["py.*".to_string(), "crash.*".to_string()]));
    assert!(!e.host.is_running("bus-echo") && !e.host.is_running("py"), "lazy");

    // request round trip through the example (node, TS SDK)
    let r = echo.request(&msg("echo.hi", BusKind::Request, json!({"x": [1, "two"]}))).await.unwrap();
    assert_eq!(mp_to_json(&r), json!({"x": [1, "two"]}));

    // signal: lazy activation, the plugin receives the message
    py.signal(&msg("deploy.done", BusKind::Signal, json!({"sha": "abc"}))).await;
    assert!(e.host.is_running("py"), "first signal started it");
    notify(&mut e.events, r#"signal deploy.done {"sha": "abc"}"#).await;

    // a crash during a request is an error, promptly (rpc timeout is 20 s)
    let t = Instant::now();
    let err = py.request(&msg("crash.now", BusKind::Request, json!(0))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal, "{err}");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let r = py.request(&msg("py.again", BusKind::Request, json!(5))).await.unwrap();
    assert_eq!(mp_to_json(&r), json!({"py": 5}), "restarts after the crash");
}

#[tokio::test(flavor = "multi_thread")]
async fn bus_publish_is_gated_by_the_permission() {
    if !have("python3", "-V") {
        eprintln!("skip: needs python3");
        return;
    }
    let e = env(|p| {
        install_py(p, "nopub", &[]);
        install_py(p, "pub", &["bus.publish"]);
    })
    .await;
    let sinks = sinks_are(&e.bus, &["plugin:nopub", "plugin:pub"]).await;
    let get = |n: &str| sinks.iter().find(|s| s.name() == format!("plugin:{n}")).unwrap().clone();

    let r = mp_to_json(&get("nopub").request(&msg("py.publish", BusKind::Request, json!(0))).await.unwrap());
    assert_eq!(r["error"]["code"], json!(-32001), "PermissionDenied: {r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("bus.publish"), "{r}");
    assert!(e.reached.lock().unwrap().is_empty(), "refused before the daemon");

    let r = mp_to_json(&get("pub").request(&msg("py.publish", BusKind::Request, json!(0))).await.unwrap());
    assert_eq!(r["error"]["message"], json!("no relay attached"), "the daemon's answer came back: {r}");
    let reached = e.reached.lock().unwrap().clone();
    assert_eq!(reached.len(), 1);
    assert_eq!(reached[0].0, "pub:bus.publish");
    assert_eq!(reached[0].1, json!({"topic": "deploy.done", "data": {"from": "py"}, "to": "forge"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_plugin_is_removed_from_sinks() {
    if !have("python3", "-V") {
        eprintln!("skip: needs python3");
        return;
    }
    let e = env(|p| {
        install_py(p, "a", &[]);
        install_py(p, "b", &[]);
    })
    .await;
    let sinks = sinks_are(&e.bus, &["plugin:a", "plugin:b"]).await;
    e.host.disable("a").await.unwrap();
    sinks_are(&e.bus, &["plugin:b"]).await;
    // a sink held from before the disable cannot start the plugin
    let stale = sinks.iter().find(|s| s.name() == "plugin:a").unwrap();
    let err = stale.request(&msg("py.x", BusKind::Request, json!(0))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied, "{err}");
    stale.signal(&msg("deploy.done", BusKind::Signal, json!(0))).await;
    assert!(!e.host.is_running("a"));
    e.host.enable("a").await.unwrap();
    sinks_are(&e.bus, &["plugin:a", "plugin:b"]).await;
    // plugin_sinks directly mirrors the host
    let names: Vec<String> = busplugins::plugin_sinks(&e.host).iter().map(|s| s.name()).collect();
    assert_eq!(names, vec!["plugin:a", "plugin:b"]);
}
