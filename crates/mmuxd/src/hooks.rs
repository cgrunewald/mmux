//! Hook bundles (docs/relay.html "hook.toml"): `<data_dir>/hooks/<name>/hook.toml`
//! plus scripts, each one [`BusSink`]; `hook.install` / `hook.list` /
//! `hook.remove` (plugin bundles go to `<data_dir>/plugins/<name>/`).
//!
//! ```text
//!  bus.deliver ─► Hooks sink (on / serve) ─► spawn run[] (cwd = bundle, env MMUX_BUS_*)
//!                                             stdin = data JSON · stdout = reply
//! ```
//!
//! stub: bead 05 (05-hooks).
#![allow(dead_code)] // stub: bead 05

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    methods::Call,
    value::Value,
};

use crate::{bus::BusSink, daemon::Daemon};

pub struct Hooks {
    data_dir: PathBuf,
}

impl Hooks {
    /// Load every `<data_dir>/hooks/*/hook.toml` (bad ones are skipped).
    pub fn load(data_dir: &Path) -> Arc<Hooks> { Arc::new(Hooks { data_dir: data_dir.to_path_buf() }) }

    /// One sink per valid hook.
    pub fn sinks(&self) -> Vec<Arc<dyn BusSink>> {
        Vec::new() // stub: bead 05
    }

    /// `hook.list`, `hook.install`, `hook.remove`. After a change, refresh
    /// `daemon.bus.set_sinks("hooks", self.sinks())` (and the plugin host for plugin bundles).
    pub async fn call(&self, _daemon: &Arc<Daemon>, call: Call) -> Result<Value, RpcError> {
        Err(RpcError::new(ErrorCode::Internal, format!("{} not implemented", call.method()))) // stub: bead 05
    }

    /// Re-read the hooks dir.
    pub fn reload(&self) {
        // stub: bead 05
    }
}
