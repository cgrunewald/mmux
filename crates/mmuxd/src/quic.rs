//! QUIC listener (design.html task H2, §7 Transport, §16 Security).
//!
//! `mmuxd serve --quic <addr>` or daemon.toml `[quic] listen = "<addr>"`
//! (off by default). Each authenticated QUIC connection's single bidi stream
//! is served by [`crate::server::handle_conn`], exactly like a unix-socket
//! connection: same handshake, sessions, resume_seq, rate limits. The
//! unix-socket peer-uid check is replaced by mTLS: the client certificate
//! must be pinned in `authorized_clients` (`mmuxd quic-pair --authorize`).
//! Identity + pins live in [`mmux_quic::default_dir`] (or `[quic] dir`).

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use mmux_quic::{AuthorizedClients, ClientAuth, Fingerprint, Identity, Listener, QuicError};

use crate::daemon::Daemon;

/// TLS handshake + first stream must complete within this.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Bind the QUIC endpoint with the daemon identity in `dir` (created on
/// first use) and the `authorized_clients` pins (re-read per handshake).
pub fn bind(addr: SocketAddr, dir: &Path) -> Result<Listener, QuicError> {
    let id = Identity::load_or_create(dir, "server")?;
    let l = Listener::bind(addr, &id, ClientAuth::File(AuthorizedClients::path(dir)))?;
    tracing::info!(addr = %l.local_addr().map(|a| a.to_string()).unwrap_or_default(), fingerprint = %id.fingerprint(), "QUIC listening");
    Ok(l)
}

/// Accept loop: one task per connection attempt.
pub async fn serve(daemon: Arc<Daemon>, l: Arc<Listener>) {
    while let Some(inc) = l.accept().await {
        let d = daemon.clone();
        tokio::spawn(async move {
            match Listener::handshake(inc, HANDSHAKE_TIMEOUT).await {
                Ok(a) => {
                    let t0 = std::time::Instant::now();
                    tracing::info!(peer = %a.peer, remote = %a.remote, "QUIC client connected");
                    let watch = tokio::spawn(log_migrations(a.stream.connection().clone(), a.remote));
                    crate::server::handle_conn(d, a.stream).await;
                    watch.abort();
                    tracing::info!(peer = %a.peer, remote = %a.remote, dur_ms = t0.elapsed().as_millis() as u64, "QUIC client gone");
                }
                Err(e) => tracing::warn!(err = %e, "QUIC handshake failed"),
            }
        });
    }
}

/// Log when a client's address changes (QUIC connection migration: a new
/// network, NAT rebinding). The connection and its stream carry on.
async fn log_migrations(conn: mmux_quic::quinn::Connection, mut at: SocketAddr) {
    loop {
        tokio::select! {
            _ = conn.closed() => return,
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let now = conn.remote_address();
        if now != at {
            tracing::info!(from = %at, to = %now, "QUIC client migrated (same connection)");
            at = now;
        }
    }
}

/// `[quic] dir`, else `$XDG_CONFIG_HOME/mmux/quic` / `~/.config/mmux/quic`.
pub fn dir(cfg: &crate::config::QuicSection) -> PathBuf {
    match &cfg.dir {
        Some(d) => crate::config::expand_home(d),
        None => mmux_quic::default_dir(),
    }
}

/// Parse `--quic` / `[quic] listen`: `addr:port`, `:port`, or `port`.
pub fn parse_listen(s: &str) -> Result<SocketAddr, String> {
    let s = s.trim();
    if let Ok(p) = s.trim_start_matches(':').parse::<u16>() {
        return Ok(SocketAddr::from(([0, 0, 0, 0], p)));
    }
    s.parse().map_err(|e| format!("QUIC listen address {s:?}: {e} (want e.g. 0.0.0.0:{} or [::]:{})", mmux_quic::DEFAULT_PORT, mmux_quic::DEFAULT_PORT))
}

/// What `mmuxd quic-pair` does.
#[derive(Debug, Clone, PartialEq)]
pub enum PairCmd {
    /// Print the daemon's pairing blob (creating its identity).
    Show,
    /// Print this machine's client fingerprint (creating the client identity).
    Client,
    Authorize { fingerprint: String, label: String },
    Revoke { fingerprint: String },
}

/// Run `mmuxd quic-pair`; the machine-readable answer goes to stdout.
pub fn pair(dir: &Path, cmd: PairCmd) -> Result<String, String> {
    let fp = |s: &str| s.parse::<Fingerprint>().map_err(|e| e.to_string());
    let auth = AuthorizedClients::path(dir);
    let e = |x: std::io::Error| format!("{}: {x}", dir.display());
    Ok(match cmd {
        PairCmd::Show => {
            let id = Identity::load_or_create(dir, "server").map_err(e)?;
            let n = AuthorizedClients::load(&auth).map_err(e)?.entries.len();
            eprintln!("mmuxd QUIC identity {} ({n} authorized client(s) in {})", id.fingerprint(), auth.display());
            eprintln!("client config:  [connectors.<name>] kind = \"quic\"  fingerprint = \"{}\"", id.fingerprint().pairing_blob());
            eprintln!("then authorize the client here:  mmuxd quic-pair --authorize <output of `mmuxd quic-pair --client` on the client>");
            id.fingerprint().pairing_blob()
        }
        PairCmd::Client => Identity::load_or_create(dir, "client").map_err(e)?.fingerprint().to_string(),
        PairCmd::Authorize { fingerprint, label } => {
            let f = fp(&fingerprint)?;
            let new = AuthorizedClients::authorize(&auth, f, &label).map_err(e)?;
            format!("{} {f}", if new { "authorized" } else { "already authorized" })
        }
        PairCmd::Revoke { fingerprint } => {
            let f = fp(&fingerprint)?;
            let had = AuthorizedClients::revoke(&auth, &f).map_err(e)?;
            format!("{} {f}", if had { "revoked" } else { "not authorized:" })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_forms() {
        assert_eq!(parse_listen("7787").unwrap(), "0.0.0.0:7787".parse().unwrap());
        assert_eq!(parse_listen(":9").unwrap(), "0.0.0.0:9".parse().unwrap());
        assert_eq!(parse_listen("127.0.0.1:5").unwrap(), "127.0.0.1:5".parse().unwrap());
        assert_eq!(parse_listen("[::]:5").unwrap(), "[::]:5".parse().unwrap());
        assert!(parse_listen("atlas").is_err());
    }

    #[test]
    fn pair_commands() {
        let d = tempfile::tempdir().unwrap();
        let blob = pair(d.path(), PairCmd::Show).unwrap();
        assert!(blob.starts_with(mmux_quic::PAIR_PREFIX));
        assert_eq!(pair(d.path(), PairCmd::Show).unwrap(), blob, "stable identity");
        let client = pair(d.path(), PairCmd::Client).unwrap();
        assert!(client.starts_with("sha256:"));
        let a = pair(d.path(), PairCmd::Authorize { fingerprint: client.clone(), label: "mac".into() }).unwrap();
        assert!(a.starts_with("authorized"), "{a}");
        assert!(pair(d.path(), PairCmd::Authorize { fingerprint: client.clone(), label: String::new() }).unwrap().starts_with("already"));
        assert!(AuthorizedClients::load(&AuthorizedClients::path(d.path())).unwrap().contains(&client.parse().unwrap()));
        assert!(pair(d.path(), PairCmd::Revoke { fingerprint: client.clone() }).unwrap().starts_with("revoked"));
        assert!(pair(d.path(), PairCmd::Authorize { fingerprint: "nope".into(), label: String::new() }).is_err());
    }
}
