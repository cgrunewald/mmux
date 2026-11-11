//! `[talk]` → app-scoped fleet rules, built-ins, and the fleet policy check
//! (CONTRACTS §6.7, §9.3; bead f07).
//!
//! ```text
//!   app.toml [talk] ──compile_talk──► FleetRule{app: Some(app), Role/Mac ends, topic caps}
//!   builtin_rules(agents) ──────────► FleetRule{app: None, ...}   (control plane, app-internal, agents)
//!                 │
//!   FleetPolicy{rules} ──allows(ctx, placement, roster)──► Decision{allow, rule, reason, hint}
//!     1. a rule allows when: scope (Some(app) == ctx.app; None = built-in, any app)
//!        ∧ from end matches ∧ to end matches ∧ a topic cap matches
//!        ∧ (app-scoped rules never match reserved `mmux.*` topics)
//!     2. else `app_scope` when another app's rule would take this topic to this target
//!     3. else `denied`, hint = the `[talk]` line (app message) or `mmux relay allow` (other)
//! ```
//!
//! Deny by default: an empty policy allows nothing, and `from == to` gets no
//! free pass (talk rules are about roles, not nodes). Ends:
//! - `Role{app, role}` matches the nodes the placement puts that role on
//!   (`committed` is ignored here: fencing is the router's `placement_frozen`).
//!   `role = "*"` = any role of the app; `app = "*"` (built-ins only) = `ctx.app`.
//! - `Mac` = a roster control node, or the literal name `mac` when no roster
//!   machine is called `mac`.
//! - `Node(n)` = exactly `n`; `Any` = every node.
//!
//! The policy checks only `self.rules`: the controller puts
//! [`builtin_rules`] + every app's [`compile_talk`] into the signed doc.
//! User `relay.toml` rules stay separate (the relay allows if either allows).

use mmux_proto::{
    fleet::{is_reserved, reason},
    relay::{pattern_valid, topic_matches},
};

use crate::types::{AppManifest, Decision, End, FleetPolicy, FleetRule, MsgCtx, Placement, Roster};

/// `role = "*"`: any role of the app. `app = "*"` (built-ins): the message's app.
pub const ANY: &str = "*";

/// One side of a `[talk]` key.
enum TalkEnd {
    Any,
    Mac,
    Role(String),
}

fn parse_end(s: &str, m: &AppManifest) -> Option<TalkEnd> {
    match s.trim() {
        "*" => Some(TalkEnd::Any),
        "mac" => Some(TalkEnd::Mac),
        r if m.roles.contains_key(r) => Some(TalkEnd::Role(r.to_owned())),
        _ => None,
    }
}

/// `*` = any role of the app, or the Mac (two ends).
fn ends(e: &TalkEnd, app: &str) -> Vec<End> {
    let role = |r: &str| End::Role { app: app.to_owned(), role: r.to_owned() };
    match e {
        TalkEnd::Any => vec![role(ANY), End::Mac],
        TalkEnd::Mac => vec![End::Mac],
        TalkEnd::Role(r) => vec![role(r)],
    }
}

/// Compile an app's `[talk]` table (§9.3.2). One rule per edge; a `*` end
/// (any role of the app, or the Mac) yields one rule per side, same text.
/// Lines f03 would reject are skipped, never widened: unknown roles, non-topic
/// caps, invalid patterns, and patterns in the reserved `mmux.*` namespace.
pub fn compile_talk(m: &AppManifest) -> Vec<FleetRule> {
    let mut out: Vec<FleetRule> = Vec::new();
    for (key, caps) in &m.talk {
        let Some((from_s, to_s)) = key.split_once("->") else { continue };
        let (from_s, to_s) = (from_s.trim(), to_s.trim());
        let (Some(from), Some(to)) = (parse_end(from_s, m), parse_end(to_s, m)) else { continue };
        let caps: Vec<String> = caps.iter().filter_map(|c| c.trim().strip_prefix("topic:")).filter(|p| pattern_valid(p) && !is_reserved(p)).map(str::to_owned).collect();
        if caps.is_empty() {
            continue;
        }
        let shown: Vec<String> = caps.iter().map(|c| format!("topic:{c}")).collect();
        let text = format!("{}: {from_s} -> {to_s} {}", m.name, shown.join(", "));
        for f in ends(&from, &m.name) {
            for t in ends(&to, &m.name) {
                let rule = FleetRule { app: Some(m.name.clone()), from: f.clone(), to: t, caps: caps.clone(), text: text.clone() };
                if !out.contains(&rule) {
                    out.push(rule);
                }
            }
        }
    }
    out
}

/// Text of the agents built-in (today's relay `BUILTIN_AGENTS`).
pub const BUILTIN_AGENTS: &str = "(built-in) * -> mac topic:agent.*, topic:notify.agent";

