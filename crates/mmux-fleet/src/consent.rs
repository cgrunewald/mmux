//! Consent plans and grants (CONTRACTS §9.4; bead f07).
//!
//! ```text
//!   AppManifest + AppPlacement + Roster ──plan(.., previous)──► ConsentPlan
//!       per placed node: roles, grants (role grants), talk lines, drivers (name → sha), secrets
//!       diff vs previous Consent: added / removed ("forge: pane.write", "driver tcp sha256:…",
//!       f43: "forge: tool bead_done" for an agent tool the node has not approved before)
//!       needs_prompt = first install, or anything added
//!   ConsentPlan ──approve(deselected)──► Consent{grants per node, drivers}
//!   Consent ──revoke(node, grant)──► Consent (that node only); grants_for = granted − revoked
//! ```
//!
//! `Consent` records grants and driver shas, not talk lines: talk changes
//! between versions come from [`talk_diff`] on the two manifests (f28 merges
//! them into the plan it shows).

use std::collections::{BTreeMap, BTreeSet};

use crate::types::{AppManifest, AppPlacement, CatchUp, Consent, ConsentPlan, Grant, MachineConsent, Overlap, Place, PlanWarning, Role, Roster, ScheduleConsent};

/// `[talk]` lines as shown on the sheet: `worker -> server topic:beads.*`.
fn talk_lines(m: &AppManifest) -> Vec<(String, String, String)> {
    m.talk
        .iter()
        .filter_map(|(k, caps)| {
            let (f, t) = k.split_once("->")?;
            Some((f.trim().to_owned(), t.trim().to_owned(), format!("{} -> {} {}", f.trim(), t.trim(), caps.join(", "))))
        })
        .collect()
}

