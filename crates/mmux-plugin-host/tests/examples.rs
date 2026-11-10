//! The example plugins (plugins/examples) running under the real host.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use mmux_plugin_host::Permission;
use mmux_proto::model::ViewKind;
use mmux_proto::{ErrorCode, EventData, Value};
use serde_json::json;

const NIL: Value = Value::Nil;

/// hello-world binary: `MMUX_HELLO_WORLD_BIN`, else built with cargo into target/plugin-examples.
fn hello_world_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_HELLO_WORLD_BIN") {
        return PathBuf::from(p);
    }
    let root = repo_root();
    let target = root.join("target/plugin-examples");
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--quiet", "--manifest-path"])
        .arg(root.join("plugins/examples/hello-world/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .expect("run cargo");
    assert!(st.success(), "building hello-world failed");
    target.join("debug/hello-world")
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(from, to).unwrap();
}

#[tokio::test]
async fn hello_world_example() {
    let mut e = env(&[]).await;
    // Stage the plugin dir the way build.sh lays it out: plugin.toml + bin/hello-world.
    let src = e.tmp.path().join("hello-src");
    copy(&repo_root().join("plugins/examples/hello-world/plugin.toml"), &src.join("plugin.toml"));
    // a symlink (install keeps it one): every test runs the one built file, scanned by macOS once, not a fresh
    // copy whose first exec waits seconds under load inside the timed `initialize`
    mmux_testkit::link_exec(hello_world_bin(), src.join("bin/hello-world"));
    let info = e.host.install(src.to_str().unwrap()).await.unwrap();
    assert_eq!(info.commands[0].id, "hello-world.greet");
    e.host.enable("hello-world").await.unwrap();
    assert!(!e.host.is_running("hello-world"));

    let r = e.host.command("hello-world", "hello-world.greet", &mp(json!({"name": "Ada"})), &NIL).await.unwrap();
    assert_eq!(json(&r.result), json!({"greeting": "Hello, Ada!"}));
    wait_event(&mut e.events, 5, |ev| notify_text(ev) == Some("Hello, Ada!")).await;
    wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginViewUpdated(u) if u.view == "hello-world.panel")).await;

    let v = e.host.view("hello-world", "hello-world.panel", &mp(json!({"branch": "feature"}))).await.unwrap();
    assert_eq!(v.kind, ViewKind::Markdown);
    let c = json(&v.content);
    let text = c["text"].as_str().unwrap();
    assert!(text.contains("Greetings so far: **1**") && text.contains("`feature`"), "{text}");
    assert_eq!(c["actions"][0]["command"], json!("hello-world.greet"));
}

fn have_node() -> bool { Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) }

async fn pr_status_env(grants: Option<&[Permission]>) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let ex = repo_root().join("plugins/examples/pr-status");
    let src = tmp.path().join("pr-src");
    for f in ["plugin.toml", "dist/main.mjs", "dist/mmux-sdk.mjs"] {
        copy(&ex.join(f), &src.join(f));
    }
    let mut cfg = config(&tmp);
    cfg.env.push(("MMUX_PR_FIXTURE".into(), ex.join("fixtures/prs.json").display().to_string()));
    let e = env_with(tmp, cfg).await;
    e.host.install(src.to_str().unwrap()).await.unwrap();
    match grants {
        None => e.host.enable("pr-status").await.unwrap(),
        Some(g) => e.host.enable_with_grants("pr-status", g).await.unwrap(),
    }
    e
}

