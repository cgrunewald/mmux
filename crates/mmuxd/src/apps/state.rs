//! App state glue (CONTRACTS §8.1, §8.2; bead f19): the app socket's `kv.*` /
//! `queue.*` methods and the `mmux.kv.*` / `mmux.queue.<q>.*` request topics,
//! over one `mmux_appstate::AppStore` per app (`<state_dir>/apps/<app>/state.redb`).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use mmux_appstate::AppStore;
use mmux_proto::error::{ErrorCode, RpcError};
use serde_json::Value as Json;

use super::appsock::AppIdent;

/// Every app's store on this machine, opened on first use.
pub struct AppStates {
    /// `<state_dir>/apps`.
    dir: PathBuf,
    open: Mutex<BTreeMap<String, Arc<AppStore>>>,
}

impl AppStates {
    pub fn new(apps_state_dir: &Path) -> AppStates { AppStates { dir: apps_state_dir.to_owned(), open: Mutex::new(BTreeMap::new()) } }

    /// `<state_dir>/apps/<app>`.
    pub fn app_dir(&self, app: &str) -> PathBuf { self.dir.join(app) }

    /// The app's store (opened and kept on first use).
    pub fn store(&self, app: &str) -> Result<Arc<AppStore>, RpcError> {
        // one owner per redb file: open under the lock so two callers never race
        let mut open = self.open.lock().unwrap();
        if let Some(s) = open.get(app) {
            return Ok(s.clone());
        }
        let s = Arc::new(AppStore::open(&self.app_dir(app)).map_err(|e| RpcError::new(ErrorCode::Internal, format!("app state for {app}: {e}")))?);
        open.insert(app.to_owned(), s.clone());
        Ok(s)
    }

    /// An app socket `kv.*` / `queue.*` call from `ident`.
    pub async fn call(&self, ident: &AppIdent, method: &str, params: Json) -> Result<Json, RpcError> {
        // stub: f19
        let _ = (ident, params);
        Err(RpcError::new(ErrorCode::UnknownMethod, format!("{method} is not implemented yet (f19)")))
    }
}
