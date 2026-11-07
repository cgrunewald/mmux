//! Link session frames (CONTRACTS §5.2; bead f13): msgpack (named) `LinkMsg`,
//! tag field `t`.
//!
//! Wire shape: one msgpack map per frame, `t` names the variant, the other keys
//! are the variant's fields (absent `Option`s are omitted; unknown keys are
//! ignored so a newer peer can add fields). Byte fields (`nonce`, `b`) are
//! msgpack `bin`. Ping/pong carry the sender's clock as `ms` (CONTRACTS names
//! it `t`, which is the tag).
//!
//! ```text
//!  {t:"data", seq:7, ack:3, b:<bin ≤ 64 KiB>}     {t:"ping", ms:1234}
//! ```

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::driver::{LinkError, MAX_LINK_FRAME};

/// Session protocol version (`hello.proto`).
pub const LINK_PROTO: u32 = 1;
/// Max payload of one `data` frame.
pub const MAX_DATA: usize = 64 * 1024;

/// One session frame. Wire tags: `hello`, `welcome`, `proof`, `data`, `ack`,
/// `ping`, `pong`, `close`.
///
/// Note: §5.2 names the ping/pong field `t`, which is also the tag; the wire
/// field is `ms` (the sender's monotonic clock in ms, echoed by `pong`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkMsg {
    Hello { proto: u32, node: String, fabric: String, session: Option<String>, rx: u64, nonce: [u8; 32], token: Option<String> },
    Welcome { session: String, resumed: bool, rx: u64, hub: String, nonce: [u8; 32] },
    /// `sig = "ed25519:<b64>"` over `transcript()`.
    Proof { sig: String },
    Data { seq: u64, ack: u64, b: Bytes },
    Ack { ack: u64 },
    Ping { ms: u64 },
    Pong { ms: u64 },
    Close { code: String, reason: String },
}

/// msgpack `bin` (accepts `bin`, `str` bytes or an array of u8 on decode).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Bin(Vec<u8>);

impl Serialize for Bin {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_bytes(&self.0) }
}

impl<'de> Deserialize<'de> for Bin {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Bin;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("bytes") }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Bin, E> { Ok(Bin(v.to_vec())) }
            fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Bin, E> { Ok(Bin(v)) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Bin, E> { Ok(Bin(v.as_bytes().to_vec())) }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Bin, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_DATA));
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(Bin(out))
            }
        }
        d.deserialize_bytes(V)
    }
}

/// Every field of every variant; `t` picks which ones are required.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Wire {
    t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    proto: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fabric: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resumed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rx: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<Bin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sig: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    b: Option<Bin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn need<T>(v: Option<T>, t: &str, field: &str) -> Result<T, LinkError> { v.ok_or_else(|| LinkError::Protocol(format!("{t}: missing {field}"))) }

fn nonce(v: Option<Bin>, t: &str) -> Result<[u8; 32], LinkError> {
    need(v, t, "nonce")?.0.try_into().map_err(|_| LinkError::Protocol(format!("{t}: nonce is not 32 bytes")))
}

