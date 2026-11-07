//! network.toml, topology, paths and the route table (CONTRACTS §6.5, §6.6, §9.8; bead f05).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mmux_fleet::{
    network::{self, format_path, HubRef, NoRoute},
    route::{self, RouteTable},
    AppPlacement, AuthKind, Machine, NetworkConfig, NextHop, Placement, RolePlacement, Roster, Topology,
};
use mmux_proto::fleet::reason;

fn fixtures() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/network") }

fn design() -> NetworkConfig {
    let text = std::fs::read_to_string(fixtures().join("design.toml")).unwrap();
    network::parse(&text).unwrap_or_else(|d| panic!("design.toml must validate: {d:?}"))
}

fn machine(labels: &[&str], control: bool) -> Machine {
    Machine { labels: labels.iter().map(|s| s.to_string()).collect(), control, ..Default::default() }
}

fn roster() -> Roster {
    let mut machines = BTreeMap::new();
    machines.insert("mac".to_string(), machine(&[], true));
    machines.insert("omarchy".to_string(), machine(&["home"], false));
    machines.insert("mac-studio".to_string(), machine(&[], false));
    machines.insert("mbp1".to_string(), machine(&[], false));
    machines.insert("devbox-7".to_string(), machine(&["devbox"], false));
    machines.insert("devbox-8".to_string(), machine(&["devbox", "gpu"], false));
    machines.insert("beads-hub".to_string(), machine(&[], false));
    machines.insert("laptop".to_string(), machine(&[], false));
    Roster { fleet: String::new(), machines }
}

fn topo() -> Topology { Topology::build(&design(), &roster()) }

fn set(xs: &[&str]) -> BTreeSet<String> { xs.iter().map(|s| s.to_string()).collect() }

fn path_str(t: &Topology, a: &str, b: &str) -> String { format_path(&t.path(a, b).unwrap(), None) }

fn placement(roles: &[(&str, &[&str])]) -> Placement {
    let roles = roles
        .iter()
        .map(|(r, nodes)| (r.to_string(), RolePlacement { nodes: nodes.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true }))
        .collect();
    let mut apps = BTreeMap::new();
    apps.insert("beads-fleet".to_string(), AppPlacement { bundle: "t".into(), roles, ..Default::default() });
    Placement { frozen_ms: 0, apps }
}

fn hop(fabric: &str, gw: Option<&str>) -> NextHop { NextHop { fabric: fabric.into(), via_gateway: gw.map(str::to_owned) } }

// ------------------------------------------------------------------ topology

#[test]
fn design_fixture_membership_links_gateways() {
    let cfg = design();
    assert_eq!(cfg.fabric.len(), 2);
    assert_eq!(cfg.fabric[0].auth.kind, AuthKind::Token);
    let t = topo();
    assert_eq!(t.fabrics_of("devbox-7"), ["devboxes"], "label:devbox selects devbox-7");
    assert_eq!(t.fabrics_of("devbox-8"), ["devboxes"]);
    assert_eq!(t.fabrics_of("omarchy"), ["home"], "named member; the tailscale link is reach, not membership");
    assert_eq!(t.fabrics_of("beads-hub"), ["devboxes"], "a hub node is a member of its fabric");
    assert_eq!(t.fabrics_of("mac"), ["devboxes", "home"], "the gateway is in both, declaration order");
    assert!(t.fabrics_of("laptop").is_empty());
    assert_eq!(t.members("home"), set(&["mac", "mac-studio", "mbp1", "omarchy"]));

    // omarchy: links = ["tailscale", "relay-mac"] → tailscale (devboxes) first, then home.
    let links = t.links_for("omarchy");
    assert_eq!(links.len(), 2, "{links:?}");
    assert_eq!((links[0].fabric.as_str(), links[0].link.as_str(), links[0].order), ("devboxes", "tailscale", 0));
    assert_eq!(links[0].driver.as_deref(), Some("ws"));
    assert_eq!(links[0].url.as_deref(), Some("wss://beads-hub.ts.net:8443/bus"));
    assert_eq!(links[0].auth.env.as_deref(), Some("DEVBOX_IDENTITY_TOKEN"), "auth comes from the fabric");
    assert_eq!(links[0].heartbeat_ms, 15_000);
    assert_eq!((links[1].fabric.as_str(), links[1].link.as_str(), links[1].order), ("home", "relay-mac", 1));
    assert_eq!(links[1].url, None);

    let d7 = t.links_for("devbox-7");
    assert_eq!(d7.len(), 1);
    assert_eq!((d7[0].link.as_str(), d7[0].url.as_deref()), ("ws", Some("wss://mmux-hub.dev.internal/bus")));
    assert_eq!(d7[0].driver, None);

    assert_eq!(t.gateways(), vec![("mac".to_string(), vec!["home".to_string(), "devboxes".to_string()])]);
    assert!(t.is_gateway_between("mac", "home", "devboxes"));
    assert!(t.is_gateway_between("mac", "devboxes", "home"));
    assert!(!t.is_gateway_between("omarchy", "home", "devboxes"));
    assert!(!t.is_gateway_between("mac", "home", "home"));

    assert_eq!(t.hub_of("home"), Some(HubRef { node: Some("mac".into()), url: None, mac: true }));
    assert_eq!(
        t.hub_of("devboxes"),
        Some(HubRef { node: Some("beads-hub".into()), url: Some("wss://mmux-hub.dev.internal/bus".into()), mac: false })
    );
    assert_eq!(t.hub_of("nope"), None);
    assert!(t.nodes().contains("devbox-8") && !t.nodes().contains("laptop"));
}

