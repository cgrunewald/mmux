//! QUIC listener (design.html task H2, §7 Transport, §16 Security).
//!
//! `mmuxd serve --quic <addr>` or daemon.toml `[quic] listen = "<addr>"`
//! (off until provisioned; provisioning writes `tailnet:7787`: the host's
//! Tailscale addresses only, see [`ListenSpec`]). Unpaired certs may pair
//! with a one-time token (`pair.claim`, [`mmux_quic::pairing`]). Each authenticated QUIC connection's single bidi stream
//! is served by [`crate::server::handle_conn`], exactly like a unix-socket
//! connection: same handshake, sessions, resume_seq, rate limits. The
//! unix-socket peer-uid check is replaced by mTLS: the client certificate
//! must be pinned in `authorized_clients` (`mmuxd quic-pair --authorize`).
//! Identity + pins live in [`mmux_quic::default_dir`] (or `[quic] dir`).

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_quic::{
    pairing::{self as mmux_pairing, ClaimLimiter, ClientMeta},
    AuthorizedClients, ClientAuth, Fingerprint, Identity, Listener, QuicError,
};

use crate::daemon::Daemon;

/// TLS handshake + first stream must complete within this.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Bind one QUIC endpoint with the daemon identity in `dir` (created on
/// first use). Clients: `authorized_clients` (re-read per handshake), plus
/// unpaired certs while a pairing token is live (held to `pair.claim`).
pub fn bind(addr: SocketAddr, dir: &Path) -> Result<Listener, QuicError> {
    let id = Identity::load_or_create(dir, "server")?;
    let l = Listener::bind(addr, &id, ClientAuth::Pairing(dir.to_path_buf()))?;
    tracing::info!(addr = %l.local_addr().map(|a| a.to_string()).unwrap_or_default(), fingerprint = %id.fingerprint(), "QUIC listening");
    Ok(l)
}

/// Where the listener binds: daemon.toml `[quic] listen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenSpec {
    /// `"tailnet:<port>"` (what provisioning writes): every Tailscale address
    /// of this host (100.64.0.0/10, fd7a:115c:a1e0::/48), rescanned so a
    /// tailnet that comes up later, changes or goes away is followed. No
    /// tailnet address = no listener (not an error).
    Tailnet(u16),
    /// An explicit `addr:port` (`0.0.0.0:7787`: every interface; the escape
    /// hatch for hosts without Tailscale, `quic_bind` on the Mac).
    Fixed(SocketAddr),
}

impl std::fmt::Display for ListenSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ListenSpec::Tailnet(p) => write!(f, "tailnet:{p}"),
            ListenSpec::Fixed(a) => write!(f, "{a}"),
        }
    }
}

/// `tailnet`, `tailnet:<port>`, or [`parse_listen`]'s forms.
pub fn parse_spec(s: &str) -> Result<ListenSpec, String> {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("tailnet") {
        let p = rest.strip_prefix(':').unwrap_or(rest);
        return if p.is_empty() { Ok(ListenSpec::Tailnet(mmux_quic::DEFAULT_PORT)) } else { p.parse().map(ListenSpec::Tailnet).map_err(|e| format!("QUIC listen {t:?}: {e}")) };
    }
    parse_listen(t).map(ListenSpec::Fixed)
}

/// How often a tailnet listener rescans the interfaces (`$MMUX_QUIC_RESCAN_MS` in tests).
fn rescan_every() -> Duration {
    std::env::var("MMUX_QUIC_RESCAN_MS").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis).unwrap_or(Duration::from_secs(5))
}

/// The daemon's QUIC listeners for one [`ListenSpec`]: binds what it can,
/// retries the rest on every rescan, never takes the daemon down.
pub struct QuicServer {
    daemon: Arc<Daemon>,
    dir: PathBuf,
    spec: Mutex<Option<ListenSpec>>,
    listeners: Mutex<BTreeMap<SocketAddr, Arc<Listener>>>,
    limiter: Arc<ClaimLimiter>,
    /// `<socket>.quic` to refresh when the bound set changes.
    status: Option<PathBuf>,
    stop: tokio::sync::Notify,
}

