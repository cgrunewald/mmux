//! Headless secret store and the controller's `mmux.secret.get` handler
//! (CONTRACTS §8.3; bead f26). Values live only here, on the control node;
//! they leave it sealed to one requester's ephemeral key and are never logged.
//!
//! ```text
//!  mmux.secret.get{app, role, name, epk} from msg.from (verified by the hub)
//!    └─ seal::authorize: roster ─► consent grant secrets:<name> ─► hosts a role in [[secrets]].roles
//!       └─ SecretStore::get(app, name) ─► seal(epk, "<app>/<from>/<name>") ─► {epk, nonce, ct, persist}
//! ```

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::Mutex,
};

use mmux_fleet::{
    seal::{self, SecretDocs, SecretGetParams, SecretGetReply},
    SecretDecl,
};
use mmux_proto::error::{ErrorCode, RpcError};

use crate::api::{CtlError, SecretStore};

/// The store file under [`FileSecrets::dir`].
pub const SECRETS_FILE: &str = "secrets.json";

/// `{app: {name: value}}`.
type Values = BTreeMap<String, BTreeMap<String, String>>;

/// `0600` JSON (`secrets.json`, dir `0700`) under `dir`: the headless and test
/// stand-in for the Keychain store (f34). A file readable by group or others
/// is never read nor replaced.
pub struct FileSecrets {
    pub dir: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn new(dir: PathBuf) -> Self { Self { dir, lock: Mutex::new(()) } }

    fn path(&self) -> PathBuf { self.dir.join(SECRETS_FILE) }

    fn load(&self) -> Result<Values, CtlError> {
        let p = self.path();
        let meta = match std::fs::metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Values::new()),
            Err(e) => return Err(e.into()),
        };
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CtlError::Other(format!("{} is mode {mode:o}; secrets need 0600", p.display())));
        }
        // the error names the file, never its contents
        serde_json::from_slice(&std::fs::read(&p)?).map_err(|_| CtlError::Other(format!("{} is not a secrets file", p.display())))
    }

    fn store(&self, v: &Values) -> Result<(), CtlError> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        let tmp = self.dir.join(format!(".{SECRETS_FILE}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let body = serde_json::to_vec(v).map_err(|e| CtlError::Other(format!("encode secrets: {e}")))?;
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
}

impl SecretStore for FileSecrets {
    fn get(&self, app: &str, name: &str) -> Option<String> {
        let _g = self.lock.lock().unwrap();
        match self.load() {
            Ok(v) => v.get(app).and_then(|m| m.get(name)).cloned(),
            Err(e) => {
                tracing::warn!(%app, %name, "secrets: {e}");
                None
            }
        }
    }

    fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError> {
        let _g = self.lock.lock().unwrap();
        let mut v = self.load()?;
        v.entry(app.to_owned()).or_default().insert(name.to_owned(), value.to_owned());
        self.store(&v)
    }
}

/// `mmux.secret.get` from `requester` (the hub-verified `msg.from`): the
/// [`seal::authorize`] rule against the signed docs and the app's
/// `[[secrets]]` declarations, then the value sealed with aad
/// `"<app>/<requester>/<name>"`. Refusals are `PermissionDenied` with reason
/// `grant_missing` / `denied`; an authorized secret with no value stored is
/// `NotFound`. Nothing here logs a value.
pub fn handle_secret_get(store: &dyn SecretStore, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, p: &SecretGetParams) -> Result<SecretGetReply, RpcError> {
    let decl = decls.iter().find(|d| d.name == p.name);
    if let Err(e) = seal::authorize(docs, decl, requester, p) {
        tracing::info!(app = %p.app, name = %p.name, %requester, "secret.get refused: {}", e.message);
        return Err(e);
    }
    let Some(value) = store.get(&p.app, &p.name) else {
        return Err(RpcError::new(ErrorCode::NotFound, format!("no value is set for secret {}/{} on the control node", p.app, p.name)));
    };
    let aad = seal::aad(&p.app, requester, &p.name);
    let sealed = seal::seal(&p.epk, aad.as_bytes(), value.as_bytes()).map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?;
    tracing::debug!(app = %p.app, name = %p.name, %requester, "secret.get: sealed");
    Ok(SecretGetReply { sealed, persist: decl.is_some_and(|d| d.persist) })
}

/// [`handle_secret_get`] on a bus request's JSON `data` (the shape a
/// `mmux.secret.get` handler on the control node's bus receives).
pub fn serve_secret_get(store: &dyn SecretStore, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, data: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
    let p: SecretGetParams = serde_json::from_value(data.clone()).map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("mmux.secret.get: {e}")))?;
    let r = handle_secret_get(store, docs, decls, requester, &p)?;
    serde_json::to_value(r).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
}

#[cfg(test)]
mod tests {
    use mmux_fleet::{
        seal::{open, EphemeralOpenKey},
        AppPlacement, Consent, FleetPolicy, Grant, Machine, Placement, RolePlacement, Roster,
    };
    use mmux_proto::fleet::reason_of;

    use super::*;

    const V: &str = "tok-Zq81-secret";

    fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

