//! f62 (harness/apps/CONTRACTS.md §19.2): every user-reachable action is a typed `Command`.
//!
//! Generated from the code, not from a list kept by hand:
//! 1. every element id the views / Swift draw (string literals under the known id roots in
//!    `crates/mmux-model/src` and `app/Sources`) has a click route (`registry::ROUTES`) or an
//!    allowlist entry (`registry::ALLOWED`, pure text editing / pointer drags / Swift-local state);
//! 2. every route dispatches registered commands and resolves its sample;
//! 3. the click router and the key intercepts in `crates/mmux-ffi/src/core.rs` dispatch nothing but
//!    commands (`Intent::Command(s)`) and allowlisted intents;
//! 4. every intent Swift sends is a command or allowlisted;
//! 5. the palette / picker / sheet keys are bindings of field modes (defaults = the old keys).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mmux_model::command::{self, Command};
use mmux_model::keys::{self, KeyEvent};
use mmux_model::layout::PaneRef;
use mmux_model::registry::{self, Registry, ALLOWED, ROUTES};
use mmux_model::store::*;
use mmux_proto::ids::{HostId, PaneId};

const MBP: HostId = HostId::from_u128(0x01);
const FORGE: HostId = HostId::from_u128(0x0F);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

/// Element-id roots: every interactive element id starts with one of these.
const ROOTS: &[&str] = &["insp.", "sidebar.", "status.", "palette.", "picker.", "whichkey.", "sheet.", "plugin.", "pane.", "tab:", "toast:", "split:"];

/// Element ids that are not controls (containers, labels, badges): clicking them does nothing.
/// Each with the reason; anything else must route or be in `registry::ALLOWED`.
const NOT_CONTROLS: &[(&str, &str)] = &[
    ("insp.content", "the inspector's content area (container)"),
    ("insp.agents.empty", "empty-state text"),
    ("insp.apps.empty", "empty-state text"),
    ("insp.apps.logs:", "the log viewer (text)"),
    ("insp.apps.settings:", "an app's Settings section (container; its fields are insp.apps.setting:)"),
    ("insp.relay.bridge:", "a bridge row (label; its kill button is insp.relay.kill:)"),
    ("pane.agent:", "the pane header's agent badge (label)"),
    ("pane.agenthuman:", "the pane header's 'you have control' badge (label)"),
    ("pane.appbadge:", "the pane header's app badge (label)"),
    ("sidebar.agents:", "a sidebar row's agent badge (label inside the row)"),
    ("sheet.connect", "the connect sheet (container)"),
    ("sheet.consent", "the consent sheet (container)"),
    ("plugin.form", "a plugin form (container; its submit is plugin.form.submit)"),
    ("insp.overflow", "the `+N` count of tabs that don't fit (label; ⌃S ] / [ cycle through them)"),
    ("insp.empty", "empty-state text"),
    ("insp.check:", "a pull request's check row (label)"),
    ("insp.action", "fallback id of a sub-header action the model gave no id (inert; core sends insp.diff.stage_all …)"),
    ("insp.file:", "fallback id of a diff file header the model gave no id (preview scenes; core sends insp.diff.file:)"),
    ("insp.hunk:", "fallback id of a hunk the model gave no id (preview scenes; core sends insp.diff.hunk:)"),
    ("insp.relay.config_error", "relay config error banner (text)"),
    ("insp.relay.empty", "empty-state text"),
    ("insp.apps.banner:", "old-daemon banner of a node (text)"),
];

fn not_control(id: &str) -> bool {
    NOT_CONTROLS.iter().any(|(p, _)| id == *p || (p.ends_with(':') && id.starts_with(p)))
}

