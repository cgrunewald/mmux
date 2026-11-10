//! The "Pair a phone…" sheet in a real core (docs/mobile.md): `pair-phone` asks the checked hosts for
//! tokens (here: `MMUX_PAIR_TOKEN_FIXTURE`, fixtures/pair-tokens.json) and the view carries the QR's
//! `mmux://pair?p=…`; a host with no token is listed as failed; the sheet's clicks route to commands.

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use serde_json::Value;

const LOAD: Duration = Duration::from_secs(45);

fn sheet(h: &H) -> Value {
    view(h).get("pair").cloned().unwrap_or(Value::Null)
}

fn click(h: &H, id: &str) {
    let c = h.core.with_state(|s| mmux_model::registry::route_click(s, id, 1)).unwrap_or_else(|| panic!("{id} routes nowhere"));
    h.core.dispatch(mmux_model::store::Intent::Commands { commands: c });
}

#[test]
fn pair_sheet_makes_a_qr_from_the_checked_hosts() {
    let _g = env_lock();
    std::env::set_var("MMUX_PAIR_TOKEN_FIXTURE", Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/pair-tokens.json"));
    let h = fixture();
    until("hosts connected", LOAD, || h.core.with_state(|s| s.hosts.values().filter(|x| x.state == mmux_model::store::ConnState::Connected).count() >= 3));
    h.core.command("pair-phone");
    until("a QR", LOAD, || sheet(&h)["uri"].is_string());
    let s = sheet(&h);
    let uri = s["uri"].as_str().unwrap().to_owned();
    assert!(uri.starts_with("mmux://pair?p="), "{uri}");
    assert_eq!(s["label"], "iPhone");
    assert_eq!(s["expires_ms"], 1_800_000_600_000u64);
    let checked: Vec<&str> = s["hosts"].as_array().unwrap().iter().filter(|x| x["checked"] == true).map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(checked, ["mbp", "atlas", "forge"]);
    assert!(s.get("failed").is_none(), "{s}");
    // the same hosts and label: the same QR (the fixture's tokens are fixed)
    click(&h, "sheet.pair.regenerate");
    until("regenerated", LOAD, || !sheet(&h)["busy"].as_bool().unwrap_or(false));
    assert_eq!(sheet(&h)["uri"].as_str(), Some(uri.as_str()));
    // tick the offline prod-box: it has no token → listed as failed; the QR still carries the others
    click(&h, "sheet.pair.host:prod-box");
    until("prod-box failed", LOAD, || sheet(&h)["failed"].as_array().is_some_and(|f| f.iter().any(|x| x["host"] == "prod-box")));
    // untick everything: no request, an error instead of a QR
    for n in ["mbp", "atlas", "forge", "prod-box"] {
        click(&h, &format!("sheet.pair.host:{n}"));
    }
    until("nothing checked", LOAD, || sheet(&h)["error"] == "Pick at least one machine");
    assert!(sheet(&h)["uri"].is_null());
    // a new label asks again
    click(&h, "sheet.pair.host:atlas");
    h.core.command("pair-phone label 'Work phone'");
    until("relabelled", LOAD, || sheet(&h)["label"] == "Work phone" && sheet(&h)["uri"].is_string());
    let p = mmux_quic::qr::PairingPayload::parse(sheet(&h)["uri"].as_str().unwrap()).unwrap();
    assert_eq!(p.label.as_deref(), Some("Work phone"));
    assert_eq!(p.hosts.iter().map(|x| x.endpoint.name.as_str()).collect::<Vec<_>>(), ["atlas"]);
    // the label control opens the palette prompt; Close drops the sheet
    click(&h, "sheet.pair.label");
    until("prompt", LOAD, || h.core.with_state(|s| s.palette.prompt.as_ref().is_some_and(|p| p.command == "pair-phone label")));
    h.core.command("palette close");
    click(&h, "sheet.pair.close");
    until("closed", LOAD, || sheet(&h).is_null());
    std::env::remove_var("MMUX_PAIR_TOKEN_FIXTURE");
}
