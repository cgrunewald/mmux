//! [`HostConn`]: the §7 connect flow plus reconnect/resume (R4).
//!
//! ```text
//! connect(host)
//!  ├─ prepare (before steps / script prepare; shared per connector, session_ttl)
//!  ├─ exec: probe → bootstrap/upload if needed
//!  └─ open_stream → hello/welcome → subscribe → attach panes
//! on drop: Retry first, then classify(failure) of each failed attempt
//!  ├─ Retry  → backoff (0.25 s → 10 s), open_stream again
//!  ├─ Reauth → prepare again (Need::Fresh), then open_stream
//!  └─ Fatal  → state Failed (reason shown); panes get PaneOutput::Failed
//! after reconnect: re-subscribe, pane.attach{resume_seq} for every attached
//! pane; DATA overlap is trimmed by seq so the consumer sees each byte once.
//! ```

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use mmux_proto::{
    envelope::Event,
    events::{t, Topic},
    handshake::{caps, Hello, Welcome},
    ids::{ClientId, PaneId},
    methods::{m, AttachStart, Method, PaneSpawnParams, Snapshot},
    model::{Pane, Size},
    stream::CloseReason,
};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::Instrument;

use super::{
    backoff::Backoff,
    client::{ChanMsg, Client, ClientOpts, ConnError, PaneChannel, PaneInput},
};
use crate::{
    bootstrap::{self, BootstrapOpts},
    connector::{classify, Class, DynConnector, Failure, Need, StepState, StreamDiag, Ui},
};

#[derive(Debug, Clone, PartialEq)]
pub enum ConnState {
    Connecting,
    Connected(Welcome),
    Reconnecting { attempt: u32, reason: String },
    Failed(String),
    Closed,
}

#[derive(Debug, Clone)]
pub struct ConnectOpts {
    pub client_name: String,
    pub client_id: ClientId,
    pub client: ClientOpts,
    /// Run bootstrap (probe + install) on the first connect of a remote host.
    pub bootstrap: Option<BootstrapOpts>,
    pub handshake_timeout: Duration,
    /// Attempts for the very first connect before giving up (Retry class).
    pub initial_attempts: u32,
    /// Reconnect automatically after a drop.
    pub reconnect: bool,
    /// Give up reconnecting after this long (None = forever).
    pub reconnect_deadline: Option<Duration>,
    /// Max consecutive Reauth rounds before Fatal.
    pub max_reauth: u32,
    pub backoff: Backoff,
    /// A connection that stayed up this long resets the backoff (F12);
    /// shorter-lived ones keep backing off.
    pub healthy_after: Duration,
}

impl Default for ConnectOpts {
    fn default() -> Self {
        Self {
            client_name: "mmux-core".into(),
            client_id: ClientId::new(),
            client: ClientOpts::default(),
            bootstrap: Some(BootstrapOpts::default()),
            handshake_timeout: Duration::from_secs(20),
            initial_attempts: 3,
            reconnect: true,
            reconnect_deadline: None,
            max_reauth: 3,
            backoff: Backoff::default(),
            healthy_after: Duration::from_secs(10),
        }
    }
}

/// What an attached pane's consumer receives. Stable across reconnects.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneOutput {
    /// Reset the surface and feed `snapshot.bytes`; DATA continues at `snapshot.seq`.
    Reset(Snapshot),
    /// Live bytes; `seq` is contiguous with the previous output.
    Data { seq: u64, bytes: Bytes },
    /// Connection lost; stale contents stay visible.
    Reconnecting(String),
    /// Back; `resumed` = no bytes lost (else a Reset preceded this).
    Reconnected { resumed: bool },
    /// Channel closed by the daemon (pane exited / killed / detached elsewhere).
    Closed(CloseReason),
    /// Gave up (Fatal).
    Failed(String),
    /// The daemon refused `bytes` of our input (pane input queue full).
    InputDropped(u64),
}

/// Synthetic event on [`HostConn::events`] after the daemon dropped events
/// for us (`host.events_lagged`) or after a reconnect: `data` is a fresh
/// `session.list` result; observers rebuild their view from it.
pub const REFRESH_TOPIC: &str = "client.refresh";