/// The always-on rules (§9.3.3). `agents = false` drops only the agents rule
/// (the existing `builtin = { agents = false }` opt-out).
///
/// 1. `control -> * topic:mmux.**`; `* -> control topic:mmux.secret.get, topic:mmux.report.**`
/// 2. within one app: `role:<a>/* -> role:<a>/* topic:mmux.kv.**, mmux.queue.**,
///    mmux.stream.**` and `topic:mmux.role.holder`. The target is any role of the
///    same app, not only the hosting role: the policy sees placements, not
///    manifests; the serving daemon answers state calls only on the hosting role.
/// 3. `* -> mac topic:agent.*, topic:notify.agent` (opt-out).
pub fn builtin_rules(agents: bool) -> Vec<FleetRule> {
    let caps = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let same_app = || End::Role { app: ANY.into(), role: ANY.into() };
    let mut v = vec![
        FleetRule { app: None, from: End::Mac, to: End::Any, caps: caps(&["mmux.**"]), text: "(built-in) control -> * topic:mmux.**".into() },
        FleetRule {
            app: None,
            from: End::Any,
            to: End::Mac,
            caps: caps(&["mmux.secret.get", "mmux.report.**"]),
            text: "(built-in) * -> control topic:mmux.secret.get, topic:mmux.report.**".into(),
        },
        FleetRule {
            app: None,
            from: same_app(),
            to: same_app(),
            caps: caps(&["mmux.kv.**", "mmux.queue.**", "mmux.stream.**", "mmux.role.holder"]),
            text: "(built-in) role:<app>/* -> role:<app>/* topic:mmux.kv.**, topic:mmux.queue.**, topic:mmux.stream.**, topic:mmux.role.holder".into(),
        },
    ];
    if agents {
        v.push(FleetRule { app: None, from: End::Any, to: End::Mac, caps: caps(&["agent.*", "notify.agent"]), text: BUILTIN_AGENTS.into() });
    }
    v
}

/// The daemon-to-daemon blob topics (docs/apps.md §16).
pub const BLOB_TOPIC_PREFIX: &str = "mmux.blob.";

/// A machine that may take part in an app's blob traffic: it runs a role of the app, or it is the control node.
fn blob_end(placement: &Placement, roster: &Roster, app: &str, node: &str) -> bool { !node.is_empty() && (roles_on(placement, app, node).next().is_some() || is_mac(node, roster)) }

/// Is `node` the control node?
fn is_mac(node: &str, roster: &Roster) -> bool {
    match roster.machines.get(node) {
        Some(m) => m.control,
        None => node == "mac",
    }
}

/// Roles of `app` placed on `node`.
fn roles_on<'a>(placement: &'a Placement, app: &str, node: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    placement.apps.get(app).into_iter().flat_map(move |a| a.roles.iter().filter(move |(_, rp)| rp.nodes.iter().any(|n| n == node)).map(|(r, _)| r.as_str()))
}

fn end_matches(end: &End, node: &str, ctx_app: &str, placement: &Placement, roster: &Roster) -> bool {
    if node.is_empty() {
        return false;
    }
    match end {
        End::Any => true,
        End::Mac => is_mac(node, roster),
        End::Node(n) => n == node,
        End::Role { app, role } => {
            let app = if app == ANY { ctx_app } else { app.as_str() };
            !app.is_empty() && roles_on(placement, app, node).any(|r| role == ANY || r == role)
        }
    }
}

/// Does a topic cap of `rule` match? App-scoped rules never reach `mmux.*`.
fn topic_ok(rule: &FleetRule, topic: &str) -> bool {
    if rule.app.is_some() && is_reserved(topic) {
        return false;
    }
    rule.caps.iter().any(|p| topic_matches(p, topic))
}

/// The scope test: `Some(app)` only for that app's messages; `None` = built-in.
fn scope_ok(rule: &FleetRule, ctx_app: &str) -> bool {
    match &rule.app {
        None => true,
        Some(a) => !a.is_empty() && a == ctx_app,
    }
}

