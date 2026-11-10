//! [`Connection`]: one paired host, reached over QUIC, surviving drops,
//! network changes and app suspension.

use std::{collections::HashMap, sync::Arc, time::Duration};

use mmux_core::{
    conn::{Backoff, ConnState, ConnectOpts, HostConn},
    connector::{ui::NullUi, Ui},
};
use mmux_proto::{
    agents::{m as am, t as at, AgentInfo, AgentState},
    error::ErrorCode,
    events::{t, Topic},
    ids::{PaneId, SessionId},
    methods::{m, raw, Empty, PaneSpawnParams, SessionCreateParams},
    model::{Pane, PaneKind, PaneState, Session, SessionState, Size},
};
use mmux_quic::{HostEndpoint, PairHost, PairingPayload};

use crate::claim::{ClaimParams, Claimed};
use tokio::sync::broadcast;

use crate::{
    pane::{Exits, PaneStream},
    transport::QuicDialer,
    ClientIdentity, Error,
};

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Shown in the daemon's `client.list` (e.g. "iPhone").
    pub client_name: String,
    /// Per address dial timeout.
    pub connect_timeout: Duration,
    /// Request timeout (also: how long a call waits through a reconnect).
    pub call_timeout: Duration,
    /// First connect attempts before `connect` fails (network errors only;
    /// auth errors fail at once).
    pub initial_attempts: u32,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self { client_name: "mmux-mobile".into(), connect_timeout: Duration::from_secs(8), call_timeout: Duration::from_secs(20), initial_attempts: 2 }
    }
}

/// Connection state for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected { daemon_version: String },
    Reconnecting { attempt: u32, reason: String },
    /// [`Connection::suspend`]ed: no socket until [`Connection::resume`].
    Suspended,
    /// Gave up (auth: re-pair; see the reason).
    Failed { reason: String },
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub name: String,
    pub cwd: String,
    pub panes: Vec<PaneId>,
    pub live: bool,
    pub created_at: u64,
}

/// An agent (Claude Code, Codex, …) running in a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSummary {
    /// `claude`, `codex`, …
    pub app: String,
    /// `Claude Code`.
    pub label: String,
    /// `working`, `blocked`, `idle`, `done`.
    pub state: String,
    /// Blocked on the user (permission prompt, question): the "needs you" badge.
    pub needs_you: bool,
    /// `permission: Bash`, `turn complete`.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: PaneId,
    pub session: SessionId,
    pub session_name: String,
    /// Program-set title (OSC 0/2); empty if none or the daemon predates `pane.list`.
    pub title: String,
    /// Shell-reported cwd (OSC 7) if any, else the spawn cwd.
    pub cwd: String,
    /// Foreground program (`vim`, `claude`), when known.
    pub program: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub command_running: bool,
    pub last_activity: u64,
    pub agent: Option<AgentSummary>,
}

/// Host-level changes for live lists (sidebar, badges).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    State(ConnectionState),
    /// Sessions or panes were added/removed/renamed: re-read `sessions()` / `panes()`.
    ListChanged,
    PaneTitle { pane: PaneId, title: String },
    PaneCwd { pane: PaneId, cwd: String },
    PaneExited { pane: PaneId, code: Option<i32>, signal: Option<i32> },
    Agent { pane: PaneId, agent: Option<AgentSummary> },
    Bell { pane: PaneId },
}

pub(crate) fn agent_summary(a: &AgentInfo) -> AgentSummary {
    AgentSummary {
        app: a.app.clone(),
        label: a.label.clone(),
        state: a.state.as_str().to_owned(),
        needs_you: a.state == AgentState::Blocked,
        detail: a.detail.clone(),
    }
}

struct Inner {
    hc: HostConn,
    dialer: Arc<QuicDialer>,
    host: String,
    exits: Arc<Exits>,
    events: broadcast::Sender<HostEvent>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        self.hc.close();
    }
}

/// A paired host. Cheap to clone; the last clone dropped closes it.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

const TOPICS: &[&str] = &["session.changed", "pane.spawned", "pane.exited", "pane.title", "pane.cwd", "pane.bell", "agent.state"];

impl Connection {
    /// Dial a paired host as `identity`, handshake, subscribe. Fails fast
    /// with [`Error::Auth`] when the phone is not (or no longer) authorized
    /// or the daemon's fingerprint does not match.
    pub async fn connect(host: &HostEndpoint, identity: &ClientIdentity, opts: ConnectOptions) -> Result<Self, Error> {
        Self::open(host, identity, opts, None).await
    }

