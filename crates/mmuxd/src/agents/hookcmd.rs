//! `mmuxd agent-hook` (harness/apps/CONTRACTS.md §17.3, §17.4; bead f50): the command a
//! harness's injected hook runs, and the daemon side that turns it into session events
//! with source `hook`.
//!
//! ```text
//!  claude hook (stdin JSON) ─┐                       hook process: payload ─► HookNote
//!  codex notify (argv JSON) ─┴─► mmuxd agent-hook     (names, ids and lengths only: the
//!        --harness H --session S --event E               prompt / tool / message text never
//!                                                        leaves this process)
//!     └─ control socket (--socket, else $MMUXD_SOCKET) `agents.hook` HookNote
//!           └─ daemon: record of S (its pane must be $MMUX_PANE) ─► kinds(note)
//!                 ─► Daemon::agent_session_event(pane, hook, kind)  (hook outranks every source)
//! ```
//!
//! The hook never gets in the agent's way: it prints nothing (Claude adds a
//! SessionStart / UserPromptSubmit hook's stdout to the context), always exits 0 (exit 2
//! would block a tool), gives up on the daemon after [`DAEMON_WAIT`], and never reads
//! stdin for Codex (its notify may share the TUI's terminal).

use std::{io::Read, sync::Arc, time::Duration};

use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    agent_session::{AgentSession, AgentSessionId, EventKind, EventSource, ToolPhase},
    agents::{AgentState, MAX_DETAIL},
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
    methods::Call,
    value::Value,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use super::sessions::{self, Caller};
use crate::{daemon::Daemon, server::ConnCtx};

/// The control-socket method (the local user's socket only; not an app-socket method).
pub const METHOD: &str = "agents.hook";

/// How long a hook waits for the daemon before giving up (silently). GH #25: 5 s lost the
/// SessionStart report on a saturated machine (CI under load: no idle, the start prompt waited out
/// its 30 s) although Claude would have waited [`super::harness::claude::HOOK_TIMEOUT_S`]; now just
/// under that, so a slow daemon is waited for and Claude never kills the hook.
pub const DAEMON_WAIT: Duration = Duration::from_secs(super::harness::claude::HOOK_TIMEOUT_S - 2);

/// Most stdin a Claude hook reads (tool results can be large; only lengths are kept).
const MAX_STDIN: u64 = 16 << 20;

/// What one hook invocation tells the daemon. Names, ids and lengths; never payload text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookNote {
    pub session: AgentSessionId,
    /// `$MMUX_PANE` of the hook (the pane the harness runs in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    pub harness: String,
    /// The harness's event name (`PreToolUse`, …; Codex notify: the payload `type`).
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Permission request id (tool_use_id, else made up by the hook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// ≤ MAX_DETAIL: the permission's short description, SessionStart's source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Length of the prompt / assistant message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// Claude Notification's `notification_type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<String>,
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn text_len(v: Option<&Json>) -> Option<u64> {
    match v? {
        Json::String(s) => Some(s.len() as u64),
        Json::Null => None,
        other => Some(other.to_string().len() as u64),
    }
}

fn s<'a>(p: &'a Json, k: &str) -> Option<&'a str> { p.get(k).and_then(Json::as_str).filter(|v| !v.is_empty()) }

/// A name-like field (tool names, ids): ≤ 128 bytes.
fn name(p: &Json, k: &str) -> Option<String> { s(p, k).map(|v| clip(v, 128)) }

/// The hook process's summary of one payload (docs: code.claude.com/docs/en/hooks;
/// developers.openai.com/codex/config-advanced `notify`).
pub fn summarize(harness: &str, event: &str, session: &AgentSessionId, payload: &Json, now_ms: u64) -> HookNote {
    let mut n = HookNote { session: session.clone(), harness: harness.to_owned(), event: event.to_owned(), ..Default::default() };
    match harness {
        "codex" => {
            if let Some(t) = s(payload, "type") {
                n.event = clip(t, 64);
            }
            n.harness_session = name(payload, "thread-id");
            n.id = name(payload, "turn-id");
            n.len = text_len(payload.get("last-assistant-message"));
        }
        _ => {
            n.harness_session = name(payload, "session_id");
            match event {
                "SessionStart" | "SessionEnd" => n.detail = s(payload, "source").or_else(|| s(payload, "reason")).map(|v| clip(v, 64)),
                "UserPromptSubmit" => n.len = text_len(payload.get("prompt")),
                "PreToolUse" => {
                    n.tool = name(payload, "tool_name");
                    n.id = name(payload, "tool_use_id");
                }
                "PermissionRequest" => {
                    n.tool = name(payload, "tool_name");
                    n.id = name(payload, "tool_use_id").or_else(|| Some(format!("perm-{now_ms}")));
                    n.detail = payload.get("tool_input").and_then(|i| s(i, "description")).map(|d| clip(d, MAX_DETAIL));
                }
                "PostToolUse" => {
                    n.tool = name(payload, "tool_name");
                    n.id = name(payload, "tool_use_id");
                    n.ms = payload.get("duration_ms").and_then(Json::as_u64);
                    let r = payload.get("tool_response");
                    let failed = matches!(r, Some(Json::String(_))) || r.and_then(|r| r.get("is_error")).and_then(Json::as_bool) == Some(true) || r.and_then(|r| r.get("success")).and_then(Json::as_bool) == Some(false);
                    n.ok = r.map(|_| !failed);
                }
                "Notification" => n.notification = s(payload, "notification_type").map(|v| clip(v, 64)),
                "Stop" | "SubagentStop" => n.len = text_len(payload.get("last_assistant_message")),
                _ => {}
            }
        }
    }
    n
}