impl QuicServer {
    /// Bind now (see [`QuicServer::reconcile`]) and keep following `spec`.
    pub fn start(daemon: Arc<Daemon>, dir: PathBuf, spec: Option<ListenSpec>, status_socket: Option<PathBuf>) -> Arc<Self> {
        let s = Arc::new(Self { daemon, dir, spec: Mutex::new(spec), listeners: Mutex::default(), limiter: Arc::new(ClaimLimiter::default()), status: status_socket, stop: tokio::sync::Notify::new() });
        s.reconcile();
        let w = Arc::downgrade(&s);
        tokio::spawn(async move {
            let every = rescan_every();
            loop {
                let Some(s) = w.upgrade() else { return };
                tokio::select! {
                    _ = s.stop.notified() => return,
                    _ = tokio::time::sleep(every) => {}
                }
                s.reconcile();
            }
        });
        s
    }

    pub fn spec(&self) -> Option<ListenSpec> { *self.spec.lock().unwrap() }

    /// SIGHUP: follow a new daemon.toml `[quic] listen`.
    pub fn set_spec(&self, spec: Option<ListenSpec>) {
        if self.spec() != spec {
            tracing::info!(from = ?self.spec().map(|s| s.to_string()), to = ?spec.map(|s| s.to_string()), "QUIC listen changed");
            *self.spec.lock().unwrap() = spec;
        }
        self.reconcile();
    }

    /// The addresses to listen on now.
    fn wanted(&self) -> Vec<SocketAddr> {
        match self.spec() {
            None => Vec::new(),
            Some(ListenSpec::Fixed(a)) => vec![a],
            Some(ListenSpec::Tailnet(p)) => mmux_quic::tailnet::local_tailnet_addrs().into_iter().map(|ip| SocketAddr::new(ip, p)).collect(),
        }
    }

    /// Bind wanted addresses not bound yet, close the ones no longer wanted.
    /// Bind errors are logged and retried on the next rescan.
    pub fn reconcile(&self) {
        let want = self.wanted();
        let mut changed = false;
        {
            let mut ls = self.listeners.lock().unwrap();
            ls.retain(|a, l| {
                let keep = want.contains(a);
                if !keep {
                    tracing::info!(addr = %a, "QUIC: address gone; listener closed");
                    l.close();
                    changed = true;
                }
                keep
            });
            for a in want {
                if ls.contains_key(&a) {
                    continue;
                }
                match bind(a, &self.dir) {
                    Ok(l) => {
                        let l = Arc::new(l);
                        tokio::spawn(serve_listener(self.daemon.clone(), self.dir.clone(), self.limiter.clone(), l.clone()));
                        ls.insert(a, l);
                        changed = true;
                    }
                    Err(e) => tracing::warn!(addr = %a, err = %e, "QUIC: bind failed; retrying on the next rescan"),
                }
            }
        }
        if changed || self.status.is_some() {
            self.write_status();
        }
    }

    /// Bound addresses (actual ports).
    pub fn bound(&self) -> Vec<SocketAddr> { self.listeners.lock().unwrap().values().filter_map(|l| l.local_addr().ok()).collect() }

    pub fn close(&self) {
        self.stop.notify_one();
        for l in std::mem::take(&mut *self.listeners.lock().unwrap()).values() {
            l.close();
        }
    }

    fn write_status(&self) {
        let Some(socket) = &self.status else { return };
        let bound = self.bound();
        let st = DaemonQuicStatus {
            pid: std::process::id(),
            reload: true,
            addr: bound.first().map(|a| a.to_string()),
            addrs: bound.iter().map(|a| a.to_string()).collect(),
            listen: self.spec().map(|s| s.to_string()),
            fingerprint: Identity::load(&self.dir, "server").ok().map(|id| id.fingerprint().to_string()),
        };
        if DaemonQuicStatus::read(socket).as_ref() != Some(&st) {
            st.write(socket);
        }
    }
}

/// Accept loop of one bound address (the listener in tests).
pub async fn serve(daemon: Arc<Daemon>, l: Arc<Listener>, dir: PathBuf) { serve_listener(daemon, dir, Arc::new(ClaimLimiter::default()), l).await }

