//! `mmux ctl` server (§14, Z1/Z3/Z6/K3): local unix socket, JSON lines.
//!
//! Request:  `{"id": 1, "cmd": "click", "args": {"el": "insp.tab:doc"}, "agent": "claude"}`
//! Reply:    `{"id": 1, "ok": true, "result": {...}}` | `{"id": 1, "ok": false, "error": "..."}`
//! `events --follow` replies with one `{"id":1,"event":{...}}` line per event until the
//! client disconnects. Socket 0600, peer uid must equal ours. Pointer/key/type/send-keys
//! actions are appended to `<data>/ctl.log` and shown (ghost pointer, status line).

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use mmux_model::element::{self, Element};
use mmux_model::keys::{parse_ctl_keys, KeyEvent as MKeyEvent};
use mmux_model::layout::RectF;
use mmux_model::store::{FocusArea, Intent};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::core::{Inner, Out};
use crate::types::*;

pub const UI_TIMEOUT: Duration = Duration::from_secs(10);

/// Every command the server knows (for `mmux ctl help` / the agent skill); lives in
/// mmux-model so `mmux skill install` can generate SKILL.md without the app.
pub const COMMANDS: &[(&str, &str)] = mmux_model::skill::CTL_COMMANDS;

pub fn start_server(i: &Arc<Inner>, path: &Path) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("ctl dir: {e}"))?;
    }
    // a stale socket from a crashed run
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(format!(
                "ctl socket {} is in use (another mmux running?)",
                path.display()
            ));
        }
        let _ = std::fs::remove_file(path);
    }
    let l = {
        let _g = i.rt.enter();
        UnixListener::bind(path).map_err(|e| format!("ctl bind {}: {e}", path.display()))?
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    *i.ctl_path.lock().unwrap() = Some(path.to_path_buf());
    let w = Arc::downgrade(i);
    i.spawn(async move {
        loop {
            let Ok((s, _)) = l.accept().await else {
                continue;
            };
            let Some(i) = w.upgrade() else { return };
            let me = unsafe { libc::getuid() };
            let cred = s.peer_cred().ok();
            if peer_allowed(cred.as_ref().map(|c| c.uid()), me) {
                let pid = cred.and_then(|c| c.pid());
                i.spawn(serve(i.clone(), s, pid));
            } else {
                drop(s);
            }
        }
    });
    Ok(())
}

/// Only a peer running as our own uid may use the socket; an unknown peer
/// (credentials unavailable) is refused.
pub fn peer_allowed(peer_uid: Option<u32>, me: u32) -> bool {
    peer_uid == Some(me)
}

async fn serve(i: Arc<Inner>, s: UnixStream, pid: Option<i32>) {
    let (r, mut wr) = s.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = wr
                    .write_all(
                        format!(
                            "{}\n",
                            json!({"ok": false, "error": format!("bad json: {e}")})
                        )
                        .as_bytes(),
                    )
                    .await;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let cmd = req
            .get("cmd")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let follow = req
            .pointer("/args/follow")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if cmd == "events" && follow {
            let agent = req
                .get("agent")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| default_agent(&i));
            if let Err(e) = approve(&i, "read", &agent).await {
                let _ = wr
                    .write_all(
                        format!("{}\n", json!({"id": id, "ok": false, "error": e})).as_bytes(),
                    )
                    .await;
                continue;
            }
            let topics: Option<Vec<String>> = req
                .pointer("/args/topics")
                .and_then(|t| serde_json::from_value(t.clone()).ok());
            let mut rx = i.events.subscribe();
            let _ = wr
                .write_all(
                    format!(
                        "{}\n",
                        json!({"id": id, "ok": true, "result": {"following": true}})
                    )
                    .as_bytes(),
                )
                .await;
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if !topic_ok(&ev, topics.as_deref()) {
                            continue;
                        }
                        if wr
                            .write_all(format!("{}\n", json!({"id": id, "event": ev})).as_bytes())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        }
        let reply = handle(&i, req, pid).await;
        if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
            return;
        }
    }
}

fn topic_ok(ev: &Value, topics: Option<&[String]>) -> bool {
    match topics {
        None | Some([]) => true,
        Some(t) => ev
            .get("type")
            .and_then(|x| x.as_str())
            .is_some_and(|ty| t.iter().any(|x| x == ty || x == "*")),
    }
}

fn ok(id: &Value, result: Value) -> Value {
    json!({"id": id, "ok": true, "result": result})
}

fn err(id: &Value, e: impl std::fmt::Display) -> Value {
    json!({"id": id, "ok": false, "error": e.to_string()})
}

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}
fn f(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}
fn b(a: &Value, k: &str) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn window_of(i: &Inner, a: &Value) -> u64 {
    a.get("window").and_then(|v| v.as_u64()).unwrap_or_else(|| {
        i.st.lock()
            .unwrap()
            .app
            .windows
            .first()
            .map(|w| w.id.0)
            .unwrap_or(1)
    })
}

fn tree(i: &Inner, w: u64) -> Element {
    i.st.lock().unwrap().app.element_tree(w)
}

/// Small summary returned after every input command (`state_after`).
pub fn state_after(i: &Inner) -> Value {
    let s = i.st.lock().unwrap();
    let a = &s.app;
    json!({
        "focus": a.focus.name(),
        "mode": a.engine.mode,
        "workspace": a.ws_index(),
        "tab": a.tab().map(|t| t.name.clone()),
        "pane": a.focused_pane().map(|p| format!("{}/{}", a.host_name(p.host_id), p.pane_id)),
        "palette_open": a.palette.open,
        "pending_prefix": a.engine.pending_seq().map(mmux_model::keys::seq_glyph),
        "inspector_tab": a.workspace().and_then(|w| w.inspector.tabs.get(w.inspector.active)).map(|t| t.title.clone()),
        "driving": a.driving.is_some(),
    })
}