#[test]
fn membership_follows_roster_labels() {
    let r = roster().set_labels("laptop", set(&["devbox"]));
    let t = Topology::build(&design(), &r);
    assert_eq!(t.fabrics_of("laptop"), ["devboxes"], "relabelled machine joins the fabric");
    let r = roster().set_labels("devbox-7", set(&[]));
    assert!(Topology::build(&design(), &r).fabrics_of("devbox-7").is_empty());
}

// ------------------------------------------------------------------ paths

#[test]
fn path_across_the_mac_gateway() {
    let t = topo();
    let hops = t.path("omarchy", "beads-hub").unwrap();
    assert_eq!(format_path(&hops, None), "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops");
    assert_eq!(format_path(&hops, Some(61)), "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms");
    assert_eq!(hops.first().unwrap().fabric, "home");
    assert_eq!(hops.last().unwrap().fabric, "devboxes");
    assert_eq!(hops.last().unwrap().via, "");

    assert_eq!(path_str(&t, "devbox-7", "beads-hub"), "devbox-7 ─ws→ beads-hub   1 hop");
    assert_eq!(path_str(&t, "devbox-7", "devbox-8"), "devbox-7 ─ws→ beads-hub ─ws→ devbox-8   2 hops");
    assert_eq!(path_str(&t, "omarchy", "mbp1"), "omarchy ─relay-mac→ mac ─relay-mac→ mbp1   2 hops");
    assert_eq!(path_str(&t, "omarchy", "mac"), "omarchy ─relay-mac→ mac   1 hop");
    assert_eq!(path_str(&t, "omarchy", "devbox-7"), "omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub ─ws→ devbox-7   3 hops");
    assert_eq!(path_str(&t, "devbox-7", "omarchy"), "devbox-7 ─ws→ beads-hub ─ws→ mac ─gateway→ mac ─relay-mac→ omarchy   3 hops");
    assert_eq!(path_str(&t, "mbp1", "mbp1"), "mbp1   0 hops");
    assert_eq!(format_path(&[], None), "");
}

