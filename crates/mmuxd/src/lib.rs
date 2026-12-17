//! mmuxd: the per-machine mmux daemon (design.html §5 PTY & emulation,
//! §6 protocol, §7 bridge, §15 lifecycle, §16 security).
//!
//! Layout:
//! - [`pty`]: PTY open + child spawn (D1), foreground process lookup.
//! - [`shellint`]: embedded clean-room shell integration and argv/env injection.
//! - [`osc`]: incremental OSC scanner for OSC 133 / OSC 1337;MmuxCmd.
//! - [`ring`]: replay ring buffer keyed by byte offset (`seq`).
//! - [`pane`]: one tokio actor per pane (D2): reader → vt → fan-out.
//! - [`outq`]: per-connection output queues with credit flow control and lag detection.
//! - [`daemon`]: session/pane model, method dispatch, event bus, size policy (D4).
//! - [`server`]: unix socket listener, peer-uid check, handshake, channel mux (D3).
//! - [`quic`]: QUIC listener (H2): mTLS-pinned connections served like socket ones.
//! - [`bridge`]: `mmuxd bridge` stdio ⇄ socket splice with start-on-demand (R1).
//! - [`journal`], [`vtstore`], [`config`]: persistence + restore (§15, Y1/Y5–Y7).
//! - [`agents`]: agent tracking (`agent.*`, topic `agent.state`; harness/agents/CONTRACTS.md).
//! - [`files`], [`clip`]: paste uploads (`file.put.*`) and the clipboard bridge (`clip.*`; CONTRACTS §10–§12).
//! - [`peer`]: a local socket's peer process and whether it is a process of a pane (`clip.get`, `agent.report`).
//! - [`labels`]: pane labels, OSC 7501 agent status, `t<n>` addresses (herdr `hc`).
//! - [`nvim`]: msgpack-rpc nvim broker (§9, N1/N2).
//! - [`paths`]: socket/state/data directory resolution.
//! - [`open`]: `pane.open` / `mmux open` / OSC 1337;MmuxOpen (R-OPEN).
//! - [`bus`], [`busqueue`], [`hooks`], [`rport`], [`busplugins`], [`buscli`]: the bus,
//!   durable queue, hook bundles, bridge listeners, plugin sinks and `mmux signal|listen`
//!   (docs/relay.html).
//! - [`apps`], [`net`], [`buskeys`]: fleet apps (harness/apps/CONTRACTS.md): fleet docs, supervisor,
//!   bundles, app sockets; link sessions per fabric; idempotency keys.

pub mod agents;
pub mod apps;
pub mod bridge;
pub mod bus;
pub mod buscli;
pub mod toolcli; // `mmux tool`: an agent's app tools from its pane's shell
pub mod buskeys;
pub mod busplugins;
pub mod busqueue;
pub mod cli;
pub mod clip;
pub mod config;
pub mod daemon;
pub mod files;
pub mod handoff;
pub mod hooks;
pub mod journal;
pub mod labels;
pub mod lifecycle;
pub mod logs; // docs/logging.md: logs.level (runtime filter)
pub mod net;
pub mod nvim;
pub mod open;
pub mod osc;
pub mod outq;
pub mod pane;
pub mod paths;
pub mod peer;
pub mod pty;
pub mod quic;
pub mod ring;
pub mod rport;
pub mod selftest;
pub mod server;
pub mod shellint;
pub mod snapwire;
pub mod streams;
pub mod testclient;
pub mod vtstore;
pub mod wire;

pub use daemon::{Config, Daemon};

/// Daemon version reported in `welcome` / `host.info` / `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Pinned Ghostty revision of the vendored libghostty-vt (§11 D16).
pub fn ghostty_rev() -> &'static str {
    include_str!("../../../vendor/ghostty/MMUX_PINNED_REV").trim()
}

/// Milliseconds since the unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
