//! `transport = "auto"` (the default for ssh hosts): QUIC for the byte
//! stream when it works, the ssh bridge when it doesn't, ssh for everything
//! else (probe, install, provisioning).
//!
//! QUIC runs over Tailscale by default: the host listens on its tailnet
//! addresses only and this Mac dials them. No tailnet on either side → ssh
//! (`quic_bind` on the host config is the escape hatch for hosts without it).
//!
//! ```text
//! open_stream
//!  ├─ not provisioned / the daemon refused our cert / host had no tailnet address
//!  │     → ssh exec: mmuxd quic-provision (pins this Mac's cert, [quic] listen = "tailnet:7787",
//!  │       SIGHUP → listener up; sessions untouched; reports the host's Tailscale IPs)
//!  ├─ host has no Tailscale address / this Mac has none → ssh ("no tailscale on …")
//!  ├─ endpoint known, UDP not failed on this network in quic_retry → QUIC to the tailnet IP, quic_timeout (1.5 s)
//!  │     ok             → stream (Wi-Fi changes: connection migration, no reconnect)
//!  │     pin mismatch   → Fatal error, never re-paired silently (could be an attack)
//!  │     other failure  → remember (host, network); log; fall through
//!  └─ ssh bridge (`mmuxd bridge`)                              transport = "quic": no fallback
//! ```
//!
//! ssh `prepare` (askpass, ControlMaster) runs lazily, on the first ssh use
//! after each `prepare`: a reconnect that QUIC serves needs no ssh at all.

use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;
use mmux_quic::{ClientOpts, QuicError};

use super::{
    classify,
    config::Transport,
    ssh::SshConnector,
    transport::{self, Active, Failed, ProvisionReq, Store},
    Class, Connector, Failure, Need, Output, Stream, Ui,
};

/// Failure message prefix of a QUIC pin mismatch (Fatal).
pub const PIN_MISMATCH: &str = "QUIC pin mismatch";

/// The transport a connection uses, for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportInfo {
    /// `quic` | `ssh`.
    pub transport: &'static str,
    /// Why not QUIC (None when on QUIC).
    pub reason: Option<String>,
    pub addr: String,
}

impl std::fmt::Display for TransportInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reason {
            None => write!(f, "{} {}", self.transport, self.addr),
            Some(r) => write!(f, "{} ({r})", self.transport),
        }
    }
}

#[derive(Default)]
struct Live {
    /// `prepare` was called and ssh has not been prepared since: (ui, need).
    pending: Option<(Ui, Need)>,
    last: Option<TransportInfo>,
    /// Client endpoint of the current QUIC stream (migration, tests).
    endpoint: Option<mmux_quic::quinn::Endpoint>,
}

pub struct AutoConnector {
    /// `[hosts.X]` name: the state key.
    pub host: String,
    pub ssh: SshConnector,
    pub mode: Transport,
    /// Port asked for when provisioning (`quic_port`).
    pub port: Option<u16>,
    /// `quic_addr` (expanded): dial this; else the host's Tailscale address
    /// (or `<ssh HostName>:<port>` with `quic_bind`).
    pub addr: Option<String>,
    /// `quic_bind`: the host listens here instead of its Tailscale addresses.
    pub bind: Option<String>,
    pub timeout: Duration,
    pub retry: Duration,
    /// Client identity dir (default `~/.config/mmux/quic`).
    pub identity_dir: Option<PathBuf>,
    pub store: Store,
    /// Label the host stores with our fingerprint.
    pub label: String,
    /// Network key override (tests); else [`transport::network_key`].
    pub network: Option<String>,
    live: Mutex<Live>,
    /// Serializes ssh prepare.
    ssh_gate: tokio::sync::Mutex<()>,
}

impl AutoConnector {
    pub fn new(host: &str, ssh: SshConnector, mode: Transport) -> Self {
        Self {
            host: host.into(),
            ssh,
            mode,
            port: None,
            addr: None,
            bind: None,
            timeout: transport::DEFAULT_QUIC_TIMEOUT,
            retry: transport::DEFAULT_QUIC_RETRY,
            identity_dir: None,
            store: Store::default(),
            label: transport::this_machine(),
            network: None,
            live: Mutex::default(),
            ssh_gate: tokio::sync::Mutex::new(()),
        }
    }