async fn serve_listener(daemon: Arc<Daemon>, dir: PathBuf, limiter: Arc<ClaimLimiter>, l: Arc<Listener>) {
    while let Some(inc) = l.accept().await {
        let (d, dir, lim) = (daemon.clone(), dir.clone(), limiter.clone());
        tokio::spawn(async move {
            match Listener::handshake(inc, HANDSHAKE_TIMEOUT).await {
                Ok(a) => serve_conn(d, &dir, &lim, a).await,
                Err(e) => tracing::warn!(err = %e, "QUIC handshake failed"),
            }
        });
    }
}

async fn serve_conn(d: Arc<Daemon>, dir: &Path, limiter: &ClaimLimiter, a: mmux_quic::Accepted) {
    let t0 = std::time::Instant::now();
    let (peer, remote) = (a.peer, a.remote);
    let conn = a.stream.connection().clone();
    let io: Box<dyn Io> = if ClientAuth::Pairing(dir.to_path_buf()).authorized(&peer) {
        ClientMeta::seen(dir, &peer);
        Box::new(a.stream)
    } else {
        match pre_auth(&d, dir, limiter, a).await {
            Some(io) => io,
            None => return,
        }
    };
    tracing::info!(peer = %peer, remote = %remote, "QUIC client connected");
    let watch = tokio::spawn(log_migrations(conn, remote));
    crate::server::handle_conn(d, io).await;
    watch.abort();
    tracing::info!(peer = %peer, remote = %remote, dur_ms = t0.elapsed().as_millis() as u64, "QUIC client gone");
}

/// A connection's byte stream (a QUIC stream, possibly behind the bytes the pre-auth read ahead).
pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> Io for T {}

/// How long an unpaired client has to send `pair.claim`.
const CLAIM_WAIT: Duration = Duration::from_secs(10);

/// The restricted state of an unpaired certificate (admitted only while a
/// pairing token is live): the first request must be a valid `pair.claim`;
/// anything else is refused and the connection closed. Returns the stream,
/// now authorized, on success.
async fn pre_auth(d: &Daemon, dir: &Path, limiter: &ClaimLimiter, a: mmux_quic::Accepted) -> Option<Box<dyn Io>> {
    use futures::{SinkExt, StreamExt};
    use mmux_proto::{
        envelope::{Envelope, Response},
        error::{ErrorCode, RpcError},
        frame::{Frame, FrameCodec, FrameKind},
    };
    let (peer, remote) = (a.peer, a.remote);
    let host = d.hostname.clone();
    let conn = a.stream.connection().clone();
    if limiter.limited(remote.ip()) {
        tracing::warn!(host = %host, remote = %remote, peer = %peer, outcome = "rate-limited", "pair.claim: too many failed attempts from this source; dropped");
        conn.close(mmux_quic::quinn::VarInt::from_u32(2), mmux_pairing::TOO_MANY.as_bytes());
        return None;
    }
    let mut fr = tokio_util::codec::Framed::new(a.stream, FrameCodec);
    let first = loop {
        match tokio::time::timeout(CLAIM_WAIT, fr.next()).await {
            Ok(Some(Ok(f))) if f.kind == FrameKind::Ctrl => match f.envelope() {
                Ok(Envelope::Request(r)) => break Some(r),
                _ => continue,
            },
            Ok(Some(Ok(_))) => continue,
            _ => break None,
        }
    };
    let Some(req) = first else {
        limiter.fail(remote.ip());
        tracing::warn!(host = %host, remote = %remote, peer = %peer, outcome = "no-request", "pair.claim: unpaired client sent nothing; closed");
        return None;
    };
    let (resp, ok) = if req.method != mmux_pairing::PAIR_CLAIM {
        limiter.fail(remote.ip());
        tracing::warn!(host = %host, remote = %remote, peer = %peer, method = %req.method, outcome = "not-paired", "QUIC: unpaired client certificate may only call pair.claim; closed");
        (Response::err(req.id, RpcError::new(ErrorCode::PermissionDenied, mmux_pairing::NOT_PAIRED)), None)
    } else {
        let p: mmux_pairing::PairClaimParams = mmux_proto::value::from_params(&req.params).unwrap_or_default();
        match mmux_pairing::PairTokens::claim(dir, &p.token, peer, &p.label) {
            Ok(r) => {
                tracing::info!(host = %host, remote = %remote, peer = %peer, label = %r.label, device = %p.label, outcome = "paired", "pair.claim: device paired");
                let v = mmux_proto::value::to_value(&r).map(|v| Response::ok_raw(req.id, v)).unwrap_or_else(|e| Response::err(req.id, e.to_rpc()));
                (v, Some(()))
            }
            Err(e) => {
                limiter.fail(remote.ip());
                tracing::warn!(host = %host, remote = %remote, peer = %peer, device = %p.label, outcome = e.outcome(), "pair.claim refused");
                (Response::err(req.id, RpcError::new(ErrorCode::PermissionDenied, mmux_pairing::CLAIM_REFUSED)), None)
            }
        }
    };
    let sent = match Frame::ctrl(&Envelope::Response(resp)) {
        Ok(f) => fr.send(f).await.is_ok(),
        Err(_) => false,
    };
    if ok.is_none() || !sent {
        let _ = SinkExt::<Frame>::close(&mut fr).await;
        // let the client read the refusal, then close
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        conn.close(mmux_quic::quinn::VarInt::from_u32(1), b"not paired");
        return None;
    }
    let parts = fr.into_parts();
    Some(Box::new(ReadAhead { buf: parts.read_buf, io: parts.io }))
}

