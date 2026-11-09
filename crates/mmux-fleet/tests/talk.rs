//! f07: `[talk]` → fleet rules, built-ins, the policy check, consent plans.

use mmux_fleet::{
    consent,
    talk::{builtin_rules, compile_talk, BUILTIN_AGENTS},
    AppManifest, AppPlacement, Consent, DriverDecl, End, FleetPolicy, FleetRule, Grant, Machine, MsgCtx, Placement, Role, RolePlacement, Roster, SecretDecl,
};
use mmux_proto::fleet::reason;

fn role(grants: &[Grant]) -> Role { Role { grants: grants.to_vec(), ..Default::default() } }

/// The design's beads-fleet example.
fn beads() -> AppManifest {
    AppManifest {
        name: "beads-fleet".into(),
        version: "0.1.0".into(),
        roles: [("server".to_owned(), Role { queue: Some("work".into()), ..role(&[]) }), ("worker".to_owned(), role(&[Grant::PaneSpawn, Grant::AgentsRead]))].into(),
        talk: [("worker -> server".to_owned(), vec!["topic:beads.*".to_owned()]), ("server -> mac".to_owned(), vec!["topic:app.beads-fleet.**".to_owned()])].into(),
        ..Default::default()
    }
}

/// A second app with the same role names and the same topics.
fn other() -> AppManifest {
    AppManifest { name: "other".into(), roles: [("server".to_owned(), role(&[])), ("worker".to_owned(), role(&[]))].into(), talk: [("worker -> server".to_owned(), vec!["topic:other.*".to_owned()])].into(), ..Default::default() }
}

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() } }

fn app_placement(roles: &[(&str, &[&str])]) -> AppPlacement { AppPlacement { roles: roles.iter().map(|(r, n)| ((*r).to_owned(), rp(n))).collect(), ..Default::default() } }

/// beads-fleet: server on atlas, workers on forge + omarchy. other: worker on forge (shared), server on pixel.
fn placement() -> Placement {
    Placement {
        apps: [
            ("beads-fleet".to_owned(), app_placement(&[("server", &["atlas"]), ("worker", &["forge", "omarchy"])])),
            ("other".to_owned(), app_placement(&[("server", &["pixel"]), ("worker", &["forge", "kite"])])),
        ]
        .into(),
        ..Default::default()
    }
}

fn roster() -> Roster {
    let m = |control| Machine { control, ..Default::default() };
    Roster { machines: [("studio", true), ("atlas", false), ("forge", false), ("omarchy", false), ("pixel", false), ("kite", false), ("stray", false)].iter().map(|(n, c)| ((*n).to_owned(), m(*c))).collect(), ..Default::default() }
}

fn policy(agents: bool) -> FleetPolicy {
    let mut rules = builtin_rules(agents);
    rules.extend(compile_talk(&beads()));
    rules.extend(compile_talk(&other()));
    FleetPolicy { rules, ..Default::default() }
}

fn ctx(app: &str, from: &str, to: &str, topic: &str) -> MsgCtx { MsgCtx { app: app.into(), from: from.into(), to: to.into(), topic: topic.into() } }

fn check(p: &FleetPolicy, c: MsgCtx) -> mmux_fleet::Decision { p.allows(&c, &placement(), &roster()) }

fn denied(p: &FleetPolicy, c: MsgCtx, why: &str) -> mmux_fleet::Decision {
    let d = check(p, c.clone());
    assert!(!d.allow, "{c:?} must be denied, got {d:?}");
    assert_eq!(d.reason, why, "{c:?}: {d:?}");
    assert!(d.rule.is_none());
    d
}

fn allowed(p: &FleetPolicy, c: MsgCtx) -> String {
    let d = check(p, c.clone());
    assert!(d.allow, "{c:?} must be allowed, got {d:?}");
    d.rule.expect("allowed names its rule")
}

#[test]
fn beads_fleet_talk_compiles_to_two_rules() {
    let rules = compile_talk(&beads());
    let role = |r: &str| End::Role { app: "beads-fleet".into(), role: r.into() };
    assert_eq!(
        rules,
        vec![
            FleetRule { app: Some("beads-fleet".into()), from: role("server"), to: End::Mac, caps: vec!["app.beads-fleet.**".into()], text: "beads-fleet: server -> mac topic:app.beads-fleet.**".into() },
            FleetRule { app: Some("beads-fleet".into()), from: role("worker"), to: role("server"), caps: vec!["beads.*".into()], text: "beads-fleet: worker -> server topic:beads.*".into() },
        ]
    );
}

