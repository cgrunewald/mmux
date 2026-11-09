//! f54 injected MCP tools (harness/apps/CONTRACTS.md §17.5 `agents.tools.*`, §17.7, §17.8):
//! the real `mmuxd mcp-bridge` child process, driven by a hand-written MCP client over its
//! stdio (newline-delimited JSON-RPC 2.0), against two in-process daemons on a real relay.
//!
//! ```text
//!  test MCP client ── stdin/stdout ── mmuxd mcp-bridge --session as-… ── omarchy: agents/<id>/mcp.sock
//!                                                                              │ tools/call
//!        omarchy: demo/host, other/host (SDK App serving agent.tool.*) ◄──────┤ local short-circuit
//!        atlas:   demo/caller (started the session via remote.call)  ◄── Mac relay (fleet policy:
//!                                                                          the implicit agent -> role rule)
//! ```
//!
//! Sessions run `/bin/sh -c 'exec cat'` (generic harness); no real harness ever runs.

mod common;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{config, tmpdir, T};
use mmux_app_sdk::{App, AppError, ErrorCode as SdkCode, InboundMsg};
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_fleet::{signed::sign_doc, talk, AppManifest, AppPlacement, Consent, DocKind, FleetKey, FleetPolicy, Grant, Machine, Placement, RolePlacement, Roster};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    fleet::{m as fm, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundlePutParams, FleetEnrollParams, FleetPushParams},
    RpcError,
};
use mmux_relay::{FleetDocs, Nodes, Relay, StaticNodes};
use mmuxd::{
    agents::mcp::PROTOCOL_VERSION,
    apps::bundles::{sha256_hex, tree_sha},
    server,
    testclient::TestClient,
    Daemon,
};
use serde_json::{json, Value as Json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
};

// ------------------------------------------------------------------ apps

const DEMO: &str = r#"
name = "demo"
version = "0.1.0"

[roles.host]
place = { every = true, where = ["node:omarchy"] }
service = { exec = ["/bin/sleep", "60"] }
serve = ["agent.tool.*"]

[roles.caller]
place = { every = true, where = ["node:atlas"] }
service = { exec = ["/bin/sleep", "60"] }
serve = ["agent.tool.*"]
"#;

const OTHER: &str = r#"
name = "other"
version = "0.1.0"

[roles.host]
place = { every = true, where = ["node:omarchy"] }
service = { exec = ["/bin/sleep", "60"] }
serve = ["agent.tool.*"]
"#;

fn agent_grants() -> Vec<Grant> { vec![Grant::AgentsRead, Grant::AgentsSpawn, Grant::AgentsControl, Grant::AgentsTools] }

// ------------------------------------------------------------------ fleet harness (as apps_state.rs)

struct Node {
    _dir: tempfile::TempDir,
    sock: PathBuf,
    daemon: Arc<Daemon>,
    conn: HostConn,
}

async fn start_node(name: &str) -> Node {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: format!("mcp-test-{name}"), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)), ..Default::default() };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { _dir: dir, sock, daemon, conn }
}

async fn client(sock: &Path) -> TestClient {
    let mut c = TestClient::connect(sock).await.unwrap();
    c.hello().await.unwrap();
    c
}

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + T;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

#[derive(Default)]
struct Docs {
    roster: (u64, Roster),
    policy: (u64, FleetPolicy),
    placement: (u64, Placement),
    manifests: BTreeMap<String, AppManifest>,
}

struct Controller {
    key: FleetKey,
    docs: Mutex<Docs>,
}

impl Controller {
    fn new() -> Controller { Controller { key: FleetKey::generate().unwrap(), docs: Mutex::default() } }

    async fn enroll(&self, node: &str, sock: &Path) {
        let mut c = client(sock).await;
        let id = c.ok::<fm::FleetEnroll>(&FleetEnrollParams { node: node.into(), fleet_pub: self.key.public().as_b64().to_owned() }).await;
        let mut d = self.docs.lock().unwrap();
        d.roster.1.fleet = self.key.public().as_b64().to_owned();
        d.roster.1.machines.insert(node.into(), Machine { sign_pub: id.sign_pub, enrolled_ms: mmuxd::now_ms(), ..Default::default() });
        d.roster.0 += 1;
    }