/// M6: `state_after` once the command's async work landed: pane spawns placed (a split
/// answers with the new pane focused, not the old one), bounded at 2 s.
pub async fn after(i: &Arc<Inner>) -> Value {
    settle(i, Duration::from_secs(2)).await;
    state_after(i)
}

/// Wait (bounded) until no pane spawn is pending.
pub async fn settle(i: &Arc<Inner>, max: Duration) {
    let end = std::time::Instant::now() + max;
    let busy = |i: &Arc<Inner>| {
        i.busy.load(std::sync::atomic::Ordering::SeqCst) > 0
            || !i.st.lock().unwrap().app.pending_spawns.is_empty()
    };
    while busy(i) && std::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Element / area that receives typed text right now (M6: computed before dispatch).
fn type_target(i: &Inner) -> String {
    let s = i.st.lock().unwrap();
    match (&s.app.text_field, &s.app.focus) {
        (Some(f), _) => f.clone(),
        (None, FocusArea::Pane) => s
            .app
            .focused_pane()
            .map(|p| format!("pane:{}/{}", s.app.host_name(p.host_id), p.pane_id))
            .unwrap_or_else(|| "pane".into()),
        (None, f) => f.name(),
    }
}

/// Agent name for requests without one: the fixture's `agent` (mock: `claude`), else `agent`.
fn default_agent(i: &Inner) -> String {
    i.fixture
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|f| f.fx.agent.clone())
        .unwrap_or_else(|| "agent".into())
}

fn log_action(i: &Inner, agent: &str, pid: Option<i32>, cmd: &str, args: &Value) {
    let p = i.data_dir.join("ctl.log");
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = json!({"ts_ms": ts, "agent": agent, "pid": pid, "cmd": cmd, "args": args});
    if let Ok(mut fh) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(p)
    {
        let _ = writeln!(fh, "{line}");
    }
}

/// Forward a UI request to Swift and wait for `ctl_reply`.
pub async fn ui(i: &Arc<Inner>, req: CtlUiRequest) -> Result<CtlUiResult, String> {
    let id = i.next_req.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = tokio::sync::oneshot::channel();
    i.ui_pending.lock().unwrap().insert(id, tx);
    i.send(Out::Ctl(
        id,
        serde_json::to_string(&req).unwrap_or_default(),
    ));
    match tokio::time::timeout(UI_TIMEOUT, rx).await {
        Ok(Ok(r)) if r.ok => Ok(r),
        Ok(Ok(r)) => Err(r.error.unwrap_or_else(|| "app refused".into())),
        Ok(Err(_)) => Err("app dropped the request".into()),
        Err(_) => {
            i.ui_pending.lock().unwrap().remove(&id);
            Err("app did not answer (timeout)".into())
        }
    }
}

/// Approval group of a ctl command (F7: every command has one, so every group in
/// `[ctl] require_approval` gates something). `act` = every group except `read`.
pub fn approval_group(cmd: &str) -> &'static str {
    match cmd {
        "click" | "hover" | "move" | "drag" | "scroll" => "pointer",
        "keys" => "keys",
        "type" => "type",
        "send-keys" => "send-keys",
        "run" | "hooks" => "run",
        "shot" => "shot",
        "say" | "notify" | "message" => "notify",
        _ => "read",
    }
}

/// The `apps.*` ctl verbs (`mmux apps|fleet|net …` while the app runs) that only read.
const APPS_READ_VERBS: [&str; 9] = ["apps.plan", "apps.status", "apps.logs", "apps.jobs.history", "apps.jobs.log", "apps.net.status", "apps.net.path", "apps.fleet.docs", "apps.config"];

/// Approval group of an `apps` / `apps.*` ctl command: `apps` for what changes the fleet or acts as an
/// app (install, consent, restart, rollback, rm, rollout, stop/start, config.set, run, revoke, secret, fleet
/// enroll/label/network, and `apps panel … call`: the panel's bridge, as the panel), `read` for the
/// rest. Like every group it asks only when `[ctl] require_approval` lists it (or `act`): off by
/// default. `apps panel … eval` has its own groups ([`EVAL_GROUPS`]).
pub fn apps_approval_group(cmd: &str, a: &Value) -> &'static str {
    if cmd.starts_with("apps.") {
        return if APPS_READ_VERBS.contains(&cmd) { "read" } else { "apps" };
    }
    match crate::apps::words(a).first().map(String::as_str) {
        Some("install" | "consent" | "restart" | "rollback" | "rm" | "panel") => "apps",
        _ => "read",
    }
}

/// `[ctl] require_approval = ["pointer", "send-keys", ...]`: first use asks the user.
async fn approve(i: &Arc<Inner>, group: &str, agent: &str) -> Result<(), String> {
    let need =
        i.st.lock()
            .unwrap()
            .app
            .active
            .config
            .ctl
            .require_approval
            .iter()
            .any(|g| g == group || (g == "act" && group != "read"));
    if !need || i.approvals.lock().unwrap().contains(group) {
        return Ok(());
    }
    let w =
        i.st.lock()
            .unwrap()
            .app
            .windows
            .first()
            .map(|w| w.id.0)
            .unwrap_or(1);
    let r = ui(
        i,
        CtlUiRequest::Approve {
            window: w,
            agent: agent.into(),
            what: group.into(),
        },
    )
    .await;
    match r {
        Ok(_) => {
            i.approvals.lock().unwrap().insert(group.to_string());
            Ok(())
        }
        Err(e) => Err(format!("{group} not approved by the user: {e}")),
    }
}

