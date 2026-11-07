//! Consent plans and grants (CONTRACTS §9.4; bead f07).

use std::collections::BTreeSet;

use crate::types::{AppManifest, AppPlacement, Consent, ConsentPlan, Grant, Roster};

/// Per machine: roles, grants, talk lines, drivers, secrets; diff vs `previous`.
pub fn plan(m: &AppManifest, placement: &AppPlacement, roster: &Roster, previous: Option<&Consent>) -> ConsentPlan {
    // stub: f07
    let _ = (placement, roster, previous);
    ConsentPlan { app: m.name.clone(), version: m.version.clone(), ..Default::default() }
}

/// The user approved `plan`, minus `deselected` `(node, grant)` pairs.
pub fn approve(plan: &ConsentPlan, deselected: &[(String, Grant)]) -> Consent {
    // stub: f07
    let _ = deselected;
    Consent { app: plan.app.clone(), version: plan.version.clone(), ..Default::default() }
}

/// Grants in force for `node` (granted minus revoked). Real.
pub fn grants_for(consent: &Consent, node: &str) -> BTreeSet<Grant> {
    consent.grants.get(node).map(|g| g.iter().filter(|g| !consent.revoked.contains(&(node.to_owned(), (*g).clone()))).cloned().collect()).unwrap_or_default()
}

/// A copy with `grant` revoked on `node`.
pub fn revoke(consent: &Consent, node: &str, grant: Grant) -> Consent {
    // stub: f07
    let _ = (node, grant);
    consent.clone()
}
