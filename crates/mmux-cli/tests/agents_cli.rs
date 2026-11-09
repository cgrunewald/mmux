//! a14: `mmux agents ls | json | watch | report` as the built binary, against
//! two in-process mmuxd daemons named in a temp config.toml (temp HOME,
//! XDG_*, CLAUDE_CONFIG_DIR, CODEX_HOME; nothing real is touched).
//!
//! ```text
//!   test process: mmuxd alpha + beta (in-process, /tmp sockets), TestClient per daemon
//!   config.toml:  [hosts.alpha|beta] command connector = `mmux daemon bridge --socket …`
//!   $MMUX_CTL / $MMUX_SOCKET point at nothing: no app aggregate, no local daemon
//!   mmux agents ls --json            ─▶ fake `claude` on both, with machine names
//!   mmux agents watch --json         ─▶ agent.report blocked on beta ─▶ line pushed (< 5 s)
//!   mmux agents report --from …      ─▶ ($MMUX_PANE, $MMUXD_SOCKET) agent.list shows it
//! ```

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_proto::{
    agents::{m as am, AgentInfo, AgentReportParams, AgentSource, AgentState},
    ids::{PaneId, SessionId},
    methods::{m, Empty, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::{server, testclient::TestClient, Config, Daemon};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
/// Condition waits; never fixed sleeps. f52: a ceiling, not a budget: every wait returns the moment
/// its condition holds, so it is generous for a loaded machine (fresh-binary first exec, fake
/// agents' python start; 4 tests once failed at a 10 s WAIT under load 20-39).
const WAIT: Duration = Duration::from_secs(45);

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// One in-process daemon.
struct D {
    dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
}

impl D {
    fn start() -> D {
        let dir = tmp("ma");
        let sock = dir.path().join("d.sock");
        let mut cfg = Config::new(sock.clone());
        cfg.state_dir = dir.path().join("state");
        cfg.shell_integration_dir = Some(dir.path().join("si"));
        cfg.plugins_dir = Some(dir.path().join("plugins"));
        let daemon = Daemon::new(cfg);
        tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
        // "installed" as on a real host, so the connect probe finds mmuxd (MMUX_BOOTSTRAP=never)
        std::fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(MMUX, dir.path().join(".local/bin/mmuxd")).unwrap();
        D { dir, sock, _daemon: daemon }
    }

    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// Temp home with config.toml naming the daemons.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new(hosts: &[(&str, &D)]) -> Home {
        let home = Home { dir: tmp("mh") };
        let mut cfg = String::new();
        for (n, d) in hosts {
            cfg += &format!(
                "[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{MMUX}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n",
                d.sock.display(),
                d.dir.path().display()
            );
        }
        std::fs::write(home.p().join("config.toml"), cfg).unwrap();
        home
    }

    fn p(&self) -> &Path { self.dir.path() }

    fn cmd(&self, args: &[&str]) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(MMUX);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUXD_SOCKET", "MMUX_PANE", "MMUX_VERBOSE"] {
            c.env_remove(k);
        }
        let p = self.p();
        for (k, v) in [
            ("HOME", p.to_path_buf()),
            ("XDG_CONFIG_HOME", p.join("cfg")),
            ("XDG_CACHE_HOME", p.join("cache")),
            ("XDG_DATA_HOME", p.join("data")),
            ("CLAUDE_CONFIG_DIR", p.join("claude")),
            ("CODEX_HOME", p.join("codex")),
            ("MMUX_CONFIG", p.join("config.toml")),
            // no app aggregate, no local daemon: each config.toml host directly
            ("MMUX_CTL", p.join("no-app.sock")),
            ("MMUX_SOCKET", p.join("no-local.sock")),
        ] {
            c.env(k, v);
        }
        c.env("MMUX_BOOTSTRAP", "never");
        // f52: never look for / write to a real terminal (the OSC fallback's `ps -A` walk took the
        // hung-daemon report to ~500 ms at load 30; the fallback is hooks' tty_target unit tests' job)
        c.env("MMUX_AGENTS_TTY", "0");
        c
    }

    /// (exit code, stdout, stderr)
    async fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = tokio::time::timeout(WAIT * 2, self.cmd(args).output()).await.expect("mmux hung").unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    /// `mmux agents report …` inside `pane` of `d` (or outside any pane), `stdin` piped in.
    async fn report(&self, sock: &Path, pane: Option<PaneId>, args: &[&str], stdin: &str) -> (i32, String, Duration) {
        let mut c = self.cmd(&[&["agents", "report"], args].concat());
        c.env("MMUXD_SOCKET", sock).stdin(Stdio::piped());
        if let Some(p) = pane {
            c.env("MMUX_PANE", p.to_string());
        }
        let t = Instant::now();
        let mut child = c.spawn().unwrap();
        let mut i = child.stdin.take().unwrap();
        let _ = i.write_all(stdin.as_bytes()).await;
        drop(i);
        let o = tokio::time::timeout(WAIT, child.wait_with_output()).await.expect("report hung").unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), t.elapsed())
    }
}

