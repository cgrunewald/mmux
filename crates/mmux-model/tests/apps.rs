//! f33: AppsModel through the reducer (harness/apps/CONTRACTS.md §12.1, §12.3, §7.3.6): status and
//! instance folding, host loss, app health, the Apps tab view and its element ids, status items,
//! palette commands, pane badges (store clock expiry), notification coalescing, and the consent
//! sheet. Fixture data: crates/mmux-ffi/fixtures/apps.json.
use mmux_model::apps::*;
use mmux_model::layout::PaneRef;
use mmux_model::store::*;
use mmux_model::view::InspectorContentView;
use mmux_proto::fleet::{AppLogsResult, InstanceState, InstanceStatus, LogLine, LogStream};
use mmux_proto::ids::{HostId, PaneId};
use serde_json::{json, Value};

const MBP: HostId = HostId::from_u128(0x01);
const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);
const PROD: HostId = HostId::from_u128(0x0B);

/// App clock at start (ms).
const T0: u64 = 5_000_000;
/// Wall clock (epoch ms) at T0: 2 h after fleet-health's probe on forge failed.
const WALL0: u64 = 1_767_232_800_000 + 2 * 3_600_000;

fn fixture() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-ffi/fixtures/apps.json");
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// The fixture's apps as an `AppsSnapshot` (what f34's load_fixture sends).
fn fixture_snapshot() -> AppsSnapshot {
    let f = fixture();
    let mut snap = AppsSnapshot { wall_ms: WALL0, ..Default::default() };
    for a in f["apps"].as_array().unwrap() {
        let name = a["name"].as_str().unwrap().to_owned();
        let s = |k: &str| a[k].as_str().unwrap_or_default().to_owned();
        let instances = a["instances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                let (role, node) = (i["role"].as_str().unwrap(), i["node"].as_str().unwrap());
                let old = i["old_daemon"].as_bool().unwrap_or(false);
                if old && !snap.old_daemons.iter().any(|n| n == node) {
                    snap.old_daemons.push(node.to_owned());
                }
                InstanceRow {
                    key: instance_key(&name, role, node),
                    node: node.into(),
                    role: role.into(),
                    state: i["state"].as_str().unwrap().into(),
                    health_ms: i["health_ms"].as_u64().map(|v| v as u32),
                    restarts: i["restarts"].as_u64().unwrap_or(0) as u32,
                    version: s("tree8"),
                    since_ms: i["since_ms"].as_u64().unwrap_or(0),
                    reason: i["reason"].as_str().map(str::to_owned),
                    old_daemon: old,
                }
            })
            .collect();
        snap.apps.push(AppRow {
            name: name.clone(),
            version: s("version"),
            tree: s("tree8"),
            tree8: s("tree8"),
            installed_ms: a["installed_ms"].as_u64().unwrap_or(0),
            instances,
            panels: serde_json::from_value(a["panels"].clone()).unwrap_or_default(),
            status_text: a["status_text"].as_str().map(str::to_owned),
            needs_consent: a["needs_consent"].as_bool().unwrap_or(false),
            ui: AppUi::default(),
            config: serde_json::from_value(a["config"].clone()).ok(),
        });
    }
    snap
}

struct H {
    s: AppState,
}

impl H {
    fn new() -> H {
        let mut s = AppState::new();
        for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false), (FORGE, "forge", false), (PROD, "prod-box", false)] {
            reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
        }
        reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
        let mut h = H { s };
        h.at(T0);
        h
    }
    fn fixture() -> H {
        let mut h = H::new();
        h.run(Intent::AppsStatus { status: fixture_snapshot() });
        h
    }
    fn run(&mut self, i: Intent) -> Vec<Effect> { reduce(&mut self.s, i) }
    fn at(&mut self, ms: u64) -> Vec<Effect> { self.run(Intent::Tick { now_ms: ms }) }
    fn m(&self) -> &AppsModel { &self.s.apps }
    fn view(&self) -> AppsView { self.m().view(self.s.now_ms) }
    fn row(&self, app: &str) -> AppRowView { self.view().rows.into_iter().find(|r| r.app == app).unwrap_or_else(|| panic!("no row {app}")) }
    fn inst(&self, key: &str) -> InstanceView {
        self.view().rows.into_iter().flat_map(|r| r.instances).find(|i| i.key == key).unwrap_or_else(|| panic!("no instance {key}"))
    }
    fn instance(&mut self, node: &str, app: &str, role: &str, state: InstanceState, since_ms: u64, restarts: u32) -> Vec<Effect> {
        let ev = InstanceStatus { app: app.into(), role: role.into(), node: node.into(), version: "5f2c9a1e77".into(), state, since_ms, restarts, ..Default::default() };
        self.run(Intent::AppInstance { node: node.into(), ev })
    }
    fn signal(&mut self, node: &str, app: &str, topic: &str, data: Value) -> Vec<Effect> {
        self.run(Intent::AppSignal { node: node.into(), app: app.into(), topic: topic.into(), data })
    }
    fn set_ui(&mut self, app: &str, ui: AppUi) {
        let mut snap = fixture_snapshot();
        for a in &mut snap.apps {
            if a.name == app {
                a.ui = ui.clone();
            }
        }
        self.run(Intent::AppsStatus { status: snap });
    }
    fn open_apps(&mut self) { self.run(Intent::Command { text: "apps open".into() }); }
    fn ids(&self) -> Vec<String> { self.s.element_tree(1).flatten().iter().map(|e| e.id.clone()).collect() }
}

fn notifies(fx: &[Effect]) -> Vec<(String, String, String)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::AppNotify { app, title, body } => Some((app.clone(), title.clone(), body.clone())),
            _ => None,
        })
        .collect()
}

fn actions(fx: &[Effect]) -> Vec<(String, String, Option<String>)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::AppAction { app, action, target } => Some((app.clone(), action.clone(), target.clone())),
            _ => None,
        })
        .collect()
}

const BF: &str = "beads-fleet";
const FH: &str = "fleet-health";

// ------------------------------------------------------------------ folding

#[test]
fn status_then_instance_updates_fold() {
    let mut h = H::fixture();
    assert_eq!(h.view().rows.iter().map(|r| r.app.as_str()).collect::<Vec<_>>(), [BF, FH], "rows sorted by name");
    assert_eq!(h.row(BF).state, "running");
    let since = 1_767_229_200_000;
    // forge's worker restarts: newer since_ms, backoff
    h.instance("forge", BF, "worker", InstanceState::Backoff, since + 60_000, 2);
    let i = h.inst("beads-fleet/worker@forge");
    assert_eq!((i.state.as_str(), i.restarts), ("backoff", 2));
    assert_eq!(h.row(BF).state, "degraded");
    // and comes back
    h.instance("forge", BF, "worker", InstanceState::Running, since + 120_000, 2);
    assert_eq!(h.inst("beads-fleet/worker@forge").state, "running");
    assert_eq!(h.row(BF).state, "running");
    // other instances untouched
    assert_eq!(h.inst("beads-fleet/server@atlas").state, "running");
    assert_eq!(h.row(BF).instances.len(), 3);
}

/// The hard case: an older `app.instance` arriving late must not overwrite a newer state.
#[test]
fn out_of_order_older_instance_is_ignored() {
    let mut h = H::fixture();
    let since = 1_767_229_200_000;
    h.instance("forge", BF, "worker", InstanceState::Failed, since + 300_000, 10);
    h.instance("forge", BF, "worker", InstanceState::Running, since + 100_000, 3);
    let i = h.inst("beads-fleet/worker@forge");
    assert_eq!((i.state.as_str(), i.restarts), ("failed", 10), "older since_ms overwrote a newer state");
    assert_eq!(h.row(BF).state, "failed");
}