    fn network(&self) -> String { self.network.clone().unwrap_or_else(transport::network_key) }

    /// What the current / last stream uses.
    pub fn transport_info(&self) -> Option<TransportInfo> { self.live.lock().unwrap().last.clone() }

    /// The QUIC client endpoint of the current stream (rebind it to move to a new socket).
    pub fn quic_endpoint(&self) -> Option<mmux_quic::quinn::Endpoint> { self.live.lock().unwrap().endpoint.clone() }

    /// ssh prepare, once per `prepare` call, on first ssh use.
    async fn ensure_ssh(&self) -> Result<(), Failure> {
        let _g = self.ssh_gate.lock().await;
        let p = self.live.lock().unwrap().pending.take();
        if let Some((ui, need)) = p {
            if let Err(f) = self.ssh.prepare(&ui, need).await {
                // keep it pending: the next ssh use tries again
                self.live.lock().unwrap().pending = Some((ui, need));
                return Err(f);
            }
        }
        Ok(())
    }

    fn set_active(&self, info: TransportInfo, network: &str) {
        let a = Active { transport: info.transport.into(), reason: info.reason.clone(), addr: info.addr.clone(), at_ms: transport::now_ms(), network: network.into() };
        self.store.update(&self.host, |r| r.active = Some(a));
        self.live.lock().unwrap().last = Some(info);
    }

    /// Provision over ssh if this host has no QUIC endpoint yet (or must
    /// redo it). Never fatal: a failure leaves the host on ssh.
    pub async fn provision_if_needed(&self) -> Result<(), String> {
        let rec = self.store.get(&self.host);
        let now = transport::now_ms();
        // the host's listen must match what we ask for (Tailscale, or quic_bind);
        // a tailnet host without a Tailscale address is asked again (it may have one now)
        let listen_ok = if self.bind.is_some() { !rec.tailnet_only() } else { rec.tailnet_only() && !rec.tailnet.is_empty() };
        let fresh = rec.endpoint().is_some() && !rec.needs_provision && rec.target == self.ssh.target && listen_ok;
        if fresh {
            return Ok(());
        }
        if !rec.needs_provision && rec.provision_failed_ms.is_some_and(|t| now.saturating_sub(t) < transport::PROVISION_RETRY.as_millis() as u64) {
            return Err(rec.provision_error.unwrap_or_else(|| "QUIC provisioning failed".into()));
        }
        let id = transport::client_identity(self.identity_dir.as_deref()).map_err(|f| f.to_string())?;
        let me = id.fingerprint();
        let t0 = Instant::now();
        let r = async {
            self.ensure_ssh().await?;
            let req = ProvisionReq { authorize: Some((me, self.label.clone())), listen: true, port: self.port, bind: self.bind.clone(), ..Default::default() };
            transport::provision(&self.ssh, &self.ssh.remote_mmuxd, &req).await
        }
        .await;
        let dur_ms = t0.elapsed().as_millis() as u64;
        match r {
            Ok(rep) if rep.port.is_some() => {
                tracing::info!(host = %self.host, transport = "quic", fingerprint = %rep.fingerprint, port = ?rep.port, listen = ?rep.listen, tailnet = ?rep.tailnet, bound = ?rep.bound, new = ?rep.authorized, dur_ms, "quic: host provisioned over ssh");
                let target = self.ssh.target.clone();
                self.store.update(&self.host, |r| {
                    if r.tailnet != rep.tailnet || r.listen != rep.listen {
                        r.udp_failed.clear(); // a new address: worth trying everywhere again
                    }
                    r.target = target;
                    r.server_fp = Some(rep.fingerprint.clone());
                    r.port = rep.port;
                    r.listen = rep.listen.clone();
                    r.tailnet = rep.tailnet.clone();
                    r.dns_name = rep.dns_name.clone();
                    r.client_fp = Some(me.to_string());
                    r.provisioned_ms = Some(now);
                    r.needs_provision = false;
                    r.provision_error = None;
                    r.provision_failed_ms = None;
                });
                Ok(())
            }
            other => {
                let err = match other {
                    Ok(rep) => rep.note.unwrap_or_else(|| "the host's QUIC listener is not running".into()),
                    Err(f) => f.to_string(),
                };
                tracing::warn!(host = %self.host, transport = "ssh", err = %err, dur_ms, "quic: provisioning failed; staying on ssh");
                self.store.update(&self.host, |r| {
                    r.needs_provision = false;
                    r.provision_error = Some(err.clone());
                    r.provision_failed_ms = Some(now);
                });
                Err(err)
            }
        }
    }

