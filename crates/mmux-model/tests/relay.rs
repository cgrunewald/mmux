//! Relay tab / status item / toasts (14-app-model, docs/relay.html): the view from a
//! snapshot (golden JSON), feed order + cap, status thresholds, toast dedupe driven
//! by `Intent::Tick`, the relay commands' effects, the empty state.
use mmux_model::relay::*;
use mmux_model::store::*;
use mmux_model::theme::Color;
use mmux_model::view::InspectorContentView;
use mmux_proto::ids::HostId;
use serde_json::{json, Value};

const MBP: HostId = HostId::from_u128(0x01);
const ATLAS: HostId = HostId::from_u128(0x0A);
const FORGE: HostId = HostId::from_u128(0x0F);

/// 2026-12-04 14:02:11 UTC.
const T0: u64 = 1_796_392_931_000;

fn colors(n: &str) -> Color {
    match n {
        "atlas" => Color::rgb(0xaa, 0, 0),
        "forge" => Color::rgb(0, 0xff, 0),
        "mbp" => Color::rgb(0, 0, 0x11),
        _ => Color::rgb(0xee, 0xee, 0xee),
    }
}

fn snapshot() -> RelaySnapshot {
    serde_json::from_value(json!({
        "nodes": [
            {"name": "mbp", "attached": true, "queued": 0, "local": true},
            {"name": "forge", "attached": true, "queued": 2, "local": false},
            {"name": "atlas", "attached": false, "queued": 0, "local": false}
        ],
        "bridges": [
            {"id": "pg", "from": "atlas:5432", "to": "forge:5432", "up": true, "active": 2, "total": 18,
             "bytes_up": 1_200_000, "bytes_down": 4_000_000, "error": null},
            {"id": "web", "from": "forge:8080", "to": "mbp:3000", "up": false, "active": 0, "total": 0,
             "bytes_up": 0, "bytes_down": 512, "error": "connection refused"}
        ],
        "feed": [
            {"t_ms": T0 - 2000, "event": {"type": "denied", "id": "01A", "from": "atlas", "to": "forge", "what": "port:5432",
              "allow_hint": "mmux relay allow 'atlas -> forge port:5432'"}},
            {"t_ms": T0, "event": {"type": "routed", "id": "01B", "topic": "deploy.done", "kind": "signal", "from": "forge",
              "to": "atlas", "ok": true, "ms": 12, "error": null}}
        ],
        "rules": ["forge -> atlas topic:deploy.**", "atlas -> forge port:5432"],
        "config_error": null
    }))
    .unwrap()
}

fn model(snap: RelaySnapshot) -> RelayModel {
    let mut m = RelayModel::default();
    m.apply_snapshot(snap);
    m
}

fn routed(i: u32) -> Value {
    json!({"type": "routed", "id": format!("id{i}"), "topic": "deploy.done", "kind": "signal", "from": "forge", "to": "atlas", "ok": true, "ms": i, "error": null})
}

fn denied(what: &str) -> Value {
    json!({"type": "denied", "id": "x", "from": "forge", "to": "atlas", "what": what,
           "allow_hint": format!("mmux relay allow 'forge -> atlas {what}'")})
}

#[test]
fn view_from_snapshot_matches_golden() {
    let v = model(snapshot()).view(&colors, T0);
    let golden = json!({
        "header": "Relay · 3 nodes · 2 bridges",
        "nodes": [
            {"name": "mbp", "color": "#000011", "attached": true, "queued": 0, "local": true, "detail": "attached"},
            {"name": "forge", "color": "#00ff00", "attached": true, "queued": 2, "local": false, "detail": "attached · 2 queued"},
            {"name": "atlas", "color": "#aa0000", "attached": false, "queued": 0, "local": false, "detail": "off"}
        ],
        "bridges": [
            {"id": "insp.relay.bridge:pg", "bridge": "pg", "title": "atlas:5432 → forge:5432", "color": "#aa0000", "up": true,
             "stats": "2 open · 18 total · ↑1.2 MB ↓4.0 MB", "error": null,
             "kill_id": "insp.relay.kill:pg", "kill_command": "relay kill-bridge pg"},
            {"id": "insp.relay.bridge:web", "bridge": "web", "title": "forge:8080 → mbp:3000", "color": "#00ff00", "up": false,
             "stats": "0 open · 0 total · ↑0 B ↓512 B", "error": "connection refused",
             "kill_id": "", "kill_command": "relay kill-bridge web"}
        ],
        "feed": [
            {"id": "insp.relay.feed:0", "time": "14:02:11", "edge": "forge → atlas", "color": "#00ff00", "topic": "deploy.done",
             "detail": "12 ms", "level": "ok", "allow_hint": null},
            {"id": "insp.relay.feed:1", "time": "14:02:09", "edge": "atlas → forge", "color": "#aa0000", "topic": "port 5432",
             "detail": "denied", "level": "denied", "allow_hint": "mmux relay allow 'atlas -> forge port:5432'"}
        ],
        "rules": ["forge -> atlas topic:deploy.**", "atlas -> forge port:5432"],
        "config_error": null,
        "empty": null
    });
    assert_eq!(serde_json::to_value(&v).unwrap(), golden);
}

