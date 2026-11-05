//! Agents across versions and reconnects, in-process through the core over real daemons:
//!
//! ```text
//!  Core(Live) ── local = `mmux daemon serve` "mac" (this build)
//!             ├─ [hosts.atlas] = this build's daemon via `daemon bridge`   (Full: `agents` cap)
//!             └─ [hosts.old]   = $MMUX_OLD_MMUX's daemon via `daemon bridge` (no `agents` cap: Legacy)
//!  old:   claude --osc work:1,done → done/osc (legacy row);  gemini (no OSC) → idle/process
//!  atlas: claude --osc work:1,done → done/osc
//!  the link of each host breaks (its bridge is killed, the daemon lives): rows go, then come back
//!  no agents toast / warning for the old host at any point
//! ```
//!
//! Needs an mmux built before agent tracking: `MMUX_OLD_MMUX=<old target>/debug/mmux
//! cargo test -p mmux-ffi --test agents_compat -- --ignored` (e.g. a worktree at e027aea).

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::CoreMode;
use mmux_model::store::{ConnState, Intent};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(30);

fn manifest() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

fn this_mmux() -> PathBuf {
    let root = manifest().join("../..");
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())).args(["build", "-q", "-p", "mmux-cli", "--bin", "mmux"]).current_dir(&root).status().unwrap();
    assert!(st.success());
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
    target.join("debug/mmux").canonicalize().unwrap()
}

struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
}

