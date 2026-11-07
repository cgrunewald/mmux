//! Headless secret store and the controller's `mmux.secret.get` handler
//! (CONTRACTS §8.3; bead f26).

use std::path::PathBuf;

use mmux_fleet::{seal::Sealed, Placement, Roster};

use crate::api::{CtlError, SecretStore};

/// `0600` JSON under `dir`.
pub struct FileSecrets {
    pub dir: PathBuf,
}

impl FileSecrets {
    pub fn new(dir: PathBuf) -> Self { Self { dir } }
}

impl SecretStore for FileSecrets {
    fn get(&self, app: &str, name: &str) -> Option<String> {
        // stub: f26
        let _ = (app, name, &self.dir);
        None
    }

    fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError> {
        // stub: f26
        let _ = (app, name, value);
        Err(CtlError::NotImplemented("f26"))
    }
}

/// `mmux.secret.get{app, name, epk}` from `requester`: roster, role hosting per
/// placement, consent grant, then seal with aad `"<app>/<node>/<name>"`.
pub fn handle_secret_get(store: &dyn SecretStore, roster: &Roster, placement: &Placement, requester: &str, app: &str, name: &str, epk: &str) -> Result<Sealed, CtlError> {
    // stub: f26
    let _ = (store, roster, placement, requester, app, name, epk);
    Err(CtlError::NotImplemented("f26"))
}