/// `io` with `buf` (bytes already read from it) served first.
struct ReadAhead<S> {
    buf: bytes::BytesMut,
    io: S,
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for ReadAhead<S> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, out: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        if !self.buf.is_empty() {
            let n = self.buf.len().min(out.remaining());
            out.put_slice(&self.buf.split_to(n));
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.io).poll_read(cx, out)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for ReadAhead<S> {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, b: &[u8]) -> std::task::Poll<std::io::Result<usize>> { std::pin::Pin::new(&mut self.io).poll_write(cx, b) }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> { std::pin::Pin::new(&mut self.io).poll_flush(cx) }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> { std::pin::Pin::new(&mut self.io).poll_shutdown(cx) }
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
    /// First bound address while a listener runs.
    pub addr: Option<String>,
    /// Every bound address.
    #[serde(default)]
    pub addrs: Vec<String>,
    /// The `[quic] listen` the daemon follows (`tailnet:7787`, `0.0.0.0:7787`).
    #[serde(default)]
    pub listen: Option<String>,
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

/// Default `[quic] listen` written by `quic-provision`: the host's Tailscale
/// addresses only ([`ListenSpec::Tailnet`]); never every interface unless
/// the client asks (`quic_bind`).
pub fn default_listen(port: u16) -> String { ListenSpec::Tailnet(port).to_string() }

/// One `quic-provision` run (the Mac's automatic QUIC setup, run over ssh;
/// also `mmux quic authorize|revoke|clients|pair-token`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProvisionReq {
    /// Pin this client certificate (fingerprint, label).
    pub authorize: Option<(Fingerprint, String)>,
    /// Unpin by fingerprint (`sha256:…`) or by label (every match).
    pub revoke: Option<String>,
    /// Report the authorized clients.
    pub list: bool,
    /// Enable the listener (daemon.toml `[quic] listen`) when it is unset.
    pub listen: bool,
    /// Port for a newly written `listen` (default 7787).
    pub port: u16,
    /// Explicit bind (`0.0.0.0:7787`, the Mac's `quic_bind`): written even
    /// over an existing `listen`. None = Tailscale only.
    pub bind: Option<String>,
    /// Create a one-time pairing token (label, ttl).
    pub pair_token: Option<(String, Duration)>,
}

pub use mmux_quic::{PairTokenReport, ProvisionClient, ProvisionReport};

/// The authorized clients with their metadata.
pub fn clients(dir: &Path) -> std::io::Result<Vec<ProvisionClient>> {
    let meta = ClientMeta::load(dir);
    Ok(AuthorizedClients::load(&AuthorizedClients::path(dir))?
        .entries
        .iter()
        .map(|(f, l)| {
            let m = meta.get(&f.to_string()).cloned().unwrap_or_default();
            ProvisionClient { fingerprint: f.to_string(), label: l.clone(), paired_at_ms: m.paired_at_ms, last_seen_ms: m.last_seen_ms, via: m.via }
        })
        .collect())
}

