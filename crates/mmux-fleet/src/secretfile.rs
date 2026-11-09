//! The control node's secret file store and `mmux.secret.get` handler
//! (CONTRACTS §8.3; beads f26, f46). Pure file I/O, no async: shared by the
//! controller (`mmux_fleetctl::FileSecrets`, re-exported unchanged) and the
//! control node's daemon (`mmuxd::apps::secretserve`), so both read the same
//! `secrets.json` and answer with the same code.
//!
//! ```text
//!  $XDG_CONFIG_HOME/mmux/fleet/secrets.json   {app: {name: value}}   0600, dir 0700
//!     group/other-readable ─► never read, never replaced
//!  handle_secret_get(lookup, docs, decls, from, params)
//!     └─ seal::authorize ─► lookup(app, name) ─► seal(epk, "<app>/<from>/<name>") ─► {epk, nonce, ct, persist}
//! ```
//!
//! Nothing here logs, caches or returns a value unsealed.

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

use mmux_proto::error::{ErrorCode, RpcError};

use crate::{
    seal::{self, SecretDocs, SecretGetParams, SecretGetReply},
    SecretDecl,
};

/// The store file under [`FileSecrets::dir`].
pub const SECRETS_FILE: &str = "secrets.json";

/// The controller's registered manifests, relative to its state dir
/// (`mmux_fleetctl::docs::{DOCS_DIR, APPS_FILE}`): `[[secrets]]` come from here.
pub const CTL_APPS_FILE: &str = "docs/apps.json";

/// `{app: {name: value}}`.
type Values = BTreeMap<String, BTreeMap<String, String>>;

/// Why the store could not be read or written. Never carries file contents.
#[derive(Debug, thiserror::Error)]
pub enum SecretFileError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A group/other-readable file: refused, not read.
    #[error("{} is mode {mode:o}; secrets need 0600", path.display())]
    Mode { path: PathBuf, mode: u32 },
    /// Not `{app: {name: value}}` JSON (the error names the file, never its bytes).
    #[error("{} is not a secrets file", path.display())]
    Corrupt { path: PathBuf },
    #[error("encode secrets: {0}")]
    Encode(String),
}

/// `0600` JSON (`secrets.json`, dir `0700`) under `dir`: the headless and test
/// stand-in for the Keychain store (f34). A file readable by group or others
/// is never read nor replaced.
pub struct FileSecrets {
    pub dir: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn new(dir: PathBuf) -> Self { Self { dir, lock: Mutex::new(()) } }

    /// `<dir>/secrets.json`.
    pub fn path(&self) -> PathBuf { self.dir.join(SECRETS_FILE) }

    fn load(&self) -> Result<Values, SecretFileError> {
        let p = self.path();
        let meta = match std::fs::metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Values::new()),
            Err(e) => return Err(e.into()),
        };
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(SecretFileError::Mode { path: p, mode });
        }
        serde_json::from_slice(&std::fs::read(&p)?).map_err(|_| SecretFileError::Corrupt { path: p })
    }

    fn store(&self, v: &Values) -> Result<(), SecretFileError> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        let tmp = self.dir.join(format!(".{SECRETS_FILE}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let body = serde_json::to_vec(v).map_err(|e| SecretFileError::Encode(e.to_string()))?;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(&body)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, self.path())?;
        if let Ok(d) = std::fs::File::open(&self.dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }

    /// The value of `app`/`name`: `Ok(None)` when unset or no file; a refused
    /// (group/other-readable) or corrupt file is an error.
    pub fn try_get(&self, app: &str, name: &str) -> Result<Option<String>, SecretFileError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.load()?.get(app).and_then(|m| m.get(name)).cloned())
    }

    /// [`try_get`](Self::try_get); an unreadable store is warned (file name
    /// and reason only) and reads as unset.
    pub fn get(&self, app: &str, name: &str) -> Option<String> {
        self.try_get(app, name).unwrap_or_else(|e| {
            tracing::warn!(%app, %name, "secrets: {e}");
            None
        })
    }

    /// Set `app`/`name` (atomic replace, `0600`).
    pub fn set(&self, app: &str, name: &str, value: &str) -> Result<(), SecretFileError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut v = self.load()?;
        v.entry(app.to_owned()).or_default().insert(name.to_owned(), value.to_owned());
        self.store(&v)
    }
}

