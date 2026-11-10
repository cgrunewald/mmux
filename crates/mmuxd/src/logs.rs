//! Daemon log methods (docs/logging.md §8): read this machine's logs, change
//! this daemon's log filter, and build a bug-report bundle, for the local user
//! and for the fleet's control node over the bus.
//!
//! ```text
//!  control socket (the user)  ─┐
//!  bus mmux.logs.<m> ──► ControlSink (control node only, never apps) ─┴─► control_call
//!     logs.level  {filter?}                               ─► {filter, previous?, node}
//!     logs.read   {filter, n?}                            ─► {records, cursor, node, host_id, truncated}
//!                 {filter, from_start: true, …}           ─► page 1 of a range (cursor at its first file)
//!                 {filter, cursor, wait_ms?, max_records?, max_bytes?}
//!                                                          ─► {records, cursor, more, node, host_id}
//!     logs.bundle {op: create}                            ─► {id, size, name, sha256}
//!                 {op: chunk, id, offset, len?}           ─► {data (base64), len, eof, size}
//!                 {op: delete, id}                        ─► {}
//!  internal connections (plugins, app sinks): refused, as for agents.*
//! ```
//!
//! No state per reader: the cursor (component → inode + offset) travels with
//! the caller, so a follower that goes away costs nothing here and a slow one
//! only reads less (each reply is bounded in records and bytes; it pulls the
//! next page when it is ready). Bundles are files under `<state>/bundles/`,
//! removed after the caller's `delete` or [`BUNDLE_TTL`].

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use mmux_log::read::{self, Cursor, Filter};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
    methods::Call,
    relay::MAX_BUS_DATA,
    value::Value,
};
use serde_json::{json, Value as Json};

use crate::{daemon::Daemon, server::ConnCtx};

/// The methods served here.
pub const METHODS: &[&str] = &["logs.level", "logs.read", "logs.bundle"];
/// `logs.read` records per reply: default and most.
pub const DEFAULT_RECORDS: usize = 500;
pub const MAX_RECORDS: usize = 2000;
/// `logs.read` bytes per reply (JSON): default (fits a bus reply) and most (direct links).
pub const DEFAULT_BYTES: usize = MAX_BUS_DATA / 2;
pub const MAX_BYTES: usize = 1 << 20;
/// `logs.read` tail without `n`.
pub const DEFAULT_TAIL: usize = 200;
/// The longest a follower's `logs.read` waits for something new (under every link's call timeout).
pub const MAX_WAIT: Duration = Duration::from_secs(5);
/// How often a waiting `logs.read` looks again.
const WAIT_POLL: Duration = Duration::from_millis(200);
/// Bundle chunk (raw bytes; base64 adds a third, still under a bus reply).
pub const CHUNK: usize = 96 * 1024;
/// A bundle nobody deleted is removed after this.
pub const BUNDLE_TTL: Duration = Duration::from_secs(15 * 60);

fn bad(m: impl Into<String>) -> RpcError { RpcError::new(ErrorCode::InvalidParams, m) }

/// `logs.*` for the control socket and the control node's bus calls. `None` = not one of them.
pub async fn control_call(d: &Arc<Daemon>, conn: &Arc<ConnCtx>, c: &Call) -> Option<Result<Value, RpcError>> {
    let Call::Unknown { method, params } = c else { return None };
    if !METHODS.contains(&method.as_str()) {
        return None;
    }
    if conn.internal {
        return Some(Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method}: the user's (control socket) or the control node's"))));
    }
    let p = if matches!(params, Value::Nil) { json!({}) } else { mp_to_json(params) };
    Some(call(d, method, &p).await.map(|v| json_to_mp(&v)))
}

async fn call(d: &Arc<Daemon>, method: &str, p: &Json) -> Result<Json, RpcError> {
    match method {
        "logs.level" => level(d, p),
        "logs.read" => logs_read(d, p).await,
        "logs.bundle" => bundle(d, p).await,
        m => Err(RpcError::new(ErrorCode::UnknownMethod, format!("{m} is not a logs method"))),
    }
}

/// This daemon's log directory (`<state_dir>/logs`; in-process test daemons each have their own).
pub fn logs_dir(d: &Daemon) -> PathBuf { d.cfg.state_dir.join("logs") }

