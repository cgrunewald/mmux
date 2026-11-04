//! Bead 13 (13-headless): `mmux relay | bridge | push` on the Mac, run as the
//! built `mmux` binary. Every run gets a temp HOME, XDG_CONFIG_HOME and
//! `MMUX_RELAY_CONFIG`; nothing touches the real `~/.config/mmux`.
//!
//! ```text
//!   edits:  mmux relay allow/deny/list/check · bridge add/rm/list · push [rm]  ──► temp relay.toml
//!
//!   run:    mmux daemon serve ×3 (alpha, beta, local) on /tmp sockets
//!           config.toml: [hosts.alpha|beta] command connector = `mmux daemon bridge --socket …`
//!           mmux relay run --json ──► JSON lines (node_attached, denied, config_loaded, routed)
//!           mmux signal deploy.done --to beta  (MMUXD_SOCKET = alpha)
//!           mmux listen 'deploy.**' --once --json (MMUXD_SOCKET = beta)
//! ```

mod support;

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use support::mmux_bin;

const T: Duration = Duration::from_secs(20);

/// A temp home: HOME, XDG_CONFIG_HOME and MMUX_RELAY_CONFIG all point inside it.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home { Home { dir: tempfile::Builder::new().prefix("mr").tempdir_in("/tmp").unwrap() } }
    fn p(&self) -> &Path { self.dir.path() }
    fn relay_toml(&self) -> PathBuf { self.p().join("cfg/mmux/relay.toml") }
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.p().display().to_string()),
            ("XDG_CONFIG_HOME", self.p().join("cfg").display().to_string()),
            ("MMUX_RELAY_CONFIG", self.relay_toml().display().to_string()),
            ("MMUX_CONFIG", self.p().join("config.toml").display().to_string()),
            ("MMUX_BOOTSTRAP", "never".into()),
        ]
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(mmux_bin());
        c.args(args).stdin(Stdio::null()).env_remove("XDG_RUNTIME_DIR").env_remove("XDG_STATE_HOME").env_remove("MMUXD_SOCKET").env_remove("MMUX_SOCKET");
        for (k, v) in self.env() {
            c.env(k, v);
        }
        c
    }
    /// (exit code, stdout, stderr)
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.cmd(args).output().unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }
    fn text(&self) -> String { std::fs::read_to_string(self.relay_toml()).unwrap_or_default() }
}