    /// Pair with one host from a scanned QR: dial it presenting this phone's
    /// certificate, claim the one-time token, carry on as an authorized
    /// connection. Keep `host.endpoint` for later [`Connection::connect`]s.
    pub async fn pair(host: &PairHost, identity: &ClientIdentity, label: &str, opts: ConnectOptions) -> Result<(Self, Claimed), Error> {
        let claim = ClaimParams { token: host.token.clone(), label: label.to_owned() };
        let c = Self::open(&host.endpoint, identity, opts, Some(claim)).await?;
        let claimed = c.inner.dialer.claimed().ok_or_else(|| Error::Closed("connected without a pairing answer".into()))?;
        Ok((c, claimed))
    }

    async fn open(endpoint: &HostEndpoint, identity: &ClientIdentity, opts: ConnectOptions, claim: Option<ClaimParams>) -> Result<Self, Error> {
        endpoint.validate()?;
        let host = endpoint.name.clone();
        let mut dialer = QuicDialer::new(&host, endpoint.addr.clone(), endpoint.fingerprints(), identity.id.clone());
        dialer.connect_timeout = opts.connect_timeout;
        if let Some(c) = claim {
            dialer.set_claim(c);
        }
        let dialer = Arc::new(dialer);
        let ui: Ui = Arc::new(NullUi);
        let mut copts = ConnectOpts {
            client_name: opts.client_name.clone(),
            bootstrap: None,
            handshake_timeout: Duration::from_secs(15),
            initial_attempts: opts.initial_attempts.max(1),
            reconnect: true,
            reconnect_deadline: None,
            // phones roam: retry quickly, cap at 5 s (network_changed() kicks anyway)
            backoff: Backoff::new(Duration::from_millis(200), Duration::from_secs(5)),
            ..Default::default()
        };
        copts.client.call_timeout = opts.call_timeout;
        let hc = HostConn::connect(&host, dialer.clone(), ui, copts).await.map_err(|f| match Error::from_failure(f) {
            Error::Unreachable(m) => Error::Unreachable(unreachable_hint(endpoint, &m)),
            e => e,
        })?;
        let exits = Arc::new(Exits::default());
        let (events, _) = broadcast::channel(256);
        let tasks = vec![
            tokio::spawn(forward_events(hc.clone(), exits.clone(), events.clone())),
            tokio::spawn(forward_state(hc.clone(), dialer.clone(), events.clone())),
        ];
        let me = Self { inner: Arc::new(Inner { hc, dialer, host, exits, events, tasks }) };
        me.inner.hc.subscribe(&TOPICS.iter().map(|s| s.to_string()).collect::<Vec<_>>()).await?;
        Ok(me)
    }

    pub fn host_name(&self) -> &str { &self.inner.host }

    pub fn state(&self) -> ConnectionState { map_state(&self.inner.hc.state().borrow(), &self.inner.dialer) }

    /// Host events (state, list changes, titles, agent badges). Each call is
    /// an independent subscriber.
    pub fn events(&self) -> broadcast::Receiver<HostEvent> { self.inner.events.subscribe() }

    /// The phone's network changed (iOS `NWPathMonitor`, Android
    /// `ConnectivityManager` callback). Live connection: migrate it to a fresh
    /// socket (QUIC path migration, no resync). Reconnecting: dial now.
    pub fn network_changed(&self) {
        match self.inner.dialer.rebind() {
            Ok(true) => {}
            Ok(false) => self.inner.hc.kick(),
            Err(e) => {
                // no usable socket for migration: start over on a new connection
                tracing::debug!(host = %self.inner.host, err = %e, "rebind failed; reconnecting");
                self.inner.dialer.drop_connection("network changed");
                self.inner.hc.kick();
            }
        }
    }

    /// App goes to the background: close the socket (iOS would kill it
    /// anyway) and hold reconnects. Panes stay attached logically: their
    /// streams see `Reconnecting`.
    pub fn suspend(&self) {
        self.inner.dialer.suspend();
        let _ = self.inner.events.send(HostEvent::State(ConnectionState::Suspended));
    }

    /// Foreground again: reconnect now and resume every attached pane from its
    /// last seq (replayed bytes, or a fresh Snapshot if the host's replay
    /// buffer no longer covers the gap).
    pub fn resume(&self) {
        self.inner.dialer.resume();
        self.inner.hc.kick();
    }

    /// Local UDP address of the live QUIC connection (diagnostics).
    pub fn local_udp_addr(&self) -> Option<std::net::SocketAddr> { self.inner.dialer.local_addr() }

    /// Test hook: close the current QUIC connection as a network failure would.
    #[doc(hidden)]
    pub fn simulate_drop(&self) { self.inner.dialer.drop_connection("simulated drop"); }

