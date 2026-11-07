//! Accept mode (CONTRACTS §0 planner 2–3, §5.2, §9.8 `[[hub]]`; bead f21): a
//! hub is a [`Relay`] whose [`Nodes`] are the daemons that dialed in over
//! authenticated link sessions.
//!
//! ```text
//!  WsListener ─► SessionServer (RosterAuth) ─► accept() ─► AcceptNodes::on_session
//!                                                 │  new node: HostConn(AcceptedConnector) per node, link_kind = Ws
//!                                                 │  known node (resume lost / redial): stream handed to its
//!                                                 │  connector, the HostConn reconnects onto it (same HostConn)
//!                                                 └► Relay::start(AcceptNodes, .., hub node) ── relay.attach ─► daemon
//!  hub box daemon (unix socket, LocalConnector) = local() node
//!     fleet.docs / fleet.get ─► verify (fleet key pinned by that daemon) ─► Relay::set_fleet + RosterAuth
//!     (again on its `fleet.docs` events and every `docs_poll`)
//! ```
//!
//! The dialing daemon serves the mmux protocol (`handle_conn`) on its session
//! stream; the hub drives it with an ordinary [`HostConn`] whose connector
//! yields that stream. A node whose stream ended and that does not dial again
//! within [`HubOpts::grace`] is dropped (its HostConn closed, its tasks gone).

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use mmux_core::{
    conn::{Backoff, ConnState, ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, Class, Connector, DynConnector, Failure, Need, Output, Stream, Ui},
};
use mmux_fleet::{
    signed::{decode_body, verify_doc},
    AuthKind, DocKind, FleetPolicy, NetworkConfig, Placement, PublicKey, Roster, SignedDoc,
};
use mmux_link::{
    session::{Accepted, AuthAttempt, Authenticator, SessionOpts, SessionServer},
    ws::{ServerTls, WsListener},
    LinkListener, SessionStream,
};
use mmux_proto::{
    events::Topic,
    fleet::{m as fm, t as ft, FleetGetParams},
    methods::{m, Empty},
};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{watch, Notify},
    task::AbortHandle,
};

use crate::{
    fleet::FleetDocs,
    nodes::{LinkKind, Nodes},
    Relay, RelayConfig,
};

/// Env var naming the token hash file (one hex sha256 per line) for `auth.kind = "token"` fabrics.
pub const TOKENS_ENV: &str = "MMUX_HUB_TOKENS_FILE";
/// `Failure::stage` of an [`AcceptedConnector`] whose node is gone (classified Fatal).
const STAGE_GONE: &str = "link-gone";

// ------------------------------------------------------------------ connector

/// Where accepted session streams wait for a node's HostConn.
struct Slot {
    pending: Mutex<Option<(String /* session */, SessionStream)>>,
    notify: Notify,
    /// The node was dropped: no stream will come.
    gone: AtomicBool,
}

impl Slot {
    fn new() -> Arc<Slot> { Arc::new(Slot { pending: Mutex::new(None), notify: Notify::new(), gone: AtomicBool::new(false) }) }

    fn offer(&self, session: String, s: SessionStream) {
        *self.pending.lock().unwrap() = Some((session, s)); // an older unclaimed stream is dropped (bye)
        self.notify.notify_one();
    }

    fn take(&self) -> Option<(String, SessionStream)> { self.pending.lock().unwrap().take() }

    fn close(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }
}

/// The connector of an accepted node: `open_stream` yields the node's newest
/// session stream (waiting up to `grace` for the daemon to dial again). Not
/// remote (no bootstrap), never execs.
pub struct AcceptedConnector {
    node: String,
    remote: String,
    slot: Arc<Slot>,
    grace: Duration,
}

#[async_trait]
impl Connector for AcceptedConnector {
    fn kind(&self) -> &'static str { "link" }

    async fn prepare(&self, _ui: &Ui, _need: Need) -> Result<(), Failure> { Ok(()) }

    async fn exec(&self, _argv: &[&str], _stdin: Option<Bytes>) -> Result<Output, Failure> {
        Err(Failure::new(STAGE_GONE, format!("{}: a linked node runs no commands from the hub", self.node)))
    }

