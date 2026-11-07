//! Link session frames (CONTRACTS §5.2; bead f13): msgpack (named) `LinkMsg`,
//! tag field `t`.

use bytes::Bytes;

use crate::driver::LinkError;

/// Session protocol version (`hello.proto`).
pub const LINK_PROTO: u32 = 1;
/// Max payload of one `data` frame.
pub const MAX_DATA: usize = 64 * 1024;

/// One session frame. Wire tags: `hello`, `welcome`, `proof`, `data`, `ack`,
/// `ping`, `pong`, `close`.
///
/// Note: §5.2 names the ping/pong field `t`, which is also the tag; f13 picks
/// the encoding (`ms` here is the sender's clock in ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkMsg {
    Hello { proto: u32, node: String, fabric: String, session: Option<String>, rx: u64, nonce: [u8; 32], token: Option<String> },
    Welcome { session: String, resumed: bool, rx: u64, hub: String, nonce: [u8; 32] },
    /// `sig = "ed25519:<b64>"` over `transcript()`.
    Proof { sig: String },
    Data { seq: u64, ack: u64, b: Bytes },
    Ack { ack: u64 },
    Ping { ms: u64 },
    Pong { ms: u64 },
    Close { code: String, reason: String },
}

impl LinkMsg {
    /// Encode to one link frame (≤ `MAX_LINK_FRAME`).
    pub fn encode(&self) -> Result<Bytes, LinkError> {
        // stub: f13
        Err(LinkError::not_implemented("f13"))
    }

    /// Decode one link frame; unknown `t` → `Protocol`.
    pub fn decode(frame: &[u8]) -> Result<LinkMsg, LinkError> {
        // stub: f13
        let _ = frame;
        Err(LinkError::not_implemented("f13"))
    }
}
