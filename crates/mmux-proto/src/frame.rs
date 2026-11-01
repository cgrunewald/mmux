//! Frame layer (§6):
//!
//! ```text
//! frame = len:u32be kind:u8 channel:u32be payload[len-5]
//! ```
//!
//! `len` counts kind + channel + payload. `len` may not exceed [`MAX_FRAME_LEN`]
//! (1 MiB); the decoder rejects an oversize header before buffering the body.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

use crate::{
    channel::ChannelId,
    envelope::Envelope,
    error::ProtoError,
    stream::{CloseReason, FetchMsg},
    value::{from_msgpack, to_msgpack},
};

/// Max value of the `len` field (kind + channel + payload).
pub const MAX_FRAME_LEN: usize = 1 << 20;
/// Bytes in `kind + channel`.
pub const KIND_CHANNEL_LEN: usize = 5;
/// Max payload bytes in one frame.
pub const MAX_PAYLOAD_LEN: usize = MAX_FRAME_LEN - KIND_CHANNEL_LEN;
/// Bytes before the payload on the wire (len + kind + channel).
pub const HEADER_LEN: usize = 4 + KIND_CHANNEL_LEN;
/// Max raw bytes in one DATA frame (payload minus the seq prefix).
pub const MAX_DATA_BYTES: usize = MAX_PAYLOAD_LEN - 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameKind {
    /// msgpack [`Envelope`], channel 0.
    Ctrl = 1,
    /// `seq:u64be bytes`, server -> client pane output. `seq` is the pane's
    /// running byte offset of the first byte in this frame.
    Data = 2,
    /// Raw bytes, client -> server keystrokes.
    Input = 3,
    /// `bytes:u32be` flow-control grant.
    Credit = 4,
    /// msgpack [`CloseReason`].
    Close = 5,
    /// msgpack [`FetchMsg`] (inspector page fetch, §11). Request/response;
    /// no CREDIT flow control; large bodies split with `more: true`.
    Fetch = 6,
    /// Raw byte stream to host `127.0.0.1:<port>` (§11), both directions.
    /// One channel per TCP connection (`resource.portfwd.open`). Uses CREDIT
    /// flow control like pane DATA channels.
    PortFwd = 7,
}

impl FrameKind {
    pub const ALL: [FrameKind; 7] = [
        FrameKind::Ctrl,
        FrameKind::Data,
        FrameKind::Input,
        FrameKind::Credit,
        FrameKind::Close,
        FrameKind::Fetch,
        FrameKind::PortFwd,
    ];
}