    async fn open_stream(&self, _ui: &Ui) -> Result<Stream, Failure> {
        let deadline = tokio::time::Instant::now() + self.grace;
        loop {
            let wait = self.slot.notify.notified();
            if let Some((session, s)) = self.slot.take() {
                return Ok(Stream::new(Box::new(s), format!("link {} from {} session {}", self.node, self.remote, &session[..session.len().min(8)])));
            }
            if self.slot.gone.load(Ordering::SeqCst) {
                return Err(Failure::new(STAGE_GONE, format!("{}: node dropped", self.node)));
            }
            if tokio::time::timeout_at(deadline, wait).await.is_err() {
                return Err(Failure::new(STAGE_GONE, format!("{}: did not dial again within {} ms", self.node, self.grace.as_millis())));
            }
        }
    }

    fn classify(&self, f: &Failure) -> Class {
        if f.stage == STAGE_GONE {
            Class::Fatal
        } else {
            Class::Retry
        }
    }

    fn remote(&self) -> bool { false }

    async fn restart_daemon(&self) -> Result<Output, Failure> { Err(Failure::new(STAGE_GONE, "a linked daemon cannot be restarted from the hub")) }
}

// ------------------------------------------------------------------ nodes

/// Timers of an accept-mode hub (tests shrink them).
#[derive(Debug, Clone)]
pub struct HubOpts {
    /// Session timers (heartbeat, handshake, resume window).
    pub session: SessionOpts,
    /// How long a node whose stream ended may take to dial again before it is dropped.
    pub grace: Duration,
    /// HostConn reconnect backoff (min, max) onto a new stream.
    pub backoff: (Duration, Duration),
    /// Re-read the local daemon's fleet docs this often (besides its `fleet.docs` events).
    pub docs_poll: Duration,
    /// relay.toml rules in force from the start (before any node attaches); the
    /// signed fleet policy comes with the docs.
    pub relay: RelayConfig,
}

impl Default for HubOpts {
    fn default() -> Self {
        Self { session: SessionOpts::default(), grace: Duration::from_secs(60), backoff: (Duration::from_millis(20), Duration::from_millis(500)), docs_poll: Duration::from_secs(10), relay: RelayConfig::default() }
    }
}

struct Entry {
    conn: Option<HostConn>,
    kind: LinkKind,
    /// `None` for hand-inserted nodes (the local daemon).
    slot: Option<Arc<Slot>>,
    gen: u64,
}

/// The nodes of an accept-mode hub.
#[derive(Clone)]
pub struct AcceptNodes {
    inner: Arc<AcceptInner>,
}

struct AcceptInner {
    nodes: Mutex<BTreeMap<String, Entry>>,
    local: Mutex<Option<String>>,
    gen: watch::Sender<u64>,
    next: AtomicU64,
    /// HostConns created for accepted nodes (a redial reuses the node's HostConn).
    created: AtomicU64,
    opts: Mutex<HubOpts>,
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Default for AcceptNodes {
    fn default() -> Self { Self::new() }
}

impl AcceptNodes {
    pub fn new() -> AcceptNodes { Self::with_opts(HubOpts::default()) }

    pub fn with_opts(opts: HubOpts) -> AcceptNodes {
        AcceptNodes {
            inner: Arc::new(AcceptInner {
                nodes: Mutex::new(BTreeMap::new()),
                local: Mutex::new(None),
                gen: watch::channel(0).0,
                next: AtomicU64::new(1),
                created: AtomicU64::new(0),
                opts: Mutex::new(opts),
                tasks: Mutex::new(Vec::new()),
            }),
        }
    }

    fn bump(&self) { self.inner.gen.send_modify(|g| *g += 1); }

    /// Add a node by hand (the hub box's own daemon); replaces any entry.
    pub fn insert(&self, name: &str, conn: HostConn, kind: LinkKind) {
        let gen = self.inner.next.fetch_add(1, Ordering::SeqCst);
        let old = self.inner.nodes.lock().unwrap().insert(name.to_owned(), Entry { conn: Some(conn), kind, slot: None, gen });
        if let Some(old) = old {
            close_entry(old);
        }
        self.bump();
    }