#[test]
fn compile_skips_what_f03_rejects_and_expands_star() {
    let mut m = beads();
    m.talk = [
        ("* -> server".to_owned(), vec!["topic:beads.ping".to_owned()]),
        ("ghost -> server".to_owned(), vec!["topic:x.*".to_owned()]),
        ("worker -> server".to_owned(), vec!["port:5432".to_owned(), "topic:mmux.queue.**".to_owned(), "topic:bad..pattern".to_owned()]),
        ("worker server".to_owned(), vec!["topic:x.*".to_owned()]),
    ]
    .into();
    let rules = compile_talk(&m);
    // only "* -> server": any role of the app, or the Mac
    assert_eq!(rules.len(), 2, "{rules:?}");
    assert_eq!(rules[0].from, End::Role { app: "beads-fleet".into(), role: "*".into() });
    assert_eq!(rules[1].from, End::Mac);
    assert!(rules.iter().all(|r| r.text == "beads-fleet: * -> server topic:beads.ping"));
    let p = FleetPolicy { rules, ..Default::default() };
    allowed(&p, ctx("beads-fleet", "forge", "atlas", "beads.ping"));
    allowed(&p, ctx("beads-fleet", "studio", "atlas", "beads.ping"));
    allowed(&p, ctx("beads-fleet", "atlas", "atlas", "beads.ping")); // server's own node hosts a role
    denied(&p, ctx("beads-fleet", "stray", "atlas", "beads.ping"), reason::DENIED);
    denied(&p, ctx("beads-fleet", "forge", "pixel", "beads.ping"), reason::DENIED); // pixel hosts no beads-fleet server
}

#[test]
fn worker_to_server_topic_caps() {
    let p = policy(true);
    assert_eq!(allowed(&p, ctx("beads-fleet", "forge", "atlas", "beads.claim")), "beads-fleet: worker -> server topic:beads.*");
    allowed(&p, ctx("beads-fleet", "omarchy", "atlas", "beads.done"));
    let d = denied(&p, ctx("beads-fleet", "forge", "atlas", "beads.admin.drop"), reason::DENIED);
    assert_eq!(d.hint.as_deref(), Some("[talk] \"worker -> server\" = [\"topic:beads.admin.drop\"] in beads-fleet's app.toml"));
    // the reverse direction needs its own line
    let d = denied(&p, ctx("beads-fleet", "atlas", "forge", "beads.claim"), reason::DENIED);
    assert_eq!(d.hint.as_deref(), Some("[talk] \"server -> worker\" = [\"topic:beads.claim\"] in beads-fleet's app.toml"));
    // the server's request list spelled out: beads.admin is not on it
    let mut m = beads();
    m.talk.insert("worker -> server".into(), ["claim", "done", "list"].iter().map(|t| format!("topic:beads.{t}")).collect());
    let exact = FleetPolicy { rules: compile_talk(&m), ..Default::default() };
    allowed(&exact, ctx("beads-fleet", "forge", "atlas", "beads.claim"));
    denied(&exact, ctx("beads-fleet", "forge", "atlas", "beads.admin"), reason::DENIED);
    // server -> mac (the control node, by roster)
    allowed(&p, ctx("beads-fleet", "atlas", "studio", "app.beads-fleet.board"));
    denied(&p, ctx("beads-fleet", "atlas", "forge", "app.beads-fleet.board"), reason::DENIED);
    denied(&p, ctx("beads-fleet", "forge", "studio", "app.beads-fleet.board"), reason::DENIED);
}

#[test]
fn deny_by_default() {
    let empty = FleetPolicy::default();
    for c in [ctx("beads-fleet", "forge", "atlas", "beads.claim"), ctx("", "studio", "forge", "mmux.bundle.put"), ctx("", "forge", "forge", "x"), ctx("", "", "", "")] {
        denied(&empty, c, reason::DENIED);
    }
    // empty ends never match, even Any
    let any = FleetPolicy { rules: vec![FleetRule { from: End::Any, to: End::Any, caps: vec!["**".into()], text: "any".into(), ..Default::default() }], ..Default::default() };
    denied(&any, ctx("", "", "atlas", "x.y"), reason::DENIED);
    allowed(&any, ctx("", "forge", "atlas", "x.y"));
}

