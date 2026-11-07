//! f01: the controller API compiles and constructs; every method body is a
//! stub answering `NotImplemented` (f26–f29 fill them). Hand-written fakes.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use mmux_fleet::{FleetKey, Grant};
use mmux_fleetctl::{
    api::Result, status::format_status, Approval, Controller, CtlError, CtlEvent, FileKeyProvider, FileSecrets, FleetLink, FleetStatus, InstallPlan, KeyProvider, SecretStore, Staged,
};
use mmux_proto::{
    fleet::{exit, fleet_error, reason},
    ErrorCode,
};

/// Records calls; every node is reachable.
#[derive(Default)]
struct FakeLink {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl FleetLink for FakeLink {
    async fn call(&self, node: &str, method: &str, _params: serde_json::Value) -> Result<serde_json::Value> {
        self.calls.lock().unwrap().push(format!("{node} {method}"));
        Ok(serde_json::Value::Null)
    }
    fn reachable(&self) -> BTreeSet<String> { ["atlas".to_owned(), "forge".to_owned()].into() }
}

struct NoKey;
impl KeyProvider for NoKey {
    fn fleet_key(&self) -> Result<FleetKey> { Err(CtlError::Other("no key".into())) }
}

#[derive(Default)]
struct MemSecrets(Mutex<Vec<(String, String, String)>>);
impl SecretStore for MemSecrets {
    fn get(&self, app: &str, name: &str) -> Option<String> { self.0.lock().unwrap().iter().find(|(a, n, _)| a == app && n == name).map(|(_, _, v)| v.clone()) }
    fn set(&self, app: &str, name: &str, value: &str) -> Result<()> {
        self.0.lock().unwrap().push((app.into(), name.into(), value.into()));
        Ok(())
    }
}

fn ni<T: std::fmt::Debug>(r: Result<T>, bead: &str) {
    match r {
        Err(CtlError::NotImplemented(b)) => assert_eq!(b, bead),
        other => panic!("want NotImplemented({bead}), got {other:?}"),
    }
}

#[tokio::test]
async fn controller_constructs_and_stubs_answer() {
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let state = tmp.path().join("ctl");
    let link = Arc::new(FakeLink::default());
    let ctl = Controller::new(link.clone(), Arc::new(NoKey), Arc::new(MemSecrets::default()), &state).unwrap();
    assert!(state.is_dir());
    assert_eq!(ctl.state_dir(), state);
    assert_eq!(ctl.link().reachable().len(), 2);
    ctl.secrets().set("beads-fleet", "DB_TOKEN", "s3cret").unwrap();
    assert_eq!(ctl.secrets().get("beads-fleet", "DB_TOKEN").as_deref(), Some("s3cret"));
    assert!(ctl.keys().fleet_key().is_err());

    // f27
    ni(ctl.enroll("atlas").await, "f27");
    ni(ctl.push_docs().await, "f27");
    ni(ctl.tick(0).await, "f27");
    ni(ctl.set_labels("atlas", BTreeSet::new()).await, "f27");
    ni(ctl.set_network("").await, "f27");
    // f28
    ni(ctl.stage("./apps/beads-fleet").await, "f28");
    let plan = InstallPlan { staged: Staged::default(), ..Default::default() };
    ni(ctl.plan(&plan.staged).await, "f28");
    ni(ctl.apply(&plan, Approval { approved: true, deselected: vec![("forge".into(), Grant::PaneSpawn)] }).await, "f28");
    ni(ctl.remove("beads-fleet").await, "f28");
    ni(ctl.rollback("beads-fleet", "3f2a91c0").await, "f28");
    ni(ctl.rollout("beads-fleet", &["forge".into()]).await, "f28");
    ni(mmux_fleetctl::push::push_bundle(link.as_ref(), "atlas", &plan.staged).await, "f28");
    assert_eq!(mmux_fleetctl::stage::tree_sha(&[]), "");
    // f29
    ni(ctl.status().await, "f29");
    ni(ctl.logs("beads-fleet", "worker", "forge", 0, 4096).await, "f29");
    let _feed = ctl.watch();
    assert_eq!(format_status(&FleetStatus::default()), "");
    assert!(link.calls.lock().unwrap().is_empty(), "stubs call nothing");
}

#[test]
fn file_stores_and_links_construct() {
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let keys = FileKeyProvider::new(tmp.path().to_owned());
    assert!(matches!(keys.fleet_key(), Err(CtlError::NotImplemented("f27"))));
    let secrets = FileSecrets::new(tmp.path().to_owned());
    assert_eq!(secrets.get("a", "b"), None);
    assert!(matches!(secrets.set("a", "b", "c"), Err(CtlError::NotImplemented("f26"))));
    let direct = mmux_fleetctl::DirectLink::new();
    assert!(direct.reachable().is_empty());
    let multi = mmux_fleetctl::MultiLink { direct: Arc::new(direct), bus: Arc::new(mmux_fleetctl::BusLink::new(tmp.path().join("mmuxd.sock"))) };
    assert!(multi.reachable().is_empty());
}

#[test]
fn errors_map_to_reasons_and_exit_codes() {
    assert_eq!(CtlError::ConsentRequired.exit_code(), exit::CONSENT_DECLINED);
    assert_eq!(CtlError::ConsentRequired.reason().as_deref(), Some(reason::CONSENT_REQUIRED));
    let denied = CtlError::Rpc { node: "atlas".into(), error: fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, "no pane.spawn") };
    assert_eq!((denied.exit_code(), denied.reason().as_deref()), (exit::DENIED, Some(reason::GRANT_MISSING)));
    let sha = CtlError::Rpc { node: "atlas".into(), error: fleet_error(ErrorCode::InvalidParams, reason::BUNDLE_SHA, "chunk mismatch") };
    assert_eq!(sha.exit_code(), exit::VERIFY);
    assert_eq!(CtlError::Unreachable("forge".into()).exit_code(), exit::RELAY_DOWN);
    let none = CtlError::Rpc { node: "atlas".into(), error: fleet_error(ErrorCode::NotFound, reason::NO_INSTANCE, "x") };
    assert_eq!(none.exit_code(), exit::NO_INSTANCE);
    let ev = CtlEvent::WaitingForHubs { app: "beads-fleet".into(), role: "server".into(), version: 5, missing: vec!["beads-hub".into()] };
    let json = serde_json::to_value(&ev).unwrap();
    assert_eq!(json["event"], "waiting_for_hubs");
    assert_eq!(serde_json::from_value::<CtlEvent>(json).unwrap(), ev);
}
