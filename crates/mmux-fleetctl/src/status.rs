//! Fleet-wide app status, logs and a live feed (CONTRACTS §7.3, §9.9, §12.1;
//! bead f29).

use mmux_proto::fleet::{AppLogsResult, InstanceStatus};
use tokio::sync::broadcast;

use crate::api::{Controller, CtlError, FleetStatus, Result};

/// One change in the live feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEvent {
    Instance { node: String, status: InstanceStatus },
    NodeReachable { node: String, reachable: bool },
    /// Full re-sync (after a reconnect).
    Snapshot(FleetStatus),
}

/// f29's controller state (the feed).
#[derive(Debug)]
pub struct StatusState {
    pub(crate) feed: broadcast::Sender<StatusEvent>,
}

impl Default for StatusState {
    fn default() -> Self { Self { feed: broadcast::channel(256).0 } }
}

impl Controller {
    /// `app.status` on every reachable node (3 s each); unreachable → `unknown`.
    pub async fn status(&self) -> Result<FleetStatus> {
        // stub: f29
        Err(CtlError::NotImplemented("f29"))
    }

    /// One instance's log lines after `since_seq`.
    pub async fn logs(&self, app: &str, role: &str, node: &str, since_seq: u64, max_bytes: u64) -> Result<AppLogsResult> {
        // stub: f29
        let _ = (app, role, node, since_seq, max_bytes);
        Err(CtlError::NotImplemented("f29"))
    }

    /// `app.instance` events of every connected node, coalesced ≤ 4/s per app.
    pub fn watch(&self) -> broadcast::Receiver<StatusEvent> {
        // stub: f29 (nothing feeds it yet)
        self.status.feed.subscribe()
    }
}

/// One line per instance: `beads-fleet/worker@forge  running  2h  restarts 0  v 3f2a91c0`.
pub fn format_status(s: &FleetStatus) -> String {
    // stub: f29
    let _ = s;
    String::new()
}
