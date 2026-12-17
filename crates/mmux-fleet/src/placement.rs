//! Placement solver, role resolution and the failover rule (CONTRACTS §6.2,
//! §9.5, §9.6; bead f06). Pure: `now_ms` args, no clock reads.
//!
//! [`resolve`] is real in f01 (the skeleton routes `role:` targets with it).

use std::collections::{BTreeMap, BTreeSet};

use mmux_proto::{fleet::reason, handshake::caps};

use crate::{
    network,
    selector::Candidate,
    types::{AppManifest, AppPlacement, Facts, Failover, Need, Placement, Role, RolePlacement, Roster, Selector, Topology, HOLD_ALL},
};

/// Default `failover_after` (CONTRACTS §9.6).
pub const DEFAULT_FAILOVER_AFTER_MS: u64 = 120_000;

/// Everything the solver reads.
#[derive(Debug, Clone, Copy)]
pub struct SolveInput<'a> {
    /// app → (manifest, bundle tree sha).
    pub manifests: &'a BTreeMap<String, (AppManifest, String)>,
    pub roster: &'a Roster,
    /// node → facts (`fleet.facts`).
    pub facts: &'a BTreeMap<String, Facts>,
    pub topology: &'a Topology,
    pub current: Option<&'a Placement>,
    /// Nodes the controller reaches now.
    pub reachable: &'a BTreeSet<String>,
    /// node → unreachable since (ms).
    pub down_since: &'a BTreeMap<String, u64>,
    pub now_ms: u64,
}

/// Why a role could not be placed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaceError {
    pub app: String,
    pub role: String,
    /// `no_candidate` | `count_unmet`.
    pub reason: String,
    pub detail: String,
}

/// `PlaceError::reason` when no machine can host the role.
pub const NO_CANDIDATE: &str = "no_candidate";
/// `PlaceError::reason` when fewer machines than `count` can host it.
pub const COUNT_UNMET: &str = "count_unmet";

/// Place every app; a partially placeable app is an error (never half-install).
///
/// Apps in name order, each fully: `count` roles first (role-name order), then
/// `every` roles, so `!role:<count role>` in an `every` role sees its holders.
///
/// GH #12: an `every` role that matches no machine is not an error: zero is a
/// normal size for an "on every matching machine" pool (no worker labelled
/// yet). It is placed with `nodes = []` (kept in the placement, so status can
/// say "0 machines match ...") and the app's other roles place as usual. A
/// `count` role still fails with [`NO_CANDIDATE`] / [`COUNT_UNMET`], and then
/// the whole app does. Affinity with an empty `every` role: it has no holders,
/// so `role:<it>` matches no machine and `!role:<it>` matches every machine.
/// An `every` role that needs `role:<empty every role>` is empty too (not an
/// error); a `count` role is solved before any `every` role, so `role:<every
/// role>` never matches there and such a count role is `no_candidate`, as
/// before. The solver places from the roster it is given; the controller
/// solves again on install, on control failover, and (GH #13) whenever the
/// roster changes (a label added or removed, a machine enrolled).
///
/// GH #13 operator holds ([`AppPlacement::held`], `mmux apps stop`) carry over
/// from `current`: a held machine is no candidate for that role (an `every`
/// role just leaves it out; a `count` role moves to another matching machine,
/// or fails with [`NO_CANDIDATE`] / [`COUNT_UNMET`] naming the hold when none
/// is left); [`HOLD_ALL`] places the role nowhere, without an error, so a
/// paused `count` role is not moved by failover either.
/// The instance load used to break ties counts every app placed before.
/// Epoch/committed carry over from `current`: solve never fences or commits
/// ([`fence`] / [`commit`] do); a `count` role whose holders change gets
/// `epoch + 1`. Output is byte-stable for equal inputs.
pub fn solve(input: &SolveInput<'_>) -> Result<Placement, Vec<PlaceError>> {
    let mut out = Placement { frozen_ms: input.current.map_or(0, |p| p.frozen_ms), apps: BTreeMap::new() };
    let mut load: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors = Vec::new();
    for (app, (manifest, tree)) in input.manifests {
        match solve_app(input, app, manifest, tree, &load) {
            Ok(ap) => {
                for n in ap.roles.values().flat_map(|rp| &rp.nodes) {
                    *load.entry(n.clone()).or_default() += 1;
                }
                out.apps.insert(app.clone(), ap);
            }
            Err(mut e) => errors.append(&mut e),
        }
    }
    if errors.is_empty() { Ok(out) } else { Err(errors) }
}