    /// Where to dial, or why not QUIC: `quic_addr`; else the host's Tailscale
    /// address (both sides must be on the tailnet); else (`quic_bind`) `<ssh HostName>:<port>`.
    async fn target(&self, rec: &transport::HostRecord, port: u16) -> Result<String, String> {
        if let Some(a) = &self.addr {
            return Ok(mmux_quic::net::with_default_port(a));
        }
        if rec.tailnet_only() {
            let Some(a) = rec.tailnet_addrs().into_iter().next() else {
                return Err(format!("no tailscale on {}", self.host));
            };
            if !transport::on_tailnet() {
                return Err("no tailscale on this Mac".into());
            }
            return Ok(a);
        }
        let h = self.ssh.hostname().await;
        let h = if h.contains(':') && !h.starts_with('[') { format!("[{h}]") } else { h };
        Ok(format!("{h}:{port}"))
    }

    /// Dial `addr` within `timeout`.
    async fn dial(&self, fp: mmux_quic::Fingerprint, addr: String) -> Result<(mmux_quic::QuicStream, String), QuicError> {
        let id = transport::client_identity(self.identity_dir.as_deref()).map_err(|f| QuicError::Io(std::io::Error::other(f.message)))?;
        let mut opts = ClientOpts::new(id, fp);
        opts.connect_timeout = self.timeout;
        // DNS included in the budget
        let s = tokio::time::timeout(self.timeout, mmux_quic::connect(&addr, &opts)).await.map_err(|_| QuicError::Timeout(self.timeout)).and_then(|r| r)?;
        Ok((s, addr))
    }

    async fn ssh_stream(&self, ui: &Ui, reason: String, network: &str) -> Result<Stream, Failure> {
        if self.mode == Transport::Quic {
            return Err(Failure::new("stream", format!("transport = \"quic\": {reason} (no ssh fallback)")));
        }
        self.ensure_ssh().await?;
        let s = self.ssh.open_stream(ui).await?;
        self.live.lock().unwrap().endpoint = None;
        self.set_active(TransportInfo { transport: "ssh", reason: Some(reason), addr: self.ssh.target.clone() }, network);
        Ok(s)
    }
}

#[async_trait]
impl Connector for AutoConnector {
    /// Still an ssh host (config, bootstrap, `mmux hosts`); see [`Connector::transport`].
    fn kind(&self) -> &'static str { "ssh" }

