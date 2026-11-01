//! CTRL envelope (§6), msgpack with named (map) encoding:
//!
//! ```text
//! {"request":  {id, method, params}}
//! {"response": {id, ok: value} | {id, err: {code, message, data?}}}
//! {"event":    {topic, data}}
//! ```

use serde::{Deserialize, Serialize};

use crate::{
    error::{ProtoError, RpcError},
    events::{EventData, Topic},
    methods::{Call, Method},
    value::{from_msgpack, from_value, to_msgpack, to_value, Value},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Envelope {
    Request(Request),
    Response(Response),
    Event(Event),
}

impl Envelope {
    pub fn to_msgpack(&self) -> Result<Vec<u8>, ProtoError> { to_msgpack(self) }
    pub fn from_msgpack(b: &[u8]) -> Result<Self, ProtoError> { from_msgpack(b) }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default = "crate::value::nil")]
    pub params: Value,
}

impl Request {
    pub fn typed<M: Method>(id: u64, params: &M::Params) -> Result<Self, ProtoError> {
        Ok(Self { id, method: M::NAME.to_owned(), params: to_value(params)? })
    }

    pub fn from_call(id: u64, call: &Call) -> Result<Self, ProtoError> {
        Ok(Self { id, method: call.method().to_owned(), params: call.params_value()? })
    }

    /// Decode into the typed call. Unknown methods yield [`Call::Unknown`];
    /// known methods with bad params yield `ProtoError::Decode`
    /// (reply with [`ProtoError::to_rpc`] -> `invalid_params`).
    pub fn call(&self) -> Result<Call, ProtoError> { Call::decode(&self.method, &self.params) }
}

/// `{id, ok}` or `{id, err}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(into = "ResponseWire", try_from = "ResponseWire")]
pub struct Response {
    pub id: u64,
    pub result: Result<Value, RpcError>,
}

#[derive(Serialize, Deserialize)]
struct ResponseWire {
    id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ok: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    err: Option<RpcError>,
}

impl From<Response> for ResponseWire {
    fn from(r: Response) -> Self {
        match r.result {
            // nil `ok` still needs the key so the shape is unambiguous
            Ok(v) => ResponseWire { id: r.id, ok: Some(v), err: None },
            Err(e) => ResponseWire { id: r.id, ok: None, err: Some(e) },
        }
    }
}

impl TryFrom<ResponseWire> for Response {
    type Error = String;
    fn try_from(w: ResponseWire) -> Result<Self, String> {
        match (w.ok, w.err) {
            (_, Some(e)) => Ok(Response { id: w.id, result: Err(e) }),
            (Some(v), None) => Ok(Response { id: w.id, result: Ok(v) }),
            // `ok: nil` decodes as None
            (None, None) => Ok(Response { id: w.id, result: Ok(Value::Nil) }),
        }
    }
}

impl Response {
    pub fn ok<M: Method>(id: u64, result: &M::Result) -> Result<Self, ProtoError> {
        Ok(Self { id, result: Ok(to_value(result)?) })
    }

    pub fn ok_raw(id: u64, value: Value) -> Self { Self { id, result: Ok(value) } }

    pub fn err(id: u64, err: RpcError) -> Self { Self { id, result: Err(err) } }

    /// Typed result for method `M`.
    pub fn decode<M: Method>(&self) -> Result<Result<M::Result, RpcError>, ProtoError> {
        match &self.result {
            Ok(v) => Ok(Ok(crate::value::from_params(v)?)),
            Err(e) => Ok(Err(e.clone())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub topic: String,
    #[serde(default = "crate::value::nil")]
    pub data: Value,
}

impl Event {
    pub fn typed<T: Topic>(data: &T::Data) -> Result<Self, ProtoError> {
        Ok(Self { topic: T::NAME.to_owned(), data: to_value(data)? })
    }

    pub fn from_data(data: &EventData) -> Result<Self, ProtoError> {
        Ok(Self { topic: data.topic().to_owned(), data: data.data_value()? })
    }

    /// Decode into typed data; unknown topics yield [`EventData::Unknown`].
    pub fn data(&self) -> Result<EventData, ProtoError> { EventData::decode(&self.topic, &self.data) }

    /// Decode as a specific topic.
    pub fn decode<T: Topic>(&self) -> Result<T::Data, ProtoError> {
        if self.topic != T::NAME {
            return Err(ProtoError::Unexpected(format!("event {} is not {}", self.topic, T::NAME)));
        }
        from_value(&self.data)
    }
}