/// The `[[secrets]]` of every app the controller registered, from
/// `<ctl_state_dir>/docs/apps.json` ([`CTL_APPS_FILE`]). Missing or
/// unreadable → empty (every request is then `denied`: no declaration).
pub fn registered_decls(ctl_state_dir: &Path) -> BTreeMap<String, Vec<SecretDecl>> {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Manifest {
        secrets: Vec<SecretDecl>,
    }
    let p = ctl_state_dir.join(CTL_APPS_FILE);
    let Ok(bytes) = std::fs::read(&p) else { return BTreeMap::new() };
    match serde_json::from_slice::<BTreeMap<String, Manifest>>(&bytes) {
        Ok(m) => m.into_iter().map(|(app, m)| (app, m.secrets)).collect(),
        Err(_) => {
            tracing::warn!("secrets: {} is not a manifest registry", p.display());
            BTreeMap::new()
        }
    }
}

/// `mmux.secret.get` from `requester` (the hub-verified `msg.from`): the
/// [`seal::authorize`] rule against the signed docs and the app's
/// `[[secrets]]` declarations, then `lookup(app, name)` (only once
/// authorized), then the value sealed with aad `"<app>/<requester>/<name>"`.
/// Refusals are `PermissionDenied` with reason `grant_missing` / `denied`; an
/// authorized secret with no value stored is `NotFound`. Nothing here logs a value.
pub fn handle_secret_get(lookup: &dyn Fn(&str, &str) -> Option<String>, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, p: &SecretGetParams) -> Result<SecretGetReply, RpcError> {
    let decl = decls.iter().find(|d| d.name == p.name);
    if let Err(e) = seal::authorize(docs, decl, requester, p) {
        tracing::info!(app = %p.app, name = %p.name, %requester, "secret.get refused: {}", e.message);
        return Err(e);
    }
    let Some(value) = lookup(&p.app, &p.name) else {
        return Err(RpcError::new(ErrorCode::NotFound, format!("no value is set for secret {}/{} on the control node", p.app, p.name)));
    };
    let aad = seal::aad(&p.app, requester, &p.name);
    let sealed = seal::seal(&p.epk, aad.as_bytes(), value.as_bytes()).map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?;
    tracing::debug!(app = %p.app, name = %p.name, %requester, "secret.get: sealed");
    Ok(SecretGetReply { sealed, persist: decl.is_some_and(|d| d.persist) })
}

/// [`handle_secret_get`] on a bus request's JSON `data`.
pub fn serve_secret_get(lookup: &dyn Fn(&str, &str) -> Option<String>, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, data: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
    let p: SecretGetParams = serde_json::from_value(data.clone()).map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("mmux.secret.get: {e}")))?;
    let r = handle_secret_get(lookup, docs, decls, requester, &p)?;
    serde_json::to_value(r).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

    #[test]
    fn refused_and_corrupt_files_are_errors_that_name_no_value() {
        let t = tmp();
        let s = FileSecrets::new(t.path().join("f"));
        assert_eq!(s.try_get("a", "N").unwrap(), None, "no file = unset");
        s.set("a", "N", "v-hunter2").unwrap();
        assert_eq!(s.try_get("a", "N").unwrap().as_deref(), Some("v-hunter2"));
        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o640)).unwrap();
        let e = s.try_get("a", "N").unwrap_err();
        assert!(matches!(e, SecretFileError::Mode { mode: 0o640, .. }) && !e.to_string().contains("hunter2"), "{e}");
        assert_eq!(s.get("a", "N"), None);
        std::fs::write(s.path(), "{not json hunter2").unwrap();
        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let e = s.try_get("a", "N").unwrap_err();
        assert!(matches!(e, SecretFileError::Corrupt { .. }) && !e.to_string().contains("hunter2"), "{e}");
    }

    #[test]
    fn registered_decls_reads_the_controllers_apps_json() {
        let t = tmp();
        assert!(registered_decls(t.path()).is_empty());
        std::fs::create_dir_all(t.path().join("docs")).unwrap();
        std::fs::write(t.path().join(CTL_APPS_FILE), r#"{"demo":{"name":"demo","roles":{},"secrets":[{"name":"DB","roles":["server"],"persist":true}]},"bare":{"name":"bare"}}"#).unwrap();
        let d = registered_decls(t.path());
        assert_eq!(d["demo"], vec![SecretDecl { name: "DB".into(), roles: vec!["server".into()], persist: true }]);
        assert!(d["bare"].is_empty());
        std::fs::write(t.path().join(CTL_APPS_FILE), "nope").unwrap();
        assert!(registered_decls(t.path()).is_empty());
    }
}
