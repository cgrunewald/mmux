//! Apps and commands (harness/apps/CONTRACTS.md §19.3, §19.4; bead f63). Pure: no I/O.
//!
//! ```text
//!  §19.4 register   app.toml [[commands]] name, title, description?, role, topic, args?, when?
//!                   (+ the older [ui] commands {title, topic, role?} as an alias)
//!                   ──declared(manifest)──► AppCommand{name: "<app>.<name>", role, topic, args…}
//!                   the UI registers them (mmux-ffi app_commands.rs); running one = a bus request
//!                   to role/topic with {args, argv, context}
//!
//!  §19.3 run        ui.commands.run {commands: string|[string], context?} on the UI node
//!                   grant `ui.commands` (any command but FORBIDDEN) or `ui.commands:<name>` entries
//!                   (an allowlist: only those verbs) in the signed Consent of THAT node
//!                   ──check(app, grants, commands)──► Ok | Refusal{reason, message}
//!                   checked twice on the target: mmuxd (words, before the UI sees anything) and the
//!                   UI (parsed commands, mmux-ffi app_commands.rs) — both must pass
//! ```
//!
//! FORBIDDEN (even with `ui.commands`): anything that runs a program or code, types into a pane,
//! answers a sheet or prompt, changes apps or their grants, or runs another app's or a plugin's
//! command. An app can never approve its own grants: `apps` (consent, install, rm …), `press`
//! (Enter in the consent sheet) and `palette` / `picker` (accept a row) are all refused.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::types::{AppManifest, Grant};

/// The daemon → UI bus topic of one authorized run (a local signal to `bus.listen` clients).
pub const RUN_TOPIC: &str = "mmux.ui.commands.run";
/// The UI → daemon request that completes a run (served by the UI node's daemon).
pub const DONE_TOPIC: &str = "mmux.ui.commands.done";
/// The app-socket method (CONTRACTS §19.3).
pub const METHOD: &str = "ui.commands.run";
/// Commands (after splitting chains) per call.
pub const MAX_COMMANDS: usize = 32;
/// Bytes per command string.
pub const MAX_COMMAND_LEN: usize = 4096;
/// `[[commands]]` per app.
pub const MAX_APP_COMMANDS: usize = 64;
/// `data.reason` when no UI is attached to the target node.
pub const NO_UI: &str = "no_ui";

/// Verbs an app never runs through `ui.commands`, with why (shown in the refusal).
pub const FORBIDDEN: &[(&str, &str)] = &[
    ("install-cli", "installs a program"),
    ("exec-and-forget", "runs a shell command"),
    ("js", "runs code"),
    ("js-file", "runs code"),
    ("hooks", "runs the user's lifecycle hooks (shell commands)"),
    ("plugin", "runs a plugin's code"),
    ("herdr", "drives the herdr CLI"),
    ("apps", "changes apps and their consent (an app never approves its own grants)"),
    ("press", "presses keys in a sheet or popover (it could approve a consent)"),
    ("palette", "accepts palette rows"),
    ("picker", "accepts picker rows"),
    ("connect", "answers connection prompts"),
    ("send-keys", "types into a pane"),
    ("send-prefix", "types into a pane"),
    ("paste", "types into a pane"),
    ("talk", "types into an agent's pane"),
    ("agents", "controls agent sessions"),
    ("git", "changes repositories"),
    ("worktree", "creates worktrees"),
    ("open", "opens files and programs on a host (open-url opens https links)"),
    ("copy", "writes the clipboard"),
    ("repeat", "repeats the user's last command"),
    ("system", "sends system events"),
    ("relay", "changes the relay"),
    ("quit", "quits the app"),
];

/// Subcommands of a FORBIDDEN verb an app may run all the same (with `ui.commands` or `ui.commands:<verb>`),
/// with why. GH #22: `agents attach` only shows a managed session's pane in a tab; it never types into the
/// session, changes its mode or takes control (`agents release|tag|untag|alerts|…` stay refused).
pub const ALLOWED_SUBCOMMANDS: &[(&str, &str, &str)] = &[("agents", "attach", "shows a managed agent session's pane")];