/// Every element-id literal (`"insp.close"`, `format!("tab:{…}")` → `tab:`) in `src`.
fn id_literals(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'.' | b'_' | b':')) {
            j += 1;
        }
        let lit = &src[start..j];
        // a literal (ends at the quote) or the static head of an interpolation (`{` / `\(`)
        let ends = j < b.len() && (b[j] == b'"' || b[j] == b'{' || b[j] == b'\\');
        if ends && ROOTS.iter().any(|r| lit.starts_with(r) && lit.len() > r.len() || lit == r.trim_end_matches('.') && r.ends_with(':')) {
            // keep ids up to the first `:` (the variable part follows it)
            let id = match lit.find(':') {
                Some(k) => lit[..=k].to_string(),
                None => lit.to_string(),
            };
            // `insp.agents.release` vs `insp.agents.release:` are the same family
            out.insert(id);
        }
        i = j.max(i + 1);
    }
    out
}

fn sources() -> Vec<(PathBuf, String)> {
    let r = root();
    let mut v = Vec::new();
    for f in ["view.rs", "element.rs", "apps.rs", "agent_sessions.rs", "relay.rs", "pluginview.rs", "store.rs", "diffrows.rs"] {
        let p = r.join("crates/mmux-model/src").join(f);
        if let Ok(t) = std::fs::read_to_string(&p) {
            v.push((p, t));
        }
    }
    let mut sw = Vec::new();
    files(&r.join("app/Sources"), "swift", &mut sw);
    for p in sw {
        if let Ok(t) = std::fs::read_to_string(&p) {
            v.push((p, t));
        }
    }
    v
}

/// Strings that look like ids but are not element ids (config keys, file names).
fn not_an_id(id: &str) -> bool {
    // capabilities / topics (`pane.spawn`), consent grant names, plugin manifest keys
    matches!(id, "pane.spawn" | "pane.read" | "pane.write" | "pane.input" | "pane.open" | "pane.list" | "pane.close" | "pane.restart" | "plugin.json" | "plugin.toml")
        && route_or_allowed(id).is_none()
        && !id.ends_with(':')
}

fn route_or_allowed(id: &str) -> Option<&'static str> {
    // a family prefix (`id.hasPrefix("insp.apps.")`): something under it routes or is allowlisted
    if id.ends_with('.') {
        let any = ROUTES.iter().any(|r| r.prefix.starts_with(id)) || ALLOWED.iter().any(|a| a.what.starts_with(id));
        return any.then_some("family");
    }
    if registry::route_of(id).is_some() {
        return Some("route");
    }
    if registry::allowed(id).is_some() {
        return Some("allowed");
    }
    // a family literal (`insp.agents.release`) routes when its `…:` form does
    if registry::route_of(&format!("{id}:x")).is_some() || registry::route_of(&format!("{id}x")).is_some() {
        return Some("route");
    }
    None
}

#[test]
fn every_element_id_routes_to_a_command() {
    let mut missing = Vec::new();
    let mut seen = 0;
    for (path, src) in sources() {
        for id in id_literals(&src) {
            seen += 1;
            if route_or_allowed(&id).is_some() || not_control(&id) || not_an_id(&id) {
                continue;
            }
            missing.push(format!("{id}  ({})", path.strip_prefix(root()).unwrap_or(&path).display()));
        }
    }
    assert!(seen > 40, "the id scan found only {seen} ids: is it still reading the views?");
    missing.sort();
    missing.dedup();
    assert!(missing.is_empty(), "element ids with no click route (registry::ROUTES) and no allowlist entry (registry::ALLOWED):\n  {}", missing.join("\n  "));
}

