//! K3: `mmux <command>` drives a running app over its ctl socket — tested against the
//! headless core (mmux-ffi fixture mode), never the Mac app. Z8: `mmux skill install`.
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mmux_ffi::{Core, CoreMode, Observer};
use serde_json::json;

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn core(dir: &tempfile::TempDir) -> (Core, String) {
    let fx = json!({
        "hosts": [{"name": "atlas", "local": true}],
        "sessions": [{"host": "atlas", "name": "work"}],
        "panes": {"a": {"host": "atlas", "session": "work", "cwd": "/tmp"}},
        "workspaces": [{"index": "1", "name": "w", "tabs": [{"name": "main", "focused": "a", "layout": {"pane": "a"}}]}],
        "focus": "a"
    });
    let p = dir.path().join("fx.json");
    std::fs::write(&p, fx.to_string()).unwrap();
    let mut sock = dir.path().join("c.sock").display().to_string();
    if sock.len() > 100 {
        sock = format!("/tmp/mmux-cli-test-{}.sock", std::process::id());
    }
    let c = Core::new(dir.path().join("cfg"), dir.path().join("data"), CoreMode::fixture(p.display().to_string()).with_ctl(Some(sock.clone()), true), Arc::new(Quiet)).unwrap();
    (c, sock)
}

fn mmux(sock: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mmux")).args(args).env("MMUX_CTL", sock).env("MMUX_CONFIG", "/nonexistent/config.toml").output().unwrap()
}

fn leaves(c: &Core) -> usize {
    c.with_state(|s| s.tab().map(|t| t.layout.leaves().len()).unwrap_or(0))
}

#[test]
fn mmux_command_drives_the_running_app() {
    let dir = tempfile::tempdir().unwrap();
    let (c, sock) = core(&dir);
    assert_eq!(leaves(&c), 1);
    let o = mmux(&sock, &["split", "right"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let end = Instant::now() + Duration::from_secs(10);
    while leaves(&c) < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(leaves(&c), 2);
    // chained + quoted words, --json prints state_after
    let o = mmux(&sock, &["tab", "new", ";", "tab", "rename", "my tab", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v.get("focus").is_some(), "{v}");
    // explicit `mmux app` form for words that are CLI subcommands
    let o = mmux(&sock, &["app", "zoom"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    // parse errors fail locally (app untouched), app errors are reported
    let o = mmux(&sock, &["splt", "right"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("unknown command `splt`"));
    let o = mmux("/nonexistent.sock", &["zoom"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("no running mmux app"));
    c.shutdown();
}

#[test]
fn skill_install_writes_skill_md() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("skills/mmux");
    let o = Command::new(env!("CARGO_BIN_EXE_mmux")).args(["skill", "install", "--dir", d.to_str().unwrap()]).env("MMUX_CONFIG", "/nonexistent").output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let md = std::fs::read_to_string(d.join("SKILL.md")).unwrap();
    assert!(md.starts_with("---\nname: mmux\n"));
    assert!(md.contains(&format!("version: {}", env!("CARGO_PKG_VERSION"))));
    assert!(md.contains("wait-message") && md.contains("inspector select"));
    assert_eq!(md, mmux_model_skill());
}

fn mmux_model_skill() -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_mmux")).args(["skill", "install", "--print"]).output().unwrap();
    String::from_utf8(o.stdout).unwrap()
}
