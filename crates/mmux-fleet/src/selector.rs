//! Placement selectors (CONTRACTS §9.5.2; bead f06).

use std::collections::BTreeSet;

use crate::types::{Facts, Selector};

/// Known selector prefixes (`label:`, `os:`, …, `gpu`, `mem>=`).
pub const PREFIXES: &[&str] = &["label:", "os:", "arch:", "fabric:", "node:", "role:", "gpu", "power:", "mem>="];

/// What a selector is matched against.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidate {
    pub node: String,
    pub labels: BTreeSet<String>,
    pub facts: Facts,
    pub fabrics: BTreeSet<String>,
    /// Roles of this app already placed on the node.
    pub roles_here: BTreeSet<String>,
}

impl Selector {
    /// `label:x`, `os:`, `arch:`, `fabric:`, `node:`, `role:<r>`, `gpu`,
    /// `power:ac`, `mem>=<GiB>`, `!` prefix. Unknown → error.
    pub fn parse(s: &str) -> Result<Selector, String> {
        // stub: f06
        Err(format!("selector `{s}`: parser not implemented (f06)"))
    }

    pub fn matches(&self, c: &Candidate) -> bool { matches(self, c) }
}

/// Does `c` satisfy `sel`?
pub fn matches(sel: &Selector, c: &Candidate) -> bool {
    // stub: f06
    let _ = (sel, c);
    false
}