struct PaneSlot {
    pane: PaneId,
    tx: mpsc::Sender<PaneOutput>,
    /// Next expected byte offset (None until the first snapshot/data).
    next_seq: Mutex<Option<u64>>,
    input: Mutex<Option<PaneInput>>,
    size: Mutex<Option<Size>>,
    forwarder: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl PaneSlot {
    /// The single place a snapshot reaches a consumer (attach, reattach,
    /// in-band `pane.resync`, fetched resync, redraw). Chunked snapshots
    /// (daemon F1, >1 MiB) plug in by assembling the pieces into one
    /// [`Snapshot`] before this call (client-side, per channel), so slots,
    /// seq bookkeeping and `PaneOutput::Reset` stay unchanged.
    async fn reset(&self, s: Snapshot) -> bool {
        *self.next_seq.lock().unwrap() = Some(s.seq);
        self.tx.send(PaneOutput::Reset(s)).await.is_ok()
    }

    /// Trim overlap; returns the bytes to deliver (None if nothing new).
    fn accept(&self, seq: u64, bytes: Bytes) -> Option<(u64, Bytes)> {
        let mut next = self.next_seq.lock().unwrap();
        let start = match *next {
            Some(n) if seq + bytes.len() as u64 <= n => return None,
            Some(n) if seq < n => (n, bytes.slice((n - seq) as usize..)),
            _ => (seq, bytes), // first data, or a gap (daemon lost bytes: shown as-is)
        };
        *next = Some(start.0 + start.1.len() as u64);
        Some(start)
    }
}

struct Shared {
    name: String,
    connector: DynConnector,
    ui: Ui,
    opts: ConnectOpts,
    state: watch::Sender<ConnState>,
    client: watch::Sender<Option<Client>>,
    topics: Mutex<Vec<String>>,
    events: broadcast::Sender<Event>,
    panes: Mutex<HashMap<PaneId, Arc<PaneSlot>>>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Counters for tests / `host test`.
    stats: Mutex<Stats>,
    /// Bootstrap succeeded once (not repeated on reconnect).
    bootstrapped: Mutex<bool>,
    /// Set after an install/upgrade: the next welcome must report this
    /// daemon version, else the upgrade did not take effect (F4).
    expect_version: Mutex<Option<String>>,
    /// When the current connection was established (F12 healthy reset).
    connected_at: Mutex<Option<Instant>>,
    /// Backoff carried across drops (reset only after a healthy connection).
    backoff: Mutex<Backoff>,
    /// Proactive `session_ttl` refresher (F9).
    refresher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// [`HostConn::kick`]: cut a reconnect backoff short (network is back).
    wake: tokio::sync::Notify,
    /// `host_conn{host, connector}`: every task of this connection logs inside it.
    span: tracing::Span,
}

fn ms(d: Duration) -> u64 { d.as_millis() as u64 }

/// What to do after a failed connect attempt.
enum Next {
    Class(Class),
    /// Incompatible daemon was re-bootstrapped: try again right away.
    Again,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub connects: u32,
    pub reauths: u32,
    pub retries: u32,
    /// Re-bootstraps after an incompatible daemon (F3).
    pub rebootstraps: u32,
    /// Proactive session_ttl refreshes (F9).
    pub refreshes: u32,
    /// Observer refreshes after `host.events_lagged`.
    pub refreshes_lagged: u32,
    pub last_failure: Option<String>,
    pub last_class: Option<String>,
}

/// A host connection that survives drops. Cheap to clone.
#[derive(Clone)]
pub struct HostConn {
    sh: Arc<Shared>,
}

impl HostConn {
    /// Run the connect flow; returns once the first handshake succeeded.
    pub async fn connect(name: &str, connector: DynConnector, ui: Ui, opts: ConnectOpts) -> Result<HostConn, Failure> {
        let span = tracing::info_span!(parent: None, "host_conn", host = %name, connector = connector.kind());
        Self::connect_in(name, connector, ui, opts, span.clone()).instrument(span).await
    }

    async fn connect_in(name: &str, connector: DynConnector, ui: Ui, opts: ConnectOpts, span: tracing::Span) -> Result<HostConn, Failure> {
        let t0 = Instant::now();
        tracing::info!(host = %name, connector = connector.kind(), "host connecting");
        let (events, _) = broadcast::channel(opts.client.event_buffer);
        let opts_backoff = opts.backoff.clone();
        let sh = Arc::new(Shared {
            name: name.to_owned(),
            connector,
            ui,
            opts,
            state: watch::channel(ConnState::Connecting).0,
            client: watch::channel(None).0,
            topics: Mutex::new(Vec::new()),
            events,
            panes: Mutex::new(HashMap::new()),
            supervisor: Mutex::new(None),
            stats: Mutex::new(Stats::default()),
            bootstrapped: Mutex::new(false),
            expect_version: Mutex::new(None),
            connected_at: Mutex::new(None),
            backoff: Mutex::new(opts_backoff),
            refresher: Mutex::new(None),
            wake: tokio::sync::Notify::new(),
            span,
        });
        let hc = HostConn { sh };

        // First connect: prepare, bootstrap, stream. Classified retries.
        let mut backoff = hc.sh.opts.backoff.clone();
        let mut need = Need::Cached;
        let mut reauths = 0;
        let mut attempt = 0;
        let mut rebootstrapped = false;
        let (client, diag) = loop {
            attempt += 1;
            match hc.establish(need, true).await {
                Ok(x) => break x,
                Err(mut f) => {
                    let class = match hc.next_step(&mut f, &mut rebootstrapped).await {
                        Next::Again => {
                            attempt -= 1;
                            continue;
                        }
                        Next::Class(c) => c,
                    };
                    match class {
                        Class::Fatal => return Err(hc.fail(f)),
                        Class::Reauth if reauths < hc.sh.opts.max_reauth => {
                            reauths += 1;
                            need = Need::Fresh { since: Instant::now() };
                        }
                        Class::Reauth => return Err(hc.fail(f)),
                        Class::Retry if attempt < hc.sh.opts.initial_attempts => {
                            need = Need::Cached;
                            let d = backoff.next_delay();
                            tracing::debug!(host = %hc.sh.name, attempt, delay_ms = ms(d), "host connect: retrying");
                            tokio::time::sleep(d).await;
                        }
                        Class::Retry => return Err(hc.fail(f)),
                    }
                }
            }
        };
        hc.install_client(&client).await;
        tracing::info!(
            host = %hc.sh.name,
            transport = %hc.transport_label(),
            version = client.welcome().map(|w| w.daemon_version).unwrap_or_default(),
            attempts = attempt,
            dur_ms = ms(t0.elapsed()),
            "host connected"
        );
        let me = hc.clone();
        let span = hc.sh.span.clone();
        let h = if hc.sh.opts.reconnect {
            tokio::spawn(async move { me.supervise(client, diag).await }.instrument(span))
        } else {
            // Keep the stream's process (ssh, wrapper) alive while connected:
            // dropping its handle kills it.
            tokio::spawn(
                async move {
                    let _diag = diag;
                    let why = client.closed().await;
                    if !matches!(*me.sh.state.borrow(), ConnState::Closed) {
                        tracing::warn!(host = %me.sh.name, err = %why, "host connection closed (no reconnect)");
                        let _ = me.sh.state.send_replace(ConnState::Failed("connection closed".into()));
                    }
                }
                .instrument(span),
            )
        };
        *hc.sh.supervisor.lock().unwrap() = Some(h);
        hc.start_refresher();
        Ok(hc)
    }

