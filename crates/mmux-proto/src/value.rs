//! Raw msgpack values and named (map) conversions.
//!
//! `rmpv::ext::to_value` encodes structs as arrays, so typed values go through
//! `rmp_serde::to_vec_named` and back to keep field names on the wire.

use serde::{de::DeserializeOwned, Serialize};

use crate::error::ProtoError;

pub use rmpv::Value;

/// Serialize `v` to a msgpack byte vector using named (map) struct encoding.
pub fn to_msgpack<T: Serialize + ?Sized>(v: &T) -> Result<Vec<u8>, ProtoError> {
    rmp_serde::to_vec_named(v).map_err(|e| ProtoError::Encode(e.to_string()))
}

/// Deserialize msgpack bytes.
pub fn from_msgpack<T: DeserializeOwned>(b: &[u8]) -> Result<T, ProtoError> {
    rmp_serde::from_slice(b).map_err(|e| ProtoError::Decode(e.to_string()))
}

/// Typed value -> raw [`Value`] (named encoding).
pub fn to_value<T: Serialize + ?Sized>(v: &T) -> Result<Value, ProtoError> {
    let bytes = to_msgpack(v)?;
    rmpv::decode::read_value(&mut &bytes[..]).map_err(|e| ProtoError::Decode(e.to_string()))
}

/// Raw [`Value`] -> typed value.
pub fn from_value<T: DeserializeOwned>(v: &Value) -> Result<T, ProtoError> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, v).map_err(|e| ProtoError::Encode(e.to_string()))?;
    from_msgpack(&bytes)
}

/// Like [`from_value`], but a nil value is also tried as an empty map, so
/// `params: nil` decodes into all-optional param structs.
pub fn from_params<T: DeserializeOwned>(v: &Value) -> Result<T, ProtoError> {
    match from_value(v) {
        Ok(t) => Ok(t),
        Err(e) if v.is_nil() => from_value(&Value::Map(Vec::new())).map_err(|_| e),
        Err(e) => Err(e),
    }
}

/// `Value::Nil`, for `#[serde(default = "crate::value::nil")]`.
pub fn nil() -> Value { Value::Nil }
