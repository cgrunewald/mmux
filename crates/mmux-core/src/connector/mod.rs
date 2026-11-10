//! Connectors (design.html §7 "Connectors: pluggable ways to reach a machine").
//!
//! A connector gives the rest of mmux two things: a one-off command runner
//! ([`Connector::exec`], used for probing and bootstrap) and a byte stream to
//! `mmuxd bridge` ([`Connector::open_stream`]). [`Connector::prepare`] runs
//! the optional setup (VPN, kinit, MFA) and [`Connector::classify`] turns a
//! failure into Retry / Reauth / Fatal, which drives reconnect.
//!
//! Kinds: [`local::LocalConnector`], [`ssh::SshConnector`],
//! [`command::CommandConnector`], [`script::ScriptConnector`],
//! [`quic::QuicConnector`] (H2), and [`auto::AutoConnector`]: an ssh host
//! with `transport = "auto"` (the default), QUIC with ssh fallback. Build one
//! from config with [`registry::Registry`].

pub mod auto;
pub mod classify;
pub mod command;
pub mod config;
pub mod askpass;
pub mod local;
pub mod pair;
pub mod prepare;
pub mod process;
pub mod quic;
pub mod registry;
pub mod script;
pub mod ssh;
pub mod template;
pub mod transport;
pub mod secret;
pub mod ui;

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite};

pub use classify::{Class, ReauthRule};
pub use prepare::Need;
pub use auto::TransportInfo;
pub use config::{Config, ConnectorConfig, HostConfig, Transport};
pub use registry::Registry;
pub use ui::{PromptUi, StepState, UiPrompt};

/// Default remote daemon path. Inserted shell-quoted (`'~/.local/bin/mmuxd'`)
/// by templates so `~` expands on the remote side.
pub const REMOTE_MMUXD: &str = "~/.local/bin/mmuxd";

/// Any duplex byte stream.
pub trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncReadWrite for T {}

pub type BoxIo = Box<dyn AsyncReadWrite>;

/// Shared UI handle (prompts may outlive one call, e.g. a script's OTP prompt
/// arrives while the client is already handshaking).
pub type Ui = Arc<dyn PromptUi>;

/// Result of [`Connector::exec`]. `status` is the exit code, or 128+signal.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Output {
    pub status: i32,
    pub stdout: Bytes,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool { self.status == 0 }
    pub fn stdout_str(&self) -> String { String::from_utf8_lossy(&self.stdout).into_owned() }
    /// `Err(Failure)` unless the exit status is 0.
    pub fn check(self, what: &str) -> Result<Output, Failure> {
        if self.success() {
            Ok(self)
        } else {
            Err(Failure::exit(what, self.status, self.stderr))
        }
    }
}

/// What went wrong while connecting / running / streaming. Input to
/// [`Connector::classify`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Failure {
    /// Which step: "prepare", "exec", "stream", "handshake", "drop", ...
    pub stage: String,
    /// Process exit code (128+signal for signals) if a process ended.
    pub exit: Option<i32>,
    /// Captured stderr (tail).
    pub stderr: String,
    /// Our own description (io error, protocol error, ...).
    pub message: String,
}

impl Failure {
    pub fn new(stage: &str, message: impl Into<String>) -> Self {
        Self { stage: stage.into(), message: message.into(), ..Default::default() }
    }
    pub fn exit(stage: &str, code: i32, stderr: impl Into<String>) -> Self {
        Self { stage: stage.into(), exit: Some(code), stderr: stderr.into(), message: format!("exit status {code}") }
    }
    pub fn io(stage: &str, e: &std::io::Error) -> Self { Self::new(stage, e.to_string()) }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stage, self.message)?;
        let tail = self.stderr.trim();
        if !tail.is_empty() {
            write!(f, ": {}", tail.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "))?;
        }
        Ok(())
    }
}

impl std::error::Error for Failure {}

/// An open stream to `mmuxd bridge` (or the daemon socket) plus the means to
/// find out why it ended.
pub struct Stream {
    pub io: BoxIo,
    /// Set for process-backed streams: collects exit status + stderr.
    pub proc: Option<process::ProcHandle>,
    /// Human description ("ssh atlas", "unix:/run/user/1000/mmux/mmuxd.sock").
    pub describe: String,
}