    /// F9: re-run `prepare` before `session_ttl` runs out, only while connected,
    /// so tickets/VPN sessions are renewed on schedule rather than after a
    /// drop. Hosts sharing the connector share the refresh (prepare cache).
    fn start_refresher(&self) {
        let Some(ttl) = self.sh.connector.session_ttl() else { return };
        let margin = (ttl / 10).min(Duration::from_secs(60));
        let weak = Arc::downgrade(&self.sh);
        let span = self.sh.span.clone();
        let h = tokio::spawn(async move {
            loop {
                tokio::time::sleep(ttl.saturating_sub(margin).max(Duration::from_millis(10))).await;
                let Some(sh) = weak.upgrade() else { return };
                match &*sh.state.borrow() {
                    ConnState::Closed | ConnState::Failed(_) => return,
                    ConnState::Connected(_) => {}
                    // W10: while (re)connecting, the reconnect loop owns
                    // prepare (Cached → Reauth/Fresh). A concurrent refresh
                    // would run the before-steps twice (two OTP prompts) and
                    // can renew the session under a stream that just failed
                    // with an expired token, so the failure is never classified.
                    _ => continue,
                }
                sh.ui.log(&format!("{}: session_ttl refresh", sh.name));
                let t0 = Instant::now();
                match sh.connector.prepare(&sh.ui, Need::Expiring { within: margin }).await {
                    Ok(()) => {
                        tracing::debug!(host = %sh.name, dur_ms = ms(t0.elapsed()), "host session_ttl refresh done");
                        sh.stats.lock().unwrap().refreshes += 1
                    }
                    // Not fatal now: the next drop re-prepares (Reauth).
                    Err(f) => {
                        tracing::warn!(host = %sh.name, err = %f, dur_ms = ms(t0.elapsed()), "host session_ttl refresh failed");
                        sh.ui.log(&format!("{}: session refresh failed: {f}", sh.name))
                    }
                }
            }
        }.instrument(span));
        if let Some(old) = self.sh.refresher.lock().unwrap().replace(h) {
            old.abort();
        }
    }

    /// Classify a failed attempt. An incompatible daemon gets one
    /// re-bootstrap (install our binary if remote, then restart the daemon)
    /// per connect/reconnect round; a second incompatible is Fatal (F3).
    async fn next_step(&self, f: &mut Failure, rebootstrapped: &mut bool) -> Next {
        if f.stage == classify::STAGE_INCOMPATIBLE {
            if *rebootstrapped {
                self.note_failure(f, Class::Fatal);
                return Next::Class(Class::Fatal);
            }
            *rebootstrapped = true;
            tracing::warn!(host = %self.sh.name, err = %f, "host daemon incompatible; re-bootstrapping");
            self.sh.ui.log(&format!("{}: {f} → re-bootstrap", self.sh.name));
            self.sh.stats.lock().unwrap().rebootstraps += 1;
            return match self.rebootstrap().await {
                Ok(()) => Next::Again,
                Err(e) => {
                    self.note_failure(&e, Class::Fatal);
                    if e.stage == bootstrap::MISSING_BUILD { *f = e; }
                    Next::Class(Class::Fatal)
                }
            };
        }
        let class = if f.stage == bootstrap::MISSING_BUILD { Class::Fatal } else { self.sh.connector.classify(f) };
        self.note_failure(f, class);
        Next::Class(class)
    }

