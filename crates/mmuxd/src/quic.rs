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
/// `[::]:<port>` (what provisioning writes: IPv6 + IPv4 on a dual-stack
/// socket) falls back to `0.0.0.0:<port>` on a host without IPv6.
pub fn bind(addr: SocketAddr, dir: &Path) -> Result<Listener, QuicError> {
    let id = Identity::load_or_create(dir, "server")?;
    let auth = || ClientAuth::File(AuthorizedClients::path(dir));
    let l = match Listener::bind(addr, &id, auth()) {
        Err(e) if addr.is_ipv6() && addr.ip().is_unspecified() => {
            let v4 = SocketAddr::from(([0, 0, 0, 0], addr.port()));
            tracing::info!(addr = %addr, err = %e, fallback = %v4, "QUIC: IPv6 bind failed; IPv4 only");
            Listener::bind(v4, &id, auth())?
        }
        r => r?,
    };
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

/// `<socket>.quic`: written by a running daemon at start and after every
/// SIGHUP reload, removed at exit. Its presence tells `quic-provision` that
/// the daemon reloads `[quic]` on SIGHUP (an older daemon would die of it).
pub fn status_path(socket: &Path) -> PathBuf { socket.with_extension("quic") }

/// Contents of [`status_path`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DaemonQuicStatus {
    pub pid: u32,
    /// The daemon reloads `[quic]` on SIGHUP.
    pub reload: bool,
    /// Bound address (`[::]:7787`) while the listener runs.
    pub addr: Option<String>,
    pub fingerprint: Option<String>,
}

impl DaemonQuicStatus {
    pub fn read(socket: &Path) -> Option<Self> { serde_json::from_slice(&std::fs::read(status_path(socket)).ok()?).ok() }

    pub fn write(&self, socket: &Path) {
        let p = status_path(socket);
        let tmp = p.with_extension("quic.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(self).unwrap_or_default()).and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
            tracing::warn!(path = %p.display(), "QUIC status file not written");
        }
    }
}

/// Default listen address written by `quic-provision`: every interface,
/// IPv6 + IPv4. Safe to expose: an unauthenticated datagram never gets past
/// the TLS 1.3 handshake (pinned client certs, no 0-RTT, nothing on TCP).
pub fn default_listen(port: u16) -> String { format!("[::]:{port}") }

/// One `quic-provision` run (the Mac's automatic QUIC setup, run over ssh;
/// also `mmux quic authorize|revoke|clients`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProvisionReq {
    /// Pin this client certificate (fingerprint, label).
    pub authorize: Option<(Fingerprint, String)>,
    pub revoke: Option<Fingerprint>,
    /// Report the authorized clients.
    pub list: bool,
    /// Enable the listener (daemon.toml `[quic] listen`) when it is unset.
    pub listen: bool,
    /// Port for a newly written `listen` (default 7787).
    pub port: u16,
}

pub use mmux_quic::{ProvisionClient, ProvisionReport};

/// The file half of `quic-provision`: identity, pins and daemon.toml (no
/// daemon involved). Idempotent: a second run with the same request changes
/// nothing on disk.
pub fn provision_files(cfg_path: &Path, dir: &Path, req: &ProvisionReq) -> Result<ProvisionReport, String> {
    let e = |x: std::io::Error| format!("{}: {x}", dir.display());
    let id = Identity::load_or_create(dir, "server").map_err(e)?;
    let auth = AuthorizedClients::path(dir);
    let mut rep = ProvisionReport { fingerprint: id.fingerprint().to_string(), version: crate::VERSION.to_owned(), ..Default::default() };
    if let Some((fp, label)) = &req.authorize {
        rep.authorized = Some(AuthorizedClients::authorize(&auth, *fp, label).map_err(e)?);
    }
    if let Some(fp) = &req.revoke {
        rep.revoked = Some(AuthorizedClients::revoke(&auth, fp).map_err(e)?);
    }
    if req.list {
        let l = AuthorizedClients::load(&auth).map_err(e)?;
        rep.clients = Some(l.entries.iter().map(|(f, l)| ProvisionClient { fingerprint: f.to_string(), label: l.clone() }).collect());
    }
    let text = match std::fs::read_to_string(cfg_path) {
        Ok(t) => t,
        Err(x) if x.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(x) => return Err(format!("{}: {x}", cfg_path.display())),
    };
    let cur = crate::config::DaemonConfig::parse(&text).map_err(|x| format!("{}: {x}", cfg_path.display()))?;
    rep.listen = cur.quic.listen.clone().filter(|l| !l.trim().is_empty());
    if rep.listen.is_none() && req.listen {
        if cur.quic.provision == Some(false) {
            rep.note = Some(format!("{}: [quic] provision = false: QUIC stays off on this host", cfg_path.display()));
        } else {
            let want = default_listen(if req.port == 0 { mmux_quic::DEFAULT_PORT } else { req.port });
            let mut doc: toml_edit::DocumentMut = text.parse().map_err(|x| format!("{}: {x}", cfg_path.display()))?;
            if !doc.contains_table("quic") {
                doc["quic"] = toml_edit::table();
            }
            doc["quic"]["listen"] = toml_edit::value(want.clone());
            if let Some(d) = cfg_path.parent() {
                std::fs::create_dir_all(d).map_err(|x| format!("{}: {x}", d.display()))?;
            }
            let tmp = cfg_path.with_extension("toml.tmp");
            std::fs::write(&tmp, doc.to_string()).and_then(|_| std::fs::rename(&tmp, cfg_path)).map_err(|x| format!("{}: {x}", cfg_path.display()))?;
            tracing::info!(path = %cfg_path.display(), listen = %want, "quic-provision: enabled the QUIC listener in daemon.toml");
            rep.listen = Some(want);
        }
    }
    rep.port = rep.listen.as_deref().and_then(|l| parse_listen(l).ok()).map(|a| a.port());
    Ok(rep)
}

