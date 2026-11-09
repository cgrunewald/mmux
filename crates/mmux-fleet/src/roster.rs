//! Roster queries and controller-side edits (CONTRACTS §9.2; bead f04).

use std::collections::BTreeSet;

use crate::{
    keys::PublicKey,
    types::{Machine, Roster},
};

impl Roster {
    pub fn machine(&self, name: &str) -> Option<&Machine> { self.machines.get(name) }

    /// The machine's signing key; `None` when not enrolled.
    pub fn key_of(&self, name: &str) -> Option<PublicKey> {
        self.machines.get(name).filter(|m| !m.sign_pub.is_empty()).map(|m| PublicKey(m.sign_pub.clone()))
    }

    /// The fleet public key this roster names.
    pub fn fleet_key(&self) -> PublicKey { PublicKey(self.fleet.clone()) }

    /// Control nodes (`mac` resolves to these).
    pub fn controls(&self) -> Vec<String> { self.machines.iter().filter(|(_, m)| m.control).map(|(n, _)| n.clone()).collect() }

    /// Hub nodes.
    pub fn hubs(&self) -> Vec<String> { self.machines.iter().filter(|(_, m)| m.hub).map(|(n, _)| n.clone()).collect() }

    /// A copy with `name` added or replaced.
    pub fn with_machine(&self, name: &str, m: Machine) -> Roster {
        let mut r = self.clone();
        r.machines.insert(name.to_owned(), m);
        r
    }

    /// A copy without `name`.
    pub fn without_machine(&self, name: &str) -> Roster {
        let mut r = self.clone();
        r.machines.remove(name);
        r
    }

    /// A copy with `name`'s labels replaced (unknown name → unchanged).
    /// Callers validate label text (the controller takes it from config.toml /
    /// `mmux fleet label`); the roster stores what it is given.
    pub fn set_labels(&self, name: &str, labels: BTreeSet<String>) -> Roster {
        let mut r = self.clone();
        if let Some(m) = r.machines.get_mut(name) {
            m.labels = labels;
        }
        r
    }
}
