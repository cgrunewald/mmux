//! Enrollment, signing and pushing docs, hub acks, the failover loop
//! (CONTRACTS §9.1, §9.2, §9.6, §9.8; bead f27).

use std::{collections::BTreeSet, path::Path};

use mmux_proto::fleet::MachineIdentity;

use crate::api::{Controller, CtlError, CtlEvent, PushReport, Result};

/// f27's controller state (latest signed docs, labels, fence progress).
#[derive(Debug, Default)]
pub struct DocsState {
    // stub: f27
}

impl DocsState {
    /// Resume from `<state_dir>/docs/`.
    pub fn load(state_dir: &Path) -> Result<DocsState> {
        // stub: f27
        let _ = state_dir;
        Ok(DocsState::default())
    }
}

impl Controller {
    /// §9.2: `fleet.enroll` on `node`, add it to the roster, sign, push.
    pub async fn enroll(&self, node: &str) -> Result<MachineIdentity> {
        // stub: f27
        let _ = (node, &self.docs);
        Err(CtlError::NotImplemented("f27"))
    }

    /// Push the newest docs to every reachable node and every hub.
    pub async fn push_docs(&self) -> Result<PushReport> {
        // stub: f27
        Err(CtlError::NotImplemented("f27"))
    }

    /// Reachability, retries, failover (fence → all hubs ack → commit).
    pub async fn tick(&self, now_ms: u64) -> Result<Vec<CtlEvent>> {
        // stub: f27
        let _ = now_ms;
        Err(CtlError::NotImplemented("f27"))
    }

    /// Replace a machine's labels (new roster version).
    pub async fn set_labels(&self, node: &str, labels: BTreeSet<String>) -> Result<()> {
        // stub: f27
        let _ = (node, labels);
        Err(CtlError::NotImplemented("f27"))
    }

    /// Parse network.toml (any `Diag` → refused, nothing pushed), sign, push.
    pub async fn set_network(&self, text: &str) -> Result<()> {
        // stub: f27
        let _ = text;
        Err(CtlError::NotImplemented("f27"))
    }
}
