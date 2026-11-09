//! App state wrappers (CONTRACTS §8.1, §8.2; daemon side f19
//! `crates/mmuxd/src/apps/state.rs`).
//!
//! | wrapper | from the hosting role (socket) | from another role (`*_at(role)`, bus request) |
//! | --- | --- | --- |
//! | `app.kv()` | `kv.<op>{scope: local}` | — (local is per machine) |
//! | `app.fleet_kv()` | `kv.<op>{scope: fleet}` (role with `kv = true`) | `mmux.kv.<op>` to `role:<app>/<role>` |
//! | `app.queue(q)` | `queue.<op>{queue: q}` (role with `queue = q`) | `mmux.queue.<q>.<op>` to `role:<app>/<role>` |
//!
//! A role that does not host the store gets `NotFound` reason `no_instance`
//! from the socket. Bus calls go through [`App::request`], so they retry with
//! one key. `kv.put` with a stale `if_rev` → `InvalidParams` reason
//! `conflict` (the message names the current rev; `data.have` does not
//! survive the socket mapping). `watch` is socket-only.

use std::{sync::Arc, time::Duration};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app::{lock, App, ReqOpts, Target, CALL_TIMEOUT},
    error::{AppError, ErrorCode},
};

/// One KV entry.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KvEntry {
    pub key: String,
    pub value: Value,
    /// Per key, starts at 1.
    pub rev: u64,
    pub updated_ms: u64,
}

impl KvEntry {
    pub fn value_as<T: DeserializeOwned>(&self) -> Result<T, AppError> { serde_json::from_value(self.value.clone()).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("{}: {e}", self.key))) }
}

/// A `kv.changed` notification.
#[derive(Debug, Clone, PartialEq)]
pub enum KvEvent {
    /// `value: None` = deleted.
    Changed { key: String, rev: u64, value: Option<Value> },
    /// The watcher fell behind by `missed` changes under `prefix`: re-read.
    Lagged { prefix: String, missed: u64 },
}

impl KvEvent {
    pub(crate) fn from_json(p: &Value) -> KvEvent {
        if let Some(n) = p.get("lagged").and_then(Value::as_u64) {
            return KvEvent::Lagged { prefix: p.get("prefix").and_then(Value::as_str).unwrap_or_default().to_owned(), missed: n };
        }
        KvEvent::Changed {
            key: p.get("key").and_then(Value::as_str).unwrap_or_default().to_owned(),
            rev: p.get("rev").and_then(Value::as_u64).unwrap_or(0),
            value: p.get("value").filter(|v| !v.is_null()).cloned(),
        }
    }

    pub(crate) fn matches(&self, prefix: &str) -> bool {
        match self {
            KvEvent::Changed { key, .. } => key.starts_with(prefix),
            KvEvent::Lagged { prefix: p, .. } => p == prefix,
        }
    }
}

pub(crate) struct Watch {
    pub(crate) fleet: bool,
    pub(crate) prefix: String,
    pub(crate) cb: Arc<dyn Fn(KvEvent) + Send + Sync>,
}

/// A KV scope: [`App::kv`] (local), [`App::fleet_kv`], [`App::fleet_kv_at`].
#[derive(Debug, Clone)]
pub struct Kv {
    app: App,
    fleet: bool,
    /// Over the bus to this role (fleet scope only).
    via: Option<String>,
}

impl Kv {
    pub fn is_fleet(&self) -> bool { self.fleet }

    fn call(&self, op: &str, mut params: Value) -> Result<Value, AppError> {
        match &self.via {
            None => {
                params["scope"] = json!(if self.fleet { "fleet" } else { "local" });
                self.app.inner.call(&format!("kv.{op}"), params, CALL_TIMEOUT)
            }
            Some(role) => self.app.request(&Target::role(role.clone()), &format!("mmux.kv.{op}"), params, ReqOpts::default()),
        }
    }

    /// → the entry, or `None`.
    pub fn get(&self, key: &str) -> Result<Option<KvEntry>, AppError> {
        let v = self.call("get", json!({"key": key}))?;
        if v.is_null() {
            return Ok(None);
        }
        serde_json::from_value(v).map(Some).map_err(|e| AppError::bad_reply("kv.get", e))
    }

    /// The value as `T`, or `None`.
    pub fn get_as<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, AppError> { self.get(key)?.map(|e| e.value_as()).transpose() }