#[tokio::test]
async fn pr_status_example_with_node() {
    if !have_node() {
        eprintln!("SKIP pr_status_example_with_node: node not installed");
        return;
    }
    let mut e = pr_status_env(None).await;
    assert!(!e.host.is_running("pr-status"));

    // Lazy activation via worktree:* ; the plugin answers the event with view.update.
    e.host.dispatch_event("worktree.changed", &mp(json!({"worktree": "01HWFEATURE"}))).await;
    assert!(e.host.is_running("pr-status"));
    wait_event(&mut e.events, 10, |ev| matches!(ev, EventData::PluginViewUpdated(u) if u.plugin == "pr-status")).await;

    let ctx = mp(json!({"worktree": "01HWFEATURE"}));
    let v = e.host.view("pr-status", "pr-status.panel", &ctx).await.unwrap();
    assert_eq!(v.kind, ViewKind::Tree);
    let c = json(&v.content);
    let pr = &c["items"][0];
    assert_eq!(pr["label"], json!("#42 Extend notes with feature work"));
    assert_eq!(pr["description"], json!("open · dev → main"));
    assert_eq!(pr["children"][0]["badge"], json!("1/3"));
    assert_eq!(pr["children"][0]["children"][1]["icon"], json!("x"));
    assert_eq!(pr["children"][1]["children"][1]["description"], json!("changes requested"));
    assert_eq!(pr["action"]["command"], json!("pr-status.open"));
    assert!(e.log.lock().unwrap().contains(&"git.status".to_string()), "branch must come from git.status");

    let r = e.host.command("pr-status", "pr-status.open", &NIL, &ctx).await.unwrap();
    assert_eq!(json(&r.result), json!({"open_url": "https://example.invalid/mmux-fixture/pull/42"}));

    // No worktree in context → placeholder tree.
    let v = e.host.view("pr-status", "pr-status.panel", &NIL).await.unwrap();
    assert_eq!(json(&v.content)["items"][0]["label"], json!("No worktree selected"));

    e.host.command("pr-status", "pr-status.refresh", &NIL, &NIL).await.unwrap();
    wait_event(&mut e.events, 5, |ev| matches!(ev, EventData::PluginViewUpdated(_))).await;
}

#[tokio::test]
async fn pr_status_without_git_read_is_denied() {
    if !have_node() {
        eprintln!("SKIP pr_status_without_git_read_is_denied: node not installed");
        return;
    }
    let e = pr_status_env(Some(&[Permission::Net])).await;
    let err = e.host.view("pr-status", "pr-status.panel", &mp(json!({"worktree": "W"}))).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied, "{err}");
    assert!(err.message.contains("git.read"), "{}", err.message);
    assert!(e.log.lock().unwrap().is_empty());
}

/// bus-echo (plugins/examples/bus-echo): `[bus] serve = ["echo.**"]` answers
/// with its input; started lazily by the first request.
#[tokio::test]
async fn bus_echo_example_with_node() {
    if !have_node() {
        eprintln!("SKIP bus_echo_example_with_node: node not installed");
        return;
    }
    use mmux_proto::relay::{BusKind, BusMsg};
    let tmp = tempfile::tempdir().unwrap();
    let ex = repo_root().join("plugins/examples/bus-echo");
    let src = tmp.path().join("echo-src");
    for f in ["plugin.toml", "dist/main.mjs", "dist/mmux-sdk.mjs"] {
        copy(&ex.join(f), &src.join(f));
    }
    let cfg = config(&tmp);
    let e = env_with(tmp, cfg).await;
    e.host.install(src.to_str().unwrap()).await.unwrap();
    e.host.enable("bus-echo").await.unwrap();
    assert!(!e.host.is_running("bus-echo"));
    let bp = e.host.bus_plugins();
    assert_eq!((bp[0].on.clone(), bp[0].serve.clone()), (vec!["deploy.**".to_string()], vec!["echo.**".to_string()]));
    let m = BusMsg { id: "01J".into(), topic: "echo.hi".into(), kind: BusKind::Request, from: "atlas".into(), data: mp(json!({"x": [1, "two"]})), ..Default::default() };
    let r = e.host.bus_request("bus-echo", &m).await.unwrap();
    assert_eq!(json(&r), json!({"x": [1, "two"]}));
    assert!(e.host.is_running("bus-echo"));
}
