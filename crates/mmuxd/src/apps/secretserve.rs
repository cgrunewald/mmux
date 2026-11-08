//! f46 secret serve (harness/apps/CONTRACTS.md §8.3, §6.7, §13): the roster's
//! control node's daemon answers `mmux.secret.get` from the fleet's shared
//! secret store, so services get secrets whether or not the app or the CLI runs.
//!
//! ```text
//!  n1 mmuxd ── mmux.secret.get{app, role, name, epk} to mac ──► hub ──► bus.deliver
//!                                                                 │
//!  control node's mmuxd: SecretServe (accepts only while roster.machines[me].control)
//!     msg.app != ""  ─► PermissionDenied denied (only daemons ask, never services)
//!     docs  = this daemon's verified roster / placement / policy
//!     decls = <ctl state>/docs/apps.json [[secrets]]          ($XDG_DATA_HOME/mmux/fleet)
//!     store = <keys dir>/secrets.json, 0600, read per request  ($XDG_CONFIG_HOME/mmux/fleet | MMUX_KEYS=file:<dir>)
//!     └─ mmux_fleet::secretfile::serve_secret_get (the controller's own handler):
//!        seal::authorize ─► read the value ─► seal to the requester's epk ─► {epk, nonce, ct, persist}
//! ```
//!
//! Not control (or no roster / no node name yet): the sink does not accept the
//! topic, so a request finds no handler (`NotFound`). The check runs on every
//! message, so a roster change takes effect at once, without a restart.
//!
//! Values are never logged, returned unsealed or kept: the store file is read
//! on each request and the plaintext dropped once sealed.
//!
//! Paths: an in-process daemon with `Config.pane_env` (tests, the fake fleet)
//! resolves `MMUX_KEYS`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `HOME` from it
//! only; a real daemon from its process environment, as the app and the CLI
//! do (mmux-ffi `apps::providers`, mmux-cli `apps::ctx`). `MMUX_KEYS=keychain`
//! puts the values where only the app can read them: unsupported for
//! services (f41 decision): every authorized request is `NotFound` with
//! [`keychain_unsupported`]'s message (and warned).

use std::{
    path::PathBuf,
    sync::{Arc, Weak},
};

use async_trait::async_trait;
use mmux_fleet::{
    seal::SecretDocs,
    secretfile::{self, FileSecrets},
};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, topics},
    relay::BusMsg,
    value::Value,
};

use crate::{
    bus::BusSink,
    daemon::{rpc, Daemon},
};

/// The bus sink source this sink is registered under.
pub const SINK_SOURCE: &str = "secrets";

/// `MMUX_KEYS=file:<dir>` | `keychain` (mmux-ffi `apps::ENV_KEYS`).
pub const ENV_KEYS: &str = "MMUX_KEYS";

/// Serves `mmux.secret.get` while this node is the roster's control node.
struct SecretServe {
    daemon: Weak<Daemon>,
}

