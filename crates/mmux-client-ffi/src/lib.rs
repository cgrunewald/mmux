//! UniFFI bindings for [`mmux_client`] (docs/mobile.md). Swift module
//! `MmuxClient`, Kotlin package `dev.mmux.client`.
//!
//! - Async functions are Swift `async` / Kotlin `suspend`. Work that touches
//!   the network runs on this library's own tokio runtime (2 worker threads);
//!   the caller's executor only awaits it, so any thread/actor may call in.
//!   `next_event` / `next_host_event` are plain channel receives, polled
//!   directly and cancel-safe.
//! - Bytes cross as `Data` (Swift) / `ByteArray` (Kotlin), ids as strings.
//! - [`KeyStore`] is a foreign trait: implement it in Swift (Keychain) or
//!   Kotlin (Android Keystore) to keep the identity out of plain files.

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use mmux_client as mc;
use tokio::sync::Mutex as AsyncMutex;

uniffi::setup_scaffolding!();

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("mmux-client").enable_all().build().expect("tokio runtime"))
}

/// Run `f` on our runtime and await it from the foreign executor.
async fn on_rt<T: Send + 'static>(f: impl std::future::Future<Output = T> + Send + 'static) -> T {
    match rt().spawn(f).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

// ------------------------------------------------------------------ errors

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MmuxError {
    #[error("pairing: {message}")]
    Pairing { message: String },
    #[error("identity: {message}")]
    Identity { message: String },
    /// Not authorized on the host (or the host is not the paired one): pair again.
    #[error("not authorized: {message}")]
    Auth { message: String },
    /// No answer at any address. Tailnet hosts: "is Tailscale connected on this phone?".
    #[error("unreachable: {message}")]
    Unreachable { message: String },
    /// The host refused the pairing token (invalid, expired, already used, rate limited): scan a fresh QR.
    #[error("pairing refused: {message}")]
    Claim { message: String },
    #[error("{code}: {message}")]
    Rpc { code: String, message: String },
    #[error("closed: {message}")]
    Closed { message: String },
    #[error("timed out: {message}")]
    Timeout { message: String },
    #[error("invalid argument: {message}")]
    InvalidArgument { message: String },
}

impl From<mc::Error> for MmuxError {
    fn from(e: mc::Error) -> Self {
        let message = e.to_string();
        match e {
            mc::Error::Pairing(_) => MmuxError::Pairing { message },
            mc::Error::Identity(m) => MmuxError::Identity { message: m },
            mc::Error::Auth(m) => MmuxError::Auth { message: m },
            mc::Error::Unreachable(m) => MmuxError::Unreachable { message: m },
            mc::Error::Claim(m) => MmuxError::Claim { message: m },
            mc::Error::Rpc { code, message } => MmuxError::Rpc { code, message },
            mc::Error::Closed(m) => MmuxError::Closed { message: m },
            mc::Error::Timeout(m) => MmuxError::Timeout { message: m },
        }
    }
}

impl From<mc::PairingError> for MmuxError {
    fn from(e: mc::PairingError) -> Self { MmuxError::Pairing { message: e.to_string() } }
}

fn bad_arg(what: &str, v: &str) -> MmuxError { MmuxError::InvalidArgument { message: format!("{what} {v:?}") } }

// ----------------------------------------------------------------- pairing

/// A paired host: where it is and which daemon certificate to pin. Public
/// data; persist it (with the identity) and pass it to [`connect`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Host {
    pub name: String,
    /// `host:port` candidates, raced when connecting (MagicDNS name, Tailscale IPs).
    pub addrs: Vec<String>,
    /// Daemon certificate fingerprints, `sha256:<hex>`; first = current.
    pub fingerprints: Vec<String>,
}

impl From<mc::HostEndpoint> for Host {
    fn from(e: mc::HostEndpoint) -> Self { Host { name: e.name, addrs: e.addr, fingerprints: e.fp } }
}

impl Host {
    fn endpoint(&self) -> Result<mc::HostEndpoint, MmuxError> {
        let e = mc::HostEndpoint { name: self.name.clone(), addr: self.addrs.clone(), fp: self.fingerprints.clone() };
        e.validate()?;
        Ok(e)
    }
}

/// One host in a scanned QR (the one-time token stays inside [`Pairing`]).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingHost {
    pub host: Host,
    /// When this host's token expires (unix ms).
    pub expires_ms: u64,
}

