//! Push (docs/relay.html "Push"): install hook / plugin bundles listed in
//! `relay.toml` `[push]` onto their node on every (re)connect, idempotently by
//! [`mmux_proto::relay::bundle_sha256`].
//!
//! ```text
//!  attach(node) ─► hook.list ─► sha differs? ─► hook.install{name, kind, sha256, files}
//!                                    └─ same ─► nothing        ─► Pushed / PushFailed
//! ```
//!
//! stub: bead 12 (12-push). Internal, driven by the router; [`read_bundle`] is public.
#![allow(dead_code)] // stub: bead 12

use std::path::{Path, PathBuf};

use mmux_core::conn::HostConn;
use mmux_proto::relay::{BundleFile, BundleKind};
use tokio::sync::broadcast;

use crate::feed::RelayEvent;

pub(crate) struct Push {
    events_tx: broadcast::Sender<RelayEvent>,
}

impl Push {
    pub(crate) fn new(events_tx: broadcast::Sender<RelayEvent>) -> Push { Push { events_tx } }

    /// Bring `node`'s installed bundles in line with `bundles` (dirs).
    pub(crate) async fn sync(&self, _node: &str, _conn: &HostConn, _bundles: &[PathBuf]) {}
}

/// Read a bundle dir: `(name, kind, files)`; name/kind from `hook.toml` or `plugin.toml`.
pub fn read_bundle(_dir: &Path) -> Result<(String, BundleKind, Vec<BundleFile>), String> {
    Err("not implemented".into()) // stub: bead 12
}