#[test]
fn feed_rows_cover_every_event_and_honor_the_zone() {
    let mut snap = snapshot();
    snap.utc_offset_min = -7 * 60; // MST
    let mut m = model(snap);
    for e in [
        json!({"type": "routed", "id": "r", "topic": "build.ask", "kind": "request", "from": "atlas", "to": "forge", "ok": false, "ms": 30000, "error": "timeout"}),
        json!({"type": "node_attached", "node": "atlas", "queued": 3}),
        json!({"type": "pushed", "node": "forge", "name": "notify", "sha256": "0123456789abcdef"}),
        json!({"type": "push_failed", "node": "atlas", "name": "db", "error": "bundle too large"}),
        json!({"type": "config_loaded", "rules": 1, "bridges": 2}),
        json!({"type": "bridge_down", "id": "pg", "reason": "killed"}),
    ] {
        m.apply_event(&e, T0 + 1000);
    }
    let v = m.view(&colors, T0 + 1000);
    let rows: Vec<(String, String, String, String, String)> =
        v.feed.iter().take(6).map(|r| (r.time.clone(), r.edge.clone(), r.topic.clone(), r.detail.clone(), r.level.clone())).collect();
    let row = |a: &str, b: &str, c: &str, d: &str, e: &str| (a.to_string(), b.to_string(), c.to_string(), d.to_string(), e.to_string());
    assert_eq!(
        rows,
        vec![
            row("07:02:12", "bridge pg", "down", "killed", "info"),
            row("07:02:12", "relay.toml", "loaded", "1 rule · 2 bridges", "info"),
            row("07:02:12", "atlas", "push db", "bundle too large", "failed"),
            row("07:02:12", "forge", "push notify", "01234567", "ok"),
            row("07:02:12", "atlas", "attached", "3 queued", "info"),
            row("07:02:12", "atlas → forge", "build.ask", "timeout", "failed"),
        ]
    );
    // events fold into node / bridge state until the next snapshot
    assert!(v.nodes.iter().any(|n| n.name == "atlas" && n.attached && n.detail == "attached · 3 queued"));
    let pg = v.bridges.iter().find(|b| b.bridge == "pg").unwrap();
    assert!(!pg.up);
    assert_eq!(pg.error.as_deref(), Some("killed"));
    assert_eq!(pg.kill_id, "", "a down bridge has no kill button");
}

#[test]
fn feed_is_newest_first_and_capped() {
    let mut m = model(RelaySnapshot::default());
    for i in 0..(FEED_LEN as u32 + 50) {
        m.apply_event(&routed(i), T0 + i as u64);
    }
    let v = m.view(&colors, T0);
    assert_eq!(v.feed.len(), FEED_LEN);
    assert_eq!(v.feed[0].detail, format!("{} ms", FEED_LEN + 49), "newest first");
    assert_eq!(v.feed[FEED_LEN - 1].detail, "50 ms", "the oldest 50 fell off");
    assert_eq!(v.feed[0].id, "insp.relay.feed:0");
    assert_eq!(v.feed[FEED_LEN - 1].id, format!("insp.relay.feed:{}", FEED_LEN - 1));
    // a snapshot over the cap is trimmed too (keeps the newest)
    let big = RelaySnapshot { feed: (0..300).map(|i| RelayFeedSnapshot { t_ms: T0 + i, event: routed(i as u32) }).collect(), ..Default::default() };
    let v = model(big).view(&colors, T0);
    assert_eq!(v.feed.len(), FEED_LEN);
    assert_eq!(v.feed[0].detail, "299 ms");
}