/// `logs.level {filter?}`.
fn level(d: &Daemon, p: &Json) -> Result<Json, RpcError> {
    let node = d.bus.node();
    match p.get("filter").and_then(Json::as_str).filter(|f| !f.trim().is_empty()) {
        None => Ok(json!({"filter": mmux_log::filter(), "node": node})),
        Some(f) => {
            let previous = mmux_log::set_filter(f).map_err(bad)?;
            tracing::info!(filter = %f.trim(), "logs.level: filter changed by the user");
            Ok(json!({"filter": f.trim(), "previous": previous, "node": node}))
        }
    }
}

// ------------------------------------------------------------------ read

fn num(p: &Json, k: &str) -> Option<u64> { p.get(k).and_then(Json::as_u64) }

/// `logs.read`.
async fn logs_read(d: &Arc<Daemon>, p: &Json) -> Result<Json, RpcError> {
    let filter: Filter = match p.get("filter") {
        Some(f) if !f.is_null() => serde_json::from_value(f.clone()).map_err(|e| bad(format!("logs.read filter: {e}")))?,
        _ => Filter::default(),
    };
    let m = filter.compile().map_err(bad)?;
    let dir = logs_dir(d);
    let max_bytes = num(p, "max_bytes").map_or(DEFAULT_BYTES, |b| b as usize).clamp(4096, MAX_BYTES);
    let max_records = num(p, "max_records").map_or(DEFAULT_RECORDS, |n| n as usize).clamp(1, MAX_RECORDS);
    let ident = json!({"node": d.bus.node(), "host_id": d.host_id.to_string(), "hostname": d.hostname});
    let with_ident = |mut v: Json| {
        for (k, x) in ident.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        v
    };
    let cursor: Option<Cursor> = match p.get("cursor") {
        Some(c) if !c.is_null() => Some(serde_json::from_value(c.clone()).map_err(|e| bad(format!("logs.read cursor: {e}")))?),
        _ => None,
    };
    let from_start = p.get("from_start").and_then(Json::as_bool).unwrap_or(false);
    if cursor.is_none() && !from_start {
        // tail: the last n, newest kept when the reply would be too big
        let n = num(p, "n").map_or(DEFAULT_TAIL, |n| n as usize).min(MAX_RECORDS);
        let n = if n == 0 { MAX_RECORDS } else { n };
        let (recs, cur, truncated) = tokio::task::spawn_blocking(move || {
            let (recs, cur) = read::tail(&dir, &m, n);
            let (recs, dropped) = read::fit(recs, max_bytes);
            (recs, cur, dropped)
        })
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        return Ok(with_ident(json!({"records": recs, "cursor": cur, "truncated": truncated, "more": false})));
    }
    let wait = Duration::from_millis(num(p, "wait_ms").unwrap_or(0)).min(MAX_WAIT);
    let deadline = Instant::now() + wait;
    let mut cur = match cursor {
        Some(c) => c,
        None => {
            let (dir, m) = (dir.clone(), m.clone());
            tokio::task::spawn_blocking(move || read::start_cursor(&dir, &m)).await.map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
        }
    };
    loop {
        let (dir2, m2) = (dir.clone(), m.clone());
        let (recs, more, next) = tokio::task::spawn_blocking(move || {
            let mut c = cur;
            // read about max_bytes of file: the matching records are a subset, so the reply fits too
            let (recs, more) = read::poll(&dir2, &m2, &mut c, max_records, max_bytes as u64);
            (recs, more, c)
        })
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        cur = next;
        if !recs.is_empty() || more || Instant::now() >= deadline {
            return Ok(with_ident(json!({"records": recs, "cursor": cur, "more": more})));
        }
        tokio::time::sleep(WAIT_POLL.min(deadline.saturating_duration_since(Instant::now()))).await;
    }
}

// ------------------------------------------------------------------ bundle

fn bundles_dir(d: &Daemon) -> PathBuf { d.cfg.state_dir.join("bundles") }

/// A bundle id is ours (`b-<ULID>`): no path tricks.
fn bundle_path(d: &Daemon, id: &str) -> Result<PathBuf, RpcError> {
    if !(id.starts_with("b-") && id.len() < 40 && id[2..].chars().all(|c| c.is_ascii_alphanumeric())) {
        return Err(bad(format!("logs.bundle: bad id {id:?}")));
    }
    Ok(bundles_dir(d).join(format!("{id}.tar.gz")))
}