    async fn rebootstrap(&self) -> Result<(), Failure> {
        let sh = &self.sh;
        let step = format!("{}: daemon incompatible, re-bootstrapping", sh.name);
        sh.ui.step(&step, StepState::Running);
        let r = async {
            match (&sh.opts.bootstrap, sh.connector.remote()) {
                (Some(b), true) if b.policy != bootstrap::Policy::Never => {
                    let b = BootstrapOpts { policy: bootstrap::Policy::Always, host: sh.name.clone(), ..b.clone() };
                    // install + `mmuxd upgrade` (checked) restarts the daemon
                    bootstrap::ensure(&*sh.connector, &*sh.ui, &b).await?;
                    *sh.expect_version.lock().unwrap() = Some(b.version.clone());
                    *sh.bootstrapped.lock().unwrap() = true;
                }
                _ => {
                    let out = sh.connector.restart_daemon().await?;
                    out.check("upgrade")?;
                }
            }
            Ok::<(), Failure>(())
        }
        .await;
        match &r {
            Ok(()) => tracing::info!(host = %sh.name, "host re-bootstrapped"),
            Err(e) => tracing::error!(host = %sh.name, err = %e, "host re-bootstrap failed"),
        }
        sh.ui.step(&step, if r.is_ok() { StepState::Ok } else { StepState::Failed });
        r
    }

    fn fail(&self, f: Failure) -> Failure {
        tracing::error!(host = %self.sh.name, stage = %f.stage, err = %f, "host connect failed");
        let _ = self.sh.state.send_replace(ConnState::Failed(f.to_string()));
        f
    }

    fn note_failure(&self, f: &Failure, class: Class) {
        let mut s = self.sh.stats.lock().unwrap();
        s.last_failure = Some(f.to_string());
        s.last_class = Some(format!("{class:?}"));
        match class {
            Class::Reauth => s.reauths += 1,
            Class::Retry => s.retries += 1,
            Class::Fatal => {}
        }
        drop(s);
        tracing::warn!(host = %self.sh.name, stage = %f.stage, exit = f.exit, class = ?class, err = %f, "host connect attempt failed");
        self.sh.ui.log(&format!("{}: {f} → {class:?}", self.sh.name));
    }

    /// prepare → (bootstrap) → open_stream → handshake.
    async fn establish(&self, need: Need, with_bootstrap: bool) -> Result<(Client, StreamDiag), Failure> {
        let sh = &self.sh;
        sh.connector.prepare(&sh.ui, need).await?;
        if with_bootstrap && sh.connector.remote() && !*sh.bootstrapped.lock().unwrap() {
            if let Some(b) = &sh.opts.bootstrap {
                let b = &BootstrapOpts { host: sh.name.clone(), ..b.clone() };
                let rep = bootstrap::ensure(&*sh.connector, &*sh.ui, b).await?;
                if rep.installed_sha256.is_some() {
                    *sh.expect_version.lock().unwrap() = Some(b.version.clone());
                }
                *sh.bootstrapped.lock().unwrap() = true;
            }
        }
        let t0 = Instant::now();
        let stream = sh.connector.open_stream(&sh.ui).await?;
        let (io, mut diag) = stream.split();
        tracing::debug!(host = %sh.name, stream = %diag.describe, dur_ms = ms(t0.elapsed()), "host stream opened");
        sh.ui.log(&format!("stream: {}", diag.describe));
        let hello = Hello::new(&sh.opts.client_name, sh.opts.client_id, &[caps::RESUME]);
        match tokio::time::timeout(sh.opts.handshake_timeout, Client::connect(io, hello, sh.opts.client.clone())).await {
            Ok(Ok((c, w))) => {
                tracing::debug!(host = %sh.name, version = %w.daemon_version, os = %w.os, arch = %w.arch, node = %w.host_id, dur_ms = ms(t0.elapsed()), "host handshake ok");
                sh.ui.log(&format!("welcome: mmuxd {} {}/{} host_id={}", w.daemon_version, w.os, w.arch, w.host_id));
                let want = sh.expect_version.lock().unwrap().clone();
                if let Some(want) = want {
                    let have = bootstrap::version_number(&w.daemon_version).unwrap_or_else(|| w.daemon_version.clone());
                    let ok = bootstrap::version_cmp(&have, &want).is_eq();
                    if let Some(l) = self.starting_label() {
                        sh.ui.step(&l, if ok { StepState::Ok } else { StepState::Failed });
                    }
                    if !ok {
                        tracing::error!(host = %sh.name, want = %want, version = %have, "host daemon still stale after upgrade");
                        c.shutdown("stale daemon");
                        // Fatal: restarting again would not change the outcome.
                        return Err(Failure::new(
                            classify::STAGE_UPGRADE,
                            format!("installed mmuxd {want} but the running daemon is still {have}: `mmuxd upgrade` did not take effect"),
                        ));
                    }
                    *sh.expect_version.lock().unwrap() = None;
                }
                Ok((c, diag))
            }
            Ok(Err(ConnError::Incompatible(e))) => {
                Err(Failure::new(classify::STAGE_INCOMPATIBLE, format!("incompatible daemon: {}", e.message)))
            }
            Ok(Err(e)) => {
                self.starting_failed();
                Err(diag.failure("handshake", e.to_string()).await)
            }
            Err(_) => {
                self.starting_failed();
                Err(diag.failure("handshake", "timed out").await)
            }
        }
    }