    async fn prepare(&self, ui: &Ui, need: Need) -> Result<(), Failure> {
        let mut l = self.live.lock().unwrap();
        // a Fresh need (reauth) wins over a pending Cached one
        let need = match (&l.pending, need) {
            (Some((_, n @ Need::Fresh { .. })), Need::Cached) => *n,
            _ => need,
        };
        l.pending = Some((ui.clone(), need));
        Ok(())
    }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        self.ensure_ssh().await?;
        self.ssh.exec(argv, stdin).await
    }

    async fn upload(&self, data: Bytes, dst: &str) -> Result<(), Failure> {
        self.ensure_ssh().await?;
        self.ssh.upload(data, dst).await
    }

    async fn open_stream(&self, ui: &Ui) -> Result<Stream, Failure> {
        let network = self.network();
        let note = self.provision_if_needed().await.err();
        let rec = self.store.get(&self.host);
        let now = transport::now_ms();
        let Some((fp, port)) = rec.endpoint() else {
            let why = format!("QUIC not set up: {}", note.unwrap_or_else(|| "not provisioned".into()));
            return self.ssh_stream(ui, why, &network).await;
        };
        if self.mode == Transport::Auto {
            if let Some(f) = rec.udp_blocked(&network, self.retry, now) {
                let why = format!("fallback: QUIC failed on this network {} s ago: {}", now.saturating_sub(f.at_ms) / 1000, f.err);
                tracing::debug!(host = %self.host, transport = "ssh", err = %f.err, "quic: skipped (failed on this network recently)");
                return self.ssh_stream(ui, why, &network).await;
            }
        }
        let addr = match self.target(&rec, port).await {
            Ok(a) => a,
            Err(why) => {
                tracing::info!(host = %self.host, transport = "ssh", err = %why, "quic: not over Tailscale; using ssh");
                return self.ssh_stream(ui, why, &network).await;
            }
        };
        let t0 = Instant::now();
        match self.dial(fp, addr).await {
            Ok((s, addr)) => {
                let dur_ms = t0.elapsed().as_millis() as u64;
                tracing::info!(host = %self.host, transport = "quic", addr = %addr, peer = %s.remote_address(), dur_ms, "transport: quic");
                let describe = format!("quic {addr} ({})", s.remote_address());
                self.live.lock().unwrap().endpoint = s.endpoint().cloned();
                self.store.update(&self.host, |r| {
                    r.udp_failed.remove(&network);
                });
                self.set_active(TransportInfo { transport: "quic", reason: None, addr }, &network);
                Ok(Stream::new(Box::new(s), describe))
            }
            Err(QuicError::PinMismatch { pinned, got }) => {
                let msg = format!(
                    "{PIN_MISMATCH}: {} presented {got}, this Mac pinned {pinned}. The daemon's identity changed (reinstall?) or someone is intercepting UDP. \
                     Not re-pairing automatically: check the host, then `mmux host unpair {}` and reconnect (or set transport = \"ssh\")",
                    self.host, self.host
                );
                tracing::error!(host = %self.host, transport = "quic", err = %msg, "quic: pin mismatch");
                self.live.lock().unwrap().last = Some(TransportInfo { transport: "quic", reason: Some("pin mismatch: unpair to re-pair".into()), addr: String::new() });
                Err(Failure::new("stream", msg))
            }
            Err(e) => {
                let dur_ms = t0.elapsed().as_millis() as u64;
                let err = e.to_string();
                // refused cert (revoked / pins reset) or a tailnet address that may have
                // changed: provision again (re-learn) on the next connect
                if e.is_auth() || (self.addr.is_none() && rec.tailnet_only()) {
                    self.store.update(&self.host, |r| r.needs_provision = true);
                }
                if self.mode == Transport::Quic {
                    tracing::warn!(host = %self.host, transport = "quic", err = %err, dur_ms, "quic: connect failed (transport = quic: no fallback)");
                    return Err(Failure::new("stream", format!("QUIC: {err}")));
                }
                tracing::warn!(host = %self.host, transport = "ssh", err = %err, dur_ms, network = %network, "quic: failed; falling back to ssh");
                self.store.update(&self.host, |r| {
                    r.udp_failed.insert(network.clone(), Failed { at_ms: transport::now_ms(), err: err.clone() });
                });
                self.ssh_stream(ui, format!("fallback: QUIC {err}"), &network).await
            }
        }
    }

    fn classify(&self, f: &Failure) -> Class {
        let text = format!("{} {}", f.message, f.stderr);
        if text.contains(PIN_MISMATCH) {
            return Class::Fatal;
        }
        let on_quic = self.live.lock().unwrap().last.as_ref().is_some_and(|l| l.transport == "quic" && l.reason.is_none());
        if on_quic && f.stage == "handshake" && mmux_quic::net::is_auth_message(&text) {
            // our certificate was refused after the QUIC handshake: re-provision, ssh meanwhile
            tracing::warn!(host = %self.host, transport = "quic", err = %f, "quic: daemon refused this client; re-provisioning over ssh");
            let network = self.network();
            self.store.update(&self.host, |r| {
                r.needs_provision = true;
                r.udp_failed.insert(network, Failed { at_ms: transport::now_ms(), err: "client certificate refused by the daemon".into() });
            });
            return Class::Retry;
        }
        if on_quic && !matches!(f.stage.as_str(), classify::STAGE_INCOMPATIBLE | classify::STAGE_UPGRADE) {
            // a QUIC drop / timeout: reconnect (the next attempt may fall back to ssh)
            return Class::Retry;
        }
        self.ssh.classify(f)
    }

    fn connected(&self) { self.ssh.connected() }

    async fn restart_daemon(&self) -> Result<Output, Failure> {
        self.ensure_ssh().await?;
        self.ssh.restart_daemon().await
    }

    fn transport(&self) -> Option<TransportInfo> { self.transport_info() }
}
