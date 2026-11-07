//! Raw byte streams between instances (CONTRACTS §7.5; bead f24):
//! `stream.open{to, name}` → a one-shot unix socket path; the relay splices
//! the two daemons' channels like bridges.

use mmux_proto::error::{ErrorCode, RpcError};

use super::appsock::AppIdent;

/// `stream.open` result: the stream id and the one-shot socket path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenedStream {
    pub stream: String,
    pub path: String,
}

/// Streams of this daemon's instances.
#[derive(Debug, Default)]
pub struct Streams {
    // stub: f24 (open streams, one-shot listeners, ≤ 64 per instance)
}

impl Streams {
    pub fn new() -> Streams { Streams::default() }

    /// `stream.open{to, name}` from an instance.
    pub async fn open(&self, ident: &AppIdent, to: &str, name: &str) -> Result<OpenedStream, RpcError> {
        // stub: f24
        let _ = (ident, to, name);
        Err(RpcError::new(ErrorCode::UnknownMethod, "stream.open is not implemented yet (f24)"))
    }

    /// `stream.accept{stream}` from an instance that got `stream.incoming`.
    pub async fn accept(&self, ident: &AppIdent, stream: &str) -> Result<OpenedStream, RpcError> {
        // stub: f24
        let _ = (ident, stream);
        Err(RpcError::new(ErrorCode::UnknownMethod, "stream.accept is not implemented yet (f24)"))
    }
}