fn state(st: AgentState, detail: Option<String>) -> EventKind { EventKind::State { state: st, detail } }

/// The events of `note` for a session whose current harness session is `current`.
pub fn kinds(note: &HookNote, current: Option<&str>) -> Vec<EventKind> {
    let mut v = Vec::new();
    if let Some(hs) = note.harness_session.as_deref().filter(|h| Some(*h) != current) {
        v.push(EventKind::Started { harness_session: Some(hs.to_owned()) });
    }
    let tool = || note.tool.clone().unwrap_or_default();
    match (note.harness.as_str(), note.event.as_str()) {
        ("codex", "agent-turn-complete") => {
            v.push(EventKind::Message { role: "assistant".into(), len: note.len.unwrap_or(0) });
            v.push(state(AgentState::Done, Some("turn complete".into())));
        }
        ("codex", _) => {}
        (_, "SessionStart") => v.push(state(AgentState::Idle, None)),
        (_, "UserPromptSubmit") => {
            v.push(EventKind::Prompt { text_len: note.len.unwrap_or(0), delivery: None });
            v.push(state(AgentState::Working, None));
        }
        (_, "PreToolUse") => {
            v.push(EventKind::Tool { name: tool(), phase: ToolPhase::Pre, ok: None, ms: None });
            v.push(state(AgentState::Working, None));
        }
        (_, "PermissionRequest") => {
            v.push(EventKind::Permission { id: note.id.clone().unwrap_or_default(), tool: tool(), detail: note.detail.clone().unwrap_or_default() });
            v.push(state(AgentState::Blocked, Some(clip(&format!("permission: {}", tool()), MAX_DETAIL))));
        }
        (_, "PostToolUse") => {
            v.push(EventKind::Tool { name: tool(), phase: ToolPhase::Post, ok: note.ok, ms: note.ms });
            v.push(state(AgentState::Working, None));
        }
        (_, "Notification") => match note.notification.as_deref() {
            Some("permission_prompt") => v.push(state(AgentState::Blocked, Some("permission".into()))),
            Some("idle_prompt") => v.push(state(AgentState::Idle, None)),
            _ => {}
        },
        (_, "Stop") => {
            v.push(EventKind::Message { role: "assistant".into(), len: note.len.unwrap_or(0) });
            v.push(state(AgentState::Done, Some("turn complete".into())));
        }
        (_, "SubagentStop") => v.push(EventKind::Message { role: "subagent".into(), len: note.len.unwrap_or(0) }),
        _ => {} // SessionEnd: the pane's exit says the rest
    }
    v
}

// ------------------------------------------------------------------ the hook process

/// `mmuxd agent-hook --harness H --session S --event E [--socket D] [payload…]`: always 0, prints nothing.
pub fn cli(harness: &str, session: &str, event: &str, sock: std::path::PathBuf, args: &[String]) -> i32 {
    let Ok(session) = session.parse::<AgentSessionId>() else { return 0 };
    let payload: Json = match harness {
        // notify appends the JSON as the last argument; stdin may be the TUI's terminal
        "codex" => args.last().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Json::Null),
        _ => {
            if unsafe { libc::isatty(0) } == 1 {
                Json::Null
            } else {
                let mut buf = Vec::new();
                let _ = std::io::stdin().lock().take(MAX_STDIN).read_to_end(&mut buf);
                serde_json::from_slice(&buf).unwrap_or(Json::Null)
            }
        }
    };
    let mut note = summarize(harness, event, &session, &payload, crate::now_ms());
    drop(payload);
    note.pane = std::env::var("MMUX_PANE").ok().filter(|p| !p.is_empty());
    let Ok(params) = serde_json::to_value(&note) else { return 0 };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return 0 };
    let _ = rt.block_on(async {
        tokio::time::timeout(DAEMON_WAIT, async {
            let mut c = crate::testclient::TestClient::connect(&sock).await.ok()?;
            c.hello().await.ok()?;
            c.call_raw(METHOD, json_to_mp(&params)).await.ok()
        })
        .await
    });
    0
}

// ------------------------------------------------------------------ the daemon side