#[test]
fn unreachable_fabric_is_no_route() {
    let text = format!(
        "{}\n[[fabric]]\nname = \"island\"\nmachines = [\"laptop\"]\nlink = \"ws\"\nhub = \"laptop\"\n\n[[hub]]\nfabric = \"island\"\non = \"laptop\"\nlisten = \"wss://0.0.0.0:9443/bus\"\n",
        std::fs::read_to_string(fixtures().join("design.toml")).unwrap()
    );
    let cfg = network::parse(&text).unwrap();
    let t = Topology::build(&cfg, &roster());
    assert_eq!(t.fabrics_of("laptop"), ["island"]);
    assert_eq!(t.path("omarchy", "laptop"), Err(NoRoute { from: "omarchy".into(), to: "laptop".into() }));
    assert!(t.path("laptop", "devbox-7").is_err());
    assert!(t.path("omarchy", "ghost").is_err(), "unknown node");
    let table = RouteTable::build(&t, &placement(&[("server", &["laptop"])]), "omarchy");
    assert_eq!(route::next(&table, "laptop", "beads-fleet"), Err(reason::NO_ROUTE));
    assert_eq!(route::next(&table, "role:beads-fleet/server", "beads-fleet"), Err(reason::NO_ROUTE));
}

/// Fabrics f-a … f-d; `a1` in f-a, `c1` in f-c, `d1` in f-d.
fn chain_config(gateways: &[(&str, &[&str])]) -> Topology {
    let mut text = String::new();
    for (f, m) in [("f-a", "a1"), ("f-b", "b1"), ("f-c", "c1"), ("f-d", "d1")] {
        text += &format!("[[fabric]]\nname = \"{f}\"\nmachines = [\"{m}\"]\nlink = \"ws\"\nhub = \"hub-{f}\"\n\n");
        text += &format!("[[hub]]\nfabric = \"{f}\"\non = \"hub-{f}\"\nlisten = \"wss://0.0.0.0:8443/bus\"\n\n");
    }
    for (on, fabs) in gateways {
        let list = fabs.iter().map(|f| format!("\"{f}\"")).collect::<Vec<_>>().join(", ");
        text += &format!("[[gateway]]\non = \"{on}\"\nfabrics = [{list}]\n\n");
    }
    let cfg = network::parse(&text).unwrap_or_else(|d| panic!("{d:?}\n{text}"));
    Topology::build(&cfg, &Roster::default())
}

fn gateways_on(t: &Topology, a: &str, b: &str) -> Vec<String> {
    t.path(a, b).unwrap().into_iter().filter(|h| h.via == "gateway").map(|h| h.node).collect()
}

#[test]
fn chained_gateways_pick_the_shortest_path_ties_by_name() {
    // Three fabrics chained by two gateways: the only path uses both.
    let t = chain_config(&[("gw-ab", &["f-a", "f-b"]), ("gw-bc", &["f-b", "f-c"])]);
    assert_eq!(gateways_on(&t, "a1", "c1"), ["gw-ab", "gw-bc"]);
    assert_eq!(
        path_str(&t, "a1", "c1"),
        "a1 ─ws→ hub-f-a ─ws→ gw-ab ─gateway→ gw-ab ─ws→ hub-f-b ─ws→ gw-bc ─gateway→ gw-bc ─ws→ hub-f-c ─ws→ c1   6 hops"
    );

    // Add two direct a↔c gateways: one gateway beats two; between the two, the lower name.
    let t = chain_config(&[("gw-ab", &["f-a", "f-b"]), ("gw-bc", &["f-b", "f-c"]), ("gw-z", &["f-a", "f-c"]), ("gw-y", &["f-c", "f-a"])]);
    assert_eq!(gateways_on(&t, "a1", "c1"), ["gw-y"]);
    assert_eq!(gateways_on(&t, "c1", "a1"), ["gw-y"]);
    let table = RouteTable::build(&t, &Placement::default(), "a1");
    assert_eq!(route::next(&table, "c1", ""), Ok(hop("f-a", Some("gw-y"))));

    // Two 2-gateway paths a→d: via f-b (gateway names g-9…) or via f-c (g-0…): fabric name breaks the tie first.
    let t = chain_config(&[("g-9", &["f-a", "f-b"]), ("g-8", &["f-b", "f-d"]), ("g-0", &["f-a", "f-c"]), ("g-1", &["f-c", "f-d"])]);
    assert_eq!(gateways_on(&t, "a1", "d1"), ["g-9", "g-8"]);
}

// ------------------------------------------------------------------ route table