#[test]
fn equal_since_applies_the_later_message() {
    let mut h = H::fixture();
    let since = 1_767_229_200_000;
    h.instance("forge", BF, "worker", InstanceState::Unhealthy, since, 1);
    assert_eq!(h.inst("beads-fleet/worker@forge").state, "unhealthy");
}

/// A snapshot (polled, possibly stale) keeps an instance state that a later event made newer.
#[test]
fn snapshot_keeps_newer_instance_state() {
    let mut h = H::fixture();
    h.instance("atlas", BF, "server", InstanceState::Failed, 1_767_240_000_000, 9);
    h.run(Intent::AppsStatus { status: fixture_snapshot() });
    assert_eq!(h.inst("beads-fleet/server@atlas").state, "failed");
    // a snapshot drops apps it no longer lists
    let mut snap = fixture_snapshot();
    snap.apps.retain(|a| a.name == FH);
    h.run(Intent::AppsStatus { status: snap });
    assert_eq!(h.view().rows.len(), 1);
}

#[test]
fn unknown_app_instance_creates_a_row() {
    let mut h = H::new();
    h.instance("atlas", "notes", "web", InstanceState::Running, 1_767_000_000_000, 0);
    let m = h.m();
    let a = m.app("notes").expect("row created");
    assert!(!a.needs_consent);
    assert_eq!(a.tree8, "5f2c9a1e");
    assert_eq!(a.instances[0].key, "notes/web@atlas");
    assert_eq!(h.row("notes").state, "running");
    // empty app / role is not a row
    h.run(Intent::AppInstance { node: "atlas".into(), ev: InstanceStatus { role: "x".into(), ..Default::default() } });
    assert_eq!(h.m().apps.len(), 1);
}

#[test]
fn host_gone_makes_instances_unknown_and_app_degraded() {
    let mut h = H::fixture();
    h.run(Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    let i = h.inst("beads-fleet/server@atlas");
    assert_eq!(i.state, "unknown");
    assert_eq!(i.health, None);
    assert_eq!(h.row(BF).state, "degraded");
    assert_eq!(h.inst("fleet-health/probe@atlas").state, "unknown");
    assert_eq!(h.inst("beads-fleet/worker@forge").state, "running", "other hosts untouched");
    // it reconnects and reports again
    h.instance("atlas", BF, "server", InstanceState::Running, 1_767_225_600_000, 0);
    assert_eq!(h.row(BF).state, "running");
}

#[test]
fn failed_instance_fails_the_app_and_consent_wins() {
    let mut h = H::fixture();
    assert_eq!(h.row(FH).state, "failed");
    let i = h.inst("fleet-health/probe@forge");
    assert_eq!(i.state, "failed");
    assert_eq!(i.reason.as_deref(), Some("crash_loop"));
    assert!(i.label.contains("failed (crash_loop)"), "{}", i.label);
    let mut snap = fixture_snapshot();
    snap.apps[0].needs_consent = true;
    h.run(Intent::AppsStatus { status: snap });
    assert_eq!(h.row(BF).state, "consent");
    assert!(h.row(BF).detail.contains("waiting for consent"));
}

#[test]
fn instance_rows_show_age_restarts_version() {
    let mut h = H::fixture();
    let i = h.inst("fleet-health/probe@forge");
    assert_eq!((i.age.as_str(), i.restarts, i.version.as_str()), ("2h", 10, "a81d07c4"));
    assert_eq!(h.inst("beads-fleet/server@atlas").age, "4h");
    assert_eq!(h.inst("beads-fleet/server@atlas").health.as_deref(), Some("4 ms"));
    // the store clock moves: ages follow
    h.at(T0 + 90 * 60_000);
    assert_eq!(h.inst("fleet-health/probe@forge").age, "3h");
    // an instance on another version shows its tree8
    h.run(Intent::AppInstance {
        node: "mbp".into(),
        ev: InstanceStatus { app: BF.into(), role: "worker".into(), version: "0123456789".into(), state: InstanceState::Running, since_ms: WALL0, ..Default::default() },
    });
    assert!(h.inst("beads-fleet/worker@mbp").label.ends_with("01234567"), "{}", h.inst("beads-fleet/worker@mbp").label);
}

#[test]
fn old_daemon_banner_and_instance() {
    let mut h = H::fixture();
    let v = h.view();
    assert_eq!(v.banners.len(), 1);
    assert_eq!(v.banners[0].node, "prod-box");
    let i = h.inst("fleet-health/probe@prod-box");
    assert!(i.old_daemon);
    assert!(i.actions.is_empty(), "nothing to do on an old daemon");
    // an old-daemon instance alone doesn't degrade an app: fleet-health without forge's failure
    let mut snap = fixture_snapshot();
    snap.apps[1].instances.retain(|i| i.node != "forge");
    h.run(Intent::AppsStatus { status: snap });
    assert_eq!(h.row(FH).state, "running");
    // the node upgrades and speaks app.instance: no longer old
    h.instance("prod-box", FH, "probe", InstanceState::Running, WALL0, 0);
    assert!(!h.inst("fleet-health/probe@prod-box").old_daemon);
}

#[test]
fn problems_filter_and_empty_state() {
    let h = H::fixture();
    let v = h.m().view_with(h.s.now_ms, AppsFilter::Problems);
    assert_eq!(v.rows.iter().map(|r| r.app.as_str()).collect::<Vec<_>>(), [FH]);
    let e = H::new().view();
    assert!(e.rows.is_empty());
    assert_eq!(e.empty.unwrap().title, "No apps installed");
}

// ------------------------------------------------------------------ status items

#[test]
fn status_text_is_one_line_and_at_most_64_chars() {
    let mut h = H::fixture();
    let long = format!("line one\nline\ttwo {}", "x".repeat(100));
    h.run(Intent::AppStatusText { app: BF.into(), text: Some(long) });
    let t = h.m().app(BF).unwrap().status_text.clone().unwrap();
    assert_eq!(t.chars().count(), 64, "{t}");
    assert!(t.starts_with("line one line two x"), "{t}");
    assert!(t.ends_with('…'));
    assert!(!t.contains('\n') && !t.contains('\t'));
    // exactly 64 stays as is
    let exact = "y".repeat(64);
    h.run(Intent::AppStatusText { app: BF.into(), text: Some(exact.clone()) });
    assert_eq!(h.m().app(BF).unwrap().status_text.as_deref(), Some(exact.as_str()));
    // unknown app: ignored
    h.run(Intent::AppStatusText { app: "nope".into(), text: Some("hi".into()) });
    assert!(h.m().app("nope").is_none());
}

#[test]
fn status_items_from_status_text() {
    let mut h = H::fixture();
    let items = h.s.view().status.apps;
    assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["status.app:beads-fleet", "status.app:fleet-health"]);
    assert_eq!(items[0].label, "3 ready · 2 claimed");
    assert_eq!(items[1].state, "failed");
    assert_eq!(items[0].command.as_deref(), Some("apps open"));
    // None hides the item
    h.run(Intent::AppStatusText { app: BF.into(), text: None });
    assert_eq!(h.s.view().status.apps.len(), 1);
    assert!(h.ids().contains(&"status.app:fleet-health".to_owned()));
    assert!(!h.ids().contains(&"status.app:beads-fleet".to_owned()));
}

#[test]
fn status_polls_floor_at_5s() {
    let mut h = H::fixture();
    h.set_ui(BF, AppUi { status: Some(StatusDecl { command: "beads.summary".into(), role: Some("server".into()), every_ms: 1_000 }), ..Default::default() });
    let p = h.m().status_polls();
    assert_eq!(p, [StatusPoll { app: BF.into(), role: Some("server".into()), topic: "beads.summary".into(), every_ms: 5_000 }]);
    h.set_ui(BF, AppUi { status: Some(StatusDecl { command: "beads.summary".into(), role: None, every_ms: 0 }), ..Default::default() });
    assert_eq!(h.m().status_polls()[0].every_ms, 10_000);
}

