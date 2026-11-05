//! Clipboard bridge, daemon side (CONTRACTS §12): the `xclip` / `wl-paste`
//! shim in a pane asks `clip.get`; the daemon emits `clip.request` to the app,
//! waits ≤ `CLIP_TIMEOUT_MS` for the first `clip.reply`, and hands the shim
//! the uploaded file's path.
//!
//! ```text
//! shim ─clip.get{pane}─▶ daemon ─clip.request{id}─▶ app (gated, p07)
//!                          ▲                          │ file.put (purpose Clip)
//!                          └────── clip.reply{id, path} ◀┘  first reply wins; 5 s → error
//! ```
//!
//! Also: the shim dir (`$XDG_DATA_HOME/mmux/shim/bin`, Linux only) that pane
//! env puts first on `PATH` ([`shim_dir`], [`prepend_shim`]).
//!
//! Stub until p05 fills it: calls answer `Internal "not implemented"`, there is
//! no shim dir, and the `clip` cap is not advertised ([`IMPLEMENTED`]).

use std::{ffi::OsString, path::PathBuf, sync::Arc};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    files::ClipCall,
    value::Value,
};

use crate::{daemon::rpc, server::ConnCtx, Daemon};

/// `true` once the bridge works: the daemon then advertises `caps::CLIP`.
pub const IMPLEMENTED: bool = false; // stub: p05

/// Pending `clip.request`s (id → waiting `clip.get`).
#[derive(Debug, Default)]
pub struct Clip {
    // stub: p05 (next id, pending replies)
}

/// Where the `xclip` / `wl-paste` links to the `mmux` binary live; `None` =
/// no shim on this machine (not Linux, or not linked).
pub fn shim_dir() -> Option<PathBuf> {
    None // stub: p05
}

/// Pane env: `MMUX_SHIM_DIR = dir` and `dir` first on `PATH`.
pub fn prepend_shim(env: &mut Vec<(OsString, OsString)>, dir: &std::path::Path) {
    let cur = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
    let rest: Vec<PathBuf> = std::env::split_paths(&cur).filter(|p| p != dir).collect();
    let path = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest)).unwrap_or(cur);
    env.retain(|(k, _)| k != "PATH" && k != "MMUX_SHIM_DIR");
    env.push(("PATH".into(), path));
    env.push(("MMUX_SHIM_DIR".into(), dir.as_os_str().to_owned()));
}

impl Daemon {
    /// One `clip.*` request from `conn` (`clip.get` from a shim, `clip.reply` from the app).
    pub(crate) async fn clip_call(self: &Arc<Self>, _conn: &Arc<ConnCtx>, _call: ClipCall) -> Result<Value, RpcError> {
        // stub: p05
        Err(rpc(ErrorCode::Internal, "not implemented"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_goes_first_on_path_once() {
        let mut env = vec![("PATH".into(), OsString::from("/usr/bin:/shim:/bin")), ("HOME".into(), "/h".into())];
        prepend_shim(&mut env, std::path::Path::new("/shim"));
        let get = |k: &str| env.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("PATH"), OsString::from("/shim:/usr/bin:/bin"));
        assert_eq!(get("MMUX_SHIM_DIR"), OsString::from("/shim"));
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
    }
}
