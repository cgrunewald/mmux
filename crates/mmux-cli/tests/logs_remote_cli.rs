//! `mmux logs --node | --all-nodes` (docs/logging.md §8) as the built binary: two real
//! daemons (forge, atlas) reached as config.toml hosts, each with its own HOME and log files;
//! the CLI under a temp HOME of its own. Nothing touches the real home.
//!
//! ```text
//!  CLI home: config.toml [hosts.forge|atlas] ─ command connector ─ mmux daemon bridge --socket <their socket>
//!                        [hosts.nowhere]      ─ a connector that fails
//!  mmux logs app --node forge            ─► logs.read on forge: forge's records only
//!  mmux logs app --all-nodes             ─► forge + atlas + this machine, merged by time, [node] first
//!  mmux logs app --node forge -f         ◄─ a record appended on forge
//!  mmux logs level debug --node forge    ─► forge's daemon only (atlas keeps info)
//!  mmux logs bundle --node forge -o F    ─► forge's bundle, fetched in chunks
//!  mmux logs --node nowhere              ─► an error naming it, exit != 0
//! ```

mod support;

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use support::mmux_bin;

const T: Duration = Duration::from_secs(20);
const BASE: u64 = 1_765_298_641_000;

fn tmp(p: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(p).tempdir_in("/tmp").unwrap() }

fn scrub(c: &mut Command) {
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" || k == "NO_COLOR" {
            c.env_remove(k);
        }
    }
}

fn rec(ms: u64, node: &str, msg: &str) -> Value { json!({"ts": mmux_log::time::rfc3339_ms(ms), "level": "info", "component": "app", "target": "swift", "msg": msg, "pid": 1, "node": node, "version": "0.2.0"}) }

fn append(logs: &Path, recs: &[Value]) {
    std::fs::create_dir_all(logs).unwrap();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(logs.join("app.jsonl")).unwrap();
    for r in recs {
        writeln!(f, "{r}").unwrap();
    }
}

/// A real `mmux daemon serve` with HOME = its temp dir.
struct Daemon {
    dir: tempfile::TempDir,
    child: Child,
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tmp("mlr");
        let sock = dir.path().join("d.sock");
        std::fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmux_bin(), dir.path().join(".local/bin/mmuxd")).unwrap();
        let mut cmd = Command::new(mmux_bin());
        scrub(&mut cmd);
        let child = cmd
            .args(["daemon", "serve", "--socket"])
            .arg(&sock)
            .env("HOME", dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("mmuxd.stderr")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < T, "mmuxd did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Daemon { dir, child }
    }
    fn sock(&self) -> PathBuf { self.dir.path().join("d.sock") }
    fn logs(&self) -> PathBuf { self.dir.path().join(".local/state/mmux/logs") }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

struct Net {
    home: tempfile::TempDir,
    forge: Daemon,
    atlas: Daemon,
}

impl Net {
    fn start() -> Net {
        let (home, forge, atlas) = (tmp("mlc"), Daemon::start(), Daemon::start());
        let bin = mmux_bin();
        let host = |n: &str, d: &Daemon| format!("[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n", bin.display(), d.sock().display(), d.dir.path().display());
        let cfg = format!("{}{}[hosts.nowhere]\nconnect = \"nowhere\"\n[connectors.nowhere]\nkind = \"command\"\nstream = \"false\"\nexec = \"false\"\n", host("forge", &forge), host("atlas", &atlas));
        std::fs::write(home.path().join("config.toml"), cfg).unwrap();
        Net { home, forge, atlas }
    }
    fn local_logs(&self) -> PathBuf { self.home.path().join("state/mmux/logs") }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(mmux_bin());
        scrub(&mut c);
        let p = self.home.path();
        c.args(args).current_dir(p);
        for (k, v) in [
            ("HOME", p.to_path_buf()),
            ("XDG_CONFIG_HOME", p.join("cfg")),
            ("XDG_DATA_HOME", p.join("data")),
            ("XDG_STATE_HOME", p.join("state")),
            ("XDG_RUNTIME_DIR", p.join("run")),
            ("MMUX_CONFIG", p.join("config.toml")),
            ("MMUX_CTL", p.join("no-app.sock")),
            ("MMUX_SOCKET", p.join("no-daemon.sock")),
        ] {
            c.env(k, v);
        }
        c.env("MMUX_BOOTSTRAP", "never");
        c
    }
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.cmd(args).stdin(Stdio::null()).output().unwrap();
        let r = (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
        eprintln!("$ mmux {}\n-> {}\n{}{}", args.join(" "), r.0, r.1, r.2);
        r
    }
}