#[test]
fn next_prefers_links_order_and_skips_down_fabrics() {
    let t = topo();
    let p = placement(&[("server", &["devbox-7"]), ("worker", &["mbp1", "devbox-8"]), ("ghost", &[])]);
    let mut table = RouteTable::build(&t, &p, "omarchy");
    assert_eq!(table.fabrics(), ["devboxes", "home"], "tailscale first");

    // No link status yet: links order.
    assert_eq!(route::next(&table, "devbox-7", "beads-fleet"), Ok(hop("devboxes", None)));
    // tailscale up → straight onto devboxes.
    table.reachable_fabrics(&set(&["devboxes", "home"]));
    assert_eq!(route::next(&table, "devbox-7", "beads-fleet"), Ok(hop("devboxes", None)));
    assert_eq!(route::next(&table, "role:beads-fleet/server", "beads-fleet"), Ok(hop("devboxes", None)));
    assert_eq!(route::next(&table, "role:server", "beads-fleet"), Ok(hop("devboxes", None)), "role of the message's app");
    // tailscale down → home, through the Mac gateway.
    table.reachable_fabrics(&set(&["home"]));
    assert_eq!(route::next(&table, "devbox-7", "beads-fleet"), Ok(hop("home", Some("mac"))));
    assert_eq!(route::next(&table, "role:beads-fleet/server", "beads-fleet"), Ok(hop("home", Some("mac"))));
    assert_eq!(route::next(&table, "mac", "beads-fleet"), Ok(hop("home", None)));
    assert_eq!(route::next(&table, "mbp1", ""), Ok(hop("home", None)));
    // Everything down: still a fabric (durable messages wait in its queue).
    table.reachable_fabrics(&BTreeSet::new());
    assert_eq!(route::next(&table, "devbox-7", "beads-fleet"), Ok(hop("devboxes", None)));

    // Roles: placement order, first instance with an up route.
    table.reachable_fabrics(&set(&["devboxes"]));
    assert_eq!(route::next(&table, "role:beads-fleet/worker", "beads-fleet"), Ok(hop("devboxes", Some("mac"))), "mbp1 comes first; reached through the Mac gateway");
    table.reachable_fabrics(&set(&["home"]));
    assert_eq!(route::next(&table, "role:beads-fleet/worker", "beads-fleet"), Ok(hop("home", None)));
    assert_eq!(route::next(&table, "role:beads-fleet/ghost", "beads-fleet"), Err(reason::NO_INSTANCE));
    assert_eq!(route::next(&table, "role:beads-fleet/nope", "beads-fleet"), Err(reason::NO_INSTANCE));
    assert_eq!(route::next(&table, "role:other/server", "beads-fleet"), Err(reason::NO_INSTANCE));
    assert_eq!(route::next(&table, "ghost-node", "beads-fleet"), Err(reason::NO_ROUTE));

    // From a devbox: the Mac is a member of devboxes (gateway), so direct.
    let table = RouteTable::build(&t, &p, "devbox-7");
    assert_eq!(route::next(&table, "mac", ""), Ok(hop("devboxes", None)));
    assert_eq!(route::next(&table, "omarchy", ""), Ok(hop("devboxes", Some("mac"))));
}

#[test]
fn role_target_resolves_through_placement_own_node_first() {
    let t = topo();
    // worker on devbox-8 and mbp1; from mbp1 the own instance comes first (home).
    let p = placement(&[("worker", &["devbox-8", "mbp1"])]);
    let table = RouteTable::build(&t, &p, "mbp1");
    assert_eq!(route::next(&table, "role:beads-fleet/worker", "beads-fleet"), Ok(hop("home", None)));
    // from omarchy (links order: devboxes first) devbox-8 is first in placement → devboxes.
    let table = RouteTable::build(&t, &p, "omarchy");
    assert_eq!(route::next(&table, "role:beads-fleet/worker", "beads-fleet"), Ok(hop("devboxes", None)));
    // A fenced (uncommitted) role routes nowhere.
    let mut fenced = p.clone();
    fenced.apps.get_mut("beads-fleet").unwrap().roles.get_mut("worker").unwrap().committed = false;
    let table = RouteTable::build(&t, &fenced, "omarchy");
    assert_eq!(route::next(&table, "role:beads-fleet/worker", "beads-fleet"), Err(reason::NO_INSTANCE));
}

