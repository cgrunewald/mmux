//! Handshake (§6). The first CTRL message on a connection is a `hello`
//! request (see [`crate::methods::m::Hello`]); the daemon answers with
//! [`Welcome`] or closes with `err.incompatible`.

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, RpcError},
    ids::{ClientId, HostId},
};

/// Major protocol version. Bumped only for incompatible changes.
pub const PROTO_VERSION: u32 = 1;

/// Feature flags advertised in `caps`.
pub mod caps {
    pub const GIT: &str = "git";
    pub const NVIM: &str = "nvim";
    pub const PLUGINS: &str = "plugins";
    pub const RESUME: &str = "resume";
    pub const RESOURCES: &str = "resources";
    pub const FETCH: &str = "fetch";
    pub const PORTFWD: &str = "portfwd";
    /// Bus + relay methods (`bus.*`, `relay.*`, `hook.*`; docs/relay.html).
    pub const RELAY: &str = "relay";
    /// Agent tracking (`agent.*`, topic `agent.state`; CONTRACTS §3).
    pub const AGENTS: &str = "agents";
    /// Screen patterns understand a `(?i)` prefix (ignore case). Without it the app sends
    /// `agents_match::for_old_daemon` (case variants) in `agent.configure`.
    pub const AGENTS_ICASE: &str = "agents-icase";
    /// `file.put.*` uploads into the paste dir (CONTRACTS §10).
    pub const FILES: &str = "files";
    /// Clipboard bridge (`clip.get`, `clip.reply`, topic `clip.request`; CONTRACTS §12).
    pub const CLIP: &str = "clip";
    /// Fleet enrollment + signed docs (`fleet.*`; harness/apps/CONTRACTS.md §9, §14).
    /// Not advertised until f01b adds it to `Daemon::caps`.
    pub const FLEET: &str = "fleet";
    /// Fleet apps: supervisor + app socket (`app.*`; CONTRACTS §7).
    pub const APPS: &str = "apps";
    /// Chunked bundle store (`bundle.*`; CONTRACTS §9.7).
    pub const BUNDLES2: &str = "bundles2";
    /// Link layer status (`net.*`, `bus.forward`; CONTRACTS §5, §6.6).
    pub const NET: &str = "net";
    /// Live app settings: the daemon applies `config` / `config_on` of the Placement doc
    /// (docs/apps.md "Settings"); without it a machine keeps the bundle's `[config]` values.
    pub const APP_CONFIG: &str = "app-config";
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hello {
    pub proto: u32,
    pub client_name: String,
    pub client_id: ClientId,
    pub caps: Vec<String>,
}

impl Hello {
    pub fn new(client_name: impl Into<String>, client_id: ClientId, caps: &[&str]) -> Self {
        Self {
            proto: PROTO_VERSION,
            client_name: client_name.into(),
            client_id,
            caps: caps.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    /// Server-side check. `Err` must be sent as the response and the
    /// connection closed.
    pub fn check_compatible(&self) -> Result<(), RpcError> {
        if self.proto == PROTO_VERSION {
            Ok(())
        } else {
            Err(RpcError::new(
                ErrorCode::Incompatible,
                format!("client proto {} != daemon proto {}", self.proto, PROTO_VERSION),
            ))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Welcome {
    pub proto: u32,
    pub daemon_version: String,
    pub host_id: HostId,
    pub os: String,
    pub arch: String,
    pub caps: Vec<String>,
    /// Pinned Ghostty revision of mmux-vt; core must match it (§11 D16).
    pub ghostty_rev: String,
}

impl Welcome {
    pub fn has_cap(&self, cap: &str) -> bool { self.caps.iter().any(|c| c == cap) }
}
