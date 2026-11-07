//! SDK errors (CONTRACTS §4, §13): the wire `ErrorCode` plus the fleet `reason`.

use mmux_plugin_sdk::jsonrpc::{self, JsonRpcError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// App socket JSON-RPC code for `RelayDown` (`mmux_proto::fleet::appsock::RELAY_DOWN`).
pub const RELAY_DOWN: i64 = -32005;

/// Mirrors `mmux_proto::ErrorCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    InvalidParams,
    PermissionDenied,
    Internal,
    Busy,
    UnknownMethod,
    RelayDown,
    Timeout,
    #[serde(other)]
    Unknown,
}

/// `{code, reason, message}`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code:?}{}: {message}", reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default())]
pub struct AppError {
    pub code: ErrorCode,
    /// §13 reason (`no_instance`, `denied`, `lease_lost`, …).
    pub reason: Option<String>,
    pub message: String,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self { Self { code, reason: None, message: message.into() } }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// A seam not filled yet (`// stub: fNN`).
    pub fn not_implemented(bead: &str) -> Self { Self::new(ErrorCode::Internal, format!("not implemented ({bead})")) }

    /// The app socket is gone (daemon restart).
    pub fn socket_closed() -> Self { Self::new(ErrorCode::RelayDown, "app socket closed") }

    /// `request` retries these with the same key (CONTRACTS §7.4).
    pub fn is_retryable(&self) -> bool { matches!(self.code, ErrorCode::RelayDown | ErrorCode::Timeout | ErrorCode::Busy) }

    /// From a JSON-RPC error: `data.code` (snake_case `ErrorCode`) wins over the
    /// number; `data.reason` is the §13 reason.
    pub fn from_rpc(e: &JsonRpcError) -> Self {
        let data = e.data.as_ref();
        let by_name = data.and_then(|d| d.get("code")).and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok());
        let code = by_name.unwrap_or(match e.code {
            jsonrpc::METHOD_NOT_FOUND => ErrorCode::UnknownMethod,
            jsonrpc::INVALID_PARAMS | jsonrpc::INVALID_REQUEST | jsonrpc::PARSE_ERROR => ErrorCode::InvalidParams,
            jsonrpc::PERMISSION_DENIED => ErrorCode::PermissionDenied,
            jsonrpc::TIMEOUT => ErrorCode::Timeout,
            jsonrpc::NOT_FOUND => ErrorCode::NotFound,
            jsonrpc::BUSY => ErrorCode::Busy,
            RELAY_DOWN => ErrorCode::RelayDown,
            _ => ErrorCode::Internal,
        });
        let reason = data.and_then(|d| d.get("reason")).and_then(Value::as_str).map(str::to_owned);
        Self { code, reason, message: e.message.clone() }
    }
}