    fn signed(&self, kinds: &[DocKind]) -> Vec<mmux_proto::fleet::SignedDocWire> {
        let d = self.docs.lock().unwrap();
        let now = mmuxd::now_ms();
        kinds
            .iter()
            .map(|k| {
                match k {
                    DocKind::Roster => sign_doc(*k, d.roster.0, &d.roster.1, &self.key, now),
                    DocKind::Policy => sign_doc(*k, d.policy.0, &d.policy.1, &self.key, now),
                    DocKind::Placement => sign_doc(*k, d.placement.0, &d.placement.1, &self.key, now),
                    DocKind::Network => unreachable!(),
                }
                .unwrap()
                .into()
            })
            .collect()
    }

    async fn push(&self, socks: &[&Path], kinds: &[DocKind], relay: &Relay) {
        let docs = self.signed(kinds);
        for s in socks {
            let mut c = client(s).await;
            let r = c.ok::<fm::FleetPush>(&FleetPushParams { docs: docs.clone() }).await;
            assert!(r.docs.iter().all(|o| o.error.is_none()), "{r:?}");
        }
        let d = self.docs.lock().unwrap();
        let some = |v: u64| v > 0;
        relay.set_fleet(FleetDocs {
            fleet_pub: self.key.public().as_b64().to_owned(),
            roster: some(d.roster.0).then(|| d.roster.clone()),
            policy: some(d.policy.0).then(|| d.policy.clone()),
            placement: some(d.placement.0).then(|| d.placement.clone()),
            network: None,
        });
    }

    /// Bundle `app_toml` onto the nodes of `placed`; sign Policy (built-ins + `[talk]`, consent
    /// with `grants` per node) and Placement.
    async fn install(&self, app_toml: &str, placed: &[(&str, &[(&str, &Path)])], grants: &[(&str, Vec<Grant>)]) {
        let dir = tmpdir();
        std::fs::write(dir.path().join("app.toml"), app_toml).unwrap();
        let manifest = mmux_fleet::manifest::load_any(dir.path()).unwrap();
        let bytes = app_toml.as_bytes().to_vec();
        let sha = sha256_hex(&bytes);
        let files = vec![BundleEntry { path: "app.toml".into(), mode: 0o644, size: bytes.len() as u64, chunks: vec![sha.clone()] }];
        let tree = tree_sha(&files);
        let mut socks: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (_, nodes) in placed {
            for (n, s) in *nodes {
                socks.insert((*n).to_owned(), s.to_path_buf());
            }
        }
        for s in socks.values() {
            let mut c = client(s).await;
            let have = c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: vec![sha.clone()] }).await;
            if !have.missing.is_empty() {
                c.ok::<fm::BundlePut>(&BundlePutParams { sha: sha.clone(), bytes: bytes.clone() }).await;
            }
            c.ok::<fm::BundleCommit>(&BundleCommitParams { app: manifest.name.clone(), version: manifest.version.clone(), files: files.clone(), tree: tree.clone() }).await;
            c.ok::<fm::BundleActivate>(&BundleActivateParams { app: manifest.name.clone(), tree: tree.clone() }).await;
        }
        let mut d = self.docs.lock().unwrap();
        let roles = placed.iter().map(|(r, nodes)| ((*r).to_owned(), RolePlacement { nodes: nodes.iter().map(|(n, _)| (*n).to_owned()).collect(), ..Default::default() })).collect();
        d.placement.1.apps.insert(manifest.name.clone(), AppPlacement { bundle: tree.clone(), roles, ..Default::default() });
        d.placement.0 += 1;
        d.manifests.insert(manifest.name.clone(), manifest.clone());
        let mut rules = talk::builtin_rules(true);
        for m in d.manifests.values() {
            rules.extend(talk::compile_talk(m));
        }
        let mut consent = d.policy.1.consent.clone();
        let grants = grants.iter().map(|(n, g)| ((*n).to_owned(), g.iter().cloned().collect())).collect();
        consent.insert(manifest.name.clone(), Consent { app: manifest.name.clone(), version: manifest.version.clone(), grants, ..Default::default() });
        d.policy = (d.policy.0 + 1, FleetPolicy { rules, consent });
    }
}

/// omarchy (agent sessions) + atlas on the Mac relay; `demo` (host on omarchy, caller on
/// atlas) and `other` (host on omarchy) installed, each with the agents grants on omarchy.
struct Fleet {
    omarchy: Node,
    atlas: Node,
    relay: Relay,
    _ctl: Controller,
    /// HOME / XDG dirs of the bridge children.
    home: tempfile::TempDir,
}