impl Daemon {
    fn start(bin: &Path, root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let _ = std::os::unix::fs::symlink(bin, home.join(".local/bin/mmuxd"));
        let sock = home.join("d.sock");
        let mut c = Command::new(bin);
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("MMUX") || k.starts_with("XDG_") || k.starts_with("CLAUDE") || k.starts_with("CODEX") {
                c.env_remove(k);
            }
        }
        let child = c
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .args(["daemon", "serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(home.join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "daemon {name} did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Daemon { home, sock, child }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_exec(p: &Path, body: &str) {
    std::fs::write(p, body).unwrap();
    std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

fn ctl_agents(h: &H) -> Value { h.core.ctl(json!({"cmd": "agents", "args": {"json": true}}))["result"].clone() }

fn state_of(h: &H, key: &str) -> String {
    let r = ctl_agents(h)["agents"].as_array().and_then(|a| a.iter().find(|r| r["key"] == key).cloned());
    r.map(|r| format!("{}/{}", r["state"].as_str().unwrap_or("?"), r["source"].as_str().unwrap_or("?"))).unwrap_or_else(|| "none".into())
}

fn wait_state(h: &H, key: &str, want: &str) {
    until(&format!("{key} {want}: {:#}", ctl_agents(h)), T, || state_of(h, key) == want);
}

fn new_pane(h: &H, host: &str, sh: &Path) -> String {
    let before: Vec<String> = h.core.with_state(|s| s.panes.keys().map(mmux_ffi::core::pane_key).collect());
    h.core.command(&format!("split right --host {host} --cmd {}", sh.display()));
    let mut key = String::new();
    until(&format!("pane on {host}"), T, || {
        let now: Vec<String> = h.core.with_state(|s| s.panes.keys().filter(|p| s.host_name(p.host_id) == host).map(mmux_ffi::core::pane_key).collect());
        match now.into_iter().find(|k| !before.contains(k)) {
            Some(k) => {
                key = k;
                true
            }
            None => false,
        }
    });
    key
}

/// Kill the `daemon bridge` processes of `sock` (the link breaks, the daemon lives).
fn break_link(sock: &Path) {
    let out = Command::new("pgrep").args(["-f", &format!("bridge --socket {}", sock.display())]).output().unwrap();
    let pids: Vec<i32> = String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|p| p.parse().ok()).collect();
    assert!(!pids.is_empty(), "no bridge for {}", sock.display());
    for p in pids {
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
}

fn connected(h: &H, host: &str) -> bool { h.core.with_state(|s| s.hosts.values().any(|x| x.name == host && x.state == ConnState::Connected)) }

#[test]
#[ignore = "needs MMUX_OLD_MMUX (an mmux built before agent tracking)"]
fn old_daemon_is_legacy_and_rows_survive_link_breaks() {
    let old_bin = PathBuf::from(std::env::var_os("MMUX_OLD_MMUX").expect("MMUX_OLD_MMUX")).canonicalize().unwrap();
    let bin = this_mmux();
    let dir = tempfile::Builder::new().prefix("mmc").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let mac = Daemon::start(&bin, &root, "mac");
    let atlas = Daemon::start(&bin, &root, "atlas");
    let old = Daemon::start(&old_bin, &root, "old");

    let app_home = root.join("app");
    std::fs::create_dir_all(&app_home).unwrap();
    for (k, v) in [("HOME", app_home.clone()), ("XDG_CONFIG_HOME", app_home.join(".config")), ("XDG_CACHE_HOME", app_home.join(".cache")), ("CLAUDE_CONFIG_DIR", app_home.join(".claude")), ("CODEX_HOME", app_home.join(".codex")), ("MMUX_SOCKET", mac.sock.clone()), ("MMUX_RELAY_CONFIG", root.join("relay.toml"))] {
        std::env::set_var(k, v);
    }
    std::env::remove_var("XDG_RUNTIME_DIR");
    for (k, v) in [("MMUX_MMUXD", "/usr/bin/false"), ("MMUX_LOGIN_ENV", "0"), ("MMUX_BOOTSTRAP", "never"), ("MMUX_HERDR_OFFLINE", "1")] {
        std::env::set_var(k, v);
    }
    let b = root.join("bin");
    std::fs::create_dir_all(&b).unwrap();
    for a in ["claude", "gemini"] {
        let src = std::fs::read_to_string(manifest().join("../mmuxd/tests/fixtures/agents/fake-agent.py")).unwrap();
        write_exec(&b.join(a), &src);
    }
    let r = root.display();
    let cl = root.join("claude.sh");
    write_exec(&cl, &format!("#!/bin/sh\nexec '{r}/bin/claude' --osc --script work:1,done\n"));
    // an old daemon names a pane's program by the OS process name of its foreground job (not the
    // pane's root): a native binary run from the shell. (Node/Python agents are `node`/`python3`
    // there: invisible to a legacy host without OSC.)
    std::fs::create_dir_all(root.join("nbin")).unwrap();
    // (a copied /bin/sleep is killed by macOS code signing: build a tiny native one)
    std::fs::write(root.join("nbin/g.c"), "#include <unistd.h>\nint main(void){sleep(600);return 0;}\n").unwrap();
    let cc = Command::new("cc").arg("-o").arg(root.join("nbin/gemini")).arg(root.join("nbin/g.c")).status().unwrap();
    assert!(cc.success(), "cc");
    let gm = root.join("gemini.sh");
    // `set -m`: the job gets its own group and the terminal, as in an interactive shell
    write_exec(&gm, &format!("#!/bin/sh\nset -m\n'{r}/nbin/gemini' 600; :\n"));

    let mut cfg = String::from("[agents.timing]\nappear_ms = 300\ngone_ms = 600\nscan_ms = 200\nquiet_ms = 1500\nmin_work_ms = 500\ncoalesce_ms = 100\n\n");
    for (name, d, b) in [("atlas", &atlas, &bin), ("old", &old, &old_bin)] {
        cfg += &format!(
            "[hosts.{name}]\nconnect = \"{name}\"\n[connectors.{name}]\nkind = \"command\"\nstream = \"exec '{b}' daemon bridge --socket '{s}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n\n",
            b = b.display(),
            s = d.sock.display(),
            home = d.home.display()
        );
    }
    std::fs::create_dir_all(root.join("cfg")).unwrap();
    std::fs::write(root.join("cfg/config.toml"), cfg).unwrap();
    std::env::set_var("MMUX_CONFIG", root.join("cfg/config.toml"));
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
    for host in ["atlas", "old"] {
        until(&format!("{host} connected"), T, || connected(&h, host));
    }
    h.core.dispatch(Intent::AppActive { active: true });

    let oc = new_pane(&h, "old", &cl);
    let og = new_pane(&h, "old", &gm);
    let ac = new_pane(&h, "atlas", &cl);
    wait_state(&h, &oc, "done/osc");
    wait_state(&h, &og, "idle/process");
    wait_state(&h, &ac, "done/osc");
    let a = ctl_agents(&h);
    assert_eq!(a["hosts"]["old"], "legacy", "{a:#}");
    assert_eq!(a["hosts"]["atlas"], "full", "{a:#}");
    let legacy = |k: &str| ctl_agents(&h)["agents"].as_array().unwrap().iter().find(|r| r["key"] == k).map(|r| r["legacy"].clone());
    assert_eq!(legacy(&oc), Some(json!(true)));

    // each link breaks (the daemon lives on): rows go, then come back with the same state
    for (host, d, keys) in [("old", &old, vec![(&oc, "done/osc"), (&og, "idle/process")]), ("atlas", &atlas, vec![(&ac, "done/osc")])] {
        break_link(&d.sock);
        until(&format!("{host} rows gone: {:#}", ctl_agents(&h)), T, || keys.iter().all(|(k, _)| state_of(&h, k) == "none"));
        until(&format!("{host} reconnected"), T, || connected(&h, host));
        for (k, want) in &keys {
            wait_state(&h, k, want);
        }
    }

    // nothing about agents went wrong for the old host
    let noise: Vec<Value> = h.core.recent_events().into_iter().filter(|e| e.to_string().contains("agent") && (e["type"] == "toast" || e["level"] == "warn")).collect();
    assert!(noise.is_empty(), "agents warnings: {noise:#?}");
    h.core.shutdown();
}
