//! `mmux hooks list|log|run` (docs/hooks.md) as the built binary: through a running app (an
//! in-process fixture core with a ctl socket) and headless (no app: the hook runs here, output
//! printed). Temp HOME / XDG; hooks run /bin/sh fakes (MMUX_HOOK_SHELL).

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use serde_json::Value;

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");

const CONFIG: &str = r#"
[[hook]]
name = "security-key"
on = "resume"
idle_after = "2h"
ui = "none"
blocks = "connect"
run = "echo 'Identity added: SK'"

[[hook]]
name = "broken"
on = "wake"
ui = "none"
run = "echo 'sign_and_send_pubkey: signing failed' >&2; exit 7"

[[hook]]
name = "script"
on = "startup"
js = "return true"
"#;

fn mmux(home: &Path, sock: &Path, args: &[&str]) -> Output {
    Command::new(MMUX)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("MMUX_CONFIG", home.join("cfg/config.toml"))
        .env("MMUX_CTL", sock)
        .env("MMUX_HOOK_SHELL", "/bin/sh")
        .output()
        .unwrap()
}

fn text(o: &Output) -> (String, String) {
    (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

struct Obs;
impl mmux_ffi::Observer for Obs {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

#[test]
fn hooks_cli_through_the_app_and_headless() {
    let tmp = tempfile::Builder::new().prefix("mhk").tempdir_in("/tmp").unwrap();
    let home = tmp.path();
    std::fs::create_dir_all(home.join("cfg")).unwrap();
    std::fs::write(home.join("cfg/config.toml"), CONFIG).unwrap();
    let none = home.join("none.sock");

    // ---- headless (no app): list from config.toml, run here
    let o = mmux(home, &none, &["hooks"]);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    assert!(err.contains("the app isn't running"), "{err}");
    assert!(out.contains("security-key  on resume (after 2h away)  [run · none · blocks connect]"), "{out}");
    assert!(out.contains("last: never ran"), "{out}");
    let o = mmux(home, &none, &["hooks", "run", "security-key"]);
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}{err}");
    assert_eq!(out, "Identity added: SK\n");
    let o = mmux(home, &none, &["hooks", "run", "broken"]);
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(7), "{out}{err}");
    assert!(err.contains("sign_and_send_pubkey: signing failed"), "{err}");
    let o = mmux(home, &none, &["hooks", "run", "script"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o).1.contains("needs the mmux app"));
    let o = mmux(home, &none, &["hooks", "log"]);
    assert_eq!(o.status.code(), Some(4), "the run log lives in the app");
    let o = mmux(home, &none, &["hooks", "frob"]);
    assert_eq!(o.status.code(), Some(2));

    // ---- through the app (its ctl socket)
    std::env::set_var("MMUX_HOOK_SHELL", "/bin/sh");
    let sock = home.join("c.sock");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-ffi/fixtures/three-hosts.json");
    let core = mmux_ffi::Core::new(home.join("cfg"), home.join("appdata"), mmux_ffi::CoreMode::fixture(fixture.display().to_string()).with_ctl(Some(sock.display().to_string()), true), Arc::new(Obs)).unwrap();
    let o = mmux(home, &sock, &["hooks", "run", "security-key"]);
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}{err}");
    assert!(err.starts_with("security-key: ok (exit 0) · "), "{err}");
    let o = mmux(home, &sock, &["hooks", "run", "broken"]);
    assert_eq!(o.status.code(), Some(7), "{:?}", text(&o));
    let o = mmux(home, &sock, &["hooks", "log", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = v.as_array().unwrap();
    // the startup js hook ran at launch, then the two runs; never any output
    let names: Vec<&str> = rows.iter().map(|r| r["hook"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["script", "security-key", "broken"], "{v}");
    assert_eq!((rows[2]["result"].as_str(), rows[2]["code"].as_i64()), (Some("failed"), Some(7)));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("signing failed"));
    let o = mmux(home, &sock, &["hooks", "list"]);
    let (out, _) = text(&o);
    assert!(out.contains("broken  on wake  [run · none]\n    last: failed (exit 7) · "), "{out}");
    core.shutdown();
}
