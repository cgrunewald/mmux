//! Plan (placement + consent), apply, remove, rollback, rollout (CONTRACTS
//! §9.4, §9.5, §9.7; bead f28).

use crate::api::{Approval, Controller, CtlError, InstallPlan, InstallReport, Result, Staged};

/// f28's controller state (in-flight installs).
#[derive(Debug, Default)]
pub struct InstallState {
    // stub: f28
}

impl Controller {
    /// Facts, placement and consent plan; never mutates anything.
    pub async fn plan(&self, staged: &Staged) -> Result<InstallPlan> {
        // stub: f28
        let _ = staged;
        Err(CtlError::NotImplemented("f28"))
    }

    /// Declined → `ConsentRequired`, nothing pushed; else push bundles, sign
    /// policy + placement, push docs, activate, wait for `running`.
    pub async fn apply(&self, plan: &InstallPlan, approval: Approval) -> Result<InstallReport> {
        // stub: f28
        let _ = (plan, approval);
        Err(CtlError::NotImplemented("f28"))
    }

    /// Placement without the app, bundles removed, rules dropped.
    pub async fn remove(&self, app: &str) -> Result<()> {
        // stub: f28
        let _ = app;
        Err(CtlError::NotImplemented("f28"))
    }

    /// Activate one of the last 3 trees.
    pub async fn rollback(&self, app: &str, tree: &str) -> Result<InstallReport> {
        // stub: f28
        let _ = (app, tree);
        Err(CtlError::NotImplemented("f28"))
    }

    /// Canary: the staged tree on `nodes` only (`AppPlacement.bundle_by_node`).
    pub async fn rollout(&self, app: &str, nodes: &[String]) -> Result<InstallReport> {
        // stub: f28
        let _ = (app, nodes);
        Err(CtlError::NotImplemented("f28"))
    }
}
