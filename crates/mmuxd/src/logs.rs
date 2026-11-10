//! Daemon log methods (docs/logging.md): the user changes this process's log
//! filter without a restart.
//!
//! ```text
//!  control socket (the user; `mmux logs level …`)
//!     logs.level {filter?} ─► mmux_log::set_filter ─► {filter, previous, node}
//!                 {}       ─► {filter, node} (read only)
//!  internal connections (plugins, app sinks): refused, as for agents.*
//! ```

use std::sync::Arc;

use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
    methods::Call,
    value::Value,
};
use serde_json::{json, Value as Json};

use crate::{daemon::Daemon, server::ConnCtx};

/// The methods served here.
pub const METHODS: &[&str] = &["logs.level"];

/// `logs.*` for the control socket. `None` = not one of them.
pub async fn control_call(d: &Arc<Daemon>, conn: &Arc<ConnCtx>, c: &Call) -> Option<Result<Value, RpcError>> {
    let Call::Unknown { method, params } = c else { return None };
    if !METHODS.contains(&method.as_str()) {
        return None;
    }
    if conn.internal {
        return Some(Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method}: the user's (control socket)"))));
    }
    let p = if matches!(params, Value::Nil) { json!({}) } else { mp_to_json(params) };
    Some(call(d, method, &p).map(|v| json_to_mp(&v)))
}

fn call(d: &Daemon, method: &str, p: &Json) -> Result<Json, RpcError> {
    match method {
        "logs.level" => level(d, p),
        m => Err(RpcError::new(ErrorCode::UnknownMethod, format!("{m} is not a logs method"))),
    }
}

/// `logs.level {filter?}`.
fn level(d: &Daemon, p: &Json) -> Result<Json, RpcError> {
    let node = d.bus.node();
    match p.get("filter").and_then(Json::as_str).filter(|f| !f.trim().is_empty()) {
        None => Ok(json!({"filter": mmux_log::filter(), "node": node})),
        Some(f) => {
            let previous = mmux_log::set_filter(f).map_err(|e| RpcError::new(ErrorCode::InvalidParams, e))?;
            Ok(json!({"filter": f.trim(), "previous": previous, "node": node}))
        }
    }
}
