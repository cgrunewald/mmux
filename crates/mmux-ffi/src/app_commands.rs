//! Apps run and register commands in the UI (harness/apps/CONTRACTS.md §19.3, §19.4; bead f63).
//!
//! ```text
//!  service ── ui.commands.run ──► the Mac's mmuxd: grant / allowlist / forbidden (uicommands.rs)
//!     └► signal mmux.ui.commands.run {id, app, role, node, commands, context}
//!        to this daemon's bus.listen clients only (hops 0, app "", from = the daemon's node)
//!  on_run (here, the UI's local HostConn):
//!     1. only that shape is trusted (a relayed message has hops ≥ 1, an app's has app ≠ "")
//!     2. checks AGAIN on the parsed commands, with the app's grants on this node from the
//!        controller's signed Policy (aliases / spellings the daemon's word check can't see)
//!     3. runs each command (Intent::Commands), an error toast = that command failed; stops there
//!     4. request mmux.ui.commands.done {id, ok, results | refused} to the daemon ─► the caller
//!  panel_run: mmux.app.commands.run from a web panel: the same check (2) and run (3), no daemon
//!
//!  registry: AppsStatus ─► model sync_app_commands: <app>.<name> (Handler::Bus{app, role, topic})
//!            local host connect ─► plugin.list ─► Intent::RegisterCommands per plugin
//!            (<plugin>.<id>, Handler::Plugin)
//!  Handler::Bus run ─► run_bus: app.ui.request {args (typed), argv, context} to role/topic
//! ```
//!
//! Command text is logged at trace only.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mmux_fleet::commands::{self as fc, Refusal, UiDone, UiResult, UiRun};
use mmux_fleet::Grant;
use mmux_fleetctl::link::{json_to_value, value_to_json};
use mmux_model::command::{self, Command};
use mmux_model::registry::{ArgKind, ArgSpec, CommandSpec, Handler, Source};
use mmux_model::store::Intent;
use mmux_proto::fleet::panel_err;
use mmux_proto::relay::{BusKind, BusMsg, BusPublishParams};
use serde_json::{json, Value};

use crate::core::{HostHandle, Inner};
use crate::webpanel::PanelErr;

/// How long an app command's request waits for its role.
pub const BUS_TIMEOUT_MS: u64 = 10_000;

/// A declared command (mmux-fleet) → the model's row (typed args).
pub fn model_command(c: &fc::AppCommand) -> mmux_model::apps::AppCommand {
    mmux_model::apps::AppCommand {
        app: c.app.clone(),
        title: c.title.clone(),
        role: Some(c.role.clone()),
        topic: c.topic.clone(),
        label: String::new(),
        name: c.name.clone(),
        description: c.description.clone(),
        args: c
            .args
            .iter()
            .map(|a| ArgSpec {
                name: a.name.clone(),
                kind: serde_json::from_value(json!(a.kind)).unwrap_or(ArgKind::String),
                values: a.values.clone(),
                required: a.required,
                switch: false,
                rest: a.rest,
                description: a.description.clone(),
            })
            .collect(),
        when: c.when.clone(),
    }
}

/// The verb a parsed command is allowed or refused by: the first word of its spec name
/// (`focus pane` → `focus`), a runtime command's full name.
fn verb_of(c: &Command) -> String {
    match c {
        Command::Run { name, .. } => name.clone(),
        c => c.spec_name().split(' ').next().unwrap_or_default().to_owned(),
    }
}

