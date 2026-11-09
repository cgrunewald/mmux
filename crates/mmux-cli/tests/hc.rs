//! h11: the `hc` binary against an in-process mmuxd (unix socket in a temp
//! dir; `$MMUX_SOCKET`, `$MMUX_CONFIG` and `$HOME` point into it). Pixel HQ's
//! own scripts (`claude-statusline.sh`, `hermes-announce.sh`) run verbatim.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_proto::{
    ids::SessionId,
    methods::{m, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::{server, testclient::TestClient, Config, Daemon};
use serde_json::Value;

const T: Duration = Duration::from_secs(15);

struct Env {
    rt: tokio::runtime::Runtime,
    dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
}

impl Env {
    fn new(config: &str) -> Env {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        // short path: unix socket paths are limited to ~104 bytes on macOS
        let dir = tempfile::Builder::new().prefix("hc").tempdir_in("/tmp").unwrap();
        let d = dir.path();
        let mut cfg = Config::new(d.join("run/mmuxd.sock"));
        cfg.state_dir = d.join("state");
        cfg.shell_integration_dir = Some(d.join("si"));
        cfg.plugins_dir = Some(d.join("plugins"));
        let sock = cfg.socket.clone();
        let daemon = rt.block_on(async {
            let daemon = Daemon::new(cfg);
            let l = server::bind(&sock).unwrap();
            tokio::spawn(server::serve(daemon.clone(), l));
            daemon
        });
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::fs::write(d.join("config.toml"), config).unwrap();
        Env { rt, dir, sock, _daemon: daemon }
    }

    fn path(&self, p: &str) -> PathBuf { self.dir.path().join(p) }

    /// Spawn panes (one session), in order: t1, t2, …
    fn spawn(&self, argvs: &[Vec<String>]) {
        self.rt.block_on(async {
            let mut c = TestClient::connect(&self.sock).await.unwrap();
            c.hello().await.unwrap();
            let s: SessionId = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "work".into(), worktree: None, cwd: Some(self.dir.path().display().to_string()) }).await.id;
            for argv in argvs {
                let p = PaneSpawnParams { session: s, kind: PaneKind::Command, argv: Some(argv.clone()), cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false };
                c.ok::<m::PaneSpawn>(&p).await;
            }
            // panes outlive this client
        });
    }

    fn cmd(&self, prog: &Path) -> Command {
        let mut c = Command::new(prog);
        for (k, _) in std::env::vars_os() {
            if k.to_str().is_some_and(|k| k.starts_with("MMUX_") || k.starts_with("HC_") || k.starts_with("XDG_")) {
                c.env_remove(k);
            }
        }
        let path = format!("{}:{}", hc_bin().parent().unwrap().display(), std::env::var("PATH").unwrap_or_default());
        c.env("MMUX_SOCKET", &self.sock)
            .env("MMUX_CONFIG", self.path("config.toml"))
            .env("MMUX_BOOTSTRAP", "never")
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("xdg"))
            .env("PATH", path)
            // run in the temp dir, not the test's cwd: with a HOME of its own, a process under
            // the user's real home resolves tools against it (a mise shim on PATH reads
            // `~/.config/mise/config.toml` as an untrusted project config and fails)
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        c
    }

    /// Run `hc args…` with extra env; (code, stdout, stderr).
    fn hc_env(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
        let mut c = self.cmd(&hc_bin());
        c.args(args).envs(env.iter().copied());
        let o = c.output().unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    fn hc(&self, args: &[&str]) -> (i32, String, String) { self.hc_env(args, &[]) }

    /// `hc <args> --json`, exit 0, parsed.
    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let (code, out, err) = self.hc(&a);
        assert_eq!(code, 0, "hc {args:?}: {err}{out}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("hc {args:?}: {e}: {out:?}"))
    }

    /// Poll `hc get <addr> --json` until `pred`.
    fn wait_get(&self, addr: &str, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let t = Instant::now();
        loop {
            let v = self.json(&["get", addr]);
            if pred(&v) {
                return v;
            }
            assert!(t.elapsed() < T, "{what}: {v}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn hc_bin() -> PathBuf { PathBuf::from(env!("CARGO_BIN_EXE_hc")) }

/// Whether `hc` could see a local pane's processes: Linux reads `MMUX_PANE` from
/// `/proc/<pid>/environ`; macOS hides the env of Apple platform binaries
/// (`/bin/sh`, `/bin/zsh`, …), so there a pane running one needs the daemon to
/// report the pane's `pid` (docs/hc.md "Process info").
fn sees_processes(row: &Value) -> bool { cfg!(target_os = "linux") || !row["pid"].is_null() }

fn sv(a: &[&str]) -> Vec<String> { a.iter().map(|s| (*s).to_owned()).collect() }

/// A program named `hermes`: a python script, like the real Hermes (`python3 …/hermes`).
fn hermes(e: &Env) -> String {
    let p = e.path("bin/hermes");
    std::fs::write(&p, "#!/usr/bin/env python3\nimport time\ntime.sleep(60)\n").unwrap();
    std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    p.display().to_string()
}

/// A Pixel HQ script, byte for byte: the vendored fixture (h15), else the reference copy.
fn pixel_hq(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for base in ["crates/mmux-herdr/tests/fixtures/ref/px", "harness/ref/px"] {
        if let Ok(s) = std::fs::read_to_string(root.join(base).join(rel)) {
            return s;
        }
    }
    panic!("Pixel HQ {rel} not found (crates/mmux-herdr/tests/fixtures/ref/px or harness/ref/px)");
}

#[test]
fn ls_get_label_send_local() {
    let e = Env::new("");
    let out = e.path("sent");
    e.spawn(&[vec![hermes(&e)], sv(&["/bin/sh", "-c", &format!("read x; printf '%s' \"$x\" > {}; sleep 60", out.display())])]);

    // ls: both panes, live, with their processes
    let ls = e.json(&["ls"]);
    let rows = ls["terminals"].as_array().unwrap();
    assert_eq!(rows.iter().map(|r| r["address"].as_str().unwrap()).collect::<Vec<_>>(), vec!["t1", "t2"], "{ls}");
    let t1 = &rows[0];
    assert_eq!((t1["state"].as_str(), t1["machine"].as_null(), t1["status"].as_null()), (Some("live"), Some(()), Some(())), "{t1}");
    assert_eq!((t1["session_name"].as_str(), t1["pane"].as_str().map(str::len)), (Some("work"), Some(26)), "{t1}");
    let cwd = std::fs::canonicalize(e.dir.path()).unwrap();
    assert_eq!(std::fs::canonicalize(t1["cwd"].as_str().unwrap()).unwrap(), cwd, "{t1}");
    let (code, text, _) = e.hc(&["ls"]);
    assert!(code == 0 && text.lines().next().unwrap().starts_with("t1 "), "{text}");
    if sees_processes(t1) {
        assert_eq!(t1["foreground"]["name"], "hermes", "{t1}");
        assert!(t1["foreground"]["argv"][1].as_str().unwrap().ends_with("/bin/hermes"), "{t1}");
        assert!(t1["pid"].as_i64().unwrap() > 0 && t1["pid"] == t1["foreground"]["pid"], "{t1}");
        assert!(text.contains("hermes"), "{text}");
        if sees_processes(&rows[1]) {
            assert_eq!(rows[1]["foreground"]["name"], "sh", "{}", rows[1]);
        }
    } else {
        // documented macOS shape until the daemon reports pids
        for k in ["pid", "argv", "foreground"] {
            assert!(t1[k].is_null(), "{k}: {t1}");
        }
    }

    // get = the ls row; no address → $HC_TERMINAL_ID
    assert_eq!(&e.json(&["get", "t1"]), t1);
    let (code, o, err) = e.hc_env(&["get", "--json"], &[("HC_TERMINAL_ID", "t2")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(serde_json::from_str::<Value>(&o).unwrap()["address"], "t2");

    // label: set, k= removes, address from $HC_TERMINAL_ID
    let (code, o, err) = e.hc(&["label", "t1", "agent.context=41", "agent.model=opus"]);
    assert_eq!((code, o.as_str()), (0, ""), "{err}");
    assert_eq!(e.json(&["get", "t1"])["labels"], serde_json::json!({"agent.context": "41", "agent.model": "opus"}));
    let r = e.json(&["label", "t1", "agent.context=", "role=x"]);
    assert_eq!(r["labels"], serde_json::json!({"agent.model": "opus", "role": "x"}), "label --json prints the row");
    let (code, _, err) = e.hc_env(&["label", "who=me"], &[("HC_TERMINAL_ID", "t2")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(e.json(&["get", "t2"])["labels"]["who"], "me");

    // send: text, then Enter
    let (code, _, err) = e.hc(&["send", "t2", "hello world"]);
    assert_eq!(code, 0, "{err}");
    let t = Instant::now();
    while std::fs::read_to_string(&out).unwrap_or_default() != "hello world" {
        assert!(t.elapsed() < T, "sent: {:?}", std::fs::read_to_string(&out));
        std::thread::sleep(Duration::from_millis(50));
    }

    // errors: 1 = failed (JSON error on stdout with --json), 2 = usage
    let (code, o, _) = e.hc(&["get", "t99", "--json"]);
    assert_eq!(code, 1);
    assert!(serde_json::from_str::<Value>(&o).unwrap()["error"]["message"].as_str().unwrap().contains("t99"), "{o}");
    let (code, _, err) = e.hc(&["label", "t1", "Bad=1"]);
    assert!(code == 1 && err.contains("Bad"), "{code} {err}");
    for args in [&["get", "seven"][..], &["get", "t1x"], &["label", "t1"], &["send", "t1"], &["nope"], &[], &["get"], &["ls", "--bogus"]] {
        let (code, _, err) = e.hc(args);
        assert_eq!(code, 2, "hc {args:?}: {err}");
    }
    let (code, _, err) = e.hc(&["get", "nohost/t1"]);
    assert!(code == 1 && err.contains("no machine nohost"), "{err}");
}

/// `<machine>/t<n>`: routed to the host's daemon through the mmux config
/// (here a `local`-connector host, i.e. this daemon over the same path a
/// remote takes: Registry → connector → HostConn).
#[test]
fn machine_addresses_route_through_config() {
    let e = Env::new("[hosts.box]\nconnect = \"local\"\n");
    e.spawn(&[sv(&["/bin/sh", "-c", "sleep 60"])]);
    let (code, _, err) = e.hc(&["label", "box/t1", "where=box"]);
    assert_eq!(code, 0, "{err}");
    let g = e.json(&["get", "box/t1"]);
    assert_eq!((g["address"].as_str(), g["machine"].as_str(), g["labels"]["where"].as_str()), (Some("box/t1"), Some("box"), Some("box")), "{g}");
    assert!(g["pid"].is_null() && g["foreground"].is_null(), "no process info for another machine: {g}");
    let ls = e.json(&["ls", "--on", "box"]);
    assert_eq!(ls["terminals"][0]["address"], "box/t1", "{ls}");
    assert_eq!(e.json(&["get", "local/t1"])["address"], "t1");
}

#[test]
fn pixel_hq_claude_statusline_labels_the_terminal() {
    let e = Env::new("");
    e.spawn(&[sv(&["/bin/sh", "-c", "sleep 60"])]);
    let script = e.path("claude-statusline.sh");
    std::fs::write(&script, pixel_hq("mods/company-agents/claude-statusline.sh")).unwrap();
    let input = r#"{"model":{"display_name":"Opus 4"},"context_window":{"used_percentage":41.6},"rate_limits":{"five_hour":{"used_percentage":30}},"effort":{"level":"high"}}"#;
    let mut c = e.cmd(Path::new("/bin/sh"));
    let mut child = c.arg(&script).env("HC_TERMINAL_ID", "t1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success());
    assert_eq!(String::from_utf8_lossy(&o.stdout), "Opus 4 · 42% context · 70% 5h left");
    // its `hc label` runs in the background
    let g = e.wait_get("t1", "statusline labels", |v| v["labels"]["agent.effort"] == "high");
    let want = serde_json::json!({
        "agent.context": "42", "claude.context": "42", "agy.context": "42",
        "agent.model": "Opus 4", "claude.model": "Opus 4", "agy.model": "Opus 4",
        "agent.quota": "70", "claude.quota": "70", "agy.quota": "70",
        "agent.effort": "high", "claude.effort": "high", "agy.effort": "high",
    });
    assert_eq!(g["labels"], want);

    // no quota/effort in the next update: those labels are cleared (`k=`)
    let mut child = e.cmd(Path::new("/bin/sh")).arg(&script).env("HC_TERMINAL_ID", "t1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(br#"{"model":"sonnet","context_window":{"used_percentage":7}}"#).unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let g = e.wait_get("t1", "cleared quota", |v| v["labels"]["agent.context"] == "7");
    assert_eq!(g["labels"].as_object().unwrap().keys().filter(|k| k.ends_with(".quota") || k.ends_with(".effort")).count(), 0, "{g}");
}

#[test]
fn pixel_hq_hermes_announce_reads_hc_get() {
    let e = Env::new("");
    let h = hermes(&e);
    // t3: hermes started from a job-control shell, as in a real terminal
    e.spawn(&[vec![h.clone()], sv(&["/bin/sh", "-c", "sleep 60"]), sv(&["/bin/sh", "-c", &format!("set -m; {h}; true")])]);
    let script = e.path("hermes-announce.sh");
    std::fs::write(&script, pixel_hq("mods/company-agents/hermes-announce.sh")).unwrap();
    // until hermes is in front: on a fresh macOS runner `/usr/bin/python3` is the xcrun shim, which
    // first runs `xcodebuild -license check`, so the pane's foreground is nameless for a while
    // (where processes are not visible at all, pid stays null: then this just runs out its time)
    let t = Instant::now();
    let g = loop {
        let g = e.json(&["get", "t1"]);
        if g["foreground"]["name"] == "hermes" || t.elapsed() > Duration::from_secs(5) {
            break g;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(g["status"].is_null() && g["state"] == "live", "{g}");
    let o = e.cmd(Path::new("/bin/sh")).arg(&script).args(["t1", "t2", "t3", "t9"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    if !sees_processes(&g) {
        // no pid/foreground: the script's parse yields "" for every terminal and it writes nothing
        assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
        std::thread::sleep(Duration::from_millis(300));
        assert!(e.json(&["get", "t1"])["status"].is_null());
        return;
    }
    // before: hermes in front, no status
    assert_eq!(g["foreground"]["name"], "hermes", "{g}");
    // the script parsed `hc get --json` (state, status, foreground.name, pid), found the tty
    // with ps and wrote OSC 7501 there; the daemon reads it back as the agent status
    let g = e.wait_get("t1", "hermes idle", |v| v["status"] == "idle");
    assert_eq!(g["agent"], "hermes");
    // t2 runs sh, not hermes: untouched
    assert!(e.json(&["get", "t2"])["status"].is_null());
    // t3: the shell's foreground job is hermes (on macOS the shell's env is hidden, so the
    // pane's process is the topmost visible one, hermes itself)
    let g3 = e.wait_get("t3", "hermes under a shell idle", |v| v["status"] == "idle");
    assert_eq!(g3["foreground"]["name"], "hermes", "{g3}");
}

#[test]
fn machine_ls_add_rename_rm() {
    // `box` (local connector) is this computer: not a machine line. `lp` reaches this daemon the
    // way a remote does (a command connector streaming its socket), so its probe connects.
    let cfg = "# my hosts\n[hosts.box]\nconnect = \"local\"\n\n[hosts.dead]\nconnect = \"nope\"\n\n[hosts.lp]\nconnect = \"nc\"\n\n[connectors.nope]\nkind = \"command\"\nstream = \"exit 3\"\nexec = \"exit 3\"\n\n[connectors.nc]\nkind = \"command\"\nstream = \"nc -U {env.MMUX_SOCKET}\"\nexec = \"sh -c {cmd}\"\n";
    let e = Env::new(cfg);
    // what the probe looks for on a remote: ~/.local/bin/mmuxd (the multi-call mmux)
    std::fs::create_dir_all(e.path("home/.local/bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mmux"), e.path("home/.local/bin/mmuxd")).unwrap();
    // run it once before the probe does: macOS scans a freshly linked binary on its first exec
    // (seconds for this ~140 MB debug build on a loaded Mac), and the probe's
    // `~/.local/bin/mmuxd --version` shares `hc machine ls`'s 3 s answer bound with the connect
    let o = e.cmd(&e.path("home/.local/bin/mmuxd")).arg("--version").output().unwrap();
    assert!(o.status.success(), "{o:?}");
    let ls = e.json(&["machine", "ls"]);
    let ms = ls["machines"].as_array().unwrap();
    assert_eq!(ms.iter().map(|m| m["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["dead", "lp"], "{ls}");
    assert_eq!((ms[1]["state"].as_str(), ms[1]["temporary"].as_bool()), (Some("connected"), Some(false)), "{ls}");
    assert!(ms[1]["version"].is_string() && ms[1]["why"].is_null(), "{ls}");
    assert_eq!(ms[0]["state"], "unreachable", "{ls}");
    assert!(ms[0]["why"].is_string(), "{ls}");
    assert_eq!(e.json(&["machine", "ls", "--no-probe"])["machines"][0]["state"], "unknown");

    let a = e.json(&["machine", "add", "me@vps.example.com"]);
    assert_eq!((a["machine"]["name"].as_str(), a["machine"]["target"].as_str()), (Some("vps"), Some("me@vps.example.com")), "{a}");
    let a = e.json(&["machine", "add", "--via", "10.0.0.2", "--name", "lab", "--connect", "local"]);
    assert_eq!(a["machine"]["connect"], "local");
    let r = e.json(&["machine", "rename", "box", "desk"]);
    assert_eq!(r["machine"]["name"], "desk");
    let (code, o, _) = e.hc(&["machine", "rename", "missing", "x", "--json"]);
    assert_eq!(code, 1);
    assert!(serde_json::from_str::<Value>(&o).unwrap()["error"]["message"].as_str().unwrap().contains("no machine missing"), "{o}");
    let (code, _, _) = e.hc(&["machine", "add", "x", "--name", "local"]);
    assert_eq!(code, 1);
    assert_eq!(e.json(&["machine", "rm", "dead"])["removed"], "dead");
    let text = std::fs::read_to_string(e.path("config.toml")).unwrap();
    assert!(text.starts_with("# my hosts\n[hosts.desk]\n") && !text.contains("[hosts.dead]") && text.contains("[connectors.nope]"), "{text}");
    let names: Vec<String> = e.json(&["machine", "ls", "--no-probe"])["machines"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_owned()).collect();
    // desk (renamed box) and lab use the local connector: this computer, not listed
    assert_eq!(names, vec!["lp", "vps"]);
    // a renamed machine keeps working as an address prefix
    e.spawn(&[sv(&["/bin/sh", "-c", "sleep 60"])]);
    assert_eq!(e.json(&["get", "desk/t1"])["address"], "desk/t1");
    let (code, _, _) = e.hc(&["machine", "frob"]);
    assert_eq!(code, 2);
}

/// `pid`/`argv` are the pane's root (the shell the daemon started); `foreground` is the program
/// the shell runs in front, `env` wrappers skipped (`env FOO=1 hermes` is hermes).
#[test]
fn pid_is_the_shell_foreground_is_the_program() {
    let e = Env::new("");
    let h = hermes(&e);
    e.spawn(&[sv(&["/bin/sh", "-c", &format!("set -m; /usr/bin/env FOO=1 {h}; true")])]);
    let g = e.json(&["get", "t1"]);
    if !sees_processes(&g) {
        return;
    }
    let g = e.wait_get("t1", "hermes in front", |v| v["foreground"]["name"] == "hermes");
    assert!(g["argv"][0].as_str().unwrap().ends_with("sh"), "pane root is the shell: {g}");
    assert!(g["pid"].as_i64().unwrap() > 0 && g["pid"] != g["foreground"]["pid"], "{g}");
    assert!(g["foreground"]["argv"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().ends_with("/bin/hermes")), "{g}");
    assert!(!g["foreground"]["argv"][0].as_str().unwrap().ends_with("env"), "{g}");
}