#[test]
fn cross_app_is_app_scope() {
    let p = policy(true);
    // forge hosts both apps' workers; a message stamped `other` does not get beads-fleet's edge
    let d = denied(&p, ctx("other", "forge", "atlas", "beads.claim"), reason::APP_SCOPE);
    assert!(d.hint.unwrap().contains("scoped to app beads-fleet"));
    // kite hosts only other's worker: still aimed at beads-fleet's server
    denied(&p, ctx("other", "kite", "atlas", "beads.claim"), reason::APP_SCOPE);
    // a non-app message on that edge
    denied(&p, ctx("", "forge", "atlas", "beads.claim"), reason::APP_SCOPE);
    // beads-fleet stamped messages cannot use other's rule either
    denied(&p, ctx("beads-fleet", "forge", "pixel", "other.go"), reason::APP_SCOPE);
    // other's own edge is fine
    allowed(&p, ctx("other", "forge", "pixel", "other.go"));
}

#[test]
fn non_placed_node_claiming_a_role_is_denied() {
    let p = policy(true);
    let d = denied(&p, ctx("beads-fleet", "stray", "atlas", "beads.claim"), reason::DENIED);
    // stray hosts no role: the hint is a relay rule, never a [talk] line
    assert_eq!(d.hint.as_deref(), Some("mmux relay allow 'stray -> atlas topic:beads.claim'"));
    // a node not in the roster or placement at all
    denied(&p, ctx("beads-fleet", "nobody", "atlas", "beads.claim"), reason::DENIED);
    // a role in a placement that is not committed to that node anymore
    let mut pl = placement();
    pl.apps.get_mut("beads-fleet").unwrap().roles.get_mut("worker").unwrap().nodes = vec!["omarchy".into()];
    assert!(!p.allows(&ctx("beads-fleet", "forge", "atlas", "beads.claim"), &pl, &roster()).allow);
    // an app missing from the placement
    assert!(!p.allows(&ctx("beads-fleet", "forge", "atlas", "beads.claim"), &Placement::default(), &roster()).allow);
}

#[test]
fn app_internal_builtins() {
    let p = policy(true);
    let r = allowed(&p, ctx("beads-fleet", "forge", "atlas", "mmux.queue.work.claim"));
    assert!(r.starts_with("(built-in) role:<app>/*"), "{r}");
    allowed(&p, ctx("beads-fleet", "atlas", "forge", "mmux.kv.changed"));
    allowed(&p, ctx("beads-fleet", "forge", "omarchy", "mmux.role.holder"));
    allowed(&p, ctx("beads-fleet", "forge", "atlas", "mmux.stream.open"));
    // across apps: other's worker into beads-fleet's queue
    denied(&p, ctx("other", "kite", "atlas", "mmux.queue.work.claim"), reason::DENIED);
    denied(&p, ctx("beads-fleet", "kite", "atlas", "mmux.queue.work.claim"), reason::DENIED);
    denied(&p, ctx("other", "forge", "atlas", "mmux.queue.work.claim"), reason::DENIED);
    // a non-app message never uses the app-internal rule
    denied(&p, ctx("", "forge", "atlas", "mmux.queue.work.claim"), reason::DENIED);
    // non-placed node
    denied(&p, ctx("beads-fleet", "stray", "atlas", "mmux.queue.work.claim"), reason::DENIED);
    // other reserved topics are not app-internal
    denied(&p, ctx("beads-fleet", "forge", "atlas", "mmux.bundle.put"), reason::DENIED);
    denied(&p, ctx("beads-fleet", "forge", "atlas", "mmux.secret.get"), reason::DENIED);
}