// ------------------------------------------------------------------ palette

#[test]
fn palette_commands_from_two_apps() {
    let mut h = H::fixture();
    let mut snap = fixture_snapshot();
    snap.apps[0].ui.commands = vec![
        AppCommand { title: "Sync from bd".into(), topic: "beads.import".into(), role: Some("server".into()), ..Default::default() },
        AppCommand { title: "Claim next".into(), topic: "beads.claim".into(), role: None, ..Default::default() },
    ];
    snap.apps[1].ui.commands = vec![AppCommand { title: "Probe now".into(), topic: "health.probe".into(), role: Some("probe".into()), ..Default::default() }];
    h.run(Intent::AppsStatus { status: snap });
    let c = h.m().commands();
    assert_eq!(c.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["beads-fleet: Claim next", "beads-fleet: Sync from bd", "fleet-health: Probe now"]);
    assert_eq!(c[2].app, FH);
    let e = h.m().run_command("fleet-health: Probe now").unwrap();
    assert_eq!(actions(&[e]), [(FH.to_owned(), "command".to_owned(), Some("health.probe".to_owned()))]);
    assert!(h.m().run_command("fleet-health: nope").is_none());
}

// ------------------------------------------------------------------ badges

fn pane_on(h: &mut H, host: HostId) -> PaneRef {
    let fx = h.run(Intent::Command { text: format!("split right --host {}", if host == ATLAS { "atlas" } else { "mbp" }) });
    let mut p = None;
    for e in fx {
        if let Effect::SpawnPane { request, host_id, .. } = e {
            let r = PaneRef::new(host_id, PaneId::from_u128(0x501));
            h.run(Intent::PaneSpawned { request, pane: r });
            p = Some(r);
        }
    }
    if p.is_none() {
        // no tab yet: make one
        let fx = h.run(Intent::Command { text: "tab new".into() });
        for e in fx {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                h.run(Intent::PaneSpawned { request, pane: PaneRef::new(host_id, PaneId::from_u128(0x500)) });
            }
        }
        return pane_on(h, host);
    }
    p.unwrap()
}

fn badge_ui() -> AppUi { AppUi { badges: Some("beads.badge".into()), notifications: vec!["beads.done".into(), "health.*".into()], ..Default::default() } }

#[test]
fn badge_from_signal_reaches_the_pane_header() {
    let mut h = H::fixture();
    h.set_ui(BF, badge_ui());
    let p = pane_on(&mut h, ATLAS);
    let pane = p.pane_id.to_string();
    h.signal("atlas", BF, "beads.badge", json!({"pane": pane, "text": "mr-4kq claimed by worker", "tone": "warn"}));
    let b = h.m().pane_badge("atlas", p, h.s.now_ms);
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].id, format!("pane.appbadge:beads-fleet/atlas/{pane}"));
    assert_eq!(b[0].label, "mr-4kq claimed…", "≤ 16 chars, cut at a word end");
    assert_eq!(b[0].tone, "warn");
    assert!(h.ids().contains(&b[0].id), "badge element in the pane header");
    // same pane id on another host: no badge
    assert!(h.m().pane_badge("forge", p, h.s.now_ms).is_empty());
    // a topic that is not the badges topic does nothing; empty text clears
    h.signal("atlas", BF, "beads.other", json!({"pane": pane, "text": "x"}));
    assert_eq!(h.m().pane_badge("atlas", p, h.s.now_ms)[0].label.chars().next(), Some('m'));
    h.signal("atlas", BF, "beads.badge", json!({"pane": format!("atlas/{pane}"), "text": ""}));
    assert!(h.m().pane_badge("atlas", p, h.s.now_ms).is_empty());
}

#[test]
fn badge_expires_after_10_minutes_without_refresh() {
    let mut h = H::fixture();
    h.set_ui(BF, badge_ui());
    let p = pane_on(&mut h, ATLAS);
    let pane = p.pane_id.to_string();
    h.signal("atlas", BF, "beads.badge", json!({"pane": pane, "text": "busy", "tone": "nope"}));
    assert_eq!(h.m().pane_badge("atlas", p, h.s.now_ms)[0].tone, "info", "unknown tone → info");
    h.at(T0 + 9 * 60_000);
    // refresh at 9 min: lives until 19 min
    h.signal("atlas", BF, "beads.badge", json!({"pane": pane, "text": "busy"}));
    h.at(T0 + 18 * 60_000);
    assert_eq!(h.m().pane_badge("atlas", p, h.s.now_ms).len(), 1);
    assert!(h.ids().iter().any(|i| i.starts_with("pane.appbadge:")));
    h.at(T0 + 19 * 60_000);
    assert!(h.m().pane_badge("atlas", p, h.s.now_ms).is_empty(), "expired on the store clock");
    assert!(!h.ids().iter().any(|i| i.starts_with("pane.appbadge:")));
}

// ------------------------------------------------------------------ notifications

#[test]
fn notification_burst_is_coalesced() {
    let mut h = H::fixture();
    h.set_ui(BF, badge_ui());
    let mut sent = Vec::new();
    let mut fx_all = Vec::new();
    for n in 0..7 {
        h.at(T0 + n * 1_000);
        let fx = h.signal("forge", BF, "beads.done", json!({"title": format!("mr-{n} done"), "body": "by worker@forge"}));
        sent.extend(notifies(&fx));
        fx_all.extend(fx);
    }
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0], (BF.to_owned(), "mr-0 done".to_owned(), "by worker@forge".to_owned()));
    assert!(fx_all.iter().any(|e| matches!(e, Effect::ScheduleTick { at_ms } if *at_ms == T0 + 60_000)), "a tick at the window's end");
    // nothing more inside the window
    assert!(notifies(&h.at(T0 + 59_000)).is_empty());
    // window ends: one summary for the 4 held back
    let s = notifies(&h.at(T0 + 60_000));
    assert_eq!(s, [(BF.to_owned(), "beads-fleet: 4 more notifications".to_owned(), "mr-3 done, mr-4 done, mr-5 done, mr-6 done".to_owned())]);
    assert!(notifies(&h.at(T0 + 61_000)).is_empty(), "summary once");
    // a new window
    assert_eq!(notifies(&h.signal("forge", BF, "beads.done", json!("plain text"))), [(BF.to_owned(), BF.to_owned(), "plain text".to_owned())]);
}

#[test]
fn notification_limits_are_per_app_and_topics_must_match() {
    let mut h = H::fixture();
    let mut snap = fixture_snapshot();
    snap.apps[0].ui = badge_ui();
    snap.apps[1].ui = AppUi { notifications: vec!["health.*".into()], ..Default::default() };
    h.run(Intent::AppsStatus { status: snap });
    for _ in 0..3 {
        assert_eq!(notifies(&h.signal("forge", BF, "beads.done", json!({"title": "t"}))).len(), 1);
    }
    assert!(notifies(&h.signal("forge", BF, "beads.done", json!({"title": "t"}))).is_empty());
    // the other app has its own budget; glob topics match
    assert_eq!(notifies(&h.signal("forge", FH, "health.down", json!({"title": "forge down"}))).len(), 1);
    // undeclared topics and unknown apps: nothing
    assert!(notifies(&h.signal("forge", FH, "beads.done", json!({"title": "x"}))).is_empty());
    assert!(notifies(&h.signal("forge", "nope", "health.down", json!({}))).is_empty());
}

// ------------------------------------------------------------------ consent

