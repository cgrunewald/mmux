//! `relay.toml` → [`RelayConfig`] → [`Policy`] (docs/relay.html "relay.toml").
//! Deny by default: no rule, no delivery; self-delivery needs no rule.
//!
//! ```toml
//! allow = ["forge -> atlas topic:deploy.**", "atlas -> forge port:5432", "* -> mac topic:notify.*"]
//! [[bridge]]
//! from = "atlas:5432"
//! to = "forge:5432"
//! [push]
//! atlas = ["~/mmux-hooks/db"]
//! ```
//!
//! stub: bead 08 (08-policy) implements parsing, matching and edits.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Parsed `relay.toml`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RelayConfig {
    pub allow: Vec<Rule>,
    pub bridges: Vec<BridgeSpec>,
    /// node → bundle dirs to push on (re)connect.
    pub push: BTreeMap<String, Vec<PathBuf>>,
    /// The file text this was parsed from.
    pub source: String,
}

/// `<src> -> <dst> <cap>[, <cap>...]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub src: NodePat,
    pub dst: NodePat,
    pub caps: Vec<Cap>,
    /// The rule as written.
    pub text: String,
}

/// A node in a rule: `*` or a name (`mac` resolves via `Nodes::local()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodePat {
    Any,
    Name(String),
}

/// What a rule allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cap {
    /// `topic:<pattern>`
    Topic(String),
    /// `port:<n>`; `None` = `port:*`.
    Port(Option<u16>),
}

/// `[[bridge]]`: listen on `from_node` 127.0.0.1:`from_port`, connect to `to_node` 127.0.0.1:`to_port`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BridgeSpec {
    pub id: String,
    pub from_node: String,
    pub from_port: u16,
    pub to_node: String,
    pub to_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("relay.toml:{line}: {message}")]
pub struct PolicyError {
    /// 1-based; 0 = not tied to a line.
    pub line: usize,
    pub message: String,
}

/// The compiled allow rules.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    #[allow(dead_code)] // stub: bead 08
    rules: Vec<Rule>,
    #[allow(dead_code)] // stub: bead 08
    local: Option<String>,
}

impl Policy {
    /// `local` = the Mac's own node name (what `mac` means).
    pub fn new(cfg: &RelayConfig, local: Option<&str>) -> Policy { Policy { rules: cfg.allow.clone(), local: local.map(str::to_owned) } }

    /// Topic edge allowed? `from == to` is always allowed.
    pub fn allows_topic(&self, _from: &str, _to: &str, _topic: &str) -> bool {
        false // stub: bead 08
    }

    /// Port edge allowed (bridges)?
    pub fn allows_port(&self, _from: &str, _to: &str, _port: u16) -> bool {
        false // stub: bead 08
    }

    /// `mmux relay allow 'atlas -> forge topic:deploy.done'`
    pub fn allow_hint_topic(from: &str, to: &str, topic: &str) -> String { format!("mmux relay allow '{from} -> {to} topic:{topic}'") }

    /// `mmux relay allow 'atlas -> forge port:5432'`
    pub fn allow_hint_port(from: &str, to: &str, port: u16) -> String { format!("mmux relay allow '{from} -> {to} port:{port}'") }
}

/// Parse `relay.toml` text. Any error rejects the whole file.
pub fn parse(text: &str) -> Result<RelayConfig, PolicyError> {
    Ok(RelayConfig { source: text.to_owned(), ..Default::default() }) // stub: bead 08
}

/// `$MMUX_RELAY_CONFIG`, else `$XDG_CONFIG_HOME/mmux/relay.toml`, else `~/.config/mmux/relay.toml`.
pub fn default_path() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = env("MMUX_RELAY_CONFIG") {
        return p;
    }
    let base = env("XDG_CONFIG_HOME").unwrap_or_else(|| env("HOME").unwrap_or_default().join(".config"));
    base.join("mmux").join("relay.toml")
}

/// Read and parse; a missing file is an empty config (deny all).
pub fn load(_path: &Path) -> Result<RelayConfig, PolicyError> {
    Ok(RelayConfig::default()) // stub: bead 08
}

/// Add (`add`) or remove an exact rule in `allow`, keeping comments. `true` = the file changed.
pub fn edit_allow(_path: &Path, _rule: &str, _add: bool) -> Result<bool, PolicyError> {
    Err(PolicyError { line: 0, message: "not implemented".into() }) // stub: bead 08
}

/// Add `spec` and/or remove the bridge with id `remove_id`. `true` = the file changed.
pub fn edit_bridge(_path: &Path, _spec: Option<&BridgeSpec>, _remove_id: Option<&str>) -> Result<bool, PolicyError> {
    Err(PolicyError { line: 0, message: "not implemented".into() }) // stub: bead 08
}
