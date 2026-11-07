//! SDK errors (CONTRACTS §4, §13): the wire `ErrorCode` plus the fleet `reason`.
//!
//! The app socket answers a failed call with
//! `error{code: N, message, data: {code: <snake_case ErrorCode>, reason?}}`
//! (f16, `crates/mmuxd/src/apps/appsock.rs`). [`AppError::from_rpc`] reads
//! `data.code` first and falls back on `N`:
//!
//! | `ErrorCode` | `N` | `data.code` | retried by `request` |
//! | --- | --- | --- | --- |
//! | `PermissionDenied` | `-32001` | `permission_denied` | no |
//! | `Timeout` | `-32002` | `timeout` | yes |
//! | `NotFound` | `-32003` | `not_found` | no |
//! | `Busy` | `-32004` | `busy` | yes |
//! | `RelayDown` | `-32005` | `relay_down` | yes |
//! | `UnknownMethod` | `-32601` | `unknown_method` | no |
//! | `InvalidParams` | `-32602` | `invalid_params` | no |
//! | `Internal` | `-32603` | `internal` | no |

use mmux_plugin_sdk::jsonrpc::{self, JsonRpcError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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

impl ErrorCode {
    /// The snake_case wire name (`Unknown` → `internal`, as the daemon maps it).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NotFound => "not_found",
            ErrorCode::InvalidParams => "invalid_params",
            ErrorCode::PermissionDenied => "permission_denied",
            ErrorCode::Internal | ErrorCode::Unknown => "internal",
            ErrorCode::Busy => "busy",
            ErrorCode::UnknownMethod => "unknown_method",
            ErrorCode::RelayDown => "relay_down",
            ErrorCode::Timeout => "timeout",
        }
    }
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

    /// Does `data.reason` equal `reason`?
    pub fn has_reason(&self, reason: &str) -> bool { self.reason.as_deref() == Some(reason) }

    /// As a service's `bus.respond{err}`: `{code, message, reason?}`.
    pub fn to_wire(&self) -> Value {
        let mut v = json!({"code": self.code.as_str(), "message": self.message});
        if let Some(r) = &self.reason {
            v["reason"] = json!(r);
        }
        v
    }

    /// From a JSON-RPC error: `data.code` (snake_case `ErrorCode`) wins over the
    /// number; `data.reason` is the §13 reason.
    pub fn from_rpc(e: &JsonRpcError) -> Self {
        let data = e.data.as_ref();
        let by_name = data.and_then(|d| d.get("code")).and_then(|c| serde_json::from_value::<ErrorCode>(c.clone()).ok()).filter(|c| *c != ErrorCode::Unknown);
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

    /// A reply that did not have the documented shape.
    pub(crate) fn bad_reply(what: &str, e: impl std::fmt::Display) -> Self { Self::new(ErrorCode::Internal, format!("{what}: unexpected reply: {e}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_mapping_both_ways() {
        // data.code wins over the number; the number is the fallback
        let mut e = JsonRpcError::new(-32603, "x");
        e.data = Some(json!({"code": "busy", "reason": "rate"}));
        let a = AppError::from_rpc(&e);
        assert_eq!((a.code, a.reason.as_deref()), (ErrorCode::Busy, Some("rate")));
        for (n, c) in [(-32001, ErrorCode::PermissionDenied), (-32002, ErrorCode::Timeout), (-32003, ErrorCode::NotFound), (-32004, ErrorCode::Busy), (-32005, ErrorCode::RelayDown), (-32601, ErrorCode::UnknownMethod), (-32602, ErrorCode::InvalidParams), (-32603, ErrorCode::Internal), (-32000, ErrorCode::Internal)] {
            assert_eq!(AppError::from_rpc(&JsonRpcError::new(n, "x")).code, c, "{n}");
        }
        // an unknown data.code falls back on the number
        let mut e = JsonRpcError::new(-32003, "x");
        e.data = Some(json!({"code": "brand_new"}));
        assert_eq!(AppError::from_rpc(&e).code, ErrorCode::NotFound);
        assert_eq!(AppError::new(ErrorCode::NotFound, "gone").with_reason("lease_lost").to_wire(), json!({"code": "not_found", "message": "gone", "reason": "lease_lost"}));
        assert_eq!(AppError::new(ErrorCode::Unknown, "?").to_wire()["code"], "internal");
    }
}
