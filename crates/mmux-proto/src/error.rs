//! Error codes (wire) and the crate's local error type.

use serde::{Deserialize, Serialize};

use crate::{frame::FrameError, value::Value};

/// Wire error codes carried in `Response.err.code` and CLOSE reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Major protocol version mismatch; the app re-bootstraps the daemon.
    Incompatible,
    NotFound,
    InvalidParams,
    PermissionDenied,
    #[default]
    Internal,
    Busy,
    /// Method name not known to this peer.
    UnknownMethod,
    /// Bus: no relay attached and the message is not durable.
    RelayDown,
    /// Bus: a request's reply did not arrive in time.
    Timeout,
    /// Any code this build does not know (forward compatibility).
    #[serde(other)]
    Unknown,
}

/// `err: { code, message, data? }`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RpcError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// Local (non-wire) errors.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("frame: {0}")]
    Frame(#[from] FrameError),
    #[error("msgpack encode: {0}")]
    Encode(String),
    #[error("msgpack decode: {0}")]
    Decode(String),
    #[error("unexpected frame: {0}")]
    Unexpected(String),
    #[error("connection closed")]
    Closed,
}

impl ProtoError {
    /// Map a decode failure on incoming params to a wire error.
    pub fn to_rpc(&self) -> RpcError {
        match self {
            ProtoError::Decode(m) => RpcError::new(ErrorCode::InvalidParams, m.clone()),
            other => RpcError::new(ErrorCode::Internal, other.to_string()),
        }
    }
}