    #[test]
    fn file_secrets_are_0600_json_under_a_0700_dir() {
        let t = tmp();
        let dir = t.path().join("ctl");
        let s = FileSecrets::new(dir.clone());
        assert_eq!(s.get("demo", "DB"), None);
        s.set("demo", "DB", V).unwrap();
        s.set("demo", "API", "a2").unwrap();
        s.set("other", "DB", "o1").unwrap();
        assert_eq!(s.get("demo", "DB").as_deref(), Some(V));
        assert_eq!(s.get("other", "DB").as_deref(), Some("o1"), "per app");
        assert_eq!(s.get("other", "API"), None);
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join(SECRETS_FILE)), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp files left");
        // survives a new store on the same dir
        assert_eq!(FileSecrets::new(dir.clone()).get("demo", "API").as_deref(), Some("a2"));
        // a world-readable file is neither read nor replaced
        std::fs::set_permissions(dir.join(SECRETS_FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(s.get("demo", "DB"), None);
        let e = s.set("demo", "DB", "new").unwrap_err();
        assert!(e.to_string().contains("0600") && !e.to_string().contains(V), "{e}");
        assert_eq!(mode(&dir.join(SECRETS_FILE)), 0o644, "left alone");
        // a corrupt file: the error names the file, not its bytes
        std::fs::write(dir.join(SECRETS_FILE), "garbage-hunter2").unwrap();
        std::fs::set_permissions(dir.join(SECRETS_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
        let e = s.set("demo", "DB", "x").unwrap_err();
        assert!(!e.to_string().contains("hunter2"), "{e}");
    }

    fn docs() -> (Roster, Placement, FleetPolicy) {
        let m = Machine { sign_pub: "k".into(), ..Default::default() };
        let roster = Roster { fleet: "f".into(), machines: [("atlas".to_owned(), m.clone()), ("forge".to_owned(), m)].into() };
        let rp = |n: &str| RolePlacement { nodes: vec![n.to_owned()], epoch: 1, committed: true };
        let placement = Placement { frozen_ms: 0, apps: [("demo".to_owned(), AppPlacement { roles: [("server".to_owned(), rp("atlas")), ("worker".to_owned(), rp("forge"))].into(), ..Default::default() })].into() };
        let g = [Grant::Secrets("DB".into())];
        let consent = Consent { app: "demo".into(), grants: [("atlas".to_owned(), g.clone().into()), ("forge".to_owned(), g.into())].into(), ..Default::default() };
        (roster, placement, FleetPolicy { rules: vec![], consent: [("demo".to_owned(), consent)].into() })
    }

    #[test]
    fn handler_seals_only_for_an_authorized_requester() {
        let t = tmp();
        let store = FileSecrets::new(t.path().to_owned());
        store.set("demo", "DB", V).unwrap();
        let (roster, placement, policy) = docs();
        let d = SecretDocs { roster: &roster, placement: &placement, policy: &policy };
        let decls = [SecretDecl { name: "DB".into(), roles: vec!["server".into()], persist: true }];

        let (k, epk) = EphemeralOpenKey::new().unwrap();
        let p = SecretGetParams { app: "demo".into(), role: "server".into(), name: "DB".into(), epk };
        let j = serve_secret_get(&store, &d, &decls, "atlas", &serde_json::to_value(&p).unwrap()).unwrap();
        assert!(!j.to_string().contains(V), "the reply is sealed: {j}");
        assert_eq!(j["persist"], true);
        let r: SecretGetReply = serde_json::from_value(j).unwrap();
        assert_eq!(open(k, &r.sealed, b"demo/atlas/DB").unwrap(), V.as_bytes(), "aad = app/requester/name");

        // sealed for atlas: forge's aad does not open it
        let (k, epk) = EphemeralOpenKey::new().unwrap();
        let r = handle_secret_get(&store, &d, &decls, "atlas", &SecretGetParams { epk, ..p.clone() }).unwrap();
        assert!(open(k, &r.sealed, b"demo/forge/DB").is_err());

        let reason = |e: RpcError| (e.code, reason_of(&e).map(str::to_owned), e.message.contains(V));
        let deny = |r: &str| (ErrorCode::PermissionDenied, Some(r.to_owned()), false);
        // granted but not hosting the role
        assert_eq!(reason(handle_secret_get(&store, &d, &decls, "forge", &SecretGetParams { role: "worker".into(), ..p.clone() }).unwrap_err()), deny("denied"));
        // not in the roster
        assert_eq!(reason(handle_secret_get(&store, &d, &decls, "mallory", &p).unwrap_err()), deny("denied"));
        // another app asking for this name: no consent
        assert_eq!(reason(handle_secret_get(&store, &d, &decls, "atlas", &SecretGetParams { app: "other".into(), ..p.clone() }).unwrap_err()), deny("grant_missing"));
        // undeclared secret
        assert_eq!(reason(handle_secret_get(&store, &d, &[], "atlas", &p).unwrap_err()), deny("denied"));
        // authorized, nothing stored
        let empty = FileSecrets::new(t.path().join("empty"));
        assert_eq!(reason(handle_secret_get(&empty, &d, &decls, "atlas", &p).unwrap_err()), (ErrorCode::NotFound, None, false));
        // a bad epk
        let e = handle_secret_get(&store, &d, &decls, "atlas", &SecretGetParams { epk: "nope".into(), ..p.clone() }).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert!(!e.message.contains(V));
        // bad request data
        assert_eq!(serve_secret_get(&store, &d, &decls, "atlas", &serde_json::json!({"app": 3})).unwrap_err().code, ErrorCode::InvalidParams);
        // persist follows the declaration
        let decls = [SecretDecl { persist: false, ..decls[0].clone() }];
        let (_k, epk) = EphemeralOpenKey::new().unwrap();
        assert!(!handle_secret_get(&store, &d, &decls, "atlas", &SecretGetParams { epk, ..p }).unwrap().persist);
    }
}