/// `failover_after` of a role in ms (`"120s"`, `"2m"`, `"500ms"`, `"1h"`);
/// missing or unparsable → [`DEFAULT_FAILOVER_AFTER_MS`] (f03 validates).
pub fn failover_after_ms(role: &Role) -> u64 {
    role.failover_after.as_deref().and_then(parse_ms).unwrap_or(DEFAULT_FAILOVER_AFTER_MS)
}

fn parse_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let mul = match unit.trim() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(mul)
}

/// The link kind a fabric uses (the legacy `default` fabric = `relay-mac`).
fn fabric_link<'t>(topology: &'t Topology, fabric: &str) -> &'t str {
    match topology.config().fabric.iter().find(|f| f.name == fabric) {
        Some(f) => f.link.as_str(),
        None if fabric == network::DEFAULT_FABRIC => network::LINK_RELAY_MAC,
        None => "",
    }
}

/// Fabrics of a node; a node in no declared fabric is on the legacy `default` one.
fn fabrics_of(topology: &Topology, node: &str) -> BTreeSet<String> {
    let f: BTreeSet<String> = topology.fabrics_of(node).into_iter().collect();
    if f.is_empty() { BTreeSet::from([network::DEFAULT_FABRIC.to_owned()]) } else { f }
}

struct Sels {
    where_: Vec<Selector>,
    prefer: Vec<Selector>,
}

fn parse_sels(app: &str, role_name: &str, role: &Role) -> Result<Sels, PlaceError> {
    let parse = |v: &[String]| v.iter().map(|s| Selector::parse(s)).collect::<Result<Vec<_>, _>>();
    match (parse(&role.place.where_), parse(&role.place.prefer)) {
        (Ok(where_), Ok(prefer)) => Ok(Sels { where_, prefer }),
        (Err(e), _) | (_, Err(e)) => Err(PlaceError { app: app.into(), role: role_name.into(), reason: NO_CANDIDATE.into(), detail: e }),
    }
}

/// GH #5: when a `label:x` the role requires is on no machine of the roster at
/// all, say so and name the enrolled machines (a label set on a machine that
/// never enrolled is the usual cause).
fn label_hint(roster: &Roster, where_: &[Selector]) -> String {
    let missing = where_.iter().any(|w| matches!(w, Selector::Label(l) if !roster.machines.values().any(|m| m.labels.contains(l))));
    if !missing {
        return String::new();
    }
    let enrolled: Vec<&str> = roster.machines.keys().map(String::as_str).collect();
    format!(" (no machine in the roster has that label; enrolled: {})", if enrolled.is_empty() { "none".to_owned() } else { enrolled.join(", ") })
}

