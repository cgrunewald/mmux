//! Bead 05 (hooks): hook bundles, the runner, and `hook.install/list/remove`
//! (docs/relay.html "hook.toml"; harness/CONTRACTS.md "Methods").
//!
//! Runner tests build [`Hooks`] on a temp dir and call the sink directly;
//! install / list / remove go through a real in-process daemon and a framed
//! client. Full bus delivery is bead 03's.

mod common;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_proto::{
    error::ErrorCode,
    methods::{m, Empty},
    relay::{bundle_sha256, BundleFile, BundleKind, BusKind, BusMsg, HookInstallParams, HookRemoveParams},
    value::Value,
};
use mmuxd::{bus::BusSink, hooks::Hooks};

fn file(path: &str, mode: u32, body: &str) -> BundleFile { BundleFile { path: path.into(), mode, bytes: body.as_bytes().to_vec() } }

/// `run` defaults to `/bin/sh run.sh`: on some hosts (endpoint security scanning)
/// exec'ing a freshly written script directly stalls 10-20 s; the one test that
/// proves a bundle-relative `argv[0]` sets `run` itself and a long timeout.
fn manifest(name: &str, extra: &str) -> String {
    let run = if extra.contains("run =") { String::new() } else { "run = [\"/bin/sh\", \"run.sh\"]\n".to_owned() };
    format!("name = \"{name}\"\non = [\"deploy.**\"]\nserve = [\"ask.*\"]\n{run}{extra}")
}

fn bundle(name: &str, script: &str, extra: &str) -> HookInstallParams {
    let files = vec![file("hook.toml", 0o644, &manifest(name, extra)), file("run.sh", 0o755, script)];
    HookInstallParams { name: name.into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files }
}

