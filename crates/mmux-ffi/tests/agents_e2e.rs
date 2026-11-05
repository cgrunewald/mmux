//! a17: agent tracking end to end, in-process through the mmux-ffi core over two real daemons
//! (harness/agents/CONTRACTS.md §3–§9; the shell twin is scripts/agents-demo.sh).
//!
//! ```text
//!  Core(Live) ── local host = `mmux daemon serve` "mac"    (own HOME, CODEX_HOME)
//!             └─ [hosts.atlas] = `mmux daemon serve` "atlas" (command connector `mmux daemon bridge`)
//!  config.toml [agents.timing] (fast) is pushed to both with agent.configure
//!
//!  atlas  gemini --script work:2,ask           no OSC, no hooks → Process, Screen working → blocked
//!  mac    claude --osc --script work:1,done    Osc working → done        (focused pane, app active)
//!  mac    codex --hook-cmd <Codex stand-in>    `mmux agents hooks install codex` → Hook working → done
//!  atlas  OSC 7501 idle while the screen still shows (y/n) → idle/osc, stays idle 2 quiet cycles
//!  then atlas's daemon dies → its rows go, mac's stay
//! ```
//!
//! Checked on the core: `ctl agents` rows, one `agent_alert` per unfocused blocked/done
//! transition and none for the focused pane, the dock badge, the pane chip's source,
//! herdr's `DataSnapshot.agents` = the rows, and `agents open` focusing the inspector.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::CoreMode;
use mmux_model::store::{ConnState, Intent};
use mmux_proto::agents::AgentSource;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(30);
const QUIET_MS: u64 = 1500;

fn manifest() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

/// `target/debug/mmux` (built once): the daemon (`daemon serve|bridge`) and the hooks' `agents report`.
fn mmux_bin(orig_home: &Option<std::ffi::OsString>) -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = manifest().join("../..");
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        if let Some(h) = orig_home {
            c.env("HOME", h);
        }
        let st = c.args(["build", "-q", "-p", "mmux-cli", "--bin", "mmux"]).current_dir(&root).status().expect("cargo build mmux");
        assert!(st.success(), "cargo build -p mmux-cli failed");
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        target.join("debug/mmux").canonicalize().unwrap()
    })
    .clone()
}

/// A real `mmux daemon serve` on a temp socket with its own HOME and CODEX_HOME.
struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
}

impl Daemon {
    fn start(bin: &Path, root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::create_dir_all(home.join("codex")).unwrap();
        std::os::unix::fs::symlink(bin, home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let mut c = Command::new(bin);
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k.starts_with("CLAUDE") || k.starts_with("CODEX") || k == "TERM_PROGRAM" {
                c.env_remove(k);
            }
        }
        let child = c
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("CODEX_HOME", home.join("codex"))
            .env("CLAUDE_CONFIG_DIR", home.join("claude"))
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

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) { self.stop(); }
}

