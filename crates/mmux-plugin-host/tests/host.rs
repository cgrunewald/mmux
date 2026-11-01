//! PluginHost integration tests against the SDK-built fixture plugin.

mod common;

use std::time::{Duration, Instant};

use common::*;
use mmux_plugin_host::{Permission, PluginHost};
use mmux_proto::methods::{PluginListResult, PluginRef};
use mmux_proto::model::{NotifyLevel, ViewKind};
use mmux_proto::{Call, ErrorCode, EventData, Value};
use serde_json::json;

const NIL: Value = Value::Nil;

#[tokio::test]
async fn initialize_handshake() {
    let e = env(&[Spec { permissions: &["git.read", "net"], ..Default::default() }]).await;
    e.host.enable_with_grants("fx", &[Permission::GitRead]).await.unwrap();
    assert!(!e.host.is_running("fx"), "enable must not start a lazily-activated plugin");
    let r = e.host.command("fx", "fx.init", &NIL, &NIL).await.unwrap();
    let init = json(&r.result);
    assert_eq!(init["api_version"], json!(1));
    assert_eq!(init["plugin"], json!("fx"));
    assert_eq!(init["permissions"], json!(["git.read"]));
    assert_eq!(init["host"]["name"], json!("mmuxd"));
    assert!(e.host.is_running("fx"));
}

#[tokio::test]
async fn lazy_activation_on_matching_event() {
    let mut e = env(&[
        Spec { name: "ev", activation: &["event:git.changed"], permissions: &["git.read"], ..Default::default() },
        Spec { name: "wt", activation: &["worktree:*"], permissions: &["git.read"], ..Default::default() },
        Spec { name: "nogrant", activation: &["event:git.changed"], permissions: &["git.read"], ..Default::default() },
    ])
    .await;
    e.host.enable("ev").await.unwrap();
    e.host.enable("wt").await.unwrap();
    e.host.enable_with_grants("nogrant", &[]).await.unwrap();
    for n in ["ev", "wt", "nogrant"] {
        assert!(!e.host.is_running(n));
    }

    // Non-matching topics start nothing.
    e.host.dispatch_event("pane.bell", &mp(json!({"pane": "P"}))).await;
    e.host.dispatch_event("session.changed", &mp(json!({}))).await;
    for n in ["ev", "wt", "nogrant"] {
        assert!(!e.host.is_running(n), "{n} started on a non-matching event");
    }

    // worktree.changed starts only the worktree:* plugin.
    e.host.dispatch_event("worktree.changed", &mp(json!({"worktree": "01HW"}))).await;
    assert!(e.host.is_running("wt") && !e.host.is_running("ev"));
    let n = wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginNotify(n) if n.plugin == "wt")).await;
    assert_eq!(notify_text(&n), Some("event worktree.changed"));

    // git.changed starts `ev` (and is delivered to it); `nogrant` lacks git.read.
    e.host.dispatch_event("git.changed", &mp(json!({"worktree": "01HW"}))).await;
    assert!(e.host.is_running("ev"));
    assert!(!e.host.is_running("nogrant"), "event needing git.read must not activate an ungranted plugin");
    wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginNotify(n) if n.plugin == "ev" && n.text == "event git.changed")).await;

    // Running + subscribed to "*" but no pane.read: pane and session events
    // are filtered (session.* needs pane.read since review-2 F2).
    e.host.dispatch_event("pane.bell", &mp(json!({"pane": "P"}))).await;
    e.host.dispatch_event("session.changed", &mp(json!({}))).await;
    let got = e.host.command("ev", "ev.events", &NIL, &NIL).await.unwrap();
    assert_eq!(json(&got.result), json!(["git.changed"]));
}

