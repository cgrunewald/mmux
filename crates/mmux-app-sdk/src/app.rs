//! The service-facing API (CONTRACTS §7.4; bead f31). `App::from_env` /
//! `with_client` (connect + `app.hello`) and the small helpers are real in f01;
//! the rest are stubs.

use std::{
    os::unix::net::UnixStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::{
    client::Client,
    error::{AppError, ErrorCode},
};

/// SDK name sent in `app.hello`.
pub const SDK_NAME: &str = "rust";

/// Where a request or signal goes: `{role}` (this app), `{node}`, or `"mac"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Role(String),
    Node(String),
    Mac,
}

impl Target {
    pub fn role(r: impl Into<String>) -> Self { Target::Role(r.into()) }
    pub fn node(n: impl Into<String>) -> Self { Target::Node(n.into()) }

    /// The bus `to`: `role:<app>/<role>`, the node name, or `mac`.
    pub fn to_wire(&self, app: &str) -> String {
        match self {
            Target::Role(r) => format!("role:{app}/{r}"),
            Target::Node(n) => n.clone(),
            Target::Mac => "mac".into(),
        }
    }
}

/// `request` options. `key: None` → one is minted and reused across retries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReqOpts {
    /// Overall deadline including retries; `None` = 30 s.
    pub timeout: Option<Duration>,
    pub key: Option<String>,
    pub durable: bool,
}

/// `signal` options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignalOpts {
    pub durable: bool,
    pub ttl: Option<Duration>,
    pub key: Option<String>,
}

/// A request or signal delivered to this instance.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InboundMsg {
    /// Request id (answer with it); signal id.
    pub id: String,
    pub topic: String,
    pub from: String,
    pub data: Value,
    pub key: String,
}

/// A periodic signal/request; stops on [`KeepAlive::stop`] or drop.
#[derive(Debug)]
pub struct KeepAlive {
    stop: Arc<AtomicBool>,
}

impl KeepAlive {
    pub fn stop(&self) { self.stop.store(true, Ordering::SeqCst) }
    pub fn is_stopped(&self) -> bool { self.stop.load(Ordering::SeqCst) }
}

impl Drop for KeepAlive {
    fn drop(&mut self) { self.stop() }
}

/// A KV scope (`app.kv` = local, `app.fleet_kv` = the app's fleet KV).
pub struct Kv<'a> {
    app: &'a App,
    fleet: bool,
}

impl Kv<'_> {
    pub fn is_fleet(&self) -> bool { self.fleet }

    pub fn get(&self, key: &str) -> Result<Option<Value>, AppError> {
        // stub: f31
        let _ = (key, self.app);
        Err(AppError::not_implemented("f31"))
    }

    /// → new rev.
    pub fn put(&self, key: &str, value: Value, if_rev: Option<u64>) -> Result<u64, AppError> {
        // stub: f31
        let _ = (key, value, if_rev);
        Err(AppError::not_implemented("f31"))
    }
}

/// A queue hosted by a role of this app.
pub struct AppQueue<'a> {
    app: &'a App,
    name: String,
}

impl AppQueue<'_> {
    pub fn name(&self) -> &str { &self.name }

    /// → item id.
    pub fn put(&self, data: Value, key: Option<&str>) -> Result<String, AppError> {
        // stub: f31
        let _ = (data, key, self.app);
        Err(AppError::not_implemented("f31"))
    }

    /// → leases (`[{id, data, lease, expires_ms, attempt}]`).
    pub fn claim(&self, max: usize, lease: Duration) -> Result<Vec<Value>, AppError> {
        // stub: f31
        let _ = (max, lease);
        Err(AppError::not_implemented("f31"))
    }
}

/// A service's handle on its app instance.
pub struct App {
    client: Client,
    app: String,
    role: String,
    node: String,
    version: String,
    config: Value,
    grants: Vec<String>,
}

impl App {
    /// Connect to `$MMUX_APP_SOCKET` and say `app.hello`.
    pub fn from_env() -> Result<App, AppError> { Self::with_client(Client::from_env()?) }

    /// `app.hello` on an open client. Real.
    pub fn with_client(client: Client) -> Result<App, AppError> {
        let hello = client.call("app.hello", json!({"sdk": SDK_NAME, "version": env!("CARGO_PKG_VERSION")}))?;
        let s = |k: &str| hello.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let grants = hello.get("grants").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        Ok(App { app: s("app"), role: s("role"), node: s("node"), version: s("version"), config: hello.get("config").cloned().unwrap_or(Value::Null), grants, client })
    }