/// Write a bundle by hand (no daemon) under `<data>/hooks/<name>`.
fn write_hook(data: &Path, name: &str, script: &str, extra: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = data.join("hooks").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hook.toml"), manifest(name, extra)).unwrap();
    std::fs::write(dir.join("run.sh"), script).unwrap();
    std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn msg(id: &str, kind: BusKind, data: serde_json::Value) -> BusMsg {
    BusMsg {
        id: id.into(),
        topic: "ask.status".into(),
        kind,
        from: "atlas".into(),
        to: Some("forge".into()),
        data: mmux_plugin_host::convert::json_to_mp(&data),
        ..Default::default()
    }
}

fn sink(hooks: &Hooks, name: &str) -> Arc<dyn BusSink> {
    hooks.sinks().into_iter().find(|s| s.name() == format!("hook:{name}")).unwrap_or_else(|| panic!("no sink {name}"))
}

fn json(v: &Value) -> serde_json::Value { mmux_plugin_host::convert::mp_to_json(v) }

fn alive(pid: i32) -> bool { unsafe { libc::kill(pid, 0) == 0 } }

#[tokio::test]
async fn shell_hook_gets_env_and_stdin_and_stdout_is_the_reply() {
    let env = common::start().await;
    let mut c = env.client().await;
    let script = r#"#!/bin/sh
data=$(cat)
printf '{"id":"%s","topic":"%s","from":"%s","kind":"%s","node":"%s","sock":"%s","path":"%s","cwd":"%s","data":%s}\n' \
  "$MMUX_BUS_ID" "$MMUX_BUS_TOPIC" "$MMUX_BUS_FROM" "$MMUX_BUS_KIND" "$MMUX_NODE" "$MMUXD_SOCKET" "$PATH" "$(pwd -P)" "$data"
"#;
    let info = c.ok::<m::HookInstall>(&bundle("echo", script, "run = [\"./run.sh\"]\ntimeout_ms = 60000\n")).await;
    assert_eq!((info.on, info.serve), (vec!["deploy.**".to_string()], vec!["ask.*".to_string()]));
    // install refreshed the bus's "hooks" sinks
    assert!(env.daemon.bus.sinks().iter().any(|s| s.name() == "hook:echo"));

    let r = sink(&env.daemon.hooks, "echo")
        .request(&msg("01JREQ", BusKind::Request, serde_json::json!({"n": 7, "s": "hi"})))
        .await
        .unwrap();
    let r = json(&r);
    assert_eq!(r["id"], "01JREQ");
    assert_eq!(r["topic"], "ask.status");
    assert_eq!(r["from"], "atlas");
    assert_eq!(r["kind"], "request");
    assert_eq!(r["node"], ""); // no relay attached yet
    assert_eq!(r["sock"], env.sock.to_string_lossy().as_ref());
    let own = std::env::current_exe().unwrap().parent().unwrap().to_string_lossy().into_owned();
    assert_eq!(r["path"].as_str().unwrap().split(':').next().unwrap(), own, "daemon dir first in PATH");
    let bundle_dir = env.dir.path().join("hooks/echo").canonicalize().unwrap();
    assert_eq!(r["cwd"], bundle_dir.to_string_lossy().as_ref());
    assert_eq!(r["data"], serde_json::json!({"n": 7, "s": "hi"}));
}

#[tokio::test]
async fn non_json_stdout_is_a_string_reply() {
    let d = common::tmpdir();
    write_hook(d.path(), "txt", "#!/bin/sh\necho 'plain words'\n", "");
    let hooks = Hooks::load(d.path());
    let r = sink(&hooks, "txt").request(&msg("1", BusKind::Request, serde_json::json!(null))).await.unwrap();
    assert_eq!(r, Value::from("plain words"));
}

#[tokio::test]
async fn non_zero_exit_is_an_error_with_the_stderr_tail() {
    let d = common::tmpdir();
    let script = "#!/bin/sh\necho FIRST-MARK >&2\nhead -c 6000 /dev/zero | tr '\\0' x >&2\necho LAST-MARK >&2\nexit 3\n";
    write_hook(d.path(), "fail", script, "");
    let hooks = Hooks::load(d.path());
    let e = sink(&hooks, "fail").request(&msg("1", BusKind::Request, serde_json::json!({}))).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(e.message.contains("exit 3"), "{}", e.message);
    assert!(e.message.contains("LAST-MARK"), "{}", e.message);
    assert!(!e.message.contains("FIRST-MARK"), "only the tail: {}", e.message.len());
    assert!(e.message.len() <= 2048 + 100, "{}", e.message.len());
}

#[tokio::test]
async fn timeout_kills_the_child_and_its_grandchild() {
    let d = common::tmpdir();
    let script = "#!/bin/sh\nsleep 30 &\necho $! > gc.pid\necho $$ > c.pid\nsleep 30\n";
    let dir = write_hook(d.path(), "slow", script, "timeout_ms = 2000\n");
    let hooks = Hooks::load(d.path());
    let t0 = Instant::now();
    let e = sink(&hooks, "slow").request(&msg("1", BusKind::Request, serde_json::json!({}))).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout, "{e}");
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    let pid = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap().trim().parse::<i32>().unwrap();
    let (c, gc) = (pid("c.pid"), pid("gc.pid"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while (alive(c) || alive(gc)) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(c), "child {c} still alive");
    assert!(!alive(gc), "grandchild {gc} still alive");
}

#[tokio::test]
async fn four_run_at_once_sixty_four_wait_then_busy() {
    let d = common::tmpdir();
    let dir = write_hook(d.path(), "busy", "#!/bin/sh\ntouch \"started.$MMUX_BUS_ID\"\nsleep 3\n", "");
    let hooks = Hooks::load(d.path());
    let s = sink(&hooks, "busy");
    for i in 0..(4 + 64) {
        s.signal(&msg(&format!("s{i}"), BusKind::Signal, serde_json::json!({}))).await;
    }
    let e = s.request(&msg("r", BusKind::Request, serde_json::json!({}))).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let started = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("started.")).count();
    assert_eq!(started, 4, "exactly 4 run at once");
}