/// `agents.hook` on the control socket (`None` = another method).
pub async fn control_call(d: &Arc<Daemon>, conn: &Arc<ConnCtx>, c: &Call) -> Option<Result<Value, RpcError>> {
    let Call::Unknown { method, params } = c else { return None };
    if method != METHOD {
        return None;
    }
    if conn.internal {
        return Some(Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{METHOD}: harness hooks only (control socket)"))));
    }
    let r = apply(d, mp_to_json(params)).await;
    if let Err(e) = &r {
        tracing::debug!(conn = conn.id, err = %e, "agents.hook: not applied");
    }
    Some(r.map(|v| json_to_mp(&v)))
}

/// Apply one hook note → `{applied: n}` (events emitted).
pub async fn apply(d: &Arc<Daemon>, p: Json) -> Result<Json, RpcError> {
    let note: HookNote = serde_json::from_value(p).map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("{METHOD}: {e}")))?;
    let rec: AgentSession = serde_json::from_value(sessions::call(d, &Caller::User, "agents.sessions.get", json!({"session": note.session})).await?).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    if let Some(pane) = &note.pane {
        if *pane != rec.pane.to_string() {
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{METHOD}: agent session {} does not run in pane {pane}", rec.id)));
        }
    }
    if rec.exited.is_some() {
        return Ok(json!({"applied": 0}));
    }
    let ks = kinds(&note, rec.harness_session.as_deref());
    tracing::debug!(session = %rec.id, harness = %note.harness, event = %note.event, n = ks.len(), "agent hook");
    let mut n = 0;
    for k in ks {
        n += usize::from(d.agent_session_event(rec.pane, EventSource::Hook, k).is_some());
    }
    Ok(json!({"applied": n}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_names(v: &[EventKind]) -> Vec<String> {
        v.iter()
            .map(|k| {
                let j = serde_json::to_value(k).unwrap();
                match j["kind"].as_str().unwrap() {
                    "state" => format!("state:{}", j["state"].as_str().unwrap()),
                    k => k.to_owned(),
                }
            })
            .collect()
    }

    #[test]
    fn claude_payloads_become_names_and_lengths() {
        let sid = AgentSessionId::new();
        let p = json!({"session_id": "6f1c", "hook_event_name": "UserPromptSubmit", "prompt": "the secret plan"});
        let n = summarize("claude", "UserPromptSubmit", &sid, &p, 1);
        assert_eq!((n.len, n.harness_session.as_deref()), (Some(15), Some("6f1c")));
        assert!(!serde_json::to_string(&n).unwrap().contains("secret"), "no prompt text leaves the hook");
        assert_eq!(kind_names(&kinds(&n, Some("6f1c"))), ["prompt", "state:working"]);
        assert_eq!(kind_names(&kinds(&n, None)), ["started", "prompt", "state:working"], "a new harness session id: started");

        let p = json!({"session_id": "6f1c", "tool_name": "Bash", "tool_input": {"command": "rm -rf secret", "description": "Remove build dir"}});
        let n = summarize("claude", "PermissionRequest", &sid, &p, 42);
        assert_eq!((n.tool.as_deref(), n.id.as_deref(), n.detail.as_deref()), (Some("Bash"), Some("perm-42"), Some("Remove build dir")));
        assert!(!serde_json::to_string(&n).unwrap().contains("rm -rf"));
        assert_eq!(kind_names(&kinds(&n, Some("6f1c"))), ["permission", "state:blocked"]);

        let p = json!({"session_id": "6f1c", "tool_name": "Bash", "tool_response": "boom", "tool_use_id": "toolu_1", "duration_ms": 12});
        let n = summarize("claude", "PostToolUse", &sid, &p, 1);
        assert_eq!((n.ok, n.ms), (Some(false), Some(12)));
        let n = summarize("claude", "PostToolUse", &sid, &json!({"tool_name": "Read", "tool_response": {"file": {}}}), 1);
        assert_eq!(n.ok, Some(true));

        let n = summarize("claude", "Notification", &sid, &json!({"notification_type": "permission_prompt", "message": "Claude needs your permission"}), 1);
        assert_eq!(kind_names(&kinds(&n, None)), ["state:blocked"]);
        let n = summarize("claude", "Stop", &sid, &json!({"last_assistant_message": "done!"}), 1);
        assert_eq!(kind_names(&kinds(&n, None)), ["message", "state:done"]);
        assert!(kinds(&summarize("claude", "SessionEnd", &sid, &json!({"reason": "other"}), 1), None).is_empty());
    }

    #[test]
    fn codex_notify() {
        let sid = AgentSessionId::new();
        let p = json!({"type": "agent-turn-complete", "thread-id": "b5f6", "turn-id": "t1", "cwd": "/w", "input-messages": ["fix it"], "last-assistant-message": "fixed"});
        let n = summarize("codex", "notify", &sid, &p, 1);
        assert_eq!((n.event.as_str(), n.harness_session.as_deref(), n.len), ("agent-turn-complete", Some("b5f6"), Some(5)));
        assert_eq!(kind_names(&kinds(&n, None)), ["started", "message", "state:done"]);
        assert_eq!(kind_names(&kinds(&n, Some("b5f6"))), ["message", "state:done"]);
        assert!(kinds(&summarize("codex", "notify", &sid, &json!({"type": "something-else"}), 1), Some("x")).is_empty());
    }
}