/// A scanned pairing QR (the Mac's "Pair a phone…" sheet / `mmux pair --qr`).
#[derive(Debug, uniffi::Object)]
pub struct Pairing {
    inner: mc::PairingPayload,
}

#[uniffi::export]
impl Pairing {
    /// Parse and validate a scanned QR / pasted pairing code.
    #[uniffi::constructor]
    pub fn from_qr(payload: String) -> Result<Arc<Self>, MmuxError> { Ok(Arc::new(Pairing { inner: mc::PairingPayload::parse(&payload)? })) }

    /// Device label the Mac suggested ("iPhone").
    pub fn label(&self) -> Option<String> { self.inner.label.clone() }

    pub fn hosts(&self) -> Vec<PairingHost> { self.inner.hosts.iter().map(|h| PairingHost { host: h.endpoint.clone().into(), expires_ms: h.exp }).collect() }

    /// Earliest token expiry (unix ms).
    pub fn expires_ms(&self) -> u64 { self.inner.hosts.iter().map(|h| h.exp).min().unwrap_or(0) }
}

/// Parse and validate a scanned QR (same as `Pairing.fromQr`).
#[uniffi::export]
pub fn parse_pairing(payload: String) -> Result<Arc<Pairing>, MmuxError> { Pairing::from_qr(payload) }

/// One host's result of [`pair`].
#[derive(uniffi::Enum)]
pub enum PairOutcome {
    /// Authorized; the connection is live. Persist `host`.
    Paired { host: Host, connection: Arc<Connection>, fingerprint: String, label: String },
    Failed { host: Host, error: MmuxError },
}

/// Scan and done: for every host in the QR (concurrently) dial it with this
/// phone's certificate, claim the one-time token as `label` (default: the
/// QR's), and keep the connection. One outcome per host, in QR order.
#[uniffi::export]
pub async fn pair(pairing: Arc<Pairing>, identity: Arc<Identity>, label: Option<String>, config: ConnectConfig) -> Vec<PairOutcome> {
    let p = pairing.inner.clone();
    let id = identity.inner.clone();
    let o = options(config);
    let res = on_rt(async move { mc::pair_all(&p, &id, label.as_deref(), o).await }).await;
    match res {
        Err(e) => {
            let e = MmuxError::from(e);
            pairing.inner.hosts.iter().map(|h| PairOutcome::Failed { host: h.endpoint.clone().into(), error: MmuxError::Pairing { message: e.to_string() } }).collect()
        }
        Ok(all) => all
            .into_iter()
            .map(|r| match r.result {
                Ok((c, claimed)) => {
                    let events = AsyncMutex::new(c.events());
                    PairOutcome::Paired { host: r.host.into(), connection: Arc::new(Connection { inner: c, events }), fingerprint: claimed.fingerprint, label: claimed.label }
                }
                Err(e) => PairOutcome::Failed { host: r.host.into(), error: e.into() },
            })
            .collect(),
    }
}

/// This library's version (matches the mmux release it was built from).
#[uniffi::export]
pub fn library_version() -> String { env!("CARGO_PKG_VERSION").to_owned() }

// ---------------------------------------------------------------- identity

/// Certificate + private key blobs to persist.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StoredIdentity {
    pub cert_der: Vec<u8>,
    pub key_pkcs8: Vec<u8>,
}

/// Where the phone's identity lives (implement with Keychain / Android Keystore).
#[uniffi::export(with_foreign)]
pub trait KeyStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredIdentity>, MmuxError>;
    fn save(&self, identity: StoredIdentity) -> Result<(), MmuxError>;
}

struct ForeignStore(Arc<dyn KeyStore>);

impl mc::KeyStore for ForeignStore {
    fn load(&self) -> Result<Option<mc::StoredIdentity>, mc::Error> {
        self.0.load().map(|o| o.map(|s| mc::StoredIdentity { cert_der: s.cert_der, key_pkcs8: s.key_pkcs8 })).map_err(|e| mc::Error::Identity(e.to_string()))
    }
    fn save(&self, id: &mc::StoredIdentity) -> Result<(), mc::Error> {
        self.0.save(StoredIdentity { cert_der: id.cert_der.clone(), key_pkcs8: id.key_pkcs8.clone() }).map_err(|e| mc::Error::Identity(e.to_string()))
    }
}

/// This phone's client identity (private key generated and kept on device).
#[derive(uniffi::Object)]
pub struct Identity {
    inner: mc::ClientIdentity,
}

