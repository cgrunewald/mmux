//! Permission policy (design §10 "Permissions") and activation matching.

use mmux_plugin_sdk::protocol::method;
use mmux_plugin_sdk::Permission;
use mmux_proto::methods::topic_matches;
use serde_json::Value;

/// What a plugin→host call needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Always allowed (host-local UI calls, metadata).
    Free,
    Needs(Permission),
    /// Never allowed from a plugin (plugin management, raw channels, subscriptions
    /// are managed by the host).
    Denied,
}

/// Required access for a plugin→host method. Daemon method names are the §6 names;
/// anything not listed here is denied.
///
/// - `pane.read` (output stream): session/layout/nvim listing, snapshots, and
///   `pane.attach`/`pane.detach`, which stream a pane's output to the plugin as
///   `pane.output` events.
/// - `pane.write` (input): `pane.write` itself, plus focus/resize/layout/rename,
///   `pane.rerun` and nvim commands.
pub fn access_for(m: &str) -> Access {
    use Access::*;
    use Permission::*;
    match m {
        method::VIEW_UPDATE | method::NOTIFY | method::SUBSCRIBE | method::PANE_DECORATE | "host.info" => Free,
        method::FS_READ => Needs(FsRead),
        "git.status" | "git.diff" | "git.log" | "repo.list" | "worktree.list" => Needs(GitRead),
        "git.stage" | "git.unstage" | "git.discard" | "git.commit" | "git.checkout" | "git.fetch" | "worktree.create"
        | "worktree.remove" | "repo.add" | "repo.remove" => Needs(GitWrite),
        "session.list" | "layout.get" | "pane.snapshot" | "nvim.list" | "pane.attach" | "pane.detach" => Needs(PaneRead),
        "pane.write" | "pane.rerun" | "pane.kill" | "pane.resize" | "pane.focus" | "layout.put" | "session.rename"
        | "nvim.open" | "nvim.exec" => Needs(PaneWrite),
        "pane.spawn" | "session.create" | "session.kill" | "session.respawn" => Needs(PaneSpawn),
        // bus (docs/relay.html "Plugin bus"); bus.deliver/reply/ack/listen and
        // relay.* are the relay's and the CLI's, never a plugin's.
        "bus.publish" => Needs(BusPublish),
        _ => Denied,
    }
}

/// Who may *receive* an event topic. Default deny: a topic family not listed
/// here never reaches a plugin (review-2 F2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventAccess {
    Needs(Permission),
    Denied,
}

/// Permission needed to receive `topic`.
///
/// - `pane.*`, `session.*`, `nvim.*` → `pane.read` (`nvim.buffer`,
///   `nvim.cursor` and `nvim.diagnostics` carry buffer paths, cursor
///   positions and diagnostics text: what's on screen, so `pane.read`)
/// - `git.*`, `worktree.*`, `repo.*` → `git.read`
/// - everything else is denied, in particular `resource.*` (inspector
///   resources belong to the client connection that opened them and carry
///   file bytes from anywhere on the host), `plugin.*` (other plugins'
///   notifications), `snapshot.*` and `host.*` (per-connection plumbing).
pub fn event_access(topic: &str) -> EventAccess {
    let family = topic.split('.').next().unwrap_or("");
    match topic {
        "nvim.buffer" | "nvim.cursor" | "nvim.diagnostics" => return EventAccess::Needs(Permission::PaneRead),
        _ => {}
    }
    match family {
        "pane" | "session" | "nvim" => EventAccess::Needs(Permission::PaneRead),
        "git" | "worktree" | "repo" => EventAccess::Needs(Permission::GitRead),
        _ => EventAccess::Denied,
    }
}

/// Permission needed to *receive* an event topic; `None` = never delivered.
pub fn event_permission(topic: &str) -> Option<Permission> {
    match event_access(topic) {
        EventAccess::Needs(p) => Some(p),
        EventAccess::Denied => None,
    }
}

/// May a plugin holding `grants` receive `topic`?
pub fn event_allowed(topic: &str, grants: &std::collections::BTreeSet<Permission>) -> bool {
    match event_access(topic) {
        EventAccess::Needs(p) => grants.contains(&p),
        EventAccess::Denied => false,
    }
}

