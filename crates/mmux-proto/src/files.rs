//! Paste: files to any machine and the clipboard bridge (CONTRACTS §10–§12).
//!
//! - Methods: `file.put.begin|chunk|commit|abort`, `clip.get`, `clip.reply` ([`m`]).
//! - Topic: `clip.request` ([`t`]), daemon → the app that answers clipboard reads.
//! - Capabilities: [`crate::handshake::caps::FILES`], [`crate::handshake::caps::CLIP`].
//!
//! Like [`crate::labels`] and [`crate::agents`], everything here is typed but
//! decodes as `Call::Unknown` / `EventData::Unknown`, so older peers keep
//! working: use [`m`] with `Request::typed`, [`decode`] on the server, and [`t`]
//! with `Event::decode`. Every struct is `#[serde(default)]`.
//!
//! Chunk bytes ([`FilePutChunkParams::data`]) go out as msgpack `bin`, never
//! as an array of integers.

use serde::{Deserialize, Serialize};

use crate::{ids::PaneId, methods::Empty};

/// Largest file one `file.put` carries (64 MiB).
pub const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Bytes per `file.put.chunk` (256 KiB).
pub const CHUNK: u32 = 256 * 1024;
/// Chunks a client keeps in flight.
pub const MAX_IN_FLIGHT: usize = 4;
/// An upload idle this long is aborted and its partial deleted.
pub const UPLOAD_IDLE_MS: u64 = 60_000;
/// Open uploads per connection; more → `Busy`.
pub const MAX_UPLOADS: usize = 8;
/// How long the daemon waits for a `clip.reply`.
pub const CLIP_TIMEOUT_MS: u64 = 5_000;

/// Why a file is uploaded (decides nothing on the wire yet; the daemon may
/// keep clip files apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    #[default]
    Paste,
    Clip,
}

/// `file.put.begin` → [`FilePutBeginResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutBeginParams {
    pub name: String,
    pub size: u64,
    /// Lowercase hex sha256 of the whole file.
    pub sha256: String,
    pub mime: String,
    pub purpose: Purpose,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutBeginResult {
    /// Upload id for chunk/commit/abort.
    pub upload: String,
    /// The same sha is already there: its path; skip the bytes and commit.
    pub have: Option<String>,
    /// Chunk size the daemon wants (≤ [`CHUNK`]).
    pub chunk: u32,
}

/// `file.put.chunk` → `Empty`. Chunks arrive in order: `offset` = bytes so far.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutChunkParams {
    pub upload: String,
    pub offset: u64,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

/// `file.put.commit` → [`FilePutResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutCommitParams {
    pub upload: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutResult {
    /// Absolute path on the daemon's machine.
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// `file.put.abort` → `Empty`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePutAbortParams {
    pub upload: String,
}

/// `clip.get` (shim → daemon) → [`ClipGetResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipGetParams {
    pub pane: PaneId,
    /// `image/png`; `None` = whatever the app offers.
    pub mime: Option<String>,
    /// Only list the types (`TARGETS`, `--list-types`).
    pub list: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipGetResult {
    pub types: Vec<String>,
    /// The file on this machine holding the clipboard image.
    pub path: Option<String>,
}

/// Topic `clip.request` (daemon → app): a shim in `pane` asks for the clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipRequest {
    pub id: u64,
    pub pane: PaneId,
    pub mime: Option<String>,
    pub list: bool,
}

/// `clip.reply` (app → daemon) → `Empty`. The first reply for an `id` wins.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipReplyParams {
    pub id: u64,
    pub ok: bool,
    pub types: Vec<String>,
    /// Daemon-side path (uploaded with `file.put`, purpose `Clip`).
    pub path: Option<String>,
    pub error: Option<String>,
}

/// Method markers (they decode as `Call::Unknown`; see [`decode`]).
pub mod m {
    use super::*;
    use crate::methods::Method;

    #[derive(Debug, Clone, Copy)]
    pub struct FilePutBegin;
    impl Method for FilePutBegin {
        const NAME: &'static str = "file.put.begin";
        type Params = FilePutBeginParams;
        type Result = FilePutBeginResult;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct FilePutChunk;
    impl Method for FilePutChunk {
        const NAME: &'static str = "file.put.chunk";
        type Params = FilePutChunkParams;
        type Result = Empty;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct FilePutCommit;
    impl Method for FilePutCommit {
        const NAME: &'static str = "file.put.commit";
        type Params = FilePutCommitParams;
        type Result = FilePutResult;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct FilePutAbort;
    impl Method for FilePutAbort {
        const NAME: &'static str = "file.put.abort";
        type Params = FilePutAbortParams;
        type Result = Empty;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ClipGet;
    impl Method for ClipGet {
        const NAME: &'static str = "clip.get";
        type Params = ClipGetParams;
        type Result = ClipGetResult;
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ClipReply;
    impl Method for ClipReply {
        const NAME: &'static str = "clip.reply";
        type Params = ClipReplyParams;
        type Result = Empty;
    }
}

/// Every method name in this module.
pub const METHODS: &[&str] =
    &["file.put.begin", "file.put.chunk", "file.put.commit", "file.put.abort", "clip.get", "clip.reply"];

/// Topic markers (they decode as `EventData::Unknown`; use `Event::decode::<t::X>`).
pub mod t {
    use crate::events::Topic;

    /// A shim asks the app for the clipboard.
    #[derive(Debug, Clone, Copy)]
    pub struct ClipRequest;
    impl Topic for ClipRequest {
        const NAME: &'static str = "clip.request";
        type Data = super::ClipRequest;
    }
}

/// Every topic name in this module.
pub const TOPICS: &[&str] = &["clip.request"];

/// A decoded `file.*` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileCall {
    Begin(FilePutBeginParams),
    Chunk(FilePutChunkParams),
    Commit(FilePutCommitParams),
    Abort(FilePutAbortParams),
}

/// A decoded `clip.*` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipCall {
    Get(ClipGetParams),
    Reply(ClipReplyParams),
}

/// A decoded paste request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteCall {
    File(FileCall),
    Clip(ClipCall),
}

/// `None` = not a paste method; `Some(Err)` = paste method with bad params.
pub fn decode(call: &crate::methods::Call) -> Option<Result<PasteCall, crate::error::ProtoError>> {
    use crate::methods::raw;
    if let Some(r) = raw::decode::<m::FilePutBegin>(call) {
        return Some(r.map(|p| PasteCall::File(FileCall::Begin(p))));
    }
    if let Some(r) = raw::decode::<m::FilePutChunk>(call) {
        return Some(r.map(|p| PasteCall::File(FileCall::Chunk(p))));
    }
    if let Some(r) = raw::decode::<m::FilePutCommit>(call) {
        return Some(r.map(|p| PasteCall::File(FileCall::Commit(p))));
    }
    if let Some(r) = raw::decode::<m::FilePutAbort>(call) {
        return Some(r.map(|p| PasteCall::File(FileCall::Abort(p))));
    }
    if let Some(r) = raw::decode::<m::ClipGet>(call) {
        return Some(r.map(|p| PasteCall::Clip(ClipCall::Get(p))));
    }
    raw::decode::<m::ClipReply>(call).map(|r| r.map(|p| PasteCall::Clip(ClipCall::Reply(p))))
}