impl Fleet {
    async fn start() -> Fleet {
        let (omarchy, atlas) = (start_node("omarchy").await, start_node("atlas").await);
        let set = StaticNodes::new();
        set.insert("omarchy", omarchy.conn.clone());
        set.insert("atlas", atlas.conn.clone());
        let ns: Arc<dyn Nodes> = Arc::new(set.clone());
        // no user relay.toml rules: the signed fleet policy alone decides at the hub
        let relay = Relay::start(ns, mmux_relay::policy::parse("").unwrap(), "mac");
        for (n, node) in [("omarchy", &omarchy), ("atlas", &atlas)] {
            assert!(wait_for(|| node.daemon.bus.relay_conn().is_some() && node.daemon.bus.node() == n).await, "{n} never attached");
        }
        let ctl = Controller::new();
        ctl.enroll("omarchy", &omarchy.sock).await;
        ctl.enroll("atlas", &atlas.sock).await;
        let socks = [omarchy.sock.as_path(), atlas.sock.as_path()];
        ctl.push(&socks, &[DocKind::Roster], &relay).await;
        ctl.install(DEMO, &[("host", &[("omarchy", &omarchy.sock)]), ("caller", &[("atlas", &atlas.sock)])], &[("omarchy", agent_grants())]).await;
        ctl.install(OTHER, &[("host", &[("omarchy", &omarchy.sock)])], &[("omarchy", agent_grants())]).await;
        ctl.push(&socks, &[DocKind::Policy, DocKind::Placement], &relay).await;
        for (d, app, role) in [(&omarchy.daemon, "demo", "host"), (&atlas.daemon, "demo", "caller"), (&omarchy.daemon, "other", "host")] {
            let p = d.apps.socket_path(app, role);
            // f43: wait until the socket accepts (bind→listen gap, as apps_state.rs accepting())
            assert!(wait_for(|| std::os::unix::net::UnixStream::connect(&p).is_ok()).await, "{app}/{role} socket never accepted");
        }
        let home = tmpdir();
        Fleet { omarchy, atlas, relay, _ctl: ctl, home }
    }

    /// An SDK app on `node`'s instance socket, serving `agent.tool.*` with [`handler`].
    async fn app(&self, node: &Node, app: &str, role: &str) -> Arc<App> {
        let path = node.daemon.apps.socket_path(app, role);
        blocking(move || {
            let a = Arc::new(App::connect(&path).unwrap());
            let me = a.node().to_owned();
            a.serve("agent.tool.*", move |m| handler(&me, m)).unwrap();
            a
        })
        .await
    }

    /// A bridge child for `session` on omarchy.
    async fn bridge(&self, session: &str) -> Mcp { Mcp::spawn(&self.omarchy.sock, session, self.home.path()).await }

    async fn shutdown(&self) {
        for d in [&self.omarchy.daemon, &self.atlas.daemon] {
            d.apps.supervisor.shutdown_all().await;
        }
        self.relay.stop().await;
    }
}

/// The tool handlers every test app serves (`data = {session, args}`).
fn handler(node: &str, m: InboundMsg) -> Result<Json, AppError> {
    let args = m.data.get("args").cloned().unwrap_or(Json::Null);
    match m.topic.strip_prefix("agent.tool.").unwrap_or_default() {
        "fail" => Err(AppError::new(SdkCode::InvalidParams, "kaboom from the handler")),
        "slow" => {
            std::thread::sleep(Duration::from_secs(3));
            Ok(json!("too late"))
        }
        "wait" => {
            std::thread::sleep(Duration::from_millis(1500));
            Ok(json!("waited"))
        }
        "big" => Ok(json!("x".repeat(300 * 1024))),
        "mcp" => Ok(json!({"content": [{"type": "text", "text": "hello from mcp"}]})),
        tool => Ok(json!({"tool": tool, "node": node, "session": m.data["session"], "echo": args})),
    }
}

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

async fn call(a: &Arc<App>, method: &str, params: Json) -> Result<Json, AppError> {
    let (a, method) = (a.clone(), method.to_owned());
    blocking(move || a.call(&method, params)).await
}

fn tool(name: &str) -> Json { json!({"name": name, "description": format!("the {name} tool"), "input_schema": {"type": "object", "properties": {"x": {"type": "integer"}}}}) }