/// `verb sub` is in [`ALLOWED_SUBCOMMANDS`].
pub fn subcommand_allowed(verb: &str, sub: Option<&str>) -> bool {
    sub.is_some_and(|sub| ALLOWED_SUBCOMMANDS.iter().any(|(v, s, _)| *v == verb && *s == sub))
}

/// Flags that make an otherwise allowed command spawn a program.
pub const FORBIDDEN_FLAGS: &[&str] = &["--cmd"];

// ------------------------------------------------------------------ manifest

/// One argument of an app command (`args = [{ name = "repo", type = "string" }]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArgDecl {
    pub name: String,
    /// `string` (default) | `int` | `dir` | `ref` | `enum`.
    #[serde(rename = "type")]
    pub kind: String,
    /// `enum` values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    pub required: bool,
    /// Takes the remaining words (last argument only).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rest: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl Default for ArgDecl {
    fn default() -> Self {
        ArgDecl { name: String::new(), kind: "string".into(), values: Vec::new(), required: true, rest: false, description: None }
    }
}

/// `[[commands]]` in app.toml.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppCommandDecl {
    /// `[a-z0-9_-]{1,32}`; registered as `<app>.<name>`.
    pub name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The role the request goes to.
    pub role: String,
    /// The request topic (in the role's `serve`).
    pub topic: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<ArgDecl>,
    /// A `when` expression (key-binding language): shown / runnable only when true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// Keys of one `[[commands]]` table (manifest unknown-key check).
pub const DECL_KEYS: &[&str] = &["name", "title", "description", "role", "topic", "args", "when"];
/// Keys of one `args` entry.
pub const ARG_KEYS: &[&str] = &["name", "type", "values", "required", "rest", "description"];
/// Argument types.
pub const ARG_KINDS: &[&str] = &["string", "int", "dir", "ref", "enum"];

/// A command an app registers (resolved: full name, role).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCommand {
    /// `<app>.<name>`.
    pub name: String,
    pub app: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub role: String,
    pub topic: String,
    #[serde(default)]
    pub args: Vec<ArgDecl>,
    #[serde(default)]
    pub when: Option<String>,
}

/// `[a-z0-9_-]{1,32}`.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// An allowlist entry of `ui.commands:<name>`: a verb or a runtime name, `[a-z0-9._-]{1,64}`.
pub fn allow_entry(s: &str) -> Option<&str> {
    let ok = !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-' || b == b'.') && !s.starts_with('.') && !s.ends_with('.');
    ok.then_some(s)
}

/// The `[ui] commands` alias's name: the topic without a leading `<app>.`, dots → `-`.
pub fn alias_name(app: &str, topic: &str) -> String {
    let t = topic.strip_prefix(&format!("{app}.")).unwrap_or(topic);
    t.chars().map(|c| if c == '.' { '-' } else { c.to_ascii_lowercase() }).filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(32).collect()
}

fn serving_role(m: &AppManifest, topic: &str) -> Option<String> {
    m.roles.iter().find(|(_, r)| r.serve.iter().any(|p| mmux_proto::relay::topic_matches(p, topic))).map(|(n, _)| n.clone())
}

/// Every command `m` registers: `[[commands]]`, then `[ui] commands` (a name already taken is skipped;
/// an alias without `role` goes to the role that serves its topic, none → skipped).
pub fn declared(m: &AppManifest) -> Vec<AppCommand> {
    let mut out: Vec<AppCommand> = Vec::new();
    let mut seen = BTreeSet::new();
    for d in m.commands.iter().take(MAX_APP_COMMANDS) {
        if !valid_name(&d.name) || !seen.insert(d.name.clone()) {
            continue;
        }
        out.push(AppCommand {
            name: format!("{}.{}", m.name, d.name),
            app: m.name.clone(),
            title: d.title.clone(),
            description: d.description.clone().unwrap_or_default(),
            role: d.role.clone(),
            topic: d.topic.clone(),
            args: d.args.clone(),
            when: d.when.clone(),
        });
    }
    for c in &m.ui.commands {
        let name = alias_name(&m.name, &c.topic);
        let Some(role) = c.role.clone().or_else(|| serving_role(m, &c.topic)) else { continue };
        if !valid_name(&name) || out.len() >= MAX_APP_COMMANDS || !seen.insert(name.clone()) {
            continue;
        }
        out.push(AppCommand { name: format!("{}.{name}", m.name), app: m.name.clone(), title: c.title.clone(), description: String::new(), role, topic: c.topic.clone(), args: Vec::new(), when: None });
    }
    out
}

