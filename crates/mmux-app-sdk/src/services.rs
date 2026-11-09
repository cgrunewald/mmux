//! Host services behind grants (CONTRACTS §7.2): panes (`pane.spawn`,
//! `pane.write`, `pane.read`), agents (`agents.read`), secrets
//! (`secrets:<name>`), and exposes (f25, a bus request to the hub).
//! Without the grant a call fails `PermissionDenied` reason `grant_missing`.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app::{sleep_unless, App, ReqOpts, Target, BACKOFF_MAX, BACKOFF_MIN, CALL_TIMEOUT},
    error::{AppError, ErrorCode},
};

/// The daemon's longest `agents.wait` (1 h); longer waits are chained.
const MAX_WAIT: Duration = Duration::from_secs(3600);

/// `pane.spawn` options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpawnOpts {
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    /// A session id; `None` = the app's own session (`app:<app>`).
    pub session: Option<String>,
}

impl SpawnOpts {
    pub fn cwd(cwd: impl Into<String>) -> Self { Self { cwd: Some(cwd.into()), ..Self::default() } }
}

/// A spawned pane.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    /// Pane id (ULID).
    pub pane: String,
    /// `t<n>`.
    pub address: String,
    pub session: String,
}

/// An exposed service port opened for this machine (f25).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Exposed {
    /// Connect to `127.0.0.1:<port>` on this machine.
    pub port: u16,
    /// The node serving it.
    pub node: String,
}

impl App {
    /// Spawn a detached pane running `argv` (grant `pane.spawn`); its env has `MMUX_APP`.
    pub fn panes_spawn<S: AsRef<str>>(&self, argv: &[S], opts: SpawnOpts) -> Result<Pane, AppError> {
        let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
        let mut p = json!({"argv": argv});
        if let Some(c) = opts.cwd {
            p["cwd"] = json!(c);
        }
        if !opts.env.is_empty() {
            p["env"] = json!(opts.env);
        }
        if let Some(s) = opts.session {
            p["session"] = json!(s);
        }
        serde_json::from_value(self.inner.call("pane.spawn", p, CALL_TIMEOUT)?).map_err(|e| AppError::bad_reply("pane.spawn", e))
    }

    /// Type `text` into a pane (grant `pane.write`).
    pub fn pane_write(&self, pane: &str, text: &str) -> Result<(), AppError> { self.inner.call("pane.write", json!({"pane": pane, "text": text}), CALL_TIMEOUT).map(|_| ()) }

    /// The pane's screen: `{pane, text, seq, cols, rows, truncated}` (grant `pane.read`).
    pub fn pane_read(&self, pane: &str) -> Result<Value, AppError> { self.inner.call("pane.read", json!({"pane": pane}), CALL_TIMEOUT) }

    /// Agents on this machine (or in `pane`): `[AgentInfo]` (grant `agents.read`).
    pub fn agents_list(&self, pane: Option<&str>) -> Result<Vec<Value>, AppError> {
        let v = self.inner.call("agents.list", json!({"pane": pane}), CALL_TIMEOUT)?;
        Ok(v.get("agents").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    /// Wait until the pane's agent is in one of `states` (`working`, `blocked`,
    /// `idle`, `done`). `timeout: None` = no limit. A daemon restart is ridden
    /// out (retried). → the agent (`AgentInfo`).
    pub fn agents_wait(&self, pane: &str, states: &[&str], timeout: Option<Duration>) -> Result<Value, AppError> {
        let end = timeout.map(|t| Instant::now() + t);
        let mut backoff = BACKOFF_MIN;
        loop {
            let left = end.map_or(MAX_WAIT, |e| e.saturating_duration_since(Instant::now())).min(MAX_WAIT);
            if left.is_zero() {
                return Err(AppError::new(ErrorCode::Timeout, format!("pane {pane}: no agent in {states:?}")));
            }
            let p = json!({"pane": pane, "states": states, "timeout_ms": left.as_millis() as u64});
            match self.inner.call("agents.wait", p, left + Duration::from_secs(5)) {
                Ok(v) => return Ok(v.get("agent").cloned().unwrap_or(Value::Null)),
                // the daemon's 1 h cap ran out but ours did not: wait again
                Err(e) if e.code == ErrorCode::Timeout && end.is_none_or(|e| Instant::now() < e) => backoff = BACKOFF_MIN,
                Err(e) if e.code == ErrorCode::RelayDown && !self.inner.is_stopped() => {
                    if !sleep_unless(backoff, || self.should_stop()) {
                        return Err(e);
                    }
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// `app.agents.waitDone(pane)`: wait for state `done`.
    pub fn agents_wait_done(&self, pane: &str, timeout: Option<Duration>) -> Result<Value, AppError> { self.agents_wait(pane, &["done"], timeout) }

    /// A secret's value (grant `secrets:<name>`); never logged or cached by the SDK.
    pub fn secrets_get(&self, name: &str) -> Result<String, AppError> {
        let v = self.inner.call("secret.get", json!({"name": name}), CALL_TIMEOUT)?;
        v.get("value").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| AppError::new(ErrorCode::Internal, "secret.get: reply without a value"))
    }

    /// Open the app's exposed port `name` here (`mmux.expose.open`, answered
    /// by the hub). → connect to `127.0.0.1:<port>`.
    pub fn exposes_open(&self, name: &str) -> Result<Exposed, AppError> {
        let v = self.request(&Target::Mac, "mmux.expose.open", json!({"name": name}), ReqOpts::default())?;
        serde_json::from_value(v).map_err(|e| AppError::bad_reply("mmux.expose.open", e))
    }
}