#[tokio::test]
async fn command_round_trip() {
    let e = env(&[Spec::default()]).await;
    e.host.enable("fx").await.unwrap();
    let args = mp(json!({"n": 42, "s": "héllo", "list": [1, 2.5, null, true]}));
    let ctx = mp(json!({"worktree": "01HW", "worktree_path": "/src/x"}));
    let r = e.host.command("fx", "fx.echo", &args, &ctx).await.unwrap();
    let j = json(&r.result);
    assert_eq!(j["args"], json!({"n": 42, "s": "héllo", "list": [1, 2.5, null, true]}));
    assert_eq!(j["context"], json!({"worktree": "01HW", "worktree_path": "/src/x"}));
    // Same process serves the second call.
    let pid = e.host.pid("fx").unwrap();
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    assert_eq!(e.host.pid("fx"), Some(pid));

    let err = e.host.command("fx", "fx.nope", &NIL, &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    let err = e.host.command("ghost", "ghost.x", &NIL, &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn view_render_validation() {
    let e = env(&[Spec::default()]).await;
    e.host.enable("fx").await.unwrap();
    let v = e.host.view("fx", "fx.good", &mp(json!({"worktree": "W"}))).await.unwrap();
    assert_eq!(v.kind, ViewKind::Markdown);
    let c = json(&v.content);
    assert_eq!(c["kind"], json!("markdown"));
    assert!(c["text"].as_str().unwrap().contains("\"worktree\":\"W\""), "{c}");

    let err = e.host.view("fx", "fx.bad", &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(err.message.contains("duplicate id `dup`"), "{}", err.message);

    let err = e.host.view("fx", "fx.wrongkind", &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(err.message.contains("declared as Tree"), "{}", err.message);

    let err = e.host.view("fx", "fx.undeclared", &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    // Plugin still healthy after rejected views.
    assert!(e.host.view("fx", "fx.good", &NIL).await.is_ok());
}

async fn call(host: &PluginHost, plugin: &str, method: &str, params: serde_json::Value) -> serde_json::Value {
    let r = host.command(plugin, &format!("{plugin}.call"), &mp(json!({"method": method, "params": params})), &NIL).await;
    json(&r.unwrap().result)
}

#[tokio::test]
async fn permission_denial() {
    let e = env(&[Spec { permissions: &["git.read", "git.write"], ..Default::default() }]).await;
    // Manifest asks for git.write, user grants only git.read.
    e.host.enable_with_grants("fx", &[Permission::GitRead]).await.unwrap();

    let r = call(&e.host, "fx", "git.commit", json!({"worktree": "W", "message": "x"})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
    assert!(r["err"]["message"].as_str().unwrap().contains("git.write"), "{r}");

    let r = call(&e.host, "fx", "git.status", json!({"worktree": "W"})).await;
    assert_eq!(r["ok"]["branch"], json!("feature"), "{r}");

    for m in ["plugin.install", "host.subscribe", "pane.attach", "made.up"] {
        let r = call(&e.host, "fx", m, json!({})).await;
        assert_eq!(r["err"]["code"], json!(-32001), "{m}: {r}");
    }
    let r = call(&e.host, "fx", "fs.read", json!({"path": "/etc/hosts"})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
    let r = call(&e.host, "fx", "pane.spawn", json!({})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");

    // Denied calls never reach the daemon.
    assert_eq!(*e.log.lock().unwrap(), vec!["git.status".to_string()]);

    // Daemon errors come back with mapped codes.
    let e2 = env(&[Spec { permissions: &["pane.read"], ..Default::default() }]).await;
    e2.host.enable("fx").await.unwrap();
    let r = call(&e2.host, "fx", "pane.snapshot", json!({"pane": "P"})).await;
    assert_eq!(r["err"]["code"], json!(-32003), "{r}"); // NotFound from fake daemon
}

#[tokio::test]
async fn fs_read_is_worktree_scoped() {
    let e = env(&[Spec { permissions: &["fs.read"], ..Default::default() }]).await;
    e.host.enable("fx").await.unwrap();
    let wt = e.tmp.path().join("wt");
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::write(wt.join("src/a.txt"), "inside").unwrap();
    std::fs::write(e.tmp.path().join("secret.txt"), "outside").unwrap();
    e.host.set_worktree_roots(vec![wt.clone()]);

    let r = call(&e.host, "fx", "fs.read", json!({"path": wt.join("src/a.txt")})).await;
    assert_eq!(r["ok"]["content"], json!("inside"), "{r}");
    assert_eq!(r["ok"]["size"], json!(6));
    let r = call(&e.host, "fx", "fs.read", json!({"path": e.tmp.path().join("secret.txt")})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
    let r = call(&e.host, "fx", "fs.read", json!({"path": wt.join("src/../../secret.txt")})).await;
    assert_eq!(r["err"]["code"], json!(-32001), "{r}");
}

#[tokio::test]
async fn notify_view_update_and_decorate() {
    let mut e = env(&[Spec::default()]).await;
    e.host.enable("fx").await.unwrap();
    e.host.command("fx", "fx.notify", &NIL, &NIL).await.unwrap();
    let n = wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginNotify(_))).await;
    let EventData::PluginNotify(n) = n else { unreachable!() };
    assert_eq!((n.plugin.as_str(), n.level, n.text.as_str()), ("fx", NotifyLevel::Warn, "fixture says hi"));
    let u = wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginViewUpdated(_))).await;
    let EventData::PluginViewUpdated(u) = u else { unreachable!() };
    assert_eq!((u.plugin.as_str(), u.view.as_str()), ("fx", "fx.good"));

    // pane.decorate needs no permission and is forwarded to the daemon.
    let r = call(&e.host, "fx", "pane.decorate", json!({"pane": "P", "badge": "3"})).await;
    assert_eq!(r["err"]["code"], json!(-32003)); // fake daemon: NotFound
    assert!(e.log.lock().unwrap().contains(&"pane.decorate".to_string()));
    // the badge source is always the plugin's own name (review-2 F12)
    call(&e.host, "fx", "pane.decorate", json!({"pane": "P", "source": "ci", "badge": "x"})).await;
    let log = e.log.lock().unwrap().clone();
    assert!(log.iter().filter(|l| l.starts_with("source=")).all(|l| l == "source=fx"), "{log:?}");
}

#[tokio::test]
async fn rpc_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(&plugins_dir(&tmp), &Spec::default());
    let mut cfg = config(&tmp);
    cfg.rpc_timeout = Duration::from_millis(1000);
    let e = env_with(tmp, cfg).await;
    e.host.enable("fx").await.unwrap();
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    let t = Instant::now();
    let err = e.host.command("fx", "fx.hang", &NIL, &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Busy);
    assert!(err.message.contains("did not answer"), "{}", err.message);
    let el = t.elapsed();
    assert!(el >= Duration::from_millis(950) && el < Duration::from_secs(3), "{el:?}");
}

#[test]
fn default_timeout_is_5s() {
    assert_eq!(mmux_plugin_host::HostConfig::new("/x").rpc_timeout, Duration::from_secs(5));
}

#[tokio::test]
async fn crash_loop_disables_plugin() {
    let mut e = env(&[Spec { mode: "crash-on-init", ..Default::default() }]).await;
    e.host.enable("fx").await.unwrap();
    for i in 0..3 {
        let err = e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap_err();
        assert!(err.message.contains("failed to start"), "attempt {i}: {}", err.message);
        // Each crash is reported; wait for it so the counter is updated.
        wait_event(&mut e.events, 5, |ev| notify_text(ev).is_some_and(|t| t.contains("Plugin `fx`"))).await;
    }
    assert!(!e.host.list()[0].enabled);
    let why = e.host.disabled_reason("fx").unwrap();
    assert!(why.contains("crashed 3 times in 60s") && why.contains("exited with status 3"), "{why}");

    // 4th attempt: refused without spawning.
    let err = e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert!(err.message.contains("disabled"), "{}", err.message);

    // Persisted: a fresh host sees it disabled.
    let (h2, _ch) = PluginHost::new(e.host.config().clone());
    h2.load_dir().await;
    assert!(!h2.list()[0].enabled);
    // Re-enabling clears the counter.
    h2.enable("fx").await.unwrap();
    assert!(h2.disabled_reason("fx").is_none());
}

#[tokio::test]
async fn single_crash_notifies_and_restarts_lazily() {
    let mut e = env(&[Spec::default()]).await;
    e.host.enable("fx").await.unwrap();
    let pid = {
        e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
        e.host.pid("fx").unwrap()
    };
    let err = e.host.command("fx", "fx.crash", &NIL, &NIL).await.unwrap_err();
    assert!(err.message.contains("exited"), "{}", err.message);
    let n = wait_event(&mut e.events, 5, |ev| notify_text(ev).is_some()).await;
    let EventData::PluginNotify(n) = n else { unreachable!() };
    assert_eq!(n.level, NotifyLevel::Warn);
    assert!(n.text.contains("crashed: exited with status 7"), "{}", n.text);
    assert!(e.host.list()[0].enabled);
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    assert_ne!(e.host.pid("fx").unwrap(), pid);
}

#[tokio::test]
async fn rlimit_memory_hog_is_killed() {
    let mut e = env(&[Spec { mode: "memhog", limits: "memory_mb = 64", ..Default::default() }]).await;
    e.host.enable("fx").await.unwrap();
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    let n = wait_event(&mut e.events, 20, |ev| notify_text(ev).is_some()).await;
    let t = notify_text(&n).unwrap();
    assert!(t.contains("memory limit exceeded") && t.contains("> 64 MiB"), "{t}");
    assert!(!e.host.is_running("fx"));
}

#[tokio::test]
async fn rlimit_cpu_hog_is_killed() {
    let mut e = env(&[Spec { mode: "cpuhog", limits: "cpu_secs = 1", ..Default::default() }]).await;
    e.host.enable("fx").await.unwrap();
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    let n = wait_event(&mut e.events, 20, |ev| notify_text(ev).is_some()).await;
    let t = notify_text(&n).unwrap();
    assert!(t.contains("cpu limit exceeded"), "{t}");
    assert!(!e.host.is_running("fx"));
}

#[tokio::test]
async fn install_from_local_dir() {
    let e = env(&[]).await;
    let src = e.tmp.path().join("src-plugins");
    let d = write_plugin(&src, &Spec { name: "local", permissions: &["git.read", "net"], ..Default::default() });
    std::fs::write(d.join("README.md"), "docs").unwrap();
    let info = e.host.install(d.to_str().unwrap()).await.unwrap();
    assert_eq!((info.name.as_str(), info.enabled, info.running), ("local", false, false));
    assert_eq!(info.permissions, vec!["git.read", "net"]);
    assert!(plugins_dir(&e.tmp).join("local/README.md").exists());

    // Disabled until approved.
    let err = e.host.command("local", "local.echo", &NIL, &NIL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    e.host.enable("local").await.unwrap();
    e.host.command("local", "local.echo", &NIL, &NIL).await.unwrap();

    // Reinstall with fewer permissions: grants shrink, enabled kept.
    std::fs::write(
        d.join("plugin.toml"),
        manifest(&Spec { name: "local", permissions: &["git.read"], ..Default::default() }),
    )
    .unwrap();
    e.host.install(d.to_str().unwrap()).await.unwrap();
    assert_eq!(e.host.grants("local"), [Permission::GitRead].into());
    assert!(e.host.list()[0].enabled);

    // Errors.
    assert_eq!(e.host.install("/no/such/dir").await.unwrap_err().code, ErrorCode::NotFound);
    let bad = e.tmp.path().join("bad");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("plugin.toml"), "name = \"Bad!\"\nversion=\"1\"\nexec=[\"x\"]").unwrap();
    assert_eq!(e.host.install(bad.to_str().unwrap()).await.unwrap_err().code, ErrorCode::InvalidParams);
    // No staging leftovers.
    let left: Vec<_> = std::fs::read_dir(plugins_dir(&e.tmp))
        .unwrap()
        .flatten()
        .filter(|x| x.file_name().to_string_lossy().starts_with(".staging"))
        .collect();
    assert!(left.is_empty());
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn install_from_local_git_url() {
    let e = env(&[]).await;
    let repo = e.tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("plugin.toml"), manifest(&Spec { name: "gitplug", ..Default::default() })).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    let url = format!("file://{}", repo.display());
    let info = e.host.install(&url).await.unwrap();
    assert_eq!(info.name, "gitplug");
    let installed = plugins_dir(&e.tmp).join("gitplug");
    assert!(installed.join("plugin.toml").exists() && !installed.join(".git").exists());
    e.host.enable("gitplug").await.unwrap();
    e.host.command("gitplug", "gitplug.echo", &NIL, &NIL).await.unwrap();

    let err = e.host.install(&format!("file://{}/missing-repo", e.tmp.path().display())).await.unwrap_err();
    assert!(err.message.contains("git clone failed"), "{}", err.message);
}

#[tokio::test]
async fn disable_stops_and_persists_grants() {
    let e = env(&[Spec { permissions: &["git.read", "pane.read"], ..Default::default() }]).await;
    let err = e.host.enable_with_grants("fx", &[Permission::GitWrite]).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    e.host.enable_with_grants("fx", &[Permission::PaneRead]).await.unwrap();
    e.host.command("fx", "fx.echo", &NIL, &NIL).await.unwrap();
    let pid = e.host.pid("fx").unwrap();
    e.host.disable("fx").await.unwrap();
    assert!(!e.host.is_running("fx"));
    // Process is gone.
    assert!(pid_gone(pid));

    let raw = std::fs::read_to_string(&e.host.config().state_file).unwrap();
    let st: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(st["plugins"]["fx"], json!({"enabled": false, "grants": ["pane.read"]}));
    let (h2, _ch) = PluginHost::new(e.host.config().clone());
    h2.load_dir().await;
    assert_eq!(h2.grants("fx"), [Permission::PaneRead].into());
}

fn pid_gone(pid: u32) -> bool {
    (0..50).any(|_| {
        let gone = unsafe { libc::kill(pid as i32, 0) } == -1;
        if !gone {
            std::thread::sleep(Duration::from_millis(20));
        }
        gone
    })
}

#[tokio::test]
async fn startup_activation_and_handle_call() {
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(&plugins_dir(&tmp), &Spec { name: "eager", activation: &["*"], ..Default::default() });
    write_plugin(&plugins_dir(&tmp), &Spec { name: "lazy", ..Default::default() });
    let cfg = config(&tmp);
    {
        let (h, _ch) = PluginHost::new(cfg.clone());
        h.load_dir().await;
        h.enable("eager").await.unwrap();
        assert!(h.is_running("eager"), "`*` activation starts on enable");
        h.enable("lazy").await.unwrap();
        assert!(!h.is_running("lazy"));
        h.shutdown_all().await;
        assert!(!h.is_running("eager"));
    }
    let e = env_with(tmp, cfg).await;
    assert!(e.host.is_running("eager"), "`*` activation starts on load_dir");
    assert!(!e.host.is_running("lazy"));

    let v = e.host.handle_call(&Call::PluginList(Default::default())).await.unwrap().unwrap();
    let list: PluginListResult = mmux_proto::value::from_value(&v).unwrap();
    assert_eq!(list.plugins.iter().map(|p| (p.name.as_str(), p.running)).collect::<Vec<_>>(), vec![("eager", true), ("lazy", false)]);
    e.host.handle_call(&Call::PluginDisable(PluginRef { plugin: "eager".into() })).await.unwrap().unwrap();
    assert!(!e.host.is_running("eager"));
    assert!(e.host.handle_call(&Call::HostInfo(Default::default())).await.is_none());
}