    /// R-BOOT: the "Starting mmuxd … on <host>…" step shown after an install.
    fn starting_label(&self) -> Option<String> {
        let b = self.sh.opts.bootstrap.as_ref()?;
        Some(BootstrapOpts { host: self.sh.name.clone(), ..b.clone() }.starting_label())
    }

    fn starting_failed(&self) {
        if self.sh.expect_version.lock().unwrap().is_some() {
            if let Some(l) = self.starting_label() {
                self.sh.ui.step(&l, StepState::Failed);
            }
        }
    }

    /// Make `client` current, resubscribe, reattach panes, start supervising.
    async fn install_client(&self, client: &Client) {
        let sh = &self.sh;
        sh.connector.connected();
        sh.stats.lock().unwrap().connects += 1;
        *sh.connected_at.lock().unwrap() = Some(Instant::now());
        // events → stable broadcast (+ pane.resync handling)
        let mut ev = client.events();
        let me = self.clone();
        tokio::spawn(async move {
            while let Ok(e) = ev.recv().await {
                if e.topic == t::HostEventsLagged::NAME {
                    tracing::warn!(host = %me.sh.name, "host events lagged; refreshing observers");
                    me.refresh_observers().await;
                } else if e.topic == t::PaneInputDropped::NAME {
                    if let Ok(d) = e.decode::<t::PaneInputDropped>() {
                        let slot = me.sh.panes.lock().unwrap().get(&d.pane).cloned();
                        if let Some(slot) = slot {
                            let _ = slot.tx.send(PaneOutput::InputDropped(d.bytes)).await;
                        }
                    }
                }
                if e.topic == t::PaneResync::NAME {
                    // With an embedded snapshot the channel got ChanMsg::Resync;
                    // otherwise fetch one.
                    if let Ok(r) = e.decode::<t::PaneResync>() {
                        if r.snapshot.is_none() {
                            me.resync(r.pane).await;
                        }
                    }
                }
                let _ = me.sh.events.send(e);
            }
        }.instrument(self.sh.span.clone()));
        let topics = self.effective_topics();
        if let Err(e) = client.subscribe(&topics).await {
            tracing::warn!(host = %sh.name, err = %e, "host subscribe failed");
            sh.ui.log(&format!("subscribe failed: {e}"));
        }
        let slots: Vec<Arc<PaneSlot>> = sh.panes.lock().unwrap().values().cloned().collect();
        let _ = sh.client.send_replace(Some(client.clone()));
        for slot in slots {
            let resume = *slot.next_seq.lock().unwrap();
            match client.pane_attach(slot.pane, resume).await {
                Ok((r, ch)) => {
                    let resumed = matches!(r.start, AttachStart::Resumed { .. });
                    self.wire(&slot, r.start, ch).await;
                    tracing::debug!(host = %sh.name, pane = %slot.pane, resumed, "pane reattached");
                    let size = *slot.size.lock().unwrap();
                    if let Some(sz) = size {
                        if let Err(e) = client.pane_resize(slot.pane, sz.cols, sz.rows).await {
                            tracing::debug!(host = %sh.name, pane = %slot.pane, err = %e, "pane resize after reattach failed");
                        }
                    }
                    let _ = slot.tx.send(PaneOutput::Reconnected { resumed }).await;
                }
                Err(e) => {
                    tracing::warn!(host = %sh.name, pane = %slot.pane, err = %e, "pane reattach failed; closing it");
                    let _ = slot.tx.send(PaneOutput::Closed(CloseReason { code: e.rpc_code(), message: e.to_string() })).await;
                    sh.panes.lock().unwrap().remove(&slot.pane);
                }
            }
        }
        if let Some(w) = client.welcome() {
            let _ = sh.state.send_replace(ConnState::Connected(w));
        }
    }

    fn effective_topics(&self) -> Vec<String> {
        let mut t = self.sh.topics.lock().unwrap().clone();
        for need in [t::PaneResync::NAME, t::PaneInputDropped::NAME, t::HostEventsLagged::NAME] {
            let (pre, _) = need.split_once('.').unwrap();
            if !t.iter().any(|x| x == need || x == "*" || *x == format!("{pre}.*")) {
                t.push(need.into());
            }
        }
        t
    }

    /// Re-list sessions/panes and hand observers a [`REFRESH_TOPIC`] event.
    async fn refresh_observers(&self) {
        let Some(c) = self.client() else { return };
        if let Ok(l) = c.call::<m::SessionList>(&mmux_proto::methods::Empty {}).await {
            if let Ok(data) = mmux_proto::value::to_value(&l) {
                self.sh.stats.lock().unwrap().refreshes_lagged += 1;
                let _ = self.sh.events.send(Event { topic: REFRESH_TOPIC.into(), data });
            }
        }
    }

    /// Wait for each drop, then reconnect per classification.
    async fn supervise(self, mut client: Client, mut diag: StreamDiag) {
        loop {
            match self.reconnect_once(&client, &mut diag).await {
                Some((c, d)) => {
                    self.install_client(&c).await;
                    client = c;
                    diag = d;
                }
                None => return,
            }
        }
    }