/// Problems with `[[commands]]` entry `d` of `m`: `(field, message)` (manifest.rs adds positions).
pub fn check_decl(m: &AppManifest, d: &AppCommandDecl) -> Vec<(&'static str, String)> {
    let mut e = Vec::new();
    if !valid_name(&d.name) {
        e.push(("name", format!("command name `{}`: want [a-z0-9_-]{{1,32}}", d.name)));
    }
    if d.title.trim().is_empty() {
        e.push(("title", format!("command `{}` needs a title", d.name)));
    }
    match m.roles.get(&d.role) {
        None => e.push(("role", format!("command `{}`: no role `{}` in this app", d.name, d.role))),
        Some(r) if !r.serve.iter().any(|p| mmux_proto::relay::topic_matches(p, &d.topic)) => {
            e.push(("topic", format!("command `{}`: role `{}` does not serve `{}` (add it to its serve)", d.name, d.role, d.topic)))
        }
        Some(_) => {}
    }
    if !mmux_proto::relay::topic_valid(&d.topic) {
        e.push(("topic", format!("command `{}`: invalid topic `{}`", d.name, d.topic)));
    }
    let mut names = BTreeSet::new();
    for (i, a) in d.args.iter().enumerate() {
        if !valid_name(&a.name) || !names.insert(a.name.clone()) {
            e.push(("args", format!("command `{}`: argument `{}`: want a unique [a-z0-9_-]{{1,32}} name", d.name, a.name)));
        }
        if !ARG_KINDS.contains(&a.kind.as_str()) {
            e.push(("args", format!("command `{}`: argument `{}`: type `{}` is not one of {}", d.name, a.name, a.kind, ARG_KINDS.join("|"))));
        }
        if (a.kind == "enum") == a.values.is_empty() {
            e.push(("args", format!("command `{}`: argument `{}`: `values` goes with type enum (and only enum)", d.name, a.name)));
        }
        if a.rest && i + 1 != d.args.len() {
            e.push(("args", format!("command `{}`: argument `{}`: only the last argument takes the rest", d.name, a.name)));
        }
    }
    e
}

/// `[[commands]]` names declared twice (manifest.rs reports them).
pub fn duplicates(m: &AppManifest) -> Vec<String> {
    let mut seen = BTreeSet::new();
    m.commands.iter().filter(|d| !seen.insert(d.name.clone())).map(|d| d.name.clone()).collect()
}

/// The `ui.commands` grants the app's roles declare (an allowlist entry implies `ui.commands`).
/// Consent asks for them on the UI node (the roster's control node), where the UI checks them.
pub fn ui_grants(m: &AppManifest) -> BTreeSet<Grant> {
    let mut g: BTreeSet<Grant> = m.roles.values().flat_map(|r| r.grants.iter()).filter(|g| matches!(g, Grant::UiCommands | Grant::UiCommand(_))).cloned().collect();
    if !g.is_empty() {
        g.insert(Grant::UiCommands);
    }
    g
}

/// The allowlist in `grants`, if any (`None` = every command not FORBIDDEN).
pub fn allowlist(grants: &BTreeSet<Grant>) -> Option<BTreeSet<String>> {
    let l: BTreeSet<String> = grants.iter().filter_map(|g| if let Grant::UiCommand(n) = g { Some(n.clone()) } else { None }).collect();
    (!l.is_empty()).then_some(l)
}

// ------------------------------------------------------------------ runs

/// `ui.commands.run` params.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RunParams {
    /// One string (a chain `a; b` is fine) or a list.
    #[serde(deserialize_with = "string_or_list")]
    pub commands: Vec<String>,
    #[serde(default)]
    pub context: serde_json::Value,
}

fn string_or_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Sl {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Sl::deserialize(d)? {
        Sl::One(s) => vec![s],
        Sl::Many(v) => v,
    })
}