    /// Forget node `name` and close its connection.
    pub fn remove(&self, name: &str) {
        let old = self.inner.nodes.lock().unwrap().remove(name);
        if let Some(old) = old {
            close_entry(old);
            self.bump();
        }
    }

    /// The hub box's own daemon.
    pub fn set_local(&self, name: &str) {
        *self.inner.local.lock().unwrap() = (!name.is_empty()).then(|| name.to_owned());
        self.bump();
    }

    /// HostConns created for accepted nodes so far (redials reuse them).
    pub fn conns_created(&self) -> u64 { self.inner.created.load(Ordering::SeqCst) }

    /// Close every node (bye on each session) and stop the watchers.
    pub fn close_all(&self) {
        let all: Vec<Entry> = std::mem::take(&mut *self.inner.nodes.lock().unwrap()).into_values().collect();
        for e in all {
            close_entry(e);
        }
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.bump();
    }

    fn spawn(&self, f: impl std::future::Future<Output = ()> + Send + 'static) {
        let h = tokio::spawn(f).abort_handle();
        let mut t = self.inner.tasks.lock().unwrap();
        t.retain(|h| !h.is_finished());
        t.push(h);
    }

    /// A new authenticated session for `acc.node`: hand it to the node's
    /// HostConn (it reconnects onto it), or create the HostConn.
    pub fn on_session(&self, acc: Accepted, stream: SessionStream) {
        let mut nodes = self.inner.nodes.lock().unwrap();
        if let Some(e) = nodes.get(&acc.node) {
            if let Some(slot) = &e.slot {
                let failed = e.conn.as_ref().is_some_and(|c| matches!(*c.state().borrow(), ConnState::Failed(_) | ConnState::Closed));
                if !failed && !slot.gone.load(Ordering::SeqCst) {
                    // The daemon dialed a new session (old one lost or replaced):
                    // end the client on the old stream first, then offer the new one.
                    if let Some(c) = e.conn.as_ref().and_then(HostConn::client) {
                        c.shutdown("replaced by a new link session");
                    }
                    slot.offer(acc.session, stream);
                    return;
                }
            }
        }
        // new node (or a dead / hand-inserted entry): a fresh HostConn
        let gen = self.inner.next.fetch_add(1, Ordering::SeqCst);
        let slot = Slot::new();
        slot.offer(acc.session.clone(), stream);
        if let Some(old) = nodes.insert(acc.node.clone(), Entry { conn: None, kind: LinkKind::Ws, slot: Some(slot.clone()), gen }) {
            close_entry(old);
        }
        drop(nodes);
        let me = self.clone();
        self.spawn(async move { me.run_node(acc, slot, gen).await });
    }

    /// Connect the node's HostConn, publish it, watch it until it fails; then drop the node.
    async fn run_node(self, acc: Accepted, slot: Arc<Slot>, gen: u64) {
        let opts = self.inner.opts.lock().unwrap().clone();
        let connector: DynConnector = Arc::new(AcceptedConnector { node: acc.node.clone(), remote: acc.remote.clone(), slot: slot.clone(), grace: opts.grace });
        let copts = ConnectOpts {
            client_name: "mmux-hub".into(),
            bootstrap: None,
            initial_attempts: 1,
            reconnect: true,
            handshake_timeout: opts.session.handshake.max(Duration::from_secs(1)),
            backoff: Backoff::new(opts.backoff.0, opts.backoff.1),
            healthy_after: Duration::from_secs(1),
            ..Default::default()
        };
        let ui: Ui = Arc::new(NullUi);
        let conn = match HostConn::connect(&acc.node, connector, ui, copts).await {
            Ok(c) => c,
            Err(f) => {
                tracing::warn!(node = %acc.node, "hub: mmux handshake over the link failed: {f}");
                self.drop_node(&acc.node, gen, &slot);
                return;
            }
        };
        self.inner.created.fetch_add(1, Ordering::SeqCst);
        let mut state = conn.state();
        {
            let mut nodes = self.inner.nodes.lock().unwrap();
            match nodes.get_mut(&acc.node) {
                Some(e) if e.gen == gen => e.conn = Some(conn.clone()),
                _ => {
                    drop(nodes);
                    conn.close();
                    return;
                }
            }
        }
        tracing::info!(node = %acc.node, remote = %acc.remote, "hub: node linked");
        self.bump();
        loop {
            if matches!(*state.borrow_and_update(), ConnState::Failed(_) | ConnState::Closed) {
                break;
            }
            if state.changed().await.is_err() {
                break;
            }
        }
        tracing::info!(node = %acc.node, "hub: node dropped");
        self.drop_node(&acc.node, gen, &slot);
    }