#[test]
fn rules_bridges_and_push_edit_relay_toml() {
    let h = Home::new();
    let rule = "alpha -> beta topic:deploy.**";

    // allow: added once, then idempotent
    let (c, out, err) = h.run(&["relay", "allow", rule]);
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.starts_with("allowed alpha -> beta topic:deploy.**"), "{out}");
    let (c, out, _) = h.run(&["relay", "allow", "alpha  ->  beta   topic:deploy.**"]);
    assert_eq!((c, out.trim()), (0, "already allowed: alpha  ->  beta   topic:deploy.**"));
    assert_eq!(h.text().matches("deploy.**").count(), 1, "{}", h.text());

    // bad rules: exit 2, file byte-identical
    let before = h.text();
    for bad in ["alpha => beta topic:x", "alpha -> beta topic:BAD!", "alpha -> beta port:0", ""] {
        let (c, _, err) = h.run(&["relay", "allow", bad]);
        assert_eq!(c, 2, "{bad:?}: {err}");
        assert!(err.contains("bad rule"), "{err}");
    }
    assert_eq!(h.text(), before);

    // list
    let (c, out, _) = h.run(&["relay", "list"]);
    assert_eq!(c, 0);
    assert!(out.contains(&format!("allow:\n  {rule}\n")), "{out}");

    // check: allowed / denied with the exact hint / ports / mac alias / bad input
    let (c, out, _) = h.run(&["relay", "check", "alpha", "beta", "deploy.done"]);
    assert_eq!((c, out.trim()), (0, "allowed: alpha -> beta topic:deploy.done"));
    let (c, out, _) = h.run(&["relay", "check", "beta", "alpha", "topic:deploy.done"]);
    assert_eq!(c, 3, "{out}");
    assert!(out.contains("denied: beta -> alpha topic:deploy.done") && out.contains("mmux relay allow 'beta -> alpha topic:deploy.done'"), "{out}");
    let (c, out, _) = h.run(&["relay", "check", "alpha", "beta", "port:5432"]);
    assert_eq!(c, 3, "{out}");
    assert!(out.contains("mmux relay allow 'alpha -> beta port:5432'"), "{out}");
    assert_eq!(h.run(&["relay", "allow", "* -> mac topic:notify.*"]).0, 0);
    assert_eq!(h.run(&["relay", "check", "forge", "mac", "notify.x"]).0, 0);
    assert_eq!(h.run(&["relay", "check", "forge", "local", "notify.x"]).0, 0, "mac is the local node");
    assert_eq!(h.run(&["relay", "check", "alpha", "beta", "Bad Topic"]).0, 2);
    assert_eq!(h.run(&["relay", "check", "alpha", "beta"]).0, 2);

    // deny removes, then is a no-op
    let (c, out, _) = h.run(&["relay", "deny", rule]);
    assert_eq!(c, 0);
    assert!(out.starts_with("removed alpha -> beta topic:deploy.**"), "{out}");
    let (c, out, _) = h.run(&["relay", "deny", rule]);
    assert_eq!((c, out.trim()), (0, "no such rule: alpha -> beta topic:deploy.**"));
    assert!(!h.text().contains("deploy"), "{}", h.text());
    assert_eq!(h.run(&["relay", "check", "alpha", "beta", "deploy.done"]).0, 3);

    // bridges: add (with the missing-rule hint), idempotent, list, rm
    let (c, out, err) = h.run(&["bridge", "add", "alpha:5432", "beta:5433", "--id", "pg"]);
    assert_eq!(c, 0, "{err}");
    assert!(out.contains("added bridge pg: alpha:5432 -> beta:5433") && out.contains("mmux relay allow 'alpha -> beta port:5433'"), "{out}");
    let (c, out, _) = h.run(&["bridge", "add", "alpha:5432", "beta:5433", "--id", "pg"]);
    assert_eq!(c, 0);
    assert!(out.contains("bridge already present pg"), "{out}");
    assert_eq!(h.run(&["bridge", "add", "alpha:1", "beta:2", "--id", "pg"]).0, 1, "same id, other endpoints");
    let (c, out, _) = h.run(&["bridge", "add", "alpha:7000", "beta:7001"]);
    assert_eq!(c, 0);
    assert!(out.contains("added bridge alpha-7000-beta-7001"), "{out}");
    assert_eq!(h.run(&["bridge", "add", "alpha", "beta:1"]).0, 2);
    let (c, out, _) = h.run(&["bridge", "list"]);
    assert_eq!(c, 0);
    assert!(out.contains("pg  alpha:5432 -> beta:5433") && out.contains("alpha-7000-beta-7001  alpha:7000 -> beta:7001"), "{out}");
    let (c, out, _) = h.run(&["bridge", "rm", "pg"]);
    assert_eq!((c, out.trim()), (0, "removed bridge pg"));
    assert_eq!(h.run(&["bridge", "rm", "pg"]).0, 1);
    let (_, out, _) = h.run(&["bridge", "list"]);
    assert!(!out.contains("pg ") && out.contains("alpha-7000-beta-7001"), "{out}");
    assert_eq!(h.run(&["relay", "check", "forge", "mac", "notify.x"]).0, 0, "rules survive bridge edits");

    // push: bundle validated, [push] gets the absolute dir for each host, idempotent
    let b = h.p().join("bundles/notify");
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("hook.toml"), "name = \"notify\"\non = [\"deploy.**\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n").unwrap();
    std::fs::write(b.join("run.sh"), "cat > /dev/null\n").unwrap();
    let (c, out, err) = h.run(&["push", b.to_str().unwrap(), "--hosts", "alpha,beta"]);
    assert_eq!(c, 0, "{out}{err}");
    let abs = b.canonicalize().unwrap();
    let (_, list, _) = h.run(&["relay", "list"]);
    assert!(list.contains(&format!("alpha  {}", abs.display())) && list.contains(&format!("beta  {}", abs.display())), "{list}");
    let (c, out, _) = h.run(&["push", b.to_str().unwrap(), "--hosts", "alpha"]);
    assert_eq!(c, 0);
    assert!(out.contains("already pushing notify -> alpha"), "{out}");
    assert_eq!(h.text().matches(abs.to_str().unwrap()).count(), 2, "{}", h.text());
    assert_eq!(h.run(&["push", b.to_str().unwrap()]).0, 2, "push needs --hosts");
    let empty = h.p().join("bundles/empty");
    std::fs::create_dir_all(&empty).unwrap();
    let before = h.text();
    let (c, _, err) = h.run(&["push", empty.to_str().unwrap(), "--hosts", "alpha"]);
    assert_eq!(c, 1, "{err}");
    assert_eq!(h.text(), before);

    // the edited file is still one the relay accepts, with everything in it
    let (c, out, _) = h.run(&["relay", "list"]);
    assert_eq!(c, 0, "{out}");
    assert!(out.contains("* -> mac topic:notify.*") && out.contains("bridges:") && out.contains("push:"), "{out}");

    // push rm: per host, idempotent, works after the dir is gone; other hosts keep it
    let (c, out, err) = h.run(&["push", "rm", b.to_str().unwrap(), "--hosts", "alpha"]);
    assert_eq!(c, 0, "{out}{err}");
    assert!(out.contains(&format!("no longer pushing {} -> alpha", abs.display())), "{out}");
    let (c, out, _) = h.run(&["push", "rm", b.to_str().unwrap(), "--hosts", "alpha"]);
    assert_eq!(c, 0);
    assert!(out.contains("not pushing"), "{out}");
    assert_eq!(h.text().matches(abs.to_str().unwrap()).count(), 1, "{}", h.text());
    assert_eq!(h.run(&["push", "rm", b.to_str().unwrap()]).0, 2, "push rm needs --hosts");
    std::fs::remove_dir_all(&b).unwrap();
    let (c, out, err) = h.run(&["push", "rm", abs.to_str().unwrap(), "--hosts", "beta"]);
    assert_eq!(c, 0, "{out}{err}");
    let (_, out, _) = h.run(&["relay", "list"]);
    assert!(!out.contains("push:") && out.contains("* -> mac topic:notify.*") && out.contains("bridges:"), "{out}");

    // hand-written multi-line [push] arrays (13's line editor refused these) keep their comments
    let n = h.p().join("bundles/n2");
    std::fs::create_dir_all(&n).unwrap();
    std::fs::write(n.join("hook.toml"), "name = \"n2\"\non = [\"x.*\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n").unwrap();
    std::fs::write(n.join("run.sh"), "cat > /dev/null\n").unwrap();
    let kept = format!("{}\n[push]\natlas = [\n  # first\n  \"/h/one\",\n]\n", h.text());
    std::fs::write(h.relay_toml(), &kept).unwrap();
    let (c, out, err) = h.run(&["push", n.to_str().unwrap(), "--hosts", "atlas"]);
    assert_eq!(c, 0, "{out}{err}");
    let t = h.text();
    assert!(t.contains("# first") && t.contains(&format!("\n  \"{}\"", n.canonicalize().unwrap().display())), "{t}");
    assert!(h.run(&["push", "rm", n.to_str().unwrap(), "--hosts", "atlas"]).0 == 0 && h.text() == kept, "{}", h.text());

    // a broken relay.toml is never rewritten
    std::fs::write(h.relay_toml(), "allow = [\"nope\"]\n").unwrap();
    assert_eq!(h.run(&["relay", "allow", rule]).0, 1);
    assert_eq!(h.text(), "allow = [\"nope\"]\n");
    assert_eq!(h.run(&["relay", "list"]).0, 1);
    assert_eq!(h.run(&["relay", "bogus"]).0, 2);
}