/// Per machine: roles, grants, talk lines, drivers, secrets; diff vs `previous`.
pub fn plan(m: &AppManifest, placement: &AppPlacement, roster: &Roster, previous: Option<&Consent>) -> ConsentPlan {
    let mut machines: BTreeMap<String, MachineConsent> = BTreeMap::new();
    for (role, rp) in &placement.roles {
        for node in &rp.nodes {
            let mc = machines.entry(node.clone()).or_default();
            if !mc.roles.contains(role) {
                mc.roles.push(role.clone());
            }
        }
    }
    let talk = talk_lines(m);
    let drivers: BTreeMap<String, String> = m.driver.iter().map(|d| (d.name.clone(), d.sha256.clone())).collect();
    let mut warnings = Vec::new();
    for (node, mc) in machines.iter_mut() {
        mc.roles.sort();
        let decls: Vec<_> = mc.roles.iter().filter_map(|r| m.roles.get(r)).collect();
        mc.grants = decls.iter().flat_map(|r| r.grants.iter().cloned()).filter(|g| !matches!(g, Grant::UiCommands | Grant::UiCommand(_))).collect(); // f63: ui.commands* only on the UI node (below)
        let control = roster.machines.get(node).is_some_and(|x| x.control);
        let involves = |end: &str| end == "*" || mc.roles.iter().any(|r| r == end) || (end == "mac" && control);
        mc.talk = talk.iter().filter(|(f, t, _)| involves(f) || involves(t)).map(|(_, _, line)| line.clone()).collect();
        mc.drivers = drivers.clone();
        mc.tools = decls.iter().filter(|r| r.grants.contains(&Grant::AgentsTools)).flat_map(|r| r.agent_tools.iter().cloned()).collect(); // f52: tool names for the sheet
        mc.tools.sort(); // f52
        mc.tools.dedup_by(|a, b| a.name == b.name); // f52
        mc.secrets = m.secrets.iter().filter(|s| s.roles.is_empty() || s.roles.iter().any(|r| mc.roles.contains(r))).map(|s| s.name.clone()).collect();
        if !roster.machines.contains_key(node) {
            warnings.push(PlanWarning { node: Some(node.clone()), reason: mmux_proto::fleet::reason::NOT_IN_ROSTER.into(), text: format!("{node} is not enrolled in the fleet") });
        }
    }
    let ui = crate::commands::ui_grants(m); // f63: `ui.commands` is used on the UI node (the control node), wherever the roles run
    if let Some((node, _)) = roster.machines.iter().find(|(_, x)| x.control).filter(|_| !ui.is_empty()) { machines.entry(node.clone()).or_default().grants.extend(ui); } // f63

    let (mut added, mut removed) = (Vec::new(), Vec::new());
    let empty = Consent::default();
    let prev = previous.unwrap_or(&empty);
    // What the user already saw: granted or later revoked (a revoke is not undone by an upgrade).
    let seen = |node: &str| -> BTreeSet<Grant> {
        let mut s = prev.grants.get(node).cloned().unwrap_or_default();
        s.extend(prev.revoked.iter().filter(|(n, _)| n == node).map(|(_, g)| g.clone()));
        s
    };
    let nodes: BTreeSet<&String> = machines.keys().chain(prev.grants.keys()).collect();
    for node in nodes {
        let now = machines.get(node).map(|mc| mc.grants.clone()).unwrap_or_default();
        let before = seen(node);
        added.extend(now.difference(&before).map(|g| format!("{node}: {g}")));
        let granted = prev.grants.get(node).cloned().unwrap_or_default();
        removed.extend(granted.difference(&now).map(|g| format!("{node}: {g}")));
        let tools_now: BTreeSet<String> = machines.get(node).map(|mc| mc.tools.iter().map(|t| t.name.clone()).collect()).unwrap_or_default(); // f43
        let tools_before = prev.tools.get(node).cloned().unwrap_or_default(); // f43
        added.extend(tools_now.difference(&tools_before).map(|t| format!("{node}: tool {t}"))); // f43: a new agent tool asks again
    }
    let shas: BTreeSet<&String> = drivers.values().collect();
    for (name, sha) in &drivers {
        if !prev.drivers.contains(sha) {
            added.push(format!("driver {name} sha256:{sha}"));
        }
    }
    removed.extend(prev.drivers.iter().filter(|s| !shas.contains(s)).map(|s| format!("driver sha256:{s}")));
    if previous.is_none() {
        added.extend(talk.iter().map(|(_, _, line)| format!("talk {line}")));
    }
    let needs_prompt = previous.is_none() || !added.is_empty();
    let schedules = m
        .roles
        .iter()
        .filter(|(_, r)| r.is_job())
        .map(|(name, r)| {
            let nodes = placement.roles.get(name).map(|rp| rp.nodes.clone()).unwrap_or_default();
            let (text, detail) = schedule_words(r, &nodes);
            ScheduleConsent { role: name.clone(), text, detail, nodes }
        })
        .collect();
    ConsentPlan { app: m.name.clone(), version: m.version.clone(), machines, warnings, added, removed, needs_prompt, schedules, blobs: blob_words(m) }
}

/// The `blobs` grant in plain words: `blobs: up to 256 MB per machine · unpinned blobs kept 7d
/// after last use` (`None`: no role holds it). Each machine may cap both lower (daemon.toml).
pub fn blob_words(m: &AppManifest) -> Option<String> {
    if !m.uses_blobs() {
        return None;
    }
    let (quota, ttl) = m.blob_limits();
    Some(format!("blobs: up to {quota} MB per machine · unpinned blobs kept {} after last use", crate::manifest::ttl_words(ttl)))
}

/// Where a role runs, in words: `on machines labelled devbox (3 now)`, `on every machine (5 now)`,
/// `on 1 machine labelled gh (now atlas)`.
pub fn place_words(p: &Place, nodes: &[String]) -> String {
    let labels: Vec<&str> = p.where_.iter().filter_map(|w| w.strip_prefix("label:")).collect();
    let others: Vec<&str> = p.where_.iter().filter(|w| !w.starts_with("label:")).map(String::as_str).collect();
    let mut filt = Vec::new();
    if !labels.is_empty() {
        filt.push(format!("labelled {}", labels.join(" and ")));
    }
    if !others.is_empty() {
        filt.push(format!("matching {}", others.join(", ")));
    }
    let filt = filt.join(", ");
    match p.count {
        Some(c) => {
            let now = if nodes.is_empty() { "none yet".to_owned() } else { format!("now {}", nodes.join(", ")) };
            let m = if c == 1 { "machine" } else { "machines" };
            if filt.is_empty() { format!("on {c} {m} ({now})") } else { format!("on {c} {m} {filt} ({now})") }
        }
        None => {
            let now = if nodes.is_empty() { "none now".to_owned() } else { format!("{} now", nodes.len()) };
            if filt.is_empty() { format!("on every machine ({now})") } else { format!("on machines {filt} ({now})") }
        }
    }
}