fn sweep_bundles(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > BUNDLE_TTL);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// What this machine adds to its bundle besides the log files.
fn extras(d: &Daemon) -> Vec<(String, Vec<u8>)> {
    let node = d.bus.node();
    let mut x: Vec<(String, Vec<u8>)> = vec![("version.txt".into(), format!("mmuxd {}\nnode {node}\nhost {}\nhost_id {}\n", crate::VERSION, d.hostname, d.host_id).into_bytes())];
    let status = serde_json::to_string_pretty(&d.net.status(&node)).unwrap_or_default();
    x.push(("net-status.json".into(), status.into_bytes()));
    x.push(("daemon-filter.txt".into(), format!("{}\n", mmux_log::filter()).into_bytes()));
    let home = crate::paths::home();
    let cfg_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
    for (name, path) in [("config.toml", cfg_home.join("mmux/config.toml")), ("daemon.toml", cfg_home.join("mmux/daemon.toml"))] {
        if let Ok(t) = std::fs::read_to_string(&path) {
            x.push((name.into(), mmux_log::redact::toml(&t).into_bytes()));
        }
    }
    x.push(("os.txt".into(), mmux_log::bundle::os_info().into_bytes()));
    x
}

/// `logs.bundle {op}`.
async fn bundle(d: &Arc<Daemon>, p: &Json) -> Result<Json, RpcError> {
    let op = p.get("op").and_then(Json::as_str).unwrap_or("create");
    let id = p.get("id").and_then(Json::as_str).unwrap_or_default();
    match op {
        "create" => {
            let dir = bundles_dir(d);
            crate::paths::ensure_private_dir(&dir).map_err(|e| RpcError::new(ErrorCode::Internal, format!("bundles dir: {e}")))?;
            sweep_bundles(&dir);
            let id = format!("b-{}", ulid::Ulid::new());
            let out = bundle_path(d, &id)?;
            let (logs, state, x) = (logs_dir(d), d.cfg.state_dir.clone(), extras(d));
            let name = format!("mmux-logs-{}", if d.bus.node().is_empty() { d.hostname.clone() } else { d.bus.node() });
            let n2 = name.clone();
            let o2 = out.clone();
            let size = tokio::task::spawn_blocking(move || mmux_log::bundle::build(&o2, &n2, &[(&logs, "logs"), (&state, "state")], &x))
                .await
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
                .map_err(|e| RpcError::new(ErrorCode::Internal, format!("bundle: {e}")))?;
            let sha = {
                use sha2::Digest;
                let bytes = std::fs::read(&out).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
                format!("{:x}", sha2::Sha256::digest(&bytes))
            };
            tracing::info!(bundle = %id, size, "logs.bundle: built");
            Ok(json!({"id": id, "size": size, "name": name, "sha256": sha, "node": d.bus.node()}))
        }
        "chunk" => {
            use std::io::{Read, Seek, SeekFrom};
            let path = bundle_path(d, id)?;
            let offset = num(p, "offset").unwrap_or(0);
            let len = num(p, "len").map_or(CHUNK, |l| l as usize).clamp(1, CHUNK);
            let mut f = std::fs::File::open(&path).map_err(|_| RpcError::new(ErrorCode::NotFound, format!("logs.bundle: no bundle {id}")))?;
            let size = f.metadata().map(|m| m.len()).unwrap_or(0);
            f.seek(SeekFrom::Start(offset)).map_err(|e| bad(e.to_string()))?;
            let mut buf = Vec::with_capacity(len);
            f.take(len as u64).read_to_end(&mut buf).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
            let eof = offset + buf.len() as u64 >= size;
            Ok(json!({"data": base64::engine::general_purpose::STANDARD.encode(&buf), "len": buf.len(), "eof": eof, "size": size}))
        }
        "delete" => {
            let _ = std::fs::remove_file(bundle_path(d, id)?);
            Ok(json!({}))
        }
        o => Err(bad(format!("logs.bundle: unknown op {o:?} (create, chunk, delete)"))),
    }
}
