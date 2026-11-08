//! f58: every headless fleet command ends. A machine whose bridge starts but never answers
//! holds `mmux fleet enroll` in connect; past `MMUX_CTL_DEADLINE` the command exits 5
//! (timeout) with a message naming the bound, and its bridge processes go with it.

use std::{
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn a_stuck_bridge_ends_at_the_deadline_with_a_clear_error_and_no_leftovers() {
    let tmp = tempfile::Builder::new().prefix("mcd").tempdir_in("/tmp").unwrap();
    let h = tmp.path();
    let tag = format!("{}", 6_000_000 + std::process::id() % 100_000);
    std::fs::create_dir_all(h.join("cfg/mmux")).unwrap();
    let config = h.join("cfg/mmux/config.toml");
    std::fs::write(&config, format!("[hosts.stuck]\nconnect = \"stuck\"\n[connectors.stuck]\nkind = \"command\"\nstream = \"sleep {tag}\"\nexec = \"sleep {tag}\"\n")).unwrap();
    let t0 = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_mmux"))
        .args(["fleet", "enroll", "stuck", "--headless"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", h)
        .env("XDG_CONFIG_HOME", h.join("cfg"))
        .env("XDG_DATA_HOME", h.join("data"))
        .env("XDG_STATE_HOME", h.join("state"))
        .env("XDG_CACHE_HOME", h.join("cache"))
        .env("XDG_RUNTIME_DIR", h.join("run"))
        .env("MMUX_CONFIG", &config)
        .env("MMUX_SOCKET", h.join("run/none.sock"))
        .env("MMUX_BOOTSTRAP", "never")
        .env("MMUX_AGENTS_TTY", "0")
        .env("MMUX_CTL_DEADLINE", "2")
        .output()
        .unwrap();
    let took = t0.elapsed();
    let err = String::from_utf8_lossy(&out.stderr);
    let left = Command::new("pgrep").args(["-f", &format!("sleep {tag}")]).output().unwrap();
    let _ = Command::new("pkill").args(["-f", &format!("sleep {tag}")]).status();
    // connect alone would wait 15 s (CONNECT_TIMEOUT) and exit 4
    assert_eq!(out.status.code(), Some(5), "stderr: {err}");
    assert!(took < Duration::from_secs(8), "took {took:?}");
    assert!(err.contains("no answer within 2 s") && err.contains("MMUX_CTL_DEADLINE"), "stderr: {err}");
    assert!(left.stdout.is_empty(), "bridge left running: {}", String::from_utf8_lossy(&left.stdout));
}
