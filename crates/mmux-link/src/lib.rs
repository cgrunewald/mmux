//! Fleet link layer (harness/apps/CONTRACTS.md §5).
//!
//! ```text
//!  mmux protocol (handle_conn / Client)
//!        │ AsyncRead + AsyncWrite
//!  SessionStream ── session (seq/ack, replay, heartbeat, auth)   f13
//!        │ LinkConn (opaque frames)
//!  LinkDriver: ws (f14) │ stdio (f15) │ mem (tests, f01)
//! ```
//!
//! | module | bead |
//! | --- | --- |
//! | [`driver`] (frozen), [`mem`] | f01 |
//! | [`frame`], [`session`], [`stream`] | f13 |
//! | [`ws`], [`tls`], [`proxy`], [`testproxy`] | f14 |
//! | [`stdio`] | f15 |

pub mod driver;
pub mod frame;
pub mod mem;
pub mod proxy;
pub mod session;
pub mod stdio;
pub mod stream;
#[doc(hidden)]
pub mod testproxy;
pub mod tls;
pub mod ws;

pub use driver::{DialTarget, LinkConn, LinkDriver, LinkError, LinkListener, DEFAULT_CONNECT_TIMEOUT_MS, LINK_CHANNEL, MAX_LINK_FRAME};
pub use mem::{MemCut, MemDriver, MemListener};
pub use session::{Accepted, AuthAttempt, Authenticator, HelloSpec, LinkState, SessionClient, SessionHandle, SessionOpts, SessionServer, Signer};
pub use stdio::{DriverSpec, StdioDriver};
pub use stream::SessionStream;
pub use ws::{Roots, ServerTls, WsClientConfig, WsDriver, WsListener};
