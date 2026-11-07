//! Headless fleet key (CONTRACTS §0 planner 7; bead f27): `<dir>/fleet.key`,
//! pkcs8, `0600`, created on first use.

use std::path::PathBuf;

use mmux_fleet::FleetKey;

use crate::api::{CtlError, KeyProvider};

/// File name of the fleet key.
pub const FLEET_KEY_FILE: &str = "fleet.key";

pub struct FileKeyProvider {
    pub dir: PathBuf,
}

impl FileKeyProvider {
    pub fn new(dir: PathBuf) -> Self { Self { dir } }
}

impl KeyProvider for FileKeyProvider {
    fn fleet_key(&self) -> Result<FleetKey, CtlError> {
        // stub: f27 (FleetKey::load_or_create, itself f04)
        Err(CtlError::NotImplemented("f27"))
    }
}
