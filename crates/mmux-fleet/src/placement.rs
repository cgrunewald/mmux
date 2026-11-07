//! Placement solver, role resolution and the failover rule (CONTRACTS §6.2,
//! §9.5, §9.6; bead f06). Pure: `now_ms` args, no clock reads.
//!
//! [`resolve`] is real in f01 (the skeleton routes `role:` targets with it).

use std::collections::{BTreeMap, BTreeSet};

use mmux_proto::fleet::reason;

use crate::types::{AppManifest, Facts, Failover, Need, Placement, RolePlacement, Roster, Topology};

/// Default `failover_after` (CONTRACTS §9.6).
pub const DEFAULT_FAILOVER_AFTER_MS: u64 = 120_000;

/// Everything the solver reads.
#[derive(Debug, Clone, Copy)]
pub struct SolveInput<'a> {
    /// app → (manifest, bundle tree sha).
    pub manifests: &'a BTreeMap<String, (AppManifest, String)>,
    pub roster: &'a Roster,
    /// node → facts (`fleet.facts`).
    pub facts: &'a BTreeMap<String, Facts>,
    pub topology: &'a Topology,
    pub current: Option<&'a Placement>,
    /// Nodes the controller reaches now.
    pub reachable: &'a BTreeSet<String>,
    /// node → unreachable since (ms).
    pub down_since: &'a BTreeMap<String, u64>,
    pub now_ms: u64,
}

/// Why a role could not be placed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaceError {
    pub app: String,
    pub role: String,
    /// `no_candidate` | `count_unmet`.
    pub reason: String,
    pub detail: String,
}

/// Place every app; a partially placeable app is an error (never half-install).
pub fn solve(input: &SolveInput<'_>) -> Result<Placement, Vec<PlaceError>> {
    // stub: f06
    let _ = input;
    Err(vec![PlaceError { reason: "not_implemented".into(), detail: "placement solver: f06".into(), ..Default::default() }])
}

/// Nodes for `role:<app>/<role>`: placement order, with `from` first if it
/// hosts one. Uncommitted (fenced) roles and unknown roles → empty. Real.
pub fn resolve(placement: &Placement, app: &str, role: &str, from: &str) -> Vec<String> {
    let Some(rp) = placement.apps.get(app).and_then(|a| a.roles.get(role)) else { return Vec::new() };
    if !rp.committed {
        return Vec::new();
    }
    let mut nodes = rp.nodes.clone();
    if let Some(i) = nodes.iter().position(|n| n == from) {
        let me = nodes.remove(i);
        nodes.insert(0, me);
    }
    nodes
}

/// Like [`resolve`] but says why it is empty: `no_instance` | `placement_frozen`.
pub fn resolve_checked(placement: &Placement, app: &str, role: &str, from: &str) -> Result<Vec<String>, &'static str> {
    // stub: f06
    let nodes = resolve(placement, app, role, from);
    if nodes.is_empty() {
        Err(reason::NO_INSTANCE)
    } else {
        Ok(nodes)
    }
}

/// Current holder of a `failover = "app"` role: highest announced epoch from a
/// placed node, ties → lower node name.
pub fn holder(placement: &Placement, app: &str, role: &str, announcements: &[(String, u64)]) -> Option<String> {
    // stub: f06
    let _ = (placement, app, role, announcements);
    None
}

/// Is a control failover due for this role (only `failover = "control"`)?
pub fn failover_due(rp: &RolePlacement, holder_down_since: Option<u64>, now_ms: u64, failover_after_ms: u64, failover: Failover) -> bool {
    // stub: f06
    let _ = (rp, holder_down_since, now_ms, failover_after_ms, failover);
    false
}

/// v+1: move the role to `new_holder`, `committed = false`, `epoch + 1` (the fence).
pub fn fence(placement: &Placement, app: &str, role: &str, new_holder: &str) -> Placement {
    // stub: f06
    let _ = (app, role, new_holder);
    placement.clone()
}

/// v+2: `committed = true`.
pub fn commit(placement: &Placement, app: &str, role: &str) -> Placement {
    // stub: f06
    let _ = (app, role);
    placement.clone()
}

/// Can a link kind carry a need? Every built-in link supports every need in
/// v1; the hook for drivers that can't stream. Real.
pub fn need_supported(need: Need, link: &str) -> bool {
    let _ = (need, link);
    true
}