    /// One drop → reconnected client (None = gave up / closed).
    async fn reconnect_once(&self, client: &Client, diag: &mut StreamDiag) -> Option<(Client, StreamDiag)> {
        let why = client.closed().await;
        if matches!(*self.sh.state.borrow(), ConnState::Closed) {
            return None;
        }
        let _ = self.sh.client.send_replace(None);
        let mut failure = diag.failure("drop", why).await;
        let up = self.sh.connected_at.lock().unwrap().map(|t| ms(t.elapsed()));
        tracing::warn!(host = %self.sh.name, err = %failure, up_ms = up, "host connection lost; reconnecting");
        self.sh.ui.log(&format!("{}: connection lost: {failure}", self.sh.name));
        self.broadcast_panes(PaneOutput::Reconnecting(failure.to_string())).await;
        let started = Instant::now();
        // F12: one backoff across drops; only a connection that stayed up
        // `healthy_after` earns a reset. Flapping links keep backing off.
        let healthy = self.sh.connected_at.lock().unwrap().is_some_and(|t| t.elapsed() >= self.sh.opts.healthy_after);
        if healthy {
            self.sh.backoff.lock().unwrap().reset();
        }
        let mut class = Class::Retry; // a drop of a working stream: retry first
        let mut reauths = 0;
        let mut rebootstrapped = false;
        let mut failed_at = Instant::now();
        let mut again = false;
        loop {
            if matches!(*self.sh.state.borrow(), ConnState::Closed) {
                return None;
            }
            let attempt = self.sh.backoff.lock().unwrap().attempts + 1;
            let _ = self.sh.state.send_replace(ConnState::Reconnecting { attempt, reason: failure.to_string() });
            let need = if std::mem::take(&mut again) { Need::Cached } else { match class {
                Class::Fatal => {
                    self.give_up(failure).await;
                    return None;
                }
                Class::Reauth => {
                    reauths += 1;
                    if reauths > self.sh.opts.max_reauth {
                        self.give_up(failure).await;
                        return None;
                    }
                    self.sh.ui.step(&format!("{}: re-authenticating", self.sh.name), StepState::Running);
                    Need::Fresh { since: failed_at }
                }
                Class::Retry => {
                    if let Some(dl) = self.sh.opts.reconnect_deadline {
                        if started.elapsed() > dl {
                            self.give_up(failure).await;
                        return None;
                        }
                    }
                    let d = self.sh.backoff.lock().unwrap().next_delay();
                    tracing::debug!(host = %self.sh.name, attempt, delay_ms = ms(d), "host reconnect: backing off");
                    tokio::select! {
                        _ = tokio::time::sleep(d) => {}
                        _ = self.sh.wake.notified() => {
                            tracing::debug!(host = %self.sh.name, attempt, "host reconnect: kicked, dialing now");
                            self.sh.backoff.lock().unwrap().reset();
                        }
                    }
                    Need::Cached
                }
            } };
            self.sh.ui.before_reconnect().await;
            if matches!(*self.sh.state.borrow(), ConnState::Closed) {
                return None;
            }
            match self.establish(need, false).await {
                Ok((c, d)) => {
                    tracing::info!(
                        host = %self.sh.name,
                        transport = %self.transport_label(),
                        attempt,
                        version = c.welcome().map(|w| w.daemon_version).unwrap_or_default(),
                        dur_ms = ms(started.elapsed()),
                        "host reconnected"
                    );
                    self.sh.ui.step(&format!("{}: reconnected", self.sh.name), StepState::Ok);
                    return Some((c, d));
                }
                Err(mut f) => {
                    failed_at = Instant::now();
                    match self.next_step(&mut f, &mut rebootstrapped).await {
                        Next::Again => again = true,
                        Next::Class(c) => class = c,
                    }
                    failure = f;
                }
            }
        }
    }

    async fn give_up(&self, f: Failure) {
        tracing::error!(host = %self.sh.name, err = %f, "host reconnect gave up");
        let _ = self.sh.state.send_replace(ConnState::Failed(f.to_string()));
        self.broadcast_panes(PaneOutput::Failed(f.to_string())).await;
    }

    async fn broadcast_panes(&self, o: PaneOutput) {
        let slots: Vec<Arc<PaneSlot>> = self.sh.panes.lock().unwrap().values().cloned().collect();
        for s in slots {
            *s.input.lock().unwrap() = None;
            let _ = s.tx.send(o.clone()).await;
        }
    }

