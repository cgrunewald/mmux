//! Headless secret store and the controller's `mmux.secret.get` handler
//! (CONTRACTS §8.3; bead f26). Values live only here, on the control node;
//! they leave it sealed to one requester's ephemeral key and are never logged.
//!
//! ```text
//!  mmux.secret.get{app, role, name, epk} from msg.from (verified by the hub)
//!    └─ seal::authorize: roster ─► consent grant secrets:<name> ─► hosts a role in [[secrets]].roles
//!       └─ SecretStore::get(app, name) ─► seal(epk, "<app>/<from>/<name>") ─► {epk, nonce, ct, persist}
//! ```

use mmux_fleet::{
    seal::{SecretDocs, SecretGetParams, SecretGetReply},
    secretfile::{self, SecretFileError},
    SecretDecl,
};
use mmux_proto::error::RpcError;

use crate::api::{CtlError, SecretStore};

pub use mmux_fleet::secretfile::{FileSecrets, SECRETS_FILE}; // f46: the store lives in mmux_fleet (mmuxd reads it too)

impl From<SecretFileError> for CtlError {
    fn from(e: SecretFileError) -> Self {
        match e {
            SecretFileError::Io(e) => e.into(),
            e => CtlError::Other(e.to_string()),
        }
    }
}

impl SecretStore for FileSecrets {
    fn get(&self, app: &str, name: &str) -> Option<String> { FileSecrets::get(self, app, name) }

    fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError> { Ok(FileSecrets::set(self, app, name, value)?) }
}

/// `mmux.secret.get` from `requester` (the hub-verified `msg.from`):
/// [`secretfile::handle_secret_get`] over `store` (f46 moved the body to
/// mmux_fleet so the control node's daemon answers with the same code).
/// Refusals are `PermissionDenied` with reason `grant_missing` / `denied`; an
/// authorized secret with no value stored is `NotFound`. Nothing here logs a value.
pub fn handle_secret_get(store: &dyn SecretStore, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, p: &SecretGetParams) -> Result<SecretGetReply, RpcError> {
    secretfile::handle_secret_get(&|a, n| store.get(a, n), docs, decls, requester, p)
}

/// [`handle_secret_get`] on a bus request's JSON `data` (the shape a
/// `mmux.secret.get` handler on the control node's bus receives).
pub fn serve_secret_get(store: &dyn SecretStore, docs: &SecretDocs<'_>, decls: &[SecretDecl], requester: &str, data: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
    secretfile::serve_secret_get(&|a, n| store.get(a, n), docs, decls, requester, data)
}

#[cfg(test)]
mod tests {
    use mmux_fleet::{
        seal::{open, EphemeralOpenKey},
        AppPlacement, Consent, FleetPolicy, Grant, Machine, Placement, RolePlacement, Roster,
    };
    use mmux_proto::{error::ErrorCode, fleet::reason_of};
    use std::os::unix::fs::PermissionsExt;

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