/// GH #8: the approval groups `apps panel … eval` needs, every one of them. Eval reads the page and
/// does anything a click, a key, typed text or the page's own bridge (`commands.run`) could, so it is
/// never weaker than any driving command: with `[ctl] require_approval = ["pointer"]` (or keys, type,
/// run, read, act) it asks exactly as `click` (…) would, and a refusal of any of them refuses it.
pub const EVAL_GROUPS: [&str; 5] = ["read", "pointer", "keys", "type", "run"];

/// The focused pane is a web pane and the pane area has the keyboard (no native field).
fn web_pane_focused(i: &Inner) -> bool {
    let s = i.st.lock().unwrap();
    matches!(s.app.focus, FocusArea::Pane) && s.app.text_field.is_none() && s.app.focused_pane().is_some_and(|p| p.is_web())
}

/// `apps panel <app>/<panel> eval <js…>` (words from the CLI) or `{"panel", "eval"}` (`ctl call`)
/// → (panel, js).
pub fn eval_args(a: &Value) -> Option<(String, String)> {
    if let Some(w) = a.get("words").and_then(Value::as_array) {
        let w: Vec<&str> = w.iter().filter_map(Value::as_str).collect();
        return match w.as_slice() {
            ["panel", p, "eval", js @ ..] => Some(((*p).to_owned(), js.join(" "))),
            _ => None,
        };
    }
    match (a.get("panel").and_then(Value::as_str), a.get("eval").and_then(Value::as_str)) {
        (Some(p), Some(js)) => Some((p.to_owned(), js.to_owned())),
        _ => None,
    }
}

/// GH #8: run `js` in an open panel's page → its JSON value. Logged to ctl.log like every input
/// command, then approved for every group in [`EVAL_GROUPS`] before anything reaches the page.
async fn panel_eval(i: &Arc<Inner>, a: &Value, agent: &str, pid: Option<i32>) -> Result<Value, String> {
    let (panel, js) = eval_args(a).ok_or("apps panel <app>/<panel> eval '<js>'")?;
    log_action(i, agent, pid, "apps.panel.eval", &json!({"panel": panel, "js": js}));
    for g in EVAL_GROUPS {
        approve(i, g, agent).await?;
    }
    let p = crate::webpanel::Panel::parse(&panel).ok_or_else(|| format!("panel `{panel}`: <app>/<panel>"))?;
    if js.trim().is_empty() {
        return Err("apps panel <app>/<panel> eval '<js>': no script".into());
    }
    if js.len() > crate::webpanel::MAX_EVAL_SOURCE {
        return Err(format!("script is {} bytes (max {})", js.len(), crate::webpanel::MAX_EVAL_SOURCE));
    }
    let ms = a
        .get("timeout_ms")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(crate::webpanel::EVAL_TIMEOUT_MS)
        .clamp(1, crate::webpanel::MAX_EVAL_TIMEOUT_MS);
    let epoch = i.drive_epoch.load(Ordering::SeqCst);
    let (id, rx) = crate::webpanel::eval_begin(&p);
    i.send(Out::AppPanelReply(crate::webpanel::eval_request(&p, &id, &js)));
    let r = match tokio::time::timeout(Duration::from_millis(ms), rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err("the eval was dropped".into()),
        Err(_) => {
            crate::webpanel::eval_cancel(&id);
            Err(format!("{panel}: no answer in {ms} ms (is the panel open in a window?)"))
        }
    };
    if i.drive_epoch.load(Ordering::SeqCst) != epoch {
        return Err("stopped by the user".into());
    }
    r.map_err(|e| format!("{panel}: {e}"))
}

/// Point for a pointer command: X Y or --el (center from core).
fn point(
    i: &Inner,
    a: &Value,
    w: u64,
    xk: &str,
    yk: &str,
    elk: &str,
) -> Result<(f64, f64, Option<String>), String> {
    if let Some(el) = s(a, elk) {
        let t = tree(i, w);
        let e = t.get(el).ok_or_else(|| format!("no element `{el}`"))?;
        let r = e
            .rect
            .ok_or_else(|| format!("element `{el}` has no frame yet"))?;
        // M3: a point that actually hits the element (its center can be under a sibling,
        // e.g. where two split handles cross); fully covered → the center, as before
        let (x, y) = element::press_point(&t, el).unwrap_or_else(|_| r.center());
        return Ok((x, y, Some(el.to_string())));
    }
    match (f(a, xk), f(a, yk)) {
        (Some(x), Some(y)) => Ok((x, y, None)),
        _ => Err(format!("need {xk} {yk} or --{elk}")),
    }
}

fn hit(i: &Inner, w: u64, x: f64, y: f64) -> Value {
    let t = tree(i, w);
    match element::hit_test(&t, x, y) {
        Some(e) => json!({"hit": e.id, "rect": e.rect, "role": e.role, "label": e.label}),
        None => json!({"hit": Value::Null, "rect": Value::Null}),
    }
}

fn mods_of(a: &Value) -> Vec<String> {
    match a.get("mods") {
        Some(Value::String(s)) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        Some(Value::Array(v)) => v
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => vec![],
    }
}

/// Handle one request (socket or in-process).
pub async fn handle(i: &Arc<Inner>, req: Value, pid: Option<i32>) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let cmd = req
        .get("cmd")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let a = req.get("args").cloned().unwrap_or(json!({}));
    let agent = req
        .get("agent")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| default_agent(i));
    if i.down.load(Ordering::SeqCst) {
        return err(&id, "core is shut down");
    }
    match run(i, &cmd, &a, &agent, pid).await {
        Ok(v) => ok(&id, v),
        Err(e) => err(&id, e),
    }
}