fn write_exec(p: &Path, body: &str) {
    std::fs::write(p, body).unwrap();
    std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// What Codex does at a step (public docs: developers.openai.com/codex hooks + `notify`): every
/// `[[hooks.<Event>]]` command from $CODEX_HOME/config.toml with the event JSON on stdin; at a
/// turn's end the `notify` argv with the JSON as its last argument. (Same as agents-demo.sh.)
const CODEX_HOOKS: &str = r#"#!/bin/sh
''''exec python3 -I "$0" "$@" #'''
import json, os, re, subprocess, sys
ev = {"working": "UserPromptSubmit", "blocked": "PermissionRequest", "done": "Stop", "idle": "SessionStart"}[sys.argv[1]]
hooks, notify, sect = {}, None, ""
for line in open(os.path.join(os.environ["CODEX_HOME"], "config.toml")):
    m = re.match(r"\s*\[\[hooks\.(\w+)(\.hooks)?\]\]", line)
    if m:
        sect = m.group(1)
        continue
    m = re.match(r"\s*(command|notify)\s*=\s*(.+)$", line)
    if m and m.group(1) == "notify":
        notify = json.loads(m.group(2))
    elif m:
        hooks.setdefault(sect, []).append(json.loads(m.group(2)))
payload = {"hook_event_name": ev, "session_id": "e2e", "cwd": os.getcwd()}
for cmd in hooks.get(ev, []):
    subprocess.run(cmd, shell=True, input=json.dumps(payload).encode(), check=False)
if ev == "Stop" and notify:
    subprocess.run(notify + [json.dumps({"type": "agent-turn-complete", "turn-id": "1"})], check=False)
"#;

fn ctl_agents(h: &H) -> Value { h.core.ctl(json!({"cmd": "agents", "args": {"json": true}}))["result"].clone() }

/// The `ctl agents` row of pane `key`.
fn row(h: &H, key: &str) -> Option<Value> {
    ctl_agents(h)["agents"].as_array()?.iter().find(|r| r["key"] == key).cloned()
}

fn state_of(h: &H, key: &str) -> String {
    row(h, key).map(|r| format!("{}/{}", r["state"].as_str().unwrap_or("?"), r["source"].as_str().unwrap_or("?"))).unwrap_or_else(|| "none".into())
}

fn wait_state(h: &H, key: &str, want: &str) {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if state_of(h, key) == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{key} never reached {want}; ctl agents: {:#}", ctl_agents(h));
}

/// `split right --host <host> --cmd <sh>`: the new pane's key.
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

fn alerts(h: &H) -> Vec<Value> { ctl_agents(h)["alerts"].as_array().cloned().unwrap_or_default() }

#[test]
fn fake_agents_on_two_daemons_reach_the_core() {
    let t0 = Instant::now();
    let lap = |what: &str| eprintln!("agents_e2e: {what} at {:.1}s", t0.elapsed().as_secs_f64());
    let orig_home = std::env::var_os("HOME");
    let bin = mmux_bin(&orig_home);
    lap("mmux built");
    let dir = tempfile::Builder::new().prefix("mma17").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let mac = Daemon::start(&bin, &root, "mac");
    let mut atlas = Daemon::start(&bin, &root, "atlas");

    // the app process: temp HOME / caches / agent config dirs, nothing real
    let app_home = root.join("app");
    std::fs::create_dir_all(&app_home).unwrap();
    std::env::set_var("HOME", &app_home);
    std::env::set_var("XDG_CONFIG_HOME", app_home.join(".config"));
    std::env::set_var("XDG_CACHE_HOME", app_home.join(".cache"));
    std::env::set_var("CLAUDE_CONFIG_DIR", app_home.join(".claude"));
    std::env::set_var("CODEX_HOME", app_home.join(".codex"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    std::env::set_var("MMUX_HERDR_OFFLINE", "1");

    // fake agents, each waiting for its go file so focus is settled before they start
    let b = root.join("bin");
    std::fs::create_dir_all(&b).unwrap();
    for a in ["claude", "codex", "gemini"] {
        std::fs::copy(manifest().join("../mmuxd/tests/fixtures/agents/fake-agent.py"), b.join(a)).unwrap();
        write_exec(&b.join(a), &std::fs::read_to_string(b.join(a)).unwrap());
    }
    write_exec(&b.join("codex-hooks"), CODEX_HOOKS);
    let r = root.display();
    let wait = |n: &str| format!("while [ ! -e '{r}/go-{n}' ]; do sleep 0.05; done; ");
    let gem = root.join("gemini.sh");
    // atlas: gemini in front; a background helper writes OSC 7501 idle to the pane once go-idle exists
    write_exec(&gem, &format!("#!/bin/sh\n(while [ ! -e '{r}/go-idle' ]; do sleep 0.05; done; printf '\\033]7501;state=idle:app=gemini\\007') &\n{}exec '{r}/bin/gemini' --script work:2,ask\n", wait("gemini")));
    let cl = root.join("claude.sh");
    write_exec(&cl, &format!("#!/bin/sh\n{}exec '{r}/bin/claude' --osc --script work:1,done\n", wait("claude")));
    let cx = root.join("codex.sh");
    write_exec(&cx, &format!("#!/bin/sh\n{}exec '{r}/bin/codex' --hook-cmd '{r}/bin/codex-hooks' --script work:1,done\n", wait("codex")));

    // `mmux agents hooks install codex` into mac's CODEX_HOME (what the user runs on that machine)
    let o = Command::new(&bin).args(["agents", "hooks", "install", "codex"]).env("HOME", &mac.home).env("CODEX_HOME", mac.home.join("codex")).output().unwrap();
    assert!(o.status.success(), "hooks install: {}", String::from_utf8_lossy(&o.stderr));
    let ccfg = std::fs::read_to_string(mac.home.join("codex/config.toml")).unwrap();
    assert!(ccfg.contains(&format!("{} agents report --from codex", bin.display())), "{ccfg}");

    // atlas's link: `mmux daemon bridge` (which would restart a dead daemon) until `atlas-down` exists
    let link = root.join("atlas-link.sh");
    write_exec(&link, &format!("#!/bin/sh\n[ -e '{r}/atlas-down' ] && exit 1\nexec '{}' daemon bridge --socket '{}'\n", bin.display(), atlas.sock.display()));
    let cfg_dir = root.join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.atlas]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec sh '{link}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n\n\
             [agents.alerts]\nheuristic_confirm_ms = 500\n\n\
             [agents.timing]\nappear_ms = 300\ngone_ms = 600\nscan_ms = 200\nactive_window_ms = 1000\nquiet_ms = {QUIET_MS}\nmin_work_ms = 500\ncoalesce_ms = 100\n",
            link = link.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
    let local = mmux_ffi::hosts::local_name();
    for host in [local.as_str(), "atlas"] {
        until(&format!("{host} connected"), T, || h.core.with_state(|s| s.hosts.values().any(|x| x.name == host && x.state == ConnState::Connected)));
    }

    lap("connected");
    // panes: gemini on atlas, codex + claude on mac; claude (last split) is focused, mmux active
    let g = new_pane(&h, "atlas", &gem);
    let x = new_pane(&h, &local, &cx);
    let c = new_pane(&h, &local, &cl);
    h.core.dispatch(Intent::AppActive { active: true });
    until("claude pane focused", T, || h.core.with_state(|s| s.focused_pane().map(|p| mmux_ffi::core::pane_key(&p))) == Some(c.clone()));
    for n in ["gemini", "codex", "claude"] {
        std::fs::write(root.join(format!("go-{n}")), "").unwrap();
    }

    lap("panes up");
    // 1. atlas: screen only → blocked (source screen)
    wait_state(&h, &g, "blocked/screen");
    // 2. mac: OSC → done; 3. mac: hooks → done ("turn complete")
    wait_state(&h, &c, "done/osc");
    wait_state(&h, &x, "done/hook");
    assert_eq!(row(&h, &x).unwrap()["detail"], "turn complete");
    assert_eq!(row(&h, &g).unwrap()["host"], "atlas");

    lap("1-3 states");
    // alerts: atlas blocked (after heuristic_confirm_ms) + codex done; none for the focused claude
    until("two alerts", T, || alerts(&h).len() >= 2);
    std::thread::sleep(Duration::from_millis(1500)); // nothing more may come
    let al = alerts(&h);
    let keys: BTreeMap<String, String> = al.iter().map(|a| (a["key"].as_str().unwrap_or_default().to_string(), a["title"].as_str().unwrap_or_default().to_string())).collect();
    assert_eq!(al.len(), 2, "one alert per unfocused blocked/done transition: {al:#?}");
    assert_eq!(keys.get(&g).map(String::as_str), Some("Gemini CLI needs you"), "{al:#?}");
    assert_eq!(keys.get(&x).map(String::as_str), Some("Codex finished"), "{al:#?}");
    assert!(!keys.contains_key(&c), "no alert for the focused pane: {al:#?}");
    assert_eq!(h.core.recent_events().iter().filter(|e| e["type"] == "agent_alert").count(), 2);

    lap("alerts");
    // dock badge (needs) = 1 blocked; status; the pane chips carry their source (heuristic = screen)
    let a = ctl_agents(&h);
    assert_eq!(a["badge"], "1", "{a:#}");
    assert_eq!(a["agents"].as_array().unwrap().len(), 3, "{a:#}");
    assert!(a["status"].as_str().unwrap().contains("◆ 1 needs you"), "{a:#}");
    let chip = |k: &str| h.core.with_state(|s| s.panes.keys().find(|p| mmux_ffi::core::pane_key(p) == k).and_then(|p| s.agents.pane_badge(*p)).and_then(|b| b.source));
    assert_eq!(chip(&g), Some(AgentSource::Screen));
    assert_eq!(chip(&x), Some(AgentSource::Hook));

    // herdr's agent API reads the same rows
    let snap = h.core.with_state(|s| {
        let mut tabs = mmux_ffi::herdr::TabNums::default();
        tabs.see(s);
        let programs = mmux_herdr::Home::new(manifest().join("../mmux-herdr/tests/fixtures/px-home")).load_programs().unwrap().value;
        mmux_ffi::herdr::build_snapshot(s, &HashMap::new(), &programs, &tabs, 1, 0).0
    });
    let herdr: BTreeMap<String, (String, String)> = snap.agents.iter().map(|v| (v["pane"].as_str().unwrap().to_string(), (v["status"].as_str().unwrap_or("?").to_string(), v["app"].as_str().unwrap_or("?").to_string()))).collect();
    let rows: BTreeMap<String, (String, String)> = a["agents"].as_array().unwrap().iter().map(|v| (v["key"].as_str().unwrap().to_string(), (v["state"].as_str().unwrap().to_string(), v["app"].as_str().unwrap().to_string()))).collect();
    assert_eq!(herdr, rows, "herdr DataSnapshot.agents = ctl agents rows");

    // `agents open` gives the Agents tab keyboard focus (↑/↓/Enter)
    h.core.command("agents open");
    until("inspector focus", T, || h.core.with_state(|s| s.focus.name()) == "inspector:agents");

    lap("herdr + inspector");
    // 4. precedence: OSC idle while the screen still shows (y/n): idle/osc through 2 more quiet cycles
    assert!(h.core.pane_text(&g, 50).unwrap_or_default().contains("(y/n)"));
    std::fs::write(root.join("go-idle"), "").unwrap();
    wait_state(&h, &g, "idle/osc");
    std::thread::sleep(Duration::from_millis(2 * QUIET_MS + 1000));
    assert_eq!(state_of(&h, &g), "idle/osc", "a lower tier overrode OSC");
    assert!(h.core.pane_text(&g, 50).unwrap_or_default().contains("(y/n)"), "the screen still asks");
    until("badge cleared", T, || ctl_agents(&h)["badge"].is_null());
    assert_eq!(alerts(&h).len(), 2, "idle never alerts");

    lap("step 4");
    // atlas goes away: its rows go, mac's stay
    std::fs::write(root.join("atlas-down"), "").unwrap();
    atlas.stop();
    let end = Instant::now() + T;
    while row(&h, &g).is_some() {
        let hosts = h.core.with_state(|s| s.hosts.values().map(|x| format!("{}={:?}", x.name, x.state)).collect::<Vec<_>>());
        assert!(Instant::now() < end, "atlas rows still there after its daemon died; hosts {hosts:?}; {:#}", ctl_agents(&h));
        std::thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<String> = ctl_agents(&h)["agents"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap().to_string()).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.contains(&c) && left.contains(&x), "{left:?}");
    lap("atlas rows gone");
    h.core.shutdown();
    drop(mac);
}