#[uniffi::export]
impl Identity {
    /// Files in `dir` (0700; key 0600). iOS: Application Support (excluded
    /// from backup); Android: `noBackupFilesDir`.
    #[uniffi::constructor]
    pub fn load_or_create(dir: String, device_name: String) -> Result<Arc<Self>, MmuxError> { Ok(Arc::new(Self { inner: mc::ClientIdentity::in_dir(dir, &device_name)? })) }

    /// Through an app-provided store (Keychain).
    #[uniffi::constructor]
    pub fn with_key_store(store: Arc<dyn KeyStore>, device_name: String) -> Result<Arc<Self>, MmuxError> {
        Ok(Arc::new(Self { inner: mc::ClientIdentity::load_or_create(&ForeignStore(store), &device_name)? }))
    }

    /// `sha256:<hex>`: what `mmux pair --accept` takes.
    pub fn fingerprint(&self) -> String { self.inner.fingerprint().to_string() }
}

// ------------------------------------------------------------------ records

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConnectionState {
    Connecting,
    Connected { daemon_version: String },
    Reconnecting { attempt: u32, reason: String },
    Suspended,
    Failed { reason: String },
    Closed,
}

impl From<mc::ConnectionState> for ConnectionState {
    fn from(s: mc::ConnectionState) -> Self {
        match s {
            mc::ConnectionState::Connecting => Self::Connecting,
            mc::ConnectionState::Connected { daemon_version } => Self::Connected { daemon_version },
            mc::ConnectionState::Reconnecting { attempt, reason } => Self::Reconnecting { attempt, reason },
            mc::ConnectionState::Suspended => Self::Suspended,
            mc::ConnectionState::Failed { reason } => Self::Failed { reason },
            mc::ConnectionState::Closed => Self::Closed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub cwd: String,
    pub pane_ids: Vec<String>,
    pub live: bool,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Agent {
    pub app: String,
    pub label: String,
    /// `working` | `blocked` | `idle` | `done`
    pub state: String,
    /// The "needs you" badge (blocked on a permission prompt / question).
    pub needs_you: bool,
    pub detail: Option<String>,
}

impl From<mc::AgentSummary> for Agent {
    fn from(a: mc::AgentSummary) -> Self { Agent { app: a.app, label: a.label, state: a.state, needs_you: a.needs_you, detail: a.detail } }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Pane {
    pub id: String,
    pub session_id: String,
    pub session_name: String,
    pub title: String,
    pub cwd: String,
    pub program: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub command_running: bool,
    pub last_activity_ms: u64,
    pub agent: Option<Agent>,
}

/// One step for the terminal surface. Order and seq contract: docs/mobile.md.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PaneEvent {
    /// Reset the Ghostty terminal (cols×rows), then feed `bytes`.
    Snapshot { bytes: Vec<u8>, seq: u64, cols: u16, rows: u16 },
    /// Feed `bytes` (contiguous with the previous event).
    Data { bytes: Vec<u8>, seq: u64 },
    Reconnecting { reason: String },
    Reconnected { resumed: bool },
    InputDropped { bytes: u64 },
    Exited { code: Option<i32>, signal: Option<i32> },
    Detached { reason: String },
    Failed { reason: String },
}

impl From<mc::PaneEvent> for PaneEvent {
    fn from(e: mc::PaneEvent) -> Self {
        match e {
            mc::PaneEvent::Snapshot { bytes, seq, cols, rows } => Self::Snapshot { bytes, seq, cols, rows },
            mc::PaneEvent::Data { bytes, seq } => Self::Data { bytes, seq },
            mc::PaneEvent::Reconnecting { reason } => Self::Reconnecting { reason },
            mc::PaneEvent::Reconnected { resumed } => Self::Reconnected { resumed },
            mc::PaneEvent::InputDropped { bytes } => Self::InputDropped { bytes },
            mc::PaneEvent::Exited { code, signal } => Self::Exited { code, signal },
            mc::PaneEvent::Detached { reason } => Self::Detached { reason },
            mc::PaneEvent::Failed { reason } => Self::Failed { reason },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum HostEvent {
    State { state: ConnectionState },
    /// Re-read `sessions()` / `panes()`.
    ListChanged,
    PaneTitle { pane_id: String, title: String },
    PaneCwd { pane_id: String, cwd: String },
    PaneExited { pane_id: String, code: Option<i32>, signal: Option<i32> },
    Agent { pane_id: String, agent: Option<Agent> },
    Bell { pane_id: String },
}

impl From<mc::HostEvent> for HostEvent {
    fn from(e: mc::HostEvent) -> Self {
        match e {
            mc::HostEvent::State(s) => Self::State { state: s.into() },
            mc::HostEvent::ListChanged => Self::ListChanged,
            mc::HostEvent::PaneTitle { pane, title } => Self::PaneTitle { pane_id: pane.to_string(), title },
            mc::HostEvent::PaneCwd { pane, cwd } => Self::PaneCwd { pane_id: pane.to_string(), cwd },
            mc::HostEvent::PaneExited { pane, code, signal } => Self::PaneExited { pane_id: pane.to_string(), code, signal },
            mc::HostEvent::Agent { pane, agent } => Self::Agent { pane_id: pane.to_string(), agent: agent.map(Into::into) },
            mc::HostEvent::Bell { pane } => Self::Bell { pane_id: pane.to_string() },
        }
    }
}

/// Options for [`connect`]; `None` = default.
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct ConnectConfig {
    /// Shown on the host (`client.list`), e.g. the device name.
    pub client_name: String,
    pub connect_timeout_ms: Option<u64>,
    pub call_timeout_ms: Option<u64>,
}

// -------------------------------------------------------------- connection

fn options(config: ConnectConfig) -> mc::ConnectOptions {
    let mut o = mc::ConnectOptions::default();
    if !config.client_name.is_empty() {
        o.client_name = config.client_name;
    }
    if let Some(ms) = config.connect_timeout_ms {
        o.connect_timeout = Duration::from_millis(ms);
    }
    if let Some(ms) = config.call_timeout_ms {
        o.call_timeout = Duration::from_millis(ms);
    }
    o
}

/// Dial a paired host. `Auth` error: not (or no longer) authorized: pair again.
#[uniffi::export]
pub async fn connect(host: Host, identity: Arc<Identity>, config: ConnectConfig) -> Result<Arc<Connection>, MmuxError> {
    let e = host.endpoint()?;
    let id = identity.inner.clone();
    let o = options(config);
    let conn = on_rt(async move { mc::Connection::connect(&e, &id, o).await }).await?;
    let events = AsyncMutex::new(conn.events());
    Ok(Arc::new(Connection { inner: conn, events }))
}

#[derive(uniffi::Object)]
pub struct Connection {
    inner: mc::Connection,
    events: AsyncMutex<tokio::sync::broadcast::Receiver<mc::HostEvent>>,
}

fn parse_pane(s: &str) -> Result<mc::PaneId, MmuxError> { s.parse().map_err(|_| bad_arg("pane id", s)) }

#[uniffi::export]
impl Connection {
    pub fn host_name(&self) -> String { self.inner.host_name().to_owned() }

    pub fn state(&self) -> ConnectionState { self.inner.state().into() }

    // Sync calls arrive on the app's threads: enter our runtime (quinn's
    // rebind/close need a reactor).

    /// Reachability changed (NWPathMonitor / ConnectivityManager): migrate or redial now.
    pub fn network_changed(&self) {
        let _rt = rt().enter();
        self.inner.network_changed()
    }

    /// App entering the background: close the socket, hold reconnects.
    pub fn suspend(&self) {
        let _rt = rt().enter();
        self.inner.suspend()
    }

    /// Foreground: reconnect now; attached panes resume from their seq.
    pub fn resume(&self) {
        let _rt = rt().enter();
        self.inner.resume()
    }

    pub fn close(&self) {
        let _rt = rt().enter();
        self.inner.close()
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, MmuxError> {
        let c = self.inner.clone();
        let v = on_rt(async move { c.sessions().await }).await?;
        Ok(v.into_iter()
            .map(|s| Session { id: s.id.to_string(), name: s.name, cwd: s.cwd, pane_ids: s.panes.iter().map(|p| p.to_string()).collect(), live: s.live, created_at_ms: s.created_at })
            .collect())
    }

    pub async fn panes(&self) -> Result<Vec<Pane>, MmuxError> {
        let c = self.inner.clone();
        let v = on_rt(async move { c.panes().await }).await?;
        Ok(v.into_iter()
            .map(|p| Pane {
                id: p.id.to_string(),
                session_id: p.session.to_string(),
                session_name: p.session_name,
                title: p.title,
                cwd: p.cwd,
                program: p.program,
                cols: p.cols,
                rows: p.rows,
                exited: p.exited,
                exit_code: p.exit_code,
                command_running: p.command_running,
                last_activity_ms: p.last_activity,
                agent: p.agent.map(Into::into),
            })
            .collect())
    }

    /// Attach at the surface's grid size; first event is a Snapshot.
    pub async fn attach(&self, pane_id: String, cols: u16, rows: u16) -> Result<Arc<PaneStream>, MmuxError> {
        let pane = parse_pane(&pane_id)?;
        let c = self.inner.clone();
        let s = on_rt(async move { c.attach(pane, cols, rows).await }).await?;
        Ok(Arc::new(PaneStream { inner: Arc::new(s) }))
    }

    /// New session with a shell, attached (starts with an empty Snapshot).
    pub async fn create_session(&self, name: String, cols: u16, rows: u16, cwd: Option<String>) -> Result<Arc<PaneStream>, MmuxError> {
        let c = self.inner.clone();
        let (_, s) = on_rt(async move { c.create_session(&name, cols, rows, cwd, None).await }).await?;
        Ok(Arc::new(PaneStream { inner: Arc::new(s) }))
    }

    /// Next host event; `None` once the connection is closed. Cancel-safe,
    /// one consumer (polled directly, like [`PaneStream::next_event`]).
    pub async fn next_host_event(&self) -> Option<HostEvent> {
        use tokio::sync::broadcast::error::RecvError;
        let mut rx = self.events.lock().await;
        match rx.recv().await {
            Ok(e) => Some(e.into()),
            // missed some: tell the app to re-list
            Err(RecvError::Lagged(_)) => Some(HostEvent::ListChanged),
            Err(RecvError::Closed) => None,
        }
    }
}

/// The last reference may go away on any app thread: tear down inside the runtime.
impl Drop for Connection {
    fn drop(&mut self) {
        let _rt = rt().enter();
        self.inner.close();
    }
}

#[derive(uniffi::Object)]
pub struct PaneStream {
    inner: Arc<mc::PaneStream>,
}

#[uniffi::export]
impl PaneStream {
    pub fn pane_id(&self) -> String { self.inner.pane_id().to_string() }

    /// Next event; `None` after the stream's last event. Polled directly on
    /// the caller's executor (channel receive: no runtime needed, cancel-safe:
    /// a cancelled Task loses no event). One consumer per stream.
    pub async fn next_event(&self) -> Option<PaneEvent> { self.inner.next().await.map(Into::into) }

    /// Bytes from Ghostty's key encoder / paste.
    pub async fn input(&self, bytes: Vec<u8>) -> Result<(), MmuxError> {
        let s = self.inner.clone();
        Ok(on_rt(async move { s.input(&bytes).await }).await?)
    }

    pub async fn resize(&self, cols: u16, rows: u16) -> Result<(), MmuxError> {
        let s = self.inner.clone();
        Ok(on_rt(async move { s.resize(cols, rows).await }).await?)
    }

    pub async fn detach(&self) -> Result<(), MmuxError> {
        let s = self.inner.clone();
        Ok(on_rt(async move { s.detach().await }).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_parse_and_hosts() {
        let fp = "sha256:".to_owned() + &"ab".repeat(32);
        let host = mc::PairHost { endpoint: mc::HostEndpoint { name: "atlas".into(), addr: vec!["atlas.tail1.ts.net:7787".into()], fp: vec![fp.clone()] }, token: "A".repeat(43), exp: 1_800_000_000_000 };
        let uri = mc::PairingPayload::new(Some("iPhone"), vec![host]).to_uri();
        let p = Pairing::from_qr(uri).unwrap();
        assert_eq!(p.label().as_deref(), Some("iPhone"));
        let hs = p.hosts();
        assert_eq!((hs[0].host.name.as_str(), hs[0].host.fingerprints.as_slice(), hs[0].expires_ms), ("atlas", &[fp][..], 1_800_000_000_000));
        assert_eq!(p.expires_ms(), 1_800_000_000_000);
        assert!(hs[0].host.endpoint().is_ok());
        assert!(matches!(parse_pairing("{\"v\":9}".into()), Err(MmuxError::Pairing { .. })));
        let bad = Host { name: "x".into(), addrs: vec![], fingerprints: vec![] };
        assert!(matches!(bad.endpoint(), Err(MmuxError::Pairing { .. })));
    }
}