async fn run(
    i: &Arc<Inner>,
    cmd: &str,
    a: &Value,
    agent: &str,
    pid: Option<i32>,
) -> Result<Value, String> {
    let w = window_of(i, a);
    let input_cmds = [
        "keys",
        "type",
        "send-keys",
        "click",
        "hover",
        "move",
        "drag",
        "scroll",
        "run",
    ];
    if input_cmds.contains(&cmd) {
        log_action(i, agent, pid, cmd, a);
    }
    if !cmd.is_empty() && (COMMANDS.iter().any(|(c, _)| *c == cmd) || cmd == "message") {
        approve(i, approval_group(cmd), agent).await?;
    }
    // `apps` / `apps.*` (not panel eval, gated below): the `apps` group for what acts, logged to ctl.log
    if (cmd == "apps" && eval_args(a).is_none()) || cmd.starts_with("apps.") {
        let g = apps_approval_group(cmd, a);
        if g == "apps" {
            // a secret's value (and a network doc's full text) never goes to ctl.log
            let mut logged = a.clone();
            if let Some(o) = logged.as_object_mut() {
                for k in ["value", "text"] {
                    if o.contains_key(k) {
                        o.insert(k.into(), json!("<redacted>"));
                    }
                }
            }
            log_action(i, agent, pid, cmd, &logged);
        }
        approve(i, g, agent).await?;
    }
    match cmd {
        "help" => Ok(json!(COMMANDS
            .iter()
            .map(|(c, h)| json!({"cmd": c, "usage": h}))
            .collect::<Vec<_>>())),
        "state" => i.readstate(s(a, "path")),
        "agents" => Ok(crate::agents::ctl_agents(i, a)),
        // GH #8: `apps panel <app>/<panel> eval '<js>'` runs in the panel's page: gated like driving
        "apps" if eval_args(a).is_some() => panel_eval(i, a, agent, pid).await,
        // harness/apps/CONTRACTS.md §12: `apps [--json]`, `apps {"consent": "approve"|"cancel"}`
        "apps" => crate::apps::ctl_apps(i, a).await, // f34: async (install / consent / panel calls)
        c if c.starts_with("apps.") => crate::apps::ctl_verb(i, c, a).await, // f34: f30's `mmux apps|net|fleet` ctl verbs
        "paste-image" => paste_image(i, a).await,
        // docs/logging.md: `log-level {filter?}` (`mmux logs level …`): the app core's log filter
        "log-level" => match a.get("filter").and_then(Value::as_str).filter(|f| !f.trim().is_empty()) {
            None => Ok(json!({"filter": mmux_log::filter()})),
            Some(f) => mmux_log::set_filter(f).map(|previous| json!({"filter": f.trim(), "previous": previous})),
        },
        // docs/hooks.md: `hooks {op: list|log|run, name}` (`mmux hooks …`)
        "hooks" => crate::hooks::ctl(i, a).await,
        // test-only (fixture mode): approve a `[ctl] require_approval` group up front, so a
        // run whose approval sheet is off screen (VM journeys) can still be driven
        "approve" => {
            if i.fixture.lock().unwrap().is_none() {
                return Err(
                    "approve is test-only (fixture mode); the user approves in the app".into(),
                );
            }
            let g = s(a, "group")
                .ok_or("approve --group <pointer|keys|type|send-keys|run|shot|notify|act>")?;
            // R2 N8: a typo must not pass silently
            if !mmux_model::config::APPROVAL_GROUPS.contains(&g) {
                return Err(format!(
                    "unknown approval group `{g}` ({})",
                    mmux_model::config::APPROVAL_GROUPS.join("|")
                ));
            }
            let groups: Vec<&str> = if g == "act" {
                vec![
                    "pointer",
                    "keys",
                    "type",
                    "send-keys",
                    "run",
                    "shot",
                    "notify",
                ]
            } else {
                vec![g]
            };
            let mut ap = i.approvals.lock().unwrap();
            for g in &groups {
                ap.insert(g.to_string());
            }
            Ok(json!({"approved": groups}))
        }
        // test-only (fixture mode): apply a named fixture switch (ui-test A6 / X4 states)
        "fixture" => crate::fixture::switch(i, s(a, "switch").ok_or("fixture --switch <name>")?),
        "tree" => {
            let t = tree(i, w);
            if b(a, "visible") {
                Ok(serde_json::to_value(prune(&t)).unwrap_or_default())
            } else {
                Ok(serde_json::to_value(&t).unwrap_or_default())
            }
        }
        "find" => {
            let q = s(a, "query").ok_or("find <query>")?;
            let t = tree(i, w);
            Ok(json!(element::find(&t, q).into_iter().map(|e| json!({"id": e.id, "role": e.role, "label": e.label, "rect": e.rect, "state": e.state})).collect::<Vec<_>>()))
        }
        "panes" => {
            let st = i.st.lock().unwrap();
            let fp = st.app.focused_pane();
            let v: Vec<Value> = st
                .app
                .panes
                .iter()
                .map(|(p, info)| {
                    json!({
                        "ref": format!("{}/{}", st.app.host_name(p.host_id), p.pane_id),
                        "id": crate::core::pane_key(p),
                        "host": st.app.host_name(p.host_id),
                        "title": info.title, "cwd": info.cwd, "branch": info.branch, "program": info.program,
                        "session": info.session_name, "status": info.status, "exited": info.exited,
                        "focused": fp == Some(*p), "attached": i.panes.lock().unwrap().contains_key(p),
                    })
                })
                .collect();
            Ok(json!(v))
        }
        "read-pane" => {
            let r = s(a, "pane").ok_or("read-pane <ref>")?;
            let p = i.resolve_pane_err(r)?;
            let h = i.pane(&p).ok_or("pane not attached")?;
            let sb = a.get("scrollback").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let (text, cur, title) = {
                let t = h.term.lock().unwrap();
                (t.text(sb), t.term.cursor(), t.term.title())
            };
            let mut lines: Vec<&str> = text.split('\n').collect();
            if let Some(range) = s(a, "lines") {
                let (x, y) = range.split_once('-').unwrap_or((range, range));
                let x: usize = x.parse().map_err(|_| "bad --lines")?;
                let y: usize = y.parse().map_err(|_| "bad --lines")?;
                lines = lines
                    .into_iter()
                    .skip(x.saturating_sub(1))
                    .take(y.saturating_sub(x) + 1)
                    .collect();
            }
            let info =
                i.st.lock()
                    .unwrap()
                    .app
                    .panes
                    .get(&p)
                    .cloned()
                    .unwrap_or_default();
            Ok(json!({
                "pane": r, "text": lines.join("\n"), "cursor": {"x": cur.x, "y": cur.y, "visible": cur.visible},
                "title": title.unwrap_or(info.title), "cwd": info.cwd, "exited": info.exited, "exit_status": info.exit_code, "dead": info.dead,
            }))
        }
        "events" => {
            let topics: Option<Vec<String>> = a
                .get("topics")
                .and_then(|t| serde_json::from_value(t.clone()).ok());
            let r: Vec<Value> = i
                .recent
                .lock()
                .unwrap()
                .iter()
                .filter(|e| topic_ok(e, topics.as_deref()))
                .cloned()
                .collect();
            Ok(json!(r))
        }
        "run" => {
            let c = s(a, "command").ok_or("run \"<command>\"")?;
            // M5: a command that fails (parse error, no such pane, git error …) answers
            // ok:false with the error, not ok:true with a toast nobody reads
            let hw =
                i.st.lock()
                    .unwrap()
                    .app
                    .toasts
                    .iter()
                    .map(|t| t.id)
                    .max()
                    .unwrap_or(0);
            i.apply(Intent::Command {
                text: c.to_string(),
            });
            settle(i, Duration::from_secs(2)).await;
            let mut waited = 0;
            loop {
                let e =
                    i.st.lock()
                        .unwrap()
                        .app
                        .toasts
                        .iter()
                        .find(|t| t.id > hw && t.level == "error")
                        .map(|t| t.text.clone());
                if let Some(e) = e {
                    return Err(e);
                }
                if waited >= RUN_ERROR_WAIT_MS {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
                waited += 10;
            }
            Ok(json!({"state_after": after(i).await}))
        }
        "keys" => {
            let n = s(a, "keys").ok_or("keys <notation>")?;
            let chords = parse_ctl_keys(n).map_err(|e| e.to_string())?;
            if os_mode(i, a)? {
                let events: Vec<KeyInput> = chords
                    .iter()
                    .map(|c| KeyInput::from_model(&MKeyEvent::from_chord(*c), false))
                    .collect();
                ui(
                    i,
                    CtlUiRequest::Os {
                        window: w,
                        request: Box::new(CtlUiRequest::Keys { window: w, events }),
                    },
                )
                .await?;
                return Ok(json!({"hit": "keys", "os": true, "state_after": after(i).await}));
            }
            let mut results = Vec::new();
            // a focused native text field gets plain keys through Swift (NSEvents into the field)
            if i.st.lock().unwrap().app.text_field.is_some() {
                let events: Vec<KeyInput> = chords
                    .iter()
                    .map(|c| KeyInput::from_model(&MKeyEvent::from_chord(*c), true))
                    .collect();
                // Plain keys and the standard ⌘ text-editing chords (⌘A/C/V/X/Z, ⌘⌫, ⌘←/→) belong to the field;
                // ⌃ chords and other ⌘ chords stay app bindings (QA N19: ⌘A never reached plugin fields).
                if events.iter().all(field_key) {
                    ui(i, CtlUiRequest::Keys { window: w, events }).await?;
                    return Ok(json!({"hit": "text_field", "state_after": after(i).await}));
                }
            }
            let herdr = i.herdr.lock().unwrap().clone();
            for c in chords {
                let k = KeyInput::from_model(&MKeyEvent::from_chord(c), true);
                // h16: a chord a herdr layout binds goes the way a real key does (Swift → herdr canvas)
                if herdr.as_ref().is_some_and(|h| h.takes_chord(&c)) {
                    ui(i, CtlUiRequest::Keys { window: w, events: vec![k] }).await?;
                    results.push(json!({"key": c.notation(), "result": "herdr"}));
                    continue;
                }
                // GH #8: a focused web pane's keys go the way a real key does (Swift: the page's web view
                // asks core first, bindings win; what core passes through is a real keydown in the page).
                // Checked per chord: a binding (⌃S k) can move focus out of the web pane mid-sequence.
                if web_pane_focused(i) {
                    ui(i, CtlUiRequest::Keys { window: w, events: vec![k] }).await?;
                    results.push(json!({"key": c.notation(), "result": "web_pane"}));
                    continue;
                }
                let r = i_key(i, &k);
                results.push(json!({"key": c.notation(), "result": r}));
            }
            Ok(json!({"hit": "keys", "results": results, "state_after": after(i).await}))
        }
        "type" => {
            let t = s(a, "text").ok_or("type <text>")?.to_string();
            let target = type_target(i);
            if os_mode(i, a)? {
                let events: Vec<KeyInput> = t
                    .chars()
                    .map(|c| KeyInput {
                        keycode: 0xFFFF,
                        chars: c.to_string(),
                        text: Some(c.to_string()),
                        ..Default::default()
                    })
                    .collect();
                ui(
                    i,
                    CtlUiRequest::Os {
                        window: w,
                        request: Box::new(CtlUiRequest::Keys { window: w, events }),
                    },
                )
                .await?;
                return Ok(json!({"hit": target, "os": true, "state_after": after(i).await}));
            }
            let (focus, field) = {
                let s = i.st.lock().unwrap();
                (s.app.focus.clone(), s.app.text_field.is_some())
            };
            match focus {
                FocusArea::Pane | FocusArea::Inspector(_) | FocusArea::Plugin(_) if field => {
                    let events: Vec<KeyInput> = t
                        .chars()
                        .map(|c| KeyInput {
                            keycode: 0xFFFF,
                            chars: c.to_string(),
                            text: Some(c.to_string()),
                            synthetic: true,
                            ..Default::default()
                        })
                        .collect();
                    ui(i, CtlUiRequest::Keys { window: w, events }).await?;
                }
                FocusArea::Palette => {
                    let q = format!("{}{}", i.st.lock().unwrap().app.palette.query, t);
                    i.apply(Intent::PaletteQuery { query: q });
                }
                FocusArea::Picker => {
                    let q =
                        i.st.lock()
                            .unwrap()
                            .app
                            .picker
                            .as_ref()
                            .map(|p| p.query.clone())
                            .unwrap_or_default();
                    i.apply(Intent::PickerQuery {
                        query: format!("{q}{t}"),
                    });
                }
                // GH #8: a focused web pane: the text as key events into its page (as `keys`)
                FocusArea::Pane if web_pane_focused(i) => {
                    let events: Vec<KeyInput> = t
                        .chars()
                        .map(|c| KeyInput {
                            keycode: 0xFFFF,
                            chars: c.to_string(),
                            text: Some(c.to_string()),
                            synthetic: true,
                            ..Default::default()
                        })
                        .collect();
                    ui(i, CtlUiRequest::Keys { window: w, events }).await?;
                }
                FocusArea::Pane => {
                    let p = i.focused_pane().ok_or("no focused pane")?;
                    let h = i.pane(&p).ok_or("pane not attached")?;
                    let _ = h.ops.send(crate::core::PaneOp::Input(t.into_bytes()));
                }
                _ => {
                    let events: Vec<KeyInput> = t
                        .chars()
                        .map(|c| KeyInput {
                            keycode: 0xFFFF,
                            chars: c.to_string(),
                            text: Some(c.to_string()),
                            synthetic: true,
                            ..Default::default()
                        })
                        .collect();
                    ui(i, CtlUiRequest::Keys { window: w, events }).await?;
                }
            }
            Ok(json!({"hit": target, "state_after": after(i).await}))
        }
        "send-keys" => {
            let r = s(a, "pane").ok_or("send-keys <pane> <keys>")?;
            let n = s(a, "keys").ok_or("send-keys <pane> <keys>")?;
            let p = i.resolve_pane_err(r)?;
            // f62: the `send-keys --pane` command (same encoding: Effect::SendKeys → encode_keys)
            let (_, bytes) = i.encode_keys(&p, n)?;
            let c = mmux_model::command::Command::SendKeysTo { pane: crate::core::pane_key(&p), keys: n.to_string() };
            i.apply(Intent::Commands { commands: vec![c] });
            Ok(json!({"hit": format!("pane:{r}"), "bytes": bytes.len(), "state_after": after(i).await}))
        }
        "click" | "hover" | "move" | "drag" | "scroll" => pointer(i, cmd, a, w, agent).await,
        "shot" => shot(i, a, w).await,
        "wait" => {
            let e = s(a, "for").ok_or("wait --for <expr>")?;
            let t = a
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(10_000);
            let start = std::time::Instant::now();
            if i.wait_for(e, Duration::from_millis(t)).await? {
                Ok(json!({"ok": true, "elapsed_ms": start.elapsed().as_millis() as u64}))
            } else {
                Err(format!("timeout after {t} ms waiting for {e}"))
            }
        }
        "wait-message" => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            i.messages.lock().unwrap().push(tx);
            i.emit_event(json!({"type": "agent_waiting", "name": s(a, "name").unwrap_or(agent)}));
            let t = a.get("timeout_ms").and_then(|v| v.as_u64());
            let msg = match t {
                Some(t) => tokio::time::timeout(Duration::from_millis(t), rx)
                    .await
                    .map_err(|_| "timeout")?,
                None => rx.await,
            };
            msg.map_err(|_| "cancelled".to_string())
        }
        "say" => {
            // M4: `say` text expires (default 6 s, `--ttl_ms`); a newer say restarts it.
            // f62: the `say --ttl <ms> <text>` / `say --clear` commands (the model keeps the sequence)
            use mmux_model::command::Command as C;
            let c = match s(a, "text").map(str::to_string).filter(|x| !x.is_empty()) {
                Some(text) => C::SayTtl { text, ttl_ms: a.get("ttl_ms").and_then(|v| v.as_u64()).unwrap_or(SAY_TTL_MS) },
                None => C::Say(String::new()),
            };
            i.apply(Intent::Commands { commands: vec![c] });
            Ok(json!({"state_after": after(i).await}))
        }
        "notify" => {
            let t = s(a, "text").ok_or("notify --text T")?;
            // f62: `notify --system <text>`
            i.apply(Intent::Commands { commands: vec![mmux_model::command::Command::NotifySystem(t.into())] });
            Ok(json!({}))
        }
        "message" => {
            // what the app sends on ⌃S a after the user typed a message (also usable by tests)
            // f62: `talk <text>` (no text = `talk`)
            use mmux_model::command::Command as C;
            let c = match s(a, "text").map(str::to_string) {
                Some(t) => C::TalkText(t),
                None => C::Talk,
            };
            i.apply(Intent::Commands { commands: vec![c] });
            Ok(json!({}))
        }
        "commands" => {
            // f62: the command registry (builtin + runtime), `--source builtin|app:<n>|plugin:<id>|user`
            let src = match s(a, "source") {
                Some(x) => Some(x.parse::<mmux_model::registry::Source>()?),
                None => None,
            };
            let list = i.st.lock().unwrap().app.commands.list(src.as_ref());
            Ok(serde_json::to_value(list).unwrap_or_default())
        }
        "" => Err("missing cmd".into()),
        other => Err(format!("unknown command `{other}` (try help)")),
    }
}

