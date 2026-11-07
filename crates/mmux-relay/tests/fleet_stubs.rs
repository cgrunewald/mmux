//! f01b relay seams (harness/apps/CONTRACTS.md §6.2): a relay holding a
//! hand-built placement routes `to: role:<app>/<role>` to the placed node.
//!
//! ```text
//!  alpha mmuxd ── bus.publish{to: role:demo/server} ──► Relay("mac") ── resolve_target(placement) ──► beta
//!  alpha + beta both serve demo.* (a hook.toml answering with its own node name)
//! ```

mod common;

use std::sync::Arc;

use common::{wait_for, Net, T};
use mmux_fleet::{AppPlacement, Machine, Placement, RolePlacement, Roster};
use mmux_proto::{
    error::ErrorCode,
    fleet::{reason, reason_of},
    methods::m,
    relay::{bundle_sha256, BundleFile, BundleKind, BusKind, BusPublishParams, HookInstallParams},
    Value,
};
use mmux_relay::{FleetDocs, LinkKind, Nodes, Relay, RelayEvent};

/// A hook on `node` serving `demo.*` that replies `{"node": "<node>"}`.
async fn serve_demo(net: &Net, node: &str) {
    let toml = "name = \"demo\"\nserve = [\"demo.*\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n";
    let script = format!("cat >/dev/null\necho '{{\"node\":\"{node}\"}}'\n");
    let files = vec![
        BundleFile { path: "hook.toml".into(), mode: 0o644, bytes: toml.as_bytes().to_vec() },
        BundleFile { path: "run.sh".into(), mode: 0o755, bytes: script.into_bytes() },
    ];
    let p = HookInstallParams { name: "demo".into(), kind: BundleKind::Hook, sha256: bundle_sha256(&files), files };
    net.node(node).client().await.ok::<m::HookInstall>(&p).await;
}

fn placement(app: &str, role: &str, nodes: &[&str]) -> FleetDocs {
    let mut p = Placement::default();
    p.apps.insert(app.into(), AppPlacement { roles: [(role.to_owned(), RolePlacement { nodes: nodes.iter().map(|n| n.to_string()).collect(), ..Default::default() })].into(), ..Default::default() });
    // a roster whose first machine (alpha) is not the placed one: resolution must use the placement
    let roster = Roster { machines: ["alpha", "beta"].iter().map(|n| (n.to_string(), Machine::default())).collect(), ..Default::default() };
    FleetDocs { roster: Some((1, roster)), placement: Some((1, p)), ..Default::default() }
}

fn request(to: &str) -> BusPublishParams { BusPublishParams { topic: "demo.hi".into(), kind: BusKind::Request, to: Some(to.into()), data: Value::from(1), timeout_ms: 10_000, ..Default::default() } }

fn node_of(reply: &Option<Value>) -> String {
    let Some(Value::Map(kv)) = reply else { panic!("reply {reply:?}") };
    kv.iter().find(|(k, _)| k.as_str() == Some("node")).and_then(|(_, v)| v.as_str()).unwrap_or_default().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_request_goes_to_the_placed_node() {
    let net = Net::start(&["alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    assert_eq!(nodes.link_kind("alpha"), LinkKind::RelayMac, "StaticNodes: every node is relay-mac");
    let relay = Relay::start(nodes, mmux_relay::policy::parse("allow = [\"* -> * topic:demo.**\"]").unwrap(), "mac");
    net.wait_attached().await;
    serve_demo(&net, "alpha").await;
    serve_demo(&net, "beta").await;
    let mut alpha = net.node("alpha").client().await;

    // no fleet docs yet: a role target has no instance
    let e = alpha.call::<m::BusPublish>(&request("role:demo/server")).await.unwrap().unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::NotFound, Some(reason::NO_INSTANCE)), "{e:?}");

    // a plain node target still works as before
    let r = alpha.ok::<m::BusPublish>(&request("alpha")).await;
    assert_eq!(node_of(&r.reply), "alpha");

    relay.set_fleet(placement("demo", "server", &["beta"]));
    assert_eq!(relay.fleet().placement.map(|p| p.0), Some(1));
    let mut feed = relay.events();
    let r = alpha.ok::<m::BusPublish>(&request("role:demo/server")).await;
    assert_eq!(node_of(&r.reply), "beta", "role:demo/server must reach the placed node");
    let routed_to = tokio::time::timeout(T, async {
        loop {
            if let Ok(RelayEvent::Routed { id, to, ok: true, .. }) = feed.recv().await {
                if id == r.id {
                    return to;
                }
            }
        }
    })
    .await
    .expect("routed event");
    assert_eq!(routed_to, "beta");

    // unknown role of a placed app: no instance
    let e = alpha.call::<m::BusPublish>(&request("role:demo/nope")).await.unwrap().unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::NO_INSTANCE), "{e:?}");

    // the placement moves: the next request follows it
    relay.set_fleet(placement("demo", "server", &["alpha"]));
    let r = alpha.ok::<m::BusPublish>(&request("role:demo/server")).await;
    assert_eq!(node_of(&r.reply), "alpha");
    assert!(wait_for(T, || relay.state().nodes.iter().all(|n| n.attached)).await);
}