    pub fn app(&self) -> &str { &self.app }
    pub fn role(&self) -> &str { &self.role }
    pub fn node(&self) -> &str { &self.node }
    /// Bundle sha8.
    pub fn version(&self) -> &str { &self.version }
    pub fn config(&self) -> &Value { &self.config }
    pub fn grants(&self) -> &[String] { &self.grants }
    pub fn client(&self) -> &Client { &self.client }

    /// The config as a typed struct.
    pub fn config_as<T: DeserializeOwned>(&self) -> Result<T, AppError> {
        serde_json::from_value(self.config.clone()).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("config: {e}")))
    }

    /// Request with retries (`RelayDown`/`Timeout`/`Busy`, same key, 200 ms → 5 s) until the deadline.
    pub fn request(&self, target: &Target, topic: &str, data: Value, opts: ReqOpts) -> Result<Value, AppError> {
        // stub: f31
        let _ = (target, topic, data, opts);
        Err(AppError::not_implemented("f31"))
    }

    /// → message id. `target: None` = broadcast.
    pub fn signal(&self, target: Option<&Target>, topic: &str, data: Value, opts: SignalOpts) -> Result<String, AppError> {
        // stub: f31
        let _ = (target, topic, data, opts);
        Err(AppError::not_implemented("f31"))
    }

    /// Serve requests matching `pattern` (must be in the role's `serve`).
    pub fn serve<F>(&self, pattern: &str, handler: F) -> Result<(), AppError>
    where
        F: Fn(InboundMsg) -> Result<Value, AppError> + Send + Sync + 'static,
    {
        // stub: f31
        let _ = (pattern, handler);
        Err(AppError::not_implemented("f31"))
    }

    /// Listen to signals matching `pattern` (must be in the role's `on`).
    pub fn on<F>(&self, pattern: &str, handler: F) -> Result<(), AppError>
    where
        F: Fn(InboundMsg) + Send + Sync + 'static,
    {
        // stub: f31
        let _ = (pattern, handler);
        Err(AppError::not_implemented("f31"))
    }

    /// Send `topic` to `target` every `every` until stopped.
    pub fn keep_alive(&self, target: Target, topic: &str, data: Value, every: Duration) -> Result<KeepAlive, AppError> {
        // stub: f31
        let _ = (target, topic, data, every);
        Err(AppError::not_implemented("f31"))
    }

    /// A fresh idempotency key (ULID). Real.
    pub fn new_key(&self) -> String { ulid::Ulid::new().to_string() }

    pub fn kv(&self) -> Kv<'_> { Kv { app: self, fleet: false } }
    pub fn fleet_kv(&self) -> Kv<'_> { Kv { app: self, fleet: true } }
    pub fn queue(&self, name: &str) -> AppQueue<'_> { AppQueue { app: self, name: name.to_owned() } }

    /// → `{pane, address}`.
    pub fn panes_spawn(&self, argv: &[String], cwd: Option<&str>) -> Result<Value, AppError> {
        // stub: f31
        let _ = (argv, cwd);
        Err(AppError::not_implemented("f31"))
    }

    /// Wait until the pane's agent is done.
    pub fn agents_wait_done(&self, pane: u64, timeout: Duration) -> Result<Value, AppError> {
        // stub: f31
        let _ = (pane, timeout);
        Err(AppError::not_implemented("f31"))
    }

    pub fn secrets_get(&self, name: &str) -> Result<String, AppError> {
        // stub: f31
        let _ = name;
        Err(AppError::not_implemented("f31"))
    }

    pub fn streams_open(&self, to: &Target, name: &str) -> Result<UnixStream, AppError> {
        // stub: f31
        let _ = (to, name);
        Err(AppError::not_implemented("f31"))
    }

    /// Run handlers until SIGTERM (graceful stop ≤ 5 s).
    pub fn run(&self) -> Result<(), AppError> {
        // stub: f31
        Err(AppError::not_implemented("f31"))
    }

    /// Into the instance log ring. Real.
    pub fn log(&self, level: &str, msg: &str) -> Result<(), AppError> { self.client.call("log", json!({"level": level, "msg": msg})).map(|_| ()) }

    pub fn sleep(d: Duration) { std::thread::sleep(d) }
}

/// `"250ms"`, `"30s"`, `"5m"`, `"1h"`, or a bare number of ms. Real.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let ms = match unit.trim() {
        "" | "ms" => n,
        "s" => n.checked_mul(1_000)?,
        "m" => n.checked_mul(60_000)?,
        "h" => n.checked_mul(3_600_000)?,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}