impl TryFrom<u8> for FrameKind {
    type Error = FrameError;
    fn try_from(v: u8) -> Result<Self, FrameError> {
        Ok(match v {
            1 => FrameKind::Ctrl,
            2 => FrameKind::Data,
            3 => FrameKind::Input,
            4 => FrameKind::Credit,
            5 => FrameKind::Close,
            6 => FrameKind::Fetch,
            7 => FrameKind::PortFwd,
            other => return Err(FrameError::UnknownKind(other)),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame length {len} exceeds max {MAX_FRAME_LEN}")]
    Oversize { len: usize },
    #[error("frame length {len} is shorter than kind+channel (5)")]
    Undersize { len: usize },
    #[error("unknown frame kind {0:#04x}")]
    UnknownKind(u8),
    #[error("{kind:?} frame on channel {channel}: {reason}")]
    BadChannel { kind: FrameKind, channel: u32, reason: &'static str },
    #[error("{kind:?} frame payload: {reason}")]
    BadPayload { kind: FrameKind, reason: &'static str },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// One decoded frame. The payload is kept raw; use the typed accessors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub channel: ChannelId,
    pub payload: Bytes,
}

impl Frame {
    /// Raw constructor; [`Frame::validate`] runs on encode and decode.
    pub fn new(kind: FrameKind, channel: ChannelId, payload: impl Into<Bytes>) -> Self {
        Self { kind, channel, payload: payload.into() }
    }

    pub fn ctrl(env: &Envelope) -> Result<Self, ProtoError> {
        Ok(Self::new(FrameKind::Ctrl, ChannelId::CTRL, to_msgpack(env)?))
    }

    pub fn data(channel: ChannelId, seq: u64, bytes: &[u8]) -> Self {
        let mut b = BytesMut::with_capacity(8 + bytes.len());
        b.put_u64(seq);
        b.put_slice(bytes);
        Self::new(FrameKind::Data, channel, b.freeze())
    }

    pub fn input(channel: ChannelId, bytes: impl Into<Bytes>) -> Self {
        Self::new(FrameKind::Input, channel, bytes)
    }

    pub fn credit(channel: ChannelId, bytes: u32) -> Self {
        Self::new(FrameKind::Credit, channel, bytes.to_be_bytes().to_vec())
    }

    pub fn close(channel: ChannelId, reason: &CloseReason) -> Result<Self, ProtoError> {
        Ok(Self::new(FrameKind::Close, channel, to_msgpack(reason)?))
    }

    pub fn fetch(channel: ChannelId, msg: &FetchMsg) -> Result<Self, ProtoError> {
        Ok(Self::new(FrameKind::Fetch, channel, to_msgpack(msg)?))
    }

    pub fn portfwd(channel: ChannelId, bytes: impl Into<Bytes>) -> Self {
        Self::new(FrameKind::PortFwd, channel, bytes)
    }

    /// Value of the `len` header field.
    pub fn wire_len(&self) -> usize { KIND_CHANNEL_LEN + self.payload.len() }

    /// Structural checks shared by encoder and decoder.
    pub fn validate(&self) -> Result<(), FrameError> {
        let len = self.wire_len();
        if len > MAX_FRAME_LEN {
            return Err(FrameError::Oversize { len });
        }
        let ch = self.channel.0;
        match self.kind {
            FrameKind::Ctrl if ch != 0 => {
                return Err(FrameError::BadChannel { kind: self.kind, channel: ch, reason: "CTRL must use channel 0" })
            }
            FrameKind::Ctrl => {}
            _ if ch == 0 => {
                return Err(FrameError::BadChannel { kind: self.kind, channel: ch, reason: "channel 0 is reserved for CTRL" })
            }
            _ => {}
        }
        match self.kind {
            FrameKind::Data if self.payload.len() < 8 => {
                Err(FrameError::BadPayload { kind: self.kind, reason: "DATA payload shorter than seq:u64" })
            }
            FrameKind::Credit if self.payload.len() != 4 => {
                Err(FrameError::BadPayload { kind: self.kind, reason: "CREDIT payload must be exactly u32" })
            }
            _ => Ok(()),
        }
    }

    /// DATA: `(seq, bytes)`.
    pub fn as_data(&self) -> Option<(u64, Bytes)> {
        (self.kind == FrameKind::Data && self.payload.len() >= 8)
            .then(|| (u64::from_be_bytes(self.payload[..8].try_into().unwrap()), self.payload.slice(8..)))
    }

    /// CREDIT: granted bytes.
    pub fn as_credit(&self) -> Option<u32> {
        (self.kind == FrameKind::Credit && self.payload.len() == 4)
            .then(|| u32::from_be_bytes(self.payload[..4].try_into().unwrap()))
    }

    pub fn envelope(&self) -> Result<Envelope, ProtoError> {
        self.expect(FrameKind::Ctrl)?;
        from_msgpack(&self.payload)
    }

    pub fn close_reason(&self) -> Result<CloseReason, ProtoError> {
        self.expect(FrameKind::Close)?;
        if self.payload.is_empty() {
            return Ok(CloseReason::default());
        }
        from_msgpack(&self.payload)
    }

    pub fn fetch_msg(&self) -> Result<FetchMsg, ProtoError> {
        self.expect(FrameKind::Fetch)?;
        from_msgpack(&self.payload)
    }

    fn expect(&self, kind: FrameKind) -> Result<(), ProtoError> {
        if self.kind == kind {
            Ok(())
        } else {
            Err(ProtoError::Unexpected(format!("expected {kind:?} frame, got {:?}", self.kind)))
        }
    }

    pub fn encode_into(&self, dst: &mut BytesMut) -> Result<(), FrameError> {
        self.validate()?;
        dst.reserve(HEADER_LEN + self.payload.len());
        dst.put_u32(self.wire_len() as u32);
        dst.put_u8(self.kind as u8);
        dst.put_u32(self.channel.0);
        dst.put_slice(&self.payload);
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Bytes, FrameError> {
        let mut b = BytesMut::new();
        self.encode_into(&mut b)?;
        Ok(b.freeze())
    }
}

/// `tokio_util` codec for [`Frame`]s. After a decode error the stream must be
/// dropped (framing is lost). Frames of an unknown kind are skipped
/// ([`UNKNOWN_KINDS_SKIPPED`]); `FrameKind::try_from` still rejects them.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameCodec;

impl Decoder for FrameCodec {
    type Item = Frame;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Frame>, FrameError> {
        loop {
            if src.len() < 4 {
                return Ok(None);
            }
            let len = u32::from_be_bytes(src[..4].try_into().unwrap()) as usize;
            if len > MAX_FRAME_LEN {
                return Err(FrameError::Oversize { len });
            }
            if len < KIND_CHANNEL_LEN {
                return Err(FrameError::Undersize { len });
            }
            if src.len() < 4 + len {
                src.reserve(4 + len - src.len());
                return Ok(None);
            }
            // Unknown kinds (a newer peer, same major) are skipped whole and
            // counted, not fatal: framing is intact (review F23).
            if FrameKind::try_from(src[4]).is_err() {
                src.advance(4 + len);
                UNKNOWN_KINDS_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            return self.decode_known(src, len);
        }
    }
}

/// Frames with an unknown kind skipped by [`FrameCodec`] (process-wide).
pub static UNKNOWN_KINDS_SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl FrameCodec {
    fn decode_known(&mut self, src: &mut BytesMut, len: usize) -> Result<Option<Frame>, FrameError> {
        src.advance(4);
        let kind = FrameKind::try_from(src.get_u8())?;
        let channel = ChannelId(src.get_u32());
        let payload = src.split_to(len - KIND_CHANNEL_LEN).freeze();
        let frame = Frame { kind, channel, payload };
        frame.validate()?;
        Ok(Some(frame))
    }
}

impl Encoder<Frame> for FrameCodec {
    type Error = FrameError;
    fn encode(&mut self, item: Frame, dst: &mut BytesMut) -> Result<(), FrameError> {
        item.encode_into(dst)
    }
}

impl Encoder<&Frame> for FrameCodec {
    type Error = FrameError;
    fn encode(&mut self, item: &Frame, dst: &mut BytesMut) -> Result<(), FrameError> {
        item.encode_into(dst)
    }
}