#[test]
fn status_thresholds() {
    // idle and unconfigured → nothing
    assert_eq!(model(RelaySnapshot::default()).status(T0), None);
    // configured, idle
    let rules = RelaySnapshot { rules: vec!["* -> mac topic:notify.*".into()], ..Default::default() };
    assert_eq!(model(rules.clone()).status(T0).as_deref(), Some("⇄ 1 rule"));
    // traffic: routed in the last 5 min counts; older does not; denials do not
    let mut m = model(rules);
    m.apply_event(&routed(1), T0 - STATUS_WINDOW_MS - 1);
    m.apply_event(&denied("topic:deploy.done"), T0);
    assert_eq!(m.status(T0).as_deref(), Some("⇄ 1 rule"));
    m.apply_event(&routed(2), T0 - STATUS_WINDOW_MS);
    assert_eq!(m.status(T0).as_deref(), Some("⇄ 1 msg"));
    for i in 0..13 {
        m.apply_event(&routed(i), T0);
    }
    assert_eq!(m.status(T0).as_deref(), Some("⇄ 14 msgs"));
    assert_eq!(m.status(T0 + STATUS_WINDOW_MS + 1).as_deref(), Some("⇄ 1 rule"), "the window slides");
    // bridges
    let m = model(snapshot());
    assert_eq!(m.status(T0).as_deref(), Some("⇄ 2 bridges · 1 msg"));
    assert_eq!(m.status(T0 + STATUS_WINDOW_MS + 1).as_deref(), Some("⇄ 2 bridges"));
    // config error → `!`
    let mut s = snapshot();
    s.config_error = Some("line 3: unknown node pattern".into());
    assert_eq!(model(s).status(T0).as_deref(), Some("⇄ 2 bridges · 1 msg !"));
    let err = RelaySnapshot { config_error: Some("bad".into()), ..Default::default() };
    assert_eq!(model(err).status(T0).as_deref(), Some("⇄ relay !"));
}

#[test]
fn empty_state_until_something_is_configured() {
    let v = model(RelaySnapshot::default()).view(&colors, T0);
    assert_eq!(v.header, "Relay · 0 nodes");
    let e = v.empty.expect("empty view");
    assert_eq!(e.title, "No relay rules yet");
    assert!(e.detail.contains("mmux relay allow 'forge -> atlas topic:deploy.**'"), "{}", e.detail);
    // nodes and denials alone are still "nothing configured"
    let s = RelaySnapshot { nodes: snapshot().nodes, feed: snapshot().feed[..1].to_vec(), ..Default::default() };
    let v = model(s).view(&colors, T0);
    assert!(v.empty.is_some());
    assert_eq!(v.feed.len(), 1);
    // a rule, a bridge or a config error each replace it
    assert!(model(snapshot()).view(&colors, T0).empty.is_none());
    let err = RelaySnapshot { config_error: Some("bad".into()), ..Default::default() };
    let v = model(err).view(&colors, T0);
    assert!(v.empty.is_none());
    assert_eq!(v.config_error.as_deref(), Some("bad"));
}

// ------------------------------------------------------------- through the store

fn state() -> AppState {
    let mut s = AppState::new();
    for (id, name, local) in [(MBP, "mbp", true), (ATLAS, "atlas", false), (FORGE, "forge", false)] {
        reduce(&mut s, Intent::HostUpdate { host_id: id, name: name.into(), state: ConnState::Connected, latency_ms: Some(12), local });
    }
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    reduce(&mut s, Intent::Tick { now_ms: T0 });
    s
}

fn toasts(s: &AppState) -> Vec<(String, String)> {
    s.view().toasts.iter().map(|t| (t.text.clone(), t.level.clone())).collect()
}

fn event(s: &mut AppState, e: Value) {
    reduce(s, Intent::RelayEvent { event: e });
}

#[test]
fn denial_toast_once_per_edge_per_minute() {
    let mut s = state();
    event(&mut s, denied("topic:deploy.done"));
    let want = ("forge → atlas deploy.done blocked · mmux relay allow 'forge -> atlas topic:deploy.done'".to_string(), "warn".to_string());
    assert_eq!(toasts(&s), vec![want.clone()]);
    s.toasts.clear(); // the I/O layer dismissed it

    // same (from, to, what) inside the window → no toast; a different what → toast
    reduce(&mut s, Intent::Tick { now_ms: T0 + DENY_TOAST_MS - 1 });
    event(&mut s, denied("topic:deploy.done"));
    assert!(toasts(&s).is_empty(), "{:?}", toasts(&s));
    event(&mut s, denied("port:5432"));
    assert_eq!(toasts(&s), vec![("forge → atlas port 5432 blocked · mmux relay allow 'forge -> atlas port:5432'".into(), "warn".into())]);
    s.toasts.clear();

    // the window passed → it toasts again
    reduce(&mut s, Intent::Tick { now_ms: T0 + DENY_TOAST_MS });
    event(&mut s, denied("topic:deploy.done"));
    assert_eq!(toasts(&s), vec![want]);
    // every denial is still in the feed
    let Some(InspectorContentView::Relay(_)) = open_tab(&mut s) else { panic!("relay tab") };
    assert_eq!(s.relay.view(&colors, s.now_ms).feed.iter().filter(|r| r.level == "denied").count(), 4);
}

