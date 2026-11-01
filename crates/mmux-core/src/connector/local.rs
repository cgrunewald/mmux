//! Local connector (§7 "local host: App ⇄ unix socket directly").
//!
//! Socket lookup mirrors the bridge: `$MMUX_SOCKET`, then
//! `$XDG_RUNTIME_DIR/mmux/mmuxd.sock`, `~/.local/state/mmux/mmuxd.sock`,
//! and on macOS `~/Library/Application Support/mmux/mmuxd.sock`. If no socket
//! accepts a connection, fall back to running a local `mmuxd bridge` (which
//! starts the daemon on demand). exec runs `/bin/sh -c` locally.

use std::path::PathBuf;

use async_trait::async_trait;
use bytes::Bytes;

use super::{classify, config, process, template, Class, Connector, Failure, Output, Stream};

#[derive(Debug, Clone, Default)]
pub struct LocalConnector {
    /// Explicit socket path (tests); otherwise [`socket_candidates`].
    pub socket: Option<PathBuf>,
    /// Local mmuxd for the bridge fallback (`$MMUX_MMUXD`, `~/.local/bin/mmuxd`, `mmuxd` on PATH).
    pub mmuxd: Option<PathBuf>,
}

/// Candidate daemon socket paths, in lookup order.
pub fn socket_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("MMUX_SOCKET") {
        v.push(PathBuf::from(p));
    }
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
        v.push(PathBuf::from(d).join("mmux/mmuxd.sock"));
    }
    v.push(config::home().join(".local/state/mmux/mmuxd.sock"));
    if cfg!(target_os = "macos") {
        v.push(config::home().join("Library/Application Support/mmux/mmuxd.sock"));
    }
    v
}

impl LocalConnector {
    fn mmuxd_path(&self) -> PathBuf {
        if let Some(p) = &self.mmuxd {
            return p.clone();
        }
        if let Some(p) = std::env::var_os("MMUX_MMUXD") {
            return PathBuf::from(p);
        }
        // the app bundle ships the single `mmux` binary matching this build (Contents/Resources/bin/mmux,
        // R-SINGLE; it runs the daemon as `mmux daemon …`), and the universal remote copy in dist/
        for rel in ["bin/mmux", "dist/universal-apple-darwin/mmux"] {
            if let Some(b) = crate::bootstrap::bundle_resource(rel).filter(|b| b.exists()) {
                return b;
            }
        }
        let home = config::home().join(".local/bin/mmuxd");
        if home.exists() {
            return home;
        }
        PathBuf::from("mmuxd")
    }
}

#[async_trait]
impl Connector for LocalConnector {
    fn kind(&self) -> &'static str { "local" }

    async fn prepare(&self, _ui: &super::Ui, _need: super::Need) -> Result<(), Failure> { Ok(()) }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        let line = template::remote_join(argv);
        process::run(process::sh(&line), stdin, "exec").await
    }

    async fn open_stream(&self, _ui: &super::Ui) -> Result<Stream, Failure> {
        let cands = match &self.socket {
            Some(p) => vec![p.clone()],
            None => socket_candidates(),
        };
        let mut last = None;
        for p in &cands {
            match tokio::net::UnixStream::connect(p).await {
                Ok(s) => return Ok(Stream::new(Box::new(s), format!("unix:{}", p.display()))),
                Err(e) => last = Some(format!("{}: {e}", p.display())),
            }
        }
        if self.socket.is_some() {
            return Err(Failure::new("stream", last.unwrap_or_default()));
        }
        // No live socket: `mmuxd bridge` starts the daemon and proxies.
        let mmuxd = self.mmuxd_path();
        let mut c = tokio::process::Command::new(process::program(&mmuxd.to_string_lossy()));
        // R-SINGLE: the `mmux` binary runs the daemon CLI as `mmux daemon …`
        let daemon = mmuxd.file_name().is_some_and(|n| n == "mmux");
        if daemon {
            c.arg("daemon");
        }
        c.arg("bridge");
        process::prepare_cmd(&mut c);
        process::spawn_stream(c, format!("{}{} bridge", mmuxd.display(), if daemon { " daemon" } else { "" }), "stream")
    }

    fn classify(&self, f: &Failure) -> Class { classify::classify_ssh(f) }

    fn remote(&self) -> bool { false }

    /// The local daemon is the app's own: restart it onto the installed binary.
    async fn restart_daemon(&self) -> Result<Output, Failure> {
        let m = self.mmuxd_path();
        let line = template::remote_join(&[&m.to_string_lossy(), "upgrade"]);
        process::run(process::sh(&line), None, "upgrade").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn connects_to_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mmuxd.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut b = [0u8; 4];
            s.read_exact(&mut b).await.unwrap();
            s.write_all(&b).await.unwrap();
        });
        let c = LocalConnector { socket: Some(sock.clone()), mmuxd: None };
        let mut st = c.open_stream(&(std::sync::Arc::new(super::super::ui::NullUi) as super::super::Ui)).await.unwrap();
        st.io.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        st.io.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
        assert!(st.describe.starts_with("unix:"));
        let out = c.exec(&["sh", "-c", "echo $((1+2))"], None).await.unwrap();
        assert_eq!(out.stdout_str(), "3\n");
        // missing socket -> Failure
        let c = LocalConnector { socket: Some(dir.path().join("nope.sock")), mmuxd: None };
        assert!(c.open_stream(&(std::sync::Arc::new(super::super::ui::NullUi) as super::super::Ui)).await.is_err());
    }
}