/// Something that can start a plugin.
#[derive(Debug, Clone, Copy)]
pub enum Trigger<'a> {
    Startup,
    Event { topic: &'a str, data: &'a Value },
    Command(&'a str),
    View(&'a str),
    /// A bus signal with this topic (`signal:<pattern>` entries).
    Signal(&'a str),
}

/// Glob with `*` wildcards anywhere (`pr-status.*`, `*`, `a*b`). Linear: a manifest pattern like `*a*a*a…b`
/// used to backtrack exponentially on every event (fuzz/regressions/plugin_manifest/star-backtrack).
pub fn glob(pat: &str, s: &str) -> bool {
    let (p, s) = (pat.as_bytes(), s.as_bytes());
    let (mut i, mut j) = (0, 0);
    // after the last `*`: its pattern index and the text index it currently absorbs up to
    let mut star: Option<(usize, usize)> = None;
    while j < s.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == s[j] {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == b'*')
}

/// Worktree events: `worktree.*` and `git.*` topics.
pub fn is_worktree_topic(topic: &str) -> bool { topic.starts_with("worktree.") || topic.starts_with("git.") }

fn worktree_key(data: &Value) -> Option<&str> {
    data.get("worktree")
        .and_then(Value::as_str)
        .or_else(|| data.get("worktree").and_then(|w| w.get("id")).and_then(Value::as_str))
        .or_else(|| data.get("path").and_then(Value::as_str))
}

/// Does any activation entry match `t`?
pub fn activation_matches(patterns: &[String], t: Trigger<'_>) -> bool {
    patterns.iter().any(|a| {
        if a == "*" || a == "startup" {
            return matches!(t, Trigger::Startup);
        }
        let Some((kind, pat)) = a.split_once(':') else { return false };
        match (kind, t) {
            ("event", Trigger::Event { topic, .. }) => topic_matches(pat, topic),
            ("worktree", Trigger::Event { topic, data }) => {
                is_worktree_topic(topic) && (pat == "*" || worktree_key(data).is_some_and(|k| glob(pat, k)))
            }
            ("command", Trigger::Command(id)) => glob(pat, id),
            ("view", Trigger::View(id)) => glob(pat, id),
            ("signal", Trigger::Signal(topic)) => mmux_proto::relay::topic_matches(pat, topic),
            _ => false,
        }
    })
}

/// Default subscriptions implied by the activation entries.
pub fn implied_subscriptions(patterns: &[String]) -> Vec<String> {
    let mut out = vec![];
    for a in patterns {
        match a.split_once(':') {
            Some(("event", pat)) => out.push(pat.to_owned()),
            Some(("worktree", _)) => {
                out.push("worktree.*".into());
                out.push("git.*".into());
            }
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn access_table() {
        assert_eq!(access_for("git.status"), Access::Needs(Permission::GitRead));
        assert_eq!(access_for("git.commit"), Access::Needs(Permission::GitWrite));
        assert_eq!(access_for("pane.snapshot"), Access::Needs(Permission::PaneRead));
        assert_eq!(access_for("pane.kill"), Access::Needs(Permission::PaneWrite));
        assert_eq!(access_for("pane.spawn"), Access::Needs(Permission::PaneSpawn));
        assert_eq!(access_for("fs.read"), Access::Needs(Permission::FsRead));
        assert_eq!(access_for("notify"), Access::Free);
        assert_eq!(access_for("plugin.install"), Access::Denied);
        assert_eq!(access_for("host.subscribe"), Access::Denied);
        assert_eq!(access_for("made.up"), Access::Denied);
        assert_eq!(access_for("bus.publish"), Access::Needs(Permission::BusPublish));
        for m in ["bus.deliver", "bus.reply", "bus.ack", "bus.listen", "relay.attach", "relay.listen", "hook.install"] {
            assert_eq!(access_for(m), Access::Denied, "{m}");
        }
    }

    #[test]
    fn signal_activation() {
        let p: Vec<String> = vec!["signal:deploy.*".into(), "event:deploy.done".into()];
        assert!(activation_matches(&p, Trigger::Signal("deploy.done")));
        assert!(!activation_matches(&p, Trigger::Signal("deploy.a.b")), "`*` is one segment");
        assert!(!activation_matches(&p, Trigger::Signal("other")));
        // a daemon event never matches a signal entry, a signal never matches an event entry
        assert!(!activation_matches(&["signal:deploy.done".to_string()], Trigger::Event { topic: "deploy.done", data: &json!({}) }));
        assert!(!activation_matches(&["event:x.y".to_string()], Trigger::Signal("x.y")));
        assert!(activation_matches(&["signal:deploy.**".to_string()], Trigger::Signal("deploy.a.b")));
        assert!(implied_subscriptions(&p) == vec!["deploy.done"], "signal entries imply no event subscription");
    }

    #[test]
    fn globs() {
        assert!(glob("*", "") && glob("pr-status.*", "pr-status.open") && glob("a*c", "abbbc"));
        assert!(!glob("pr-status.*", "other.open") && !glob("a*c", "abcd"));
        assert!(glob("a**", "a") && glob("*.*", "a.b") && !glob("*.*", "ab") && glob("a*b*c", "aXbYbZc") && !glob("", "a"));
        // fuzz finding: exponential backtracking
        let t = std::time::Instant::now();
        assert!(!glob(&format!("{}b", "*a".repeat(40)), &"a".repeat(200)));
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn activation() {
        let p: Vec<String> = vec!["worktree:*".into(), "command:pr.*".into(), "event:pane.bell".into()];
        let d = json!({"worktree": "01H"});
        assert!(activation_matches(&p, Trigger::Event { topic: "git.changed", data: &d }));
        assert!(activation_matches(&p, Trigger::Event { topic: "pane.bell", data: &d }));
        assert!(!activation_matches(&p, Trigger::Event { topic: "pane.title", data: &d }));
        assert!(activation_matches(&p, Trigger::Command("pr.open")));
        assert!(!activation_matches(&p, Trigger::Command("x.open")));
        assert!(!activation_matches(&p, Trigger::Startup));
        assert!(activation_matches(&["*".to_string()], Trigger::Startup));
        let only = vec!["worktree:01H*".to_string()];
        assert!(activation_matches(&only, Trigger::Event { topic: "worktree.changed", data: &d }));
        assert!(!activation_matches(&only, Trigger::Event { topic: "worktree.changed", data: &json!({"worktree": "02X"}) }));
        assert_eq!(implied_subscriptions(&p), vec!["git.*", "pane.bell", "worktree.*"]);
    }

    #[test]
    fn event_perms() {
        use std::collections::BTreeSet;
        assert_eq!(event_permission("pane.bell"), Some(Permission::PaneRead));
        assert_eq!(event_permission("git.changed"), Some(Permission::GitRead));
        assert_eq!(event_permission("session.changed"), Some(Permission::PaneRead));
        assert_eq!(event_permission("nvim.attached"), Some(Permission::PaneRead));
        // default deny
        for t in ["resource.changed", "plugin.notify", "plugin.view_updated", "snapshot.chunk", "host.events_lagged", "made.up", ""] {
            assert_eq!(event_access(t), EventAccess::Denied, "{t}");
        }
        let none = BTreeSet::new();
        let all: BTreeSet<Permission> = Permission::ALL.into_iter().collect();
        for t in mmux_proto::events::TOPICS {
            assert!(!event_allowed(t, &none), "{t} reached a plugin with no permissions");
        }
        assert!(!event_allowed("resource.changed", &all));
        assert!(event_allowed("session.changed", &all));
    }

    #[test]
    fn nvim_events_need_pane_read_and_discard_needs_git_write() {
        use std::collections::BTreeSet;
        let only = |p: Permission| -> BTreeSet<Permission> { [p].into_iter().collect() };
        for t in ["nvim.buffer", "nvim.cursor", "nvim.diagnostics"] {
            assert!(mmux_proto::events::TOPICS.contains(&t), "{t} is a real topic");
            assert_eq!(event_access(t), EventAccess::Needs(Permission::PaneRead), "{t}");
            assert!(event_allowed(t, &only(Permission::PaneRead)), "{t}");
            for p in Permission::ALL.into_iter().filter(|p| *p != Permission::PaneRead) {
                assert!(!event_allowed(t, &only(p)), "{t} reached a plugin holding only {p:?}");
            }
        }
        assert_eq!(access_for("git.discard"), Access::Needs(Permission::GitWrite));
        // git.read alone is not enough to throw changes away
        assert_ne!(access_for("git.discard"), Access::Needs(Permission::GitRead));
    }

    #[test]
    fn pane_permissions_cover_their_methods() {
        assert_eq!(access_for("pane.write"), Access::Needs(Permission::PaneWrite));
        assert_eq!(access_for("pane.rerun"), Access::Needs(Permission::PaneWrite));
        assert_eq!(access_for("pane.attach"), Access::Needs(Permission::PaneRead));
        assert_eq!(access_for("pane.detach"), Access::Needs(Permission::PaneRead));
        assert_eq!(access_for("pane.set_private"), Access::Denied);
        assert_eq!(access_for("resource.open"), Access::Denied);
    }
}
