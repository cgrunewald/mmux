//! Payload types for non-CTRL frames that are not raw bytes:
//! CLOSE (msgpack reason) and FETCH (msgpack request/response, §11).
//! DATA/INPUT/CREDIT/PORTFWD payloads are raw and handled in [`crate::frame`].

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;

/// CLOSE payload.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CloseReason {
    /// `None` = normal close (EOF, detach, pane exit).
    pub code: Option<ErrorCode>,
    pub message: String,
}

/// FETCH payload: the app's `mmux://<host>/<path>` scheme handler asks the
/// daemon for files under the page's directory. Multiple requests may be in
/// flight on one FETCH channel; `req` correlates them. Bodies larger than a
/// frame are split into several `Response`s with `more: true` on all but the last.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchMsg {
    Request {
        req: u32,
        /// Path relative to the resource's root directory.
        path: String,
    },
    Response {
        req: u32,
        /// HTTP-like status (200, 404, 403).
        status: u16,
        #[serde(default)]
        mime: Option<String>,
        #[serde(with = "serde_bytes")]
        body: Vec<u8>,
        #[serde(default)]
        more: bool,
    },
}
