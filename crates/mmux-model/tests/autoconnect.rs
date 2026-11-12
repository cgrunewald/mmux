//! R-AUTOCONNECT (model side): `[ui] auto_connect` / `[hosts.X] auto_connect`,
//! the retry cadence keys, the offline host row note, and `system wake|network`.

use mmux_model::store::*;
use mmux_proto::ids::HostId;

const ATLAS: HostId = HostId::from_u128(0x03);
const PROD: HostId = HostId::from_u128(0x01);

fn load(s: &mut AppState, text: &str) {
    reduce(s, Intent::ConfigLoaded { file: "c.toml".into(), text: text.into() });
}

#[test]
fn auto_connect_config_defaults_and_overrides() {
    let mut s = AppState::new();
    load(&mut s, "[hosts.atlas]\n[hosts.forge]\nauto_connect = false\n");
    assert!(s.active.config.ui.auto_connect);
    assert_eq!((s.active.config.ui.auto_connect_retry, s.active.config.ui.auto_connect_max), (60, 900));
    assert!(s.host_auto_connect("atlas"));
    assert!(!s.host_auto_connect("forge"));
    assert!(s.host_auto_connect("not-configured"));

    load(&mut s, "[ui]\nauto_connect = false\nauto_connect_retry = \"5s\"\nauto_connect_max = \"1m30s\"\n[hosts.atlas]\nauto_connect = true\n[hosts.forge]\n");
    assert!(s.host_auto_connect("atlas"), "host overrides [ui]");
    assert!(!s.host_auto_connect("forge"));
    assert_eq!((s.active.config.ui.auto_connect_retry, s.active.config.ui.auto_connect_max), (5, 90));
    let (_, d) = mmux_model::config::parse_config("c.toml", "[ui]\nauto_connect_retry = 5\n[hosts.a]\nauto_connect = false\n");
    assert!(d.is_empty(), "{d:?}");

    let (_, d) = mmux_model::config::parse_config("c.toml", "[ui]\nauto_connect = \"yes\"\nauto_connect_retry = \"soon\"\n[hosts.a]\nauto_connect = 1\n");
    let msgs: Vec<String> = d.iter().map(|d| d.message.clone()).collect();
    assert!(msgs.iter().any(|m| m.contains("hosts.a.auto_connect must be true or false")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("ui.auto_connect must be true or false")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("ui.auto_connect_retry must be a duration")), "{msgs:?}");
}

#[test]
fn offline_host_row_shows_retry_note_quietly() {
    let mut s = AppState::new();
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Failed, latency_ms: None, local: false });
    reduce(&mut s, Intent::HostUpdate { host_id: PROD, name: "prod-box".into(), state: ConnState::Disconnected, latency_ms: None, local: false });
    reduce(&mut s, Intent::HostMeta { host_id: PROD, connector: Some("corp".into()), order: None, address: None });
    let label = |s: &AppState, n: &str| s.view().sidebar.hosts.iter().find(|h| h.name == n).map(|h| (h.label.clone(), h.off)).unwrap();
    assert_eq!(label(&s, "atlas"), ("failed".into(), true));
    reduce(&mut s, Intent::HostRetry { host_id: ATLAS, label: Some("retrying in 4m".into()) });
    reduce(&mut s, Intent::HostRetry { host_id: PROD, label: Some("click to connect".into()) });
    assert_eq!(label(&s, "atlas"), ("retrying in 4m".into(), true));
    assert_eq!(label(&s, "prod-box"), ("corp · click to connect".into(), true));
    let missing = "no daemon build for Linux aarch64";
    reduce(&mut s, Intent::HostRetry { host_id: PROD, label: Some(missing.into()) });
    assert_eq!(label(&s, "prod-box"), (missing.into(), true));
    // while connecting the row says so; once connected the note is gone for good
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connecting, latency_ms: None, local: false });
    assert_eq!(label(&s, "atlas").0, "connecting…");
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: Some(3), local: false });
    assert_eq!(label(&s, "atlas"), ("3 ms".into(), false));
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Failed, latency_ms: None, local: false });
    assert_eq!(label(&s, "atlas").0, "failed");
    reduce(&mut s, Intent::HostRetry { host_id: PROD, label: None });
    assert_eq!(label(&s, "prod-box").0, "corp · signed out");
}

/// QUIC by default: a live host's row says which transport the connection took;
/// it follows reconnects (QUIC ↔ ssh fallback) and survives state updates.
#[test]
fn connected_host_row_shows_the_transport() {
    let mut s = AppState::new();
    let label = |s: &AppState| s.view().sidebar.hosts.iter().find(|h| h.name == "atlas").map(|h| h.label.clone()).unwrap();
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connecting, latency_ms: None, local: false });
    reduce(&mut s, Intent::HostTransport { host_id: ATLAS, transport: Some("quic".into()) });
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: None, local: false });
    assert_eq!(label(&s), "connected · quic");
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Reconnecting, latency_ms: None, local: false });
    assert_eq!(label(&s), "reconnecting…");
    reduce(&mut s, Intent::HostTransport { host_id: ATLAS, transport: Some("ssh".into()) });
    reduce(&mut s, Intent::HostUpdate { host_id: ATLAS, name: "atlas".into(), state: ConnState::Connected, latency_ms: Some(4), local: false });
    assert_eq!(label(&s), "4 ms · ssh");
    // no transport known (fixtures, older paths): unchanged
    reduce(&mut s, Intent::HostTransport { host_id: ATLAS, transport: None });
    assert_eq!(label(&s), "4 ms");
}

#[test]
fn system_command_becomes_an_effect() {
    let mut s = AppState::new();
    let fx = reduce(&mut s, Intent::Command { text: "system wake".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::SystemEvent { event } if event == "wake")), "{fx:?}");
    let fx = reduce(&mut s, Intent::Command { text: "system network".into() });
    assert!(fx.iter().any(|e| matches!(e, Effect::SystemEvent { event } if event == "network")));
    let fx = reduce(&mut s, Intent::Command { text: "system reboot".into() });
    assert!(!fx.iter().any(|e| matches!(e, Effect::SystemEvent { .. })));
    // the app posts it as JSON
    let i: Intent = serde_json::from_str(r#"{"intent":"command","text":"system wake"}"#).unwrap();
    assert!(reduce(&mut s, i).iter().any(|e| matches!(e, Effect::SystemEvent { .. })));
}