fn plan() -> Value {
    let mut p = fixture()["apps"][1]["consent"].clone();
    p["machines"]["forge"]["grants"] = json!(["agents.read", "pane.write"]);
    p["machines"]["forge"]["drivers"] = json!({"tcp": "ab12"});
    p["machines"]["forge"]["secrets"] = json!(["token"]);
    p["added"] = json!(["forge: pane.write", "driver tcp sha256:ab12", "talk probe -> mac topic:health.*", "forge: secrets:token"]);
    p
}

#[test]
fn consent_sheet_marks_added_grants() {
    let mut h = H::fixture();
    let fx = h.run(Intent::AppConsent { plan: plan() });
    assert!(fx.iter().any(|e| matches!(e, Effect::AppConsentPrompt { plan } if plan["app"] == FH)));
    let c = h.s.view().consent.expect("sheet");
    assert_eq!((c.id.as_str(), c.app.as_str(), c.version.as_str()), ("sheet.consent", FH, "1.0.2"));
    assert_eq!(c.machines.iter().map(|m| m.node.as_str()).collect::<Vec<_>>(), ["atlas", "forge", "mbp"]);
    let forge = &c.machines[1];
    assert_eq!(forge.roles, ["probe"]);
    let g: Vec<(&str, bool)> = forge.grants.iter().map(|g| (g.grant.as_str(), g.added)).collect();
    assert_eq!(g, [("agents.read", false), ("pane.write", true)]);
    assert!(forge.drivers[0].added && forge.drivers[0].text == "tcp sha256:ab12", "{:?}", forge.drivers);
    assert!(forge.talk[0].added);
    assert!(forge.secrets[0].added);
    assert!(!c.machines[0].grants[0].added, "atlas's grants are not new");
    // f43 (Diptych P0): the new powerful grant (pane.write) starts unticked; everything else ticked
    let off: Vec<&str> = c.grants.iter().filter(|g| !g.checked).map(|g| g.id.as_str()).collect(); // f43
    assert_eq!(off, ["sheet.consent.grant:forge:pane.write"]); // f43
    assert!(c.grants.iter().find(|g| g.grant == "secrets:token").is_none_or(|g| g.powerful)); // f43
    assert_eq!(c.warnings, ["prod-box: old_daemon (no fleet cap); probe not placed there"]);
    // f43: the pinned summary names the powerful grant and repeats the warning
    let sum: Vec<(&str, bool)> = c.summary.iter().map(|l| (l.text.as_str(), l.added)).collect(); // f43
    assert_eq!(sum, [("Powerful: pane.write on forge. New ones start unticked.", false), ("prod-box: old_daemon (no fleet cap); probe not placed there", true)]); // f43
    // ids for every row
    let ids = h.ids();
    for id in ["sheet.consent", "sheet.consent.grant:forge:pane.write", "sheet.consent.grant:atlas:agents.read", "sheet.consent.approve", "sheet.consent.cancel"] {
        assert!(ids.contains(&id.to_owned()), "{id} missing: {ids:?}");
    }
}

/// f43: an agents update (worker had agents.read; 2.0.0 adds spawn/control/approve/tag/tools and two tools), as
/// `consent::plan` lists it: each new grant and each new tool line is marked added (the sheet highlights and counts
/// them: 7 new items), agents.read is not, and agents.approve is flagged powerful with its full meaning.
#[test]
fn consent_sheet_marks_new_agents_grants_and_tools() { // f43
    let mut h = H::fixture();
    let new = ["agents.spawn", "agents.control", "agents.approve", "agents.tag", "agents.tools"];
    let mut added: Vec<String> = new.iter().map(|g| format!("forge: {g}")).collect();
    added.push("forge: tool bead_done".into());
    added.push("forge: tool bead_note".into());
    let mut grants = vec!["agents.read"];
    grants.extend(new);
    let plan = json!({"app": BF, "version": "2.0.0", "machines": {"forge": {"roles": ["worker"], "grants": grants,
        "tools": [{"name": "bead_done", "description": "Mark the bead done"}, {"name": "bead_note", "description": "Add a note"}],
        "talk": ["worker -> server topic:beads.*"]}}, "added": added, "removed": [], "needs_prompt": true});
    h.run(Intent::AppConsent { plan });
    let c = h.s.view().consent.expect("sheet");
    let forge = &c.machines[0];
    let g: Vec<(&str, bool)> = forge.grants.iter().map(|g| (g.grant.as_str(), g.added)).collect();
    assert_eq!(g[0], ("agents.read", false));
    assert!(g[1..].iter().all(|(_, a)| *a), "{g:?}");
    let tools: Vec<(&str, bool)> = forge.grants.iter().flat_map(|g| g.tools.iter()).map(|t| (t.text.as_str(), t.added)).collect();
    assert_eq!(tools, [("bead_done — Mark the bead done", true), ("bead_note — Add a note", true)]);
    let count = c.grants.iter().filter(|g| g.added).count() + c.grants.iter().flat_map(|g| g.tools.iter()).filter(|t| t.added).count();
    assert_eq!(count, 7, "5 new grants + 2 new tools");
    let approve = forge.grants.iter().find(|g| g.grant == "agents.approve").unwrap();
    assert!(approve.powerful && !approve.meaning.ends_with('…') && approve.meaning.len() > 40, "{approve:?}");
}

#[test]
fn consent_answer_sends_the_choice() {
    let mut h = H::fixture();
    h.run(Intent::AppConsent { plan: plan() });
    // untick a grant on the sheet, then approve by click (f43: the new powerful pane.write starts unticked)
    assert!(h.s.apps.click("sheet.consent.grant:forge:agents.read").is_empty());
    let c = h.s.view().consent.unwrap();
    assert!(!c.grants.iter().find(|g| g.id == "sheet.consent.grant:forge:agents.read").unwrap().checked);
    assert!(!c.grants.iter().find(|g| g.id == "sheet.consent.grant:forge:pane.write").unwrap().checked); // f43
    // an unknown grant does not toggle
    assert!(!h.s.apps.toggle_consent_grant("forge:fs.read"));
    let fx = h.s.apps.click("sheet.consent.approve");
    let a = actions(&fx);
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].0.as_str(), a[0].1.as_str()), (FH, "consent"));
    let t: Value = serde_json::from_str(a[0].2.as_deref().unwrap()).unwrap();
    assert_eq!(t, json!({"approved": true, "version": "1.0.2", "deselected": ["forge:agents.read", "forge:pane.write"]})); // f43: + the unticked powerful grant
    assert!(h.s.view().consent.is_none(), "sheet closed");
    // through the reducer: cancel
    h.run(Intent::AppConsent { plan: plan() });
    let fx = h.run(Intent::AppConsentAnswer { app: FH.into(), approved: false, deselected: vec!["atlas:agents.read".into()] });
    let t: Value = serde_json::from_str(actions(&fx)[0].2.as_deref().unwrap()).unwrap();
    assert_eq!(t, json!({"approved": false, "version": "1.0.2", "deselected": []}));
}

#[test]
fn consent_answer_for_another_app_is_ignored() {
    let mut h = H::fixture();
    h.run(Intent::AppConsent { plan: plan() });
    assert!(h.run(Intent::AppConsentAnswer { app: BF.into(), approved: true, deselected: vec![] }).iter().all(|e| !matches!(e, Effect::AppAction { .. })));
    assert!(h.s.view().consent.is_some(), "still open");
    // nothing open: nothing sent
    let mut h = H::fixture();
    assert!(actions(&h.run(Intent::AppConsentAnswer { app: FH.into(), approved: true, deselected: vec![] })).is_empty());
}

// ------------------------------------------------------------------ actions, logs, element ids

