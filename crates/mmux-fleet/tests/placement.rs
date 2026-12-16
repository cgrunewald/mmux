//! f06: selectors, the placement solver, role resolution and the failover rule
//! (CONTRACTS §6.2, §9.5, §9.6). Pure: every clock is a `now_ms` arg.

use std::collections::{BTreeMap, BTreeSet};

use mmux_fleet::{
    placement::{self, PlaceError, SolveInput, COUNT_UNMET, DEFAULT_FAILOVER_AFTER_MS, NO_CANDIDATE},
    selector::{self, Candidate},
    AppManifest, AppPlacement, Facts, Failover, Machine, Placement, RolePlacement, Roster, Selector, Topology,
};
use mmux_proto::fleet::{reason, Power};

// ------------------------------------------------------------------ fixtures

const BEADS: &str = r#"
name = "beads-fleet"
version = "0.1.0"

[roles.server]
place = { count = 1, prefer = ["label:always-on"] }
service = { exec = ["bd", "serve"], restart = "always", health = "req:beads.ping" }
serve = ["beads.claim", "beads.done", "beads.list"]
queue = "work"

[roles.worker]
place = { every = true, where = ["label:agents", "!role:server"] }
service = { exec = ["node", "worker.mjs"], restart = "on-failure" }
grants = ["pane.spawn", "agents.read"]

[network]
needs = ["request", "durable", "stream"]
"#;

fn manifest(text: &str) -> AppManifest { toml::from_str(text).expect("manifest") }

fn apps(list: &[(&str, &str)]) -> BTreeMap<String, (AppManifest, String)> {
    list.iter().map(|(text, tree)| {
        let m = manifest(text);
        (m.name.clone(), (m, (*tree).to_owned()))
    }).collect()
}

fn facts(caps: &[&str]) -> Facts {
    Facts { os: "linux".into(), arch: "x86_64".into(), cpus: 8, mem_bytes: 32 << 30, caps: caps.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() }
}

struct Fleet {
    roster: Roster,
    facts: BTreeMap<String, Facts>,
    topo: Topology,
    reachable: BTreeSet<String>,
    down: BTreeMap<String, u64>,
}

impl Fleet {
    fn new(machines: &[(&str, &[&str])]) -> Fleet {
        let mut f = Fleet { roster: Roster::default(), facts: BTreeMap::new(), topo: Topology::default(), reachable: BTreeSet::new(), down: BTreeMap::new() };
        for (n, labels) in machines {
            f.add(n, labels, &["fleet", "apps", "bundles2"]);
        }
        f
    }

    fn add(&mut self, node: &str, labels: &[&str], caps: &[&str]) {
        self.roster.machines.insert(node.into(), Machine { labels: labels.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() });
        self.facts.insert(node.into(), facts(caps));
        self.reachable.insert(node.into());
    }

    fn take_down(&mut self, node: &str, since: u64) {
        self.reachable.remove(node);
        self.down.insert(node.into(), since);
    }

    fn solve(&self, m: &BTreeMap<String, (AppManifest, String)>, current: Option<&Placement>, now_ms: u64) -> Result<Placement, Vec<PlaceError>> {
        placement::solve(&SolveInput { manifests: m, roster: &self.roster, facts: &self.facts, topology: &self.topo, current, reachable: &self.reachable, down_since: &self.down, now_ms })
    }
}

/// The design's worked-example fleet.
fn design_fleet() -> Fleet {
    Fleet::new(&[("atlas", &["always-on"]), ("forge", &["agents"]), ("omarchy", &["agents"]), ("mac-studio", &["agents"])])
}

fn nodes<'a>(p: &'a Placement, app: &str, role: &str) -> Vec<&'a str> { p.apps[app].roles[role].nodes.iter().map(String::as_str).collect() }

fn bytes(p: &Placement) -> Vec<u8> { rmp_serde::to_vec_named(p).unwrap() }

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() } }

fn one_role(role: &str, rp: RolePlacement) -> Placement {
    let mut p = Placement::default();
    p.apps.insert("a".into(), AppPlacement { roles: BTreeMap::from([(role.to_owned(), rp)]), ..Default::default() });
    p
}

// ------------------------------------------------------------------ selectors

