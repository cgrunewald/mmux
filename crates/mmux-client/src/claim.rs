//! `pair.claim`: the phone's first request to a host it is pairing with
//! (daemon side: mmuxd pre-auth, `mmux_quic::pairing`; docs/mobile.md).
//!
//! ```text
//! QUIC (phone's own cert, daemon pinned) ─► Request{id:1, "pair.claim", {token, label}}
//!   ◄─ ok {fingerprint, label, paired_at_ms}  → same connection: hello, then normal use
//!   ◄─ PermissionDenied "invalid, expired or already used token" | Busy (rate limit) → closed
//! ```
//!
//! Wire types: [`mmux_quic::pairing`] (the daemon's own).

use std::time::Duration;

use bytes::BytesMut;
use mmux_proto::{
    envelope::{Envelope, Request},
    frame::{Frame, FrameCodec},
    value::{from_value, to_value},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::Decoder;

pub use mmux_quic::pairing::{PairClaimParams as ClaimParams, PairClaimResult as Claimed, PAIR_CLAIM as METHOD};

#[derive(Debug)]
pub(crate) enum ClaimError {
    /// The daemon answered no (bad/expired/used token, rate limit): don't retry.
    Refused { code: String, message: String },
    /// Transport trouble before an answer: retrying may work.
    Io(String),
}

/// Send `pair.claim` as the first request on a fresh stream and read the answer.
pub(crate) async fn claim_on<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, p: &ClaimParams, timeout: Duration) -> Result<Claimed, ClaimError> {
    let io = |e: &dyn std::fmt::Display| ClaimError::Io(format!("pair.claim: {e}"));
    let req = Request { id: 1, method: METHOD.into(), params: to_value(p).map_err(|e| io(&e))? };
    let frame = Frame::ctrl(&Envelope::Request(req)).map_err(|e| io(&e))?;
    let bytes = frame.to_bytes().map_err(|e| io(&e))?;
    let fut = async {
        s.write_all(&bytes).await.map_err(|e| io(&e))?;
        s.flush().await.map_err(|e| io(&e))?;
        // exactly one frame back: the response (nothing else is sent before hello)
        loop {
            let mut len = [0u8; 4];
            s.read_exact(&mut len).await.map_err(|e| io(&e))?;
            let n = u32::from_be_bytes(len) as usize;
            if n > 1 << 20 {
                return Err(io(&"oversized frame"));
            }
            let mut buf = BytesMut::with_capacity(4 + n);
            buf.extend_from_slice(&len);
            buf.resize(4 + n, 0);
            s.read_exact(&mut buf[4..]).await.map_err(|e| io(&e))?;
            let Some(f) = FrameCodec.decode(&mut buf).map_err(|e| io(&e))? else { continue };
            match f.envelope().map_err(|e| io(&e))? {
                Envelope::Response(r) if r.id == 1 => {
                    return match r.result {
                        Ok(v) => from_value::<Claimed>(&v).map_err(|e| io(&e)),
                        Err(e) => Err(ClaimError::Refused { code: format!("{:?}", e.code), message: e.message }),
                    }
                }
                _ => continue,
            }
        }
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| ClaimError::Io("pair.claim: no answer".into()))?
}