#[test]
fn element_ids_for_every_row_and_action() {
    let mut h = H::fixture();
    h.open_apps();
    let Some(InspectorContentView::Apps(v)) = h.s.view().inspector.content else { panic!("apps tab not open") };
    let ids = h.ids();
    let mut want = Vec::new();
    for r in &v.rows {
        want.push(r.id.clone());
        want.extend(r.actions.iter().map(|a| a.id.clone()));
        for i in &r.instances {
            want.push(i.id.clone());
            want.extend(i.actions.iter().map(|a| a.id.clone()));
        }
    }
    assert!(want.len() > 20, "{want:?}");
    for id in &want {
        assert!(ids.contains(id), "{id} not in the element tree");
    }
    for id in [
        "insp.apps.row:beads-fleet",
        "insp.apps.row:fleet-health",
        "insp.apps.instance:beads-fleet/server@atlas",
        "insp.apps.instance:fleet-health/probe@forge",
        "insp.apps.action:panel:beads-fleet",
        "insp.apps.action:restart:beads-fleet",
        "insp.apps.action:rollback:fleet-health",
        "insp.apps.action:rm:fleet-health",
        "insp.apps.action:restart:beads-fleet/worker@forge",
        "insp.apps.action:logs:beads-fleet/server@atlas",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id} missing");
    }
    // states on the rows (ctl find id:… state:failed)
    let t = h.s.element_tree(1);
    let e = t.get("insp.apps.instance:fleet-health/probe@forge").unwrap();
    assert!(e.state.iter().any(|s| s == "failed"), "{:?}", e.state);
    let e = t.get("insp.apps.instance:fleet-health/probe@prod-box").unwrap();
    assert!(e.state.iter().any(|s| s == "old-daemon"), "{:?}", e.state);
    assert!(t.get("insp.apps.row:fleet-health").unwrap().state.iter().any(|s| s == "failed"));
    // empty state
    let mut e = H::new();
    e.open_apps();
    assert!(e.ids().contains(&"insp.apps.empty".to_owned()));
}

#[test]
fn clicks_map_to_app_actions() {
    let mut h = H::fixture();
    let m = &mut h.s.apps;
    type Want<'a> = Option<(&'a str, &'a str, Option<&'a str>)>;
    let cases: [(&str, Want); 10] = [
        ("insp.apps.action:restart:beads-fleet", Some((BF, "restart", None))),
        ("insp.apps.action:restart:beads-fleet/worker@forge", Some((BF, "restart", Some("worker@forge")))),
        ("insp.apps.action:rollback:fleet-health", Some((FH, "rollback", None))),
        ("insp.apps.action:rm:fleet-health", Some((FH, "rm", None))),
        ("insp.apps.action:panel:beads-fleet", Some((BF, "open_panel", Some("board")))),
        ("insp.apps.action:panel:beads-fleet/board", Some((BF, "open_panel", Some("board")))),
        ("insp.apps.action:panel:fleet-health", None),
        ("insp.apps.action:restart:nope", None),
        ("insp.apps.action:restart:beads-fleet/worker@nowhere", None),
        ("insp.apps.action:bogus:beads-fleet", None),
    ];
    for (id, want) in cases {
        let got = actions(&m.click(id));
        let want: Vec<(String, String, Option<String>)> = want.into_iter().map(|(a, b, c)| (a.to_owned(), b.to_owned(), c.map(str::to_owned))).collect();
        assert_eq!(got, want, "{id}");
    }
}

#[test]
fn logs_open_and_close() {
    let mut h = H::fixture();
    h.open_apps();
    let key = "beads-fleet/server@atlas";
    let fx = h.s.apps.click("insp.apps.action:logs:beads-fleet/server@atlas");
    assert_eq!(actions(&fx), [(BF.to_owned(), "logs".to_owned(), Some("server@atlas".to_owned()))]);
    let result = AppLogsResult {
        lines: vec![
            LogLine { seq: 1, t_ms: 1, stream: LogStream::Sup, text: "start pid 48211 (version 5f2c9a1e)".into() },
            LogLine { seq: 2, t_ms: 2, stream: LogStream::Out, text: "queue beads ready (12 items)\n".into() },
            LogLine { seq: 3, t_ms: 3, stream: LogStream::Err, text: "warn: slow disk".into() },
        ],
        next_seq: 4,
        truncated: false,
        run: None,
    };
    h.run(Intent::AppLogs { key: key.into(), result: result.clone() });
    let l = h.inst(key).logs.expect("log view open");
    assert_eq!(l.id, "insp.apps.logs:beads-fleet/server@atlas");
    assert_eq!(l.lines, ["sup start pid 48211 (version 5f2c9a1e)", "out queue beads ready (12 items)", "err warn: slow disk"]);
    assert!(h.ids().contains(&l.id));
    // logs for an instance we don't know: dropped
    h.run(Intent::AppLogs { key: "beads-fleet/server@nowhere".into(), result: result.clone() });
    assert!(!h.m().logs.contains_key("beads-fleet/server@nowhere"));
    // second click closes, no I/O
    assert!(h.s.apps.click("insp.apps.action:logs:beads-fleet/server@atlas").is_empty());
    assert!(h.inst(key).logs.is_none());
    // truncated ring
    let v = logs_view(key, &AppLogsResult { truncated: true, ..result });
    assert_eq!(v.lines[0], "… earlier lines dropped");
}