    /// Remove `node` if it is still generation `gen`; a stream that arrived
    /// meanwhile starts a fresh HostConn.
    fn drop_node(&self, node: &str, gen: u64, slot: &Arc<Slot>) {
        let removed = {
            let mut nodes = self.inner.nodes.lock().unwrap();
            if nodes.get(node).is_some_and(|e| e.gen == gen) {
                nodes.remove(node)
            } else {
                None
            }
        };
        slot.close();
        let late = slot.take();
        if let Some(e) = removed {
            close_entry(e);
            self.bump();
        }
        if let Some((session, stream)) = late {
            self.on_session(Accepted { node: node.to_owned(), session, ..Default::default() }, stream);
        }
    }
}

fn close_entry(e: Entry) {
    if let Some(s) = &e.slot {
        s.close();
        drop(s.take());
    }
    if let Some(c) = e.conn {
        c.close();
    }
}

impl Nodes for AcceptNodes {
    fn get(&self, name: &str) -> Option<HostConn> { self.inner.nodes.lock().unwrap().get(name).and_then(|e| e.conn.clone()) }
    fn names(&self) -> Vec<String> { self.inner.nodes.lock().unwrap().iter().filter(|(_, e)| e.conn.is_some()).map(|(n, _)| n.clone()).collect() }
    fn local(&self) -> Option<String> { self.inner.local.lock().unwrap().clone() }
    fn changed(&self) -> watch::Receiver<u64> { self.inner.gen.subscribe() }
    fn link_kind(&self, name: &str) -> LinkKind { self.inner.nodes.lock().unwrap().get(name).map_or(LinkKind::Ws, |e| e.kind) }
}

// ------------------------------------------------------------------ auth

/// What [`RosterAuth`] checks against (refreshed with the fleet docs).
#[derive(Debug, Clone, Default)]
struct AuthState {
    roster: Option<Roster>,
    network: Option<NetworkConfig>,
    /// The hub's own node (never accepted as a dialer).
    hub_node: String,
}

/// The hub's [`Authenticator`] (CONTRACTS §5.2.1): the dialer must be in the
/// signed roster and a member of the hub's fabric, and its `proof` must verify
/// with **its own** roster key; on `auth.kind = "token"` fabrics the bearer
/// token's sha256 must match a line of the tokens file (constant time).
/// Tokens are never logged or put in an error.
#[derive(Clone)]
pub struct RosterAuth {
    fabric: String,
    tokens_file: Option<PathBuf>,
    state: Arc<RwLock<AuthState>>,
}

impl RosterAuth {
    /// `tokens_file`: `None` = `$MMUX_HUB_TOKENS_FILE` (read at each check, so rotation needs no restart).
    pub fn new(fabric: &str, tokens_file: Option<PathBuf>) -> RosterAuth {
        let tokens_file = tokens_file.or_else(|| std::env::var_os(TOKENS_ENV).map(PathBuf::from));
        RosterAuth { fabric: fabric.to_owned(), tokens_file, state: Arc::new(RwLock::new(AuthState::default())) }
    }

    /// New fleet docs (roster + network).
    pub fn set_docs(&self, docs: &FleetDocs) {
        let mut s = self.state.write().unwrap();
        s.roster = docs.roster.as_ref().map(|(_, r)| r.clone());
        s.network = docs.network.as_ref().map(|(_, n)| n.clone());
    }