fn solve_app(input: &SolveInput<'_>, app: &str, m: &AppManifest, tree: &str, load: &BTreeMap<String, usize>) -> Result<AppPlacement, Vec<PlaceError>> {
    let cur_app = input.current.and_then(|p| p.apps.get(app));
    // Base candidates: enrolled, `apps` cap, on a fabric whose link carries every need.
    let mut no_cap = Vec::new();
    let mut no_net = Vec::new();
    let mut base: Vec<Candidate> = Vec::new();
    for (node, machine) in &input.roster.machines {
        let Some(facts) = input.facts.get(node).filter(|f| f.caps.iter().any(|c| c == caps::APPS)) else {
            no_cap.push(node.as_str());
            continue;
        };
        let fabrics = fabrics_of(input.topology, node);
        let net_ok = fabrics.iter().any(|f| m.network.needs.iter().all(|n| need_supported(*n, fabric_link(input.topology, f))));
        if !net_ok {
            no_net.push(node.as_str());
            continue;
        }
        base.push(Candidate { node: node.clone(), labels: machine.labels.clone(), facts: facts.clone(), fabrics, roles_here: BTreeSet::new() });
    }
    let why_not = || {
        let mut s = Vec::new();
        if !no_cap.is_empty() {
            s.push(format!("no apps cap: {}", no_cap.join(", ")));
        }
        if !no_net.is_empty() {
            s.push(format!("needs unsupported: {}", no_net.join(", ")));
        }
        if s.is_empty() { String::new() } else { format!(" ({})", s.join("; ")) }
    };

    let mut errors = Vec::new();
    let mut sels = BTreeMap::new();
    for (name, role) in &m.roles {
        match parse_sels(app, name, role) {
            Ok(s) => {
                sels.insert(name.as_str(), s);
            }
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut load = load.clone();
    let mut roles_here: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut roles: BTreeMap<String, RolePlacement> = BTreeMap::new();
    let matching = |s: &Sels, roles_here: &BTreeMap<String, BTreeSet<String>>| -> Vec<Candidate> {
        base.iter()
            .map(|c| Candidate { roles_here: roles_here.get(&c.node).cloned().unwrap_or_default(), ..c.clone() })
            .filter(|c| s.where_.iter().all(|w| w.matches(c)))
            .collect()
    };
    let score = |s: &Sels, c: &Candidate| s.prefer.iter().filter(|p| p.matches(c)).count();
    let detail_of = |role: &Role, s: &Sels| format!("where [{}]{}{}", role.place.where_.join(", "), why_not(), label_hint(input.roster, &s.where_));
    let down = |node: &str| if input.reachable.contains(node) { None } else { input.down_since.get(node).copied() };

    // GH #13: operator holds carry over (roles the manifest still has); held machines are no candidates
    let held: BTreeMap<String, BTreeSet<String>> = cur_app.map(|a| a.held.iter().filter(|(r, h)| m.roles.contains_key(*r) && !h.is_empty()).map(|(r, h)| (r.clone(), h.clone())).collect()).unwrap_or_default();
    let no_hold = BTreeSet::new();

    // count roles first, then every roles.
    let order = m.roles.iter().filter(|(_, r)| !r.place.every).chain(m.roles.iter().filter(|(_, r)| r.place.every));
    for (name, role) in order {
        let s = &sels[name.as_str()];
        let hold = held.get(name).unwrap_or(&no_hold);
        let cands: Vec<Candidate> = matching(s, &roles_here).into_iter().filter(|c| !hold.contains(&c.node)).collect();
        let cur = cur_app.and_then(|a| a.roles.get(name));
        let held_why = || if hold.is_empty() { String::new() } else { format!(" (stopped with `mmux apps stop` on {})", hold.iter().cloned().collect::<Vec<_>>().join(", ")) };
        let nodes: Vec<String> = if hold.contains(HOLD_ALL) {
            // the whole role is stopped: no instance anywhere, not an error, failover moves nothing
            Vec::new()
        } else if role.place.every {
            // GH #12: no matching machine = an empty pool, not an error (falls through with no nodes)
            let mut v: Vec<(usize, &Candidate)> = cands.iter().map(|c| (score(s, c), c)).collect();
            v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.node.cmp(&b.1.node)));
            v.into_iter().map(|(_, c)| c.node.clone()).collect()
        } else {
            let want = role.place.count.unwrap_or(1) as usize;
            let after = failover_after_ms(role);
            let fo = role.effective_failover();
            let mut chosen: Vec<String> = Vec::new();
            // Sticky: current holders stay while they match and are not failed over.
            if let Some(cur) = cur {
                for h in &cur.nodes {
                    if chosen.len() >= want || chosen.contains(h) || !cands.iter().any(|c| &c.node == h) {
                        continue;
                    }
                    if failover_due(cur, down(h), input.now_ms, after, fo) {
                        continue;
                    }
                    chosen.push(h.clone());
                }
            }
            let mut fresh: Vec<(usize, usize, &Candidate)> = cands
                .iter()
                .filter(|c| !chosen.contains(&c.node) && down(&c.node).is_none())
                .map(|c| (score(s, c), load.get(&c.node).copied().unwrap_or(0), c))
                .collect();
            fresh.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then_with(|| a.2.node.cmp(&b.2.node)));
            chosen.extend(fresh.into_iter().take(want.saturating_sub(chosen.len())).map(|(_, _, c)| c.node.clone()));
            if chosen.len() < want {
                let (reason, detail) = if chosen.is_empty() {
                    (NO_CANDIDATE, format!("count = {want}: no machine matches {}{}", detail_of(role, s), held_why()))
                } else {
                    (COUNT_UNMET, format!("count = {want}: only {} ({}) match {}{}", chosen.len(), chosen.join(", "), detail_of(role, s), held_why()))
                };
                errors.push(PlaceError { app: app.into(), role: name.clone(), reason: reason.into(), detail });
                continue;
            }
            chosen
        };
        for n in &nodes {
            roles_here.entry(n.clone()).or_default().insert(name.clone());
            *load.entry(n.clone()).or_default() += 1;
        }
        let rp = match cur {
            None => RolePlacement { nodes, ..RolePlacement::default() },
            Some(c) if c.nodes == nodes || role.place.every => RolePlacement { nodes, epoch: c.epoch, committed: c.committed },
            Some(c) => RolePlacement { nodes, epoch: c.epoch + 1, committed: c.committed },
        };
        roles.insert(name.clone(), rp);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let placed: BTreeSet<&String> = roles.values().flat_map(|r| &r.nodes).collect();
    let bundle_by_node = cur_app
        .map(|a| a.bundle_by_node.iter().filter(|(n, _)| placed.contains(n)).map(|(n, t)| (n.clone(), t.clone())).collect())
        .unwrap_or_default();
    // live settings carry over like holds; overrides this version no longer accepts are dropped
    let mut out = AppPlacement { bundle: tree.to_owned(), bundle_by_node, roles, held, config: cur_app.map(|a| a.config.clone()).unwrap_or_default(), config_on: cur_app.map(|a| a.config_on.clone()).unwrap_or_default() };
    crate::config::retain_valid(m, &mut out);
    Ok(out)
}