/// A job role in plain words: (`every day at 03:00 local on machines labelled devbox (3 now)`,
/// `runs ./backup.sh · up to 5m late per machine · stopped after 30m · missed while off: run once · still running: skip`).
pub fn schedule_words(r: &Role, nodes: &[String]) -> (String, String) {
    let Some(sch) = &r.schedule else { return (String::new(), String::new()) };
    let text = format!("{} {}", crate::schedule::describe(&sch.cron, sch.tz.as_deref()), place_words(&r.place, nodes));
    let mut d = Vec::new();
    if let Some(run) = &r.run {
        d.push(format!("runs {}", run.exec.join(" ")));
    }
    if let Some(j) = sch.jitter.as_deref().filter(|j| crate::manifest::parse_duration_ms(j).is_some()) {
        d.push(format!("up to {j} late per machine"));
    }
    if let Some(t) = &sch.timeout {
        d.push(format!("stopped after {t}"));
    }
    d.push(match sch.catch_up {
        CatchUp::Once => "missed while off: run once".to_owned(),
        CatchUp::Skip => "missed while off: skipped".to_owned(),
    });
    d.push(match sch.overlap {
        Overlap::Skip => "still running: skip".to_owned(),
        Overlap::Queue => "still running: queue one".to_owned(),
        Overlap::Kill => "still running: stop it, start again".to_owned(),
    });
    (text, d.join(" · "))
}

/// `[talk]` lines added and removed between two versions of an app
/// (`talk worker -> server topic:beads.*`). Anything added needs a prompt.
pub fn talk_diff(old: &AppManifest, new: &AppManifest) -> (Vec<String>, Vec<String>) {
    let lines = |m: &AppManifest| -> BTreeSet<String> {
        m.talk.iter().flat_map(|(k, caps)| {
            let k = k.split_once("->").map_or_else(|| k.trim().to_owned(), |(f, t)| format!("{} -> {}", f.trim(), t.trim()));
            caps.iter().map(move |c| format!("talk {k} {}", c.trim()))
        }).collect()
    };
    let (a, b) = (lines(old), lines(new));
    (b.difference(&a).cloned().collect(), a.difference(&b).cloned().collect())
}

/// The user approved `plan`, minus `deselected` `(node, grant)` pairs.
pub fn approve(plan: &ConsentPlan, deselected: &[(String, Grant)]) -> Consent {
    let grants = plan
        .machines
        .iter()
        .map(|(node, mc)| (node.clone(), mc.grants.iter().filter(|g| !deselected.iter().any(|(n, d)| n == node && d == *g)).cloned().collect()))
        .collect();
    let drivers = plan.machines.values().flat_map(|mc| mc.drivers.values().cloned()).collect();
    let tools = plan // f43: the tools of nodes that kept agents.tools
        .machines // f43
        .iter() // f43
        .filter(|(node, mc)| mc.grants.contains(&Grant::AgentsTools) && !deselected.iter().any(|(n, d)| n == *node && *d == Grant::AgentsTools) && !mc.tools.is_empty()) // f43
        .map(|(node, mc)| (node.clone(), mc.tools.iter().map(|t| t.name.clone()).collect())) // f43
        .collect(); // f43
    Consent { app: plan.app.clone(), version: plan.version.clone(), grants, revoked: BTreeSet::new(), drivers, tools } // f43: + tools
}

/// Grants in force for `node` (granted minus revoked). Real.
pub fn grants_for(consent: &Consent, node: &str) -> BTreeSet<Grant> {
    consent.grants.get(node).map(|g| g.iter().filter(|g| !consent.revoked.contains(&(node.to_owned(), (*g).clone()))).cloned().collect()).unwrap_or_default()
}

/// A copy with `grant` revoked on `node` (other nodes keep theirs).
pub fn revoke(consent: &Consent, node: &str, grant: Grant) -> Consent {
    let mut c = consent.clone();
    c.revoked.insert((node.to_owned(), grant));
    c
}
