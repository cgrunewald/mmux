//! JSON (plugin side) <-> msgpack [`Value`] (daemon side) conversion.

use mmux_proto::Value;
use serde_json::Value as Json;

pub fn json_to_mp(j: &Json) -> Value {
    match j {
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                Value::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(a) => Value::Array(a.iter().map(json_to_mp).collect()),
        Json::Object(o) => Value::Map(o.iter().map(|(k, v)| (Value::from(k.as_str()), json_to_mp(v))).collect()),
    }
}

pub fn mp_to_json(v: &Value) -> Json {
    match v {
        Value::Nil => Json::Null,
        Value::Boolean(b) => Json::Bool(*b),
        Value::Integer(i) => {
            if let Some(x) = i.as_i64() {
                Json::from(x)
            } else {
                Json::from(i.as_u64().unwrap_or(0))
            }
        }
        Value::F32(f) => serde_json::Number::from_f64(*f as f64).map(Json::Number).unwrap_or(Json::Null),
        Value::F64(f) => serde_json::Number::from_f64(*f).map(Json::Number).unwrap_or(Json::Null),
        Value::String(s) => Json::String(s.as_str().map(str::to_owned).unwrap_or_else(|| String::from_utf8_lossy(s.as_bytes()).into_owned())),
        Value::Binary(b) => Json::Array(b.iter().map(|x| Json::from(*x)).collect()),
        Value::Array(a) => Json::Array(a.iter().map(mp_to_json).collect()),
        Value::Map(m) => Json::Object(
            m.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Value::String(s) => s.as_str().map(str::to_owned).unwrap_or_default(),
                        other => other.to_string(),
                    };
                    (key, mp_to_json(v))
                })
                .collect(),
        ),
        Value::Ext(_, _) => Json::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip() {
        let j = json!({"a": [1, -2, 3.5, true, null, "s"], "b": {"c": u64::MAX}});
        assert_eq!(mp_to_json(&json_to_mp(&j)), j);
    }

    #[test]
    fn typed_proto_values_survive() {
        let s = mmux_proto::model::GitSummary { branch: Some("feature".into()), ahead: 2, ..Default::default() };
        let mp = mmux_proto::value::to_value(&s).unwrap();
        let j = mp_to_json(&mp);
        assert_eq!(j["branch"], json!("feature"));
        assert_eq!(j["ahead"], json!(2));
        let back: mmux_proto::model::GitSummary = mmux_proto::value::from_value(&json_to_mp(&j)).unwrap();
        assert_eq!(back, s);
    }
}
