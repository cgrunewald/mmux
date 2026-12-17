//! f52: fixtures/agents-sessions.json through the core: the records reach the Agents tab and the
//! pane header, and the drawn buttons' ids (what `ctl click` sends) do what they say: Release ends
//! human mode, a tag chip filters, × removes a tag, the pill clears the filter.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::until;
use mmux_ffi::{Core, CoreMode, Observer};

const HUMAN: &str = "as-01JFXA0000000000000000HMN1";

struct Obs;
impl Observer for Obs {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn core() -> (Arc<Core>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/agents-sessions.json");
    let core = Arc::new(Core::new(dir.path().join("cfg"), dir.path().join("data"), CoreMode::fixture(p.display().to_string()).with_ctl(None, false), Arc::new(Obs)).expect("core"));
    (core, dir)
}

fn human_mode(c: &Core) -> Option<String> { c.with_state(|s| s.agents.sessions.find(HUMAN).map(|(_, r)| r.mode.as_str().to_owned())) }

#[test]
fn fixture_sessions_drive_the_tab_and_their_buttons() {
    let (c, _dir) = core();
    until("three sessions", Duration::from_secs(10), || c.with_state(|s| s.agents.sessions.hosts.values().map(|m| m.len()).sum::<usize>()) == 3);
    until("six agent rows", Duration::from_secs(10), || c.with_state(|s| s.agents.rows.len()) == 6);
    let v = c.with_state(|s| s.agents.view(s, mmux_model::agents::AgentFilter::All));
    let chips: Vec<_> = v.rows.iter().filter_map(|r| r.agent_session.as_ref()).collect();
    assert_eq!(chips.len(), 3, "one chip set per session");
    let h = chips.iter().find(|x| x.id == HUMAN).unwrap();
    assert_eq!(h.controller.as_ref().map(|x| x.id.as_str()), Some(format!("insp.agents.controller:{HUMAN}").as_str()));
    assert!(h.human.is_some());
    // the pane header of `test` carries the indicator too
    let headers = c.with_state(|s| s.panes.keys().filter_map(|p| s.agents.sessions.pane_human(*p)).count());
    assert_eq!(headers, 1);

    // a tag chip filters, the pill clears
    c.click(&format!("insp.agents.tag:{HUMAN}:epic"), 1);
    until("tag filter", Duration::from_secs(5), || c.with_state(|s| s.agents.sessions.tag_filter.clone()) == Some(("epic".into(), "auth".into())));
    let n = c.with_state(|s| s.agents.view(s, mmux_model::agents::AgentFilter::All).rows.len());
    assert_eq!(n, 2, "epic=auth: test + bench");
    c.click("insp.agents.tagfilter:clear", 1);
    until("filter cleared", Duration::from_secs(5), || c.with_state(|s| s.agents.sessions.tag_filter.is_none()));

    // × removes the tag (the fixture plays the daemon's agents.tag)
    c.click(&format!("insp.agents.tagrm:{HUMAN}:epic"), 1);
    until("tag removed", Duration::from_secs(5), || c.with_state(|s| s.agents.sessions.find(HUMAN).is_some_and(|(_, r)| !r.tags.contains_key("epic"))));

    // Release (pane header button) ends human mode
    assert_eq!(human_mode(&c).as_deref(), Some("human"));
    c.click(&format!("pane.agentrelease:{HUMAN}"), 1);
    until("released", Duration::from_secs(5), || human_mode(&c).as_deref() == Some("auto"));
    let headers = c.with_state(|s| s.panes.keys().filter_map(|p| s.agents.sessions.pane_human(*p)).count());
    assert_eq!(headers, 0);
}

/// GH #28: the sidebar footer through the core: the fixture's agents are its Agents rows (the inspector's, with the
/// sessions' chips); `focus panel agents` gives it the keyboard on Swift's key path (`Core::key_event`): j/k move,
/// a plain key that is not bound is swallowed (it never reaches the pane behind), ⏎ focuses the row's pane; the
/// divider drags on Swift's mouse path (`Core::mouse_event`) and the height persists.
#[test]
fn sidebar_footer_rows_keys_and_divider() {
    use mmux_ffi::{Button, KeyInput, KeyOutcome, MouseInput, MouseKind};
    let (c, _dir) = core();
    until("six agent rows", Duration::from_secs(10), || c.with_state(|s| s.agents.rows.len()) == 6);
    let foot = c.with_state(|s| serde_json::to_value(s.view().sidebar.foot).unwrap());
    assert_eq!(foot["tab"], "agents");
    let rows = foot["agents"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0]["state"], "blocked", "the one that needs you first");
    assert!(rows.iter().all(|r| r["id"].as_str().unwrap().starts_with("sidebar.foot.agent:")));
    assert!(rows.iter().any(|r| r["app_chip"] == "beads-fleet · mr-4kq"), "{rows:?}");

    c.dispatch(mmux_model::store::Intent::Command { text: "focus panel agents".into() });
    until("the list has the keys", Duration::from_secs(5), || c.with_state(|s| s.agents_foot_keys()));
    let sel = || c.with_state(|s| s.foot_sel.clone());
    let first = sel().expect("a row selected");
    let key = |code: u16, ch: &str| c.key_event(&KeyInput { keycode: code, chars: ch.into(), ..Default::default() });
    assert_eq!(key(38, "j"), KeyOutcome::Consumed);
    let second = sel().unwrap();
    assert_ne!(first, second);
    assert_eq!(key(7, "x"), KeyOutcome::Consumed, "unbound plain keys stay in the list");
    assert_eq!(sel().as_deref(), Some(second.as_str()));
    assert_eq!(key(40, "k"), KeyOutcome::Consumed);
    assert_eq!(sel().as_deref(), Some(first.as_str()));
    key(36, "\r");
    let want = c.with_state(|s| s.agents.footer(s).into_iter().find(|r| r.key == first).map(|r| r.pane)).unwrap();
    until("⏎ focused the row's pane", Duration::from_secs(5), || c.with_state(|s| s.focused_pane() == Some(want) && !s.agents_foot_keys()));

    // the divider: press on the footer's top edge, drag up 100 pt, release
    let (top, x) = c.with_state(|s| {
        let w = &s.view().windows[0];
        (w.sidebar_scroll.footer_top, w.sidebar_rect.map(|r| r.x + 40.0).unwrap())
    });
    let bottom = c.with_state(|s| s.view().windows[0].sidebar_rect.map(|r| r.y + r.h).unwrap());
    let m = |kind, y: f64| MouseInput { window: 1, x, y, kind, button: Button::Left, click_count: 1, ..Default::default() };
    c.mouse_event(&m(MouseKind::Down, top));
    c.mouse_event(&m(MouseKind::Drag, top - 100.0));
    c.mouse_event(&m(MouseKind::Up, top - 100.0));
    let h = c.with_state(|s| s.sidebar_foot_h).expect("dragged");
    assert!((h - (bottom - top + 100.0)).abs() < 0.01, "{h}");
    assert!((c.with_state(|s| s.view().windows[0].sidebar_scroll.footer_top) - (top - 100.0)).abs() < 0.01);
    assert!(c.with_state(|s| s.persist_json()).contains("\"sidebar_foot_h\""));
}
