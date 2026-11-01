//! H4: WASM plugins under the real host, driven by the example guest
//! (crates/mmux-plugin-wit/guest-example, built to wasm32-wasip2).
#![cfg(feature = "wasm")]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use common::*;
use mmux_plugin_host::{HostConfig, Permission};
use mmux_proto::model::ViewKind;
use mmux_proto::{ErrorCode, EventData, Value};
use serde_json::json;

const NIL: Value = Value::Nil;

/// The guest component: `MMUX_TEST_WASM_GUEST`, else built once with cargo.
fn guest_wasm() -> PathBuf {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| {
        if let Some(p) = std::env::var_os("MMUX_TEST_WASM_GUEST") {
            return PathBuf::from(p);
        }
        let root = repo_root();
        let target = root.join("target/wasm-guest");
        let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--quiet", "--release", "--target", "wasm32-wasip2", "--manifest-path"])
            .arg(Path::new(&mmux_plugin_wit_dir()).join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status()
            .expect("run cargo");
        assert!(st.success(), "building the wasm guest failed (rustup target add wasm32-wasip2)");
        target.join("wasm32-wasip2/release/mmux_wasm_guest_example.wasm")
    })
    .clone()
}

fn mmux_plugin_wit_dir() -> String { repo_root().join("crates/mmux-plugin-wit/guest-example").display().to_string() }

struct W<'a> {
    name: &'a str,
    permissions: &'a [&'a str],
    activation: &'a [&'a str],
    limits: &'a str,
}

impl Default for W<'_> {
    fn default() -> Self { W { name: "wx", permissions: &[], activation: &[], limits: "" } }
}