#[test]
fn config_error_toasts_once_per_message_and_bridge_down_informs() {
    let mut s = state();
    let err = |m: &str| json!({"type": "config_error", "message": m});
    event(&mut s, err("line 3: unknown cap"));
    event(&mut s, err("line 3: unknown cap"));
    assert_eq!(toasts(&s), vec![("relay.toml: line 3: unknown cap".into(), "error".into())]);
    s.toasts.clear();
    event(&mut s, err("line 3: unknown cap"));
    assert!(toasts(&s).is_empty(), "same message again: no toast");
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ relay !"));
    event(&mut s, err("line 4: bad port"));
    assert_eq!(toasts(&s), vec![("relay.toml: line 4: bad port".into(), "error".into())]);
    s.toasts.clear();
    // a good load clears the error; the same bad edit later toasts again
    event(&mut s, json!({"type": "config_loaded", "rules": 0, "bridges": 0}));
    assert_eq!(s.view().status.relay, None);
    event(&mut s, err("line 4: bad port"));
    assert_eq!(toasts(&s).len(), 1);
    s.toasts.clear();

    event(&mut s, json!({"type": "bridge_down", "id": "pg", "reason": ""}));
    assert!(toasts(&s).is_empty(), "no reason, no toast");
    event(&mut s, json!({"type": "bridge_down", "id": "pg", "reason": "forge detached"}));
    assert_eq!(toasts(&s), vec![("bridge pg down · forge detached".into(), "info".into())]);
}

fn open_tab(s: &mut AppState) -> Option<InspectorContentView> {
    reduce(s, Intent::Command { text: "relay open".into() });
    s.view().inspector.content
}

#[test]
fn relay_open_is_a_singleton_tab_built_from_the_model() {
    let mut s = state();
    reduce(&mut s, Intent::Relay { snapshot: snapshot() });
    let fx = reduce(&mut s, Intent::Command { text: "relay open".into() });
    assert!(fx.iter().all(|e| !matches!(e, Effect::OpenResource { .. })), "nothing to load: {fx:?}");
    reduce(&mut s, Intent::Command { text: "relay open".into() });
    let vm = s.view();
    let tabs: Vec<_> = vm.inspector.tabs.iter().filter(|t| t.kind == RELAY_KIND).collect();
    assert_eq!(tabs.len(), 1, "{:?}", vm.inspector.tabs);
    assert!(tabs[0].active);
    assert_eq!(tabs[0].uri, RELAY_URI);
    assert_eq!(tabs[0].host, "mbp");
    let Some(InspectorContentView::Relay(v)) = vm.inspector.content else { panic!("{:?}", vm.inspector.content) };
    assert_eq!(v.header, "Relay · 3 nodes · 2 bridges");
    // host colors come from the store's machine colors
    let colors = s.host_colors();
    assert_eq!(v.nodes.iter().find(|n| n.name == "forge").unwrap().color, colors[&FORGE]);
    assert_eq!(v.bridges[0].color, colors[&ATLAS]);
    assert_eq!(vm.status.relay.as_deref(), Some("⇄ 2 bridges · 1 msg"));
}

#[test]
fn kill_and_config_commands_produce_effects() {
    let mut s = state();
    reduce(&mut s, Intent::Relay { snapshot: snapshot() });
    let v = s.relay.view(&colors, T0);
    // the kill button's command is the one that kills it
    let fx = reduce(&mut s, Intent::Command { text: v.bridges[0].kill_command.clone() });
    assert_eq!(fx, vec![Effect::RelayKillBridge { id: "pg".into() }]);
    let fx = reduce(&mut s, Intent::Command { text: "relay config".into() });
    assert_eq!(fx, vec![Effect::RelayOpenConfig]);
}