fn msgs(out: &str) -> Vec<String> { out.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["msg"].as_str().unwrap().to_owned()).collect() }

#[test]
fn read_one_node_all_nodes_and_follow() {
    let n = Net::start();
    append(&n.forge.logs(), &[rec(BASE, "forge", "forge-1"), rec(BASE + 30, "forge", "forge-2")]);
    append(&n.atlas.logs(), &[rec(BASE + 10, "atlas", "atlas-1")]);
    append(&n.local_logs(), &[rec(BASE + 20, "mac", "local-1")]);

    let (c, out, _) = n.run(&["logs", "app", "--node", "forge", "--json"]);
    assert_eq!(c, 0);
    assert_eq!(msgs(&out), ["forge-1", "forge-2"]);
    let (c, out, _) = n.run(&["logs", "app", "--node", "forge,atlas", "--json"]);
    assert_eq!(c, 0);
    assert_eq!(msgs(&out), ["forge-1", "atlas-1", "forge-2"], "merged by ts");

    // --all-nodes: every config.toml host and this machine; nowhere is reported, the rest printed
    let (c, out, err) = n.run(&["logs", "app", "--all-nodes", "--no-color"]);
    assert_ne!(c, 0, "a machine was unreachable: {err}");
    assert!(err.contains("nowhere"), "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "{out}");
    for (l, (node, m)) in lines.iter().zip([("forge", "forge-1"), ("atlas", "atlas-1"), ("local", "local-1"), ("forge", "forge-2")]) {
        assert!(l.starts_with(&format!("[{node}] ")) && l.ends_with(m), "{l}");
    }

    // follow forge: a record appended there shows up
    let mut child = n.cmd(&["logs", "app", "--node", "forge", "-f", "--json"]).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn().unwrap();
    let (tx, rx) = mpsc::channel();
    let so = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(so).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let mut got = Vec::new();
    let deadline = Instant::now() + T;
    while got.len() < 2 {
        got.push(serde_json::from_str::<Value>(&rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("initial lines")).unwrap()["msg"].as_str().unwrap().to_owned());
    }
    append(&n.forge.logs(), &[rec(BASE + 40, "forge", "forge-3")]);
    let l = rx.recv_timeout(T).expect("followed line");
    assert_eq!(serde_json::from_str::<Value>(&l).unwrap()["msg"], "forge-3");
    let _ = child.kill();
    let _ = child.wait();

    // unreachable alone: an error naming it
    let (c, _, err) = n.run(&["logs", "--node", "nowhere"]);
    assert!(c != 0 && err.contains("nowhere"), "{err}");
}

#[test]
fn level_and_bundle_on_another_machine() {
    let n = Net::start();
    append(&n.forge.logs(), &[rec(BASE, "forge", "forge-1")]);
    let (c, out, err) = n.run(&["logs", "level", "debug", "--node", "forge"]);
    assert_eq!((c, out.trim()), (0, "forge: info -> debug"), "{err}");
    let (c, out, _) = n.run(&["logs", "level", "--node", "forge,atlas"]);
    assert_eq!(c, 0);
    assert_eq!(out.lines().collect::<Vec<_>>(), ["forge: debug", "atlas: info"], "only forge changed");
    let (c, _, _) = n.run(&["logs", "level", "no [ filter", "--node", "forge"]);
    assert_ne!(c, 0);

    let out = n.home.path().join("b/forge.tar.gz");
    let (c, so, err) = n.run(&["logs", "bundle", "--node", "forge", "-o", out.to_str().unwrap()]);
    assert_eq!(c, 0, "{err}");
    assert!(so.contains("from forge"), "{so}");
    let list = Command::new("tar").arg("-tzf").arg(&out).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    assert!(list.contains("logs/app.jsonl") && list.contains("version.txt") && list.contains("net-status.json"), "{list}");
    assert!(list.lines().all(|l| l.starts_with("mmux-logs-")), "{list}");
    assert_eq!(n.run(&["logs", "bundle", "--node", "forge,atlas"]).0, 2, "one node per bundle");
    // the daemon removed its copy after the fetch
    let left: Vec<_> = std::fs::read_dir(n.forge.dir.path().join(".local/state/mmux/bundles")).map(|d| d.flatten().collect()).unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
}