    /// Stop reconnecting and close.
    pub fn close(&self) { self.inner.hc.close(); }

    pub async fn sessions(&self) -> Result<Vec<SessionInfo>, Error> {
        let mut v: Vec<SessionInfo> = self
            .inner
            .hc
            .call::<m::SessionList>(&Empty {})
            .await?
            .sessions
            .into_iter()
            .map(|s: Session| SessionInfo { id: s.id, name: s.name, cwd: s.cwd, panes: s.panes, live: s.state == SessionState::Live, created_at: s.created_at })
            .collect();
        v.sort_by_key(|s| s.created_at);
        Ok(v)
    }

    /// Every pane with title, cwd, size and agent state. Daemons without
    /// `pane.list` give ids and sessions only.
    pub async fn panes(&self) -> Result<Vec<PaneInfo>, Error> {
        let sessions = self.sessions().await?;
        let models: Option<Vec<Pane>> = match self.inner.hc.call::<raw::PaneList>(&Empty {}).await {
            Ok(r) => Some(r.panes),
            Err(e) if e.rpc_code() == Some(ErrorCode::UnknownMethod) => None,
            Err(e) => return Err(e.into()),
        };
        let agents: HashMap<PaneId, AgentInfo> = match self.inner.hc.call::<am::AgentList>(&Empty {}).await {
            Ok(r) => r.agents.into_iter().map(|a| (a.pane, a)).collect(),
            Err(_) => HashMap::new(), // older daemon: no agent tracking
        };
        let by_id: HashMap<PaneId, Pane> = models.unwrap_or_default().into_iter().map(|p| (p.id, p)).collect();
        let mut out = Vec::new();
        for s in &sessions {
            for id in &s.panes {
                let p = by_id.get(id).cloned().unwrap_or_else(|| Pane { id: *id, session_id: s.id, ..Default::default() });
                out.push(PaneInfo {
                    id: *id,
                    session: s.id,
                    session_name: s.name.clone(),
                    title: p.title,
                    cwd: p.osc7_cwd.filter(|c| !c.is_empty()).unwrap_or(p.cwd),
                    program: p.program,
                    cols: p.size.cols,
                    rows: p.size.rows,
                    exited: p.state == PaneState::Exited,
                    exit_code: p.exit_status.and_then(|e| e.code),
                    command_running: p.command_running,
                    last_activity: p.last_activity,
                    agent: agents.get(id).map(agent_summary),
                });
            }
        }
        Ok(out)
    }

    /// Attach to `pane` at the surface's size. The stream starts with a
    /// Snapshot (at `cols`×`rows` once the host applied the size).
    pub async fn attach(&self, pane: PaneId, cols: u16, rows: u16) -> Result<PaneStream, Error> {
        let size = Size { cols: cols.max(1), rows: rows.max(1) };
        // size first, so the attach snapshot is (usually) already at the phone's size
        if let Err(e) = self.inner.hc.call::<m::PaneResize>(&mmux_proto::methods::PaneResizeParams { pane, cols: size.cols, rows: size.rows }).await {
            if e.rpc_code() == Some(ErrorCode::NotFound) {
                return Err(e.into());
            }
        }
        let ap = self.inner.hc.attach(pane, Some(size)).await?;
        Ok(PaneStream::start(ap, Some((size.cols, size.rows)), false, self.inner.exits.clone(), self.inner.dialer.epoch()))
    }

    /// New session with one shell (or `argv`) pane, attached.
    pub async fn create_session(&self, name: &str, cols: u16, rows: u16, cwd: Option<String>, argv: Option<Vec<String>>) -> Result<(SessionInfo, PaneStream), Error> {
        let s = self.inner.hc.call::<m::SessionCreate>(&SessionCreateParams { name: name.to_owned(), worktree: None, cwd: cwd.clone() }).await?;
        let stream = self.spawn(s.id, cols, rows, cwd, argv).await?;
        let info = SessionInfo { id: s.id, name: s.name, cwd: s.cwd, panes: vec![stream.pane_id()], live: true, created_at: s.created_at };
        Ok((info, stream))
    }

    /// New pane in `session`, attached.
    pub async fn spawn(&self, session: SessionId, cols: u16, rows: u16, cwd: Option<String>, argv: Option<Vec<String>>) -> Result<PaneStream, Error> {
        let size = Size { cols: cols.max(1), rows: rows.max(1) };
        let kind = if argv.is_some() { PaneKind::Command } else { PaneKind::Shell };
        let (_, ap) = self.inner.hc.spawn(&PaneSpawnParams { session, kind, argv, cwd, env: None, size, private: false }).await?;
        Ok(PaneStream::start(ap, Some((size.cols, size.rows)), true, self.inner.exits.clone(), self.inner.dialer.epoch()))
    }