#[test]
fn palette_lists_relay_commands() {
    let mut s = state();
    reduce(&mut s, Intent::PaletteOpen);
    reduce(&mut s, Intent::PaletteQuery { query: "relay".into() });
    let p = serde_json::to_string(&s.view().palette.unwrap()).unwrap();
    assert!(p.contains("Relay: open"), "{p}");
    assert!(p.contains("Relay: edit relay.toml"), "{p}");
}

#[test]
fn units() {
    assert_eq!(clock(T0, 0), "14:02:11");
    assert_eq!(clock(T0, -420), "07:02:11");
    assert_eq!(clock(0, -60), "23:00:00");
    assert_eq!(bytes(999), "999 B");
    assert_eq!(bytes(1000), "1.0 KB");
    assert_eq!(bytes(999_999), "1.0 MB");
    assert_eq!(bytes(1_240_000_000), "1.2 GB");
}

// ------------------------------------------------------------- two clocks
// The store's `now_ms` is the app clock (ms since start); feed times are unix ms.
// `RelaySnapshot.clock_offset_ms` (wall − app, from mmux-ffi) joins them.

/// App clock 10 s after start; wall clock T0 at that instant.
const APP: u64 = 10_000;

fn wall_state(offset: i64) -> AppState {
    let mut s = state();
    s.now_ms = APP; // state() ticked to T0; here the app clock is APP (Tick only moves forward)
    reduce(&mut s, Intent::Relay { snapshot: RelaySnapshot { clock_offset_ms: offset, ..snapshot_with_routed() } });
    s
}

/// Rules, plus one routed row 1 s ago and one 6 min ago (wall).
fn snapshot_with_routed() -> RelaySnapshot {
    RelaySnapshot {
        rules: vec!["forge -> atlas topic:deploy.**".into()],
        feed: vec![RelayFeedSnapshot { t_ms: T0 - 6 * 60_000, event: routed(1) }, RelayFeedSnapshot { t_ms: T0 - 1000, event: routed(2) }],
        ..Default::default()
    }
}

#[test]
fn status_window_is_five_minutes_of_wall_time() {
    let off = T0 as i64 - APP as i64;
    let mut s = wall_state(off);
    assert_eq!(s.relay.wall_ms(APP), T0);
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ 1 msg"), "the 6-min-old row is outside the window");
    // the app clock advances between snapshots; wall time follows it
    reduce(&mut s, Intent::Tick { now_ms: APP + STATUS_WINDOW_MS - 1000 });
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ 1 msg"));
    reduce(&mut s, Intent::Tick { now_ms: APP + STATUS_WINDOW_MS - 999 });
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ 1 rule"), "aged out with no new snapshot");
    // offset 0 (fixtures): the two clocks are one, as before
    let s = wall_state(0);
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ 2 msgs"), "no offset: every row counts, as before");
}

#[test]
fn event_rows_are_stamped_with_wall_time() {
    let mut s = wall_state(T0 as i64 - APP as i64);
    reduce(&mut s, Intent::Tick { now_ms: APP + 2000 });
    event(&mut s, routed(7));
    let v = s.relay.view(&colors, s.now_ms);
    assert_eq!((v.feed[0].time.as_str(), v.feed[0].detail.as_str()), ("14:02:13", "7 ms"));
    assert_eq!(s.view().status.relay.as_deref(), Some("⇄ 2 msgs"));
}

#[test]
fn denial_dedupe_runs_on_wall_time_across_clock_jumps() {
    let off = T0 as i64 - APP as i64;
    let mut s = wall_state(off);
    let deny = |s: &mut AppState| {
        s.toasts.clear();
        event(s, denied("topic:deploy.done"));
        toasts(s).len()
    };
    assert_eq!(deny(&mut s), 1);
    reduce(&mut s, Intent::Tick { now_ms: APP + 30_000 });
    assert_eq!(deny(&mut s), 0, "30 s later: deduped");
    // the Mac slept an hour: the app clock barely moved, the wall clock jumped
    reduce(&mut s, Intent::Relay { snapshot: RelaySnapshot { clock_offset_ms: off + 3_600_000, ..snapshot_with_routed() } });
    reduce(&mut s, Intent::Tick { now_ms: APP + 30_100 });
    assert_eq!(deny(&mut s), 1, "an hour of wall time passed: toast again");
    assert_eq!(deny(&mut s), 0);
    // the wall clock stepped back (NTP): the entry from the "future" no longer blocks
    reduce(&mut s, Intent::Relay { snapshot: RelaySnapshot { clock_offset_ms: off - 3_600_000, ..snapshot_with_routed() } });
    assert_eq!(deny(&mut s), 1, "stepped back an hour: not stuck deduped");
}