/// The daemon → UI message of one authorized run ([`RUN_TOPIC`] data).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiRun {
    pub id: String,
    pub app: String,
    pub role: String,
    /// The caller's node.
    pub node: String,
    pub commands: Vec<String>,
    pub context: serde_json::Value,
}

/// One command's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiResult {
    pub command: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The UI → daemon answer ([`DONE_TOPIC`] data); `refused` = the UI's own check said no.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiDone {
    pub id: String,
    pub ok: bool,
    pub results: Vec<UiResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refusal>,
}

/// Why a run is refused: a §13 reason (`grant_missing`, `denied`) and the text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Refusal {
    pub reason: String,
    pub message: String,
}

impl Refusal {
    pub fn denied(message: String) -> Refusal {
        Refusal { reason: mmux_proto::fleet::reason::DENIED.into(), message }
    }
}

/// Split command strings into commands (words), as the command language does: `;` and newlines
/// separate commands outside quotes; `'…'`, `"…"` and backslashes quote.
pub fn split(commands: &[String]) -> Result<Vec<Vec<String>>, String> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for c in commands {
        if c.len() > MAX_COMMAND_LEN {
            return Err(format!("a command is {} bytes (max {MAX_COMMAND_LEN})", c.len()));
        }
        let (mut words, mut w, mut in_word) = (Vec::new(), String::new(), false);
        let mut it = c.chars();
        let mut quote: Option<char> = None;
        while let Some(ch) = it.next() {
            match (quote, ch) {
                (Some(q), x) if x == q => quote = None,
                (Some('"'), '\\') | (None, '\\') => {
                    if let Some(n) = it.next() {
                        w.push(n);
                    }
                    in_word = true;
                }
                (Some(_), x) => w.push(x),
                (None, '\'' | '"') => {
                    quote = Some(ch);
                    in_word = true;
                }
                (None, ';' | '\n') => {
                    flush(&mut words, &mut w, &mut in_word);
                    if !words.is_empty() {
                        out.push(std::mem::take(&mut words));
                    }
                }
                (None, x) if x.is_whitespace() => flush(&mut words, &mut w, &mut in_word),
                (None, x) => {
                    w.push(x);
                    in_word = true;
                }
            }
        }
        if quote.is_some() {
            return Err(format!("unclosed quote in `{c}`"));
        }
        flush(&mut words, &mut w, &mut in_word);
        if !words.is_empty() {
            out.push(words);
        }
    }
    if out.is_empty() {
        return Err("no command to run".into());
    }
    if out.len() > MAX_COMMANDS {
        return Err(format!("{} commands (max {MAX_COMMANDS})", out.len()));
    }
    Ok(out)
}

fn flush(words: &mut Vec<String>, w: &mut String, in_word: &mut bool) {
    if *in_word {
        words.push(std::mem::take(w));
        *in_word = false;
    }
}

/// Why `app` may not run a command with verb `verb` (FORBIDDEN, another namespace), if it may not.
pub fn verb_refusal(app: &str, verb: &str) -> Option<String> {
    if verb.contains('.') {
        return (!verb.starts_with(&format!("{app}."))).then(|| format!("`{verb}` is another app's or a plugin's command: an app runs only its own (`{app}.*`) and builtin commands"));
    }
    FORBIDDEN.iter().find(|(v, _)| *v == verb).map(|(v, why)| format!("`{v}` {why}: apps can never run it, even with ui.commands"))
}

/// Why words `w` (one command) may not run, if they may not: the verb ([`verb_refusal`]) or a flag
/// in [`FORBIDDEN_FLAGS`].
pub fn words_refusal(app: &str, w: &[String]) -> Option<String> {
    let verb = w.first()?;
    if let Some(r) = verb_refusal(app, verb).filter(|_| !subcommand_allowed(verb, w.get(1).map(String::as_str))) {
        return Some(r);
    }
    w.iter().find(|x| FORBIDDEN_FLAGS.iter().any(|f| *x == f || x.starts_with(&format!("{f}=")))).map(|f| format!("`{verb} {f}` spawns a program: apps can never run it, even with ui.commands"))
}