impl FleetPolicy {
    /// Check one message (role ends via `placement`, `mac` = the roster's control nodes).
    pub fn allows(&self, ctx: &MsgCtx, placement: &Placement, roster: &Roster) -> Decision {
        let ends = |r: &FleetRule| end_matches(&r.from, &ctx.from, &ctx.app, placement, roster) && end_matches(&r.to, &ctx.to, &ctx.app, placement, roster);
        if let Some(r) = self.rules.iter().find(|r| scope_ok(r, &ctx.app) && topic_ok(r, &ctx.topic) && ends(r)) {
            return Decision { allow: true, rule: Some(r.text.clone()), reason: String::new(), hint: None };
        }
        // f55 (§18.3): an app instance may send topic:mmux.call to a node where its app holds a grant or a role; the target checks the method's own grant
        if ctx.topic == "mmux.call" && !ctx.app.is_empty() && roles_on(placement, &ctx.app, &ctx.from).next().is_some() && (roles_on(placement, &ctx.app, &ctx.to).next().is_some() || self.consent.get(&ctx.app).is_some_and(|c| !crate::consent::grants_for(c, &ctx.to).is_empty())) { // f55
            return Decision { allow: true, rule: Some(format!("(built-in) role:{}/* -> node:{} topic:mmux.call (grant or role there)", ctx.app, ctx.to)), reason: String::new(), hint: None }; // f55
        } // f55
        // docs/apps.md §16: daemons fetch an app's blobs from each other on its behalf (`mmux.blob.*`,
        // sent only by daemons): between machines where the app runs a role, or the control node (which
        // caches for panels and the CLI). The holder still checks the grant and its own refs.
        if ctx.topic.starts_with(BLOB_TOPIC_PREFIX) && !ctx.app.is_empty() && blob_end(placement, roster, &ctx.app, &ctx.from) && blob_end(placement, roster, &ctx.app, &ctx.to) {
            return Decision { allow: true, rule: Some(format!("(built-in) role:{}/* -> role:{}/* | control topic:mmux.blob.* (blobs)", ctx.app, ctx.app)), reason: String::new(), hint: None };
        }
        // f54 (§17.7): the implicit `agent -> <role> topic:agent.tool.*`: an agent session's node (where the app holds `agents.tools`) calls the app's tool handlers on a node hosting a role of that app; the origin daemon picks the registering role
        if ctx.topic.starts_with("agent.tool.") && !ctx.app.is_empty() && roles_on(placement, &ctx.app, &ctx.to).next().is_some() && self.consent.get(&ctx.app).is_some_and(|c| crate::consent::grants_for(c, &ctx.from).contains(&crate::types::Grant::AgentsTools)) { // f54
            return Decision { allow: true, rule: Some(format!("(built-in) agent@{} -> role:{}/* topic:agent.tool.* (agents.tools)", ctx.from, ctx.app)), reason: String::new(), hint: None }; // f54
        } // f54
        // Another app's rule would carry this topic to this target: the
        // message is not that app's (a forged or confused `app`).
        let foreign = self.rules.iter().find(|r| {
            r.app.as_deref().is_some_and(|a| a != ctx.app) && topic_ok(r, &ctx.topic) && end_matches(&r.to, &ctx.to, r.app.as_deref().unwrap_or(""), placement, roster)
        });
        if let Some(r) = foreign {
            let app = if ctx.app.is_empty() { "a non-app message".to_owned() } else { format!("app {}", ctx.app) };
            return Decision {
                allow: false,
                rule: None,
                reason: reason::APP_SCOPE.into(),
                hint: Some(format!("rule '{}' is scoped to app {}; {app} cannot use it", r.text, r.app.as_deref().unwrap_or(""))),
            };
        }
        Decision { allow: false, rule: None, reason: reason::DENIED.into(), hint: Some(self.hint(ctx, placement, roster)) }
    }

    /// The line that would allow `ctx`: a `[talk]` line for app messages whose
    /// ends are this app's roles (or the Mac), else today's `mmux relay allow`.
    ///
    /// The wire carries the sender's node, not its role. A message from the
    /// control node is named `mac` (the Mac UI's panels and `[ui]` requests
    /// come from there, and a `mac ->` line covers them); when the Mac also
    /// hosts roles of the app, the role line is offered as the alternative
    /// for a service there, instead of silently assuming the sender was one. // f43
    fn hint(&self, ctx: &MsgCtx, placement: &Placement, roster: &Roster) -> String {
        let name = |node: &str| roles_on(placement, &ctx.app, node).next().map(str::to_owned).or_else(|| is_mac(node, roster).then(|| "mac".to_owned()));
        if !ctx.app.is_empty() && !is_reserved(&ctx.topic) {
            let from_mac = !ctx.from.is_empty() && is_mac(&ctx.from, roster); // f43
            let from = if from_mac { Some("mac".to_owned()) } else { name(&ctx.from) }; // f43
            if let (Some(f), Some(t)) = (from, name(&ctx.to)) { // f43
                let line = |f: &str| format!("[talk] \"{f} -> {t}\" = [\"topic:{}\"] in {}'s app.toml", ctx.topic, ctx.app); // f43
                let mut roles: Vec<&str> = if from_mac { roles_on(placement, &ctx.app, &ctx.from).collect() } else { Vec::new() }; // f43
                roles.sort_unstable(); // f43
                return match roles.as_slice() { // f43
                    [] => line(&f), // f43
                    rs => format!("{} (from the Mac UI; if a {} service on {} sent it: \"{} -> {t}\")", line(&f), rs.join("/"), ctx.from, rs[0]), // f43
                }; // f43
            }
        }
        format!("mmux relay allow '{} -> {} topic:{}'", ctx.from, ctx.to, ctx.topic)
    }
}