#[test]
fn control_plane_builtins() {
    let p = policy(true);
    for to in ["atlas", "forge", "stray", "pixel"] {
        assert_eq!(allowed(&p, ctx("", "studio", to, "mmux.bundle.put")), "(built-in) control -> * topic:mmux.**");
    }
    allowed(&p, ctx("beads-fleet", "studio", "atlas", "mmux.app.restart"));
    for from in ["atlas", "forge", "stray"] {
        denied(&p, ctx("", from, "pixel", "mmux.bundle.put"), reason::DENIED);
        denied(&p, ctx("beads-fleet", from, "atlas", "mmux.fleet.push"), reason::DENIED);
    }
    // any node -> control: secrets and reports only
    allowed(&p, ctx("", "forge", "studio", "mmux.secret.get"));
    allowed(&p, ctx("", "forge", "studio", "mmux.report.status.x"));
    denied(&p, ctx("", "forge", "studio", "mmux.fleet.push"), reason::DENIED);
    denied(&p, ctx("", "forge", "atlas", "mmux.secret.get"), reason::DENIED);
    // the literal name `mac` is the control node only when no roster machine is called that
    allowed(&p, ctx("", "mac", "forge", "mmux.bundle.put"));
    let mut r = roster();
    r.machines.insert("mac".into(), Machine::default());
    assert!(!p.allows(&ctx("", "mac", "forge", "mmux.bundle.put"), &placement(), &r).allow);
}

#[test]
fn app_rules_never_reach_reserved_topics() {
    // A rule smuggled past f03 with `**` still cannot carry mmux.* for an app.
    let p = FleetPolicy {
        rules: vec![FleetRule {
            app: Some("beads-fleet".into()),
            from: End::Role { app: "beads-fleet".into(), role: "worker".into() },
            to: End::Any,
            caps: vec!["**".into()],
            text: "beads-fleet: worker -> * topic:**".into(),
        }],
        ..Default::default()
    };
    allowed(&p, ctx("beads-fleet", "forge", "pixel", "beads.x"));
    denied(&p, ctx("beads-fleet", "forge", "pixel", "mmux.bundle.put"), reason::DENIED);
}

#[test]
fn agents_builtin_on_off() {
    let on = policy(true);
    assert_eq!(allowed(&on, ctx("", "forge", "studio", "agent.state")), BUILTIN_AGENTS);
    allowed(&on, ctx("", "atlas", "studio", "notify.agent"));
    denied(&on, ctx("", "forge", "atlas", "agent.state"), reason::DENIED);
    denied(&on, ctx("", "forge", "studio", "agent.state.deep"), reason::DENIED);
    let off = policy(false);
    let d = denied(&off, ctx("", "forge", "studio", "agent.state"), reason::DENIED);
    assert_eq!(d.hint.as_deref(), Some("mmux relay allow 'forge -> studio topic:agent.state'"));
    // the opt-out drops only the agents rule
    assert_eq!(builtin_rules(true).len(), builtin_rules(false).len() + 1);
    allowed(&off, ctx("", "studio", "forge", "mmux.bundle.put"));
    allowed(&off, ctx("beads-fleet", "forge", "atlas", "mmux.queue.work.claim"));
    assert!(builtin_rules(true).iter().all(|r| r.app.is_none() && r.text.starts_with("(built-in)")));
}

// ------------------------------------------------------------------ consent

fn beads_v2() -> AppManifest {
    let mut m = beads();
    m.version = "0.2.0".into();
    m.roles.get_mut("worker").unwrap().grants.push(Grant::PaneWrite);
    m
}

fn bp() -> AppPlacement { placement().apps["beads-fleet"].clone() }

