//! JSON-RPC 2.0 messages (requests, notifications, responses) and error codes.

use mmux_proto::ErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Standard JSON-RPC codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
/// mmux codes (server-defined range).
pub const PERMISSION_DENIED: i64 = -32001;
pub const TIMEOUT: i64 = -32002;
pub const NOT_FOUND: i64 = -32003;
pub const BUSY: i64 = -32004;

/// `error: {code, message, data?}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
    pub fn internal(m: impl Into<String>) -> Self { Self::new(INTERNAL_ERROR, m) }
    pub fn invalid_params(m: impl Into<String>) -> Self { Self::new(INVALID_PARAMS, m) }
    pub fn method_not_found(m: &str) -> Self { Self::new(METHOD_NOT_FOUND, format!("unknown method: {m}")) }
    pub fn permission_denied(m: impl Into<String>) -> Self { Self::new(PERMISSION_DENIED, m) }

    /// JSON-RPC code -> mmux wire [`ErrorCode`].
    pub fn proto_code(&self) -> ErrorCode {
        match self.code {
            METHOD_NOT_FOUND => ErrorCode::UnknownMethod,
            INVALID_PARAMS | INVALID_REQUEST | PARSE_ERROR => ErrorCode::InvalidParams,
            PERMISSION_DENIED => ErrorCode::PermissionDenied,
            NOT_FOUND => ErrorCode::NotFound,
            TIMEOUT | BUSY => ErrorCode::Busy,
            _ => ErrorCode::Internal,
        }
    }

    /// mmux wire [`ErrorCode`] -> JSON-RPC code.
    pub fn from_proto(code: ErrorCode, message: impl Into<String>) -> Self {
        let c = match code {
            ErrorCode::UnknownMethod => METHOD_NOT_FOUND,
            ErrorCode::InvalidParams => INVALID_PARAMS,
            ErrorCode::PermissionDenied => PERMISSION_DENIED,
            ErrorCode::NotFound => NOT_FOUND,
            ErrorCode::Busy => BUSY,
            ErrorCode::Timeout => TIMEOUT,
            _ => INTERNAL_ERROR,
        };
        Self::new(c, message)
    }
}

/// Request id. We always send integers; peers may use strings.
pub type Id = Value;

/// One decoded JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request { id: Id, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: Id, result: Result<Value, JsonRpcError> },
}

impl Message {
    pub fn request(id: impl Into<Id>, method: &str, params: Value) -> Self {
        Message::Request { id: id.into(), method: method.into(), params }
    }
    pub fn notification(method: &str, params: Value) -> Self {
        Message::Notification { method: method.into(), params }
    }
    pub fn ok(id: Id, result: Value) -> Self { Message::Response { id, result: Ok(result) } }
    pub fn err(id: Id, e: JsonRpcError) -> Self { Message::Response { id, result: Err(e) } }

    pub fn to_json(&self) -> Value {
        match self {
            Message::Request { id, method, params } => {
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
            }
            Message::Notification { method, params } => json!({"jsonrpc": "2.0", "method": method, "params": params}),
            Message::Response { id, result: Ok(r) } => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Message::Response { id, result: Err(e) } => json!({"jsonrpc": "2.0", "id": id, "error": e}),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> { serde_json::to_vec(&self.to_json()).expect("json value serializes") }

    /// Classify a JSON object as request / notification / response.
    pub fn from_json(v: Value) -> Result<Message, JsonRpcError> {
        let Value::Object(mut o) = v else {
            return Err(JsonRpcError::new(INVALID_REQUEST, "message is not an object"));
        };
        if o.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(JsonRpcError::new(INVALID_REQUEST, "jsonrpc must be \"2.0\""));
        }
        let id = o.remove("id");
        if let Some(m) = o.remove("method") {
            let Value::String(method) = m else {
                return Err(JsonRpcError::new(INVALID_REQUEST, "method must be a string"));
            };
            let params = o.remove("params").unwrap_or(Value::Null);
            return Ok(match id {
                Some(id) if !id.is_null() => Message::Request { id, method, params },
                _ => Message::Notification { method, params },
            });
        }
        let id = id.ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "response without id"))?;
        if let Some(e) = o.remove("error") {
            let e: JsonRpcError =
                serde_json::from_value(e).map_err(|e| JsonRpcError::new(INVALID_REQUEST, format!("bad error: {e}")))?;
            return Ok(Message::Response { id, result: Err(e) });
        }
        Ok(Message::Response { id, result: Ok(o.remove("result").unwrap_or(Value::Null)) })
    }

    pub fn from_slice(b: &[u8]) -> Result<Message, JsonRpcError> {
        let v: Value = serde_json::from_slice(b).map_err(|e| JsonRpcError::new(PARSE_ERROR, e.to_string()))?;
        Message::from_json(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_roundtrip() {
        for m in [
            Message::request(1, "initialize", json!({"api_version": 1})),
            Message::request("abc", "x", Value::Null),
            Message::notification("notify", json!({"level": "info", "text": "hi"})),
            Message::ok(json!(3), json!({"ok": true})),
            Message::err(json!(4), JsonRpcError::permission_denied("no")),
        ] {
            assert_eq!(Message::from_slice(&m.to_bytes()).unwrap(), m);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(Message::from_slice(b"{").unwrap_err().code, PARSE_ERROR);
        assert_eq!(Message::from_slice(b"[]").unwrap_err().code, INVALID_REQUEST);
        assert_eq!(Message::from_slice(br#"{"jsonrpc":"1.0","id":1,"method":"x"}"#).unwrap_err().code, INVALID_REQUEST);
        assert_eq!(Message::from_slice(br#"{"jsonrpc":"2.0","result":1}"#).unwrap_err().code, INVALID_REQUEST);
    }

    #[test]
    fn null_id_is_notification_and_missing_params_is_null() {
        let m = Message::from_slice(br#"{"jsonrpc":"2.0","id":null,"method":"m"}"#).unwrap();
        assert_eq!(m, Message::notification("m", Value::Null));
    }

    #[test]
    fn proto_code_mapping_roundtrips() {
        for c in [
            ErrorCode::UnknownMethod,
            ErrorCode::InvalidParams,
            ErrorCode::PermissionDenied,
            ErrorCode::NotFound,
            ErrorCode::Busy,
            ErrorCode::Internal,
        ] {
            assert_eq!(JsonRpcError::from_proto(c, "x").proto_code(), c);
        }
    }
}
