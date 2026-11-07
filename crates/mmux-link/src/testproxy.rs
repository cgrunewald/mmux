//! A tiny HTTP CONNECT proxy on loopback for tests (CONTRACTS §5.3.6; bead f14).
//! Test support only.

use std::{
    io,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64},
        Arc,
    },
};

/// What the proxy saw, and a switch to refuse.
#[derive(Debug, Default)]
pub struct ProxyCounters {
    pub connects: AtomicU64,
    pub bytes: AtomicU64,
    /// When set, CONNECT → 403.
    pub deny: AtomicBool,
}

/// The proxy.
pub struct CONNECTProxy;

impl CONNECTProxy {
    /// Bind `127.0.0.1:0` and serve until the runtime ends.
    pub async fn start() -> io::Result<(SocketAddr, Arc<ProxyCounters>)> {
        // stub: f14
        Err(io::Error::other("test CONNECT proxy not implemented (f14)"))
    }
}
