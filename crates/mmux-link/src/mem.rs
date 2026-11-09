//! In-memory link driver for tests (real, f01): connected [`LinkConn`] pairs
//! over tokio channels, a [`MemDriver`]/[`MemListener`] pair that dials by URL,
//! and [`MemCut`] to drop a connection the way a dead TCP link would.
//!
//! ```text
//!  a.tx ──► pump ──► b.rx        cut(reason): both pumps stop, frames in flight
//!  a.rx ◄── pump ◄── b.tx        are lost, both `closed` = Some(reason)
//! ```
//!
//! Needs a tokio runtime (the pumps are tasks).

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::{
    sync::{mpsc, watch},
    task::AbortHandle,
};

use crate::driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener, LINK_CHANNEL};

/// Reason set when one side drops its `tx` or `rx`.
pub const PEER_CLOSED: &str = "peer closed";

struct PairCtl {
    closed: [watch::Sender<Option<String>>; 2],
    done: AtomicBool,
    pumps: Mutex<Vec<AbortHandle>>,
}

impl PairCtl {
    fn close(&self, reason: &str) {
        if self.done.swap(true, Ordering::SeqCst) {
            return;
        }
        for c in &self.closed {
            c.send_replace(Some(reason.to_owned()));
        }
        for p in self.pumps.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            p.abort();
        }
    }

    fn register(&self, h: AbortHandle) {
        let mut pumps = self.pumps.lock().unwrap_or_else(|e| e.into_inner());
        if self.done.load(Ordering::SeqCst) {
            h.abort();
        } else {
            pumps.push(h);
        }
    }
}

/// Cuts one connection pair (both ends see `closed = Some(reason)` and `rx` ends).
#[derive(Clone)]
pub struct MemCut(Arc<PairCtl>);

impl MemCut {
    pub fn cut(&self, reason: &str) { self.0.close(reason) }
    pub fn is_closed(&self) -> bool { self.0.done.load(Ordering::SeqCst) }
}

impl std::fmt::Debug for MemCut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("MemCut").field("closed", &self.is_closed()).finish() }
}

/// Two connected ends. Call inside a tokio runtime.
pub fn pair(a_describe: &str, b_describe: &str) -> (LinkConn, LinkConn, MemCut) {
    let (a_closed_tx, a_closed) = watch::channel(None);
    let (b_closed_tx, b_closed) = watch::channel(None);
    let ctl = Arc::new(PairCtl { closed: [a_closed_tx, b_closed_tx], done: AtomicBool::new(false), pumps: Mutex::new(Vec::new()) });
    let (a_tx, a_out) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    let (b_tx, b_out) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    let (a_in_tx, a_rx) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    let (b_in_tx, b_rx) = mpsc::channel::<Bytes>(LINK_CHANNEL);
    for (mut from, to) in [(a_out, b_in_tx), (b_out, a_in_tx)] {
        let c = ctl.clone();
        let h = tokio::spawn(async move {
            while let Some(f) = from.recv().await {
                if to.send(f).await.is_err() {
                    break;
                }
            }
            c.close(PEER_CLOSED);
        });
        ctl.register(h.abort_handle());
    }
    let a = LinkConn { tx: a_tx, rx: a_rx, closed: a_closed, describe: a_describe.to_owned() };
    let b = LinkConn { tx: b_tx, rx: b_rx, closed: b_closed, describe: b_describe.to_owned() };
    (a, b, MemCut(ctl))
}

type Inbound = mpsc::Sender<(LinkConn, String)>;

#[derive(Default)]
struct MemNet {
    listeners: Mutex<BTreeMap<String, Inbound>>,
    live: Mutex<Vec<MemCut>>,
    refuse: AtomicBool,
    dials: AtomicU64,
}

/// Dials [`MemListener`]s registered on the same driver (or its clones) by URL.
#[derive(Clone)]
pub struct MemDriver {
    name: String,
    net: Arc<MemNet>,
}

impl Default for MemDriver {
    fn default() -> Self { Self::new() }
}

impl MemDriver {
    pub fn new() -> Self { Self::named("mem") }

    pub fn named(name: &str) -> Self { Self { name: name.to_owned(), net: Arc::default() } }

    /// Register a listener at `url` (replaces an older one at the same URL).
    pub fn listen(&self, url: &str) -> MemListener {
        let (tx, rx) = mpsc::channel(LINK_CHANNEL);
        self.net.listeners.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_owned(), tx);
        MemListener { url: url.to_owned(), rx: tokio::sync::Mutex::new(rx) }
    }

    /// Cut every live connection made by this driver; returns how many.
    pub fn cut(&self, reason: &str) -> usize {
        let live: Vec<MemCut> = self.net.live.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        let n = live.iter().filter(|c| !c.is_closed()).count();
        for c in live {
            c.cut(reason);
        }
        n
    }

    /// While `true`, dials fail with [`LinkError::Dial`] (hub unreachable).
    pub fn set_refuse(&self, refuse: bool) { self.net.refuse.store(refuse, Ordering::SeqCst) }

    /// Dial attempts so far.
    pub fn dials(&self) -> u64 { self.net.dials.load(Ordering::SeqCst) }

    /// Connections not yet closed.
    pub fn live(&self) -> usize { self.net.live.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|c| !c.is_closed()).count() }
}

#[async_trait]
impl LinkDriver for MemDriver {
    fn name(&self) -> &str { &self.name }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        let n = self.net.dials.fetch_add(1, Ordering::SeqCst) + 1;
        if self.net.refuse.load(Ordering::SeqCst) {
            return Err(LinkError::Dial(format!("{}: refused", t.url)));
        }
        let inbound = self.net.listeners.lock().unwrap_or_else(|e| e.into_inner()).get(&t.url).cloned();
        let Some(inbound) = inbound else { return Err(LinkError::Dial(format!("{}: no listener", t.url))) };
        let (client, server, cut) = pair(&format!("{} {}", self.name, t.url), &format!("{} {} (accepted)", self.name, t.url));
        inbound.send((server, format!("mem:{n}"))).await.map_err(|_| LinkError::Dial(format!("{}: listener closed", t.url)))?;
        let mut live = self.net.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|c| !c.is_closed());
        live.push(cut);
        Ok(client)
    }
}

/// Accepts connections dialed to its URL on a [`MemDriver`].
pub struct MemListener {
    url: String,
    rx: tokio::sync::Mutex<mpsc::Receiver<(LinkConn, String)>>,
}

#[async_trait]
impl LinkListener for MemListener {
    async fn accept(&self) -> Result<(LinkConn, String), LinkError> {
        self.rx.lock().await.recv().await.ok_or_else(|| LinkError::Closed("listener closed".into()))
    }

    fn local_url(&self) -> String { self.url.clone() }

    fn fingerprint(&self) -> Option<String> { None }
}
