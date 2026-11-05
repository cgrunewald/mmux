//! `file.put.*` (CONTRACTS §10): chunked, sha256-checked uploads into this
//! machine's paste dir, so a ⌘V / drop of an image on the Mac becomes a path
//! the pane's program can open.
//!
//! ```text
//! file.put.begin{name,size,sha256,mime} ─▶ have? → path (skip bytes) : .<upload>.part (0600, O_EXCL)
//! file.put.chunk{offset = bytes so far, data: bin} ─▶ append (in order, else InvalidParams)
//! file.put.commit ─▶ size + sha256 check ─▶ rename to <sha8>-<safe>.<ext> ─▶ FilePutResult{path}
//! file.put.abort / idle UPLOAD_IDLE_MS / connection gone ─▶ delete the part
//! ```
//!
//! Stub until p02 fills it: every call answers `Internal "not implemented"` and
//! the `files` cap is not advertised ([`IMPLEMENTED`]).

use std::sync::Arc;

use mmux_proto::{
    error::{ErrorCode, RpcError},
    files::FileCall,
    value::Value,
};

use crate::{daemon::rpc, server::ConnCtx, Daemon};

/// `true` once uploads work: the daemon then advertises `caps::FILES`.
pub const IMPLEMENTED: bool = false; // stub: p02

/// Open uploads (per connection) and the paste dir.
#[derive(Debug, Default)]
pub struct Files {
    // stub: p02 (uploads by id, owner conn, part path, bytes so far, last activity)
}

impl Files {
    /// `conn` closed: its uploads die with it (partials deleted).
    pub fn conn_gone(&self, _conn: u64) {
        // stub: p02
    }
}

impl Daemon {
    /// One `file.put.*` request from `conn`.
    pub(crate) async fn file_call(self: &Arc<Self>, _conn: &Arc<ConnCtx>, _call: FileCall) -> Result<Value, RpcError> {
        // stub: p02
        Err(rpc(ErrorCode::Internal, "not implemented"))
    }
}