#[test]
fn plan_lists_roles_grants_talk_drivers_secrets() {
    let mut m = beads();
    m.driver = vec![DriverDecl { name: "tcp".into(), exec: vec!["node".into()], sha256: "ab".repeat(32) }];
    m.secrets = vec![SecretDecl { name: "DB_TOKEN".into(), roles: vec!["server".into()], persist: false }];
    let mut pl = bp();
    pl.roles.insert("worker".into(), rp(&["forge", "omarchy", "ghost"]));
    let plan = consent::plan(&m, &pl, &roster(), None);
    assert_eq!((plan.app.as_str(), plan.version.as_str()), ("beads-fleet", "0.1.0"));
    assert_eq!(plan.machines.keys().map(String::as_str).collect::<Vec<_>>(), ["atlas", "forge", "ghost", "omarchy"]);
    let atlas = &plan.machines["atlas"];
    assert_eq!(atlas.roles, ["server"]);
    assert!(atlas.grants.is_empty());
    assert_eq!(atlas.talk, ["server -> mac topic:app.beads-fleet.**", "worker -> server topic:beads.*"]);
    assert_eq!(atlas.secrets, ["DB_TOKEN"]);
    assert_eq!(atlas.drivers["tcp"], "ab".repeat(32));
    let forge = &plan.machines["forge"];
    assert_eq!(forge.grants, [Grant::PaneSpawn, Grant::AgentsRead].into());
    assert_eq!(forge.talk, ["worker -> server topic:beads.*"]);
    assert!(forge.secrets.is_empty());
    assert_eq!(plan.warnings.len(), 1);
    assert_eq!((plan.warnings[0].node.as_deref(), plan.warnings[0].reason.as_str()), (Some("ghost"), reason::NOT_IN_ROSTER));
    assert!(plan.needs_prompt, "first install always asks");
    assert!(plan.added.contains(&"forge: pane.spawn".to_owned()));
    assert!(plan.added.contains(&format!("driver tcp sha256:{}", "ab".repeat(32))));
    assert!(plan.added.contains(&"talk worker -> server topic:beads.*".to_owned()));
}

#[test]
fn consent_diff_prompts_only_on_additions() {
    let v1 = consent::approve(&consent::plan(&beads(), &bp(), &roster(), None), &[]);
    // same grants → no prompt
    let same = consent::plan(&beads(), &bp(), &roster(), Some(&v1));
    assert!(!same.needs_prompt, "{same:?}");
    assert!(same.added.is_empty() && same.removed.is_empty());
    // v2 adds pane.write on every worker
    let up = consent::plan(&beads_v2(), &bp(), &roster(), Some(&v1));
    assert!(up.needs_prompt);
    assert_eq!(up.added, ["forge: pane.write", "omarchy: pane.write"]);
    // fewer grants → no prompt, removal shown
    let v2 = consent::approve(&up, &[]);
    let down = consent::plan(&beads(), &bp(), &roster(), Some(&v2));
    assert!(!down.needs_prompt);
    assert_eq!(down.removed, ["forge: pane.write", "omarchy: pane.write"]);
    // a new driver sha prompts
    let mut d = beads();
    d.driver = vec![DriverDecl { name: "tcp".into(), sha256: "cd".repeat(32), ..Default::default() }];
    let p = consent::plan(&d, &bp(), &roster(), Some(&v1));
    assert!(p.needs_prompt);
    assert_eq!(p.added, [format!("driver tcp sha256:{}", "cd".repeat(32))]);
    // a revoked grant is not re-asked on upgrade
    let revoked = consent::revoke(&v2, "forge", Grant::PaneWrite);
    assert!(!consent::plan(&beads_v2(), &bp(), &roster(), Some(&revoked)).needs_prompt);
    // a new machine joining the worker role brings its grants
    let mut grown = bp();
    grown.roles.insert("worker".into(), rp(&["forge", "omarchy", "pixel"]));
    let g = consent::plan(&beads(), &grown, &roster(), Some(&v1));
    assert!(g.needs_prompt);
    assert_eq!(g.added, ["pixel: pane.spawn", "pixel: agents.read"]);
}