/// `fake-agent.py` copied as `<dir>/bin/<name>`.
fn fake_agent(dir: &Path, name: &str) -> String {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dst = bin.join(name);
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../mmuxd/tests/fixtures/agents/fake-agent.py"), &dst).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
    dst.to_string_lossy().into_owned()
}

async fn session(c: &mut TestClient, name: &str) -> SessionId {
    c.ok::<m::SessionCreate>(&SessionCreateParams { name: name.into(), worktree: None, cwd: None }).await.id
}

async fn spawn(c: &mut TestClient, s: SessionId, argv: Vec<String>) -> PaneId {
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams { session: s, kind: PaneKind::Command, argv: Some(argv), cwd: None, env: None, size: Size { cols: 80, rows: 24 }, private: false })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    r.pane.id
}

fn sleeper() -> Vec<String> { vec!["/bin/sh".into(), "-c".into(), "sleep 120".into()] }

async fn agent_of(c: &mut TestClient, pane: PaneId) -> Option<AgentInfo> {
    c.ok::<am::AgentList>(&Empty {}).await.agents.into_iter().find(|a| a.pane == pane)
}

async fn wait_agent(c: &mut TestClient, pane: PaneId, what: &str, pred: impl Fn(&AgentInfo) -> bool) -> AgentInfo {
    let deadline = Instant::now() + WAIT;
    let mut last = None;
    while Instant::now() < deadline {
        last = agent_of(c, pane).await;
        if let Some(a) = last.as_ref().filter(|a| pred(a)) {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: last {last:?}");
}

fn report(pane: PaneId, state: AgentState, detail: Option<&str>) -> AgentReportParams {
    AgentReportParams { pane, state: Some(state), app: Some("claude".into()), detail: detail.map(str::to_string), ..Default::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_lists_claude_on_both_machines_blocked_first() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)]);
    let claude = fake_agent(home.p(), "claude");
    // alpha: claude at its prompt (idle); beta: claude asking (blocked)
    let (mut ca, mut cb) = (alpha.client().await, beta.client().await);
    let sa = session(&mut ca, "web").await;
    let pa = spawn(&mut ca, sa, vec![claude.clone(), "--osc".into(), "--script".into(), "idle".into()]).await;
    let sb = session(&mut cb, "api").await;
    let pb = spawn(&mut cb, sb, vec![claude, "--osc".into(), "--script".into(), "ask".into()]).await;
    wait_agent(&mut ca, pa, "alpha idle", |a| a.app == "claude" && a.state == AgentState::Idle).await;
    wait_agent(&mut cb, pb, "beta blocked", |a| a.app == "claude" && a.state == AgentState::Blocked).await;

    let (code, out, err) = home.run(&["agents", "ls", "--json"]).await;
    assert_eq!(code, 0, "{err}");
    let rows: Vec<Value> = serde_json::from_str(&out).unwrap_or_else(|e| panic!("not a JSON array ({e}): {out}\n{err}"));
    assert_eq!(rows.len(), 2, "{out}");
    let pick = |i: usize| {
        let r = &rows[i];
        (r["machine"].as_str().unwrap(), r["app"].as_str().unwrap(), r["state"].as_str().unwrap(), r["session"].as_str().unwrap(), r["pane"].as_str().unwrap(), r["source"].as_str().unwrap())
    };
    // blocked first
    assert_eq!(pick(0), ("beta", "claude", "blocked", "api", "t1", "osc"), "{out}");
    // (alpha's source is process or osc, whichever the daemon saw first)
    let (m1, a1, s1, se1, p1, _) = pick(1);
    assert_eq!((m1, a1, s1, se1, p1), ("alpha", "claude", "idle", "web", "t1"), "{out}");
    assert_eq!(rows[1]["pane_id"].as_str(), Some(pa.to_string().as_str()));

    // `json` is the same thing
    let (code, out2, _) = home.run(&["agents", "json"]).await;
    assert_eq!(code, 0);
    let rows2: Vec<Value> = serde_json::from_str(&out2).unwrap();
    assert_eq!(rows2.iter().map(|r| (&r["machine"], &r["state"])).collect::<Vec<_>>(), rows.iter().map(|r| (&r["machine"], &r["state"])).collect::<Vec<_>>());

    // table: header, blocked row first
    let (code, out, err) = home.run(&["agents", "ls"]).await;
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0].split_whitespace().collect::<Vec<_>>(), ["STATE", "APP", "MACHINE", "SESSION", "PANE", "AGE", "DETAIL"], "{out}");
    assert!(lines[1].starts_with("blocked") && lines[1].contains("beta") && lines[1].contains("api"), "{out}");
    assert!(lines[2].starts_with("idle") && lines[2].contains("alpha"), "{out}");

    // --host narrows to one machine
    let (_, out, _) = home.run(&["agents", "ls", "--json", "--host", "alpha"]).await;
    let rows: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(rows.iter().map(|r| r["machine"].as_str().unwrap()).collect::<Vec<_>>(), ["alpha"], "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_json_prints_the_blocked_transition_promptly() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)]);
    let mut cb = beta.client().await;
    let s = session(&mut cb, "api").await;
    let pane = spawn(&mut cb, s, sleeper()).await;
    // a hook-sourced claude, idle (agent.report creates it)
    let _ = cb.call::<am::AgentReport>(&report(pane, AgentState::Idle, None)).await.unwrap().unwrap();

    let mut child = home.cmd(&["agents", "watch", "--json"]).spawn().unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(WAIT, async {
        while let Some(l) = err.next_line().await.unwrap() {
            if l.contains("watching") {
                return l;
            }
        }
        panic!("watch exited");
    })
    .await
    .expect("watch never got ready");
    assert!(ready.contains("watching 2 of 2"), "{ready}");

    let t0 = Instant::now();
    let _ = cb.call::<am::AgentReport>(&report(pane, AgentState::Blocked, Some("permission: Bash"))).await.unwrap().unwrap();
    // f52: wait on the line itself (ceiling WAIT); the push path is then bounded below, loosely
    // enough that a loaded scheduler cannot fail it, tightly enough that a poll or reconnect would
    let line = tokio::time::timeout(WAIT, async {
        loop {
            let l = out.next_line().await.unwrap().expect("watch stdout closed");
            let v: Value = serde_json::from_str(&l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}"));
            if v["state"] == "blocked" {
                return v;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no blocked line within {WAIT:?}"));
    let took = t0.elapsed();
    eprintln!("blocked line after {took:?}: {line}");
    assert!(took < Duration::from_secs(5), "blocked line took {took:?}: watch must push, not poll");
    assert_eq!(line["machine"], "beta");
    assert_eq!(line["session"], "api");
    assert_eq!(line["app"], "claude");
    assert_eq!(line["prev"], "idle");
    assert_eq!(line["detail"], "permission: Bash");
    assert_eq!(line["gone"], false);
    child.kill().await.ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn report_from_hooks_reaches_agent_list() {
    let alpha = D::start();
    let home = Home::new(&[("alpha", &alpha)]);
    let mut c = alpha.client().await;
    let s = session(&mut c, "web").await;
    let (p1, p2, p3) = (spawn(&mut c, s, sleeper()).await, spawn(&mut c, s, sleeper()).await, spawn(&mut c, s, sleeper()).await);

    // Claude Code Stop hook: JSON on stdin
    let stop = r#"{"session_id":"abc","transcript_path":"/tmp/x.jsonl","cwd":"/tmp","hook_event_name":"Stop","stop_hook_active":false}"#;
    let (code, out, _) = home.report(&alpha.sock, Some(p1), &["--from", "claude"], stop).await;
    assert_eq!((code, out.as_str()), (0, ""), "exit 0, nothing on stdout");
    let a = wait_agent(&mut c, p1, "claude done", |a| a.state == AgentState::Done).await;
    assert_eq!((a.app.as_str(), a.source, a.detail.as_deref()), ("claude", AgentSource::Hook, Some("turn complete")), "{a:?}");

    // Claude Code PermissionRequest → blocked "permission: Bash"
    let perm = r#"{"session_id":"abc","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#;
    let (code, out, _) = home.report(&alpha.sock, Some(p2), &["--from", "claude"], perm).await;
    assert_eq!((code, out.as_str()), (0, ""));
    let a = wait_agent(&mut c, p2, "claude blocked", |a| a.state == AgentState::Blocked).await;
    assert_eq!(a.detail.as_deref(), Some("permission: Bash"));

    // Codex notify: JSON is the last argument (stdin unused)
    let notify = r#"{"type":"agent-turn-complete","thread-id":"t","turn-id":"1","cwd":"/tmp","input-messages":["hi"],"last-assistant-message":"ok"}"#;
    let (code, out, _) = home.report(&alpha.sock, Some(p3), &["--from", "codex", notify], "").await;
    assert_eq!((code, out.as_str()), (0, ""));
    let a = wait_agent(&mut c, p3, "codex done", |a| a.state == AgentState::Done).await;
    assert_eq!(a.app, "codex");

    // explicit --ended: the agent leaves the pane
    let (code, _, _) = home.report(&alpha.sock, Some(p3), &["--from", "codex", "--ended"], "").await;
    assert_eq!(code, 0);
    let deadline = Instant::now() + WAIT;
    while agent_of(&mut c, p3).await.is_some() {
        assert!(Instant::now() < deadline, "codex agent still listed after --ended");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // events that change nothing (Notification of another type) send nothing and still exit 0
    let other = r#"{"hook_event_name":"Notification","notification_type":"auth_success","message":"ok"}"#;
    let (code, out, _) = home.report(&alpha.sock, Some(p1), &["--from", "claude"], other).await;
    assert_eq!((code, out.as_str()), (0, ""));
    assert_eq!(agent_of(&mut c, p1).await.unwrap().state, AgentState::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn report_with_no_daemon_exits_0_within_300ms() {
    let home = Home::new(&[]);
    let stop = r#"{"hook_event_name":"Stop"}"#;
    let pane = Some(PaneId::new());
    // warm-up: macOS scans a freshly linked binary on its first exec (seconds); time the report, not that
    assert_eq!(home.run(&["agents", "--help"]).await.0, 0);
    // f52: the budget is the report's own 300 ms on top of what any exec of this binary costs on this
    // machine right now (fork/exec + dyld + runtime start, ~10 ms idle, 100+ ms at load 30-40). The
    // floor is the fastest of three no-op runs (`report --help` returns before any work), so a slow
    // report cannot hide in it; it is re-measured per check because load moves.
    let floor = async || {
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let t = Instant::now();
            let o = home.cmd(&["agents", "report", "--help"]).output().await.unwrap();
            assert_eq!(o.status.code(), Some(0));
            best = best.min(t.elapsed());
        }
        best
    };
    let budget = async || Duration::from_millis(300) + floor().await;
    // no socket at all
    let limit = budget().await;
    let (code, out, took) = home.report(&home.p().join("nothing.sock"), pane, &["--from", "claude"], stop).await;
    assert_eq!((code, out.as_str()), (0, ""), "no daemon must not fail the hook");
    assert!(took < limit, "took {took:?} (limit {limit:?})");
    // a socket that accepts and never answers (hung daemon)
    let sock = home.p().join("hung.sock");
    let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let limit = budget().await;
    let (code, out, took) = home.report(&sock, pane, &["--from", "claude"], stop).await;
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(took < limit, "hung daemon: took {took:?} (limit {limit:?})");
    // stdin that never closes (no payload) still returns in time
    let limit = budget().await;
    let mut c = home.cmd(&["agents", "report", "--from", "claude"]);
    c.env("MMUXD_SOCKET", &sock).env("MMUX_PANE", PaneId::new().to_string()).stdin(Stdio::piped());
    let t = Instant::now();
    let mut child = c.spawn().unwrap();
    let _keep_open = child.stdin.take();
    let st = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.expect("report waited on stdin").unwrap();
    assert_eq!(st.code(), Some(0));
    assert!(t.elapsed() < limit, "open stdin: took {:?} (limit {limit:?})", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn report_outside_a_pane_sends_nothing() {
    let home = Home::new(&[]);
    let sock = home.p().join("watch.sock");
    let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    l.set_nonblocking(true).unwrap();
    let stop = r#"{"hook_event_name":"Stop"}"#;
    let (code, out, _) = home.report(&sock, None, &["--from", "claude"], stop).await;
    assert_eq!((code, out.as_str()), (0, ""));
    assert_eq!(l.accept().map(|_| ()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "outside a pane, report connected to the daemon");
    // control: inside a pane the same command does connect
    let (code, _, _) = home.report(&sock, Some(PaneId::new()), &["--from", "claude"], stop).await;
    assert_eq!(code, 0);
    assert!(l.accept().is_ok(), "inside a pane, report should have connected");
}

#[tokio::test(flavor = "multi_thread")]
async fn usage() {
    let home = Home::new(&[]);
    let (code, out, _) = home.run(&["agents", "--help"]).await;
    assert_eq!(code, 0);
    for verb in ["ls", "json", "watch", "report", "hooks"] {
        assert!(out.contains(&format!("  {verb} ")), "{verb}: {out}");
    }
    assert_eq!(home.run(&["agents", "bogus"]).await.0, 2);
    assert_eq!(home.run(&["agents", "ls", "--bogus"]).await.0, 2);
    // report never fails, even on bad flags
    let (code, out, _) = home.report(&home.p().join("x.sock"), Some(PaneId::new()), &["--bogus"], "").await;
    assert_eq!((code, out.as_str()), (0, ""));
}