/// The old router's prefixes (`click_element_n` before f62) all still route.
#[test]
fn the_pre_f62_router_prefixes_route() {
    for id in [
        "insp.add", "insp.agents.tagfilter:x", "insp.agents.filter:all", "insp.close", "insp.collapse", "insp.expand", "insp.diff.discard:h", "insp.diff.file_discard:a", "insp.diff.file_stage:a",
        "insp.diff.file_unstage:a", "insp.diff.file:a", "insp.diff.hunk:h", "insp.diff.stage_all", "insp.diff.stage:h", "insp.diff.unstage_all", "insp.diff.unstage:h", "insp.relay.kill:x", "insp.tab:0",
        "palette.input", "palette.item:0", "pane.agentrelease:x", "pane.close:h/p", "pane.restart:h/p", "picker.host:forge", "picker.item:0", "plugin.act:0", "plugin.item:x", "plugin.open_manifest",
        "plugin.reload", "plugin.row:x", "sheet.consent.approve", "sidebar.host:forge", "sidebar.session:main", "sidebar.ws:1", "status.agents", "status.app:x", "status.hint:x", "status.relay", "tab:1",
        "toast:1", "insp.apps.action:restart:x", "whichkey.item:0",
    ] {
        assert!(registry::route_of(id).is_some(), "`{id}` has no route");
    }
}

