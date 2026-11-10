//! JS value → JSON with limits. Boa's `JsValue::to_json` recurses once per nesting level (a 100 000-deep
//! `{a:{a:…}}` built in a loop overflowed the native stack and aborted the process) and pre-allocates an
//! array's whole `length` (`a.length = 2**32 - 1` asked for 128 GiB). This one stops at [`MAX_DEPTH`] levels
//! and [`MAX_NODES`] values with a catchable error instead.
//!
//! Same shape as Boa's: own data properties (getters are not run: `null`), `undefined` dropped from objects
//! and `null` in arrays, cycles and BigInt rejected. Symbol-keyed properties are skipped.

use boa_engine::builtins::proxy::Proxy;
use boa_engine::property::PropertyKey;
use boa_engine::value::JsVariant;
use boa_engine::{Context, JsNativeError, JsObject, JsResult, JsValue};
use serde_json::{Map, Value};

/// Deepest object/array nesting converted.
pub const MAX_DEPTH: usize = 128;
/// Most values (every object, array, string, number…) converted in one go.
pub const MAX_NODES: usize = 1 << 20;

/// `v` as JSON (`None` for `undefined`), or a `RangeError` / `TypeError` past the limits.
pub fn to_json(v: &JsValue, ctx: &mut Context) -> JsResult<Option<Value>> {
    let mut left = MAX_NODES;
    let mut path = Vec::new();
    conv(v, ctx, &mut left, &mut path)
}

fn too_big() -> boa_engine::JsError {
    JsNativeError::range().with_message(format!("value too large to convert to JSON (more than {MAX_NODES} values)")).into()
}

fn conv(v: &JsValue, ctx: &mut Context, left: &mut usize, path: &mut Vec<JsObject>) -> JsResult<Option<Value>> {
    *left = left.checked_sub(1).ok_or_else(too_big)?;
    Ok(Some(match v.variant() {
        JsVariant::Null => Value::Null,
        JsVariant::Undefined => return Ok(None),
        JsVariant::Boolean(b) => Value::from(b),
        JsVariant::String(s) => Value::from(s.to_std_string_escaped()),
        JsVariant::Float64(f) => Value::from(f),
        JsVariant::Integer32(i) => Value::from(i),
        JsVariant::BigInt(_) => return Err(JsNativeError::typ().with_message("cannot convert bigint to JSON").into()),
        JsVariant::Symbol(_) => return Err(JsNativeError::typ().with_message("cannot convert Symbol to JSON").into()),
        JsVariant::Object(obj) => {
            if path.len() >= MAX_DEPTH {
                return Err(JsNativeError::range().with_message(format!("value nested deeper than {MAX_DEPTH} levels")).into());
            }
            if path.iter().any(|o| JsObject::equals(o, &obj)) {
                return Err(JsNativeError::typ().with_message("cyclic object value").into());
            }
            if obj.is::<Proxy>() {
                // a proxy's traps are JS; its own raw properties are empty
                return Ok(Some(Value::Object(Map::new())));
            }
            path.push(obj.clone());
            let r = if obj.is_array() {
                array(&obj, ctx, left, path)
            } else {
                object(&obj, ctx, left, path)
            };
            path.pop();
            r?
        }
    }))
}

fn raw(obj: &JsObject, key: &PropertyKey) -> Option<JsValue> {
    obj.borrow().properties().get(key).and_then(|d| d.value().cloned())
}

fn array(obj: &JsObject, ctx: &mut Context, left: &mut usize, path: &mut Vec<JsObject>) -> JsResult<Value> {
    let len = obj.get(boa_engine::js_string!("length"), ctx)?.to_length(ctx)?;
    if len > *left as u64 {
        return Err(too_big());
    }
    let mut out = Vec::new();
    for k in 0..len as u32 {
        let v = match raw(obj, &PropertyKey::from(k)) {
            Some(v) => conv(&v, ctx, left, path)?.unwrap_or(Value::Null),
            None => Value::Null,
        };
        out.push(v);
    }
    Ok(Value::Array(out))
}

fn object(obj: &JsObject, ctx: &mut Context, left: &mut usize, path: &mut Vec<JsObject>) -> JsResult<Value> {
    let keys = obj.own_property_keys(ctx)?;
    if keys.len() > *left {
        return Err(too_big());
    }
    let mut map = Map::new();
    for key in keys {
        let name = match &key {
            PropertyKey::String(s) => s.to_std_string_escaped(),
            PropertyKey::Index(i) => i.get().to_string(),
            PropertyKey::Symbol(_) => continue,
        };
        let v = match raw(obj, &key) {
            Some(v) => conv(&v, ctx, left, path)?,
            None => Some(Value::Null),
        };
        if let Some(v) = v {
            map.insert(name, v);
        }
    }
    Ok(Value::Object(map))
}