/// The Apps tab for fixtures/apps.json, as JSON (what Swift decodes).
#[test]
fn fixture_view_json_snapshot() {
    let h = H::fixture();
    let got = serde_json::to_value(h.view()).unwrap();
    let want = json!(
        {
            "banners": [
                {
                    "node": "prod-box",
                    "text": "prod-box: daemon too old for apps (update mmuxd there)"
                }
            ],
            "header": "Apps",
            "rows": [
                {
                    "actions": [
                        {
                            "command": "",
                            "id": "insp.apps.action:panel:beads-fleet",
                            "label": "Board"
                        },
                        {
                            "command": "apps restart beads-fleet",
                            "id": "insp.apps.action:restart:beads-fleet",
                            "label": "Restart"
                        },
                        {
                            "command": "apps rollback beads-fleet",
                            "id": "insp.apps.action:rollback:beads-fleet",
                            "label": "Roll back"
                        },
                        {
                            "command": "",
                            "id": "insp.apps.action:rm:beads-fleet",
                            "label": "Remove"
                        }
                    ],
                    "app": "beads-fleet",
                    "collapsed": false, // f43
                    "detail": "0.3.0 · 5f2c9a1e · 3/3 running · 3 ready · 2 claimed",
                    "id": "insp.apps.row:beads-fleet",
                    "instances": [
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:beads-fleet/server@atlas",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs beads-fleet/server@atlas",
                                    "id": "insp.apps.action:logs:beads-fleet/server@atlas",
                                    "label": "Logs"
                                }
                            ],
                            "age": "4h",
                            "at": "server@atlas",
                            "health": "4 ms",
                            "id": "insp.apps.instance:beads-fleet/server@atlas",
                            "key": "beads-fleet/server@atlas",
                            "label": "server@atlas · running · 4h · 4 ms",
                            "node": "atlas",
                            "old_daemon": false,
                            "restarts": 0,
                            "role": "server",
                            "state": "running",
                            "version": "5f2c9a1e"
                        },
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:beads-fleet/worker@forge",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs beads-fleet/worker@forge",
                                    "id": "insp.apps.action:logs:beads-fleet/worker@forge",
                                    "label": "Logs"
                                }
                            ],
                            "age": "3h",
                            "at": "worker@forge",
                            "health": "11 ms",
                            "id": "insp.apps.instance:beads-fleet/worker@forge",
                            "key": "beads-fleet/worker@forge",
                            "label": "worker@forge · running · 3h · 1 restart · 11 ms",
                            "node": "forge",
                            "old_daemon": false,
                            "restarts": 1,
                            "role": "worker",
                            "state": "running",
                            "version": "5f2c9a1e"
                        },
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:beads-fleet/worker@mbp",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs beads-fleet/worker@mbp",
                                    "id": "insp.apps.action:logs:beads-fleet/worker@mbp",
                                    "label": "Logs"
                                }
                            ],
                            "age": "4h",
                            "at": "worker@mbp",
                            "health": "2 ms",
                            "id": "insp.apps.instance:beads-fleet/worker@mbp",
                            "key": "beads-fleet/worker@mbp",
                            "label": "worker@mbp · running · 4h · 2 ms",
                            "node": "mbp",
                            "old_daemon": false,
                            "restarts": 0,
                            "role": "worker",
                            "state": "running",
                            "version": "5f2c9a1e"
                        }
                    ],
                    "state": "running",
                    "status_text": "3 ready · 2 claimed",
                    "title": "beads-fleet",
                    "tree8": "5f2c9a1e",
                    "version": "0.3.0"
                },
                {
                    "actions": [
                        {
                            "command": "apps restart fleet-health",
                            "id": "insp.apps.action:restart:fleet-health",
                            "label": "Restart"
                        },
                        {
                            "command": "apps rollback fleet-health",
                            "id": "insp.apps.action:rollback:fleet-health",
                            "label": "Roll back"
                        },
                        {
                            "command": "",
                            "id": "insp.apps.action:rm:fleet-health",
                            "label": "Remove"
                        }
                    ],
                    "app": "fleet-health",
                    "collapsed": false, // f43
                    "detail": "1.0.2 · a81d07c4 · 2/3 running · 4 machines · 1 failing",
                    "id": "insp.apps.row:fleet-health",
                    "instances": [
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:fleet-health/probe@atlas",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs fleet-health/probe@atlas",
                                    "id": "insp.apps.action:logs:fleet-health/probe@atlas",
                                    "label": "Logs"
                                }
                            ],
                            "age": "1d",
                            "at": "probe@atlas",
                            "health": "3 ms",
                            "id": "insp.apps.instance:fleet-health/probe@atlas",
                            "key": "fleet-health/probe@atlas",
                            "label": "probe@atlas · running · 1d · 3 ms",
                            "node": "atlas",
                            "old_daemon": false,
                            "restarts": 0,
                            "role": "probe",
                            "state": "running",
                            "version": "a81d07c4"
                        },
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:fleet-health/probe@forge",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs fleet-health/probe@forge",
                                    "id": "insp.apps.action:logs:fleet-health/probe@forge",
                                    "label": "Logs"
                                }
                            ],
                            "age": "2h",
                            "at": "probe@forge",
                            "id": "insp.apps.instance:fleet-health/probe@forge",
                            "key": "fleet-health/probe@forge",
                            "label": "probe@forge · failed (crash_loop) · 2h · 10 restarts",
                            "node": "forge",
                            "old_daemon": false,
                            "reason": "crash_loop",
                            "restarts": 10,
                            "role": "probe",
                            "state": "failed",
                            "version": "a81d07c4"
                        },
                        {
                            "actions": [
                                {
                                    "command": "",
                                    "id": "insp.apps.action:restart:fleet-health/probe@mbp",
                                    "label": "Restart"
                                },
                                {
                                    "command": "apps logs fleet-health/probe@mbp",
                                    "id": "insp.apps.action:logs:fleet-health/probe@mbp",
                                    "label": "Logs"
                                }
                            ],
                            "age": "1d",
                            "at": "probe@mbp",
                            "health": "1 ms",
                            "id": "insp.apps.instance:fleet-health/probe@mbp",
                            "key": "fleet-health/probe@mbp",
                            "label": "probe@mbp · running · 1d · 1 ms",
                            "node": "mbp",
                            "old_daemon": false,
                            "restarts": 0,
                            "role": "probe",
                            "state": "running",
                            "version": "a81d07c4"
                        },
                        {
                            "actions": [],
                            "age": "",
                            "at": "probe@prod-box",
                            "id": "insp.apps.instance:fleet-health/probe@prod-box",
                            "key": "fleet-health/probe@prod-box",
                            "label": "probe@prod-box · old daemon",
                            "node": "prod-box",
                            "old_daemon": true,
                            "reason": "old_daemon",
                            "restarts": 0,
                            "role": "probe",
                            "state": "stopped",
                            "version": "a81d07c4"
                        }
                    ],
                    "state": "failed",
                    "status_text": "4 machines · 1 failing",
                    "title": "fleet-health",
                    "tree8": "a81d07c4",
                    "version": "1.0.2"
                }
            ]
        }
    );
    assert_eq!(got, want, "\n{}", serde_json::to_string_pretty(&got).unwrap());
}

/// f43: an instance whose `since_ms` is a little ahead of this Mac's clock (daemon clock skew; the fixture
/// script's change lands a few ms "early") reads as just started (`0s`), not with no age at all; one far in
/// the future (a broken clock) still shows none.
#[test]
fn instance_age_tolerates_small_clock_skew() { // f43
    let mut h = H::fixture();
    h.instance("forge", BF, "worker", InstanceState::Running, WALL0 + 2_000, 2);
    assert_eq!(h.inst("beads-fleet/worker@forge").age, "0s");
    assert!(h.inst("beads-fleet/worker@forge").label.contains("0s"), "{}", h.inst("beads-fleet/worker@forge").label);
    h.instance("forge", BF, "worker", InstanceState::Running, WALL0 + 3_600_000, 2);
    assert_eq!(h.inst("beads-fleet/worker@forge").age, "");
    h.at(T0 + 3_600_000 + 61_000);
    assert_eq!(h.inst("beads-fleet/worker@forge").age, "1m");
}

// ------------------------------------------------------------------ fu-ui: undo for Remove, reserved agent glyphs

fn click(h: &mut H, id: &str) -> Vec<Effect> {
    let cmds = mmux_model::registry::route_click(&h.s, id, 1).unwrap_or_else(|| panic!("no route for {id}"));
    h.run(Intent::Commands { commands: cmds })
}

fn rms(fx: &[Effect]) -> usize { actions(fx).iter().filter(|(a, k, _)| a == BF && k == "rm").count() }

fn rm_toast(h: &H) -> Option<Toast> { h.s.toasts.iter().find(|t| t.key.as_deref() == Some("apps.rm:beads-fleet")).cloned() }

/// Confirm Remove → an undo toast; `apps rm` only when its 6 s window (on the real clock: the first tick after the
/// confirm starts it) has passed.
#[test]
fn remove_waits_out_its_undo_window_then_runs() {
    let mut h = H::fixture();
    h.open_apps();
    assert_eq!(rms(&click(&mut h, "insp.apps.action:rm:beads-fleet")), 0, "the first click only arms the confirm");
    assert!(h.ids().contains(&"insp.apps.confirm:rm:beads-fleet".to_owned()), "the confirm button is an element (ctl can click it)");
    let fx = click(&mut h, "insp.apps.confirm:rm:beads-fleet");
    assert_eq!(rms(&fx), 0, "confirm does not remove yet");
    assert!(fx.iter().any(|e| matches!(e, Effect::ScheduleTick { at_ms: 0 })), "a tick right away starts the window");
    let t = rm_toast(&h).expect("undo toast");
    assert_eq!(t.text, "Removing beads-fleet from all machines in 6 s");
    assert_eq!(t.action.as_ref().map(|a| (a.label.as_str(), a.id.as_str())), Some(("Undo", "toast.undo:apps.rm:beads-fleet")));
    assert!(h.ids().contains(&"toast.undo:apps.rm:beads-fleet".to_owned()), "the Undo button is an element");
    assert!(h.row(BF).confirm.is_none(), "the inline confirm closed");
    // the window starts at the next tick (T0 + 2 s), even though the store clock was older
    let fx = h.at(T0 + 2_000);
    assert_eq!(rms(&fx), 0);
    assert!(fx.iter().any(|e| matches!(e, Effect::ScheduleTick { at_ms } if *at_ms == T0 + 8_000)), "{fx:?}");
    assert_eq!(rms(&h.at(T0 + 7_999)), 0, "still undoable");
    assert!(rm_toast(&h).is_some());
    let fx = h.at(T0 + 8_000);
    assert_eq!(rms(&fx), 1, "the window ended: apps rm");
    assert!(rm_toast(&h).is_none(), "the undo toast goes with it");
    assert_eq!(rms(&h.at(T0 + 20_000)), 0, "once");
}