#[test]
fn no_fabrics_means_the_legacy_default_relay() {
    let t = Topology::build(&NetworkConfig::default(), &roster());
    let table = RouteTable::build(&t, &placement(&[("server", &["devbox-7"])]), "omarchy");
    assert_eq!(route::next(&table, "devbox-7", ""), Ok(hop(network::DEFAULT_FABRIC, None)));
    assert_eq!(route::next(&table, "role:beads-fleet/server", "beads-fleet"), Ok(hop("default", None)));
    assert_eq!(route::next(&table, "role:beads-fleet/x", "beads-fleet"), Err(reason::NO_INSTANCE));
    assert_eq!(network::parse("").unwrap(), NetworkConfig::default());
}

// ------------------------------------------------------------------ validation

#[test]
fn invalid_configs_report_line_and_col() {
    let dir = fixtures().join("invalid");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    assert!(files.len() >= 15, "only {} invalid fixtures", files.len());
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        let header = text.lines().next().unwrap().strip_prefix("# expect: ").unwrap_or_else(|| panic!("{f:?}: no `# expect:` header"));
        let (pos, want) = header.split_once(' ').unwrap_or((header, ""));
        let (line, col) = pos.split_once(':').unwrap();
        let (line, col): (u32, u32) = (line.parse().unwrap(), col.parse().unwrap());
        let diags = network::parse(&text).expect_err(&format!("{f:?} must be rejected"));
        assert!(
            diags.iter().any(|d| d.line == line && d.col == col && d.msg.contains(want.trim())),
            "{}: want {line}:{col} containing {want:?}, got {:#?}",
            f.file_name().unwrap().to_string_lossy(),
            diags
        );
    }
}

#[test]
fn every_problem_is_reported_and_the_valid_parts_parse() {
    let text = "[[fabric]]\nname = \"a\"\nlink = \"carrier-pigeon\"\nhub = \"mac\"\nheartbeat = \"0s\"\n\n[[gateway]]\non = \"mac\"\nfabrics = [\"a\", \"a\"]\n";
    let diags = network::parse(text).unwrap_err();
    let lines: Vec<u32> = diags.iter().map(|d| d.line).collect();
    assert!(lines.contains(&3) && lines.contains(&5) && lines.contains(&9), "{diags:#?}");
    assert!(diags.iter().all(|d| d.line > 0 && d.col > 0), "{diags:#?}");

    // A custom driver and node hub validate; plans carry them.
    let ok = "[[driver]]\nname = \"pipe\"\nexec = [\"./pipe\"]\nsha256 = \"".to_string()
        + &"ab".repeat(32)
        + "\"\n\n[[fabric]]\nname = \"lab\"\nmachines = [\"label:lab\", \"!label:retired\", \"node:x\"]\nlink = \"pipe\"\nhub = \"box\"\nheartbeat = \"500ms\"\nproxy = \"env\"\nhub_pin = \"sha256:"
        + &"0f".repeat(16)
        + "\"\n\n[[hub]]\nfabric = \"lab\"\non = \"box\"\nlisten = \"wss://0.0.0.0:8443/bus\"\ntls = { cert = \"c.pem\", key = \"k.pem\" }\n";
    let cfg = network::parse(&ok).unwrap_or_else(|d| panic!("{d:#?}"));
    let mut r = roster();
    r.machines.insert("labby".into(), machine(&["lab"], false));
    r.machines.insert("old".into(), machine(&["lab", "retired"], false));
    let t = Topology::build(&cfg, &r);
    assert_eq!(t.members("lab"), set(&["box", "labby", "x"]), "negation excludes, hub joins");
    let p = &t.links_for("labby")[0];
    assert_eq!((p.link.as_str(), p.driver.as_deref(), p.heartbeat_ms, p.proxy.as_deref()), ("pipe", Some("pipe"), 500, Some("env")));
    assert_eq!(t.hub_of("lab"), Some(HubRef { node: Some("box".into()), url: None, mac: false }));
    assert_eq!(path_str(&t, "labby", "x"), "labby ─pipe→ box ─pipe→ x   2 hops");
}