/// `mmux daemon serve` on a /tmp socket with its own HOME.
struct Daemon {
    dir: tempfile::TempDir,
    child: Child,
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tempfile::Builder::new().prefix("md").tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("d.sock");
        // "installed" as on a real host, so the connect probe finds mmuxd (MMUX_BOOTSTRAP=never)
        std::fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmux_bin(), dir.path().join(".local/bin/mmuxd")).unwrap();
        let mut cmd = Command::new(mmux_bin());
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
                cmd.env_remove(k);
            }
        }
        let child = cmd
            .args(["daemon", "serve", "--socket"])
            .arg(&sock)
            .env("HOME", dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("mmuxd.log")).unwrap())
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
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

/// alpha, beta (config.toml hosts) and the local daemon, plus a home for the relay.
struct Net {
    home: Home,
    alpha: Daemon,
    beta: Daemon,
    local: Daemon,
}

impl Net {
    fn start() -> Net {
        let (home, alpha, beta, local) = (Home::new(), Daemon::start(), Daemon::start(), Daemon::start());
        let bin = mmux_bin();
        let host = |n: &str, d: &Daemon| {
            format!(
                "[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n",
                bin.display(),
                d.sock().display(),
                d.dir.path().display()
            )
        };
        std::fs::write(home.p().join("config.toml"), format!("{}{}", host("alpha", &alpha), host("beta", &beta))).unwrap();
        Net { home, alpha, beta, local }
    }