/// Nodes for `role:<app>/<role>`: placement order, with `from` first if it
/// hosts one. Uncommitted (fenced) roles and unknown roles → empty. Real.
pub fn resolve(placement: &Placement, app: &str, role: &str, from: &str) -> Vec<String> {
    let Some(rp) = placement.apps.get(app).and_then(|a| a.roles.get(role)) else { return Vec::new() };
    if !rp.committed {
        return Vec::new();
    }
    let mut nodes = rp.nodes.clone();
    if let Some(i) = nodes.iter().position(|n| n == from) {
        let me = nodes.remove(i);
        nodes.insert(0, me);
    }
    nodes
}

/// Like [`resolve`] but says why it is empty: `no_instance` (unknown app or
/// role, or no nodes) | `placement_frozen` (fenced during control failover).
pub fn resolve_checked(placement: &Placement, app: &str, role: &str, from: &str) -> Result<Vec<String>, &'static str> {
    let Some(rp) = placement.apps.get(app).and_then(|a| a.roles.get(role)) else { return Err(reason::NO_INSTANCE) };
    if !rp.committed {
        return Err(reason::PLACEMENT_FROZEN);
    }
    let nodes = resolve(placement, app, role, from);
    if nodes.is_empty() { Err(reason::NO_INSTANCE) } else { Ok(nodes) }
}

/// Current holder of a `failover = "app"` role: highest announced epoch from a
/// placed node, ties → lower node name. Announcements from nodes not placed
/// for the role are ignored; none → `None`.
pub fn holder(placement: &Placement, app: &str, role: &str, announcements: &[(String, u64)]) -> Option<String> {
    let rp = placement.apps.get(app)?.roles.get(role)?;
    announcements
        .iter()
        .filter(|(n, _)| rp.nodes.contains(n))
        .min_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)))
        .map(|(n, _)| n.clone())
}

/// Is a control failover due for this role? Only `failover = "control"`, only
/// for a committed role (a fence already in flight is not re-triggered), and
/// only once the holder has been down for at least `failover_after_ms`.
pub fn failover_due(rp: &RolePlacement, holder_down_since: Option<u64>, now_ms: u64, failover_after_ms: u64, failover: Failover) -> bool {
    failover == Failover::Control
        && rp.committed
        && !rp.nodes.is_empty()
        && holder_down_since.is_some_and(|since| now_ms.saturating_sub(since) >= failover_after_ms)
}

/// v+1: move the role to `new_holder` (its nodes become `[new_holder]`),
/// `committed = false`, `epoch + 1` (the fence). Unknown app/role → unchanged.
pub fn fence(placement: &Placement, app: &str, role: &str, new_holder: &str) -> Placement {
    let mut p = placement.clone();
    if let Some(rp) = p.apps.get_mut(app).and_then(|a| a.roles.get_mut(role)) {
        rp.nodes = vec![new_holder.to_owned()];
        rp.epoch += 1;
        rp.committed = false;
    }
    p
}

/// v+2: `committed = true` (epoch and nodes unchanged). Unknown → unchanged.
pub fn commit(placement: &Placement, app: &str, role: &str) -> Placement {
    let mut p = placement.clone();
    if let Some(rp) = p.apps.get_mut(app).and_then(|a| a.roles.get_mut(role)) {
        rp.committed = true;
    }
    p
}

/// Can a link kind carry a need? Every built-in link supports every need in
/// v1; the hook for drivers that can't stream. Real.
pub fn need_supported(need: Need, link: &str) -> bool {
    let _ = (need, link);
    true
}