/// f43: an update that adds agents grants lists each one as added (the sheet highlights and counts them), and an
/// update that only adds an agent tool still asks; a deselected agents.tools does not record its tools.
#[test]
fn agents_update_lists_new_grants_and_tools() { // f43
    use mmux_fleet::AgentToolDecl;
    let tool = |n: &str| AgentToolDecl { name: n.into(), description: format!("{n} it") };
    let agents = [Grant::AgentsSpawn, Grant::AgentsControl, Grant::AgentsApprove, Grant::AgentsTag, Grant::AgentsTools];
    let v1 = consent::approve(&consent::plan(&beads(), &bp(), &roster(), None), &[]);
    let mut v2m = beads();
    v2m.version = "2.0.0".into();
    let w = v2m.roles.get_mut("worker").unwrap();
    w.grants.extend(agents.iter().cloned());
    w.agent_tools = vec![tool("bead_done"), tool("bead_note")];
    let up = consent::plan(&v2m, &bp(), &roster(), Some(&v1));
    assert!(up.needs_prompt);
    for node in ["forge", "omarchy"] {
        for g in &agents {
            assert!(up.added.contains(&format!("{node}: {g}")), "{node}: {g} not in {:?}", up.added);
        }
        assert!(up.added.contains(&format!("{node}: tool bead_done")) && up.added.contains(&format!("{node}: tool bead_note")), "{:?}", up.added);
        assert!(!up.added.contains(&format!("{node}: agents.read")), "agents.read was granted in v1");
    }
    let v2 = consent::approve(&up, &[]);
    assert_eq!(v2.tools["forge"], ["bead_done".to_owned(), "bead_note".to_owned()].into());
    // same manifest again: nothing new
    assert!(!consent::plan(&v2m, &bp(), &roster(), Some(&v2)).needs_prompt);
    // v3 adds only a tool: it still asks, and lists just that tool
    let mut v3m = v2m.clone();
    v3m.roles.get_mut("worker").unwrap().agent_tools.push(tool("bead_split"));
    let v3 = consent::plan(&v3m, &bp(), &roster(), Some(&v2));
    assert!(v3.needs_prompt, "a new agent tool must ask");
    assert_eq!(v3.added, ["forge: tool bead_split", "omarchy: tool bead_split"]);
    // forge withholds agents.tools: its tools are not recorded as approved
    let partial = consent::approve(&up, &[("forge".into(), Grant::AgentsTools)]);
    assert!(!partial.tools.contains_key("forge") && partial.tools.contains_key("omarchy"));
}

#[test]
fn talk_diff_between_versions() {
    let mut v2 = beads();
    v2.talk.insert("worker -> server".into(), vec!["topic:beads.*".into(), "topic:jobs.*".into()]);
    v2.talk.remove("server -> mac");
    let (added, removed) = consent::talk_diff(&beads(), &v2);
    assert_eq!(added, ["talk worker -> server topic:jobs.*"]);
    assert_eq!(removed, ["talk server -> mac topic:app.beads-fleet.**"]);
    assert_eq!(consent::talk_diff(&beads(), &beads()), (vec![], vec![]));
}

#[test]
fn revoke_is_per_node() {
    let c = consent::approve(&consent::plan(&beads(), &bp(), &roster(), None), &[]);
    assert_eq!(consent::grants_for(&c, "forge"), [Grant::PaneSpawn, Grant::AgentsRead].into());
    let r = consent::revoke(&c, "forge", Grant::PaneSpawn);
    assert_eq!(consent::grants_for(&r, "forge"), [Grant::AgentsRead].into());
    assert_eq!(consent::grants_for(&r, "omarchy"), [Grant::PaneSpawn, Grant::AgentsRead].into(), "other nodes keep the grant");
    assert_eq!(consent::grants_for(&c, "forge").len(), 2, "revoke returns a copy");
    // idempotent; revoking something never granted grants nothing
    assert_eq!(consent::revoke(&r, "forge", Grant::PaneSpawn), r);
    assert!(consent::grants_for(&consent::revoke(&c, "atlas", Grant::Net), "atlas").is_empty());
    assert!(consent::grants_for(&c, "nowhere").is_empty());
}

#[test]
fn deselect_at_approval() {
    let mut m = beads();
    m.driver = vec![DriverDecl { name: "tcp".into(), sha256: "ef".repeat(32), ..Default::default() }];
    let plan = consent::plan(&m, &bp(), &roster(), None);
    let c: Consent = consent::approve(&plan, &[("forge".into(), Grant::PaneSpawn), ("atlas".into(), Grant::PaneSpawn)]);
    assert_eq!((c.app.as_str(), c.version.as_str()), ("beads-fleet", "0.1.0"));
    assert_eq!(consent::grants_for(&c, "forge"), [Grant::AgentsRead].into());
    assert_eq!(consent::grants_for(&c, "omarchy"), [Grant::PaneSpawn, Grant::AgentsRead].into());
    assert!(consent::grants_for(&c, "atlas").is_empty());
    assert!(c.revoked.is_empty());
    assert_eq!(c.drivers, ["ef".repeat(32)].into());
    // the declined grant is asked again on the next plan
    let again = consent::plan(&m, &bp(), &roster(), Some(&c));
    assert!(again.needs_prompt);
    assert_eq!(again.added, ["forge: pane.spawn"]);
}