/// `agents.start{generic, exec cat, tools}` → the session id.
async fn start(a: &Arc<App>, tools: Json) -> String {
    let r = call(a, "agents.start", json!({"harness": "generic", "args": ["/bin/sh", "-c", "exec cat"], "tools": tools})).await.unwrap();
    r["id"].as_str().unwrap().to_owned()
}

async fn user(sock: &Path, method: &str, params: Json) -> Result<Json, RpcError> { client(sock).await.call_raw(method, json_to_mp(&params)).await.unwrap().map(|v| mp_to_json(&v)) }

// ------------------------------------------------------------------ the MCP client test harness

/// A hand-written MCP client: `mmuxd mcp-bridge` as a child, JSON-RPC lines over its stdio.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::UnboundedReceiver<Json>,
    /// Messages read while waiting for something else.
    stash: Vec<Json>,
    next: u64,
}

impl Mcp {
    async fn spawn(daemon_sock: &Path, session: &str, home: &Path) -> Mcp {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mmuxd"))
            .args(["mcp-bridge", "--session", session, "--socket"])
            .arg(daemon_sock)
            .env("HOME", home.join("home"))
            .env("XDG_RUNTIME_DIR", home.join("rt"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("MMUX_AGENTS_TTY", "0")
            .env_remove("MMUX_SOCKET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let v: Json = serde_json::from_str(&l).unwrap_or_else(|e| panic!("the bridge wrote a non-JSON line {l:?}: {e}"));
                if tx.send(v).is_err() {
                    return;
                }
            }
        });
        Mcp { stdin: child.stdin.take(), child, rx, stash: Vec::new(), next: 1 }
    }

    async fn send(&mut self, v: Json) {
        let mut b = serde_json::to_vec(&v).unwrap();
        b.push(b'\n');
        let s = self.stdin.as_mut().expect("stdin open");
        s.write_all(&b).await.unwrap();
        s.flush().await.unwrap();
    }

    /// Send a request → its id.
    async fn send_request(&mut self, method: &str, params: Json) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        id
    }

    /// The first message matching `pred` (stashed ones first) within `within`.
    async fn wait(&mut self, within: Duration, pred: impl Fn(&Json) -> bool) -> Option<Json> {
        if let Some(i) = self.stash.iter().position(&pred) {
            return Some(self.stash.remove(i));
        }
        let end = tokio::time::Instant::now() + within;
        loop {
            let m = tokio::time::timeout_at(end, self.rx.recv()).await.ok()??;
            if pred(&m) {
                return Some(m);
            }
            self.stash.push(m);
        }
    }

    async fn response(&mut self, id: u64) -> Json { self.wait(T, |m| m["id"] == id && m.get("method").is_none()).await.unwrap_or_else(|| panic!("no response to request {id}")) }

    async fn request(&mut self, method: &str, params: Json) -> Json {
        let id = self.send_request(method, params).await;
        let r = self.response(id).await;
        assert_eq!(r["jsonrpc"], "2.0", "{r}");
        r
    }

    async fn initialize(&mut self) -> Json {
        let r = self.request("initialize", json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "f54-test", "version": "0"}})).await;
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        r
    }

    /// `tools/list` → sorted names.
    async fn names(&mut self) -> Vec<String> {
        let r = self.request("tools/list", json!({})).await;
        let mut v: Vec<String> = r["result"]["tools"].as_array().unwrap_or_else(|| panic!("{r}")).iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        v.sort();
        v
    }

    async fn call(&mut self, name: &str, args: Json) -> Json { self.request("tools/call", json!({"name": name, "arguments": args})).await }

    /// Wait for `notifications/tools/list_changed` (drops the stashed ones it finds).
    async fn list_changed(&mut self) -> bool { self.wait(T, |m| m["method"] == "notifications/tools/list_changed").await.is_some() }

    /// stdout ended and the process exited (0).
    async fn exited(&mut self) -> bool {
        let end = tokio::time::Instant::now() + T;
        while let Ok(Some(m)) = tokio::time::timeout_at(end, self.rx.recv()).await {
            self.stash.push(m);
        }
        matches!(tokio::time::timeout_at(end, self.child.wait()).await, Ok(Ok(st)) if st.success())
    }

    /// Close stdin (the harness is done) and wait for the bridge to exit.
    async fn close(mut self) -> bool {
        self.stdin = None;
        self.exited().await
    }
}