/// The UI's own check (§19.3): the daemon's ([`fc::check`]) on the words, then every PARSED
/// command again: its verb (forbidden, another namespace, the allowlist) and `split --cmd`.
/// Ok = the commands to run, in order.
pub fn check(app: &str, grants: &BTreeSet<Grant>, commands: &[String]) -> Result<Vec<Command>, Refusal> {
    fc::check(app, grants, commands)?;
    let list = fc::allowlist(grants);
    let mut out = Vec::new();
    for text in commands {
        let parsed = command::parse_chain(text).map_err(|e| Refusal { reason: "invalid".into(), message: e.message })?;
        for c in parsed {
            let verb = verb_of(&c);
            // GH #22: `agents attach` is allowed under the forbidden `agents` verb (fc::ALLOWED_SUBCOMMANDS)
            let sub_ok = matches!(&c, Command::Agents(mmux_model::command::AgentsCmd::Attach { .. })) && fc::subcommand_allowed(&verb, Some("attach"));
            if let Some(r) = fc::verb_refusal(app, &verb).filter(|_| !sub_ok) {
                return Err(Refusal::denied(r));
            }
            if matches!(&c, Command::Split { cmd: Some(_), .. }) {
                return Err(Refusal::denied(format!("`{verb} --cmd` spawns a program: apps can never run it, even with ui.commands")));
            }
            if list.as_ref().is_some_and(|l| !fc::allowed_by(l, &verb)) {
                return Err(Refusal::denied(format!("`{verb}` is not in {app}'s ui.commands allowlist")));
            }
            out.push(c);
        }
    }
    Ok(out)
}

