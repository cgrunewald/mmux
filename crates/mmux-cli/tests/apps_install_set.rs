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