#[test]
fn undo_cancels_the_remove() {
    let mut h = H::fixture();
    h.open_apps();
    click(&mut h, "insp.apps.action:rm:beads-fleet");
    click(&mut h, "insp.apps.confirm:rm:beads-fleet");
    h.at(T0 + 1_000);
    let fx = click(&mut h, "toast.undo:apps.rm:beads-fleet");
    assert_eq!(rms(&fx), 0);
    assert!(rm_toast(&h).is_none());
    assert!(h.s.toasts.iter().any(|t| t.text == "Kept beads-fleet: nothing was removed"));
    for ms in [T0 + 7_000, T0 + 30_000] {
        assert_eq!(rms(&h.at(ms)), 0, "undone: never removed");
    }
    // `apps undo` (keyboard / palette) with nothing pending says so
    h.run(Intent::Command { text: "apps undo".into() });
    assert!(h.s.toasts.iter().any(|t| t.text == "apps undo: nothing to undo"));
    // and with one pending, a bare `apps undo` undoes it
    click(&mut h, "insp.apps.action:rm:beads-fleet");
    click(&mut h, "insp.apps.confirm:rm:beads-fleet");
    h.run(Intent::Command { text: "apps undo".into() });
    assert_eq!(rms(&h.at(T0 + 60_000)), 0);
}

/// Quitting inside the window cancels the Remove (the safe side: nothing was sent, the app stays installed).
#[test]
fn quit_during_the_window_cancels_the_remove() {
    let mut h = H::fixture();
    h.open_apps();
    click(&mut h, "insp.apps.action:rm:beads-fleet");
    click(&mut h, "insp.apps.confirm:rm:beads-fleet");
    h.at(T0 + 1_000);
    let fx = h.run(Intent::Command { text: "quit".into() });
    assert_eq!(rms(&fx), 0, "quit does not rush the remove through");
    assert!(fx.iter().any(|e| matches!(e, Effect::AppUi { action } if action == "quit")));
    assert!(h.s.apps.pending_rm.is_empty() && rm_toast(&h).is_none());
    assert_eq!(rms(&h.at(T0 + 30_000)), 0, "and nothing fires later");
}

/// A typed `apps rm <app>` (scripts, ctl) is explicit: it runs at once, and takes over a pending undo window.
#[test]
fn typed_apps_rm_runs_now() {
    let mut h = H::fixture();
    h.open_apps();
    click(&mut h, "insp.apps.action:rm:beads-fleet");
    click(&mut h, "insp.apps.confirm:rm:beads-fleet");
    let fx = h.run(Intent::Command { text: "apps rm beads-fleet".into() });
    assert_eq!(rms(&fx), 1);
    assert!(rm_toast(&h).is_none());
    assert_eq!(rms(&h.at(T0 + 30_000)), 0, "not twice");
}

/// An app's pane badge can't pass for the agent chip: no `◆ ● ✓ ○` glyphs, and `needs you` names the app.
#[test]
fn app_badges_cannot_wear_the_agent_chip() {
    let mut h = H::fixture();
    h.set_ui(BF, badge_ui());
    let p = pane_on(&mut h, ATLAS);
    let pane = p.pane_id.to_string();
    for (sent, shown) in [("◆ needs you", "beads-fleet: ne…"), ("● 3 working", "3 working"), ("~✓ done", "done"), ("~/src ok", "/src ok")] {
        h.signal("atlas", BF, "beads.badge", json!({"pane": pane, "text": sent, "tone": "warn"}));
        let b = h.m().pane_badge("atlas", p, h.s.now_ms);
        assert_eq!(b[0].label, shown, "{sent}");
        assert!(!b[0].label.contains(AGENT_GLYPHS), "{sent}");
    }
    assert_eq!(unreserved_badge_text("gh-prs", "◆ Needs you"), "gh-prs: Needs you");
    assert_eq!(unreserved_badge_text("gh-prs", "gh-prs needs you"), "gh-prs needs you");
    assert_eq!(unreserved_badge_text("gh-prs", "3 open"), "3 open");
}

/// Scheduled jobs: the sheet shows each job role in plain words (an element per job), and a job
/// between runs (`scheduled`) counts as up: the app is `running`, not degraded.
#[test]
fn consent_sheet_shows_schedules_and_scheduled_counts_as_up() {
    let mut h = H::fixture();
    let plan = json!({"app": "backup", "version": "0.1.0", "machines": {"devbox-1": {"roles": ["nightly"], "grants": []}},
        "schedules": [{"role": "nightly", "text": "every day at 03:00 local on machines labelled devbox (3 now)",
            "detail": "runs ./backup.sh · up to 5m late per machine · stopped after 30m · missed while off: run once · still running: skip", "nodes": ["devbox-1", "devbox-2", "devbox-3"]}],
        "added": [], "removed": [], "needs_prompt": true});
    h.run(Intent::AppConsent { plan });
    let c = h.s.view().consent.expect("sheet");
    assert_eq!(c.schedules.len(), 1);
    assert_eq!((c.schedules[0].id.as_str(), c.schedules[0].text.as_str()), ("sheet.consent.schedule:nightly", "every day at 03:00 local on machines labelled devbox (3 now)"));
    assert!(c.schedules[0].detail.starts_with("runs ./backup.sh"));
    assert!(h.ids().contains(&"sheet.consent.schedule:nightly".to_owned()), "{:?}", h.ids());
    assert!(c.blobs.is_none(), "no [blobs]: no storage line");
    // a job instance between runs keeps the app healthy
    h.instance("atlas", BF, "server", InstanceState::Running, 1_767_225_600_000, 0);
    h.instance("mbp", BF, "nightly", InstanceState::Scheduled, 1_767_225_600_000, 0);
    let i = h.inst("beads-fleet/nightly@mbp");
    assert_eq!(i.state, "scheduled");
    assert_eq!(h.row(BF).state, "running", "a scheduled job is up between runs");
}

/// Blobs (docs/apps.md §16): the plan's storage line becomes a sheet element.
#[test]
fn consent_sheet_shows_blob_storage() {
    let mut h = H::fixture();
    let plan = json!({"app": "shots", "version": "0.1.0", "machines": {"atlas": {"roles": ["cam"], "grants": [{"grant": "blobs", "powerful": false}]}},
        "blobs": "blobs: up to 256 MB per machine · unpinned blobs kept 7d after last use", "added": [], "removed": [], "needs_prompt": true});
    h.run(Intent::AppConsent { plan });
    let c = h.s.view().consent.expect("sheet");
    assert_eq!(c.blobs.as_ref().map(|b| b.text.as_str()), Some("blobs: up to 256 MB per machine · unpinned blobs kept 7d after last use"));
    assert!(h.ids().contains(&"sheet.consent.blobs".to_owned()), "{:?}", h.ids());
}

// ------------------------------------------------------------------ live settings (`mmux apps config`)