/// Run `cmds` one at a time; an error toast raised by one = it failed (the rest don't run).
pub async fn run_checked(i: &Arc<Inner>, cmds: Vec<Command>) -> Vec<UiResult> {
    let mut out = Vec::new();
    for c in cmds {
        let text = c.to_string();
        let hw = i.st.lock().unwrap().app.toasts.iter().map(|t| t.id).max().unwrap_or(0);
        i.apply(Intent::Commands { commands: vec![c] });
        crate::ctl::settle(i, Duration::from_secs(2)).await;
        let mut waited = 0;
        let err = loop {
            let e = i.st.lock().unwrap().app.toasts.iter().find(|t| t.id > hw && t.level == "error").map(|t| t.text.clone());
            if e.is_some() || waited >= crate::ctl::RUN_ERROR_WAIT_MS {
                break e;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            waited += 10;
        };
        let ok = err.is_none();
        out.push(UiResult { command: text, ok, error: err });
        if !ok {
            break;
        }
    }
    out
}

/// `mmux.ui.commands.run` from this host's daemon (the module doc).
pub fn on_run(i: &Arc<Inner>, h: &HostHandle, msg: &BusMsg) {
    // the daemon's own run only: not relayed, not an app's publish
    if !h.local || msg.kind != BusKind::Signal || msg.hops != 0 || !msg.app.is_empty() || msg.to.as_deref() != Some(msg.from.as_str()) {
        tracing::info!(from = %msg.from, hops = msg.hops, app = %msg.app, "ui.commands.run: not this daemon's own run, ignored");
        return;
    }
    let run: UiRun = match serde_json::from_value(value_to_json(&msg.data)) {
        Ok(r) => r,
        Err(e) => return tracing::info!("ui.commands.run: {e}"),
    };
    let (conn, node, w) = (h.conn.clone(), msg.from.clone(), Arc::downgrade(i));
    i.spawn(async move {
        let Some(i) = w.upgrade() else { return };
        tracing::trace!(app = %run.app, id = %run.id, commands = ?run.commands, "ui.commands.run");
        let grants = crate::apps::grants_on(&i, &run.app, &node).unwrap_or_default();
        let done = match check(&run.app, &grants, &run.commands) {
            Err(r) => {
                tracing::info!(app = %run.app, reason = %r.reason, "ui.commands.run refused by the UI");
                UiDone { id: run.id.clone(), ok: false, results: Vec::new(), refused: Some(r) }
            }
            Ok(cmds) => {
                let results = run_checked(&i, cmds).await;
                UiDone { id: run.id.clone(), ok: results.iter().all(|r| r.ok), results, refused: None }
            }
        };
        let Ok(data) = json_to_value(&serde_json::to_value(&done).unwrap_or_default()) else { return };
        let p = BusPublishParams { topic: fc::DONE_TOPIC.to_owned(), kind: BusKind::Request, to: Some(node), data, timeout_ms: 5_000, ..Default::default() };
        if let Err(e) = conn.call::<mmux_proto::methods::m::BusPublish>(&p).await {
            tracing::info!(id = %run.id, "ui.commands.done: {e}");
        }
    });
}

/// `mmux.app.commands.run` from `app`'s web panel: grant `ui.commands` on this Mac, the same
/// check and run as a service's. `{ok, results, node}`.
pub async fn panel_run(i: &Arc<Inner>, app: &str, commands: Vec<String>, context: Value) -> Result<Value, PanelErr> {
    let _ = context; // recorded by the daemon's runs only; a panel's run is the UI's own
    let node = crate::apps::mac_node(i).unwrap_or_else(crate::hosts::local_name);
    let grants = crate::apps::grants_on(i, app, &node).ok_or_else(|| PanelErr::new(panel_err::RELAY_DOWN, "no fleet"))?;
    let cmds = check(app, &grants, &commands).map_err(|r| PanelErr::new(if r.reason == "invalid" { panel_err::INVALID } else { panel_err::DENIED }, r.message))?;
    let results = run_checked(i, cmds).await;
    Ok(json!({"ok": results.iter().all(|r| r.ok), "results": results, "node": node}))
}

/// `args` (words) → `{name: value}` by the spec's positional args (`int` as a number, `rest` the
/// remaining words joined); `--flag value` / `--switch` by name.
pub fn typed_args(spec: Option<&CommandSpec>, args: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    let Some(spec) = spec else { return Value::Object(out) };
    let (flags, pos): (Vec<&ArgSpec>, Vec<&ArgSpec>) = spec.args.iter().partition(|a| a.name.starts_with("--"));
    let mut words = Vec::new();
    let mut it = args.iter().peekable();
    while let Some(w) = it.next() {
        match flags.iter().find(|f| f.name == *w) {
            Some(f) if f.switch => _ = out.insert(f.name.trim_start_matches('-').to_owned(), json!(true)),
            Some(f) => _ = out.insert(f.name.trim_start_matches('-').to_owned(), json!(it.next().cloned().unwrap_or_default())),
            None => words.push(w.clone()),
        }
    }
    for (n, a) in pos.iter().enumerate() {
        let v = if a.rest { (words.len() > n).then(|| json!(words[n..].join(" "))) } else { words.get(n).map(|w| if a.kind == ArgKind::Int { w.trim_start_matches('+').parse::<i64>().map(|x| json!(x)).unwrap_or(json!(w)) } else { json!(w) }) };
        if let Some(v) = v {
            out.insert(a.name.clone(), v);
        }
        if a.rest {
            break;
        }
    }
    Value::Object(out)
}

/// `Handler::Bus`: `<app>.<name>` → a request to `role` on `topic` with `{args, argv, context}`.
/// A reply `{text}` / string is a toast; an error is an error toast.
pub fn run_bus(i: &Arc<Inner>, name: String, app: String, role: String, topic: String, args: Vec<String>, context: Value) {
    let spec = i.st.lock().unwrap().app.commands.runtime(&name).cloned();
    let data = json!({"args": typed_args(spec.as_ref(), &args), "argv": args, "context": context});
    i.emit_event(json!({"type": "command_run", "name": name, "source": format!("app:{app}")}));
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let Some(i) = w.upgrade() else { return };
        match crate::apps::app_request(&i, &app, &role, &topic, data, BUS_TIMEOUT_MS).await {
            Ok(v) => {
                let text = v.as_str().map(str::to_owned).or_else(|| v.get("text").and_then(Value::as_str).map(str::to_owned));
                i.emit_event(json!({"type": "command_result", "name": name, "ok": true, "reply": v}));
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    i.toast_pub(format!("{name}: {}", mmux_model::apps::clip(&t, 200)), "info");
                }
            }
            Err(e) => {
                i.emit_event(json!({"type": "command_result", "name": name, "ok": false, "error": e.message}));
                i.toast_pub(format!("{name}: {}", e.message), "error");
            }
        }
    });
}

