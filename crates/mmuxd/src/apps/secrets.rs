//! Secrets for services (CONTRACTS §8.3; bead f26): `secret.get{name}` →
//! grant check → sealed `mmux.secret.get` to the control node → opened in
//! memory, never written (unless `persist`), never logged.
//!
//! ```text
//!  service ── secret.get{name} ──► appsock (grant secrets:<name>) ──► Secrets::get
//!    ├─ grant secrets:<name> for this node in the signed consent? no ─► grant_missing
//!    ├─ persisted <state_dir>/apps/<app>/secrets/<name> (0600)? ─► served from it
//!    └─ EphemeralOpenKey::new() ─► request mmux.secret.get{app, role, name, epk} to the
//!         roster's control node (f41: [`control_node`]; `mac` without a roster)
//!         (signed by the bus once enrolled; 10 s timeout) ─► {epk, nonce, ct, persist}
//!         ─► open(key, aad "<app>/<node>/<name>") ─► value to the service
//!            persist ─► write 0600 (dir 0700), atomically; else memory only, no cache
//! ```
//!
//! Values are never logged at any level, never part of an error message, and
//! never in a file except a persisted secret. A revoked grant removes the
//! persisted file at the next doc change ([`Secrets::prune`]) and refuses
//! the next call at once.

use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use mmux_fleet::{
    consent::grants_for,
    seal::{self, EphemeralOpenKey, SecretGetParams, SecretGetReply},
    FleetPolicy, Grant,
};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason, topics},
    relay::{BusKind, BusPublishParams},
};

use super::appsock::{current_grants, AppIdent};
use crate::daemon::Daemon;

/// How long the control node has to answer.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Conn id the daemon's own `mmux.secret.get` requests are published as.
pub const SECRETS_CONN: u64 = u64::MAX - 26;
/// Persisted secrets: `<state_dir>/apps/<app>/<SECRETS_DIR>/<name>`.
pub const SECRETS_DIR: &str = "secrets";

/// f41: where `mmux.secret.get` goes: the held roster's control node (the
/// machine marked `control`), whatever it is called; `mac` with no roster or
/// no control node (the legacy Mac relay resolves `mac` to its local node).
pub fn control_node(d: &Daemon) -> String {
    d.apps.fleetdocs.roster().and_then(|(_, r)| r.machines.into_iter().find(|(_, m)| m.control).map(|(n, _)| n)).unwrap_or_else(|| "mac".to_owned())
}

/// The daemon side of secret delivery.
#[derive(Debug, Default)]
pub struct Secrets {
    /// `mmux.secret.get` requests sent to the control node (tests: no cache).
    requests: AtomicU64,
    /// The values handed to each app's instances in this daemon's life (memory only): scheduled
    /// jobs redact them from stored and live output ([`Secrets::handed`]).
    handed: Arc<std::sync::Mutex<std::collections::BTreeMap<String, std::collections::BTreeSet<String>>>>,
}

fn internal(m: &str) -> RpcError { RpcError::new(ErrorCode::Internal, m) }

/// `<apps_dir>/<app>/secrets/<name>`.
pub fn persisted_path(apps_dir: &Path, app: &str, name: &str) -> PathBuf { apps_dir.join(app).join(SECRETS_DIR).join(name) }

/// A persisted value, when the file is a regular `0600` file (anything else
/// is ignored and replaced on the next persisting fetch).
fn read_persisted(p: &Path) -> Option<String> {
    let m = std::fs::symlink_metadata(p).ok()?;
    if !m.file_type().is_file() || m.permissions().mode() & 0o077 != 0 {
        tracing::warn!(path = %p.display(), "secrets: persisted file is not a 0600 regular file; ignored");
        return None;
    }
    String::from_utf8(std::fs::read(p).ok()?).ok()
}

