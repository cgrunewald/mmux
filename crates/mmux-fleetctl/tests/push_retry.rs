//! f58: an explicit doc push is delivered or reported, never lost quietly. A target that
//! fails for a passing reason (dropped link, timeout, no route) or acks older versions is pushed
//! again with backoff for up to `PUSH_RETRY`; one still behind then carries an error in the
//! report. A node that refuses the docs (fleet_mismatch …) is not asked again.
//!
//! ```text
//!  push_docs ─► atlas   drop, drop, ok          ─► delivered (3 pushes)
//!            ─► forge   never answers           ─► error "forge is unreachable" after ≤ PUSH_RETRY
//!            ─► lagger  answers, keeps old docs ─► error "did not take every doc"
//!            ─► mismatch refuses (fleet_mismatch)─► error, 1 push
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_fleet::MachineKey;
use mmux_fleetctl::{api::Result, docs::PUSH_RETRY, Controller, CtlError, FileKeyProvider, FileSecrets, FleetLink};
use mmux_proto::fleet::{DocPushOutcome, FleetPushParams, FleetPushResult, MachineIdentity};

const NODES: [&str; 4] = ["atlas", "forge", "lagger", "mismatch"];

/// Enrolls everyone; then pushes go by `script` once `armed`.
#[derive(Default)]
struct ScriptLink {
    armed: Mutex<bool>,
    pushes: Mutex<BTreeMap<String, u32>>,
}

#[async_trait]
impl FleetLink for ScriptLink {
    async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        match method {
            "fleet.enroll" => {
                let key = MachineKey::generate().unwrap();
                Ok(serde_json::to_value(MachineIdentity { node: node.into(), sign_pub: key.public().as_b64().into(), fingerprint: "sha256:t".into(), version: "t".into(), ..Default::default() }).unwrap())
            }
            "fleet.push" => {
                let sent: FleetPushParams = serde_json::from_value(params).unwrap();
                let n = {
                    let mut p = self.pushes.lock().unwrap();
                    let c = p.entry(node.to_owned()).or_default();
                    *c += 1;
                    *c
                };
                let held = |lag: u64, error: Option<&str>| {
                    let docs = sent.docs.iter().map(|d| DocPushOutcome { kind: d.kind.clone(), version: d.version.saturating_sub(lag), changed: lag == 0, error: error.map(str::to_owned) }).collect();
                    Ok(serde_json::to_value(FleetPushResult { docs }).unwrap())
                };
                if !*self.armed.lock().unwrap() {
                    return held(0, None);
                }
                match node {
                    "atlas" if n <= 2 => Err(CtlError::Unreachable(node.into())),
                    "forge" => Err(CtlError::Unreachable(node.into())),
                    "lagger" => held(1, None),
                    "mismatch" => held(0, Some("fleet_mismatch")),
                    _ => held(0, None),
                }
            }
            _ => Err(CtlError::Other(format!("{method}: not in this test"))),
        }
    }
    fn reachable(&self) -> BTreeSet<String> { NODES.iter().map(|n| (*n).to_owned()).collect() }
}

#[tokio::test]
async fn a_push_is_repeated_until_every_held_version_is_acked_or_reported() {
    let tmp = tempfile::Builder::new().prefix("mpr").tempdir_in("/tmp").unwrap();
    let link = Arc::new(ScriptLink::default());
    let keys = tmp.path().join("keys");
    let ctl = Controller::new(link.clone(), Arc::new(FileKeyProvider::new(keys.clone())), Arc::new(FileSecrets::new(keys)), &tmp.path().join("ctl")).unwrap();
    for n in NODES {
        ctl.enroll(n).await.unwrap();
    }
    *link.armed.lock().unwrap() = true;
    link.pushes.lock().unwrap().clear();

    let t0 = Instant::now();
    let report = ctl.push_docs().await.unwrap();
    let took = t0.elapsed();
    let pushes = link.pushes.lock().unwrap().clone();
    let err = |n: &str| report.nodes.get(n).and_then(|np| np.error.clone());

    // dropped twice, then delivered: no error, every held version acked
    assert_eq!(err("atlas"), None, "{report:?}");
    assert_eq!(pushes["atlas"], 3);
    let held = ctl.doc_versions();
    for (k, v) in &held {
        assert_eq!(report.nodes["atlas"].versions.get(k.as_str()), Some(v), "atlas holds {k:?} v{v}");
    }
    // never answers: retried, then reported, within the bound
    assert!(err("forge").is_some_and(|e| e.contains("unreachable")), "{:?}", err("forge"));
    assert!(pushes["forge"] >= 3, "forge pushed {} times", pushes["forge"]);
    // answered but kept older docs: retried, then an error naming what it holds
    let lag = err("lagger").unwrap_or_default();
    assert!(lag.contains("did not take every doc") && lag.contains("holds v"), "{lag}");
    assert!(pushes["lagger"] >= 3);
    // refused for good: asked once
    assert!(err("mismatch").is_some_and(|e| e.contains("fleet_mismatch")));
    assert_eq!(pushes["mismatch"], 1);
    assert!(took >= Duration::from_millis(700) && took <= PUSH_RETRY + Duration::from_secs(2), "took {took:?}");
}
