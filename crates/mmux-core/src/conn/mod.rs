//! Daemon connections (design.html §6 client side, §7 reconnect).
//!
//! - [`Client`]: one framed connection. Request/response correlation by id,
//!   event subscription, pane channels ([`PaneChannel`]: DATA with seq, CLOSE)
//!   with CREDIT top-ups, INPUT writers, attach/spawn helpers.
//! - [`HostConn`]: connect flow over a [`crate::connector::Connector`] plus
//!   automatic reconnect: backoff, classify, re-handshake, re-subscribe,
//!   `pane.attach{resume_seq}`.
//! - [`autoretry::AutoRetry`]: slow retries for hosts that gave up (R-AUTOCONNECT).
//! - [`PortForward`]: loopback listener → PORTFWD channels (R-PORTFWD).
//! - [`ChanStream`] / [`splice`]: PORTFWD channels as streams, channel ⇄ channel (relay bridges).

pub mod autoretry;
pub mod backoff;
pub mod chanstream;
pub mod client;
pub mod snapshot;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod host;
pub mod portfwd;

pub use backoff::Backoff;
pub use chanstream::{splice, ChanStream, SpliceCounters};
pub use client::{ChanMsg, Client, ClientOpts, ConnError, PaneChannel, PaneInput, DEFAULT_WINDOW};
pub use host::{AttachedPane, ConnState, ConnectOpts, HostConn, PaneOutput, Stats};
pub use portfwd::{loopback_target, FwdStats, PortForward};
