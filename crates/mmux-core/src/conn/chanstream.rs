//! PORTFWD channels as byte streams on the Mac, and channel ↔ channel splice
//! (docs/relay.html "How a bridge moves bytes").
//!
//! ```text
//!  node A: relay.accepted ch ──► ChanStream::adopt(client_a, ch) ─┐
//!                                                                 ├─ splice(a, b, counters)
//!  node B: resource.portfwd.open{port} ─► ChanStream::open_portfwd(client_b, port) ─┘
//!           bytes_ab: A → B · bytes_ba: B → A · either CLOSE / EOF / Lost ends both
//! ```
//!
//! Flow control is `resource.portfwd.open`'s (see [`super::portfwd`]): we may
//! send the daemon's window at once and then per its CREDIT; we grant CREDIT
//! (every window/4) as we consume.
//!
//! stub: bead 10 (10-chanstream); every method returns `Err` today.

use std::sync::{atomic::AtomicU64, Arc};

use bytes::Bytes;
use mmux_proto::ChannelId;

use super::client::{Client, ConnError};

/// Bytes moved by [`splice`].
#[derive(Debug, Default)]
pub struct SpliceCounters {
    /// a → b
    pub bytes_ab: AtomicU64,
    /// b → a
    pub bytes_ba: AtomicU64,
}

/// One PORTFWD channel on a daemon connection, read and written as bytes.
pub struct ChanStream {
    #[allow(dead_code)] // stub: bead 10
    client: Client,
    channel: ChannelId,
}

fn not_implemented() -> ConnError { ConnError::Closed("ChanStream not implemented".into()) }

impl ChanStream {
    /// `resource.portfwd.open{port}` on `client` + open the channel.
    pub async fn open_portfwd(_client: &Client, _port: u16) -> Result<ChanStream, ConnError> {
        Err(not_implemented()) // stub: bead 10
    }

    /// Take over a channel the daemon already opened (`relay.accepted`).
    pub async fn adopt(_client: &Client, _ch: ChannelId) -> Result<ChanStream, ConnError> {
        Err(not_implemented()) // stub: bead 10
    }

    pub fn channel(&self) -> ChannelId { self.channel }

    /// Next bytes; `Ok(None)` = the peer closed (CLOSE / EOF).
    pub async fn read(&mut self) -> Result<Option<Bytes>, ConnError> {
        Err(not_implemented()) // stub: bead 10
    }

    /// Send `bytes`, waiting for the daemon's CREDIT as needed.
    pub async fn write(&mut self, _bytes: &[u8]) -> Result<(), ConnError> {
        Err(not_implemented()) // stub: bead 10
    }

    /// CLOSE the channel (idempotent).
    pub async fn close(&mut self) {
        // stub: bead 10
    }
}

/// Pump `a` ⇄ `b` until either side ends; counts bytes into `counters`.
pub async fn splice(_a: ChanStream, _b: ChanStream, _counters: Arc<SpliceCounters>) -> Result<(), String> {
    Err("splice not implemented".into()) // stub: bead 10
}