    /// `mmux relay run --json` with the local node on `self.local`.
    fn relay(&self) -> RelayProc {
        let mut c = self.home.cmd(&["relay", "run", "--json"]);
        c.env("MMUX_SOCKET", self.local.sock()).stdout(Stdio::piped()).stderr(std::fs::File::create(self.home.p().join("relay.err")).unwrap());
        let mut child = c.spawn().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let (out, l) = (child.stdout.take().unwrap(), lines.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                l.lock().unwrap().push(serde_json::from_str::<serde_json::Value>(&line).unwrap_or_else(|_| panic!("not JSON: {line}")));
            }
        });
        let r = RelayProc { child, lines, err: self.home.p().join("relay.err") };
        for n in ["alpha", "beta", "local"] {
            r.wait(&format!("{n} attached"), |e| e["type"] == "node_attached" && e["node"] == n);
        }
        r
    }

    /// `mmux signal …` on `d`: exit code.
    fn signal(&self, d: &Daemon, args: &[&str]) -> i32 {
        let o = self.home.cmd(&[&["signal"], args].concat()).env("MMUXD_SOCKET", d.sock()).output().unwrap();
        assert!(o.status.code() != Some(2), "usage: {}", String::from_utf8_lossy(&o.stderr));
        o.status.code().unwrap_or(-1)
    }

    /// `mmux listen <pattern> --once --json` on `d`, stdout captured.
    fn listen(&self, d: &Daemon, pattern: &str) -> Listener {
        Listener(self.home.cmd(&["listen", pattern, "--once", "--json"]).env("MMUXD_SOCKET", d.sock()).stdout(Stdio::piped()).spawn().unwrap())
    }
}

/// A `mmux listen` child; killed and reaped on drop.
struct Listener(Child);