#[tokio::test]
async fn bad_manifests_are_skipped_not_fatal() {
    let d = common::tmpdir();
    write_hook(d.path(), "good", "#!/bin/sh\n", "");
    let bad = d.path().join("hooks/bad");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("hook.toml"), "name = 1").unwrap();
    let mism = d.path().join("hooks/other");
    std::fs::create_dir_all(&mism).unwrap();
    std::fs::write(mism.join("hook.toml"), manifest("notother", "")).unwrap();
    let slow = d.path().join("hooks/toolong");
    std::fs::create_dir_all(&slow).unwrap();
    std::fs::write(slow.join("hook.toml"), manifest("toolong", "timeout_ms = 60001\n")).unwrap();
    let hooks = Hooks::load(d.path());
    let names: Vec<String> = hooks.sinks().iter().map(|s| s.name()).collect();
    assert_eq!(names, vec!["hook:good"]);
}

#[tokio::test]
async fn install_with_wrong_sha_is_refused() {
    let env = common::start().await;
    let mut c = env.client().await;
    let mut b = bundle("x", "#!/bin/sh\n", "");
    b.sha256 = "0".repeat(64);
    let e = c.call::<m::HookInstall>(&b).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(e.message.contains("sha256"), "{}", e.message);
    assert!(!env.dir.path().join("hooks/x").exists());
}

#[tokio::test]
async fn unsafe_paths_are_refused() {
    let env = common::start().await;
    let mut c = env.client().await;
    for bad in ["../x", "a/../../x", "/etc/x", "a//b", "./a", "", ".mmux-bundle.json"] {
        let mut b = bundle("p", "#!/bin/sh\n", "");
        b.files.push(file(bad, 0o644, "evil"));
        b.sha256 = bundle_sha256(&b.files);
        let e = c.call::<m::HookInstall>(&b).await.unwrap().unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams, "{bad:?}: {e}");
        assert!(e.message.contains("unsafe path"), "{bad:?}: {}", e.message);
    }
    assert!(!env.dir.path().join("x").exists());
    assert!(!env.dir.path().join("hooks/x").exists());
    assert!(!env.dir.path().join("hooks/p").exists());
    // bad bundle names never become paths either
    let mut b = bundle("p", "#!/bin/sh\n", "");
    b.name = "../p".into();
    assert_eq!(c.call::<m::HookInstall>(&b).await.unwrap().unwrap_err().code, ErrorCode::InvalidParams);
}

#[tokio::test]
async fn reinstall_same_sha_is_a_no_op() {
    let env = common::start().await;
    let mut c = env.client().await;
    let b = bundle("same", "#!/bin/sh\necho 1\n", "");
    let first = c.ok::<m::HookInstall>(&b).await;
    let p = env.dir.path().join("hooks/same/run.sh");
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let before = std::fs::metadata(&p).unwrap();
    assert_eq!(before.permissions().mode() & 0o777, 0o755, "mode kept");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let again = c.ok::<m::HookInstall>(&b).await;
    assert_eq!(first, again);
    let after = std::fs::metadata(&p).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(before.ino(), after.ino());
}

#[tokio::test]
async fn new_sha_replaces_the_bundle_atomically() {
    let env = common::start().await;
    let mut c = env.client().await;
    let mut v1 = bundle("ver", "#!/bin/sh\necho '\"v1\"'\n", "");
    v1.files.push(file("only-v1.txt", 0o644, "old"));
    v1.sha256 = bundle_sha256(&v1.files);
    c.ok::<m::HookInstall>(&v1).await;
    let root = env.dir.path().join("hooks");

    // A reader that must never see the bundle dir missing or half-written.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (stop, dir) = (stop.clone(), root.join("ver"));
        std::thread::spawn(move || {
            let mut bad = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let toml = dir.join("hook.toml").exists();
                let script = std::fs::read_to_string(dir.join("run.sh")).unwrap_or_default();
                if !toml || !(script.contains("v1") || script.contains("v2")) {
                    bad += 1;
                }
            }
            bad
        })
    };
    let v2 = bundle("ver", "#!/bin/sh\necho '\"v2\"'\n", "");
    for _ in 0..20 {
        c.ok::<m::HookInstall>(&v1).await;
        c.ok::<m::HookInstall>(&v2).await;
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(reader.join().unwrap(), 0, "reader saw a missing or partial bundle");

    let info = c.ok::<m::HookInstall>(&v2).await;
    assert_eq!(info.sha256, v2.sha256);
    assert!(!root.join("ver/only-v1.txt").exists(), "old files gone");
    let leftovers: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().starts_with('.')).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let list = c.ok::<m::HookList>(&Empty {}).await;
    assert_eq!(list.hooks.iter().map(|h| (h.name.as_str(), h.sha256.as_str())).collect::<Vec<_>>(), vec![("ver", v2.sha256.as_str())]);
    let r = sink(&env.daemon.hooks, "ver").request(&msg("1", BusKind::Request, serde_json::json!({}))).await.unwrap();
    assert_eq!(r, Value::from("v2"), "the live sink runs the new bundle");
}

