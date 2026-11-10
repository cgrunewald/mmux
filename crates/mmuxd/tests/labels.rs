//! h10: pane labels (`pane.label.*`), OSC 7501 agent status, `HC_TERMINAL_ID`.

mod common;

use std::{collections::BTreeMap, path::Path, time::Duration};

use common::*;
use mmux_proto::{
    error::ErrorCode,
    ids::{PaneId, SessionId},
    labels::{m as lm, t as lt, AgentState, PaneLabelSetParams, PaneLabels, PaneSel, MAX_LABELS, MAX_VALUE},
    methods::{m, Empty, PaneSpawnParams, PaneSpawnResult, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::testclient::TestClient;

fn kv(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> { pairs.iter().map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned))).collect() }

fn set_p(pane: PaneId, pairs: &[(&str, Option<&str>)]) -> PaneLabelSetParams { PaneLabelSetParams { pane, address: None, set: kv(pairs) } }

fn labels_of(l: &PaneLabels) -> Vec<(&str, &str)> { l.labels.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect() }

async fn get<S: IO>(c: &mut TestClient<S>, pane: PaneId) -> PaneLabels { c.ok::<lm::PaneLabelGet>(&PaneSel { pane, address: None }).await }

/// Poll `pane.label.get` until `pred` holds.
async fn wait_labels<S: IO>(c: &mut TestClient<S>, pane: PaneId, what: &str, pred: impl Fn(&PaneLabels) -> bool) -> PaneLabels {
    let mut last = PaneLabels::default();
    for _ in 0..150 {
        last = get(c, pane).await;
        if pred(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what}: {last:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn set_get_clear_by_id_and_address() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, None).await;
    let a = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;
    let b = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;

    let la = get(&mut c, a).await;
    let lb = get(&mut c, b).await;
    assert_eq!((la.address.as_str(), lb.address.as_str()), ("t1", "t2"), "addresses by spawn order");
    assert!(la.labels.is_empty() && la.agent_status.is_none());

    let r = c.ok::<lm::PaneLabelSet>(&set_p(a, &[("agent.model", Some("opus")), ("agent.ctx", Some("41%"))])).await;
    assert_eq!(labels_of(&r), vec![("agent.ctx", "41%"), ("agent.model", "opus")]);
    assert!(c.wait_until(T, |c| c.has_event("pane.labels", |e| e.decode::<lt::PaneLabelsChanged>().is_ok_and(|d| d.pane == a && d.labels.len() == 2))).await, "pane.labels event");

    // by address; null and "" both remove
    let by_addr = PaneLabelSetParams { pane: PaneId::default(), address: Some("t1".into()), set: kv(&[("agent.ctx", None), ("x", Some("1"))]) };
    let r = c.ok::<lm::PaneLabelSet>(&by_addr).await;
    assert_eq!(r.pane, a);
    assert_eq!(labels_of(&r), vec![("agent.model", "opus"), ("x", "1")]);
    let r = c.ok::<lm::PaneLabelSet>(&set_p(a, &[("x", Some("")), ("agent.model", None)])).await;
    assert!(r.labels.is_empty(), "cleared: {r:?}");
    let got = c.ok::<lm::PaneLabelGet>(&PaneSel { pane: PaneId::default(), address: Some("t1".into()) }).await;
    assert_eq!(got, r);
    assert!(get(&mut c, b).await.labels.is_empty(), "other pane untouched");

    // list = every pane, address order
    c.ok::<lm::PaneLabelSet>(&set_p(b, &[("role", Some("reviewer"))])).await;
    let list = c.ok::<lm::PaneLabelList>(&Empty {}).await.panes;
    assert_eq!(list.iter().map(|p| (p.pane, p.address.as_str())).collect::<Vec<_>>(), vec![(a, "t1"), (b, "t2")]);
    assert_eq!(labels_of(&list[1]), vec![("role", "reviewer")]);

    // unknown pane / address
    for p in [set_p(PaneId::new(), &[("a", Some("1"))]), PaneLabelSetParams { pane: PaneId::default(), address: Some("t99".into()), set: kv(&[]) }] {
        assert_eq!(c.call::<lm::PaneLabelSet>(&p).await.unwrap().unwrap_err().code, ErrorCode::NotFound);
    }
    let bad = PaneLabelSetParams { pane: PaneId::default(), address: Some("seven".into()), set: kv(&[]) };
    assert_eq!(c.call::<lm::PaneLabelSet>(&bad).await.unwrap().unwrap_err().code, ErrorCode::InvalidParams);

    // a killed pane's labels go with it
    c.ok::<m::PaneKill>(&mmux_proto::methods::PaneKillParams { pane: b, ..Default::default() }).await;
    for _ in 0..50 {
        if c.call::<lm::PaneLabelGet>(&PaneSel { pane: b, address: None }).await.unwrap().is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(c.call::<lm::PaneLabelGet>(&PaneSel { pane: b, address: None }).await.unwrap().unwrap_err().code, ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_are_invalid_params_and_change_nothing() {
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let a = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await.pane.id;
    c.ok::<lm::PaneLabelSet>(&set_p(a, &[("keep", Some("1"))])).await;

    let long_key = "k".repeat(65);
    let big = "v".repeat(MAX_VALUE + 1);
    let max_ok = "v".repeat(MAX_VALUE);
    let cases: Vec<(&str, PaneLabelSetParams)> = vec![
        ("uppercase key", set_p(a, &[("new", Some("1")), ("Agent", Some("x"))])),
        ("space in key", set_p(a, &[("a b", Some("x"))])),
        ("empty key", set_p(a, &[("", Some("x"))])),
        ("65-byte key", set_p(a, &[(&long_key, Some("x"))])),
        ("value over 1 KiB", set_p(a, &[("new", Some(&big))])),
    ];
    for (what, p) in cases {
        let e = c.call::<lm::PaneLabelSet>(&p).await.unwrap().unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams, "{what}: {e:?}");
    }
    assert_eq!(labels_of(&get(&mut c, a).await), vec![("keep", "1")], "failed sets changed nothing");

    // exactly at the limits is fine
    let k64 = "k".repeat(64);
    c.ok::<lm::PaneLabelSet>(&set_p(a, &[(&k64, Some(&max_ok))])).await;
    // 64 labels total: ok; one more: refused as a whole
    let names: Vec<String> = (0..MAX_LABELS - 2).map(|i| format!("l{i}")).collect();
    let fill: Vec<(&str, Option<&str>)> = names.iter().map(|n| (n.as_str(), Some("x"))).collect();
    assert_eq!(c.ok::<lm::PaneLabelSet>(&set_p(a, &fill)).await.labels.len(), MAX_LABELS);
    let e = c.call::<lm::PaneLabelSet>(&set_p(a, &[("one.more", Some("x"))])).await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    // replacing + removing within the limit still works
    let r = c.ok::<lm::PaneLabelSet>(&set_p(a, &[("one.more", Some("x")), ("l0", None)])).await;
    assert_eq!(r.labels.len(), MAX_LABELS);
    assert!(r.labels.contains_key("one.more") && !r.labels.contains_key("l0"));
}

/// OSC 7501 split across PTY reads, with BEL and with ST (ESC and `\` in
/// separate writes), unknown keys ignored, bad states dropped.
#[tokio::test(flavor = "multi_thread")]
async fn osc_7501_agent_status_split_bel_st() {
    let env = start().await;
    let mut c = env.client().await;
    subscribe(&mut c, &["pane.agent_status"]).await;
    let s = session(&mut c, None).await;
    let script = r"
        printf '\033]7501;turn=3:state=wor'; sleep 0.3
        printf 'king:foo=bar:app=claude\007'; sleep 0.5
        printf '\033]7501;state=busy:app=nope\007'; sleep 0.3
        printf '\033]7501;app=nostate\007'; sleep 0.3
        printf '\033]7501;state=blo'; sleep 0.3
        printf 'cked:app=claude\033'; sleep 0.3
        printf '\\'; sleep 0.5
        printf '\033]7501;state=done\033\\'
        sleep 30";
    let p = spawn(&mut c, s, sh(script), (80, 24)).await.pane.id;
    let ev = |c: &TestClient, st: AgentState, app: Option<&str>| {
        c.has_event("pane.agent_status", |e| e.decode::<lt::PaneAgentStatus>().is_ok_and(|d| d.pane == p && d.agent_status.as_ref().is_some_and(|a| a.state == st && a.app.as_deref() == app)))
    };
    assert!(c.wait_until(T, |c| ev(c, AgentState::Working, Some("claude"))).await, "working (BEL, split)");
    assert!(c.wait_until(T, |c| ev(c, AgentState::Blocked, Some("claude"))).await, "blocked (ST split between ESC and \\)");
    assert!(c.wait_until(T, |c| ev(c, AgentState::Done, None)).await, "done (ST)");
    let states: Vec<_> = c
        .events
        .iter()
        .filter_map(|e| e.decode::<lt::PaneAgentStatus>().ok())
        .filter(|d| d.pane == p)
        .map(|d| d.agent_status.map(|a| (a.state, a.app)))
        .collect();
    assert_eq!(
        states,
        vec![Some((AgentState::Working, Some("claude".into()))), Some((AgentState::Blocked, Some("claude".into()))), Some((AgentState::Done, None))],
        "bad state / missing state sequences are dropped"
    );
    let l = get(&mut c, p).await;
    let st = l.agent_status.unwrap();
    assert_eq!((st.state, st.app), (AgentState::Done, None));
    assert!(st.at > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn env_visible_in_spawned_shell() {
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let _first = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await;
    let r = spawn(&mut c, s, sh("echo \"ID=[$HC_TERMINAL_ID] HERDR=[$MMUX_HERDR]\"; sleep 30"), (80, 24)).await;
    let want = format!("ID=[{}] HERDR=[1]", get(&mut c, r.pane.id).await.address);
    assert_eq!(want, "ID=[t2] HERDR=[1]");
    assert!(c.wait_until(T, |c| c.text(r.channel).contains(&want)).await, "{want} in {:?}", c.text(r.channel));
}

// ------------------------------------------------------------ handoff + restore

fn shell() -> String {
    for s in ["/bin/bash", "/bin/zsh", "/usr/bin/zsh"] {
        if Path::new(s).exists() {
            return s.into();
        }
    }
    "/bin/sh".into()
}

async fn spawn_shell(c: &mut TestClient, s: SessionId) -> PaneSpawnResult {
    let p = PaneSpawnParams { session: s, kind: PaneKind::Shell, argv: Some(vec![shell()]), cwd: None, env: None, size: Size { cols: 100, rows: 30 }, private: false };
    let r = c.ok::<m::PaneSpawn>(&p).await;
    c.credit(r.channel, c.window).await.unwrap();
    r
}

struct KillOnDrop(i32);
impl Drop for KillOnDrop {
    fn drop(&mut self) { unsafe { libc::kill(self.0, libc::SIGTERM) }; }
}

/// Labels and addresses survive a re-exec handoff (agent status too: same
/// processes) and a cold restart (agent status cleared: new processes).
#[tokio::test(flavor = "multi_thread")]
async fn labels_survive_handoff_and_restart() {
    let h = Home::new();
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid = h.wait_new_pid(None).await;
    let mut guard = KillOnDrop(pid);
    let mut c = h.client().await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "h10".into(), worktree: None, cwd: Some("/tmp".into()) }).await.id;
    let a = spawn_shell(&mut c, s).await;
    let b = spawn_shell(&mut c, s).await;
    let (a, b, a_ch) = (a.pane.id, b.pane.id, a.channel);
    c.ok::<lm::PaneLabelSet>(&set_p(a, &[("agent.model", Some("opus")), ("herdr.seen", Some("4"))])).await;
    c.ok::<lm::PaneLabelSet>(&set_p(b, &[("role", Some("b"))])).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    c.input(a_ch, b"printf '\\033]7501;state=working:app=claude\\007'\r").await.unwrap();
    let before = wait_labels(&mut c, a, "agent status before upgrade", |l| l.agent_status.is_some()).await;
    let before_b = get(&mut c, b).await;
    assert_eq!((before.address.as_str(), before_b.address.as_str()), ("t1", "t2"));

    let out = h.cmd(&["upgrade"]).output().await.unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let _ = tokio::time::timeout(T, async { while c.recv().await.is_ok() {} }).await;
    assert_eq!(h.daemon_pid(), Some(pid), "same pid (re-exec)");
    let mut c = h.client().await;
    assert_eq!(get(&mut c, a).await, before, "labels + agent status + address after handoff");
    assert_eq!(get(&mut c, b).await, before_b);
    // the shell still has its id, and the daemon resolves it
    let a_ch = c.ok::<m::PaneAttach>(&mmux_proto::methods::PaneAttachParams { pane: a, ..Default::default() }).await.channel;
    c.credit(a_ch, c.window).await.unwrap();
    c.input(a_ch, b"echo \"ID=[$HC_TERMINAL_ID]\"\r").await.unwrap();
    assert!(c.wait_until(T, |c| c.text(a_ch).contains("ID=[t1]")).await, "{}", c.text(a_ch));
    // a new pane after the handoff gets a fresh number
    let p3 = spawn_shell(&mut c, s).await.pane.id;
    assert_eq!(get(&mut c, p3).await.address, "t3");
    drop(c);

    // cold restart: kill -9, start again; panes are respawned with the same ids
    unsafe { libc::kill(pid, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(h.cmd(&["serve", "--daemonize"]).status().await.unwrap().success());
    let pid2 = h.wait_new_pid(Some(pid)).await;
    guard.0 = pid2;
    let mut c = h.client().await;
    let after = wait_labels(&mut c, a, "restored pane a", |_| true).await;
    assert_eq!((after.address.as_str(), labels_of(&after)), ("t1", labels_of(&before)));
    assert_eq!(after.agent_status, None, "cold restart: the agent is a new process");
    assert_eq!(get(&mut c, b).await.labels, before_b.labels);
    let a_ch = c.ok::<m::PaneAttach>(&mmux_proto::methods::PaneAttachParams { pane: a, ..Default::default() }).await.channel;
    c.credit(a_ch, c.window).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    c.input(a_ch, b"echo \"ID=[$HC_TERMINAL_ID]\"\r").await.unwrap();
    assert!(c.wait_until(T, |c| c.text(a_ch).contains("ID=[t1]")).await, "restored shell keeps its address: {}", c.text(a_ch));
}

/// `pane.list` (raw method, mobile clients): every pane's model with the title
/// the program set, its size, and its state.
#[tokio::test]
async fn pane_list_returns_models_with_titles() {
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let a = spawn(&mut c, s, sh("printf '\\033]2;build-logs\\007'; sleep 30"), (100, 30)).await;
    let b = spawn(&mut c, s, sh("sleep 30"), (80, 24)).await;
    let mut got = Vec::new();
    for _ in 0..100 {
        got = c.ok::<mmux_proto::methods::raw::PaneList>(&Empty {}).await.panes;
        if got.iter().any(|p| p.id == a.pane.id && p.title == "build-logs") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pa = got.iter().find(|p| p.id == a.pane.id).expect("pane a listed");
    assert_eq!(pa.title, "build-logs", "{got:?}");
    assert_eq!((pa.session_id, pa.size.cols, pa.size.rows), (s, 100, 30));
    assert!(got.iter().any(|p| p.id == b.pane.id && p.session_id == s));
    assert!(!mmux_proto::methods::METHODS.contains(&"pane.list"), "raw: decodes as Call::Unknown");
}
