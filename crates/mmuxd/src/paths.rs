//! Directory resolution (§7, §15, §16).
//!
//! Socket: `$MMUX_SOCKET`, else `$XDG_RUNTIME_DIR/mmux/mmuxd.sock`, else
//! `~/Library/Application Support/mmux/mmuxd.sock` (macOS) or
//! `~/.local/state/mmux/mmuxd.sock`.

use std::{
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const SOCKET_NAME: &str = "mmuxd.sock";

pub fn home() -> PathBuf {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Directory holding the socket.
pub fn runtime_dir() -> PathBuf {
    if let Some(d) = env_dir("XDG_RUNTIME_DIR") {
        return d.join("mmux");
    }
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/mmux")
    } else {
        state_dir()
    }
}

/// Default socket path.
pub fn default_socket() -> PathBuf {
    env_dir("MMUX_SOCKET").unwrap_or_else(|| runtime_dir().join(SOCKET_NAME))
}

/// `~/.local/state/mmux` (or `$XDG_STATE_HOME/mmux`): host id, log, journal.
pub fn state_dir() -> PathBuf {
    env_dir("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state")).join("mmux")
}

/// `~/.local/share/mmux` (or `$XDG_DATA_HOME/mmux`): installed shell integration.
pub fn data_dir() -> PathBuf {
    env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share")).join("mmux")
}

/// `<runtime_dir>/apps`: per-instance app sockets `<app>.<role>.sock` (CONTRACTS §7.1).
pub fn apps_runtime_dir() -> PathBuf { runtime_dir().join("apps") }

/// `<state_dir>/apps`: per-app state `<app>/data`, `<app>/state.redb` (CONTRACTS §7.1, §8).
pub fn apps_state_dir() -> PathBuf { state_dir().join("apps") }

/// Create `dir` (and parents) and force mode 0700 on it.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}