/// The host's MagicDNS name, if the `tailscale` CLI is there and answers
/// quickly (`$MMUX_TAILSCALE_CLI`: another path, empty = don't ask).
pub fn magicdns_name() -> Option<String> {
    let cli = std::env::var("MMUX_TAILSCALE_CLI").unwrap_or_else(|_| "tailscale".into());
    if cli.is_empty() {
        return None;
    }
    let mut child = std::process::Command::new(&cli).args(["status", "--json", "--peers=false"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let t0 = std::time::Instant::now();
    while child.try_wait().ok()?.is_none() {
        if t0.elapsed() > Duration::from_secs(2) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut out = Vec::new();
    std::io::Read::read_to_end(child.stdout.as_mut()?, &mut out).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out).ok()?;
    v.get("Self")?.get("DNSName")?.as_str().map(|s| s.trim_end_matches('.').to_owned()).filter(|s| !s.is_empty())
}

/// The file half of `quic-provision`: identity, pins, tokens and daemon.toml
/// (no daemon involved). Idempotent: a second run with the same request
/// changes nothing on disk (a pairing token is new every time, by design).
pub fn provision_files(cfg_path: &Path, dir: &Path, req: &ProvisionReq) -> Result<ProvisionReport, String> {
    let e = |x: std::io::Error| format!("{}: {x}", dir.display());
    let id = Identity::load_or_create(dir, "server").map_err(e)?;
    let auth = AuthorizedClients::path(dir);
    let mut rep = ProvisionReport { fingerprint: id.fingerprint().to_string(), version: crate::VERSION.to_owned(), ..Default::default() };
    if let Some((fp, label)) = &req.authorize {
        let new = AuthorizedClients::authorize(&auth, *fp, label).map_err(e)?;
        if new {
            let at = mmux_pairing::now_ms();
            ClientMeta::update(dir, |m| {
                let c = m.entry(fp.to_string()).or_default();
                c.paired_at_ms = Some(at);
                c.via = Some("provision".into());
            });
        }
        rep.authorized = Some(new);
    }
    if let Some(who) = &req.revoke {
        let fps: Vec<Fingerprint> = match who.parse::<Fingerprint>() {
            Ok(f) => vec![f],
            Err(_) => AuthorizedClients::load(&auth).map_err(e)?.entries.iter().filter(|(_, l)| l == who.trim()).map(|(f, _)| *f).collect(),
        };
        let mut any = false;
        for f in &fps {
            if AuthorizedClients::revoke(&auth, f).map_err(e)? {
                any = true;
                rep.revoked_fps.push(f.to_string());
            }
        }
        ClientMeta::update(dir, |m| fps.iter().for_each(|f| drop(m.remove(&f.to_string()))));
        rep.revoked = Some(any);
    }
    if let Some((label, ttl)) = &req.pair_token {
        let (token, ent) = mmux_pairing::PairTokens::create(dir, label, *ttl, "client").map_err(e)?;
        tracing::info!(label = %ent.label, expires_ms = ent.expires_ms, "quic-provision: pairing token created");
        rep.pair_token = Some(PairTokenReport { token, label: ent.label, expires_ms: ent.expires_ms });
    }
    if req.list {
        rep.clients = Some(clients(dir).map_err(e)?);
    }
    let text = match std::fs::read_to_string(cfg_path) {
        Ok(t) => t,
        Err(x) if x.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(x) => return Err(format!("{}: {x}", cfg_path.display())),
    };
    let cur = crate::config::DaemonConfig::parse(&text).map_err(|x| format!("{}: {x}", cfg_path.display()))?;
    rep.listen = cur.quic.listen.clone().filter(|l| !l.trim().is_empty());
    let want = match &req.bind {
        Some(b) => Some(parse_spec(b)?.to_string()).filter(|w| rep.listen.as_deref().map(|l| parse_spec(l).map(|s| s.to_string()).ok()) != Some(Some(w.clone()))),
        None if rep.listen.is_none() => Some(default_listen(if req.port == 0 { mmux_quic::DEFAULT_PORT } else { req.port })),
        // migration: the first QUIC-by-default release wrote "[::]:<port>" (every interface);
        // move it to the Tailscale addresses (no tailnet → no listener until one appears)
        None => rep.listen.as_deref().and_then(legacy_all_interfaces).map(default_listen),
    };
    if let Some(want) = want.filter(|_| req.listen) {
        if cur.quic.provision == Some(false) {
            rep.note = Some(format!("{}: [quic] provision = false: QUIC stays off on this host", cfg_path.display()));
        } else {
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
            tracing::info!(path = %cfg_path.display(), listen = %want, "quic-provision: set the QUIC listener in daemon.toml");
            rep.listen = Some(want);
        }
    }
    rep.port = rep.listen.as_deref().and_then(|l| parse_spec(l).ok()).map(|s| match s {
        ListenSpec::Tailnet(p) => p,
        ListenSpec::Fixed(a) => a.port(),
    });
    rep.tailnet = mmux_quic::tailnet::local_tailnet_addrs().iter().map(|a| a.to_string()).collect();
    if !rep.tailnet.is_empty() {
        rep.dns_name = magicdns_name();
    }
    Ok(rep)
}

/// `[::]:<port>`: what provisioning wrote before it went Tailscale-only (migrated away).
/// A `0.0.0.0` or explicit address was set by hand or by `quic_bind`, and is kept.
pub fn legacy_all_interfaces(listen: &str) -> Option<u16> {
    match parse_spec(listen).ok()? {
        ListenSpec::Fixed(a) if a.is_ipv6() && a.ip().is_unspecified() && a.port() != 0 => Some(a.port()),
        _ => None,
    }
}

fn norm(l: &str) -> String { parse_spec(l).map(|s| s.to_string()).unwrap_or_else(|_| l.to_owned()) }

/// The daemon half: make the running daemon follow `[quic] listen` without
/// touching its sessions. A daemon with the reload marker ([`status_path`])
/// gets SIGHUP; an older one is moved onto this binary with `mmuxd upgrade`
/// (the re-exec handoff: same pid, panes live); none running is started
/// (`serve --daemonize`, as the bridge would). Waits up to `wait` for the
/// daemon to report the new `listen`; `rep.bound` = what it bound (empty for
/// a tailnet listen on a host without Tailscale: the daemon keeps rescanning).
pub async fn provision_daemon(socket: &Path, rep: &mut ProvisionReport, wait: Duration) {
    let Some(listen) = rep.listen.clone() else { return };
    let want = norm(&listen);
    let applied = |s: &Option<DaemonQuicStatus>| s.as_ref().filter(|s| s.listen.as_deref().map(norm).as_deref() == Some(want.as_str())).map(|s| s.addrs.clone());
    let alive = tokio::net::UnixStream::connect(socket).await.is_ok();
    let st = DaemonQuicStatus::read(socket);
    let done = |rep: &mut ProvisionReport, addrs: Vec<String>| {
        rep.listening = !addrs.is_empty();
        if !rep.listening && want.starts_with("tailnet") {
            rep.note = Some("no Tailscale address on this host: QUIC waits for one (clients use ssh)".into());
        }
        rep.bound = addrs;
    };
    if alive {
        if let Some(addrs) = applied(&st) {
            return done(rep, addrs);
        }
    }
    if !alive {
        if let Err(x) = crate::bridge::connect_or_start(socket).await {
            rep.note = Some(format!("daemon not running and could not be started: {x}; QUIC starts with it ({listen})"));
            return;
        }
    } else if st.as_ref().is_some_and(|s| s.reload && (s.listen.is_some() || s.addr.is_none())) {
        let pid = st.as_ref().map(|s| s.pid as i32).unwrap_or(0);
        if pid > 1 {
            tracing::info!(pid, "quic-provision: SIGHUP: reload [quic]");
            unsafe { libc::kill(pid, libc::SIGHUP) };
        }
    } else {
        // an older daemon (no SIGHUP reload, or one whose SIGHUP can't move a running
        // listener: no `listen` in its status): the re-exec upgrade re-reads daemon.toml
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
        if let Some(addrs) = applied(&DaemonQuicStatus::read(socket)) {
            return done(rep, addrs);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rep.note = Some(format!("the daemon did not pick up QUIC listen {listen} within {} ms (see mmuxd.log)", wait.as_millis()));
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
    fn listen_specs() {
        assert_eq!(parse_spec("tailnet").unwrap(), ListenSpec::Tailnet(mmux_quic::DEFAULT_PORT));
        assert_eq!(parse_spec("tailnet:9").unwrap(), ListenSpec::Tailnet(9));
        assert_eq!(parse_spec("tailnet:9").unwrap().to_string(), "tailnet:9");
        assert_eq!(parse_spec("0.0.0.0:7787").unwrap(), ListenSpec::Fixed("0.0.0.0:7787".parse().unwrap()));
        assert!(parse_spec("tailnet:x").is_err());
        assert!(default_listen(7787).starts_with("tailnet:"), "never every interface by default");
    }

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
        assert_eq!((a.listen.as_deref(), a.port), (Some("tailnet:9123"), Some(9123)), "Tailscale only by default");
        assert_eq!(a.fingerprint, Identity::load(&dir, "server").unwrap().fingerprint().to_string());
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.starts_with("# mine\n[restore]\nscrollback = false # keep\n"), "user's lines and comments kept:\n{text}");
        assert_eq!(crate::config::DaemonConfig::parse(&text).unwrap().quic.listen.as_deref(), Some("tailnet:9123"));
        let auth = std::fs::read(AuthorizedClients::path(&dir)).unwrap();
        // again: nothing changes
        let b = provision_files(&cfg, &dir, &req).unwrap();
        assert_eq!(b.authorized, Some(false));
        assert_eq!((b.fingerprint, b.listen), (a.fingerprint, a.listen));
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), text);
        assert_eq!(std::fs::read(AuthorizedClients::path(&dir)).unwrap(), auth);
        // migration: a host provisioned by the all-interfaces release moves to Tailscale only
        std::fs::write(&cfg, "# mine\n[quic]\nlisten = \"[::]:7787\"\n").unwrap();
        let m = provision_files(&cfg, &dir, &ProvisionReq { listen: true, port: 9123, ..Default::default() }).unwrap();
        assert_eq!((m.listen.as_deref(), m.port), (Some("tailnet:7787"), Some(7787)), "[::] rewritten to the tailnet, same port");
        assert!(std::fs::read_to_string(&cfg).unwrap().starts_with("# mine\n"));
        assert_eq!(legacy_all_interfaces("0.0.0.0:7787"), None, "a hand-set / quic_bind 0.0.0.0 is kept");
        // a listen the user set is kept (another port asked for)
        std::fs::write(&cfg, "[quic]\nlisten = \"100.64.0.7:7000\"\n").unwrap();
        let c = provision_files(&cfg, &dir, &ProvisionReq { listen: true, port: 9123, list: true, ..Default::default() }).unwrap();
        assert_eq!((c.listen.as_deref(), c.port), (Some("100.64.0.7:7000"), Some(7000)));
        let cl = c.clients.unwrap();
        assert_eq!((cl.len(), cl[0].fingerprint.as_str(), cl[0].label.as_str(), cl[0].via.as_deref()), (1, me.to_string().as_str(), "mac", Some("provision")));
        assert!(cl[0].paired_at_ms.is_some());
        // the escape hatch: an explicit bind replaces it (and is idempotent)
        let x = provision_files(&cfg, &dir, &ProvisionReq { listen: true, bind: Some("0.0.0.0:7787".into()), ..Default::default() }).unwrap();
        assert_eq!(x.listen.as_deref(), Some("0.0.0.0:7787"));
        let t = std::fs::read_to_string(&cfg).unwrap();
        provision_files(&cfg, &dir, &ProvisionReq { listen: true, bind: Some("0.0.0.0:7787".into()), ..Default::default() }).unwrap();
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), t);
        // the host opted out: no listener written
        std::fs::write(&cfg, "[quic]\nprovision = false\n").unwrap();
        let o = provision_files(&cfg, &dir, &ProvisionReq { listen: true, port: 9123, ..Default::default() }).unwrap();
        assert_eq!(o.listen, None);
        assert!(o.note.unwrap().contains("provision = false"));
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "[quic]\nprovision = false\n");
        // revoke; no-listen leaves a missing daemon.toml alone
        let r = provision_files(&d.path().join("none.toml"), &dir, &ProvisionReq { revoke: Some("mac".into()), ..Default::default() }).unwrap();
        assert_eq!((r.revoked, r.revoked_fps), (Some(true), vec![me.to_string()]), "revoke by label");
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