/// A plugin's `[[contributes.commands]]` → registry specs `<plugin>.<id>` (`Handler::Plugin`).
/// Ids are namespaced by the host already (`pr-status.open`); a bare id gets the prefix.
pub fn plugin_specs(p: &mmux_proto::model::PluginInfo) -> Vec<CommandSpec> {
    p.commands
        .iter()
        .map(|c| {
            let name = if c.id.starts_with(&format!("{}.", p.name)) { c.id.clone() } else { format!("{}.{}", p.name, c.id) };
            let title = if c.title.is_empty() { name.clone() } else { format!("{}: {}", p.name, c.title) };
            CommandSpec::new(&name, Source::Plugin(p.name.clone())).title(&title).handler(Handler::Plugin { plugin: p.name.clone(), command: c.id.clone() })
        })
        .collect()
}

/// The local host's plugins → the registry (enabled plugins only; plugins gone are dropped).
pub fn sync_plugins(i: &Arc<Inner>, h: &Arc<HostHandle>) {
    let (conn, w) = (h.conn.clone(), Arc::downgrade(i));
    i.spawn(async move {
        let r = conn.call::<mmux_proto::methods::m::PluginList>(&Default::default()).await;
        let Some(i) = w.upgrade() else { return };
        let plugins = match r {
            Ok(r) => r.plugins,
            Err(e) => return tracing::info!("plugin.list: {e}"),
        };
        apply_plugins(&i, &plugins);
    });
}