#[test]
fn selector_parse_table() {
    let ok: &[(&str, Selector)] = &[
        ("label:agents", Selector::Label("agents".into())),
        ("os:linux", Selector::Os("linux".into())),
        ("os:macos", Selector::Os("macos".into())),
        ("arch:arm64", Selector::Arch("arm64".into())),
        ("arch:x86_64", Selector::Arch("x86_64".into())),
        ("fabric:home", Selector::Fabric("home".into())),
        ("node:atlas", Selector::Node("atlas".into())),
        ("role:server", Selector::Role("server".into())),
        ("gpu", Selector::Gpu),
        ("power:ac", Selector::PowerAc),
        ("mem>=16", Selector::MemAtLeastGib(16)),
        ("!role:server", Selector::Not(Box::new(Selector::Role("server".into())))),
        ("!gpu", Selector::Not(Box::new(Selector::Gpu))),
    ];
    for (s, want) in ok {
        let got = Selector::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        assert_eq!(&got, want, "{s}");
        assert_eq!(&got.to_string(), s, "display round-trips {s}");
    }
    for bad in ["", "!", "!!gpu", "labels:x", "label:", "os:windows", "arch:mips", "power:battery", "mem>=lots", "mem>=", "gpus", "role:a b", "tag:x", "label:a:b"] {
        assert!(Selector::parse(bad).is_err(), "`{bad}` must not parse");
    }
}

#[test]
fn selector_matches_table() {
    let c = Candidate {
        node: "forge".into(),
        labels: BTreeSet::from(["agents".to_owned()]),
        facts: Facts { os: "linux".into(), arch: "aarch64".into(), mem_bytes: 16 << 30, gpu: vec!["rtx".into()], power: Power::Ac, ..Default::default() },
        fabrics: BTreeSet::from(["home".to_owned()]),
        roles_here: BTreeSet::from(["server".to_owned()]),
    };
    let table: &[(&str, bool)] = &[
        ("label:agents", true),
        ("label:always-on", false),
        ("os:linux", true),
        ("os:macos", false),
        ("arch:arm64", true), // aarch64 normalizes
        ("arch:x86_64", false),
        ("fabric:home", true),
        ("fabric:devboxes", false),
        ("node:forge", true),
        ("node:atlas", false),
        ("role:server", true),
        ("!role:server", false),
        ("role:worker", false),
        ("gpu", true),
        ("power:ac", true),
        ("mem>=16", true),
        ("mem>=17", false),
        ("!label:always-on", true),
    ];
    for (s, want) in table {
        assert_eq!(selector::matches(&Selector::parse(s).unwrap(), &c), *want, "{s}");
    }
    let bare = Candidate::default();
    assert!(!Selector::Gpu.matches(&bare));
    assert!(!Selector::PowerAc.matches(&bare), "unknown power is not ac");
}

// ------------------------------------------------------------------ solve

#[test]
fn design_fleet_server_on_atlas_workers_elsewhere() {
    let f = design_fleet();
    let m = apps(&[(BEADS, "3f2a91c0")]);
    let p = f.solve(&m, None, 0).unwrap();
    assert_eq!(nodes(&p, "beads-fleet", "server"), ["atlas"]);
    assert_eq!(nodes(&p, "beads-fleet", "worker"), ["forge", "mac-studio", "omarchy"]);
    assert_eq!(p.apps["beads-fleet"].bundle, "3f2a91c0");
    assert!(p.apps["beads-fleet"].roles.values().all(|r| r.committed && r.epoch == 0));
}

#[test]
fn not_role_excludes_the_server_holder() {
    // atlas is also an agents box: it holds the server, so it is no worker.
    let f = Fleet::new(&[("atlas", &["always-on", "agents"]), ("forge", &["agents"])]);
    let p = f.solve(&apps(&[(BEADS, "t")]), None, 0).unwrap();
    assert_eq!(nodes(&p, "beads-fleet", "server"), ["atlas"]);
    assert_eq!(nodes(&p, "beads-fleet", "worker"), ["forge"]);
}