fn i_key(i: &Arc<Inner>, k: &KeyInput) -> KeyOutcome {
    // same path as Core::key_event (real keys)
    i.key_event(k)
}

fn prune(e: &Element) -> Element {
    let mut c = e.clone();
    c.children = e
        .children
        .iter()
        .filter(|k| k.rect.is_some_and(|r| r.w > 0.0 && r.h > 0.0))
        .map(prune)
        .collect();
    c
}

/// Z10: `--os` asks for real system-wide CGEvents; allowed only with `[ctl] os_input = true`.
fn os_mode(i: &Inner, a: &Value) -> Result<bool, String> {
    if !b(a, "os") {
        return Ok(false);
    }
    if !i.st.lock().unwrap().app.active.config.ctl.os_input {
        return Err("--os is off: set `[ctl] os_input = true` in config.toml (and grant mmux the Accessibility permission)".into());
    }
    Ok(true)
}

/// M5: how long `run` waits for an async error (spawn, git) after the command.
pub const RUN_ERROR_WAIT_MS: u64 = 150;

/// M4: how long the ghost pointer / "is driving" stay after an agent's command.
pub const DRIVE_LINGER_MS: u64 = 1_200;
/// M4: default lifetime of `say` text.
pub const SAY_TTL_MS: u64 = 6_000;

