//! f43 (from f39): the `[talk]` denial hint names the sender as it was
//! evaluated. fleet-health runs `reporter` on every node, the Mac included; a
//! Mac UI request to `board` that no rule allows must suggest `mac -> board`,
//! not `reporter -> board` (the first role the Mac happens to host).

use mmux_fleet::{
    talk::{builtin_rules, compile_talk},
    AppManifest, AppPlacement, FleetPolicy, Machine, MsgCtx, Placement, Role, RolePlacement, Roster,
};
use mmux_proto::fleet::reason;

fn fleet_health() -> AppManifest {
    AppManifest {
        name: "fleet-health".into(),
        version: "0.1.0".into(),
        roles: [("reporter".to_owned(), Role::default()), ("board".to_owned(), Role::default())].into(),
        talk: [("reporter -> board".to_owned(), vec!["topic:health.report".to_owned()])].into(),
        ..Default::default()
    }
}

fn rp(nodes: &[&str]) -> RolePlacement { RolePlacement { nodes: nodes.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() } }

/// reporter everywhere (the Mac `studio` too), board on atlas.
fn placement(reporter_on_mac: bool) -> Placement {
    let reporters: &[&str] = if reporter_on_mac { &["studio", "atlas", "forge"] } else { &["atlas", "forge"] };
    let app = AppPlacement { roles: [("reporter".to_owned(), rp(reporters)), ("board".to_owned(), rp(&["atlas"]))].into(), ..Default::default() };
    Placement { apps: [("fleet-health".to_owned(), app)].into(), ..Default::default() }
}

fn roster() -> Roster {
    let m = |control| Machine { control, ..Default::default() };
    Roster { machines: [("studio", true), ("atlas", false), ("forge", false)].iter().map(|(n, c)| ((*n).to_owned(), m(*c))).collect(), ..Default::default() }
}

fn policy() -> FleetPolicy {
    let mut rules = builtin_rules(true);
    rules.extend(compile_talk(&fleet_health()));
    FleetPolicy { rules, ..Default::default() }
}

fn ctx(from: &str, to: &str, topic: &str) -> MsgCtx { MsgCtx { app: "fleet-health".into(), from: from.into(), to: to.into(), topic: topic.into() } }

#[test]
fn mac_ui_request_hint_names_mac_even_when_the_mac_hosts_a_role() {
    let p = policy();
    let d = p.allows(&ctx("studio", "atlas", "health.get"), &placement(true), &roster());
    assert!(!d.allow);
    assert_eq!(d.reason, reason::DENIED);
    let hint = d.hint.unwrap();
    assert!(hint.starts_with("[talk] \"mac -> board\" = [\"topic:health.get\"] in fleet-health's app.toml"), "{hint}");
    // the role line is offered only as the alternative for a service on the Mac
    assert!(hint.contains("if a reporter service on studio sent it: \"reporter -> board\""), "{hint}");
    // the suggested line really allows the request
    let mut m = fleet_health();
    m.talk.insert("mac -> board".into(), vec!["topic:health.get".into()]);
    let fixed = FleetPolicy { rules: compile_talk(&m), ..Default::default() };
    assert!(fixed.allows(&ctx("studio", "atlas", "health.get"), &placement(true), &roster()).allow);
}

#[test]
fn mac_without_roles_gets_the_plain_mac_line() {
    let d = policy().allows(&ctx("studio", "atlas", "health.get"), &placement(false), &roster());
    assert_eq!(d.hint.as_deref(), Some("[talk] \"mac -> board\" = [\"topic:health.get\"] in fleet-health's app.toml"));
}

#[test]
fn a_role_sender_off_the_mac_keeps_its_role_line() {
    let d = policy().allows(&ctx("forge", "atlas", "health.get"), &placement(true), &roster());
    assert_eq!(d.hint.as_deref(), Some("[talk] \"reporter -> board\" = [\"topic:health.get\"] in fleet-health's app.toml"));
}
