//! `mmux logs` (docs/logging.md) as the built binary, local machine: reading across
//! components and rotated files, filters, follow, path, bundle, and changing a running
//! daemon's level. Every run gets a temp HOME / XDG dirs: the real home is never read or written.
//!
//! ```text
//!  temp home: .local/state/mmux/logs/{mmuxd,cli,app}.jsonl[.N]  (fixture records)
//!  mmux logs [--json] [--level|--grep|--target|--since|-n]  ─► merged, filtered
//!  mmux logs -f app  ◄─ appended lines + a rotation             (nothing lost, nothing twice)
//!  mmux logs bundle -o b.tar.gz ─► tar -tzf / -xzf               (logs, version, redacted config)
//!  mmux daemon serve (temp HOME) ◄─ mmux logs level … --daemon   (the reload shows in mmuxd.jsonl)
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

const T: Duration = Duration::from_secs(15);

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home { Home { dir: tempfile::Builder::new().prefix("mlg").tempdir_in("/tmp").unwrap() } }
    fn p(&self) -> &Path { self.dir.path() }
    fn logs(&self) -> PathBuf { self.p().join("state/mmux/logs") }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(mmux_bin());
        c.args(args).current_dir(self.p());
        for (k, _) in std::env::vars() {
            if k.starts_with("MMUX") || k.starts_with("XDG_") || k.starts_with("HERDR") || k == "NO_COLOR" {
                c.env_remove(k);
            }
        }
        let p = self.p();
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
        c
    }
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.cmd(args).stdin(Stdio::null()).output().unwrap();
        let r = (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
        eprintln!("$ mmux {}\n-> {}\n{}{}", args.join(" "), r.0, r.1, r.2);
        r
    }
    fn write(&self, name: &str, recs: &[Value]) {
        std::fs::create_dir_all(self.logs()).unwrap();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.logs().join(name)).unwrap();
        for r in recs {
            writeln!(f, "{r}").unwrap();
        }
    }
}

fn rec(ms: u64, comp: &str, level: &str, target: &str, msg: &str) -> Value {
    json!({"ts": mmux_log::time::rfc3339_ms(ms), "level": level, "component": comp, "target": target, "msg": msg, "pid": 7, "node": "here", "version": "0.2.0"})
}

const BASE: u64 = 1_765_298_641_000;

fn msgs(out: &str) -> Vec<String> { out.lines().map(|l| serde_json::from_str::<Value>(l).unwrap_or_else(|e| panic!("{l:?}: {e}"))["msg"].as_str().unwrap().to_owned()).collect() }

fn fixture(h: &Home) {
    // mmuxd: a rotated file (older) and the live one
    h.write("mmuxd.jsonl.1", &[rec(BASE, "mmuxd", "info", "mmuxd::cli", "listening"), rec(BASE + 10, "mmuxd", "debug", "mmuxd::bus", "routed ping")]);
    h.write("mmuxd.jsonl", &[rec(BASE + 30, "mmuxd", "warn", "mmuxd::apps::jobs", "job nightly late"), rec(BASE + 50, "mmuxd", "error", "mmuxd::apps", "crash loop echo/server")]);
    h.write("cli.jsonl", &[rec(BASE + 20, "cli", "warn", "mmux_cli", "forge unreachable")]);
    h.write("app.jsonl", &[rec(BASE + 40, "app", "error", "swift", "core failed to start")]);
}