fn text(r: &Json) -> String { r["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned() }

fn is_error(r: &Json) -> bool { r["result"]["isError"].as_bool() == Some(true) }

fn names(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

// ------------------------------------------------------------------ tests

/// A local app's tools: initialize (pinned revision), ping, list (only this app's, namespaced),
/// a call round-trip, handler error, timeout and oversize as isError, unknown tool as -32602,
/// the rate limit, cancellation, tool events (source mcp) and no args/results in debug logs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_tools_round_trip_errors_limits_cancel_and_events() {
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let logs = Buf::default();
    let w = logs.clone();
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_ansi(false).with_writer(move || w.clone()).finish();
    tracing::subscriber::set_global_default(sub).expect("the only subscriber in this test process");

    let f = Fleet::start().await;
    let demo = f.app(&f.omarchy, "demo", "host").await;
    let other = f.app(&f.omarchy, "other", "host").await;
    let mut slow = tool("slow");
    slow["timeout_ms"] = json!(400);
    let sid = start(&demo, json!([tool("echo"), tool("fail"), slow, tool("wait"), tool("big"), tool("mcp")])).await;
    let _other_sid = start(&other, json!([tool("secret")])).await;

    let mut b = f.bridge(&sid).await;
    let pre = b.request("tools/list", json!({})).await;
    assert_eq!(pre["error"]["code"], -32600, "requests before initialize are refused: {pre}");
    let init = b.initialize().await;
    assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION, "{init}");
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true, "{init}");
    assert_eq!(init["result"]["serverInfo"]["name"], "mmux");
    assert_eq!(b.request("ping", json!({})).await["result"], json!({}));
    assert_eq!(b.request("resources/list", json!({})).await["error"]["code"], -32601);

    // only this app's tools, namespaced, with their schema
    assert_eq!(b.names().await, names(&["mmux__demo__big", "mmux__demo__echo", "mmux__demo__fail", "mmux__demo__mcp", "mmux__demo__slow", "mmux__demo__wait"]));
    let listed = b.request("tools/list", json!({})).await;
    let echo = listed["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "mmux__demo__echo").unwrap().clone();
    assert_eq!((echo["description"].as_str(), echo["inputSchema"]["properties"]["x"]["type"].as_str()), (Some("the echo tool"), Some("integer")), "{echo}");

    // a round trip: args in, the handler's reply out (structured), with the session id
    let r = b.call("mmux__demo__echo", json!({"x": 1, "s": "SECRET-ARG-1"})).await;
    assert!(!is_error(&r), "{r}");
    let sc = &r["result"]["structuredContent"];
    assert_eq!((sc["tool"].as_str(), sc["node"].as_str(), sc["session"].as_str()), (Some("echo"), Some("omarchy"), Some(sid.as_str())), "{r}");
    assert_eq!(sc["echo"], json!({"x": 1, "s": "SECRET-ARG-1"}));
    let r = b.call("mmux__demo__mcp", json!({})).await;
    assert_eq!(r["result"], json!({"content": [{"type": "text", "text": "hello from mcp"}], "isError": false}), "an MCP-shaped reply passes through");

    // handler error → isError
    let r = b.call("mmux__demo__fail", json!({})).await;
    assert!(is_error(&r) && text(&r).contains("kaboom from the handler"), "{r}");
    // timeout (per-tool 400 ms; the handler takes 3 s) → isError, quickly
    let t0 = std::time::Instant::now();
    let r = b.call("mmux__demo__slow", json!({})).await;
    assert!(is_error(&r) && text(&r).contains("no reply within 400 ms"), "{r}");
    assert!(t0.elapsed() < Duration::from_millis(2500), "timed out after {:?}", t0.elapsed());
    // oversize result (300 KiB) → isError
    let r = b.call("mmux__demo__big", json!({})).await;
    assert!(is_error(&r) && text(&r).contains("too_large"), "{r}");
    // unknown tool, and another app's tool, are not tools here: -32602
    for n in ["mmux__demo__nope", "mmux__other__secret"] {
        let r = b.call(n, json!({})).await;
        assert_eq!(r["error"]["code"], -32602, "{n}: {r}");
    }

    // cancellation: no response for the cancelled call; the connection keeps working
    let cancelled = b.send_request("tools/call", json!({"name": "mmux__demo__wait", "arguments": {}})).await;
    // cancel once the handler runs (its pre event is out): the in-flight path, not a no-op
    let end = tokio::time::Instant::now() + T;
    loop {
        let evs = user(&f.omarchy.sock, "agents.events", json!({"session": sid, "since_seq": 0})).await.unwrap();
        if evs["events"].as_array().unwrap().iter().any(|e| e["kind"] == "tool" && e["name"] == "mmux__demo__wait" && e["phase"] == "pre") {
            break;
        }
        assert!(tokio::time::Instant::now() < end, "the wait tool never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    b.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": cancelled, "reason": "user"}})).await;
    assert_eq!(b.request("ping", json!({})).await["result"], json!({}));
    assert!(b.wait(Duration::from_millis(2500), |m| m["id"] == cancelled).await.is_none(), "a cancelled call got a response");

    // rate: 20 calls at once in a fresh second → 10 run, the rest are rate limited
    tokio::time::sleep(Duration::from_millis(1100)).await; // the bucket refills with time
    let mut ids = Vec::new();
    for i in 0..20 {
        ids.push(b.send_request("tools/call", json!({"name": "mmux__demo__echo", "arguments": {"x": i}})).await);
    }
    let (mut ok, mut limited) = (0, 0);
    for id in ids {
        let r = b.response(id).await;
        if is_error(&r) {
            assert!(text(&r).contains("rate limited"), "{r}");
            limited += 1;
        } else {
            ok += 1;
        }
    }
    assert!((10..=13).contains(&ok) && limited >= 7, "a burst of 10 (plus the refill while 20 arrive): ok {ok}, limited {limited}");

    // events: tool{source: mcp, name, phase pre/post, ok, ms}
    let evs = user(&f.omarchy.sock, "agents.events", json!({"session": sid, "since_seq": 0})).await.unwrap();
    let tools: Vec<&Json> = evs["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "tool").collect();
    assert!(tools.iter().all(|e| e["source"] == "mcp"), "{tools:?}");
    let echo_ev: Vec<&&Json> = tools.iter().filter(|e| e["name"] == "mmux__demo__echo").collect();
    assert_eq!((echo_ev[0]["phase"].as_str(), echo_ev[1]["phase"].as_str(), echo_ev[1]["ok"].as_bool()), (Some("pre"), Some("post"), Some(true)), "{echo_ev:?}");
    assert!(echo_ev[1]["ms"].is_u64());
    let fail_post = tools.iter().find(|e| e["name"] == "mmux__demo__fail" && e["phase"] == "post").unwrap();
    assert_eq!(fail_post["ok"], false);
    let wait_post = tools.iter().find(|e| e["name"] == "mmux__demo__wait" && e["phase"] == "post").expect("a cancelled call still ends with a post event");
    assert_eq!(wait_post["ok"], false);
    let ev_text = evs.to_string();
    assert!(!ev_text.contains("SECRET-ARG") && !ev_text.contains("xxxxxxxx"), "no args / results in events");

    assert!(b.close().await, "the bridge exits 0 when the harness closes stdin");
    let logs = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(logs.contains("agent tool call"), "debug lines were captured ({} bytes)", logs.len());
    assert!(!logs.contains("SECRET-ARG") && !logs.contains("xxxxxxxxxxxxxxxx"), "args / results in a log line:\n{}", logs.lines().filter(|l| l.contains("SECRET-ARG")).collect::<Vec<_>>().join("\n"));
    drop((demo, other));
    f.shutdown().await;
}