/// M4: clear the driving overlay `DRIVE_LINGER_MS` after this command, unless another
/// pointer command started meanwhile.
fn idle_later(i: &Arc<Inner>, agent: &str) {
    let n = i.drive_seq.load(Ordering::SeqCst);
    let wk = Arc::downgrade(i);
    let agent = agent.to_string();
    i.spawn(async move {
        tokio::time::sleep(Duration::from_millis(DRIVE_LINGER_MS)).await;
        if let Some(i) = wk.upgrade() {
            if i.drive_seq.load(Ordering::SeqCst) == n {
                i.apply(Intent::AgentIdle { agent });
            }
        }
    });
}

async fn pointer(
    i: &Arc<Inner>,
    cmd: &str,
    a: &Value,
    w: u64,
    agent: &str,
) -> Result<Value, String> {
    i.drive_seq.fetch_add(1, Ordering::SeqCst);
    let r = pointer_inner(i, cmd, a, w, agent).await;
    idle_later(i, agent);
    r
}

async fn pointer_inner(
    i: &Arc<Inner>,
    cmd: &str,
    a: &Value,
    w: u64,
    agent: &str,
) -> Result<Value, String> {
    let epoch = i.drive_epoch.load(Ordering::SeqCst);
    let (x, y, el) = point(i, a, w, "x", "y", "el")?;
    let before = hit(i, w, x, y);
    // ghost pointer + "agent is driving"
    i.apply(Intent::AgentDriving {
        agent: agent.to_string(),
        pointer: Some((x, y)),
        click: cmd == "click",
    });
    // M4: only an action claims what it does ("opening …"); hover / move / scroll don't
    let doing = if matches!(cmd, "click" | "drag") {
        el.as_deref()
            .and_then(|e| i.st.lock().unwrap().app.describe_element(e))
    } else {
        None
    };
    i.apply(Intent::AgentDoing { text: doing });
    let req = match cmd {
        "click" => CtlUiRequest::Click {
            window: w,
            x,
            y,
            button: if b(a, "right") {
                Button::Right
            } else {
                Button::Left
            },
            count: if b(a, "double") { 2 } else { 1 },
            mods: mods_of(a),
        },
        "hover" | "move" => CtlUiRequest::Move { window: w, x, y },
        "drag" => {
            let (tx, ty, _) = point(i, a, w, "to_x", "to_y", "to_el")?;
            CtlUiRequest::Drag {
                window: w,
                x,
                y,
                to_x: tx,
                to_y: ty,
                mods: mods_of(a),
            }
        }
        _ => CtlUiRequest::Scroll {
            window: w,
            x,
            y,
            dx: f(a, "dx").unwrap_or(0.0),
            dy: f(a, "dy").unwrap_or(0.0),
        },
    };
    let to = if let CtlUiRequest::Drag { to_x, to_y, .. } = &req {
        Some((*to_x, *to_y))
    } else {
        None
    };
    let os = os_mode(i, a)?;
    ui(
        i,
        if os {
            CtlUiRequest::Os {
                window: w,
                request: Box::new(req),
            }
        } else {
            req
        },
    )
    .await?;
    if i.drive_epoch.load(Ordering::SeqCst) != epoch {
        return Err("stopped by the user".into());
    }
    if let Some((tx, ty)) = to {
        i.apply(Intent::AgentDriving {
            agent: agent.to_string(),
            pointer: Some((tx, ty)),
            click: false,
        });
    }
    let mut r = before;
    if let Value::Object(o) = &mut r {
        if let Some(el) = el {
            o.insert("target".into(), json!(el));
        }
        o.insert("point".into(), json!([x, y]));
        if os {
            o.insert("os".into(), json!(true));
        }
    }
    let sa = after(i).await;
    if let Value::Object(o) = &mut r {
        o.insert("state_after".into(), sa);
    }
    Ok(r)
}