    pub fn set_hub_node(&self, node: &str) { self.state.write().unwrap().hub_node = node.to_owned(); }

    fn token_ok(&self, token: Option<&str>) -> Result<(), String> {
        let Some(token) = token.filter(|t| !t.is_empty()) else { return Err("token required".into()) };
        let Some(path) = &self.tokens_file else { return Err(format!("token fabric but no tokens file (${TOKENS_ENV})")) };
        let text = std::fs::read_to_string(path).map_err(|e| format!("tokens file {}: {e}", path.display()))?;
        let want: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let mut ok = 0u8;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            if let Some(h) = parse_hex32(line) {
                ok |= ct_eq(&h, &want);
            }
        }
        if ok == 1 {
            Ok(())
        } else {
            Err("bad token".into())
        }
    }
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.strip_prefix("sha256:").unwrap_or(s);
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// 1 if equal, 0 otherwise; no early exit.
fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> u8 {
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    // diff == 0 → 1, without a data-dependent branch
    (((diff as u16).wrapping_sub(1) >> 8) & 1) as u8
}

impl Authenticator for RosterAuth {
    fn verify(&self, a: &AuthAttempt) -> Result<(), String> {
        if a.fabric != self.fabric {
            return Err(format!("this hub serves fabric {:?}, not {:?}", self.fabric, a.fabric));
        }
        let s = self.state.read().unwrap().clone();
        if a.node.is_empty() || a.node == s.hub_node {
            return Err(format!("node {:?} may not dial this hub", a.node));
        }
        let Some(roster) = &s.roster else { return Err("hub holds no roster yet".into()) };
        let Some(key) = roster.key_of(&a.node) else { return Err(format!("{}: {} is not in the roster", mmux_proto::fleet::reason::NOT_IN_ROSTER, a.node)) };
        let Some(net) = &s.network else { return Err("hub holds no network doc yet".into()) };
        let topo = mmux_fleet::Topology::build(net, roster);
        let member = topo.members(&self.fabric).contains(&a.node) || topo.links_for(&a.node).iter().any(|l| l.fabric == self.fabric);
        if !member {
            return Err(format!("{} is not a member of fabric {}", a.node, self.fabric));
        }
        // The proof must verify with the CLAIMED node's own key (impersonation).
        key.verify(&a.transcript, &a.sig).map_err(|_| "bad signature".to_string())?;
        let kind = net.fabric.iter().find(|f| f.name == self.fabric).map(|f| f.auth.kind).unwrap_or_default();
        if kind == AuthKind::Token {
            self.token_ok(a.token.as_deref())?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ fleet docs

/// Read and verify the fleet docs the local daemon holds. The fleet key is
/// the roster's, checked against the fingerprint the daemon pinned.
pub async fn load_docs(conn: &HostConn) -> Result<FleetDocs, String> {
    let held = conn.call::<fm::FleetDocs>(&Empty {}).await.map_err(|e| format!("fleet.docs: {e}"))?;
    let Some(pin) = held.fleet else { return Ok(FleetDocs::default()) };
    let get = |kind: DocKind| async move {
        let r = conn.call::<fm::FleetGet>(&FleetGetParams { kind: kind.as_str().into() }).await.map_err(|e| format!("fleet.get {}: {e}", kind.as_str()))?;
        r.doc.map(SignedDoc::try_from).transpose().map_err(|e| format!("fleet.get {}: {e}", kind.as_str()))
    };
    let Some(rdoc) = get(DocKind::Roster).await? else { return Ok(FleetDocs::default()) };
    let unverified: Roster = decode_body(&rdoc.body).map_err(|e| format!("roster: {e}"))?;
    let key = PublicKey(unverified.fleet.clone());
    if key.fingerprint() != pin {
        return Err(format!("roster fleet key {} is not the pinned {pin}", key.fingerprint()));
    }
    let roster: Roster = verify_doc(&rdoc, &key).map_err(|e| format!("roster: {e}"))?;
    let mut docs = FleetDocs { fleet_pub: key.0.clone(), roster: Some((rdoc.version, roster)), ..Default::default() };
    if let Some(d) = get(DocKind::Policy).await? {
        docs.policy = Some((d.version, verify_doc::<FleetPolicy>(&d, &key).map_err(|e| format!("policy: {e}"))?));
    }
    if let Some(d) = get(DocKind::Placement).await? {
        docs.placement = Some((d.version, verify_doc::<Placement>(&d, &key).map_err(|e| format!("placement: {e}"))?));
    }
    if let Some(d) = get(DocKind::Network).await? {
        docs.network = Some((d.version, verify_doc::<NetworkConfig>(&d, &key).map_err(|e| format!("network: {e}"))?));
    }
    Ok(docs)
}

// ------------------------------------------------------------------ hub

/// TLS of the hub listener.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HubTls {
    Files {
        cert: PathBuf,
        key: PathBuf,
    },
    /// rcgen self-signed, persisted in this dir.
    SelfSigned(PathBuf),
    /// `ws://` (loopback tests only).
    #[default]
    Plain,
}

/// `mmux hub run` / `[[hub]]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HubConfig {
    pub fabric: String,
    /// `wss://0.0.0.0:8443/bus`.
    pub listen: String,
    pub tls: HubTls,
    /// The hub box's own daemon socket (`None` = the default socket lookup).
    pub local_socket: Option<PathBuf>,
    pub state_dir: PathBuf,
    /// The hub's node name; `""` = the fabric's hub node in the network doc, else the local daemon's hostname.
    pub node: String,
    /// Token hashes file; `None` = `$MMUX_HUB_TOKENS_FILE`.
    pub tokens_file: Option<PathBuf>,
}

/// A running hub.
pub struct Hub {
    pub relay: Relay,
    pub nodes: AcceptNodes,
    /// The bound URL (`wss://127.0.0.1:54321/bus`).
    pub url: String,
    /// The cert pin (`sha256:<hex>`), if TLS.
    pub fingerprint: Option<String>,
    /// The hub's own node name.
    pub node: String,
    pub auth: RosterAuth,
    server: Mutex<Option<Arc<SessionServer>>>,
    tasks: Mutex<Vec<AbortHandle>>,
}

/// Starting a hub failed.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("not implemented yet ({0})")]
    NotImplemented(&'static str),
    #[error("{0}")]
    Other(String),
}

impl Hub {
    /// Bind the listener and start routing. Must be called inside a tokio runtime.
    pub async fn start(cfg: HubConfig) -> Result<Hub, HubError> { Self::start_with(cfg, HubOpts::default()).await }

