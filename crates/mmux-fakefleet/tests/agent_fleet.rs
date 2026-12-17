//! f53: beads-fleet on agent sessions, on the fake fleet with fast timers. Each claimed bead runs
//! in an interactive, steerable agent session (fake-claude / fake-codex standing in for Claude
//! Code and Codex) tagged `beads-fleet/bead=<id>`; the agent finishes the bead by calling the
//! injected MCP tool `mmux__beads-fleet__bead_done`.
//!
//! ```text
//!  mac ══ Mac relay ══ omarchy (server + worker)   atlas (worker)   anvil (worker)
//!  worker: beads.claim ─► agents.start{harness, prompt, tags {bead}, tools [bead_done, bead_note], yield pause}
//!  pane: fake-claude / fake-codex (MMUX_CLAUDE_BIN / MMUX_CODEX_BIN), hooks + MCP bridge = mmux (MMUX_HANDOFF_EXE)
//!  agent turn: `fake-script=…` in the bead's prompt (sleep, then mcp:bead_done) ─► the worker's
//!    handler (the lease check) ─► beads.done {id, lease, session} ─► queue ack
//! ```
//!
//! 1. `six_beads_three_nodes_claude_and_codex`: 6 beads (3 claude, 3 codex) on 3 nodes; every
//!    bead's session tagged; each done through the tool exactly once; a human keystroke in one
//!    session → mode human, its bead stays claimed (lease kept, bead_timeout paused) while the
//!    others finish; release → the worker's nudge → it completes; one agent killed mid-bead →
//!    the bead is given back, reclaimed, a new session finishes it; `mmux agents ls --tag
//!    beads-fleet/bead=<id>` finds both of its sessions.
//! 2. `orphan_session_cannot_finish_another_bead`: the worker service is killed mid-bead; its
//!    agent session lives on (the daemon owns the pane); the restarted worker starts the next
//!    bead; the orphan's late `bead_done` reaches the new worker and must be refused (the lease
//!    check), the orphan is stopped, its bead is reclaimed: every bead done once, by its own session.
//!
//! Never a real claude / codex: MMUX_CLAUDE_BIN / MMUX_CODEX_BIN point at the fakes; HOME,
//! CLAUDE_CONFIG_DIR, CODEX_HOME are temp dirs. cargo nextest run -p mmux-fakefleet --test agent_fleet

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec};
use serde_json::{json, Value};

const APP: &str = "beads-fleet";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/beads-fleet");
const TAG: &str = "beads-fleet/bead";
const TOOL: &str = "mmux__beads-fleet__bead_done";
/// Condition waits (each returns as soon as it holds).
const T: Duration = Duration::from_secs(60);
/// beads-fleet's `[config]` in these tests (production default first).
const CONFIG: &[(&str, &str, &str)] = &[("lease", "5m", "2s"), ("renew", "60s", "400ms"), ("idle", "10s", "250ms"), ("retry_max", "5s", "500ms"), ("bead_timeout", "2h", "10s"), ("nudge_after", "3m", "100ms")];
/// The orphan story's `[config]`: its agents work longer than [`CONFIG`]'s bead_timeout.
const ORPHAN_CONFIG: &[(&str, &str, &str)] = &[("lease", "5m", "2s"), ("renew", "60s", "400ms"), ("idle", "10s", "250ms"), ("retry_max", "5s", "500ms"), ("bead_timeout", "2h", "60s"), ("nudge_after", "3m", "100ms")];
/// The opt-in real smoke's `[config]`: real agents take minutes.
const SMOKE_CONFIG: &[(&str, &str, &str)] = &[("lease", "5m", "60s"), ("renew", "60s", "5s"), ("idle", "10s", "500ms"), ("retry_max", "5s", "1s"), ("bead_timeout", "2h", "15m")];
/// How long the human keeps the session: past bead_timeout (10 s) and many leases (2 s).
const HUMAN_HOLD: Duration = Duration::from_secs(12);