/// Register the secret sink on `d`'s bus (source [`SINK_SOURCE`]).
/// `[apps] enabled = false`: nothing (as an old daemon, no handler).
pub fn serve(d: &Arc<Daemon>) {
    if !d.apps.enabled() {
        return;
    }
    d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(SecretServe { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
}

/// Is this node the held roster's control node? No roster or no node name: no.
pub fn is_control_node(d: &Daemon) -> bool {
    let me = d.bus.node();
    !me.is_empty() && d.apps.fleetdocs.roster().is_some_and(|(_, r)| r.machines.get(&me).is_some_and(|m| m.control))
}

/// Where the secret values live: `Some(<dir>)` holding `secrets.json`, or
/// `None` when they are in the Keychain (`MMUX_KEYS=keychain`).
pub fn keys_dir(d: &Daemon) -> Option<PathBuf> {
    let keys = env(d, ENV_KEYS).unwrap_or_default();
    if keys == "keychain" {
        return None;
    }
    Some(keys.strip_prefix("file:").filter(|p| !p.is_empty()).map(PathBuf::from).unwrap_or_else(|| xdg(d, "XDG_CONFIG_HOME", ".config").join("mmux/fleet")))
}

/// The controller's state dir (`$XDG_DATA_HOME/mmux/fleet`): its registered manifests.
pub fn ctl_state_dir(d: &Daemon) -> PathBuf { xdg(d, "XDG_DATA_HOME", ".local/share").join("mmux/fleet") }

/// `var` from `Config.pane_env` when the daemon has one (in-process daemons:
/// never the test process's own environment), else from the process.
fn env(d: &Daemon, var: &str) -> Option<String> {
    if d.cfg.pane_env.is_empty() {
        return std::env::var(var).ok().filter(|v| !v.is_empty());
    }
    d.cfg.pane_env.iter().find(|(k, _)| k == var).map(|(_, v)| v.clone()).filter(|v| !v.is_empty())
}

fn xdg(d: &Daemon, var: &str, fallback: &str) -> PathBuf {
    match env(d, var) {
        Some(p) => PathBuf::from(p),
        None => env(d, "HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")).join(fallback),
    }
}

/// f41: the refusal a service gets for an authorized `secret.get` while the
/// control node keeps its secrets in the Keychain (`MMUX_KEYS=keychain`):
/// unsupported for services (docs/apps.md, "Secrets").
pub fn keychain_unsupported(app: &str, name: &str) -> String {
    format!("secret {app}/{name}: this fleet keeps its secrets in the Mac's Keychain ({ENV_KEYS}=keychain), which the control node's daemon cannot read, so services cannot get them; keep fleet secrets in the file store (unset {ENV_KEYS}) and set them again")
}

impl SecretServe {
    fn get(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::Internal, "daemon is shutting down"))?;
        if !is_control_node(&d) {
            // the roster changed between accepts() and here
            return Err(rpc(ErrorCode::NotFound, format!("no handler for {}", msg.topic)));
        }
        if !msg.app.is_empty() {
            tracing::info!(id = %msg.id, from = %msg.from, app = %msg.app, "secret.get refused: an app message");
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{}: only daemons ask for secrets, not app {} on {}", msg.topic, msg.app, msg.from)));
        }
        let fd = &d.apps.fleetdocs;
        let (roster, placement, policy) = (fd.roster().map(|r| r.1).unwrap_or_default(), fd.placement().map(|p| p.1).unwrap_or_default(), fd.policy().map(|p| p.1).unwrap_or_default());
        let data = mp_to_json(&msg.data);
        let app = data.get("app").and_then(|a| a.as_str()).unwrap_or_default();
        let decls = secretfile::registered_decls(&ctl_state_dir(&d)).remove(app).unwrap_or_default();
        let store = keys_dir(&d).map(FileSecrets::new);
        let lookup = |app: &str, name: &str| match &store {
            Some(s) => s.get(app, name),
            None => {
                tracing::warn!(%app, %name, "secrets: {ENV_KEYS}=keychain; the control node's daemon cannot read the Keychain");
                None
            }
        };
        let reply = secretfile::serve_secret_get(&lookup, &SecretDocs { roster: &roster, placement: &placement, policy: &policy }, &decls, &msg.from, &data);
        // f41: Keychain mode is not supported for service secrets: say so to the service (authorized requests only)
        let reply = match reply {
            Err(e) if store.is_none() && e.code == ErrorCode::NotFound => Err(rpc(ErrorCode::NotFound, keychain_unsupported(app, data.get("name").and_then(|n| n.as_str()).unwrap_or_default()))),
            r => r,
        }?;
        Ok(json_to_mp(&reply))
    }
}

#[async_trait]
impl BusSink for SecretServe {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { vec![topics::SECRET_GET.to_owned()] }

    /// Only `mmux.secret.get`, and only while this node is the control node.
    fn accepts(&self, msg: &BusMsg) -> bool { msg.topic == topics::SECRET_GET && self.daemon.upgrade().is_some_and(|d| is_control_node(&d)) }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> { self.get(msg) }
}