    /// [`Hub::start`] with explicit timers.
    pub async fn start_with(cfg: HubConfig, opts: HubOpts) -> Result<Hub, HubError> {
        let err = |m: String| HubError::Other(m);
        if cfg.fabric.is_empty() {
            return Err(err("hub: no fabric".into()));
        }
        // 1. the hub box's own daemon: fleet docs + the local node
        let local_conn: DynConnector = Arc::new(LocalConnector { socket: cfg.local_socket.clone(), mmuxd: None });
        let lopts = ConnectOpts { client_name: "mmux-hub".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_secs(2)), ..Default::default() };
        let ui: Ui = Arc::new(NullUi);
        let local = HostConn::connect("hub-local", local_conn, ui, lopts).await.map_err(|f| err(format!("hub: local daemon: {f}")))?;
        let docs = match load_docs(&local).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("hub: fleet docs from the local daemon: {e}");
                FleetDocs::default()
            }
        };
        let node = if !cfg.node.is_empty() {
            cfg.node.clone()
        } else if let Some(n) = hub_node_of(&docs, &cfg.fabric) {
            n
        } else {
            local.call::<m::HostInfo>(&Empty {}).await.map(|i| i.name).map_err(|e| err(format!("hub: host.info: {e}")))?
        };
        let auth = RosterAuth::new(&cfg.fabric, cfg.tokens_file.clone());
        auth.set_hub_node(&node);
        auth.set_docs(&docs);

