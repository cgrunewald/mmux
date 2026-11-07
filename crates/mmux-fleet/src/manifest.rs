//! app.toml parse + validate; plugin.toml loads as a one-role app (CONTRACTS
//! §0.9; bead f03).
//!
//! f01 ships a minimal `parse` (serde into the f01 types, toml errors as
//! [`Diag`]s) so the skeleton can load manifests; validation is f03's.

use std::path::Path;

use crate::{error::Diag, types::AppManifest};

/// Max manifest size.
pub const MAX_MANIFEST: usize = 64 * 1024;
/// `app.toml`.
pub const APP_TOML: &str = "app.toml";
/// `plugin.toml`.
pub const PLUGIN_TOML: &str = "plugin.toml";

impl AppManifest {
    /// Parse and validate app.toml text.
    pub fn parse(text: &str) -> Result<AppManifest, Vec<Diag>> {
        // stub: f03 (validation, unknown keys, size limit); the serde parse below is real.
        toml::from_str(text).map_err(|e| vec![Diag::from_toml(text, &e)])
    }

    /// Read `<dir>/app.toml` and [`AppManifest::parse`] it.
    pub fn load(dir: &Path) -> Result<AppManifest, Vec<Diag>> {
        let text = std::fs::read_to_string(dir.join(APP_TOML)).map_err(|e| vec![Diag::whole(format!("{}: {e}", dir.join(APP_TOML).display()))])?;
        Self::parse(&text)
    }

    /// A plugin.toml as a one-role app: role `main`, `place = {every = true}`,
    /// `runtime = plugin` (or `wasm`).
    pub fn from_plugin(m: &mmux_plugin_host::manifest::Manifest) -> AppManifest {
        // stub: f03 (serve/on/grants/ui mapping)
        let _ = m;
        AppManifest::default()
    }

    /// Every validation rule of f03; `Ok` = valid.
    pub fn validate(&self) -> Result<(), Vec<Diag>> {
        // stub: f03
        Ok(())
    }
}

/// `<dir>/app.toml`, else `<dir>/plugin.toml` via [`AppManifest::from_plugin`].
pub fn load_any(dir: &Path) -> Result<AppManifest, Vec<Diag>> {
    // stub: f03 (plugin.toml fallback)
    AppManifest::load(dir)
}

/// App / role name: `[a-z][a-z0-9-]{0,31}`.
pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 32 && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}
