//! f43 (from f39): `mmux apps install <dir> --set k=v` is checked against the
//! app's `[config]` before anything is staged: unknown keys, wrong types,
//! out-of-range values and malformed `--set` are usage errors (exit 2), and
//! `--set` on another verb is refused. (That accepted values reach the
//! service: mmux-fakefleet tests/install_set.rs.)
//!
//! cargo test -p mmux-cli --test apps_install_set

use std::{path::Path, process::Command};

const APP: &str = "name = \"cfgshow\"\nversion = \"0.1.0\"\n[roles.show]\nplace = { count = 1 }\nservice = { exec = [\"sh\", \"show.sh\"] }\n[config]\nworkers = { type = \"int\", default = 2, min = 1, max = 8 }\nloud = { type = \"bool\", default = false }\n";

/// `mmux <args>` in a temp HOME/XDG (headless controller, no app ctl socket).
fn mmux(home: &Path, args: &[&str]) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    c.args(args).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", home).env("MMUX_AGENTS_TTY", "0").env("MMUX_CTL", home.join("no-app.sock"));
    for (k, d) in [("XDG_CONFIG_HOME", "c"), ("XDG_DATA_HOME", "d"), ("XDG_STATE_HOME", "s"), ("XDG_CACHE_HOME", "k"), ("XDG_RUNTIME_DIR", "r")] {
        c.env(k, home.join(d));
    }
    let out = c.output().expect("run mmux");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn bad_set_values_exit_2_and_stage_nothing() {
    let t = tempfile::Builder::new().prefix("mmset").tempdir_in("/tmp").unwrap();
    let (app, home) = (t.path().join("app"), t.path().join("h"));
    std::fs::create_dir_all(&app).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(app.join("app.toml"), APP).unwrap();
    std::fs::write(app.join("show.sh"), "exec sleep 1\n").unwrap();
    let src = app.to_string_lossy().into_owned();
    for (set, want) in [
        ("nope=1", "app cfgshow has no config `nope` (config: loud, workers)"),
        ("workers=x", "`workers` is an int"),
        ("workers=9", "--set:"),
        ("loud=yes", "`loud` is a bool"),
        ("novalue", "want key=value"),
    ] {
        let (code, err) = mmux(&home, &["apps", "install", &src, "--set", set, "--headless", "--yes"]);
        assert_eq!(code, 2, "--set {set}: {err}");
        assert!(err.contains(want), "--set {set}: {err}");
    }
    assert!(!home.join("d/mmux/fleet/stage/cfgshow").exists(), "nothing staged");
    assert_eq!(std::fs::read_to_string(app.join("app.toml")).unwrap(), APP, "source untouched");
    let (code, err) = mmux(&home, &["apps", "status", "--set", "a=1", "--headless"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--set applies to `apps install` only"), "{err}");
}

/// fu-agents: a stand-in for the running app's ctl socket: answers `apps.plan` with `plan` and
/// `apps.install` with `{approved: true}`; every request's `{cmd, args}` goes to the returned list.
fn stub_app(sock: &Path, plan: serde_json::Value) -> (std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Write};
    let l = std::os::unix::net::UnixListener::bind(sock).unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let h = std::thread::spawn(move || {
        // the CLI's probe (connect only), then one connection per verb; ends after apps.install
        for c in l.incoming() {
            let Ok(c) = c else { return };
            let mut line = String::new();
            if BufReader::new(&c).read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let cmd = req["cmd"].as_str().unwrap_or_default().to_owned();
            s2.lock().unwrap().push(serde_json::json!({"cmd": cmd, "args": req["args"]}));
            let result = if cmd == "apps.plan" { plan.clone() } else { serde_json::json!({"approved": true}) };
            let mut w = &c;
            let _ = writeln!(w, "{}", serde_json::json!({"id": 1, "ok": true, "result": result}));
            if cmd != "apps.plan" {
                return;
            }
        }
    });
    (seen, h)
}

fn mmux_ctl(home: &Path, ctl: &Path, args: &[&str]) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    c.args(args).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", home).env("MMUX_AGENTS_TTY", "0").env("MMUX_CTL", ctl);
    for (k, d) in [("XDG_CONFIG_HOME", "c"), ("XDG_DATA_HOME", "d"), ("XDG_STATE_HOME", "s"), ("XDG_CACHE_HOME", "k"), ("XDG_RUNTIME_DIR", "r")] {
        c.env(k, home.join(d));
    }
    let out = c.output().expect("run mmux");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// fu-agents (UX-pass gap "`--set` via running app refused"): with the app's ctl socket up,
/// `apps install --set` sends the values as `set` to `apps.plan` AND `apps.install` (the app stages
/// with them, as the headless path does), and the install names the planned `tree` (the bundle that
/// was approved). An app whose plan has no `config` (older: it would ignore `set`) → exit 2, no install.
/// Before the fix: exit 2 "pass --headless", no request at all.
#[test]
fn set_goes_through_the_running_app() {
    let t = tempfile::Builder::new().prefix("mmsc").tempdir_in("/tmp").unwrap();
    let (app, home) = (t.path().join("app"), t.path().join("h"));
    std::fs::create_dir_all(&app).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(app.join("app.toml"), APP).unwrap();
    let src = app.to_string_lossy().into_owned();

    let sock = t.path().join("ctl.sock");
    let plan = serde_json::json!({"app": "cfgshow", "tree": "a1b2", "consent": {"needs_prompt": true}, "config": {"workers": 5, "loud": true}});
    let (seen, h) = stub_app(&sock, plan);
    let (code, err) = mmux_ctl(&home, &sock, &["apps", "install", &src, "--set", "workers=5", "--set", "loud=true", "--yes"]);
    assert_eq!(code, 0, "{err}");
    h.join().unwrap();
    let seen = seen.lock().unwrap().clone();
    let set = serde_json::json!(["workers=5", "loud=true"]);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!((seen[0]["cmd"].as_str(), &seen[0]["args"]["set"], seen[0]["args"]["source"].as_str()), (Some("apps.plan"), &set, Some(src.as_str())), "{seen:?}");
    assert_eq!((seen[1]["cmd"].as_str(), &seen[1]["args"]["set"]), (Some("apps.install"), &set), "{seen:?}");
    assert_eq!((&seen[1]["args"]["approve"], &seen[1]["args"]["tree"]), (&serde_json::json!(true), &serde_json::json!("a1b2")), "{seen:?}");

    // an app that does not know `set` (no `config` in its plan): refused before anything installs
    let sock = t.path().join("old.sock");
    let (seen, _h) = stub_app(&sock, serde_json::json!({"app": "cfgshow", "tree": "a1b2", "consent": {"needs_prompt": true}}));
    let (code, err) = mmux_ctl(&home, &sock, &["apps", "install", &src, "--set", "workers=5", "--yes"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("does not apply --set"), "{err}");
    assert!(seen.lock().unwrap().iter().all(|r| r["cmd"] == "apps.plan"), "installed anyway: {:?}", seen.lock().unwrap());
}

/// `mmux apps install .` through the running app: the app gets the directory as an absolute path.
/// Before the fix it got `.`, resolved it against its own working directory (`/`) and refused the
/// "bundle" (`var: symlinks are refused in a bundle`).
#[test]
fn relative_source_goes_to_the_app_absolute() {
    let t = tempfile::Builder::new().prefix("mmsr").tempdir_in("/tmp").unwrap();
    let (app, home) = (t.path().join("app"), t.path().join("h"));
    std::fs::create_dir_all(&app).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(app.join("app.toml"), APP).unwrap();
    let sock = t.path().join("ctl.sock");
    let (seen, h) = stub_app(&sock, serde_json::json!({"app": "cfgshow", "tree": "a1b2", "consent": {"needs_prompt": true}, "config": {}}));
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    c.args(["apps", "install", ".", "--yes"]).current_dir(&app).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", &home)
        .env("MMUX_AGENTS_TTY", "0").env("MMUX_CTL", &sock);
    let out = c.output().expect("run mmux");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    h.join().unwrap();
    let seen = seen.lock().unwrap().clone();
    let want = std::fs::canonicalize(&app).unwrap().to_string_lossy().into_owned(); // the cwd as the process sees it
    assert!(seen.iter().all(|r| r["args"]["source"].as_str() == Some(want.as_str())), "{seen:?}");
}