/// The fixture plus beads-fleet's `[config]` (as the ffi builds it from fleetctl's `ConfigView`).
fn with_settings() -> H {
    let mut h = H::new();
    let mut snap = fixture_snapshot();
    snap.apps[0].config = serde_json::from_value(json!({
        "machines": ["atlas", "forge"],
        "fields": [
            {"key": "workers", "type": "int", "default": 2, "min": 1.0, "max": 8.0, "per_machine": true, "description": "Parallel claims", "app": 3, "on": {"forge": 6}, "effective": {"atlas": 3, "forge": 6}},
            {"key": "mode", "type": "string", "default": "fast", "enum": ["fast", "safe"]},
            {"key": "loud", "type": "bool", "default": false},
            {"key": "repo", "type": "string"}
        ]
    }))
    .unwrap();
    h.run(Intent::AppsStatus { status: snap });
    h.open_apps();
    h
}

fn settings(h: &H) -> Option<SettingsView> { h.row(BF).settings }
fn field(h: &H, k: &str) -> SettingView { settings(h).expect("settings open").fields.into_iter().find(|f| f.key == k).unwrap_or_else(|| panic!("no field {k}")) }
fn config_target(fx: &[Effect]) -> Value {
    let a = actions(fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert_eq!((a[0].0.as_str(), a[0].1.as_str()), (BF, "config"));
    serde_json::from_str(a[0].2.as_deref().unwrap()).unwrap()
}

/// An app with `[config]` gets a Settings action; it opens a form generated from the schema at a
/// scope (all machines / one), with the value and where it comes from, help text and resets; a
/// click edits (bool flips, enum: next value, else a prompt for `apps set …`); every change is an
/// `AppAction config` for the controller (= `mmux apps config`), nothing changes in core itself.
#[test]
fn settings_form_from_config_and_its_edits() {
    let mut h = with_settings();
    let acts: Vec<String> = h.row(BF).actions.iter().map(|a| a.id.clone()).collect();
    assert!(acts.contains(&"insp.apps.action:settings:beads-fleet".to_owned()), "{acts:?}");
    assert!(!h.row("fleet-health").actions.iter().any(|a| a.id.contains(":settings:")), "no [config], no Settings");
    assert!(settings(&h).is_none());
    assert!(actions(&click(&mut h, "insp.apps.action:settings:beads-fleet")).is_empty());
    let st = settings(&h).expect("open");
    assert_eq!((st.id.as_str(), st.scope.id.as_str(), st.scope.label.as_str(), st.scope.value.as_str()), ("insp.apps.settings:beads-fleet", "insp.apps.settings.scope:beads-fleet", "All machines", "*"));
    assert_eq!(st.scope.options.iter().map(|o| (o.value.as_str(), o.selected)).collect::<Vec<_>>(), vec![("*", true), ("atlas", false), ("forge", false)]);
    assert_eq!(st.scope.options[2].command, "apps scope beads-fleet forge");

    // all machines: the app-wide value, its reset, the per-machine note; kinds by schema
    let w = field(&h, "workers");
    assert_eq!((w.kind.as_str(), w.value.as_str(), w.source.as_str(), w.overridden), ("int", "3", "all machines", true));
    assert_eq!((w.reset_id.as_deref(), w.help.as_str(), w.detail.as_str()), (Some("insp.apps.setting.reset:beads-fleet/workers"), "Parallel claims", "int 1–8 · set per machine on forge: 6"));
    let m = field(&h, "mode");
    assert_eq!((m.kind.as_str(), m.value.as_str(), m.source.as_str(), m.reset_id.clone(), m.choices.clone()), ("enum", "fast", "default", None, vec!["fast".to_owned(), "safe".to_owned()]));
    assert_eq!(m.choice_commands[1], "apps set beads-fleet '*' mode safe");
    assert_eq!((field(&h, "loud").kind.as_str(), field(&h, "repo").value.as_str()), ("bool", ""));
    let ids = h.ids();
    for id in ["insp.apps.settings:beads-fleet", "insp.apps.settings.scope:beads-fleet", "insp.apps.setting:beads-fleet/workers", "insp.apps.setting.reset:beads-fleet/workers"] {
        assert!(ids.contains(&id.to_owned()), "{id} is an element: {ids:?}");
    }

    // edits at all machines: bool flips, enum steps, reset drops the app-wide value
    assert_eq!(config_target(&click(&mut h, "insp.apps.setting:beads-fleet/loud")), json!({"on": null, "set": {"loud": "true"}, "unset": []}));
    assert_eq!(config_target(&click(&mut h, "insp.apps.setting:beads-fleet/mode")), json!({"on": null, "set": {"mode": "safe"}, "unset": []}));
    assert_eq!(config_target(&click(&mut h, "insp.apps.setting.reset:beads-fleet/workers")), json!({"on": null, "set": {}, "unset": ["workers"]}));
    // a number asks for the value: the palette prompt runs `apps set … workers <text>`
    assert!(actions(&click(&mut h, "insp.apps.setting:beads-fleet/workers")).is_empty());
    let p = h.s.palette.prompt.clone().expect("prompt open");
    assert_eq!((p.title.as_str(), p.command.as_str(), p.placeholder.as_str()), ("beads-fleet workers on all machines", "apps set beads-fleet '*' workers", "int 1–8 · now 3"));
    h.run(Intent::PaletteClose);
    assert_eq!(config_target(&h.run(Intent::Command { text: "apps set beads-fleet '*' repo 'acme/web api'".into() })), json!({"on": null, "set": {"repo": "acme/web api"}, "unset": []}));

    // scope: a click cycles all → atlas → forge; atlas shows the app-wide value (not set there), forge its own
    click(&mut h, "insp.apps.settings.scope:beads-fleet");
    let w = field(&h, "workers");
    assert_eq!((settings(&h).unwrap().scope.label.as_str(), w.value.as_str(), w.source.as_str(), w.overridden, w.reset_id), ("atlas", "3", "all machines", false, None));
    assert_eq!(config_target(&click(&mut h, "insp.apps.setting:beads-fleet/loud")), json!({"on": "atlas", "set": {"loud": "true"}, "unset": []}));
    click(&mut h, "insp.apps.settings.scope:beads-fleet");
    let w = field(&h, "workers");
    assert_eq!((w.value.as_str(), w.source.as_str(), w.overridden, w.detail.as_str()), ("6", "this machine", true, "int 1–8"));
    assert_eq!(config_target(&click(&mut h, "insp.apps.setting.reset:beads-fleet/workers")), json!({"on": "forge", "set": {}, "unset": ["workers"]}));
    click(&mut h, "insp.apps.setting:beads-fleet/repo");
    assert_eq!(h.s.palette.prompt.clone().unwrap().command, "apps set beads-fleet forge repo");
    h.run(Intent::PaletteClose);
    click(&mut h, "insp.apps.settings.scope:beads-fleet");
    assert_eq!(settings(&h).unwrap().scope.value, "*", "back to all machines");

    // typed commands: an unknown key / machine is a toast, nothing sent; the commands round-trip
    assert!(actions(&h.run(Intent::Command { text: "apps set beads-fleet '*' nope 1".into() })).is_empty());
    assert!(h.s.toasts.iter().any(|t| t.text.contains("has no setting `nope`")), "{:?}", h.s.toasts);
    h.run(Intent::Command { text: "apps scope beads-fleet nowhere".into() });
    assert!(h.s.toasts.iter().any(|t| t.text.contains("does not run on nowhere")));
    assert!(actions(&h.run(Intent::Command { text: "apps settings fleet-health".into() })).is_empty());
    assert!(h.s.toasts.iter().any(|t| t.text.contains("fleet-health has no settings")));
    for c in ["apps set beads-fleet forge repo 'a b'", "apps unset beads-fleet '*' workers", "apps scope beads-fleet next", "apps edit beads-fleet/mode", "apps settings beads-fleet"] {
        let parsed = mmux_model::command::parse_chain(c).unwrap();
        assert_eq!(parsed.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("; "), c, "round trip");
    }
    // the Settings action closes it again
    click(&mut h, "insp.apps.action:settings:beads-fleet");
    assert!(settings(&h).is_none());
}