async fn shot(i: &Arc<Inner>, a: &Value, w: u64) -> Result<Value, String> {
    let out = s(a, "out").ok_or("shot <out.png>")?.to_string();
    let scale = f(a, "scale").unwrap_or(2.0);
    let t = tree(i, w);
    let crop: Option<RectF> = if let Some(el) = s(a, "el") {
        Some(
            t.get(el)
                .and_then(|e| e.rect)
                .ok_or_else(|| format!("no frame for `{el}`"))?,
        )
    } else if let Some(p) = s(a, "pane") {
        // Web leaves have frames but no terminal in the live pane registry.
        if let Some(rect) = t.get(&format!("pane:{p}")).and_then(|e| e.rect) {
            Some(rect)
        } else {
            let pr = i.resolve_pane(p).ok_or_else(|| format!("no pane `{p}`"))?;
            let vm = i.st.lock().unwrap().app.view();
            Some(
                vm.windows
                    .iter()
                    .flat_map(|w| w.panes.iter())
                    .find(|x| x.pane == pr)
                    .map(|x| x.rect)
                    .ok_or("pane not visible")?,
            )
        }
    } else {
        None
    };
    let mut map = serde_json::Map::new();
    let mut marks = Vec::new();
    if b(a, "marks") {
        for (n, id) in element::marks(&t) {
            if let Some(e) = t.get(&id) {
                if let Some(r) = e.rect {
                    if crop.map(|c| intersects(c, r)).unwrap_or(true) {
                        marks.push(Mark {
                            label: n.to_string(),
                            id: id.clone(),
                            rect: r,
                        });
                        map.insert(n.to_string(), json!(id));
                    }
                }
            }
        }
    }
    let r = ui(
        i,
        CtlUiRequest::Shot {
            window: w,
            out: out.clone(),
            scale,
            crop,
            marks,
        },
    )
    .await?;
    Ok(json!({"path": r.path.unwrap_or(out), "w": r.w, "h": r.h, "marks": map}))
}

