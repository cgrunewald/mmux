//! In-process mmuxd nodes for relay tests (copied from
//! `crates/mmuxd/tests/common`, not path-included): each node is a real
//! daemon on a temp unix socket, reached through `HostConn` + `LocalConnector`
//! exactly as the app reaches a local host.
//!
//! ```text
//!  Net { nodes: StaticNodes }
//!    alpha: Daemon ── /tmp/mmrXXXX/run/mmuxd.sock ◄── HostConn(LocalConnector)
//!    beta:  Daemon ── /tmp/mmrYYYY/run/mmuxd.sock ◄── HostConn(LocalConnector)
//! ```
#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui},
};
use mmux_relay::StaticNodes;
use mmuxd::{server, testclient::TestClient, Config, Daemon};

pub const T: Duration = Duration::from_secs(15);

/// One in-process daemon.
pub struct Node {
    pub name: String,
    pub dir: tempfile::TempDir,
    pub sock: PathBuf,
    pub daemon: Arc<Daemon>,
    pub conn: HostConn,
}

impl Node {
    /// A raw protocol client on this node's socket (a local process).
    pub async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// Short temp dirs: unix socket paths are limited to ~104 bytes on macOS.
pub fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmr").tempdir_in("/tmp").unwrap() }

pub fn config(dir: &Path) -> Config {
    let mut cfg = Config::new(dir.join("run/mmuxd.sock"));
    cfg.state_dir = dir.join("state");
    cfg.shell_integration_dir = Some(dir.join("si"));
    cfg.plugins_dir = Some(dir.join("plugins"));
    cfg
}

/// Start a daemon and connect to it like the app does.
pub async fn node(name: &str) -> Node {
    let dir = tmpdir();
    let cfg = config(dir.path());
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    let c: DynConnector = Arc::new(LocalConnector { socket: Some(sock.clone()), mmuxd: None });
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts {
        client_name: format!("relay-test-{name}"),
        bootstrap: None,
        backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(500)),
        ..Default::default()
    };
    let conn = HostConn::connect(name, c, ui, opts).await.unwrap();
    Node { name: name.to_owned(), dir, sock, daemon, conn }
}

/// N named nodes plus the `StaticNodes` that holds their connections.
pub struct Net {
    pub nodes: Vec<Node>,
    pub set: StaticNodes,
}

impl Net {
    pub async fn start(names: &[&str]) -> Net {
        let set = StaticNodes::new();
        let mut nodes = Vec::new();
        for n in names {
            let nd = node(n).await;
            set.insert(n, nd.conn.clone());
            nodes.push(nd);
        }
        Net { nodes, set }
    }

    pub fn node(&self, name: &str) -> &Node { self.nodes.iter().find(|n| n.name == name).expect("node") }

    /// Wait until every node's daemon has a relay attached under its own name.
    pub async fn wait_attached(&self) {
        for n in &self.nodes {
            let ok = wait_for(T, || n.daemon.bus.relay_conn().is_some() && n.daemon.bus.node() == n.name).await;
            assert!(ok, "{} never attached", n.name);
        }
    }
}

/// Poll `f` every 20 ms until it holds or `timeout` passes.
pub async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// The `mmux` binary (mmux-cli), built once per test process. Cross-package
/// `CARGO_BIN_EXE_mmux` is not available, so run `cargo build` ourselves.
pub fn mmux_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let st = std::process::Command::new(cargo)
            .args(["build", "-q", "-p", "mmux-cli", "--bin", "mmux"])
            .current_dir(&root)
            .status()
            .expect("cargo build mmux");
        assert!(st.success(), "cargo build -p mmux-cli --bin mmux failed");
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        let bin = target.join("debug/mmux");
        assert!(bin.exists(), "{} missing", bin.display());
        bin
    })
    .clone()
}