impl Stream {
    pub fn new(io: BoxIo, describe: impl Into<String>) -> Self { Self { io, proc: None, describe: describe.into() } }

    /// Detach the diagnostics half (the io half goes to the client).
    pub fn split(self) -> (BoxIo, StreamDiag) {
        (self.io, StreamDiag { proc: self.proc, describe: self.describe })
    }
}

/// Diagnostics of a stream whose io half was handed to the client.
pub struct StreamDiag {
    pub proc: Option<process::ProcHandle>,
    pub describe: String,
}

impl StreamDiag {
    /// Build a [`Failure`] for a stream that ended (EOF/error) at `stage`.
    /// Waits briefly for the process to exit so its status and stderr are
    /// included; kills it if it lingers.
    pub async fn failure(&mut self, stage: &str, message: impl Into<String>) -> Failure {
        let message = message.into();
        match &mut self.proc {
            Some(p) => {
                let (exit, stderr) = p.finish(std::time::Duration::from_millis(1500)).await;
                Failure { stage: stage.into(), exit, stderr, message }
            }
            None => Failure::new(stage, message),
        }
    }

    /// Stderr captured so far (non-blocking).
    pub fn stderr_now(&self) -> String { self.proc.as_ref().map(|p| p.stderr_now()).unwrap_or_default() }
}

/// design.html §7 `trait Connector`.
#[async_trait]
pub trait Connector: Send + Sync {
    /// Kind name: local, ssh, command, script.
    fn kind(&self) -> &'static str;

    /// VPN up, kinit, MFA, short-lived certs... Must be idempotent.
    /// [`Need::Fresh`] (Reauth) re-runs it unless another host sharing the
    /// connector already did after the failure.
    async fn prepare(&self, ui: &Ui, need: Need) -> Result<(), Failure>;

    /// Run one remote command (probe, bootstrap). `argv` is a remote argv;
    /// remote-shell-quoting is the connector's job.
    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure>;

    /// Copy `data` to remote path `dst` (default: exec `cat > dst`).
    async fn upload(&self, data: Bytes, dst: &str) -> Result<(), Failure> {
        let script = format!("cat > {}", remote_path_arg(dst));
        self.exec(&["sh", "-c", &script], Some(data)).await?.check("upload")?;
        Ok(())
    }

    /// Byte stream to `mmuxd bridge`.
    async fn open_stream(&self, ui: &Ui) -> Result<Stream, Failure>;

    /// Retry | Reauth | Fatal.
    fn classify(&self, failure: &Failure) -> Class;

    /// Whether this connector needs `prepare` before every connect (has
    /// `before` steps / is a script). Used for verbose output only.
    fn has_prepare(&self) -> bool { false }

    /// The handshake over this connector's stream succeeded (auth worked):
    /// e.g. remember a password typed with "Remember password" (R-SSHPASS).
    fn connected(&self) {}

    /// Whether bootstrap applies (false for `local`: the daemon is local).
    fn remote(&self) -> bool { true }

    /// `session_ttl`: re-run `prepare` proactively this often (F9).
    fn session_ttl(&self) -> Option<std::time::Duration> { None }

    /// The transport the current / last stream uses (`transport = "auto"`
    /// ssh hosts: quic or ssh + why). None = the connector's own kind.
    fn transport(&self) -> Option<TransportInfo> { None }

    /// Restart the running daemon onto the installed binary: `mmuxd upgrade`
    /// (systemd/launchd restart, else SIGTERM + `serve --daemonize`). Used
    /// after an install and when a running daemon is incompatible.
    async fn restart_daemon(&self) -> Result<Output, Failure> {
        let line = format!("{} upgrade", remote_path_arg(REMOTE_MMUXD));
        self.exec(&["sh", "-c", &line], None).await
    }
}

pub type DynConnector = Arc<dyn Connector>;

/// Quote a remote path for `sh`, keeping a leading `~/` expandable.
pub fn remote_path_arg(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("~/{}", template::sh_quote(rest)),
        None => template::sh_quote(p),
    }
}