#[test]
fn reads_merged_filtered_and_bounded() {
    let h = Home::new();
    fixture(&h);
    let (c, out, _) = h.run(&["logs", "--json"]);
    assert_eq!(c, 0);
    assert_eq!(msgs(&out), ["listening", "routed ping", "forge unreachable", "job nightly late", "core failed to start", "crash loop echo/server"], "every component, rotated first, merged by ts");
    let (_, out, _) = h.run(&["logs", "--json", "--level", "error"]);
    assert_eq!(msgs(&out), ["core failed to start", "crash loop echo/server"]);
    let (_, out, _) = h.run(&["logs", "mmuxd", "--json", "--target", "mmuxd::apps"]);
    assert_eq!(msgs(&out), ["job nightly late", "crash loop echo/server"]);
    let (_, out, _) = h.run(&["logs", "--json", "--grep", "echo|forge"]);
    assert_eq!(msgs(&out), ["forge unreachable", "crash loop echo/server"]);
    let (_, out, _) = h.run(&["logs", "--json", "-n", "2"]);
    assert_eq!(msgs(&out), ["core failed to start", "crash loop echo/server"]);
    let since = mmux_log::time::rfc3339_ms(BASE + 30);
    let until = mmux_log::time::rfc3339_ms(BASE + 50);
    let (_, out, _) = h.run(&["logs", "--json", "--since", &since, "--until", &until]);
    assert_eq!(msgs(&out), ["job nightly late", "core failed to start"]);
    // pretty: one line each, no colour off a terminal
    let (_, out, _) = h.run(&["logs", "cli"]);
    assert!(out.contains(" WARN cli   mmux_cli: forge unreachable"), "{out}");
    assert!(!out.contains('\x1b'), "{out:?}");
    let (_, out, _) = h.run(&["logs", "cli", "--color"]);
    assert!(out.contains("\x1b[33m"), "{out:?}");
    // usage errors
    assert_eq!(h.run(&["logs", "nope"]).0, 2);
    assert_eq!(h.run(&["logs", "--since", "whenever"]).0, 2);
    assert_eq!(h.run(&["logs", "--grep", "("]).0, 2);
    let (c, out, _) = h.run(&["logs", "path"]);
    assert_eq!(c, 0);
    assert!(out.starts_with(&format!("{}\n", h.logs().display())), "{out}");
    assert!(out.contains("mmuxd") && out.contains("2 files"), "{out}");
}

/// Lines of a child's stdout, on a channel.
fn lines(child: &mut Child) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines() {
            let Ok(l) = l else { return };
            if tx.send(l).is_err() {
                return;
            }
        }
    });
    rx
}

fn take(rx: &mpsc::Receiver<String>, n: usize) -> Vec<String> {
    let deadline = Instant::now() + T;
    let mut v = Vec::new();
    while v.len() < n {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(l) => v.push(serde_json::from_str::<Value>(&l).unwrap()["msg"].as_str().unwrap().to_owned()),
            Err(_) => panic!("got {v:?}, wanted {n}"),
        }
    }
    v
}