        // 2. the listener + session server
        let tls = match &cfg.tls {
            HubTls::Files { cert, key } => ServerTls::Files { cert: cert.clone(), key: key.clone() },
            HubTls::SelfSigned(dir) => ServerTls::SelfSigned { dir: dir.clone() },
            HubTls::Plain => ServerTls::Plain,
        };
        let listener = WsListener::bind(&cfg.listen, tls).await.map_err(|e| err(format!("hub: listen {}: {e}", cfg.listen)))?;
        let (url, fingerprint) = (listener.local_url(), listener.fingerprint());
        let server = Arc::new(SessionServer::with_opts(Arc::new(listener), Arc::new(auth.clone()), opts.session.clone()));

        // 3. nodes + relay
        let nodes = AcceptNodes::with_opts(opts.clone());
        nodes.insert(&node, local.clone(), LinkKind::RelayMac);
        nodes.set_local(&node);
        let relay = Relay::start_on_fabric(Arc::new(nodes.clone()) as Arc<dyn Nodes>, opts.relay.clone(), &node, &cfg.fabric); // f22: daemons file the hub under its fabric
        relay.set_fleet(docs);

        let mut tasks = Vec::new();
        let (srv, n2) = (server.clone(), nodes.clone());
        tasks.push(
            tokio::spawn(async move {
                loop {
                    match srv.accept().await {
                        Ok((acc, stream)) => {
                            tracing::info!(node = %acc.node, remote = %acc.remote, "hub: link session accepted");
                            n2.on_session(acc, stream);
                        }
                        Err(e) => {
                            tracing::warn!("hub: listener stopped: {e}");
                            return;
                        }
                    }
                }
            })
            .abort_handle(),
        );
        tasks.push(tokio::spawn(watch_docs(local, relay.clone(), auth.clone(), opts.docs_poll)).abort_handle());
        tracing::info!(%url, fabric = %cfg.fabric, %node, "hub up");
        Ok(Hub { relay, nodes, url, fingerprint, node, auth, server: Mutex::new(Some(server)), tasks: Mutex::new(tasks) })
    }

    /// Sessions the hub holds (attached or detached within the resume window).
    pub fn sessions(&self) -> usize { self.server.lock().unwrap().as_ref().map_or(0, |s| s.sessions()) }

    /// Stop: close every session (bye), stop routing, release the listener.
    pub async fn stop(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.nodes.close_all();
        self.relay.stop().await;
        let server = self.server.lock().unwrap().take();
        if let Some(s) = server {
            // let the byes go out before the listener goes
            let end = tokio::time::Instant::now() + Duration::from_secs(2);
            while s.sessions() > 0 && tokio::time::Instant::now() < end {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

/// The fabric's hub node per the network doc (`[[hub]] on` / `hub = "<node>"`).
fn hub_node_of(docs: &FleetDocs, fabric: &str) -> Option<String> {
    let (_, net) = docs.network.as_ref()?;
    let roster = docs.roster.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
    mmux_fleet::Topology::build(net, &roster).hub_of(fabric)?.node.filter(|n| n != "mac")
}

/// Refresh the docs on the local daemon's `fleet.docs` events, after its
/// reconnects, and every `poll`.
async fn watch_docs(local: HostConn, relay: Relay, auth: RosterAuth, poll: Duration) {
    let mut events = local.events();
    let _ = local.subscribe(&[ft::FleetDocs::NAME.into()]).await;
    let mut state = local.state();
    let mut last = relay.fleet();
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(e) if e.topic != ft::FleetDocs::NAME => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                _ => {}
            },
            r = state.changed() => {
                if r.is_err() { return; }
                if !matches!(*state.borrow_and_update(), ConnState::Connected(_)) { continue; }
            }
            _ = tokio::time::sleep(poll) => {}
        }
        match load_docs(&local).await {
            Ok(d) if d != last => {
                auth.set_docs(&d);
                relay.set_fleet(d.clone());
                last = d;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("hub: fleet docs: {e}"),
        }
    }
}