    /// Low-level escape hatch (advanced apps): the underlying [`HostConn`].
    pub fn host_conn(&self) -> &HostConn { &self.inner.hc }
}

/// Hosts are paired by their tailnet addresses: the usual cause of "no
/// answer" is the phone's Tailscale VPN being off, not the host.
pub(crate) fn unreachable_hint(host: &HostEndpoint, detail: &str) -> String {
    if host.on_tailnet() {
        format!("cannot reach {} on the tailnet ({}): is Tailscale connected on this phone? [{detail}]", host.name, host.addr.join(", "))
    } else {
        format!("cannot reach {} at {}: is the host on a network this phone can reach? [{detail}]", host.name, host.addr.join(", "))
    }
}

/// One host's outcome of [`pair_all`].
pub struct PairResult {
    /// Where the host is: keep it (with the identity) to reconnect later.
    pub host: HostEndpoint,
    pub result: Result<(Connection, Claimed), Error>,
}

/// Scan and done: claim every host in the QR concurrently, as `label`
/// (default: the QR's). One result per host, in QR order.
pub async fn pair_all(payload: &PairingPayload, identity: &ClientIdentity, label: Option<&str>, opts: ConnectOptions) -> Result<Vec<PairResult>, Error> {
    payload.validate()?;
    let label = label.map(str::to_owned).or_else(|| payload.label.clone()).unwrap_or_else(|| opts.client_name.clone());
    let all = payload.hosts.iter().map(|h| {
        let (opts, label) = (opts.clone(), label.clone());
        async move { PairResult { host: h.endpoint.clone(), result: Connection::pair(h, identity, &label, opts).await } }
    });
    Ok(futures::future::join_all(all).await)
}

fn map_state(s: &ConnState, d: &QuicDialer) -> ConnectionState {
    match s {
        // suspend() is immediate for the UI, even before HostConn noticed the close
        ConnState::Connecting | ConnState::Connected(_) | ConnState::Reconnecting { .. } if d.is_suspended() => ConnectionState::Suspended,
        ConnState::Connecting => ConnectionState::Connecting,
        ConnState::Connected(w) => ConnectionState::Connected { daemon_version: w.daemon_version.clone() },
        ConnState::Reconnecting { attempt, reason } => ConnectionState::Reconnecting { attempt: *attempt, reason: reason.clone() },
        ConnState::Failed(r) => ConnectionState::Failed { reason: r.clone() },
        ConnState::Closed => ConnectionState::Closed,
    }
}

async fn forward_state(hc: HostConn, dialer: Arc<QuicDialer>, tx: broadcast::Sender<HostEvent>) {
    let mut rx = hc.state();
    let mut last = None;
    loop {
        let s = map_state(&rx.borrow_and_update(), &dialer);
        // Reconnecting{attempt} ticks every retry; report kind changes only
        let key = std::mem::discriminant(&s);
        if last != Some(key) {
            last = Some(key);
            let _ = tx.send(HostEvent::State(s));
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn forward_events(hc: HostConn, exits: Arc<Exits>, tx: broadcast::Sender<HostEvent>) {
    let mut rx = hc.events();
    loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let _ = tx.send(HostEvent::ListChanged);
                continue;
            }
            Err(_) => return,
        };
        let ev = match e.topic.as_str() {
            t::PaneExited::NAME => match e.decode::<t::PaneExited>() {
                Ok(x) => {
                    exits.record(x.pane, x.status);
                    Some(HostEvent::PaneExited { pane: x.pane, code: x.status.code, signal: x.status.signal })
                }
                Err(_) => None,
            },
            t::PaneTitle::NAME => e.decode::<t::PaneTitle>().ok().map(|x| HostEvent::PaneTitle { pane: x.pane, title: x.title }),
            t::PaneCwd::NAME => e.decode::<t::PaneCwd>().ok().map(|x| HostEvent::PaneCwd { pane: x.pane, cwd: x.cwd }),
            t::PaneBell::NAME => e.decode::<t::PaneBell>().ok().map(|x| HostEvent::Bell { pane: x.pane }),
            at::AgentStateChanged::NAME => {
                e.decode::<at::AgentStateChanged>().ok().map(|x| HostEvent::Agent { pane: x.agent.pane, agent: (!x.gone).then(|| agent_summary(&x.agent)) })
            }
            t::SessionChanged::NAME | t::PaneSpawned::NAME | mmux_core::conn::host::REFRESH_TOPIC => Some(HostEvent::ListChanged),
            _ => None,
        };
        if let Some(ev) = ev {
            let _ = tx.send(ev);
        }
    }
}
