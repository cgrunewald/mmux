//! mmux wire protocol (design.html §6).
//!
//! Layers, bottom up:
//! 1. [`frame`]: `len:u32be kind:u8 channel:u32be payload`, [`frame::FrameCodec`].
//! 2. [`envelope`]: msgpack (named/map encoding) CTRL envelope: Request / Response / Event.
//! 3. [`methods`] / [`events`]: typed method params/results and event payloads,
//!    with an `Unknown` escape hatch carrying a raw msgpack [`Value`].
//! 4. [`model`], [`ids`], [`handshake`], [`channel`], [`stream`]: data types;
//!    [`relay`]: bus + relay wire types (docs/relay.html); [`fleet`]: fleet apps
//!    methods/topics (harness/apps/CONTRACTS.md).
//! 5. [`harness`]: `framed(duplex)` helpers for in-process client/server tests.

pub mod agent_session; // f49: agent sessions (CONTRACTS §17)
pub mod agents;
pub mod agents_match;
pub mod channel;
pub mod envelope;
pub mod error;
pub mod events;
pub mod files;
pub mod fleet;
pub mod frame;
pub mod handshake;
pub mod harness;
pub mod ids;
pub mod labels;
pub mod methods;
pub mod model;
pub mod relay;
pub mod stream;
pub mod value;

pub use channel::{ChannelAllocator, ChannelId};
pub use envelope::{Envelope, Event, Request, Response};
pub use error::{ErrorCode, ProtoError, RpcError};
pub use events::{EventData, Topic};
pub use frame::{Frame, FrameCodec, FrameError, FrameKind, MAX_FRAME_LEN};
pub use handshake::{Hello, Welcome, PROTO_VERSION};
pub use methods::{Call, Method};
pub use value::Value;
