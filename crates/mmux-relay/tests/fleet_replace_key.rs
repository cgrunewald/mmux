//! GH #6 (bead g08): the controller replaced its own fleet key (`mmux fleet enroll
//! --replace-key`). `Relay::reset_fleet` is the only way the relay drops the docs it
//! holds for the old key; `set_fleet` keeps refusing another fleet's docs and older
//! versions, before and after a reset.
//!
//! ```text
//!  set_fleet(A, roster v3)  ─► held: A v3
//!  set_fleet(B, roster v1)  ─► refused (another fleet)          held: A v3
//!  set_fleet(A, roster v1)  ─► stale (older version)            held: A v3
//!  reset_fleet(B, roster v1) ─► held: B v1 (A's docs dropped)
//!  set_fleet(A, roster v9)  ─► refused                           held: B v1
//!  set_fleet(B, roster v2)  ─► held: B v2
//!  reset_fleet(no key)      ─► ignored
//! ```

use std::sync::Arc;

use mmux_fleet::{FleetKey, Machine, Roster};
use mmux_relay::{fleet::FleetVersions, FleetDocs, Nodes, Relay, StaticNodes};

fn key() -> String { FleetKey::generate().unwrap().public().as_b64().to_owned() }

fn docs(fleet_pub: &str, roster_v: u64, machine: &str) -> FleetDocs {
    let roster = Roster { machines: [(machine.to_owned(), Machine::default())].into(), ..Default::default() };
    FleetDocs { fleet_pub: fleet_pub.to_owned(), roster: Some((roster_v, roster)), ..Default::default() }
}

fn held(relay: &Relay) -> (String, u64, Vec<String>) {
    let d = relay.fleet();
    let machines = d.roster.as_ref().map(|r| r.1.machines.keys().cloned().collect()).unwrap_or_default();
    (d.fleet_pub, relay.fleet_versions().roster, machines)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_reset_fleet_replaces_the_held_fleet_key() {
    let nodes: Arc<dyn Nodes> = Arc::new(StaticNodes::new());
    let relay = Relay::start(nodes, Default::default(), "mac");
    let (a, b) = (key(), key());
    assert_ne!(a, b);

    relay.set_fleet(docs(&a, 3, "old"));
    assert_eq!(held(&relay), (a.clone(), 3, vec!["old".into()]));

    // without a reset: a doc for another fleet key is refused, the old docs stay
    relay.set_fleet(docs(&b, 1, "new"));
    assert_eq!(held(&relay), (a.clone(), 3, vec!["old".into()]), "set_fleet took another fleet's docs");
    // and an older version of the same fleet is still ignored
    relay.set_fleet(docs(&a, 1, "older"));
    assert_eq!(held(&relay), (a.clone(), 3, vec!["old".into()]));

    // the controller replaced its key: the new fleet's docs are accepted, even at a lower version
    relay.reset_fleet(docs(&b, 1, "new"));
    assert_eq!(held(&relay), (b.clone(), 1, vec!["new".into()]));
    assert_eq!(relay.fleet_versions(), FleetVersions { roster: 1, ..Default::default() }, "nothing of the old fleet is kept");

    // after the reset the checks hold again, for the new key
    relay.set_fleet(docs(&a, 9, "old"));
    assert_eq!(held(&relay), (b.clone(), 1, vec!["new".into()]), "the old fleet's docs came back");
    relay.set_fleet(docs(&b, 2, "new2"));
    assert_eq!(held(&relay), (b.clone(), 2, vec!["new2".into()]));

    // a reset without a fleet key changes nothing
    relay.reset_fleet(FleetDocs::default());
    assert_eq!(held(&relay), (b, 2, vec!["new2".into()]));
}