/// The daemon half: make the running daemon serve `[quic] listen` without
/// touching its sessions. A daemon with the reload marker ([`status_path`])
/// gets SIGHUP; an older one is moved onto this binary with `mmuxd upgrade`
/// (the re-exec handoff: same pid, panes live); none running is started
/// (`serve --daemonize`, as the bridge would). Waits up to `wait`.
pub async fn provision_daemon(socket: &Path, rep: &mut ProvisionReport, wait: Duration) {
    let Some(listen) = rep.listen.clone() else { return };
    let listening = |s: &Option<DaemonQuicStatus>| s.as_ref().is_some_and(|s| s.addr.is_some());
    let alive = tokio::net::UnixStream::connect(socket).await.is_ok();
    let st = DaemonQuicStatus::read(socket);
    if alive && listening(&st) {
        rep.listening = true;
        return;
    }
    if !alive {
        if let Err(x) = crate::bridge::connect_or_start(socket).await {
            rep.note = Some(format!("daemon not running and could not be started: {x}; QUIC starts with it ({listen})"));
            return;
        }
    } else if st.as_ref().is_some_and(|s| s.reload) {
        let pid = st.as_ref().map(|s| s.pid as i32).unwrap_or(0);
        if pid > 1 {
            tracing::info!(pid, "quic-provision: SIGHUP: reload [quic]");
            unsafe { libc::kill(pid, libc::SIGHUP) };
        }
    } else {
        // an older daemon (no SIGHUP reload): the re-exec upgrade re-reads daemon.toml
        // (handoff only: a restart would end the panes' processes)
        tracing::info!("quic-provision: running daemon predates [quic] reload; re-exec handoff");
        match crate::lifecycle::handoff_only(socket).await {
            Ok(m) => tracing::info!("quic-provision: {m}"),
            Err(x) => {
                rep.note = Some(format!("the running daemon predates live QUIC reload and its re-exec handoff failed ({x}); QUIC starts with its next `mmuxd upgrade`"));
                return;
            }
        }
    }
    let t0 = std::time::Instant::now();
    while t0.elapsed() < wait {
        if listening(&DaemonQuicStatus::read(socket)) {
            rep.listening = true;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rep.note = Some(format!("the daemon did not start QUIC on {listen} within {} ms (see mmuxd.log)", wait.as_millis()));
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
    fn provision_files_is_idempotent_and_keeps_the_users_toml() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("cfg/daemon.toml");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, "# mine\n[restore]\nscrollback = false # keep\n").unwrap();
        let dir = d.path().join("quic");
        let me = Identity::generate("mac").unwrap().fingerprint();
        let req = ProvisionReq { authorize: Some((me, "mac".into())), listen: true, port: 9123, ..Default::default() };
        let a = provision_files(&cfg, &dir, &req).unwrap();
        assert_eq!(a.authorized, Some(true));
        assert_eq!((a.listen.as_deref(), a.port), (Some("[::]:9123"), Some(9123)));
        assert_eq!(a.fingerprint, Identity::load(&dir, "server").unwrap().fingerprint().to_string());
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.starts_with("# mine\n[restore]\nscrollback = false # keep\n"), "user's lines and comments kept:\n{text}");
        assert_eq!(crate::config::DaemonConfig::parse(&text).unwrap().quic.listen.as_deref(), Some("[::]:9123"));
        let auth = std::fs::read(AuthorizedClients::path(&dir)).unwrap();
        // again: nothing changes
        let b = provision_files(&cfg, &dir, &req).unwrap();
        assert_eq!(b.authorized, Some(false));
        assert_eq!((b.fingerprint, b.listen), (a.fingerprint, a.listen));
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), text);
        assert_eq!(std::fs::read(AuthorizedClients::path(&dir)).unwrap(), auth);
        // a listen the user set is kept (another port asked for)
        std::fs::write(&cfg, "[quic]\nlisten = \"100.64.0.7:7000\"\n").unwrap();
        let c = provision_files(&cfg, &dir, &ProvisionReq { listen: true, port: 9123, list: true, ..Default::default() }).unwrap();
        assert_eq!((c.listen.as_deref(), c.port), (Some("100.64.0.7:7000"), Some(7000)));
        assert_eq!(c.clients.unwrap(), vec![ProvisionClient { fingerprint: me.to_string(), label: "mac".into() }]);
        // the host opted out: no listener written
        std::fs::write(&cfg, "[quic]\nprovision = false\n").unwrap();
        let o = provision_files(&cfg, &dir, &ProvisionReq { listen: true, port: 9123, ..Default::default() }).unwrap();
        assert_eq!(o.listen, None);
        assert!(o.note.unwrap().contains("provision = false"));
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "[quic]\nprovision = false\n");
        // revoke; no-listen leaves a missing daemon.toml alone
        let r = provision_files(&d.path().join("none.toml"), &dir, &ProvisionReq { revoke: Some(me), ..Default::default() }).unwrap();
        assert_eq!(r.revoked, Some(true));
        assert!(!d.path().join("none.toml").exists());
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
