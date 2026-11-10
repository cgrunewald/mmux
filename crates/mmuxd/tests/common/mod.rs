#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use mmux_proto::{
    events::Topic,
    ids::{PaneId, SessionId},
    methods::{m, Empty, HostSubscribeParams, PaneSpawnParams, PaneSpawnResult, SessionCreateParams},
    model::{PaneKind, Size},
    Event,
};
use mmuxd::{server, testclient::TestClient, Config, Daemon};
use tokio::process::Command;

pub mod fakes; // f43: fake-claude / fake-codex once per run
pub mod logcap; // test-only tracing capture (logs*.rs)

pub trait IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin {}
impl<X: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> IO for X {}

/// Cap on condition waits (`wait_until`): only a broken daemon reaches it; a loaded machine starts panes,
/// shells and nvim slowly.
pub const T: Duration = Duration::from_secs(60);

pub struct Env {
    pub dir: tempfile::TempDir,
    pub sock: PathBuf,
    pub daemon: Arc<Daemon>,
}

/// Short temp dirs: unix socket paths are limited to ~104 bytes on macOS.
pub fn tmpdir() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmd").tempdir_in("/tmp").unwrap() }

pub fn config(dir: &Path) -> Config {
    let mut cfg = Config::new(dir.join("run/mmuxd.sock"));
    cfg.state_dir = dir.join("state");
    cfg.shell_integration_dir = Some(dir.join("si"));
    cfg.plugins_dir = Some(dir.join("plugins"));
    // pane shells get a HOME of their own: the user's rc files and shell history stay out of
    // tests (an interactive zsh reads and writes $HOME/.zsh_history under a lock it waits
    // up to 10 s for; shells of parallel tests and the user's own terminals hold it)
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // an empty rc: zsh without any runs its interactive new-user menu
    std::fs::write(home.join(".zshrc"), "").unwrap();
    cfg.pane_env = vec![("HOME".into(), home.to_string_lossy().into_owned())];
    cfg
}

pub async fn start_with(cfg: impl FnOnce(&mut Config)) -> Env {
    let dir = tmpdir();
    let mut c = config(dir.path());
    cfg(&mut c);
    let sock = c.socket.clone();
    let daemon = Daemon::new(c);
    let l = server::bind(&sock).unwrap();
    tokio::spawn(server::serve(daemon.clone(), l));
    Env { dir, sock, daemon }
}

pub async fn start() -> Env { start_with(|_| {}).await }

impl Env {
    pub async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

pub async fn subscribe<S: IO>(c: &mut TestClient<S>, topics: &[&str]) {
    let _: Empty = c.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: topics.iter().map(|s| s.to_string()).collect() }).await;
}

pub async fn session<S: IO>(c: &mut TestClient<S>, cwd: Option<&str>) -> SessionId {
    c.ok::<m::SessionCreate>(&SessionCreateParams { name: "t".into(), worktree: None, cwd: cwd.map(str::to_owned) }).await.id
}

pub fn sh(script: &str) -> Vec<String> { vec!["/bin/sh".into(), "-c".into(), script.into()] }

pub async fn spawn<S: IO>(c: &mut TestClient<S>, s: SessionId, argv: Vec<String>, size: (u16, u16)) -> PaneSpawnResult {
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s,
            kind: PaneKind::Command,
            argv: Some(argv),
            cwd: None,
            env: None,
            size: Size { cols: size.0, rows: size.1 },
            private: false,
        })
        .await;
    c.credit(r.channel, c.window).await.unwrap();
    r
}

pub fn ev_for<T: Topic>(e: &Event, pane: PaneId) -> Option<T::Data>
where
    T::Data: HasPane,
{
    if e.topic != T::NAME {
        return None;
    }
    e.decode::<T>().ok().filter(|d| d.pane() == pane)
}

pub trait HasPane {
    fn pane(&self) -> PaneId;
}
macro_rules! has_pane { ($($t:ty),*) => {$( impl HasPane for $t { fn pane(&self) -> PaneId { self.pane } } )*} }
use mmux_proto::events as e;
has_pane!(e::PaneExited, e::PaneTitle, e::PaneCwd, e::PaneOnly, e::PaneCommandStarted, e::PaneCommandFinished, e::PaneProgram, e::PaneResync, e::NvimAttached, e::NvimBuffer, e::NvimCursor, e::NvimDiagnostics, mmux_proto::methods::PaneDecorateParams);

pub fn has<T: Topic>(c: &TestClient<impl Sized>, pane: PaneId, pred: impl Fn(&T::Data) -> bool) -> bool
where
    T::Data: HasPane,
{
    c.events.iter().any(|e| ev_for::<T>(e, pane).is_some_and(|d| pred(&d)))
}

/// The binary under test (`MMUXD_BIN` overrides, for running the cross-built
/// test binary on another machine).
pub fn bin() -> String { std::env::var("MMUXD_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_mmuxd").to_owned()) }

pub struct Home {
    pub _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Home {
    pub fn new() -> Self {
        let d = tmpdir();
        let root = d.path().to_path_buf();
        std::fs::create_dir_all(root.join("home")).unwrap();
        Self { _dir: d, root }
    }
    pub fn sock(&self) -> PathBuf { self.root.join("rt/mmux/mmuxd.sock") }
    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(bin());
        c.args(args)
            .env("HOME", self.root.join("home"))
            .env("XDG_RUNTIME_DIR", self.root.join("rt"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env_remove("MMUX_SOCKET")
            .env_remove("INVOCATION_ID")
            .env_remove("XPC_SERVICE_NAME")
            .env_remove("MMUX_SERVICE")
            .kill_on_drop(true);
        c
    }
    pub fn daemon_pid(&self) -> Option<i32> {
        std::fs::read_to_string(self.sock().with_extension("pid")).ok()?.trim().parse().ok()
    }
}

impl Home {
    pub fn state(&self) -> PathBuf { self.root.join("state/mmux") }
    /// Wait until the pid file names a live process other than `not`.
    pub async fn wait_new_pid(&self, not: Option<i32>) -> i32 {
        // f43: condition wait on the clock with a 60 s ceiling (was 300 × 50 ms ≈ 15 s, failed under heavy load)
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            if let Some(p) = self.daemon_pid() {
                if Some(p) != not && unsafe { libc::kill(p, 0) } == 0 && TestClient::connect(&self.sock()).await.is_ok() {
                    return p;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no new daemon within 60 s (pid file: {:?}, old: {not:?})", self.daemon_pid()); // f43
    }
    pub async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock()).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}