    /// Hook a fresh channel to a slot: deliver the start, forward DATA.
    async fn wire(&self, slot: &Arc<PaneSlot>, start: AttachStart, mut ch: PaneChannel) {
        if let AttachStart::Snapshot(s) = start {
            slot.reset(s).await;
        }
        *slot.input.lock().unwrap() = Some(ch.input());
        let s2 = slot.clone();
        let sh = Arc::downgrade(&self.sh);
        let h = tokio::spawn(async move {
            while let Some(m) = ch.recv().await {
                match m {
                    ChanMsg::Data { seq, bytes } => {
                        if let Some((seq, bytes)) = s2.accept(seq, bytes) {
                            if s2.tx.send(PaneOutput::Data { seq, bytes }).await.is_err() {
                                return;
                            }
                        }
                    }
                    ChanMsg::Close(r) => {
                        let _ = s2.tx.send(PaneOutput::Closed(r)).await;
                        if let Some(sh) = sh.upgrade() {
                            sh.panes.lock().unwrap().remove(&s2.pane);
                        }
                        return;
                    }
                    ChanMsg::Resync(snap) => {
                        // chunks (if any) precede the channel's next DATA
                        let snap = match ch.client().complete_snapshot(snap).await {
                            Ok(s) => s,
                            Err(_) => return, // connection lost: supervisor reattaches
                        };
                        if !s2.reset(snap).await {
                            return;
                        }
                    }
                    ChanMsg::Lost(_) => return, // supervisor takes over
                    ChanMsg::Frame(_) => {}
                }
            }
        });
        if let Some(old) = slot.forwarder.lock().unwrap().replace(h) {
            old.abort();
        }
    }

    /// pane.resync: fetch a fresh snapshot and reset the consumer.
    async fn resync(&self, pane: PaneId) {
        let slot = self.sh.panes.lock().unwrap().get(&pane).cloned();
        let (Some(slot), Some(c)) = (slot, self.client()) else { return };
        match c.pane_snapshot(pane).await {
            Ok(s) => {
                slot.reset(s).await;
            }
            Err(e) => tracing::debug!(host = %self.sh.name, pane = %pane, err = %e, "pane resync snapshot failed"),
        }
    }

    // ------------------------------------------------------------ public API

    pub fn name(&self) -> &str { &self.sh.name }

    pub fn state(&self) -> watch::Receiver<ConnState> { self.sh.state.subscribe() }

    pub fn stats(&self) -> Stats { self.sh.stats.lock().unwrap().clone() }

    /// `quic …` / `ssh (why)` / the connector kind: for log lines.
    fn transport_label(&self) -> String { self.transport().map(|t| t.to_string()).unwrap_or_else(|| self.sh.connector.kind().to_owned()) }

    /// The transport of the current / last stream (quic, or ssh + why);
    /// None for connectors that are only their own kind.
    pub fn transport(&self) -> Option<crate::connector::TransportInfo> { self.sh.connector.transport() }

    /// Panes currently followed (re-attached after a reconnect).
    pub fn attached(&self) -> Vec<PaneId> { self.sh.panes.lock().unwrap().keys().copied().collect() }

    /// Current client, if connected.
    pub fn client(&self) -> Option<Client> { self.sh.client.borrow().clone() }

    /// Wait (up to `timeout`) for a connected client.
    pub async fn wait_client(&self, timeout: Duration) -> Result<Client, ConnError> {
        let mut rx = self.sh.client.subscribe();
        let fut = async {
            loop {
                if let Some(c) = rx.borrow_and_update().clone() {
                    if !c.is_closed() {
                        return Ok(c);
                    }
                }
                if let ConnState::Failed(f) = &*self.sh.state.borrow() {
                    return Err(ConnError::Closed(f.clone()));
                }
                if rx.changed().await.is_err() {
                    return Err(ConnError::Closed("host connection dropped".into()));
                }
            }
        };
        tokio::time::timeout(timeout, fut).await.map_err(|_| ConnError::Timeout("reconnect".into()))?
    }

    /// Typed call on the current connection (waits through a reconnect).
    pub async fn call<M: Method>(&self, p: &M::Params) -> Result<M::Result, ConnError> {
        let c = self.wait_client(self.sh.opts.client.call_timeout).await?;
        c.call::<M>(p).await
    }

    /// Untyped call (methods newer than this build's proto, e.g. `git.discard`).
    pub async fn call_raw(&self, method: &str, params: mmux_proto::Value) -> Result<mmux_proto::Value, ConnError> {
        let c = self.wait_client(self.sh.opts.client.call_timeout).await?;
        c.call_raw(method, params).await
    }

    /// Stable event stream (all connections).
    pub fn events(&self) -> broadcast::Receiver<Event> { self.sh.events.subscribe() }

    /// Set the topics (re-sent after every reconnect).
    pub async fn subscribe(&self, topics: &[String]) -> Result<(), ConnError> {
        *self.sh.topics.lock().unwrap() = topics.to_vec();
        let c = self.wait_client(self.sh.opts.client.call_timeout).await?;
        c.subscribe(&self.effective_topics()).await
    }

    fn new_slot(&self, pane: PaneId, size: Option<Size>) -> (Arc<PaneSlot>, mpsc::Receiver<PaneOutput>) {
        let (tx, rx) = mpsc::channel(256);
        let slot = Arc::new(PaneSlot {
            pane,
            tx,
            next_seq: Mutex::new(None),
            input: Mutex::new(None),
            size: Mutex::new(size),
            forwarder: Mutex::new(None),
        });
        (slot, rx)
    }

