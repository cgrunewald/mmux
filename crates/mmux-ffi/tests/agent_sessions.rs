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