impl Listener {
    /// Its stdout once it exited on its own, else `None`.
    fn done(&mut self) -> Option<String> {
        let st = self.0.try_wait().unwrap()?;
        let mut s = String::new();
        std::io::Read::read_to_string(self.0.stdout.as_mut().unwrap(), &mut s).unwrap();
        assert!(st.success(), "listen failed: {s}");
        Some(s)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct RelayProc {
    child: Child,
    lines: Arc<Mutex<Vec<serde_json::Value>>>,
    err: PathBuf,
}

impl RelayProc {
    /// The first JSON line matching `f`.
    fn wait(&self, what: &str, f: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let t = Instant::now();
        loop {
            if let Some(e) = self.lines.lock().unwrap().iter().find(|e| f(e)) {
                return e.clone();
            }
            assert!(
                t.elapsed() < T,
                "relay never printed {what}; lines: {:#?}\nstderr: {}",
                self.lines.lock().unwrap(),
                std::fs::read_to_string(&self.err).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// SIGTERM: exits 0.
    fn stop(mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let t = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                assert_eq!(st.code(), Some(0), "relay exit; stderr: {}", std::fs::read_to_string(&self.err).unwrap_or_default());
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "relay ignored SIGTERM");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for RelayProc {
    fn drop(&mut self) { let _ = self.child.kill(); }
}

/// Send `deploy.done` alpha → beta until beta's `mmux listen --once` prints it
/// (the listener subscribes asynchronously). The received message as JSON.
fn deliver(net: &Net) -> serde_json::Value {
    let mut l = net.listen(&net.beta, "deploy.**");
    let t = Instant::now();
    loop {
        assert_eq!(net.signal(&net.alpha, &["deploy.done", r#"{"n":1}"#, "--to", "beta"]), 0);
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if let Some(s) = l.done() {
                return serde_json::from_str(s.lines().next().unwrap_or("")).unwrap_or_else(|_| panic!("listen printed {s:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if t.elapsed() > T {
            panic!("beta never received deploy.done");
        }
    }
}

#[test]
fn relay_run_routes_a_signal_between_two_daemons() {
    let net = Net::start();
    assert_eq!(net.home.run(&["relay", "allow", "alpha -> beta topic:deploy.**"]).0, 0);
    let relay = net.relay();
    relay.wait("config_loaded", |e| e["type"] == "config_loaded" && e["rules"] == 1);

    let got = deliver(&net);
    assert_eq!((got["topic"].as_str(), got["from"].as_str(), got["data"]["n"].as_i64()), (Some("deploy.done"), Some("alpha"), Some(1)), "{got}");
    let id = got["id"].as_str().unwrap().to_owned();
    let routed = relay.wait("routed", |e| e["type"] == "routed" && e["id"] == id.as_str());
    assert_eq!((routed["from"].as_str(), routed["to"].as_str(), routed["topic"].as_str(), routed["ok"].as_bool()), (Some("alpha"), Some("beta"), Some("deploy.done"), Some(true)), "{routed}");
    relay.stop();
}

#[test]
fn editing_relay_toml_while_running_flips_a_denial_to_delivery() {
    let net = Net::start();
    let relay = net.relay(); // no relay.toml: deny everything
    let mut l = net.listen(&net.beta, "deploy.**");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(net.signal(&net.alpha, &["deploy.done", r#"{"n":0}"#, "--to", "beta"]), 0);
    let d = relay.wait("denied", |e| e["type"] == "denied");
    assert_eq!((d["from"].as_str(), d["to"].as_str(), d["what"].as_str()), (Some("alpha"), Some("beta"), Some("topic:deploy.done")), "{d}");
    assert_eq!(d["allow_hint"], "mmux relay allow 'alpha -> beta topic:deploy.done'");
    std::thread::sleep(Duration::from_millis(400));
    assert!(l.done().is_none(), "a denied signal reached beta");
    drop(l);

    // the hint, run as printed (minus the quotes): the running relay picks it up
    let (c, out, err) = net.home.run(&["relay", "allow", "alpha -> beta topic:deploy.done"]);
    assert_eq!(c, 0, "{out}{err}");
    relay.wait("config_loaded with the rule", |e| e["type"] == "config_loaded" && e["rules"] == 1);
    let got = deliver(&net);
    assert_eq!((got["from"].as_str(), got["topic"].as_str()), (Some("alpha"), Some("deploy.done")), "{got}");
    relay.wait("routed ok", |e| e["type"] == "routed" && e["id"] == got["id"] && e["ok"] == true);

    // a broken edit is reported and the last good rules stay active
    std::fs::write(net.home.relay_toml(), "allow = [\"alpha => beta\"]\n").unwrap();
    let e = relay.wait("config_error", |e| e["type"] == "config_error");
    assert!(e["message"].as_str().unwrap().contains("relay.toml:1"), "{e}");
    let got = deliver(&net);
    assert_eq!(got["from"].as_str(), Some("alpha"));
    relay.stop();
}