/// Whether `verb` (or the full runtime name) is on the allowlist.
pub fn allowed_by(list: &BTreeSet<String>, verb: &str) -> bool {
    list.contains(verb)
}

/// The target-side check (§19.3): `grants` = the app's grants on THIS node (signed Consent, not
/// revoked). Ok = every command may run.
pub fn check(app: &str, grants: &BTreeSet<Grant>, commands: &[String]) -> Result<Vec<Vec<String>>, Refusal> {
    let list = allowlist(grants);
    if !grants.contains(&Grant::UiCommands) && list.is_none() {
        return Err(Refusal { reason: mmux_proto::fleet::reason::GRANT_MISSING.into(), message: format!("{app} has no `ui.commands` grant on this node") });
    }
    let parts = split(commands).map_err(|e| Refusal { reason: "invalid".into(), message: e })?;
    for w in &parts {
        if let Some(r) = words_refusal(app, w) {
            return Err(Refusal::denied(r));
        }
        if let Some(l) = &list {
            if !allowed_by(l, &w[0]) {
                return Err(Refusal::denied(format!("`{}` is not in {app}'s ui.commands allowlist ({})", w[0], l.iter().cloned().collect::<Vec<_>>().join(", "))));
            }
        }
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(v: &[&str]) -> BTreeSet<Grant> {
        v.iter().map(|s| s.parse().unwrap()).collect()
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn agents_attach_is_the_one_agents_verb_apps_may_run() {
        // GH #22: with ui.commands or ui.commands:agents, `agents attach` runs; every other agents verb is refused
        for grants in [g(&["ui.commands"]), g(&["ui.commands:agents"])] {
            assert!(check("f", &grants, &s(&["agents attach as-01MA0 --background"])).is_ok());
            assert!(check("f", &grants, &s(&["agents attach as-01MA0 --workspace 2"])).is_ok());
            for bad in ["agents release as-01MA0", "agents tag as-01MA0 k=v", "agents untag as-01MA0 k", "agents alerts off", "agents", "agents attachx as-1"] {
                assert_eq!(check("f", &grants, &s(&[bad])).unwrap_err().reason, "denied", "{bad}");
            }
        }
        // the grant is still needed, and an allowlist without `agents` still refuses it
        assert!(check("f", &g(&[]), &s(&["agents attach as-1"])).is_err());
        assert_eq!(check("f", &g(&["ui.commands:split"]), &s(&["agents attach as-1"])).unwrap_err().reason, "denied");
    }

    #[test]
    fn grant_forms_round_trip() {
        for w in ["ui.commands", "ui.commands:split", "ui.commands:open-url", "ui.commands:gh-prs.refresh"] {
            let x: Grant = w.parse().unwrap();
            assert_eq!(x.to_string(), w);
        }
        for bad in ["ui.commands:", "ui.commands:Split", "ui.commands:a b", "ui.commands:.x"] {
            assert!(bad.parse::<Grant>().is_err(), "{bad}");
        }
    }

    #[test]
    fn split_follows_the_command_language() {
        assert_eq!(split(&s(&["split right; focus left"])).unwrap(), vec![s(&["split", "right"]), s(&["focus", "left"])]);
        assert_eq!(split(&s(&["say 'a; b'", "notify \"x\\\"y\""])).unwrap(), vec![s(&["say", "a; b"]), s(&["notify", "x\"y"])]);
        assert!(split(&s(&["say 'open"])).is_err());
        assert!(split(&s(&[" ; "])).is_err());
        assert!(split(&vec!["zoom".to_string(); MAX_COMMANDS + 1]).is_err());
    }

    #[test]
    fn check_grant_allowlist_forbidden() {
        let cmds = s(&["split right; focus left"]);
        assert_eq!(check("a", &g(&[]), &cmds).unwrap_err().reason, "grant_missing");
        assert_eq!(check("a", &g(&["ui.commands"]), &cmds).unwrap().len(), 2);
        // allowlist: only listed verbs
        assert!(check("a", &g(&["ui.commands", "ui.commands:split", "ui.commands:focus"]), &cmds).is_ok());
        let e = check("a", &g(&["ui.commands", "ui.commands:split"]), &cmds).unwrap_err();
        assert_eq!(e.reason, "denied");
        assert!(e.message.contains("`focus` is not in a's ui.commands allowlist"), "{}", e.message);
        // an allowlist entry alone is enough (it implies the grant)
        assert!(check("a", &g(&["ui.commands:split", "ui.commands:focus"]), &cmds).is_ok());
        // forbidden, even with the grant and even when allowlisted
        for bad in ["install-cli", "exec-and-forget 'rm -rf /'", "apps consent approve a", "press enter", "zoom; send-keys x", "split right --cmd htop", "split right --cmd=htop", "other.cmd", "palette"] {
            let e = check("a", &g(&["ui.commands", "ui.commands:install-cli", "ui.commands:apps", "ui.commands:split"]), &s(&[bad])).unwrap_err();
            assert_eq!(e.reason, "denied", "{bad}");
        }
        // its own runtime commands are fine; quoting cannot hide a verb
        assert!(check("a", &g(&["ui.commands"]), &s(&["a.refresh", "say 'install-cli'"])).is_ok());
        assert!(check("a", &g(&["ui.commands"]), &s(&["say x\ninstall-cli"])).is_err());
    }

    #[test]
    fn declared_merges_alias_and_validates() {
        let m = AppManifest::parse(
            r#"
name = "gh-prs"
version = "1"
[roles.prs]
place = { count = 1 }
service = { exec = ["node", "x.mjs"] }
serve = ["prs.*"]
grants = ["ui.commands:open-url"]
[[commands]]
name = "refresh"
title = "Refresh pull requests"
role = "prs"
topic = "prs.refresh"
args = [{ name = "repo", required = false }]
[ui]
commands = [{ title = "Summary", topic = "prs.summary" }, { title = "Again", topic = "prs.refresh" }]
"#,
        )
        .unwrap();
        let d = declared(&m);
        assert_eq!(d.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["gh-prs.refresh", "gh-prs.prs-summary", "gh-prs.prs-refresh"]);
        assert_eq!(d[1].role, "prs");
        assert_eq!(ui_grants(&m), g(&["ui.commands", "ui.commands:open-url"]));
        let bad = AppManifest::parse(
            r#"
name = "x"
version = "1"
[roles.r]
place = { count = 1 }
service = { exec = ["x"] }
serve = ["x.a"]
[[commands]]
name = "Bad"
title = ""
role = "r"
topic = "x.b"
[[commands]]
name = "ok"
title = "t"
role = "nope"
topic = "x.a"
bogus = 1
"#,
        )
        .unwrap_err();
        let text: Vec<String> = bad.iter().map(|d| d.msg.clone()).collect();
        for want in ["command name `Bad`", "needs a title", "does not serve `x.b`", "no role `nope`", "bogus"] {
            assert!(text.iter().any(|t| t.contains(want)), "{want}: {text:?}");
        }
    }

    #[test]
    fn consent_asks_ui_commands_on_the_ui_node_only() {
        use crate::types::{AppPlacement, Machine, RolePlacement, Roster};
        let m = AppManifest::parse("name = \"gh\"\nversion = \"1\"\n[roles.prs]\nplace = { count = 1 }\nservice = { exec = [\"x\"] }\nserve = [\"prs.*\"]\ngrants = [\"ui.commands:open-url\", \"secrets:T\"]\n[[secrets]]\nname = \"T\"\nroles = [\"prs\"]\n").unwrap();
        let mut roster = Roster::default();
        roster.machines.insert("mac".into(), Machine { control: true, ..Default::default() });
        roster.machines.insert("ghbox".into(), Machine::default());
        let mut pl = AppPlacement::default();
        pl.roles.insert("prs".into(), RolePlacement { nodes: vec!["ghbox".into()], ..Default::default() });
        let p = crate::consent::plan(&m, &pl, &roster, None);
        assert_eq!(p.machines["ghbox"].grants, g(&["secrets:T"]), "ui.commands is not asked where the role runs");
        assert_eq!(p.machines["mac"].grants, g(&["ui.commands", "ui.commands:open-url"]), "but on the UI node");
        assert!(p.machines["mac"].roles.is_empty());
    }

}