/// Session scoping: app B's tools are invisible in app A's session (and B cannot add any
/// there); add / remove mid-session → list_changed; detach removes; exit ends the bridge.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoping_list_changed_detach_and_exit() {
    let f = Fleet::start().await;
    let demo = f.app(&f.omarchy, "demo", "host").await;
    let other = f.app(&f.omarchy, "other", "host").await;
    let sa = start(&demo, json!([tool("echo")])).await;
    let sb = start(&other, json!([tool("secret")])).await;
    let (mut a, mut bb) = (f.bridge(&sa).await, f.bridge(&sb).await);
    a.initialize().await;
    bb.initialize().await;
    assert_eq!(a.names().await, names(&["mmux__demo__echo"]));
    assert_eq!(bb.names().await, names(&["mmux__other__secret"]));

    // app B cannot put tools into app A's session; nothing of B's shows there
    let e = call(&other, "agents.tools.add", json!({"session": sa, "tools": [tool("spy")]})).await.unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("not_controller")), "{e:?}");
    assert_eq!(a.names().await, names(&["mmux__demo__echo"]), "app B's tools are invisible in app A's session");
    for n in ["mmux__other__spy", "mmux__other__secret"] {
        assert_eq!(a.call(n, json!({})).await["error"]["code"], -32602, "{n}");
    }
    // and the session socket is the session: B's bridge reaches only B's tools
    assert_eq!(bb.call("mmux__demo__echo", json!({})).await["error"]["code"], -32602);
    let r = bb.call("mmux__other__secret", json!({"x": 2})).await;
    assert_eq!(r["result"]["structuredContent"]["tool"], "secret", "{r}");

    // add / remove mid-session → list_changed
    call(&demo, "agents.tools.add", json!({"session": sa, "tools": [tool("extra")]})).await.unwrap();
    assert!(a.list_changed().await, "list_changed after agents.tools.add");
    assert_eq!(a.names().await, names(&["mmux__demo__echo", "mmux__demo__extra"]));
    call(&demo, "agents.tools.remove", json!({"session": sa, "names": ["echo"]})).await.unwrap();
    assert!(a.list_changed().await, "list_changed after agents.tools.remove");
    assert_eq!(a.names().await, names(&["mmux__demo__extra"]));
    assert_eq!(a.call("mmux__demo__echo", json!({})).await["error"]["code"], -32602);
    assert!(!is_error(&a.call("mmux__demo__extra", json!({})).await));
    // validation: bad names are refused
    let e = call(&demo, "agents.tools.add", json!({"session": sa, "tools": [tool("Bad-Name")]})).await.unwrap_err();
    assert_eq!(e.code, SdkCode::InvalidParams, "{e:?}");

    // detach removes the app's tools from the session
    call(&demo, "agents.detach", json!({"session": sa})).await.unwrap();
    assert!(a.list_changed().await, "list_changed after detach");
    assert!(a.names().await.is_empty(), "detached: no tools");
    assert_eq!(a.call("mmux__demo__extra", json!({})).await["error"]["code"], -32602);
    // re-attaching does not bring the old tools back (they were removed)
    call(&demo, "agents.attach", json!({"session": sa})).await.unwrap();
    assert!(a.names().await.is_empty());

    // the session exits → its bridge ends (stdout EOF, exit 0)
    user(&f.omarchy.sock, "agents.stop", json!({"session": sb})).await.unwrap();
    assert!(bb.exited().await, "the bridge of an exited session ends");
    drop((a, demo, other));
    f.shutdown().await;
}