    /// Put; with `if_rev` only when the current rev matches (else `conflict`;
    /// `Some(0)` = only if absent). → the new rev.
    pub fn put(&self, key: &str, value: impl Serialize, if_rev: Option<u64>) -> Result<u64, AppError> {
        let value = serde_json::to_value(value).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("{key}: {e}")))?;
        let mut p = json!({"key": key, "value": value});
        if let Some(r) = if_rev {
            p["if_rev"] = json!(r);
        }
        let v = self.call("put", p)?;
        v.get("rev").and_then(Value::as_u64).ok_or_else(|| AppError::bad_reply("kv.put", &v))
    }

    /// → whether something was deleted.
    pub fn del(&self, key: &str, if_rev: Option<u64>) -> Result<bool, AppError> {
        let mut p = json!({"key": key});
        if let Some(r) = if_rev {
            p["if_rev"] = json!(r);
        }
        Ok(self.call("del", p)?.get("deleted").and_then(Value::as_bool).unwrap_or(false))
    }

    /// Entries under `prefix`, after key `after`, at most `limit` (≤ 500 / the reply size).
    pub fn list(&self, prefix: &str, after: Option<&str>, limit: Option<usize>) -> Result<Vec<KvEntry>, AppError> {
        let mut p = json!({"prefix": prefix});
        if let Some(a) = after {
            p["after"] = json!(a);
        }
        if let Some(l) = limit {
            p["limit"] = json!(l);
        }
        serde_json::from_value(self.call("list", p)?).map_err(|e| AppError::bad_reply("kv.list", e))
    }

    /// Call `cb` for every change under `prefix` (socket scopes only; kept
    /// across reconnects). The callback runs on the notification thread, in
    /// order: keep it short.
    pub fn watch<F>(&self, prefix: &str, cb: F) -> Result<(), AppError>
    where
        F: Fn(KvEvent) + Send + Sync + 'static,
    {
        if self.via.is_some() {
            return Err(AppError::new(ErrorCode::InvalidParams, "watch is local to the hosting role's socket (no remote watch in v1)"));
        }
        let inner = &self.app.inner;
        lock(&inner.watches).push(Watch { fleet: self.fleet, prefix: prefix.to_owned(), cb: Arc::new(cb) });
        let scope = if self.fleet { "fleet" } else { "local" };
        match inner.call("kv.watch", json!({"prefix": prefix, "scope": scope}), CALL_TIMEOUT) {
            Ok(_) => Ok(()),
            Err(e) if e.code == ErrorCode::RelayDown && !inner.is_stopped() => Ok(()), // re-sent on reconnect
            Err(e) => {
                let mut ws = lock(&inner.watches);
                if let Some(i) = ws.iter().rposition(|w| w.fleet == self.fleet && w.prefix == prefix) {
                    ws.remove(i);
                }
                Err(e)
            }
        }
    }
}

/// A claimed item.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Lease {
    /// Item id.
    pub id: String,
    pub data: Value,
    /// The lease token for heartbeat / ack / nack.
    pub lease: String,
    /// On the hosting machine's clock.
    pub expires_ms: u64,
    /// Starts at 1.
    pub attempt: u32,
}

impl Lease {
    pub fn data_as<T: DeserializeOwned>(&self) -> Result<T, AppError> { serde_json::from_value(self.data.clone()).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("item {}: {e}", self.id))) }
}

/// `queue.stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueStats {
    pub ready: u64,
    pub leased: u64,
    pub done: u64,
    pub dead: u64,
}

/// `queue.put` options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PutOpts {
    /// Same key → same item id (idempotent put).
    pub key: Option<String>,
    pub id: Option<String>,
    /// Higher first.
    pub priority: i32,
    pub not_before_ms: Option<u64>,
}

/// A queue of this app: [`App::queue`] (hosting role) or [`App::queue_at`].
#[derive(Debug, Clone)]
pub struct AppQueue {
    app: App,
    name: String,
    via: Option<String>,
}

impl AppQueue {
    pub fn name(&self) -> &str { &self.name }

    fn call(&self, op: &str, mut params: Value) -> Result<Value, AppError> {
        match &self.via {
            None => {
                params["queue"] = json!(self.name);
                self.app.inner.call(&format!("queue.{op}"), params, CALL_TIMEOUT)
            }
            Some(role) => self.app.request(&Target::role(role.clone()), &format!("mmux.queue.{}.{op}", self.name), params, ReqOpts::default()),
        }
    }

