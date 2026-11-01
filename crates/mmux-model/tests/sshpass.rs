//! R-SSHPASS (model side): the connect sheet's secure field + "Remember
//! password" checkbox; the answer carries the choice; the typed password
//! never lands in state, the view model or the element tree.

use mmux_model::store::*;
use mmux_proto::ids::HostId;

const PW: HostId = HostId::from_u128(0x0B);

fn sheet(s: &mut AppState) {
    reduce(s, Intent::HostUpdate { host_id: PW, name: "pwbox".into(), state: ConnState::Connecting, latency_ms: None, local: false });
    reduce(s, Intent::Viewport { window: 1, w: 1440.0, h: 900.0, cell_w: 8.0, cell_h: 17.0 });
    let steps = vec![ConnectStep { name: "Probe host".into(), state: "active".into(), detail: None }];
    reduce(s, Intent::ConnectProgress { host_id: PW, steps, prompt: Some("dev@pwbox's password:".into()), secret: true, digits: None });
}

#[test]
fn remember_checkbox_offered_toggled_and_carried_by_the_answer() {
    let mut s = AppState::new();
    sheet(&mut s);
    assert_eq!(s.view().connect.unwrap().remember, None, "not offered by default (OTP etc.)");
    reduce(&mut s, Intent::ConnectRemember { on: true });
    assert_eq!(s.connect.as_ref().unwrap().remember, None, "no checkbox → no toggle");

    reduce(&mut s, Intent::ConnectOffer { host_id: PW });
    let v = s.view().connect.unwrap();
    assert_eq!((v.secret, v.remember, v.prompt.as_deref()), (true, Some(false), Some("dev@pwbox's password:")), "secure field, unchecked by default");
    let t = s.element_tree(1);
    let cb = t.get("sheet.connect.remember").expect("checkbox element");
    assert_eq!((cb.role.as_str(), cb.label.as_str()), ("checkbox", "Remember password"));
    assert!(!cb.state.contains(&"checked".to_string()));
    assert!(t.get("sheet.connect.otp").unwrap().state.contains(&"secret".to_string()));
    assert_eq!(t.get("sheet.connect.submit").unwrap().role, "button");

    reduce(&mut s, Intent::ConnectRemember { on: true });
    assert!(s.element_tree(1).get("sheet.connect.remember").unwrap().state.contains(&"checked".to_string()));
    // a step update of the same prompt keeps the choice
    let steps = vec![ConnectStep { name: "Probe host".into(), state: "active".into(), detail: Some("…".into()) }];
    reduce(&mut s, Intent::ConnectProgress { host_id: PW, steps, prompt: Some("dev@pwbox's password:".into()), secret: true, digits: None });
    assert_eq!(s.view().connect.unwrap().remember, Some(true));

    let fx = reduce(&mut s, Intent::ConnectSubmit { text: "hunter2".into() });
    assert!(fx.contains(&Effect::ConnectAnswer { host_id: PW, text: "hunter2".into(), remember: true }), "{fx:?}");
    let dump = format!("{} {:?}", serde_json::to_string(&s.view()).unwrap(), s.element_tree(1));
    assert!(!dump.contains("hunter2"), "password not in view/elements");
}

#[test]
fn unchecked_answer_is_not_remembered() {
    let mut s = AppState::new();
    sheet(&mut s);
    reduce(&mut s, Intent::ConnectOffer { host_id: PW });
    let fx = reduce(&mut s, Intent::ConnectSubmit { text: " pw ".into() });
    assert!(fx.contains(&Effect::ConnectAnswer { host_id: PW, text: " pw ".into(), remember: false }), "secret sent as typed: {fx:?}");
    // JSON intents from Swift
    let i: Intent = serde_json::from_str(r#"{"intent":"connect_remember","on":true}"#).unwrap();
    assert_eq!(i, Intent::ConnectRemember { on: true });
}