/// Until the async `$body` (an `Option`) is `Some` → its value; panics after [`T`]. A macro: async
/// closures borrowing the test's locals are not `Send` inside the boxed test bodies.
macro_rules! wait {
    ($what:expr, $body:expr) => {{
        let end = Instant::now() + T;
        loop {
            let r: Option<_> = async { $body }.await;
            if let Some(v) = r {
                break v;
            }
            assert!(Instant::now() < end, "{}: not within {:?}", $what, T);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }};
}

/// fake-claude, fake-codex and the `mmux` binary (hooks + MCP bridge), warmed up once.
fn bins() -> &'static (PathBuf, PathBuf, PathBuf) {
    static B: OnceLock<(PathBuf, PathBuf, PathBuf)> = OnceLock::new();
    B.get_or_init(|| {
        let claude = PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"));
        let codex = PathBuf::from(env!("CARGO_BIN_EXE_fake-codex"));
        let exe = std::env::current_exe().unwrap(); // <target>/<profile>/deps/agent_fleet-…
        let profile = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let target = profile.parent().unwrap();
        let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        c.args(["build", "-q", "-p", "mmux-cli", "--bin", "mmux", "--target-dir"]).arg(target).current_dir(env!("CARGO_MANIFEST_DIR"));
        match profile.file_name().and_then(|n| n.to_str()) {
            Some("debug") | None => {}
            Some("release") => {
                c.arg("--release");
            }
            Some(p) => {
                c.args(["--profile", p]);
            }
        }
        assert!(c.status().expect("cargo build of mmux").success(), "cargo build -p mmux-cli --bin mmux failed");
        let mmux = profile.join("mmux");
        // the first exec of a fresh binary can take many seconds (macOS scans it): warm each up so
        // the daemon's `--version` probe and the first hook / bridge answer in time
        for (b, a) in [(&claude, "--version"), (&codex, "--version"), (&mmux, "--version")] {
            let _ = Command::new(b).arg(a).env("FAKE_LOG", "/dev/null").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        (claude, codex, mmux)
    })
}

fn pgrep(pat: &str) -> String {
    let out = Command::new("pgrep").args(["-fl", pat]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn alive(pid: u32) -> bool { Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) }

/// The app with the test timers as its `[config]` defaults (the production values asserted first).
fn staged(config: &[(&str, &str, &str)]) -> tempfile::TempDir {
    let dir = stage(Path::new(APP_DIR), &[]).expect("stage");
    let toml = dir.path().join("app.toml");
    let mut text = std::fs::read_to_string(&toml).unwrap();
    for &(key, prod, test) in config {
        let line = text.lines().find(|l| l.split('=').next().is_some_and(|k| k.trim() == key)).unwrap_or_else(|| panic!("app.toml has no config {key}")).to_owned();
        let want = format!(r#"default = "{prod}""#);
        assert!(line.contains(&want), "app.toml config {key}: production default is not {prod}: {line}");
        text = text.replace(&line, &line.replace(&want, &format!(r#"default = "{test}""#)));
    }
    assert!(text.contains(r#"harness    = { type = "string", default = "claude""#), "the default harness is claude");
    std::fs::write(&toml, text).unwrap();
    let _ = std::fs::remove_dir_all(dir.path().join("test"));
    dir
}

struct Live {
    f: Arc<FakeFleet>,
    log: PathBuf,
    mmux: PathBuf,
    tmp: tempfile::TempDir,
}

impl Live {
    /// The fakes' shared log.
    fn log(&self) -> String { std::fs::read_to_string(&self.log).unwrap_or_default() }

    /// A user's control-socket call on `node`.
    async fn user(&self, node: &str, method: &str, params: Value) -> Result<Value, String> {
        let mut c = self.f.client(node).await.map_err(|e| e.to_string())?;
        match c.call_raw(method, mmux_proto::value::to_value(&params).unwrap()).await {
            Ok(Ok(v)) => Ok(mmux_proto::value::from_value(&v).unwrap()),
            Ok(Err(e)) => Err(format!("{method}: {e:?}")),
            Err(e) => Err(format!("{method}: {e:?}")),
        }
    }

    /// A request from the worker instance on `via` to role:server.
    async fn ask(&self, via: &str, topic: &str, data: Value) -> Result<Value, String> { self.f.request_as(via, APP, "worker", &format!("role:{APP}/server"), topic, data).await.map_err(|e| format!("{topic}: {e:?}")) }

    async fn add(&self, id: &str, harness: &str, prompt: &str) {
        let r = self.ask("omarchy", "beads.add", json!({"id": id, "prompt": prompt, "harness": harness})).await.unwrap();
        assert_eq!(r["id"], id);
    }

    /// `beads.list`: id → row.
    async fn board(&self) -> BTreeMap<String, Value> {
        let r = self.ask("omarchy", "beads.list", json!({})).await.unwrap_or_default();
        r["beads"].as_array().cloned().unwrap_or_default().into_iter().map(|b| (b["id"].as_str().unwrap_or_default().to_owned(), b)).collect()
    }

    /// Every node's sessions tagged with bead `id`, oldest first.
    async fn sessions(&self, id: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for n in self.f.nodes() {
            if let Ok(Value::Array(v)) = self.user(&n, "agents.sessions.list", json!({"tags": {TAG: id}})).await {
                out.extend(v);
            }
        }
        out.sort_by_key(|r| r["created_ms"].as_u64().unwrap_or(0));
        out
    }

    /// Until bead `id` has a live session (`n`-th one, from 1).
    async fn session(&self, id: &str, n: usize) -> Value {
        wait!(&format!("session {n} of {id}"), {
            let s = self.sessions(id).await;
            s.get(n - 1).filter(|r| r.get("exited").is_none_or(Value::is_null)).cloned()
        })
    }

    /// A human client types `text` into `pane` on `node`.
    async fn human_types(&self, node: &str, pane: &str, text: &[u8]) {
        use mmux_proto::methods::{m, PaneAttachParams};
        let mut human = self.f.client(node).await.unwrap();
        let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
        human.credit(att.channel, human.window).await.unwrap();
        human.input(att.channel, text).await.unwrap();
    }

    /// Fake-log tool calls of bead_done: (session, isError).
    fn done_calls(&self) -> Vec<(String, bool)> {
        self.log()
            .lines()
            .filter_map(|l| {
                let rest = l.split_once(&format!("call {TOOL} session="))?.1;
                let (sid, rest) = rest.split_once(' ')?;
                Some((sid.to_owned(), rest.starts_with("isError=true")))
            })
            .collect()
    }

    /// `mmux agents ls --tag k=v --json` as the user, every fleet node named in a temp config.toml.
    async fn cli_ls_tag(&self, tag: &str) -> Value {
        let home = self.tmp.path().join("cli");
        std::fs::create_dir_all(&home).unwrap();
        let mut cfg = String::new();
        for n in self.f.nodes() {
            cfg += &format!(
                "[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n",
                self.mmux.display(),
                self.f.socket(&n).display(),
                home.display()
            );
        }
        std::fs::write(home.join("config.toml"), cfg).unwrap();
        // the command connector finds `mmuxd` in the exec's ~/.local/bin (the single binary)
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let link = home.join(".local/bin/mmuxd");
        if !link.exists() {
            std::os::unix::fs::symlink(&self.mmux, &link).unwrap();
        }
        let mut c = tokio::process::Command::new(&self.mmux);
        c.args(["agents", "ls", "--tag", tag, "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUXD_SOCKET", "MMUX_PANE", "MMUX_VERBOSE"] {
            c.env_remove(k);
        }
        for (k, v) in [("HOME", home.clone()), ("XDG_CONFIG_HOME", home.join("cfg")), ("XDG_CACHE_HOME", home.join("cache")), ("XDG_DATA_HOME", home.join("data")), ("CLAUDE_CONFIG_DIR", home.join("claude")), ("CODEX_HOME", home.join("codex")), ("MMUX_CONFIG", home.join("config.toml")), ("MMUX_CTL", home.join("no-app.sock")), ("MMUX_SOCKET", home.join("no-local.sock"))] {
            c.env(k, v);
        }
        c.env("MMUX_BOOTSTRAP", "never").env("MMUX_AGENTS_TTY", "0");
        let o = tokio::time::timeout(T, c.output()).await.expect("mmux agents ls hung").unwrap();
        assert!(o.status.success(), "mmux agents ls --tag {tag}: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&o.stdout)))
    }
}


type Body = Box<dyn FnOnce(Arc<Live>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// Start the fleet with beads-fleet installed and the fakes as the harnesses, run `body` (a
/// panic is caught), stop everything and prove no service, fake agent or bridge is left.
async fn with_fleet(machines: Vec<MachineSpec>, body: Body) {
    let (claude, codex, _) = bins().clone();
    with_fleet_as(machines, &claude, &codex, CONFIG, body).await
}

/// [`with_fleet`] with these harness binaries and `[config]`.
async fn with_fleet_as(machines: Vec<MachineSpec>, claude: &Path, codex: &Path, config: &[(&str, &str, &str)], body: Body) {
    // f43: the fakes read process-wide env (FAKE_LOG / FAKE_SCRIPT): under `cargo test` (harness/apps/check step 3,
    // one process, tests on threads) two fleets at once would share it, so they take turns
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(()); // f43
    let _one = ONE.lock().await; // f43
    let mmux = bins().2.clone();
    let tmp = tempfile::Builder::new().prefix("maf").tempdir_in("/tmp").unwrap();
    let log = tmp.path().join("fake.log");
    // nextest: one process per test, so this env reaches this test's in-process daemons and panes only
    std::env::set_var("MMUX_CLAUDE_BIN", claude);
    std::env::set_var("MMUX_CODEX_BIN", codex);
    std::env::set_var("MMUX_HANDOFF_EXE", &mmux);
    std::env::set_var("FAKE_LOG", &log);
    // a turn whose prompt has no `fake-script=` (the worker's nudge) finishes the bead
    std::env::set_var("FAKE_SCRIPT", r#"mcp:bead_done:{"summary":"nudged"}"#);
    std::env::remove_var("FAKE_MCP_CALL");
    std::env::set_var("MMUX_AGENTS_TTY", "0");
    for (k, d) in [("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        std::env::set_var(k, tmp.path().join(d));
    }
    let app = staged(config);
    let fleet = Arc::new(FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("fleet start"));
    let root = fleet.root_dir();
    let live = Arc::new(Live { f: fleet.clone(), log, mmux, tmp });
    let task = tokio::spawn({
        let live = live.clone();
        let dir = app.path().to_owned();
        async move {
            live.f.install(&dir).await.expect("install");
            live.f.wait_running(APP, T).await.expect("running");
            body(live).await;
        }
    });
    let r = task.await;
    let mut pids = BTreeSet::new();
    for n in fleet.nodes() {
        for i in fleet.status(&n, None).await.unwrap_or_default() {
            pids.extend(i.pid);
        }
    }
    let mut log = live.log();
    if r.is_err() {
        // the app's own lines (claims, lease losses, refusals, nudges) explain most failures
        for n in fleet.nodes() {
            for role in ["server", "worker"] {
                if let Ok(l) = fleet.logs(&n, APP, role).await {
                    log += &format!("--- {APP}/{role}@{n}\n");
                    for line in l.lines {
                        log += &format!("{}\n", line.text);
                    }
                }
            }
        }
    }
    fleet.shutdown().await;
    drop(live);
    drop(fleet);
    let left = || (pids.iter().copied().filter(|p| alive(*p)).collect::<Vec<_>>(), pgrep(&root.to_string_lossy()));
    let end = Instant::now() + Duration::from_secs(15);
    while (!left().0.is_empty() || !left().1.is_empty()) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Err(e) = r {
        eprintln!("test body failed; left after shutdown: {:?}\n--- fake log\n{log}", left());
        std::panic::resume_unwind(e.into_panic());
    }
    assert_eq!(left(), (vec![], String::new()), "left running after shutdown");
}

/// A bead prompt that the fakes run as `steps` (no spaces, no commas inside JSON).
fn prompt(title: &str, steps: &str) -> String { format!("{title} fake-script={steps}") }

/// Every bead done exactly once, by one of its own tagged sessions, through the tool: the done
/// row's session is the one successful `bead_done` call of that bead; → bead → its sessions.
async fn exactly_once(l: &Live, beads: &[&str]) -> BTreeMap<String, Vec<Value>> {
    let rows = l.board().await;
    let calls = l.done_calls();
    let mut per = BTreeMap::new();
    for id in beads {
        let row = &rows[*id];
        assert_eq!(row["state"], "done", "{id}: {row}");
        let ss = l.sessions(id).await;
        let mine: BTreeSet<String> = ss.iter().map(|s| s["id"].as_str().unwrap().to_owned()).collect();
        for s in &ss {
            assert_eq!(s["tags"][TAG], *id, "tagged with its bead: {s}");
            assert_eq!(s["started_by"]["kind"], "app");
            assert_eq!(s["controller"]["app"], APP);
        }
        let ok: Vec<&String> = calls.iter().filter(|(s, err)| !err && mine.contains(s)).map(|(s, _)| s).collect();
        assert_eq!(ok.len(), 1, "{id}: exactly one successful {TOOL} among its sessions {mine:?}; calls {calls:?}; row {row}");
        assert_eq!(row["session"].as_str(), Some(ok[0].as_str()), "{id}: done by the session whose call succeeded: {row}");
        per.insert(id.to_string(), ss);
    }
    // and no successful call from a session that is not some bead's done session
    let done_sessions: BTreeSet<String> = rows.values().filter_map(|r| r["session"].as_str().map(str::to_owned)).collect();
    for (s, err) in &calls {
        assert!(*err || done_sessions.contains(s), "a successful {TOOL} from {s} that finished no bead: {calls:?}");
    }
    let stats = l.ask("omarchy", "beads.list", json!({})).await.unwrap()["stats"].clone();
    assert_eq!(stats, json!({"ready": 0, "leased": 0, "done": beads.len(), "dead": 0}));
    per
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn six_beads_three_nodes_claude_and_codex() {
    let machines = vec![MachineSpec::labels("omarchy", &["worker", "beads-hub"]), MachineSpec::labels("atlas", &["worker"]), MachineSpec::labels("anvil", &["worker"])];
    with_fleet(
        machines,
        Box::new(|l| {
            Box::pin(async move {
                let t0 = Instant::now();
                let quick = |s: &str| prompt(s, &format!(r#"sleep:300,mcp:bead_done:{{"summary":"{s}"}}"#));
                // first in the queue: the bead a human takes over, the bead whose agent is killed
                l.add("b-hold", "claude", &prompt("hold", "sleep:4000,msg:paused")).await;
                l.add("b-kill", "codex", &prompt("kill", r#"sleep:6000,mcp:bead_done:{"summary":"k"}"#)).await;
                for (id, h) in [("b-1", "codex"), ("b-2", "claude"), ("b-3", "codex"), ("b-4", "claude")] {
                    l.add(id, h, &quick(id)).await;
                }

                // ---- a human keystroke in b-hold's session: mode human
                let hold = l.session("b-hold", 1).await;
                let (hnode, hid, hpane) = (hold["node"].as_str().unwrap().to_owned(), hold["id"].as_str().unwrap().to_owned(), hold["pane"].as_str().unwrap().to_owned());
                l.human_types(&hnode, &hpane, b"x").await;
                let human_at = Instant::now();
                wait!("b-hold mode human", (l.user(&hnode, "agents.sessions.get", json!({"session": hid})).await.ok()?["mode"] == "human").then_some(()));

                // ---- b-kill's agent killed mid-bead (SIGKILL on its pane)
                let k1 = l.session("b-kill", 1).await;
                let knode = k1["node"].as_str().unwrap().to_owned();
                l.user(&knode, "pane.kill", json!({"pane": k1["pane"], "signal": 9})).await.unwrap();
                wait!("the killed session exits", l.user(&knode, "agents.sessions.get", json!({"session": k1["id"]})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
                let k2 = l.session("b-kill", 2).await;
                assert_ne!(k2["id"], k1["id"], "a new session for the reclaimed bead");
                println!("kill: {} on {knode} killed; reclaimed by {} ({}) after {:?}", k1["id"], k2["node"], k2["id"], t0.elapsed());

                // ---- the others continue while the human has b-hold
                let rest = ["b-1", "b-2", "b-3", "b-4", "b-kill"];
                wait!("the other five done", {
                    let b = l.board().await;
                    rest.iter().all(|id| b.get(*id).is_some_and(|r| r["state"] == "done")).then_some(())
                });
                // past bead_timeout and many leases: b-hold is still claimed by its first lease
                if human_at.elapsed() < HUMAN_HOLD {
                    tokio::time::sleep(HUMAN_HOLD - human_at.elapsed()).await;
                }
                let b = l.board().await;
                assert_eq!((b["b-hold"]["state"].as_str(), b["b-hold"]["attempt"].as_u64(), b["b-hold"]["node"].as_str()), (Some("claimed"), Some(1), Some(hnode.as_str())), "lease kept while a human has it: {}", b["b-hold"]);
                assert_eq!(l.sessions("b-hold").await.len(), 1, "no second session while the human has the first");
                let r = l.user(&hnode, "agents.sessions.get", json!({"session": hid})).await.unwrap();
                assert_eq!((r["mode"].as_str(), r.get("exited").is_none_or(Value::is_null)), (Some("human"), true), "{r}");
                // the board and the status item show the bead's session (by tag)
                assert_eq!(b["b-hold"]["sessions"][0]["id"], hid.as_str(), "{}", b["b-hold"]);
                assert_eq!(b["b-hold"]["sessions"][0]["mode"], "human");
                let summary = l.ask("omarchy", "beads.summary", json!({})).await.unwrap();
                assert_eq!(summary, json!("0 ready · 1 claimed · 5 done · agents 1 taken over")); // f43: summary counts agents by state

                // ---- release: the worker's nudge goes in, the agent calls bead_done
                let rel = l.user(&hnode, "agents.release", json!({"session": hid})).await.unwrap();
                assert_eq!(rel["mode"], "auto");
                wait!("b-hold done after release", (l.board().await.get("b-hold")?["state"] == "done").then_some(()));
                let b = l.board().await;
                assert_eq!((b["b-hold"]["summary"].as_str(), b["b-hold"]["attempt"].as_u64()), (Some("nudged"), Some(1)), "finished by the nudged turn, first lease: {}", b["b-hold"]);
                let evs = l.user(&hnode, "agents.sessions.get", json!({"session": hid})).await.unwrap();
                println!("hold: human {:?}, then done; record {}", HUMAN_HOLD, evs["mode"]);

                // ---- exactly once, each by its own session; harnesses as asked; interactive
                let per = exactly_once(&l, &["b-hold", "b-kill", "b-1", "b-2", "b-3", "b-4"]).await;
                for (id, h) in [("b-hold", "claude"), ("b-kill", "codex"), ("b-1", "codex"), ("b-2", "claude"), ("b-3", "codex"), ("b-4", "claude")] {
                    assert!(per[id].iter().all(|s| s["harness"] == h), "{id} runs {h}: {:?}", per[id]);
                }
                assert!(b["b-kill"]["attempt"].as_u64().unwrap() >= 2, "{}", b["b-kill"]);
                let nodes: BTreeSet<&str> = per.values().flatten().filter_map(|s| s["node"].as_str()).collect();
                assert_eq!(nodes.len(), 3, "sessions on all three nodes: {nodes:?}");
                let log = l.log();
                assert!(log.contains("start fake-claude interactive=1") && log.contains("start fake-codex interactive=1"), "{log}");
                assert!(!log.contains("interactive=0"), "every session interactive (no -p / exec): {log}");

                // ---- `mmux agents ls --tag beads-fleet/bead=b-kill` finds both sessions
                let rows = l.cli_ls_tag("beads-fleet/bead=b-kill").await;
                let got: BTreeSet<String> = rows.as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect();
                let want: BTreeSet<String> = per["b-kill"].iter().map(|s| s["id"].as_str().unwrap().to_owned()).collect();
                assert_eq!(got, want, "mmux agents ls --tag: {rows}");
                println!("six beads: {:?} total; calls {:?}", t0.elapsed(), l.done_calls());
            })
        }),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orphan_session_cannot_finish_another_bead() {
    let (claude, codex, _) = bins().clone();
    with_fleet_as(
        vec![MachineSpec::labels("omarchy", &["worker", "beads-hub"])],
        &claude,
        &codex,
        ORPHAN_CONFIG,
        Box::new(|l| {
            Box::pin(async move {
                // A runs long; B waits behind it (one worker)
                l.add("b-a", "claude", &prompt("a", r#"sleep:10000,mcp:bead_done:{"summary":"a"}"#)).await;
                let s1 = l.session("b-a", 1).await;
                l.add("b-b", "codex", &prompt("b", r#"sleep:14000,mcp:bead_done:{"summary":"b"}"#)).await;
                // the worker service dies; A's session lives on in its pane, without a lease
                let st = l.f.status("omarchy", Some(APP)).await.unwrap();
                let old = st.iter().find(|i| i.role == "worker").and_then(|i| i.pid).expect("worker pid");
                assert!(Command::new("/bin/kill").args(["-9", &old.to_string()]).status().unwrap().success());
                wait!("worker restarted", l.f.status("omarchy", Some(APP)).await.ok()?.into_iter().find(|i| i.role == "worker" && i.pid.is_some_and(|p| p != old) && i.state == mmux_proto::fleet::InstanceState::Running).map(|_| ()));
                let s2 = l.session("b-b", 1).await;
                // A's orphan: the new worker stops it at start (f43 sweep, before it calls any tool) or, if
                // its bead_done comes first, refuses it (the lease check) and stops it // f43
                let sid1 = s1["id"].as_str().unwrap().to_owned();
                wait!("the orphan is stopped", l.user("omarchy", "agents.sessions.get", json!({"session": sid1})).await.ok()?.get("exited").filter(|e| !e.is_null()).map(|_| ()));
                let calls = l.done_calls();
                assert!(calls.iter().filter(|(s, _)| *s == sid1).all(|(_, err)| *err), "the orphan's bead_done must be refused (the lease check): {calls:?}");
                // B finishes by its own session; A is reclaimed and finished by a new one
                wait!("both done", {
                    let b = l.board().await;
                    ["b-a", "b-b"].iter().all(|id| b.get(*id).is_some_and(|r| r["state"] == "done")).then_some(())
                });
                let b = l.board().await;
                assert_eq!(b["b-b"]["session"], s2["id"], "B done by B's session: {}", b["b-b"]);
                assert_ne!(b["b-a"]["session"].as_str(), Some(sid1.as_str()), "A done by a new session: {}", b["b-a"]);
                assert!(b["b-a"]["attempt"].as_u64().unwrap() >= 2);
                exactly_once(&l, &["b-a", "b-b"]).await;
                let out = l.f.out_lines("omarchy", APP, "worker").await;
                assert!(out.iter().any(|o| o.contains(&format!("stopped orphan agent session {sid1}")) || o.contains(&format!("refused bead_done from session {sid1}"))), "{out:?}"); // f43: swept or refused
            })
        }),
    )
    .await;
}

/// OPT-IN real smoke (`scripts/agent-smoke.sh`; never in CI, never run by workers: it uses the
/// user's Claude Code and Codex accounts). One real `claude` and one real `codex` session, each
/// on a tiny bead in a temp git repo, on one fake-fleet node. The harness binaries are wrappers
/// the script writes into its temp dir: they put the user's real HOME back (the fleet gives panes
/// a temp one) so the agents find their logins. This test acts as the user at the keyboard: it
/// approves every permission prompt (the agent's MCP tool call needs one) and prints each
/// session's event log. Refuses (returns) unless MMUX_AGENT_SMOKE=1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in real smoke: scripts/agent-smoke.sh (uses your claude / codex accounts)"]
async fn real_harness_smoke() {
    if std::env::var("MMUX_AGENT_SMOKE").as_deref() != Ok("1") {
        eprintln!("real_harness_smoke: refused (set MMUX_AGENT_SMOKE=1 via scripts/agent-smoke.sh; it uses your claude / codex accounts)");
        return;
    }
    let need = |k: &str| PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set (scripts/agent-smoke.sh sets it)")));
    let (claude, codex, repo) = (need("MMUX_SMOKE_CLAUDE"), need("MMUX_SMOKE_CODEX"), need("MMUX_SMOKE_REPO"));
    with_fleet_as(
        vec![MachineSpec::labels("omarchy", &["worker", "beads-hub"])],
        &claude,
        &codex,
        SMOKE_CONFIG,
        Box::new(move |l| {
            Box::pin(async move {
                let repo = repo.display().to_string();
                for (id, h) in [("smoke-claude", "claude"), ("smoke-codex", "codex")] {
                    let p = format!("In this repository, create a file named {id}.txt that contains the single word ok. Do not change anything else. Then call the bead_done tool with the summary 'wrote {id}.txt'.");
                    let r = l.ask("omarchy", "beads.add", json!({"id": id, "prompt": p, "harness": h, "repo": repo})).await.unwrap();
                    assert_eq!(r["id"], id);
                }
                let end = Instant::now() + Duration::from_secs(20 * 60);
                let mut seen: BTreeMap<String, u64> = BTreeMap::new();
                loop {
                    // print new events of every bead session; approve permission prompts as the user
                    for id in ["smoke-claude", "smoke-codex"] {
                        for s in l.sessions(id).await {
                            let sid = s["id"].as_str().unwrap_or_default().to_owned();
                            let since = seen.get(&sid).copied().unwrap_or(0);
                            let Ok(r) = l.user("omarchy", "agents.events", json!({"session": sid, "since_seq": since})).await else { continue };
                            for ev in r["events"].as_array().cloned().unwrap_or_default() {
                                println!("{id} {sid} #{} {} {}", ev["seq"], ev["kind"], ev);
                                if ev["kind"] == "permission" {
                                    let a = l.user("omarchy", "agents.approve", json!({"session": sid, "id": ev["id"]})).await;
                                    println!("{id} {sid} approved {}: {a:?}", ev["tool"]);
                                }
                                seen.insert(sid.clone(), ev["seq"].as_u64().unwrap_or(since));
                            }
                        }
                    }
                    let b = l.board().await;
                    if ["smoke-claude", "smoke-codex"].iter().all(|id| b.get(*id).is_some_and(|r| r["state"] == "done")) {
                        println!("smoke: both beads done: {}", serde_json::to_string_pretty(&b).unwrap());
                        break;
                    }
                    assert!(Instant::now() < end, "smoke: not done in 20 min: {b:?}");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                for id in ["smoke-claude", "smoke-codex"] {
                    let f = Path::new(&repo).join(format!("{id}.txt"));
                    println!("{}: {:?}", f.display(), std::fs::read_to_string(&f).ok());
                }
            })
        }),
    )
    .await;
}