fn state() -> AppState {
    let mut s = AppState::new();
    reduce(&mut s, Intent::HostUpdate { host_id: MBP, name: "mbp".into(), state: ConnState::Connected, latency_ms: None, local: true });
    reduce(&mut s, Intent::HostUpdate { host_id: FORGE, name: "forge".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    let mut n = 0x100;
    for c in ["tab new", "split right"] {
        for e in reduce(&mut s, Intent::Command { text: c.into() }) {
            if let Effect::SpawnPane { request, host_id, .. } = e {
                n += 1;
                reduce(&mut s, Intent::PaneSpawned { request, pane: PaneRef::new(host_id, PaneId::from_u128(n)) });
            }
        }
    }
    reduce(&mut s, Intent::InspectorOpen { host_id: MBP, kind: "page".into(), uri: "/src/docs/design.html".into(), title: None });
    s
}

#[test]
fn every_route_dispatches_registered_commands() {
    let names: BTreeSet<&str> = Registry::builtins().iter().map(|b| b.name).collect();
    let mut prefixes = BTreeSet::new();
    for r in ROUTES {
        assert!(prefixes.insert((r.prefix, r.exact)), "route `{}` twice", r.prefix);
        assert!(!r.commands.is_empty(), "route `{}` lists no command", r.prefix);
        for c in r.commands {
            assert!(names.contains(c), "route `{}` names `{c}`, which is not a registered command", r.prefix);
        }
        assert!(r.matches(r.sample), "route `{}`: its sample `{}` doesn't match it", r.prefix, r.sample);
        assert!(registry::route_of(r.sample).is_some_and(|x| std::ptr::eq(x, r)), "route `{}` is shadowed by an earlier route for `{}`", r.prefix, r.sample);
        assert!(registry::allowed(r.sample).is_none(), "`{}` is both routed and allowlisted", r.sample);
    }
}

#[test]
fn route_samples_resolve_to_their_commands() {
    let mut s = state();
    // the stateful routes need something to point at
    reduce(&mut s, Intent::PaletteOpen);
    let mut inert = Vec::new();
    for r in ROUTES {
        let rest = if r.exact { "" } else { &r.sample[r.prefix.len()..] };
        match (r.resolve)(&s, rest, 1) {
            Some(cmds) => {
                assert!(!cmds.is_empty(), "route `{}` resolved to no command", r.prefix);
                for c in &cmds {
                    let name = c.spec_name();
                    // the leading `focus` of a diff / pane action is part of every such route
                    assert!(r.commands.contains(&name) || name == "focus" || name == "inspector", "route `{}` ran `{c}` ({name}), not one of {:?}", r.prefix, r.commands);
                    // a click is as replayable as a typed command
                    if c.recordable() {
                        assert_eq!(command::parse(&c.to_string()).as_ref(), Ok(c), "`{c}` does not round-trip");
                    }
                }
            }
            None => inert.push(r.prefix),
        }
    }
    // routes that need a row / resource this state doesn't have (each is exercised by its own test:
    // apps.rs, relay.rs, agents.rs, agent_sessions.rs, the ffi click tests)
    let known: BTreeSet<&str> = [
        "picker.item:", "picker.host:", "whichkey.item:", "insp.diff.hunk:", "insp.diff.file:", "insp.diff.stage:", "insp.diff.unstage:", "insp.diff.discard:", "insp.diff.file_stage:", "insp.diff.file_unstage:",
        "insp.diff.file_discard:", "plugin.reload", "plugin.open_manifest", "plugin.act:", "plugin.item:", "plugin.row:", "sidebar.session:", "status.hint:", "status.app:", "insp.relay.kill:", "insp.relay.feed:",
        "insp.agents.row:", "insp.agents.", "pane.agentrelease:", "pane.restart:", "pane.close:", "insp.tab:", "toast:", "tab:", "sidebar.ws:", "sidebar.host:", "status.agents", "status.relay", "insp.close", "insp.add",
        "insp.collapse", "insp.expand", "palette.item:", "palette.input", "insp.diff.stage_all", "insp.diff.unstage_all", "insp.apps.action:", "sheet.consent.grant:", "sheet.consent.approve", "sheet.consent.cancel",
        "insp.agents.filter:",
    ]
    .into_iter()
    .collect();
    for p in &inert {
        assert!(known.contains(p), "route `{p}` resolved nothing for its sample on the test state");
    }
    // and enough of them resolve here to mean something
    assert!(ROUTES.len() - inert.len() >= 10, "only {} routes resolved: {inert:?}", ROUTES.len() - inert.len());
}

#[test]
fn reconnect_all_skips_live_and_inflight_hosts() {
    let mut s = state();
    for state in [ConnState::Disconnected, ConnState::Reconnecting, ConnState::Failed, ConnState::Connecting, ConnState::Connected] {
        s.hosts.get_mut(&FORGE).unwrap().state = state;
        let effects = reduce(&mut s, Intent::Command { text: "host reconnect --all".into() });
        let hosts: Vec<_> = effects.into_iter().filter_map(|e| match e {
            Effect::HostReconnect { name } => Some(name),
            _ => None,
        }).collect();
        if matches!(state, ConnState::Connecting | ConnState::Connected) {
            assert!(hosts.is_empty());
        } else {
            assert_eq!(hosts, ["forge"]);
        }
    }
}

#[test]
fn clicks_run_through_the_reducer() {
    let mut s = state();
    // sidebar host: offline → `host reconnect`
    let c = registry::route_click(&s, "sidebar.host:forge", 1).unwrap();
    assert_eq!(c, vec![Command::HostReconnect("forge".into())]);
    let fx = reduce(&mut s, Intent::Commands { commands: c });
    assert!(fx.contains(&Effect::HostReconnect { name: "forge".into() }), "{fx:?}");
    // a toast's ×
    reduce(&mut s, Intent::Command { text: "notify hello".into() });
    let id = s.toasts.last().map(|t| t.id);
    if let Some(id) = id {
        let c = registry::route_click(&s, &format!("toast:{id}"), 1).unwrap();
        assert_eq!(c, vec![Command::ToastDismiss(id)]);
        reduce(&mut s, Intent::Commands { commands: c });
        assert!(s.toasts.iter().all(|t| t.id != id));
    }
    // the palette: open, move, accept a row by index, close
    reduce(&mut s, Intent::PaletteOpen);
    assert!(s.palette.open);
    let c = registry::route_click(&s, "palette.input", 1).unwrap_or_default();
    reduce(&mut s, Intent::Commands { commands: c });
    reduce(&mut s, Intent::Command { text: "palette close".into() });
    assert!(!s.palette.open);
}

// ---------------------------------------------------------------- the key intercepts

fn key(s: &str) -> KeyEvent {
    KeyEvent::from_chord(keys::parse_ctl_keys(s).unwrap()[0])
}

#[test]
fn field_modes_bind_the_old_keys() {
    let s = state();
    let p = |t: &str| command::parse_chain(t).unwrap();
    for (mode, k, want) in [
        ("palette", "<esc>", "palette close"),
        ("palette", "<cr>", "palette accept"),
        ("palette", "<up>", "palette move -1"),
        ("palette", "<down>", "palette move +1"),
        ("picker", "<esc>", "picker close"),
        ("picker", "<cr>", "picker accept"),
        ("picker", "<up>", "picker move -1"),
        ("picker", "<down>", "picker move +1"),
        ("sheet", "<esc>", "connect cancel"),
        ("consent", "<esc>", "apps consent cancel"),
    ] {
        assert_eq!(registry::field_key_commands(&s, mode, &key(k)), Some(p(want)), "{mode} {k}");
    }
    // keypad Enter (keycode 76) is Enter too
    let kp = KeyEvent { keycode: 76, chars: "\r".into(), mods: keys::Mods::default(), repeat: false };
    assert_eq!(registry::field_key_commands(&s, "palette", &kp), Some(p("palette accept")));
    // typing is text editing: not bound
    assert_eq!(registry::field_key_commands(&s, "palette", &key("a")), None);
    // every field mode is documented and none is enterable
    for (m, _) in registry::FIELD_MODES {
        assert!(registry::is_field_mode(m));
    }
}

#[test]
fn field_mode_keys_can_be_rebound() {
    let user = r#"
[mode.palette.binding]
ctrl-n = "palette move +1"
ctrl-p = "palette move -1"
"#;
    let (cfg, diags) = mmux_model::config::parse_config("test.toml", user);
    assert!(cfg.is_some() && diags.iter().all(|d| !d.is_error()), "{diags:?}");
    let mut s = state();
    reduce(&mut s, Intent::ConfigLoaded { file: "test.toml".into(), text: user.into() });
    assert_eq!(registry::field_key_commands(&s, "palette", &key("<C-n>")), Some(command::parse_chain("palette move +1").unwrap()));
    // the defaults stay
    assert_eq!(registry::field_key_commands(&s, "palette", &key("<esc>")), Some(command::parse_chain("palette close").unwrap()));
}

/// The body of `fn <name>` in `src` (brace-matched).
fn body<'a>(src: &'a str, sig: &str) -> &'a str {
    let a = src.find(sig).unwrap_or_else(|| panic!("`{sig}` not found"));
    let open = a + src[a..].find('{').unwrap();
    let mut depth = 0;
    for (i, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open..open + i + 1];
                }
            }
            _ => {}
        }
    }
    &src[open..]
}

