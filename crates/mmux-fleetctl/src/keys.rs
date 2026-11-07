//! Headless fleet key (CONTRACTS §0 planner 7; bead f27): `<dir>/fleet.key`,
//! pkcs8, `0600`, created on first use (dir `0700`).
//!
//! The key is the fleet's root of trust: it is never printed (`FleetKey`'s
//! `Debug` shows only the public key) and never put into an error (errors
//! name the file and its mode, never its bytes). An existing key file that
//! group or others can read is refused, never used or replaced (f04).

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

    /// `<dir>/fleet.key`.
    pub fn path(&self) -> PathBuf { self.dir.join(FLEET_KEY_FILE) }
}

impl KeyProvider for FileKeyProvider {
    fn fleet_key(&self) -> Result<FleetKey, CtlError> {
        // load_or_create: exclusive create 0600 (parent 0700), insecure mode → error
        Ok(FleetKey::load_or_create(&self.path())?)
    }
}