/// [`sync_plugins`]'s registry update (tests call it with a list).
pub fn apply_plugins(i: &Arc<Inner>, plugins: &[mmux_proto::model::PluginInfo]) {
    let have: BTreeSet<String> = i.st.lock().unwrap().app.commands.runtime_all().iter().filter_map(|c| if let Source::Plugin(p) = &c.source { Some(p.clone()) } else { None }).collect();
    let now: BTreeSet<String> = plugins.iter().filter(|p| p.enabled).map(|p| p.name.clone()).collect();
    for gone in have.difference(&now) {
        i.apply(Intent::RegisterCommands { source: Source::Plugin(gone.clone()), specs: Vec::new() });
    }
    for p in plugins.iter().filter(|p| p.enabled) {
        i.apply(Intent::RegisterCommands { source: Source::Plugin(p.name.clone()), specs: plugin_specs(p) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmux_model::apps::{AppRow, AppUi, AppsSnapshot};
    use mmux_model::store::{reduce, AppState, Effect};

    fn g(v: &[&str]) -> BTreeSet<Grant> {
        v.iter().map(|s| s.parse().unwrap()).collect()
    }

    fn cmds(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_ui_checks_the_parsed_commands_again() {
        let all = g(&["ui.commands"]);
        // GH #22: the UI's parsed check lets `agents attach` through too, and nothing else under `agents`
        assert!(check("uc", &all, &cmds(&["agents attach as-01JFXA0000000000000000FAC1 --background"])).is_ok());
        assert!(check("uc", &g(&["ui.commands:agents"]), &cmds(&["agents attach as-01JFXA0000000000000000FAC1"])).is_ok());
        assert_eq!(check("uc", &all, &cmds(&["agents release as-01JFXA0000000000000000FAC1"])).unwrap_err().reason, "denied");
        assert_eq!(check("uc", &all, &cmds(&["agents open"])).unwrap_err().reason, "denied");
        let ok = check("uc", &all, &cmds(&["split right; focus left", "uc.ping 3", "open-url https://github.com/o/r/pull/1"])).unwrap();
        assert_eq!(ok.len(), 4);
        assert!(matches!(&ok[3], Command::OpenUrl(u) if u == "https://github.com/o/r/pull/1"));
        // no grant
        assert_eq!(check("uc", &g(&[]), &cmds(&["zoom"])).unwrap_err().reason, "grant_missing");
        // forbidden even with the grant, in any spelling the parser accepts
        for bad in ["install-cli", "split right --cmd htop", "split right --cmd=htop", "apps consent approve", "other.x", "plugin pr-status open", "js 1", "copy x", "open /etc/passwd", "press <C-c>"] {
            let r = check("uc", &all, &cmds(&[bad])).unwrap_err();
            assert_eq!(r.reason, "denied", "{bad}: {r:?}");
        }
        // the allowlist: verbs (`focus pane` = `focus`), runtime names in full
        let list = g(&["ui.commands:split", "ui.commands:focus", "ui.commands:open-url"]);
        assert!(check("uc", &list, &cmds(&["split down", "focus pane atlas/01JD7", "open-url https://x.dev/"])).is_ok());
        assert_eq!(check("uc", &list, &cmds(&["split down; zoom"])).unwrap_err().reason, "denied");
        assert_eq!(check("uc", &list, &cmds(&["uc.ping"])).unwrap_err().reason, "denied");
        assert!(check("uc", &g(&["ui.commands:uc.ping"]), &cmds(&["uc.ping 1"])).is_ok());
        // what the model can't parse never runs
        assert_eq!(check("uc", &all, &cmds(&["open-url http://plain.example"])).unwrap_err().reason, "invalid");
        assert_eq!(check("uc", &all, &cmds(&["splitt right"])).unwrap_err().reason, "invalid");
    }

    #[test]
    fn open_url_is_https_only() {
        for ok in ["https://github.com/o/r/pull/12", "https://x.dev", "https://x.dev/a?b=c#d"] {
            assert_eq!(command::parse(&format!("open-url {ok}")).unwrap(), Command::OpenUrl(ok.into()), "{ok}");
        }
        for bad in ["http://x.dev", "javascript:alert(1)", "file:///etc/hosts", "https://", "https://u:p@x.dev/", "x.dev", "https:/x.dev"] {
            assert!(command::parse(&format!("open-url '{bad}'")).is_err(), "{bad} parsed");
        }
        let mut s = AppState::new();
        let fx = reduce(&mut s, Intent::Command { text: "open-url https://github.com/o/r/pull/12".into() });
        assert!(fx.iter().any(|e| matches!(e, Effect::OpenUrl { url } if url == "https://github.com/o/r/pull/12")), "{fx:?}");
        // in the registry (`mmux commands`), round-trips
        assert!(s.commands.list(Some(&Source::Builtin)).iter().any(|c| c.name == "open-url"));
        assert_eq!(command::parse("open-url https://x.dev/a").unwrap().to_string(), "open-url https://x.dev/a");
    }

    fn snap(consent: bool) -> AppsSnapshot {
        let m = mmux_fleet::AppManifest::parse(
            r#"name = "uc"
version = "1"
[roles.m]
place = { count = 1 }
service = { exec = ["x"] }
serve = ["echo.*", "uc.*"]
[[commands]]
name = "ping"
title = "Ping"
role = "m"
topic = "echo.ping"
args = [{ name = "n", type = "int", required = false }, { name = "msg", rest = true, required = false }]
[ui]
commands = [{ title = "Sync", topic = "uc.sync" }]
"#,
        )
        .map_err(|d| format!("{d:?}")).expect("manifest");
        let ui = AppUi { commands: mmux_fleet::commands::declared(&m).iter().map(model_command).collect(), ..Default::default() };
        AppsSnapshot { apps: vec![AppRow { name: "uc".into(), needs_consent: consent, ui, ..Default::default() }], ..Default::default() }
    }

    #[test]
    fn app_commands_follow_the_apps_snapshot() {
        let mut s = AppState::new();
        reduce(&mut s, Intent::AppsStatus { status: snap(false) });
        let names: Vec<String> = s.commands.list(Some(&Source::App("uc".into()))).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["uc.ping", "uc.sync"]);
        let ping = s.commands.runtime("uc.ping").unwrap().clone();
        assert_eq!(ping.handler, Handler::Bus { app: "uc".into(), role: "m".into(), topic: "echo.ping".into() });
        assert_eq!((ping.title.as_str(), ping.usage.as_str(), ping.args[0].kind), ("uc: Ping", "uc.ping [n] [msg]", ArgKind::Int));
        // typed args are checked before the request, and mapped for it
        let fx = reduce(&mut s, Intent::Command { text: "uc.ping 3 hello there".into() });
        let Some(Effect::RunRegistered { args, handler: Handler::Bus { .. }, .. }) = fx.iter().find(|e| matches!(e, Effect::RunRegistered { .. })) else { panic!("{fx:?}") };
        assert_eq!(typed_args(Some(&ping), args), json!({"n": 3, "msg": "hello there"}));
        let n = s.toasts.len();
        assert!(reduce(&mut s, Intent::Command { text: "uc.ping x".into() }).iter().all(|e| !matches!(e, Effect::RunRegistered { .. })));
        assert!(s.toasts.len() > n, "a bad int toasts");
        // waiting for consent: gone; consented again: back; removed: gone, a binding says "not installed"
        reduce(&mut s, Intent::AppsStatus { status: snap(true) });
        assert!(s.commands.runtime("uc.ping").is_none());
        reduce(&mut s, Intent::AppsStatus { status: snap(false) });
        assert!(s.commands.runtime("uc.ping").is_some());
        reduce(&mut s, Intent::AppsStatus { status: AppsSnapshot::default() });
        assert!(s.commands.runtime_all().is_empty());
        let fx = reduce(&mut s, Intent::ConfigLoaded { file: "config.toml".into(), text: "[[keys.command]]\nkey = \"prefix+u\"\ncommand = \"gh-prs.refresh\"\n".into() });
        assert_eq!(s.active.generation, 1, "a binding to a command not installed is valid config: {:?} {fx:?}", s.config_diagnostics);
        assert!(s.active.keymap.bindings.iter().any(|b| b.commands == [Command::Run { name: "gh-prs.refresh".into(), args: vec![] }]), "bound");
        reduce(&mut s, Intent::Command { text: "gh-prs.refresh".into() });
        assert!(s.toasts.iter().any(|t| t.text.contains("gh-prs.refresh: not installed")), "{:?}", s.toasts);
    }

    #[test]
    fn plugin_commands_are_namespaced() {
        use mmux_proto::model::{PluginCommandDecl, PluginInfo};
        let p = PluginInfo { name: "pr-status".into(), enabled: true, commands: vec![PluginCommandDecl { id: "pr-status.open".into(), title: "Open PR".into() }, PluginCommandDecl { id: "refresh".into(), title: String::new() }], ..Default::default() };
        let specs = plugin_specs(&p);
        assert_eq!(specs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["pr-status.open", "pr-status.refresh"]);
        assert_eq!(specs[0].handler, Handler::Plugin { plugin: "pr-status".into(), command: "pr-status.open".into() });
        let mut s = AppState::new();
        reduce(&mut s, Intent::RegisterCommands { source: Source::Plugin("pr-status".into()), specs });
        let fx = reduce(&mut s, Intent::Command { text: "pr-status.open".into() });
        assert!(fx.iter().any(|e| matches!(e, Effect::PluginCall { plugin, command, .. } if plugin == "pr-status" && command == "pr-status.open")), "{fx:?}");
        reduce(&mut s, Intent::RegisterCommands { source: Source::Plugin("pr-status".into()), specs: Vec::new() });
        assert!(s.commands.runtime("pr-status.open").is_none());
    }
}