/// Write `value` to `p` `0600` (dir `0700`) via a temp file and rename.
fn write_persisted(p: &Path, value: &str) -> std::io::Result<()> {
    let dir = p.parent().ok_or_else(|| std::io::Error::other("no parent"))?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    static N: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(".{}.{}.{}.tmp", p.file_name().and_then(|n| n.to_str()).unwrap_or("s"), std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let r = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(value.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, p)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

impl Secrets {
    pub fn new() -> Secrets { Secrets::default() }

    /// The values handed to `app`'s instances so far (for redaction; never logged).
    pub fn handed(&self) -> impl Fn(&str) -> Vec<String> + Send + Sync + 'static {
        let h = self.handed.clone();
        move |app: &str| h.lock().unwrap().get(app).map(|s| s.iter().cloned().collect()).unwrap_or_default()
    }

    /// Remember a value handed to `app` (job output redaction) and register it with the
    /// logger, so no log record of any process component here ever carries it (docs/logging.md).
    fn hand(&self, app: &str, value: &str) {
        mmux_log::redact::add_secret(value);
        self.handed.lock().unwrap().entry(app.to_owned()).or_default().insert(value.to_owned());
    }

    /// `mmux.secret.get` requests sent so far.
    pub fn requests(&self) -> u64 { self.requests.load(Ordering::SeqCst) }

    /// `secret.get{name}` from an instance (the app socket already checked
    /// the grant; checked again here, per call, from the signed consent).
    pub async fn get(&self, d: &Arc<Daemon>, ident: &AppIdent, name: &str) -> Result<String, RpcError> {
        let grant: Grant = format!("secrets:{name}").parse().map_err(|e: String| RpcError::new(ErrorCode::InvalidParams, e))?;
        let node = Some(d.bus.node()).filter(|n| !n.is_empty()).unwrap_or_else(|| ident.node.clone());
        let path = persisted_path(d.apps.state_dir(), &ident.app, name);
        if !current_grants(d, ident).contains(&grant) {
            tracing::info!(app = %ident.app, role = %ident.role, %name, "secret.get refused: no grant");
            let _ = std::fs::remove_file(&path);
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, format!("{}/{} has no `{grant}` grant on {node}", ident.app, ident.role)));
        }
        if let Some(v) = read_persisted(&path) {
            tracing::debug!(app = %ident.app, %name, "secret.get: served from the persisted copy");
            self.hand(&ident.app, &v);
            return Ok(v);
        }
        let (key, epk) = EphemeralOpenKey::new().map_err(|e| internal(&e.to_string()))?;
        let params = SecretGetParams { app: ident.app.clone(), role: ident.role.clone(), name: name.to_owned(), epk };
        let data = json_to_mp(&serde_json::to_value(&params).map_err(|e| internal(&e.to_string()))?);
        self.requests.fetch_add(1, Ordering::SeqCst);
        let publish = BusPublishParams { topic: topics::SECRET_GET.into(), kind: BusKind::Request, to: Some(control_node(d)), data, timeout_ms: TIMEOUT.as_millis() as u64, ..Default::default() }; // f41: the roster's control node, not a node named `mac`
        let r = d.bus.publish(SECRETS_CONN, publish).await.inspect_err(|e| tracing::warn!(app = %ident.app, %name, err = %e, "secret.get: control node request failed"))?;
        let reply: SecretGetReply = serde_json::from_value(r.reply.as_ref().map(mp_to_json).unwrap_or_default()).map_err(|_| internal("secret.get: the control node's reply is not a sealed secret"))?;
        let aad = seal::aad(&ident.app, &node, name);
        let plain = seal::open(key, &reply.sealed, aad.as_bytes()).map_err(|_| internal("secret.get: the sealed reply did not open"))?;
        let value = String::from_utf8(plain).map_err(|_| internal("secret.get: the value is not UTF-8"))?;
        if reply.persist {
            if let Err(e) = write_persisted(&path, &value) {
                tracing::warn!(app = %ident.app, %name, err = %e, "secret.get: persisting failed");
            }
        }
        tracing::debug!(app = %ident.app, %name, persist = reply.persist, "secret.get: delivered");
        self.hand(&ident.app, &value);
        Ok(value)
    }

    /// Remove persisted secrets whose grant this node no longer has (revoked,
    /// app removed, no Policy doc). Called on every doc change.
    pub fn prune(&self, apps_dir: &Path, policy: Option<&FleetPolicy>, node: &str) {
        if node.is_empty() {
            return; // grants are per node: unknown before the first attach
        }
        let Ok(apps) = std::fs::read_dir(apps_dir) else { return };
        for app in apps.flatten() {
            let app_name = app.file_name().to_string_lossy().into_owned();
            let Ok(files) = std::fs::read_dir(app.path().join(SECRETS_DIR)) else { continue };
            let grants = policy.and_then(|p| p.consent.get(&app_name)).map(|c| grants_for(c, node)).unwrap_or_default();
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !grants.contains(&Grant::Secrets(name.clone())) {
                    tracing::debug!(app = %app_name, %name, "secrets: grant gone; persisted copy removed");
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }
}