    /// → item id. The same `key` gives the same id.
    pub fn put(&self, data: impl Serialize, key: Option<&str>) -> Result<String, AppError> { self.put_with(data, PutOpts { key: key.map(str::to_owned), ..PutOpts::default() }) }

    pub fn put_with(&self, data: impl Serialize, o: PutOpts) -> Result<String, AppError> {
        let data = serde_json::to_value(data).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("queue {}: {e}", self.name)))?;
        let mut p = json!({"data": data, "priority": o.priority});
        for (k, v) in [("key", o.key), ("id", o.id)] {
            if let Some(v) = v {
                p[k] = json!(v);
            }
        }
        if let Some(n) = o.not_before_ms {
            p["not_before_ms"] = json!(n);
        }
        let v = self.call("put", p)?;
        v.get("id").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| AppError::bad_reply("queue.put", &v))
    }

    /// Claim up to `max` (1..=64) items for `lease` (1 s ..= 1 h).
    pub fn claim(&self, max: usize, lease: Duration) -> Result<Vec<Lease>, AppError> {
        let v = self.call("claim", json!({"max": max, "lease_ms": lease.as_millis() as u64}))?;
        serde_json::from_value(v).map_err(|e| AppError::bad_reply("queue.claim", e))
    }

    /// Extend a lease (by `lease`, or the claim's length). → new `expires_ms`;
    /// `NotFound` reason `lease_lost` once it expired.
    pub fn heartbeat(&self, lease: &str, extend: Option<Duration>) -> Result<u64, AppError> {
        let mut p = json!({"lease": lease});
        if let Some(d) = extend {
            p["lease_ms"] = json!(d.as_millis() as u64);
        }
        let v = self.call("heartbeat", p)?;
        v.get("expires_ms").and_then(Value::as_u64).ok_or_else(|| AppError::bad_reply("queue.heartbeat", &v))
    }

    /// Done (with an optional result kept on the item).
    pub fn ack(&self, lease: &str, result: Option<Value>) -> Result<(), AppError> {
        let mut p = json!({"lease": lease});
        if let Some(r) = result {
            p["result"] = r;
        }
        self.call("ack", p).map(|_| ())
    }

    /// Give it back (ready again after `retry_in`).
    pub fn nack(&self, lease: &str, retry_in: Option<Duration>) -> Result<(), AppError> {
        let mut p = json!({"lease": lease});
        if let Some(d) = retry_in {
            p["retry_in_ms"] = json!(d.as_millis() as u64);
        }
        self.call("nack", p).map(|_| ())
    }

    /// Items (`state`: ready, leased, done, dead; `None` = all).
    pub fn list(&self, state: Option<&str>, limit: Option<usize>) -> Result<Vec<Value>, AppError> {
        let mut p = json!({});
        if let Some(s) = state {
            p["state"] = json!(s);
        }
        if let Some(l) = limit {
            p["limit"] = json!(l);
        }
        serde_json::from_value(self.call("list", p)?).map_err(|e| AppError::bad_reply("queue.list", e))
    }

    pub fn stats(&self) -> Result<QueueStats, AppError> { serde_json::from_value(self.call("stats", json!({}))?).map_err(|e| AppError::bad_reply("queue.stats", e)) }
}

impl App {
    /// This machine's KV for the app (socket, scope `local`).
    pub fn kv(&self) -> Kv { Kv { app: self.clone(), fleet: false, via: None } }

    /// The app's fleet KV, on this role (the role with `kv = true`).
    pub fn fleet_kv(&self) -> Kv { Kv { app: self.clone(), fleet: true, via: None } }

    /// The app's fleet KV hosted by `role`, over the bus (`mmux.kv.<op>`).
    pub fn fleet_kv_at(&self, role: &str) -> Kv { Kv { app: self.clone(), fleet: true, via: Some(role.to_owned()) } }

    /// Queue `name`, on this role (the role with `queue = name`).
    pub fn queue(&self, name: &str) -> AppQueue { AppQueue { app: self.clone(), name: name.to_owned(), via: None } }

    /// Queue `name` hosted by `role`, over the bus (`mmux.queue.<name>.<op>`).
    pub fn queue_at(&self, name: &str, role: &str) -> AppQueue { AppQueue { app: self.clone(), name: name.to_owned(), via: Some(role.to_owned()) } }
}
