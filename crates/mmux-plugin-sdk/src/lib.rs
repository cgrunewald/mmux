//! mmux plugin SDK (design §10).
//!
//! * [`framing`]: LSP `Content-Length` framing (blocking; async with feature `tokio`).
//! * [`jsonrpc`]: JSON-RPC 2.0 message types and error codes.
//! * [`protocol`]: method names, params/results, [`Permission`].
//! * [`view`]: the declared-UI view schema ([`View`]) and its validator, shared by
//!   the host (validation) and the app renderer. Documented in `README.md`.
//! * [`plugin`]: a blocking runtime for writing plugins in Rust ([`Plugin`]).

pub mod framing;
pub mod jsonrpc;
pub mod plugin;
pub mod protocol;
pub mod view;

pub use jsonrpc::{JsonRpcError, Message};
pub use plugin::{Ctx, HandlerResult, Plugin};
pub use protocol::{
    BusKind, BusMsg, CommandParams, Context, EventParams, InitializeParams, InitializeResult, NotifyLevel, Permission,
    PublishOpts, PublishResult, ViewKind, ViewRenderParams, API_VERSION,
};
pub use view::{Action, View, ViewBody};