impl LinkMsg {
    /// The wire tag (`t`).
    pub fn tag(&self) -> &'static str {
        match self {
            LinkMsg::Hello { .. } => "hello",
            LinkMsg::Welcome { .. } => "welcome",
            LinkMsg::Proof { .. } => "proof",
            LinkMsg::Data { .. } => "data",
            LinkMsg::Ack { .. } => "ack",
            LinkMsg::Ping { .. } => "ping",
            LinkMsg::Pong { .. } => "pong",
            LinkMsg::Close { .. } => "close",
        }
    }

    /// `close{code, reason}`.
    pub fn close(code: &str, reason: impl Into<String>) -> LinkMsg { LinkMsg::Close { code: code.to_owned(), reason: reason.into() } }

    /// Encode to one link frame (≤ `MAX_LINK_FRAME`).
    pub fn encode(&self) -> Result<Bytes, LinkError> {
        let mut w = Wire { t: self.tag().to_owned(), ..Default::default() };
        match self {
            LinkMsg::Hello { proto, node, fabric, session, rx, nonce, token } => {
                w.proto = Some(*proto);
                w.node = Some(node.clone());
                w.fabric = Some(fabric.clone());
                w.session = session.clone();
                w.rx = Some(*rx);
                w.nonce = Some(Bin(nonce.to_vec()));
                w.token = token.clone();
            }
            LinkMsg::Welcome { session, resumed, rx, hub, nonce } => {
                w.session = Some(session.clone());
                w.resumed = Some(*resumed);
                w.rx = Some(*rx);
                w.hub = Some(hub.clone());
                w.nonce = Some(Bin(nonce.to_vec()));
            }
            LinkMsg::Proof { sig } => w.sig = Some(sig.clone()),
            LinkMsg::Data { seq, ack, b } => {
                if b.len() > MAX_DATA {
                    return Err(LinkError::TooLarge(b.len()));
                }
                w.seq = Some(*seq);
                w.ack = Some(*ack);
                w.b = Some(Bin(b.to_vec()));
            }
            LinkMsg::Ack { ack } => w.ack = Some(*ack),
            LinkMsg::Ping { ms } | LinkMsg::Pong { ms } => w.ms = Some(*ms),
            LinkMsg::Close { code, reason } => {
                w.code = Some(code.clone());
                w.reason = Some(reason.clone());
            }
        }
        let out = rmp_serde::to_vec_named(&w).map_err(|e| LinkError::Protocol(format!("encode: {e}")))?;
        if out.len() > MAX_LINK_FRAME {
            return Err(LinkError::TooLarge(out.len()));
        }
        Ok(Bytes::from(out))
    }

    /// Decode one link frame; unknown `t` → `Protocol`.
    pub fn decode(frame: &[u8]) -> Result<LinkMsg, LinkError> {
        if frame.len() > MAX_LINK_FRAME {
            return Err(LinkError::TooLarge(frame.len()));
        }
        let w: Wire = rmp_serde::from_slice(frame).map_err(|e| LinkError::Protocol(format!("decode: {e}")))?;
        let t = w.t.as_str();
        Ok(match t {
            "hello" => LinkMsg::Hello {
                proto: need(w.proto, t, "proto")?,
                node: need(w.node, t, "node")?,
                fabric: need(w.fabric, t, "fabric")?,
                session: w.session.filter(|s| !s.is_empty()),
                rx: w.rx.unwrap_or(0),
                nonce: nonce(w.nonce, t)?,
                token: w.token,
            },
            "welcome" => LinkMsg::Welcome {
                session: need(w.session, t, "session")?,
                resumed: w.resumed.unwrap_or(false),
                rx: w.rx.unwrap_or(0),
                hub: w.hub.unwrap_or_default(),
                nonce: nonce(w.nonce, t)?,
            },
            "proof" => LinkMsg::Proof { sig: need(w.sig, t, "sig")? },
            "data" => {
                let b = need(w.b, t, "b")?.0;
                if b.len() > MAX_DATA {
                    return Err(LinkError::TooLarge(b.len()));
                }
                LinkMsg::Data { seq: need(w.seq, t, "seq")?, ack: w.ack.unwrap_or(0), b: Bytes::from(b) }
            }
            "ack" => LinkMsg::Ack { ack: need(w.ack, t, "ack")? },
            "ping" => LinkMsg::Ping { ms: need(w.ms, t, "ms")? },
            "pong" => LinkMsg::Pong { ms: need(w.ms, t, "ms")? },
            "close" => LinkMsg::Close { code: w.code.unwrap_or_default(), reason: w.reason.unwrap_or_default() },
            other => return Err(LinkError::Protocol(format!("unknown frame t={other:?}"))),
        })
    }
}