#[tokio::test]
async fn remove_drops_the_bundle_and_its_sink() {
    let env = common::start().await;
    let mut c = env.client().await;
    c.ok::<m::HookInstall>(&bundle("gone", "#!/bin/sh\n", "")).await;
    assert!(env.daemon.bus.sinks().iter().any(|s| s.name() == "hook:gone"));
    let _: Empty = c.ok::<m::HookRemove>(&HookRemoveParams { name: "gone".into() }).await;
    assert!(!env.dir.path().join("hooks/gone").exists());
    assert!(!env.daemon.bus.sinks().iter().any(|s| s.name() == "hook:gone"));
    assert!(c.ok::<m::HookList>(&Empty {}).await.hooks.is_empty());
    let e = c.call::<m::HookRemove>(&HookRemoveParams { name: "gone".into() }).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn plugin_bundles_install_through_the_plugin_host_and_list_and_remove() {
    let env = common::start().await;
    let mut c = env.client().await;
    let files = vec![
        file("plugin.toml", 0o644, "name = \"pb\"\nversion = \"1\"\nexec = [\"./p.sh\"]\nactivation = [\"signal:deploy.*\"]\n"),
        file("p.sh", 0o755, "#!/bin/sh\nexit 0\n"),
    ];
    let p = HookInstallParams { name: "pb".into(), kind: BundleKind::Plugin, sha256: bundle_sha256(&files), files };
    let info = c.ok::<m::HookInstall>(&p).await;
    assert_eq!((info.name.as_str(), info.kind, info.sha256.as_str()), ("pb", BundleKind::Plugin, p.sha256.as_str()));
    assert!(env.daemon.plugins.list().iter().any(|i| i.name == "pb" && !i.enabled), "registered, disabled until the user enables it");
    let pdir = env.dir.path().join("plugins/pb");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(pdir.join("p.sh")).unwrap().permissions().mode() & 0o777, 0o755);
    let list = c.ok::<m::HookList>(&Empty {}).await;
    assert_eq!(list.hooks.len(), 1);
    assert_eq!(list.hooks[0].kind, BundleKind::Plugin);
    // a plugin.toml naming another plugin is refused
    let mut wrong = p.clone();
    wrong.name = "pc".into();
    assert_eq!(c.call::<m::HookInstall>(&wrong).await.unwrap().unwrap_err().code, ErrorCode::InvalidParams);

    let _: Empty = c.ok::<m::HookRemove>(&HookRemoveParams { name: "pb".into() }).await;
    assert!(!pdir.exists());
    assert!(!env.daemon.plugins.list().iter().any(|i| i.name == "pb"));
    assert!(c.ok::<m::HookList>(&Empty {}).await.hooks.is_empty());
}

#[test]
fn bundle_path_rule() {
    use mmuxd::hooks::safe_rel_path;
    for ok in ["run.sh", "bin/run", "a/b/c.txt", ".env", "a..b"] {
        assert!(safe_rel_path(ok), "{ok:?}");
    }
    for bad in ["", "../x", "a/../../x", "a/..", "..", "/etc/x", "a//b", "./a", "a/", ".mmux-bundle.json", "a\0b"] {
        assert!(!safe_rel_path(bad), "{bad:?}");
    }
}
