//! The "Pair a phone…" sheet in the reducer (docs/mobile.md): `pair-phone` opens it with the connected hosts
//! checked and asks the I/O layer for a QR; every change asks again; a stale answer is dropped; the label
//! control opens the palette prompt; the view diff tells Swift when the sheet closed.

use mmux_model::pair::PairDone;
use mmux_model::store::*;
use mmux_model::view::diff;
use mmux_proto::ids::HostId;

fn state() -> AppState {
    let mut s = AppState::new();
    for (n, id, st, local) in [("mbp", 1, ConnState::Connected, true), ("atlas", 2, ConnState::Connected, false), ("prod-box", 3, ConnState::Disconnected, false)] {
        reduce(&mut s, Intent::HostUpdate { host_id: HostId::from_u128(id), name: n.into(), state: st, latency_ms: None, local });
    }
    reduce(&mut s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    s
}

fn asks(fx: &[Effect]) -> Vec<(Vec<String>, String, u64)> {
    fx.iter().filter_map(|e| if let Effect::PairPhone { hosts, label, generation } = e { Some((hosts.clone(), label.clone(), *generation)) } else { None }).collect()
}

fn cmd(s: &mut AppState, t: &str) -> Vec<Effect> {
    reduce(s, Intent::Command { text: t.into() })
}

#[test]
fn open_asks_for_the_connected_hosts_and_changes_ask_again() {
    let mut s = state();
    let a = asks(&cmd(&mut s, "pair-phone"));
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].0, ["mbp", "atlas"]);
    assert_eq!(a[0].1, "iPhone");
    let v = s.view().pair.unwrap();
    assert!(v.busy);
    assert_eq!(v.hosts.iter().map(|h| (h.name.as_str(), h.checked, h.online)).collect::<Vec<_>>(), [("mbp", true, true), ("atlas", true, true), ("prod-box", false, false)]);

    let b = asks(&cmd(&mut s, "pair-phone toggle prod-box"));
    assert_eq!(b[0].0, ["mbp", "atlas", "prod-box"]);
    // the first answer arrives late: dropped; the second lands
    s.pair_done(a[0].2, Ok(PairDone { uri: "mmux://pair?p=old".into(), expires_ms: 1, failed: vec![] }));
    assert!(s.view().pair.unwrap().uri.is_none());
    s.pair_done(b[0].2, Ok(PairDone { uri: "mmux://pair?p=new".into(), expires_ms: 9, failed: vec![("prod-box".into(), "offline".into())] }));
    let v = s.view().pair.unwrap();
    assert_eq!((v.uri.as_deref(), v.expires_ms, v.failed.len(), v.busy), (Some("mmux://pair?p=new"), Some(9), 1, false));

    let c = asks(&cmd(&mut s, "pair-phone label 'Work phone'"));
    assert_eq!(c[0].1, "Work phone");
    assert_eq!(asks(&cmd(&mut s, "pair-phone regenerate")).len(), 1);
    // an unknown host: a toast, no request
    assert!(asks(&cmd(&mut s, "pair-phone toggle nope")).is_empty());
}

#[test]
fn label_without_text_opens_the_palette_prompt() {
    let mut s = state();
    cmd(&mut s, "pair-phone");
    let fx = cmd(&mut s, "pair-phone label");
    assert!(asks(&fx).is_empty());
    let p = s.palette.prompt.as_ref().expect("a prompt");
    assert_eq!(p.command, "pair-phone label");
    // the sheet stays under the palette
    assert!(s.view().pair.is_some());
}

#[test]
fn controls_without_the_sheet_do_nothing_and_close_reaches_swift() {
    let mut s = state();
    assert!(asks(&cmd(&mut s, "pair-phone regenerate")).is_empty());
    assert!(s.view().pair.is_none());
    cmd(&mut s, "pair-phone");
    let open = s.view();
    cmd(&mut s, "pair-phone close");
    let closed = s.view();
    assert!(closed.pair.is_none());
    // the section went away: the diff carries it as null (Swift's merger would keep the old sheet otherwise)
    let d = diff(Some(&open), &closed, 2);
    assert_eq!(d.changed.get("pair"), Some(&serde_json::Value::Null));
}

#[test]
fn the_sheet_and_its_controls_have_click_routes() {
    let mut s = state();
    cmd(&mut s, "pair-phone");
    for (id, want) in [("sheet.pair.host:atlas", "pair-phone toggle atlas"), ("sheet.pair.label", "pair-phone label"), ("sheet.pair.regenerate", "pair-phone regenerate"), ("sheet.pair.close", "pair-phone close")] {
        let c = mmux_model::registry::route_click(&s, id, 1).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(c.iter().map(|c| c.to_string()).collect::<Vec<_>>(), [want], "{id}");
    }
    for id in ["sheet.pair", "sheet.pair.qr", "sheet.pair.expiry", "sheet.pair.failed:atlas"] {
        assert!(mmux_model::registry::route_click(&s, id, 1).is_none(), "{id} is not a control");
        assert!(mmux_model::registry::allowed(id).is_some(), "{id} allowlisted");
    }
}