fn snake(camel: &str) -> String {
    let mut s = String::new();
    for (i, c) in camel.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                s.push('_');
            }
            s.push(c.to_ascii_lowercase());
        } else {
            s.push(c);
        }
    }
    s
}

fn intents_in(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (i, _) in code.match_indices("Intent::") {
        let n: String = code[i + 8..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        out.insert(n);
    }
    out
}

#[test]
fn the_router_and_key_intercepts_dispatch_commands() {
    let core = std::fs::read_to_string(root().join("crates/mmux-ffi/src/core.rs")).unwrap();
    let mut bad = Vec::new();
    for sig in ["pub fn click_element_n(", "fn native_field_key("] {
        for i in intents_in(body(&core, sig)) {
            if matches!(i.as_str(), "Command" | "Commands") || registry::allowed(&format!("intent:{}", snake(&i))).is_some() {
                continue;
            }
            bad.push(format!("{sig}: Intent::{i}"));
        }
    }
    // the consent modal's keys (key_event) and the outside-click close (mouse_event)
    let ke = body(&core, "fn key_event(self: &Arc<Self>");
    let consent = &ke[ke.find("consent_app").expect("consent block")..];
    let consent = &consent[..consent.find("// f37\n").map(|i| i + 6).unwrap_or(consent.len()).min(consent.len())];
    for i in intents_in(consent) {
        if !matches!(i.as_str(), "Command" | "Commands") {
            bad.push(format!("key_event consent: Intent::{i}"));
        }
    }
    assert!(bad.is_empty(), "input paths that dispatch an intent instead of a command (or add a reasoned registry::ALLOWED entry):\n  {}", bad.join("\n  "));
}

#[test]
fn swift_sends_commands() {
    let mut sw = Vec::new();
    files(&root().join("app/Sources"), "swift", &mut sw);
    assert!(!sw.is_empty());
    let mut bad = Vec::new();
    for p in sw {
        let t = std::fs::read_to_string(&p).unwrap();
        for (i, _) in t.match_indices("\"intent\"") {
            let rest = &t[i + 8..];
            let rest = rest.trim_start_matches([' ', ':']).trim_start_matches('"');
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if name.is_empty() {
                continue;
            }
            if registry::allowed(&format!("intent:{name}")).is_none() {
                bad.push(format!("{}: intent `{name}`", p.strip_prefix(root()).unwrap_or(&p).display()));
            }
        }
    }
    assert!(bad.is_empty(), "Swift sends intents that are not commands (use Intents.command / Intents.commands):\n  {}", bad.join("\n  "));
}

// ------------------------------------------------------------------- the registry

#[test]
fn every_allowlist_entry_has_a_reason() {
    for a in ALLOWED {
        assert!(a.reason.len() > 10, "{}: no reason", a.what);
        if let Some(e) = a.equivalent {
            let ok = command::parse_chain(e).is_ok() || Registry::builtins().iter().any(|b| e.starts_with(b.name));
            assert!(ok, "{}: equivalent `{e}` is not a command", a.what);
        }
    }
}

#[test]
fn every_builtin_has_typed_args_matching_its_usage() {
    let mut bad = Vec::new();
    for b in Registry::builtins() {
        for a in b.args {
            if a.name.starts_with("--") && !b.usage.contains(a.name) {
                bad.push(format!("{}: arg `{}` not in usage `{}`", b.name, a.name, b.usage));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn runtime_commands_register_and_run() {
    use registry::{ArgKind, ArgSpec, CommandSpec, Handler, Source};
    let mut s = state();
    let spec = CommandSpec::new("gh-prs.refresh", Source::App("gh-prs".into()))
        .title("Refresh pull requests")
        .arg(ArgSpec::new("repo", ArgKind::String))
        .handler(Handler::Bus { app: "gh-prs".into(), role: "ui".into(), topic: "refresh".into() });
    s.commands.register(spec).unwrap();
    // wrong namespace / builtin names are refused
    assert!(s.commands.register(CommandSpec::new("other.x", Source::App("gh-prs".into()))).is_err());
    assert!(s.commands.register(CommandSpec::new("split", Source::User)).is_err());
    // it parses and runs: the I/O layer gets the handler with the context
    let c = command::parse("gh-prs.refresh org/repo").unwrap();
    assert_eq!(c, Command::Run { name: "gh-prs.refresh".into(), args: vec!["org/repo".into()] });
    let fx = reduce(&mut s, Intent::Commands { commands: vec![c] });
    assert!(fx.iter().any(|e| matches!(e, Effect::RunRegistered { name, source, .. } if name == "gh-prs.refresh" && source == "app:gh-prs")), "{fx:?}");
    // the palette lists it by its title
    reduce(&mut s, Intent::PaletteOpen);
    reduce(&mut s, Intent::PaletteQuery { query: "refresh".into() });
    assert!(s.palette.items.iter().any(|i| i.c.title == "Refresh pull requests"), "palette has no runtime row");
    reduce(&mut s, Intent::Command { text: "palette close".into() });
    // unregister by source
    assert_eq!(s.commands.unregister_source(&Source::App("gh-prs".into())), 1);
    let before = s.toasts.len();
    reduce(&mut s, Intent::Command { text: "gh-prs.refresh".into() });
    assert!(s.toasts.len() > before, "an unknown runtime command toasts");
}