/// A remote app: demo/caller on atlas starts a session on omarchy over `remote.call`; the
/// session's tool calls route through the relay to atlas (the implicit agent -> role rule).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_app_tools_route_through_the_relay() {
    let f = Fleet::start().await;
    let caller = f.app(&f.atlas, "demo", "caller").await;
    let host = f.app(&f.omarchy, "demo", "host").await; // same app, other role: must not get the calls
    let rec = call(&caller, "remote.call", json!({"node": "omarchy", "method": "agents.start", "params": {"harness": "generic", "args": ["/bin/sh", "-c", "exec cat"], "tools": [tool("where")]}})).await.unwrap();
    let sid = rec["id"].as_str().unwrap_or_else(|| panic!("{rec}")).to_owned();
    assert_eq!((rec["node"].as_str(), rec["controller"]["node"].as_str(), rec["controller"]["role"].as_str()), (Some("omarchy"), Some("atlas"), Some("caller")), "{rec}");

    let mut b = f.bridge(&sid).await;
    b.initialize().await;
    assert_eq!(b.names().await, names(&["mmux__demo__where"]));
    let r = b.call("mmux__demo__where", json!({"x": 3})).await;
    assert!(!is_error(&r), "{r}");
    assert_eq!(r["result"]["structuredContent"]["node"], "atlas", "served by the registering instance on atlas: {r}");
    assert_eq!(r["result"]["structuredContent"]["echo"], json!({"x": 3}));
    // the host role on omarchy (same app) cannot add tools to a session it does not control
    let e = call(&host, "agents.tools.add", json!({"session": sid, "tools": [tool("x")]})).await.unwrap_err();
    assert_eq!(e.reason.as_deref(), Some("not_controller"), "{e:?}");
    // tools added remotely mid-session reach the bridge too
    call(&caller, "remote.call", json!({"node": "omarchy", "method": "agents.tools.add", "params": {"session": sid, "tools": [tool("more")]}})).await.unwrap();
    assert!(b.list_changed().await);
    assert_eq!(b.names().await, names(&["mmux__demo__more", "mmux__demo__where"]));
    assert!(b.close().await);
    drop((caller, host));
    f.shutdown().await;
}