fn intersects(a: RectF, b: RectF) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// Keys a focused native text field should receive instead of the keymap: anything without ⌃/⌘, plus the
/// standard macOS ⌘ editing chords. Keycodes: 51 ⌫, 117 ⌦, 123 ←, 124 →, 125 ↓, 126 ↑.
fn field_key(k: &KeyInput) -> bool {
    if k.mods & 1 != 0 {
        return false; // ⌃ chords are app/keymap bindings
    }
    if k.mods & 8 == 0 {
        return true;
    }
    matches!(k.chars.to_lowercase().as_str(), "a" | "c" | "v" | "x" | "z")
        || matches!(k.keycode, 51 | 117 | 123 | 124 | 125 | 126)
}

/// `paste-image --file F… [--pane K] [--no-input] [--wait false]` (CONTRACTS §11): paste files into a
/// pane on its machine → `{host, paths, sha256s, bytes}`. `file` is one path or a list (`files` too);
/// `wait: false` returns `{started: true}` at once (ui-test shoots the progress toast).
async fn paste_image(i: &Arc<Inner>, a: &Value) -> Result<Value, String> {
    let truthy = |v: &Value| v.as_bool().unwrap_or_else(|| matches!(v.as_str(), Some("1" | "true" | "yes")));
    let mut files = vec![];
    for k in ["file", "files"] {
        match a.get(k) {
            Some(Value::String(p)) => files.push(p.clone()),
            Some(Value::Array(v)) => files.extend(v.iter().filter_map(|x| x.as_str().map(str::to_owned))),
            _ => {}
        }
    }
    if files.is_empty() {
        return Err("paste-image --file <path>… [--pane <ref>] [--no-input]".into());
    }
    let req = crate::paste::PasteReq {
        pane: s(a, "pane").map(str::to_owned),
        files: files.into_iter().map(|path| crate::paste::PasteFile { path, ..Default::default() }).collect(),
        input: !a.get("no_input").is_some_and(truthy),
    };
    if a.get("wait").is_some_and(|v| !truthy(v)) {
        let i2 = i.clone();
        i.rt.spawn(async move {
            let _ = crate::paste::paste_files(&i2, req).await;
        });
        return Ok(json!({"started": true}));
    }
    crate::paste::paste_files(i, req).await.map(|r| json!(r))
}

#[cfg(test)]
mod field_key_tests {
    use super::*;
    fn k(chars: &str, keycode: u16, mods: u8) -> KeyInput {
        KeyInput {
            chars: chars.into(),
            keycode,
            mods,
            ..Default::default()
        }
    }
    #[test]
    fn cmd_edit_chords_go_to_the_field_but_bindings_do_not() {
        assert!(field_key(&k("a", 0, 0)));
        assert!(field_key(&k("a", 0, 8)), "⌘A select-all");
        assert!(field_key(&k("v", 9, 8)), "⌘V paste");
        assert!(field_key(&k("", 51, 8)), "⌘⌫");
        assert!(field_key(&k("", 123, 8)), "⌘←");
        assert!(!field_key(&k("k", 40, 8)), "⌘K opens the palette");
        assert!(!field_key(&k("s", 1, 1)), "⌃S is the prefix");
    }
}

