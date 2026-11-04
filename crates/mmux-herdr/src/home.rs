//! herdr home dir (`~/.config/mmux/herdr/`, `MMUX_HERDR_HOME` overrides). Minimal from h01; h02 adds listing, import, add.

use std::path::{Path, PathBuf};

/// Env var that overrides the home root. Tests always set it (never touch the real `~/.config`).
pub const HOME_ENV: &str = "MMUX_HERDR_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Home { root: root.into() }
    }

    /// `$MMUX_HERDR_HOME`, else `$HOME/.config/mmux/herdr`. `None` when neither is set.
    pub fn from_env() -> Option<Self> {
        if let Some(p) = std::env::var_os(HOME_ENV).filter(|p| !p.is_empty()) {
            return Some(Home::new(p));
        }
        let home = std::env::var_os("HOME").filter(|p| !p.is_empty())?;
        Some(Home::new(PathBuf::from(home).join(".config/mmux/herdr")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}
