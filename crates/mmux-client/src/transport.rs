//! QUIC transport for a phone: a [`Connector`] that [`HostConn`] drives
//! (reconnect, backoff, resume), plus the mobile-only controls.
//!
//! ```text
//! open_stream ─ suspended? wait for resume()
//!             ─ race every pairing addr (250 ms apart), first authenticated stream wins
//!               pin = any daemon fingerprint from the pairing (rotation-friendly)
//! network_changed() ─ live connection: rebind to a fresh UDP socket → QUIC migration, same stream
//!                   ─ reconnecting:   HostConn::kick → dial now instead of after the backoff
//! suspend()   ─ close the connection, hold new dials until resume()
//! pairing     ─ the first stream sends `pair.claim{token,label}` before hello (crate::claim)
//! ```
//!
//! [`HostConn`]: mmux_core::conn::HostConn

use std::{
    net::{SocketAddr, UdpSocket},
    sync::Mutex,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{stream::FuturesUnordered, StreamExt};
use mmux_core::connector::{classify, quic::AUTH, Class, Connector, Failure, Need, Output, Stream, Ui};
use mmux_quic::{ClientOpts, Fingerprint, Identity, QuicError, QuicStream};
use tokio::sync::watch;

use crate::claim::{claim_on, ClaimError, ClaimParams, Claimed};

/// Delay between starting dials to successive addresses.
const STAGGER: Duration = Duration::from_millis(250);

/// The current QUIC connection (for migration and deliberate drops).
struct Live {
    conn: mmux_quic::quinn::Connection,
    endpoint: mmux_quic::quinn::Endpoint,
}

pub struct QuicDialer {
    host: String,
    addrs: Vec<String>,
    pins: Vec<Fingerprint>,
    identity: Identity,
    pub(crate) connect_timeout: Duration,
    live: Mutex<Option<Live>>,
    suspended: watch::Sender<bool>,
    /// Index of the address that worked last (dialed first next time).
    last_good: Mutex<usize>,
    /// Pairing: claim this token on the next stream (then cleared).
    claim: Mutex<Option<ClaimParams>>,
    claimed: Mutex<Option<Claimed>>,
    /// Bumped whenever we close the connection ourselves (suspend, drop):
    /// pane input written after that is queued, not lost in a dead socket.
    epoch: watch::Sender<u64>,
}

/// Failure stage of a refused `pair.claim` (Fatal: a new dial won't fix it).
pub const STAGE_CLAIM: &str = "claim";

impl QuicDialer {
    pub fn new(host: &str, addrs: Vec<String>, pins: Vec<Fingerprint>, identity: Identity) -> Self {
        Self {
            host: host.to_owned(),
            addrs,
            pins,
            identity,
            connect_timeout: Duration::from_secs(8),
            live: Mutex::new(None),
            suspended: watch::channel(false).0,
            last_good: Mutex::new(0),
            claim: Mutex::new(None),
            claimed: Mutex::new(None),
            epoch: watch::channel(0).0,
        }
    }

    /// See the `epoch` field.
    pub fn epoch(&self) -> watch::Receiver<u64> { self.epoch.subscribe() }

    /// Claim `p` (a one-time pairing token) on the next stream.
    pub fn set_claim(&self, p: ClaimParams) { *self.claim.lock().unwrap() = Some(p); }

    /// The daemon's answer to the claim, once made.
    pub fn claimed(&self) -> Option<Claimed> { self.claimed.lock().unwrap().clone() }

    pub fn is_suspended(&self) -> bool { *self.suspended.borrow() }

    /// Close the connection and hold new dials (app went to the background).
    pub fn suspend(&self) {
        self.suspended.send_replace(true);
        self.drop_connection("suspended");
    }

    /// Let dials through again (app is in the foreground).
    pub fn resume(&self) { self.suspended.send_replace(false); }

    /// Close the current QUIC connection (the stream errors; HostConn reconnects).
    pub fn drop_connection(&self, why: &str) {
        self.epoch.send_modify(|e| *e += 1);
        if let Some(l) = self.live.lock().unwrap().take() {
            tracing::debug!(host = %self.host, why, "mobile quic: closing connection");
            l.conn.close(0u32.into(), why.as_bytes());
        }
    }

    /// Move the live connection to a fresh UDP socket (new interface/port):
    /// QUIC path migration, the stream carries on. `Ok(false)`: nothing live.
    pub fn rebind(&self) -> std::io::Result<bool> {
        let g = self.live.lock().unwrap();
        let Some(l) = g.as_ref() else { return Ok(false) };
        if l.conn.close_reason().is_some() {
            return Ok(false);
        }
        let any: SocketAddr = if l.conn.remote_address().is_ipv6() { "[::]:0".parse().unwrap() } else { "0.0.0.0:0".parse().unwrap() };
        l.endpoint.rebind(UdpSocket::bind(any)?)?;
        tracing::debug!(host = %self.host, remote = %l.conn.remote_address(), "mobile quic: rebound (migration)");
        Ok(true)
    }

    /// Local UDP address of the live connection (diagnostics, tests).
    pub fn local_addr(&self) -> Option<SocketAddr> { self.live.lock().unwrap().as_ref().and_then(|l| l.endpoint.local_addr().ok()) }

    /// Whether a connection is up right now.
    pub fn is_live(&self) -> bool { self.live.lock().unwrap().as_ref().is_some_and(|l| l.conn.close_reason().is_none()) }

    async fn dial_one(&self, addr: &str) -> Result<QuicStream, QuicError> {
        let mut pin = self.pins[0];
        loop {
            let mut opts = ClientOpts::new(self.identity.clone(), pin);
            opts.connect_timeout = self.connect_timeout;
            match mmux_quic::connect(addr, &opts).await {
                // a rotated daemon identity that the pairing listed: re-dial pinned to it
                Err(QuicError::PinMismatch { got, .. }) if got != pin && self.pins.contains(&got) => pin = got,
                r => return r,
            }
        }
    }

    /// Race the addresses (last good one first, then 250 ms apart).
    async fn dial(&self) -> Result<(usize, QuicStream), Vec<(String, QuicError)>> {
        let first = *self.last_good.lock().unwrap();
        let n = self.addrs.len();
        let mut order: Vec<usize> = (0..n).map(|i| (first + i) % n).collect();
        order.dedup();
        let mut tries: FuturesUnordered<_> = order
            .into_iter()
            .enumerate()
            .map(|(k, i)| async move {
                if k > 0 {
                    tokio::time::sleep(STAGGER * k as u32).await;
                }
                (i, self.dial_one(&self.addrs[i]).await)
            })
            .collect();
        let mut errs = Vec::new();
        while let Some((i, r)) = tries.next().await {
            match r {
                Ok(s) => return Ok((i, s)),
                Err(e) => errs.push((self.addrs[i].clone(), e)),
            }
        }
        Err(errs)
    }
}

#[async_trait]
impl Connector for QuicDialer {
    fn kind(&self) -> &'static str { "quic" }

    async fn prepare(&self, _ui: &Ui, _need: Need) -> Result<(), Failure> { Ok(()) }

    async fn exec(&self, _argv: &[&str], _stdin: Option<Bytes>) -> Result<Output, Failure> {
        Err(Failure::new("exec", "mobile client: QUIC carries only the mmux protocol"))
    }

    async fn open_stream(&self, _ui: &Ui) -> Result<Stream, Failure> {
        // background: hold the dial (HostConn stays "reconnecting") until resume()
        let mut rx = self.suspended.subscribe();
        while *rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return Err(Failure::new("stream", "closed"));
            }
        }
        let t0 = std::time::Instant::now();
        match self.dial().await {
            Ok((i, mut s)) => {
                let pending = self.claim.lock().unwrap().clone();
                if let Some(p) = pending {
                    match claim_on(&mut s, &p, self.connect_timeout.max(Duration::from_secs(10))).await {
                        Ok(c) => {
                            tracing::info!(host = %self.host, fp = %c.fingerprint, "mobile quic: paired");
                            *self.claim.lock().unwrap() = None;
                            *self.claimed.lock().unwrap() = Some(c);
                        }
                        Err(ClaimError::Refused { code, message }) => {
                            tracing::warn!(host = %self.host, %code, %message, "mobile quic: pairing refused");
                            return Err(Failure::new(STAGE_CLAIM, format!("{code}: {message}")));
                        }
                        Err(ClaimError::Io(e)) => return Err(Failure::new("stream", e)),
                    }
                }
                *self.last_good.lock().unwrap() = i;
                tracing::debug!(host = %self.host, addr = %self.addrs[i], peer = %s.remote_address(), dur_ms = t0.elapsed().as_millis() as u64, "mobile quic: connected");
                if let Some(endpoint) = s.endpoint().cloned() {
                    *self.live.lock().unwrap() = Some(Live { conn: s.connection().clone(), endpoint });
                }
                let describe = format!("quic {} ({})", self.addrs[i], s.remote_address());
                Ok(Stream::new(Box::new(s), describe))
            }
            Err(errs) => {
                let auth = errs.iter().any(|(_, e)| e.is_auth());
                let text = errs.iter().map(|(a, e)| format!("{a}: {e}")).collect::<Vec<_>>().join("; ");
                tracing::warn!(host = %self.host, auth, err = %text, "mobile quic: dial failed");
                Err(Failure::new("stream", if auth { format!("{AUTH}: {text}") } else { text }))
            }
        }
    }

    /// Auth (pin mismatch, unpaired phone) and incompatible daemons are Fatal;
    /// everything else (no network, timeouts, drops) retries forever.
    fn classify(&self, f: &Failure) -> Class {
        if f.stage == classify::STAGE_INCOMPATIBLE || f.stage == classify::STAGE_UPGRADE || f.stage == STAGE_CLAIM {
            return Class::Fatal;
        }
        let text = format!("{} {}", f.message, f.stderr);
        if text.contains(AUTH) || mmux_quic::net::is_auth_message(&text) {
            return Class::Fatal;
        }
        Class::Retry
    }

    fn remote(&self) -> bool { false }

    async fn restart_daemon(&self) -> Result<Output, Failure> {
        Err(Failure::new(classify::STAGE_UPGRADE, "a phone cannot restart the host's daemon; upgrade it from the Mac"))
    }
}