// f52: `[[roles.<r>.agent_tools]]`: the consent plan names the tools, the daemon registers only those.
const DECL: &str = r#"
name = "decl"
version = "0.1.0"

[roles.host]
place = { every = true, where = ["node:omarchy"] }
service = { exec = ["/bin/sleep", "60"] }
serve = ["agent.tool.*"]
grants = ["agents.read", "agents.spawn", "agents.control", "agents.tools"]

[[roles.host.agent_tools]]
name = "lookup"
description = "Look a bead up by id"
"#; // f52

/// f52: a role that declares agent tools registers only those (start and tools.add); the consent // f52
/// plan lists them by name; apps that declare none (demo, other) keep registering any name. // f52
#[tokio::test(flavor = "multi_thread", worker_threads = 4)] // f52
async fn declared_agent_tools_are_the_only_ones_and_the_plan_names_them() { // f52
    let dir = tmpdir(); // f52
    std::fs::write(dir.path().join("app.toml"), DECL).unwrap(); // f52
    let m = mmux_fleet::manifest::load_any(dir.path()).unwrap(); // f52
    let placement = AppPlacement { roles: [("host".to_owned(), RolePlacement { nodes: vec!["omarchy".into()], ..Default::default() })].into(), ..Default::default() }; // f52
    let plan = mmux_fleet::consent::plan(&m, &placement, &Roster::default(), None); // f52
    let tools: Vec<(String, String)> = plan.machines["omarchy"].tools.iter().map(|t| (t.name.clone(), t.description.clone())).collect(); // f52
    assert_eq!(tools, [("lookup".to_owned(), "Look a bead up by id".to_owned())]); // f52
    // without the agents.tools grant the manifest is refused // f52
    std::fs::write(dir.path().join("app.toml"), DECL.replace(", \"agents.tools\"]", "]")).unwrap(); // f52
    let e = mmux_fleet::manifest::load_any(dir.path()).unwrap_err(); // f52
    assert!(e.iter().any(|d| d.to_string().contains("agents.tools")), "{e:?}"); // f52

    let f = Fleet::start().await; // f52
    f._ctl.install(DECL, &[("host", &[("omarchy", &f.omarchy.sock)])], &[("omarchy", agent_grants())]).await; // f52
    f._ctl.push(&[f.omarchy.sock.as_path(), f.atlas.sock.as_path()], &[DocKind::Policy, DocKind::Placement], &f.relay).await; // f52
    let p = f.omarchy.daemon.apps.socket_path("decl", "host"); // f52
    assert!(wait_for(|| p.exists()).await, "decl/host socket never bound"); // f52
    let decl = f.app(&f.omarchy, "decl", "host").await; // f52
    let e = call(&decl, "agents.start", json!({"harness": "generic", "args": ["/bin/sh", "-c", "exec cat"], "tools": [tool("rogue")]})).await.unwrap_err(); // f52
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("denied")), "{e:?}"); // f52
    assert!(e.message.contains("rogue") && e.message.contains("lookup"), "{e:?}"); // f52
    let sid = start(&decl, json!([tool("lookup")])).await; // f52
    let e = call(&decl, "agents.tools.add", json!({"session": sid, "tools": [tool("lookup"), tool("rogue")]})).await.unwrap_err(); // f52
    assert_eq!((e.code, e.reason.as_deref()), (SdkCode::PermissionDenied, Some("denied")), "{e:?}"); // f52
    let mut b = f.bridge(&sid).await; // f52
    b.initialize().await; // f52
    assert_eq!(b.names().await, names(&["mmux__decl__lookup"]), "the refused add registered nothing"); // f52
    // backwards compatible: demo declares none and adds any name // f52
    let demo = f.app(&f.omarchy, "demo", "host").await; // f52
    let sd = start(&demo, json!([tool("anything")])).await; // f52
    call(&demo, "agents.tools.add", json!({"session": sd, "tools": [tool("else")]})).await.unwrap(); // f52
    assert!(b.close().await); // f52
    drop((decl, demo)); // f52
    f.shutdown().await; // f52
} // f52