fn write_wasm_plugin(plugins: &Path, w: &W<'_>) -> PathBuf {
    let d = plugins.join(w.name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::copy(guest_wasm(), d.join("plugin.wasm")).unwrap();
    let q = |v: &[&str]| v.iter().map(|x| format!("{x:?}")).collect::<Vec<_>>().join(", ");
    let n = w.name;
    let mut t = format!(
        "name = {n:?}\nversion = \"0.0.1\"\nruntime = \"wasm\"\nexec = [\"plugin.wasm\"]\nactivation = [{}]\npermissions = [{}]\n",
        q(w.activation),
        q(w.permissions)
    );
    for c in ["init", "events", "call", "refresh", "readfile", "connect", "env", "spin", "bomb"] {
        t += &format!("\n[[contributes.commands]]\nid = \"{n}.{c}\"\ntitle = \"{c}\"\n");
    }
    t += &format!("\n[[contributes.views]]\nid = \"{n}.panel\"\ntitle = \"Panel\"\nlocation = \"sidebar.worktree\"\nkind = \"markdown\"\n");
    if !w.limits.is_empty() {
        t += &format!("\n[limits]\n{}\n", w.limits);
    }
    std::fs::write(d.join("plugin.toml"), t).unwrap();
    d
}

async fn wenv_cfg(ws: &[W<'_>], f: impl FnOnce(&mut HostConfig)) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    for w in ws {
        write_wasm_plugin(&plugins_dir(&tmp), w);
    }
    let mut cfg = config(&tmp);
    f(&mut cfg);
    env_with(tmp, cfg).await
}

async fn wenv(ws: &[W<'_>]) -> Env { wenv_cfg(ws, |_| {}).await }

async fn cmd(e: &Env, plugin: &str, c: &str, args: serde_json::Value) -> Result<serde_json::Value, mmux_proto::RpcError> {
    e.host.command(plugin, &format!("{plugin}.{c}"), &mp(args), &NIL).await.map(|r| json(&r.result))
}

#[tokio::test]
async fn initialize_and_sandboxed_environment() {
    let e = wenv(&[W { permissions: &["git.read", "net"], ..Default::default() }]).await;
    e.host.enable_with_grants("wx", &[Permission::GitRead]).await.unwrap();
    let init = cmd(&e, "wx", "init", json!({})).await.unwrap();
    assert_eq!(init["plugin"], json!("wx"));
    assert_eq!(init["api_version"], json!(1));
    assert_eq!(init["permissions"], json!(["git.read"]));
    assert!(e.host.is_running("wx"));
    assert_eq!(e.host.pid("wx"), None, "a wasm plugin has no process");
    // no env vars, no args leak into the sandbox
    assert_eq!(cmd(&e, "wx", "env", json!({})).await.unwrap(), json!({"vars": 0, "args": 0}));
}

#[tokio::test]
async fn receives_only_gated_events() {
    let e = wenv(&[W { permissions: &["pane.read", "git.read"], activation: &["*"], ..Default::default() }]).await;
    // grant pane.read only; the guest subscribes to pane.*, git.*, worktree.*
    e.host.enable_with_grants("wx", &[Permission::PaneRead]).await.unwrap();
    assert!(e.host.is_running("wx"));
    for t in ["pane.bell", "git.changed", "worktree.changed", "resource.changed", "plugin.notify", "session.changed"] {
        e.host.dispatch_event(t, &mp(json!({"worktree": "01H"}))).await;
    }
    // commands are queued behind the events, so they have all been handled
    let got = cmd(&e, "wx", "events", json!({})).await.unwrap();
    assert_eq!(got, json!(["pane.bell"]), "git.* needs git.read; resource/plugin never; session not subscribed");
    let st = e.host.event_stats("wx").unwrap();
    assert_eq!((st.dropped, st.lagging, st.queued), (0, false, 0));
}

#[tokio::test]
async fn permitted_method_is_forwarded_and_unpermitted_is_denied() {
    let e = wenv(&[W { permissions: &["git.read", "pane.read"], ..Default::default() }]).await;
    e.host.enable_with_grants("wx", &[Permission::GitRead]).await.unwrap();
    // permitted: git.status reaches the (fake) daemon and its answer comes back
    let ok = cmd(&e, "wx", "call", json!({"method": "git.status", "params": {"worktree": "01H"}})).await.unwrap();
    assert_eq!(ok["ok"]["branch"], json!("feature"));
    // declared but not granted
    let err = cmd(&e, "wx", "call", json!({"method": "pane.snapshot", "params": {"pane": "p"}})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied, "{err:?}");
    assert!(err.message.contains("pane.read"), "{}", err.message);
    // never available to plugins
    let err = cmd(&e, "wx", "call", json!({"method": "plugin.install", "params": {}})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    // only the permitted call reached the daemon
    assert_eq!(*e.log.lock().unwrap(), vec!["git.status".to_string()]);
    assert!(e.host.is_running("wx"), "a denied call is not a crash");
}

#[tokio::test]
async fn infinite_loop_is_interrupted() {
    let mut e = wenv_cfg(&[W::default()], |c| c.rpc_timeout = Duration::from_millis(800)).await;
    e.host.enable("wx").await.unwrap();
    cmd(&e, "wx", "init", json!({})).await.unwrap();
    let t = Instant::now();
    let err = cmd(&e, "wx", "spin", json!({})).await.unwrap_err();
    assert!(matches!(err.code, ErrorCode::Busy | ErrorCode::Internal), "{err:?}");
    let n = wait_event(&mut e.events, 5, |ev| notify_text(ev).is_some_and(|t| t.contains("crashed"))).await;
    let text = notify_text(&n).unwrap();
    assert!(text.contains("interrupted") && text.contains("command wx.spin"), "{text}");
    assert!(t.elapsed() < Duration::from_secs(3), "interrupt took {:?}", t.elapsed());
    assert!(!e.host.is_running("wx"));
    // lazily restarts with a fresh instance
    assert_eq!(cmd(&e, "wx", "init", json!({})).await.unwrap()["plugin"], json!("wx"));
}

#[tokio::test]
async fn memory_bomb_is_stopped() {
    let mut e = wenv(&[W { limits: "memory_mb = 16", ..Default::default() }]).await;
    e.host.enable("wx").await.unwrap();
    let t = Instant::now();
    let err = cmd(&e, "wx", "bomb", json!({})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal, "{err:?}");
    assert!(err.message.contains("memory limit exceeded"), "{}", err.message);
    let n = wait_event(&mut e.events, 5, |ev| notify_text(ev).is_some_and(|t| t.contains("crashed"))).await;
    assert!(notify_text(&n).unwrap().contains("memory limit exceeded"), "{n:?}");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert!(!e.host.is_running("wx"));
}

#[tokio::test]
async fn crash_loop_disables_wasm_plugin() {
    let mut e = wenv(&[W { limits: "memory_mb = 8", ..Default::default() }]).await;
    e.host.enable("wx").await.unwrap();
    for _ in 0..3 {
        let _ = cmd(&e, "wx", "bomb", json!({})).await.unwrap_err();
    }
    let n = wait_event(&mut e.events, 5, |ev| notify_text(ev).is_some_and(|t| t.contains("disabled"))).await;
    assert!(notify_text(&n).unwrap().contains("memory limit exceeded"));
    assert!(e.host.disabled_reason("wx").unwrap().contains("crashed 3 times"));
    let err = cmd(&e, "wx", "init", json!({})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn declared_ui_round_trips() {
    let mut e = wenv(&[W::default()]).await;
    e.host.enable("wx").await.unwrap();
    // view.render → validated declared-UI content
    let v = e.host.view("wx", "wx.panel", &mp(json!({"worktree": "01H"}))).await.unwrap();
    assert_eq!(v.kind, ViewKind::Markdown);
    let c = json(&v.content);
    assert_eq!(c["kind"], json!("markdown"));
    assert_eq!(c["title"], json!("WASM panel"));
    assert!(c["text"].as_str().unwrap().contains("\"worktree\":\"01H\""), "{c}");
    assert_eq!(c["actions"][0]["command"], json!("wx.refresh"));
    // the action's command → view.update → plugin.view_updated
    cmd(&e, "wx", "refresh", json!({})).await.unwrap();
    let ev = wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginViewUpdated(_))).await;
    match ev {
        EventData::PluginViewUpdated(u) => assert_eq!((u.plugin.as_str(), u.view.as_str()), ("wx", "wx.panel")),
        _ => unreachable!(),
    }
    // undeclared view → NotFound before reaching the guest
    assert_eq!(e.host.view("wx", "wx.nope", &NIL).await.unwrap_err().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn wasi_fs_only_with_fs_read_and_only_worktree_roots() {
    let wt = tempfile::tempdir().unwrap();
    let wt_path = wt.path().canonicalize().unwrap();
    std::fs::write(wt_path.join("README"), "inside").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let out_file = outside.path().canonicalize().unwrap().join("secret");
    std::fs::write(&out_file, "outside").unwrap();
    let inside = wt_path.join("README").display().to_string();

    let e = wenv(&[
        W { name: "nofs", permissions: &["fs.read"], ..Default::default() },
        W { name: "fs", permissions: &["fs.read"], ..Default::default() },
    ])
    .await;
    e.host.set_worktree_roots(vec![wt_path.clone()]);
    e.host.enable_with_grants("nofs", &[]).await.unwrap();
    e.host.enable("fs").await.unwrap();

    let r = cmd(&e, "nofs", "readfile", json!({"path": inside})).await.unwrap();
    assert!(r.get("error").is_some(), "no pre-opens without fs.read: {r}");
    let r = cmd(&e, "fs", "readfile", json!({"path": inside})).await.unwrap();
    assert_eq!(r["content"], json!("inside"));
    let r = cmd(&e, "fs", "readfile", json!({"path": out_file.display().to_string()})).await.unwrap();
    assert!(r.get("error").is_some(), "outside every worktree root: {r}");
    // read-only pre-open: the guest can't escape with ..
    let esc = format!("{}/../{}", wt_path.display(), out_file.strip_prefix(wt_path.parent().unwrap()).unwrap_or(&out_file).display());
    let r = cmd(&e, "fs", "readfile", json!({"path": esc})).await.unwrap();
    assert!(r.get("error").is_some(), "`..` escape: {r}");
}

#[tokio::test]
async fn wasi_net_only_with_net() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let e = wenv(&[
        W { name: "nonet", permissions: &["net"], ..Default::default() },
        W { name: "net", permissions: &["net"], ..Default::default() },
    ])
    .await;
    e.host.enable_with_grants("nonet", &[]).await.unwrap();
    e.host.enable("net").await.unwrap();
    let r = cmd(&e, "nonet", "connect", json!({"addr": addr})).await.unwrap();
    assert!(r.get("error").is_some(), "connect without net: {r}");
    let r = cmd(&e, "net", "connect", json!({"addr": addr})).await.unwrap();
    assert_eq!(r, json!({"connected": true}));
    drop(l);
}

#[tokio::test]
async fn disable_stops_instance() {
    let e = wenv(&[W { activation: &["*"], ..Default::default() }]).await;
    e.host.enable("wx").await.unwrap();
    assert!(e.host.is_running("wx"));
    e.host.disable("wx").await.unwrap();
    assert!(!e.host.is_running("wx"));
    e.host.enable("wx").await.unwrap();
    assert!(e.host.is_running("wx"));
    e.host.shutdown_all().await;
    assert!(!e.host.is_running("wx"));
}

#[tokio::test]
async fn disable_interrupts_a_spinning_guest() {
    let e = wenv_cfg(&[W::default()], |c| c.rpc_timeout = Duration::from_secs(30)).await;
    e.host.enable("wx").await.unwrap();
    cmd(&e, "wx", "init", json!({})).await.unwrap();
    let h = e.host.clone();
    let spin = tokio::spawn(async move { h.command("wx", "wx.spin", &NIL, &NIL).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = Instant::now();
    e.host.disable("wx").await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(3), "disable took {:?}", t.elapsed());
    assert!(!e.host.is_running("wx"));
    let r = tokio::time::timeout(Duration::from_secs(3), spin).await.expect("spin call ended").unwrap();
    assert!(r.is_err(), "{r:?}");
}