#[test]
fn follow_sees_appends_and_rotation() {
    let h = Home::new();
    h.write("app.jsonl", &[rec(BASE, "app", "info", "swift", "launch")]);
    let mut child = h.cmd(&["logs", "app", "-f", "--json"]).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn().unwrap();
    let rx = lines(&mut child);
    assert_eq!(take(&rx, 1), ["launch"]);
    h.write("app.jsonl", &[rec(BASE + 1, "app", "info", "swift", "a1"), rec(BASE + 2, "app", "warn", "swift", "a2")]);
    assert_eq!(take(&rx, 2), ["a1", "a2"]);
    // a write lands in the old file just before it rotates; then the new file gets lines
    h.write("app.jsonl", &[rec(BASE + 3, "app", "info", "swift", "last-in-old")]);
    std::fs::rename(h.logs().join("app.jsonl"), h.logs().join("app.jsonl.1")).unwrap();
    h.write("app.jsonl", &[rec(BASE + 4, "app", "info", "swift", "first-in-new")]);
    let got = take(&rx, 2);
    assert_eq!(got, ["last-in-old", "first-in-new"]);
    assert!(rx.recv_timeout(Duration::from_millis(700)).is_err(), "nothing twice");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn bundle_holds_logs_and_redacted_config() {
    let h = Home::new();
    fixture(&h);
    std::fs::write(h.p().join("config.toml"), "[hosts.forge]\nconnect = \"forge\"\npassword = \"hunter22\"\n").unwrap();
    let out = h.p().join("out/b.tar.gz");
    let (c, stdout, _) = h.run(&["logs", "bundle", "-o", out.to_str().unwrap()]);
    assert_eq!(c, 0);
    assert!(stdout.contains("b.tar.gz"), "{stdout}");
    let list = Command::new("tar").arg("-tzf").arg(&out).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    for want in ["logs/mmuxd.jsonl", "logs/mmuxd.jsonl.1", "logs/app.jsonl", "version.txt", "net-status.json", "hosts.txt", "config.toml", "os.txt"] {
        assert!(list.lines().any(|l| l.ends_with(want)), "{want} missing:\n{list}");
    }
    let x = h.p().join("x");
    std::fs::create_dir_all(&x).unwrap();
    assert!(Command::new("tar").arg("-xzf").arg(&out).arg("-C").arg(&x).status().unwrap().success());
    let top = std::fs::read_dir(&x).unwrap().next().unwrap().unwrap().path();
    let cfg = std::fs::read_to_string(top.join("config.toml")).unwrap();
    assert!(!cfg.contains("hunter22") && cfg.contains("connect = \"forge\""), "{cfg}");
    assert!(std::fs::read_to_string(top.join("version.txt")).unwrap().contains(env!("CARGO_PKG_VERSION")));
    assert_eq!(std::fs::metadata(&out).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap(), 0o600);
}

/// A real `mmux daemon serve` under the temp home.
struct Daemon {
    child: Child,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

fn start_daemon(h: &Home) -> Daemon {
    let sock = h.p().join("run/d.sock");
    let mut c = h.cmd(&["daemon", "serve", "--socket", sock.to_str().unwrap()]);
    let child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(h.p().join("mmuxd.stderr")).unwrap()).spawn().unwrap();
    let t = Instant::now();
    while std::os::unix::net::UnixStream::connect(&sock).is_err() {
        assert!(t.elapsed() < T, "mmuxd did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    Daemon { child, sock }
}

fn daemon_records(h: &Home) -> Vec<Value> { std::fs::read_to_string(h.logs().join("mmuxd.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect() }

#[test]
fn level_changes_a_running_daemon_without_restart() {
    let h = Home::new();
    let d = start_daemon(&h);
    let sock = d.sock.to_str().unwrap().to_owned();
    // the daemon writes its JSON log (no ANSI) beside the stderr it always had
    let t = Instant::now();
    while !daemon_records(&h).iter().any(|r| r["msg"].as_str().is_some_and(|m| m.contains("listening"))) {
        assert!(t.elapsed() < T, "no `listening` record in mmuxd.jsonl");
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = daemon_records(&h);
    assert_eq!(r[0]["component"], "mmuxd");
    assert!(!std::fs::read_to_string(h.logs().join("mmuxd.jsonl")).unwrap().contains('\x1b'));
    let run = |args: &[&str]| {
        let o = h.cmd(args).env("MMUX_SOCKET", &sock).stdin(Stdio::null()).output().unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (c, out, err) = run(&["logs", "level", "--daemon"]);
    assert_eq!((c, out.trim()), (0, "mmuxd: info"), "{err}");
    // warn hides the reload's own info record; the per-target filter then shows it
    let (c, out, err) = run(&["logs", "level", "warn", "--daemon"]);
    assert_eq!((c, out.trim()), (0, "mmuxd: info -> warn"), "{err}");
    let (c, out, _) = run(&["logs", "level", "warn,mmux_log=info", "--daemon"]);
    assert_eq!((c, out.trim()), (0, "mmuxd: warn -> warn,mmux_log=info"));
    let (c, _, err) = run(&["logs", "level", "not [ a filter", "--daemon"]);
    assert_eq!(c, 1, "{err}");
    let changes: Vec<String> = daemon_records(&h).iter().filter(|r| r["msg"] == "log filter changed").map(|r| r["filter"].as_str().unwrap().to_owned()).collect();
    assert_eq!(changes, ["warn,mmux_log=info"], "only the change made under a filter that lets it through");
    // no app is running: --app alone is an error, the default (both) is not
    assert_eq!(run(&["logs", "level", "--app"]).0, 1);
    assert_eq!(run(&["logs", "level"]).0, 0);
    drop(d);
}