#[test]
fn sticky_server_stays_when_a_better_machine_appears() {
    let mut f = design_fleet();
    let m = apps(&[(BEADS, "t")]);
    let v1 = f.solve(&m, None, 0).unwrap();
    // "able" is always-on too and sorts before atlas: without stickiness it wins.
    f.add("able", &["always-on"], &["fleet", "apps"]);
    let fresh = f.solve(&m, None, 0).unwrap();
    assert_eq!(nodes(&fresh, "beads-fleet", "server"), ["able"], "fresh solve prefers able");
    let v2 = f.solve(&m, Some(&v1), 1_000).unwrap();
    assert_eq!(nodes(&v2, "beads-fleet", "server"), ["atlas"], "the server does not move");
    assert_eq!(v2.apps["beads-fleet"].roles["server"].epoch, 0);
}

#[test]
fn sticky_holder_dropped_when_it_no_longer_matches() {
    let mut f = Fleet::new(&[("atlas", &["always-on"]), ("zeta", &["always-on"])]);
    let m = apps(&[(r#"name = "a"
[roles.s]
place = { count = 1, where = ["label:always-on"] }"#, "t")]);
    let v1 = f.solve(&m, None, 0).unwrap();
    assert_eq!(nodes(&v1, "a", "s"), ["atlas"]);
    f.roster.machines.get_mut("atlas").unwrap().labels.clear();
    let v2 = f.solve(&m, Some(&v1), 0).unwrap();
    assert_eq!(nodes(&v2, "a", "s"), ["zeta"]);
    assert_eq!(v2.apps["a"].roles["s"].epoch, 1, "holder change bumps epoch");
}

const CONTROL: &str = r#"name = "a"
[roles.s]
place = { count = 1, prefer = ["label:always-on"] }
failover = "control"
"#;

#[test]
fn solve_fails_over_control_role_only_after_failover_after() {
    let mut f = Fleet::new(&[("atlas", &["always-on"]), ("forge", &[])]);
    let m = apps(&[(CONTROL, "t")]);
    let v1 = f.solve(&m, None, 0).unwrap();
    assert_eq!(nodes(&v1, "a", "s"), ["atlas"]);
    f.take_down("atlas", 1_000);
    let early = f.solve(&m, Some(&v1), 1_000 + 119_000).unwrap();
    assert_eq!(nodes(&early, "a", "s"), ["atlas"], "119 s: stays");
    let late = f.solve(&m, Some(&v1), 1_000 + 121_000).unwrap();
    assert_eq!(nodes(&late, "a", "s"), ["forge"], "121 s: excluded, forge takes it");
}

#[test]
fn queue_host_never_fails_over_in_solve() {
    let mut f = design_fleet();
    f.add("zeus", &["always-on"], &["apps"]);
    let m = apps(&[(BEADS, "t")]);
    let v1 = f.solve(&m, None, 0).unwrap();
    f.take_down("atlas", 0);
    let v2 = f.solve(&m, Some(&v1), 10 * DEFAULT_FAILOVER_AFTER_MS).unwrap();
    assert_eq!(nodes(&v2, "beads-fleet", "server"), ["atlas"], "queue host → failover none");
}

#[test]
fn down_nodes_are_not_new_holders() {
    let mut f = Fleet::new(&[("atlas", &["always-on"]), ("forge", &[])]);
    f.take_down("atlas", 0);
    let p = f.solve(&apps(&[(CONTROL, "t")]), None, 0).unwrap();
    assert_eq!(nodes(&p, "a", "s"), ["forge"]);
}

#[test]
fn every_with_zero_matches_is_no_candidate_and_app_not_half_placed() {
    let f = Fleet::new(&[("atlas", &["always-on"])]);
    let err = f.solve(&apps(&[(BEADS, "t")]), None, 0).unwrap_err();
    assert_eq!(err.len(), 1);
    assert_eq!((err[0].app.as_str(), err[0].role.as_str(), err[0].reason.as_str()), ("beads-fleet", "worker", NO_CANDIDATE));
    assert!(err[0].detail.contains("label:agents"), "{}", err[0].detail);
}

#[test]
fn count_unmet_and_no_candidate() {
    let f = Fleet::new(&[("a1", &["x"]), ("a2", &[])]);
    let three = apps(&[(r#"name = "a"
[roles.s]
place = { count = 3, where = ["label:x"] }"#, "t")]);
    let err = f.solve(&three, None, 0).unwrap_err();
    assert_eq!(err[0].reason, COUNT_UNMET);
    let none = apps(&[(r#"name = "a"
[roles.s]
place = { count = 1, where = ["label:gpu-box"] }"#, "t")]);
    assert_eq!(f.solve(&none, None, 0).unwrap_err()[0].reason, NO_CANDIDATE);
}

/// GH #5: a label no machine of the roster carries names the enrolled machines;
/// a label that exists (but on no eligible machine) does not get the hint.
#[test]
fn no_candidate_for_a_label_nobody_has_lists_the_roster() {
    let gpu = apps(&[(r#"name = "a"
[roles.s]
place = { count = 1, where = ["label:gpu-box"] }"#, "t")]);
    let f = Fleet::new(&[("a1", &["x"]), ("a2", &[])]);
    let err = f.solve(&gpu, None, 0).unwrap_err();
    assert_eq!(err[0].reason, NO_CANDIDATE);
    assert!(err[0].detail.ends_with("where [label:gpu-box] (no machine in the roster has that label; enrolled: a1, a2)"), "{}", err[0].detail);
    let err = Fleet::new(&[]).solve(&gpu, None, 0).unwrap_err();
    assert!(err[0].detail.contains("(no machine in the roster has that label; enrolled: none)"), "{}", err[0].detail);
    // the label exists, but only on an old daemon: the cap is the reason, not the label
    let mut f = Fleet::new(&[("a1", &[])]);
    f.add("old", &["gpu-box"], &["fleet"]);
    let err = f.solve(&gpu, None, 0).unwrap_err();
    assert!(err[0].detail.contains("no apps cap: old") && !err[0].detail.contains("no machine in the roster has that label"), "{}", err[0].detail);
    // the every-role path too
    let every = apps(&[(r#"name = "a"
[roles.w]
place = { every = true, where = ["label:agents"] }"#, "t")]);
    let err = Fleet::new(&[("a1", &[])]).solve(&every, None, 0).unwrap_err();
    assert!(err[0].detail.contains("every: no machine matches where [label:agents] (no machine in the roster has that label; enrolled: a1)"), "{}", err[0].detail);
}

#[test]
fn one_bad_app_fails_the_solve_but_names_only_itself() {
    let f = design_fleet();
    let bad = r#"name = "zz"
[roles.s]
place = { count = 1, where = ["label:nowhere"] }"#;
    let err = f.solve(&apps(&[(BEADS, "t"), (bad, "u")]), None, 0).unwrap_err();
    assert_eq!(err.iter().map(|e| e.app.as_str()).collect::<Vec<_>>(), ["zz"]);
}

#[test]
fn bad_selector_is_a_place_error() {
    let f = design_fleet();
    let err = f.solve(&apps(&[(r#"name = "a"
[roles.s]
place = { count = 1, where = ["lable:x"] }"#, "t")]), None, 0).unwrap_err();
    assert_eq!(err[0].reason, NO_CANDIDATE);
    assert!(err[0].detail.contains("lable:x"));
}

#[test]
fn old_daemon_without_apps_cap_never_chosen() {
    let mut f = Fleet::new(&[("forge", &["agents"]), ("mac-studio", &["agents"])]);
    f.add("atlas", &["always-on"], &["fleet"]); // old daemon: no `apps`
    f.add("omarchy", &["agents"], &["fleet"]);
    let p = f.solve(&apps(&[(BEADS, "t")]), None, 0).unwrap();
    assert_eq!(nodes(&p, "beads-fleet", "server"), ["forge"], "atlas preferred but old");
    assert_eq!(nodes(&p, "beads-fleet", "worker"), ["mac-studio"], "omarchy old: no worker there");
    // forge holds the server, atlas has no facts at all → no worker anywhere.
    let mut f2 = Fleet::new(&[("forge", &["agents"]), ("atlas", &["agents"])]);
    f2.facts.remove("atlas");
    let err = f2.solve(&apps(&[(BEADS, "t")]), None, 0).unwrap_err();
    assert_eq!((err[0].role.as_str(), err[0].reason.as_str()), ("worker", NO_CANDIDATE));
    assert!(err[0].detail.contains("no apps cap: atlas"), "{}", err[0].detail);
}

#[test]
fn prefer_then_load_then_name() {
    let f = Fleet::new(&[("a", &[]), ("b", &["fast"]), ("c", &["fast"])]);
    let m = apps(&[
        (r#"name = "one"
[roles.s]
place = { count = 1, prefer = ["label:fast"] }"#, "t"),
        (r#"name = "two"
[roles.s]
place = { count = 2, prefer = ["label:fast"] }"#, "t"),
    ]);
    let p = f.solve(&m, None, 0).unwrap();
    assert_eq!(nodes(&p, "one", "s"), ["b"], "prefer, then name");
    assert_eq!(nodes(&p, "two", "s"), ["c", "b"], "prefer, then fewest instances (b has one)");
}

#[test]
fn every_role_ordered_by_prefer_then_name() {
    let f = Fleet::new(&[("a", &["w"]), ("b", &["w", "gpu"]), ("c", &["w"])]);
    let p = f.solve(&apps(&[(r#"name = "x"
[roles.w]
place = { every = true, where = ["label:w"], prefer = ["label:gpu"] }"#, "t")]), None, 0).unwrap();
    assert_eq!(nodes(&p, "x", "w"), ["b", "a", "c"]);
}

#[test]
fn identical_inputs_identical_bytes() {
    let f = design_fleet();
    let m = apps(&[(BEADS, "t"), (CONTROL, "u")]);
    let a = bytes(&f.solve(&m, None, 5).unwrap());
    let b = bytes(&f.solve(&m, None, 5).unwrap());
    assert_eq!(a, b);
    // Rebuilt from scratch in another insertion order: same bytes.
    let mut g = Fleet::new(&[("mac-studio", &["agents"]), ("omarchy", &["agents"]), ("forge", &["agents"]), ("atlas", &["always-on"])]);
    g.reachable = f.reachable.clone();
    assert_eq!(bytes(&g.solve(&m, None, 5).unwrap()), a);
    // Re-solving on its own output is a fixed point.
    let p = f.solve(&m, None, 5).unwrap();
    assert_eq!(bytes(&f.solve(&m, Some(&p), 6).unwrap()), a);
}

#[test]
fn needs_go_through_need_supported_on_default_fabric() {
    // No network.toml: every node is on the legacy `default` relay-mac fabric,
    // and every built-in link carries every need in v1.
    let f = design_fleet();
    assert!(f.solve(&apps(&[(BEADS, "t")]), None, 0).is_ok());
    assert!(placement::need_supported(mmux_fleet::Need::Stream, "relay-mac"));
}

#[test]
fn solve_keeps_fence_and_bundle_overrides() {
    let f = design_fleet();
    let m = apps(&[(BEADS, "t")]);
    let v1 = f.solve(&m, None, 0).unwrap();
    let mut fenced = placement::fence(&v1, "beads-fleet", "server", "atlas");
    fenced.apps.get_mut("beads-fleet").unwrap().bundle_by_node.insert("forge".into(), "canary".into());
    fenced.apps.get_mut("beads-fleet").unwrap().bundle_by_node.insert("gone".into(), "x".into());
    let again = f.solve(&m, Some(&fenced), 0).unwrap();
    let rp = &again.apps["beads-fleet"].roles["server"];
    assert_eq!((rp.epoch, rp.committed), (1, false), "solve never commits a fence");
    assert_eq!(again.apps["beads-fleet"].bundle_by_node, BTreeMap::from([("forge".to_owned(), "canary".to_owned())]));
}

// ------------------------------------------------------------------ failover rule

#[test]
fn failover_due_table() {
    let after = DEFAULT_FAILOVER_AFTER_MS;
    let held = rp(&["atlas"]);
    let fenced = RolePlacement { committed: false, ..rp(&["atlas"]) };
    let t0 = 1_000_000;
    type Row<'a> = (&'a RolePlacement, Option<u64>, u64, Failover, bool, &'a str);
    let table: &[Row<'_>] = &[
        (&held, Some(t0), t0 + 119_000, Failover::Control, false, "119 s"),
        (&held, Some(t0), t0 + 120_000, Failover::Control, true, "120 s"),
        (&held, Some(t0), t0 + 121_000, Failover::Control, true, "121 s"),
        (&held, Some(t0), t0 + 10 * after, Failover::None, false, "none never"),
        (&held, Some(t0), t0 + 10 * after, Failover::App, false, "app never"),
        (&held, None, t0 + 10 * after, Failover::Control, false, "holder up"),
        (&fenced, Some(t0), t0 + 10 * after, Failover::Control, false, "fence already in flight"),
        (&held, Some(t0 + 5), t0, Failover::Control, false, "clock skew: since > now"),
    ];
    for (r, since, now, fo, want, why) in table {
        assert_eq!(placement::failover_due(r, *since, *now, after, *fo), *want, "{why}");
    }
}

#[test]
fn failover_after_parses_role_durations() {
    let m = manifest("name = \"a\"\n[roles.s]\nfailover_after = \"90s\"\n[roles.t]\n[roles.u]\nfailover_after = \"2m\"\n");
    assert_eq!(placement::failover_after_ms(&m.roles["s"]), 90_000);
    assert_eq!(placement::failover_after_ms(&m.roles["t"]), DEFAULT_FAILOVER_AFTER_MS);
    assert_eq!(placement::failover_after_ms(&m.roles["u"]), 120_000);
}

#[test]
fn fence_then_commit_epochs() {
    let p = one_role("s", RolePlacement { epoch: 4, ..rp(&["atlas"]) });
    let v1 = placement::fence(&p, "a", "s", "forge");
    let r1 = &v1.apps["a"].roles["s"];
    assert_eq!((r1.nodes.as_slice(), r1.epoch, r1.committed), (&["forge".to_owned()][..], 5, false));
    assert!(placement::resolve(&v1, "a", "s", "forge").is_empty(), "fenced routes nowhere");
    assert_eq!(placement::resolve_checked(&v1, "a", "s", "forge"), Err(reason::PLACEMENT_FROZEN));
    let v2 = placement::commit(&v1, "a", "s");
    let r2 = &v2.apps["a"].roles["s"];
    assert_eq!((r2.epoch, r2.committed), (5, true));
    assert_eq!(placement::resolve_checked(&v2, "a", "s", "atlas"), Ok(vec!["forge".to_owned()]));
    assert_eq!(placement::fence(&p, "a", "nope", "x"), p, "unknown role unchanged");
    assert_eq!(placement::commit(&p, "zz", "s"), p);
}

// ------------------------------------------------------------------ resolution

#[test]
fn resolve_own_node_first_and_checked_reasons() {
    let p = one_role("w", rp(&["forge", "omarchy", "mac-studio"]));
    assert_eq!(placement::resolve(&p, "a", "w", "omarchy"), ["omarchy", "forge", "mac-studio"]);
    assert_eq!(placement::resolve(&p, "a", "w", "atlas"), ["forge", "omarchy", "mac-studio"]);
    assert_eq!(placement::resolve_checked(&p, "a", "w", "mac-studio").unwrap(), ["mac-studio", "forge", "omarchy"]);
    assert_eq!(placement::resolve_checked(&p, "a", "nope", "x"), Err(reason::NO_INSTANCE));
    assert_eq!(placement::resolve_checked(&p, "b", "w", "x"), Err(reason::NO_INSTANCE));
    let empty = one_role("w", rp(&[]));
    assert_eq!(placement::resolve_checked(&empty, "a", "w", "x"), Err(reason::NO_INSTANCE));
}

#[test]
fn holder_highest_epoch_then_lowest_name() {
    let p = one_role("s", rp(&["atlas", "forge", "omarchy"]));
    let ann = |v: &[(&str, u64)]| v.iter().map(|(n, e)| ((*n).to_owned(), *e)).collect::<Vec<_>>();
    assert_eq!(placement::holder(&p, "a", "s", &ann(&[("atlas", 3), ("forge", 7), ("omarchy", 5)])).as_deref(), Some("forge"));
    assert_eq!(placement::holder(&p, "a", "s", &ann(&[("omarchy", 7), ("forge", 7), ("atlas", 2)])).as_deref(), Some("forge"), "tie → lower name");
    assert_eq!(placement::holder(&p, "a", "s", &ann(&[("intruder", 99), ("omarchy", 1)])).as_deref(), Some("omarchy"), "unplaced nodes ignored");
    assert_eq!(placement::holder(&p, "a", "s", &[]), None);
    assert_eq!(placement::holder(&p, "a", "zz", &ann(&[("atlas", 1)])), None);
}