    /// Attach to `pane` (snapshot first); output survives reconnects.
    pub async fn attach(&self, pane: PaneId, size: Option<Size>) -> Result<AttachedPane, ConnError> {
        let c = self.wait_client(self.sh.opts.client.call_timeout).await?;
        let (r, ch) = c.pane_attach(pane, None).await?;
        let (slot, rx) = self.new_slot(pane, size);
        self.sh.panes.lock().unwrap().insert(pane, slot.clone());
        self.wire(&slot, r.start, ch).await;
        if let Some(sz) = size {
            let _ = c.pane_resize(pane, sz.cols, sz.rows).await;
        }
        Ok(AttachedPane { pane, rx, slot, conn: self.clone() })
    }

    /// `pane.spawn` (already attached for us).
    pub async fn spawn(&self, p: &PaneSpawnParams) -> Result<(Pane, AttachedPane), ConnError> {
        let c = self.wait_client(self.sh.opts.client.call_timeout).await?;
        let (r, ch) = c.pane_spawn(p).await?;
        let (slot, rx) = self.new_slot(r.pane.id, Some(p.size));
        *slot.next_seq.lock().unwrap() = Some(0);
        self.sh.panes.lock().unwrap().insert(r.pane.id, slot.clone());
        self.wire(&slot, AttachStart::Resumed { seq: 0 }, ch).await;
        Ok((r.pane.clone(), AttachedPane { pane: r.pane.id, rx, slot, conn: self.clone() }))
    }

    /// The network changed (a mobile client's reachability callback, Wi-Fi
    /// back): if a reconnect is waiting out its backoff, dial now and restart
    /// the backoff from its minimum. No effect while connected or dialing.
    pub fn kick(&self) {
        tracing::debug!(parent: &self.sh.span, host = %self.sh.name, "host kick");
        self.sh.wake.notify_waiters();
    }

    /// Stop reconnecting and close.
    pub fn close(&self) {
        tracing::info!(parent: &self.sh.span, host = %self.sh.name, "host closed");
        let _ = self.sh.state.send_replace(ConnState::Closed);
        if let Some(h) = self.sh.refresher.lock().unwrap().take() {
            h.abort();
        }
        if let Some(h) = self.sh.supervisor.lock().unwrap().take() {
            h.abort();
        }
        if let Some(c) = self.client() {
            c.shutdown("closed by client");
        }
        let _ = self.sh.client.send_replace(None);
    }
}

/// An attached pane whose output stream survives reconnects.
pub struct AttachedPane {
    pub pane: PaneId,
    rx: mpsc::Receiver<PaneOutput>,
    slot: Arc<PaneSlot>,
    conn: HostConn,
}

impl AttachedPane {
    pub async fn recv(&mut self) -> Option<PaneOutput> { self.rx.recv().await }

    /// Next byte offset the consumer expects (resume point).
    pub fn next_seq(&self) -> Option<u64> { *self.slot.next_seq.lock().unwrap() }

    /// Send keystrokes; fails while reconnecting.
    pub async fn input(&self, bytes: &[u8]) -> Result<(), ConnError> {
        let i = self.slot.input.lock().unwrap().clone();
        match i {
            Some(i) => i.send(bytes).await,
            None => Err(ConnError::Closed("reconnecting".into())),
        }
    }

    /// Resize (remembered and re-applied after reconnect).
    pub async fn resize(&self, cols: u16, rows: u16) -> Result<(), ConnError> {
        *self.slot.size.lock().unwrap() = Some(Size { cols, rows });
        match self.conn.client() {
            Some(c) => c.pane_resize(self.pane, cols, rows).await,
            None => Ok(()),
        }
    }

    /// `pane.detach` and stop following.
    pub async fn detach(self) -> Result<(), ConnError> {
        self.forget();
        match self.conn.client() {
            Some(c) => c.pane_detach(self.pane).await,
            None => Ok(()),
        }
    }

    pub fn conn(&self) -> &HostConn { &self.conn }

    /// Redraw: fetch a fresh snapshot and deliver it as a Reset (e.g. after
    /// the terminal was lent to a prompt).
    pub async fn refresh(&self) -> Result<(), ConnError> {
        let c = self.conn.wait_client(self.conn.sh.opts.client.call_timeout).await?;
        let s = c.pane_snapshot(self.pane).await?;
        self.slot.reset(s).await;
        Ok(())
    }

    /// Stop following: drop our slot (not a newer attach of the same pane)
    /// and the forwarder; its PaneChannel's drop sends CLOSE = detach.
    fn forget(&self) {
        {
            let mut panes = self.conn.sh.panes.lock().unwrap();
            if panes.get(&self.pane).is_some_and(|s| Arc::ptr_eq(s, &self.slot)) {
                panes.remove(&self.pane);
            }
        }
        if let Some(h) = self.slot.forwarder.lock().unwrap().take() {
            h.abort();
        }
    }
}

/// F11: a view dropped without `detach()` is not re-attached on reconnect
/// and stops costing the daemon a subscriber queue and a size vote.
impl Drop for AttachedPane {
    fn drop(&mut self) { self.forget(); }
}
