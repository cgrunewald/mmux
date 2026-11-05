//! `relay.toml` → [`RelayConfig`] → [`Policy`] (docs/relay.html "relay.toml").
//! Deny by default: no rule, no delivery; self-delivery of topics needs no rule.
//! One built-in rule, [`BUILTIN_AGENTS`], is on unless relay.toml says
//! `builtin = { agents = false }` (CONTRACTS §13.2).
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
//! ```text
//!   text ──parse──► RelayConfig ──Policy::new(local)──► Policy
//!     │  (any error rejects the whole file;          mac → local node
//!     │   PolicyError carries the 1-based line)       allows_topic / allows_port
//!     │
//!   edit_allow / edit_bridge / edit_push: toml_edit DocumentMut (comments kept)
//!     ─► parse(result) must pass ─► tmp file 0600 ─► rename (atomic)
//! ```
//!
//! Rule grammar: `<src> -> <dst> <cap>[, <cap>...]`; a node is
//! `[a-z0-9][a-z0-9._-]{0,62}`, `mac` or `*`; a cap is `topic:<pattern>`
//! ([`mmux_proto::relay::pattern_valid`]), `port:<1-65535>` or `port:*`.
//! `mac` resolves to the local node; with no local node it matches a node
//! literally named `mac`. `*` matches every node, the Mac included.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
};

use mmux_proto::relay::{pattern_valid, topic_matches};
use toml_edit::{ArrayOfTables, DocumentMut, ImDocument, Item, Table, TableLike, Value};

/// Parsed `relay.toml`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RelayConfig {
    pub allow: Vec<Rule>,
    pub bridges: Vec<BridgeSpec>,
    /// node → bundle dirs to push on (re)connect.
    pub push: BTreeMap<String, Vec<PathBuf>>,
    /// The file text this was parsed from.
    pub source: String,
    /// `builtin = { agents = false }` turns built-in rules off.
    pub builtin: Builtins,
}

/// The built-in agent rule: agent signals from any node reach the Mac's bus
/// (`agent.state` and the agent-notify example's `notify.agent`).
pub const BUILTIN_AGENTS: &str = "* -> mac topic:agent.*, topic:notify.agent";

/// Which built-in rules are on (`builtin = { agents = false }` in relay.toml).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtins {
    /// [`BUILTIN_AGENTS`]; default on.
    pub agents: bool,
}

impl Default for Builtins {
    fn default() -> Self { Builtins { agents: true } }
}

impl RelayConfig {
    /// The built-in rules in force (before `mac` resolves); not part of `allow`.
    pub fn builtin_rules(&self) -> Vec<Rule> {
        let mut v = vec![];
        if self.builtin.agents {
            v.push(parse_rule(BUILTIN_AGENTS).expect("built-in rule parses"));
        }
        v
    }
}

/// `<src> -> <dst> <cap>[, <cap>...]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub src: NodePat,
    pub dst: NodePat,
    pub caps: Vec<Cap>,
    /// The rule as written (trimmed).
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

impl BridgeSpec {
    /// `<from_node>-<from_port>-<to_node>-<to_port>`, the id when none is given.
    pub fn default_id(&self) -> String { format!("{}-{}-{}-{}", self.from_node, self.from_port, self.to_node, self.to_port) }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("relay.toml:{line}: {message}")]
pub struct PolicyError {
    /// 1-based; 0 = not tied to a line.
    pub line: usize,
    pub message: String,
}

impl PolicyError {
    fn new(line: usize, message: impl Into<String>) -> Self { PolicyError { line, message: message.into() } }
}

/// The compiled allow rules (`mac` already resolved).
#[derive(Debug, Clone, Default)]
pub struct Policy {
    rules: Vec<Rule>,
    /// The node `mac` was resolved to (see [`Policy::local`]).
    local: Option<String>,
}

impl Policy {
    /// `local` = the Mac's own node name (what `mac` means). Built-in rules
    /// ([`RelayConfig::builtin_rules`]) come first, then `allow`.
    pub fn new(cfg: &RelayConfig, local: Option<&str>) -> Policy {
        let local = local.filter(|l| !l.is_empty());
        let resolve = |p: &NodePat| match (p, local) {
            (NodePat::Name(n), Some(l)) if n == "mac" => NodePat::Name(l.to_owned()),
            _ => p.clone(),
        };
        let rules = cfg.builtin_rules().iter().chain(&cfg.allow).map(|r| Rule { src: resolve(&r.src), dst: resolve(&r.dst), caps: r.caps.clone(), text: r.text.clone() }).collect();
        Policy { rules, local: local.map(str::to_owned) }
    }

    /// The local node this policy was built for (what `mac` means in it).
    /// Bridges resolve their `mac` endpoints from this, not from
    /// `Nodes::local()`, so endpoints and rules always agree: the local node
    /// can move before the router rebuilds the policy.
    pub fn local(&self) -> Option<&str> { self.local.as_deref() }

    fn edges<'a>(&'a self, from: &'a str, to: &'a str) -> impl Iterator<Item = &'a Cap> + 'a {
        self.rules.iter().filter(move |r| node_matches(&r.src, from) && node_matches(&r.dst, to)).flat_map(|r| r.caps.iter())
    }

    /// Topic edge allowed? `from == to` is always allowed.
    pub fn allows_topic(&self, from: &str, to: &str, topic: &str) -> bool {
        if from == to {
            return true;
        }
        self.edges(from, to).any(|c| matches!(c, Cap::Topic(p) if topic_matches(p, topic)))
    }

    /// Port edge allowed (bridges)? Needs a rule even for `from == to`.
    pub fn allows_port(&self, from: &str, to: &str, port: u16) -> bool {
        port != 0 && self.edges(from, to).any(|c| matches!(c, Cap::Port(None)) || *c == Cap::Port(Some(port)))
    }

    /// `mmux relay allow 'atlas -> forge topic:deploy.done'`
    pub fn allow_hint_topic(from: &str, to: &str, topic: &str) -> String { format!("mmux relay allow '{from} -> {to} topic:{topic}'") }

    /// `mmux relay allow 'atlas -> forge port:5432'`
    pub fn allow_hint_port(from: &str, to: &str, port: u16) -> String { format!("mmux relay allow '{from} -> {to} port:{port}'") }
}

fn node_matches(p: &NodePat, node: &str) -> bool {
    match p {
        NodePat::Any => true,
        NodePat::Name(n) => n == node,
    }
}

/// `[a-z0-9][a-z0-9._-]{0,62}`.
fn node_name_valid(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

fn parse_node_pat(s: &str) -> Result<NodePat, String> {
    match s {
        "*" => Ok(NodePat::Any),
        n if node_name_valid(n) => Ok(NodePat::Name(n.to_owned())),
        n => Err(format!("bad node {n:?} (want a node name, mac or *)")),
    }
}

fn parse_port(s: &str) -> Option<u16> { s.parse::<u16>().ok().filter(|p| *p != 0 && !s.starts_with('+')) }

fn parse_cap(s: &str) -> Result<Cap, String> {
    if let Some(p) = s.strip_prefix("topic:") {
        return if pattern_valid(p) { Ok(Cap::Topic(p.to_owned())) } else { Err(format!("bad topic pattern {p:?}")) };
    }
    if let Some(p) = s.strip_prefix("port:") {
        return match p {
            "*" => Ok(Cap::Port(None)),
            _ => parse_port(p).map(|n| Cap::Port(Some(n))).ok_or_else(|| format!("bad port {p:?} (want 1-65535 or *)")),
        };
    }
    Err(format!("bad capability {s:?} (want topic:<pattern>, port:<n> or port:*)"))
}

/// Parse one allow rule, e.g. `forge -> atlas topic:deploy.**, port:5432`.
pub fn parse_rule(text: &str) -> Result<Rule, String> {
    let text = text.trim();
    let (src, rest) = text.split_once("->").ok_or_else(|| format!("bad rule {text:?}: want '<src> -> <dst> <cap>[, <cap>...]'"))?;
    let rest = rest.trim_start();
    let (dst, caps) = rest.split_once(char::is_whitespace).ok_or_else(|| format!("bad rule {text:?}: no capability"))?;
    let caps = caps.split(',').map(|c| parse_cap(c.trim())).collect::<Result<Vec<_>, _>>()?;
    Ok(Rule { src: parse_node_pat(src.trim())?, dst: parse_node_pat(dst)?, caps, text: text.to_owned() })
}

/// The canonical spelling of a rule (`a -> b cap, cap`): what edits compare and write.
fn canonical(r: &Rule) -> String {
    let node = |p: &NodePat| match p {
        NodePat::Any => "*".to_owned(),
        NodePat::Name(n) => n.clone(),
    };
    let caps: Vec<String> = r
        .caps
        .iter()
        .map(|c| match c {
            Cap::Topic(p) => format!("topic:{p}"),
            Cap::Port(None) => "port:*".to_owned(),
            Cap::Port(Some(n)) => format!("port:{n}"),
        })
        .collect();
    format!("{} -> {} {}", node(&r.src), node(&r.dst), caps.join(", "))
}

/// `node:port`.
fn parse_endpoint(s: &str) -> Result<(String, u16), String> {
    let (n, p) = s.rsplit_once(':').ok_or_else(|| format!("bad endpoint {s:?} (want node:port)"))?;
    if !node_name_valid(n) {
        return Err(format!("bad node {n:?} in {s:?}"));
    }
    Ok((n.to_owned(), parse_port(p).ok_or_else(|| format!("bad port {p:?} in {s:?} (want 1-65535)"))?))
}

/// `~` / `~/x` → `$HOME/x`.
fn expand_tilde(p: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    match p {
        "~" => home(),
        _ => match p.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(p),
        },
    }
}

/// Byte offset → 1-based line.
fn line_at(text: &str, span: Option<Range<usize>>) -> usize {
    match span {
        Some(s) => text.as_bytes()[..s.start.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1,
        None => 0,
    }
}

/// Parse `relay.toml` text. Any error rejects the whole file.
pub fn parse(text: &str) -> Result<RelayConfig, PolicyError> {
    let doc = ImDocument::parse(text).map_err(|e| PolicyError::new(line_at(text, e.span()), e.message().trim().to_owned()))?;
    let at = |span: Option<Range<usize>>| line_at(text, span);
    let root = doc.as_table();
    let mut cfg = RelayConfig { source: text.to_owned(), ..Default::default() };
    for (key, item) in root.iter() {
        let kspan = root.key(key).and_then(|k| k.span());
        let line = at(item.span().or(kspan.clone()));
        match key {
            "allow" => {
                let arr = item.as_array().ok_or_else(|| PolicyError::new(line, "allow must be an array of strings"))?;
                for v in arr.iter() {
                    let l = at(v.span());
                    let s = v.as_str().ok_or_else(|| PolicyError::new(l, "allow: every element must be a string"))?;
                    cfg.allow.push(parse_rule(s).map_err(|m| PolicyError::new(l, m))?);
                }
            }
            "bridge" => {
                let tables: Vec<(&dyn TableLike, usize)> = match item {
                    Item::ArrayOfTables(a) => a.iter().map(|t| (t as &dyn TableLike, at(t.span()))).collect(),
                    Item::Value(Value::Array(a)) => a
                        .iter()
                        .map(|v| v.as_inline_table().map(|t| (t as &dyn TableLike, at(v.span()))).ok_or_else(|| PolicyError::new(at(v.span()), "bridge: every element must be a table")))
                        .collect::<Result<_, _>>()?,
                    _ => return Err(PolicyError::new(line, "bridge must be [[bridge]] tables")),
                };
                let mut ids = BTreeSet::new();
                for (t, tline) in tables {
                    let b = parse_bridge(t, tline, &at)?;
                    if !ids.insert(b.id.clone()) {
                        return Err(PolicyError::new(tline, format!("duplicate bridge id {:?}", b.id)));
                    }
                    cfg.bridges.push(b);
                }
            }
            "push" => {
                let t = item.as_table_like().ok_or_else(|| PolicyError::new(line, "push must be a table of node = [dirs]"))?;
                for (node, v) in t.iter() {
                    let l = at(v.span().or_else(|| t.key(node).and_then(|k| k.span())));
                    if !node_name_valid(node) {
                        return Err(PolicyError::new(l, format!("push: bad node {node:?}")));
                    }
                    let arr = v.as_array().ok_or_else(|| PolicyError::new(l, format!("push.{node} must be an array of paths")))?;
                    let mut dirs = vec![];
                    for d in arr.iter() {
                        let s = d.as_str().filter(|s| !s.is_empty()).ok_or_else(|| PolicyError::new(at(d.span()), format!("push.{node}: every element must be a non-empty path")))?;
                        dirs.push(expand_tilde(s));
                    }
                    cfg.push.insert(node.to_owned(), dirs);
                }
            }
            "builtin" => {
                let t = item.as_table_like().ok_or_else(|| PolicyError::new(line, "builtin must be a table, e.g. builtin = { agents = false }"))?;
                for (k, v) in t.iter() {
                    let l = at(v.span().or_else(|| t.key(k).and_then(|k| k.span())));
                    match k {
                        "agents" => cfg.builtin.agents = v.as_bool().ok_or_else(|| PolicyError::new(l, "builtin.agents must be true or false"))?,
                        k => return Err(PolicyError::new(l, format!("unknown builtin {k:?} (want agents)"))),
                    }
                }
            }
            k => return Err(PolicyError::new(at(kspan), format!("unknown key {k:?} (want allow, bridge, builtin or push)"))),
        }
    }
    Ok(cfg)
}

fn parse_bridge(t: &dyn TableLike, tline: usize, at: &dyn Fn(Option<Range<usize>>) -> usize) -> Result<BridgeSpec, PolicyError> {
    let (mut id, mut from, mut to) = (None, None, None);
    for (k, v) in t.iter() {
        let l = at(v.span().or_else(|| t.key(k).and_then(|k| k.span()))).max(tline);
        let s = || v.as_str().map(str::to_owned).ok_or_else(|| PolicyError::new(l, format!("bridge.{k} must be a string")));
        match k {
            "id" => {
                let s = s()?;
                if !node_name_valid(&s) {
                    return Err(PolicyError::new(l, format!("bad bridge id {s:?}")));
                }
                id = Some(s);
            }
            "from" => from = Some(parse_endpoint(&s()?).map_err(|m| PolicyError::new(l, format!("bridge.from: {m}")))?),
            "to" => to = Some(parse_endpoint(&s()?).map_err(|m| PolicyError::new(l, format!("bridge.to: {m}")))?),
            k => return Err(PolicyError::new(l, format!("unknown bridge key {k:?} (want id, from, to)"))),
        }
    }
    let ((from_node, from_port), (to_node, to_port)) = match (from, to) {
        (Some(f), Some(t)) => (f, t),
        _ => return Err(PolicyError::new(tline, "bridge needs from and to")),
    };
    let mut b = BridgeSpec { id: String::new(), from_node, from_port, to_node, to_port };
    b.id = id.unwrap_or_else(|| b.default_id());
    Ok(b)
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

fn read_text(path: &Path) -> Result<String, PolicyError> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(PolicyError::new(0, format!("{}: {e}", path.display()))),
    }
}

/// Read and parse; a missing file is an empty config (deny all).
pub fn load(path: &Path) -> Result<RelayConfig, PolicyError> { parse(&read_text(path)?) }

/// Run `f` on the document; if the text changed and still parses, write it atomically.
fn edit(path: &Path, f: impl FnOnce(&mut DocumentMut) -> Result<(), PolicyError>) -> Result<bool, PolicyError> {
    let old = read_text(path)?;
    parse(&old)?; // never rewrite a file that is already broken
    let mut doc: DocumentMut = old.parse().map_err(|e: toml_edit::TomlError| PolicyError::new(0, e.to_string()))?;
    f(&mut doc)?;
    let new = doc.to_string();
    if new == old {
        return Ok(false);
    }
    parse(&new)?;
    write_atomic(path, &new).map_err(|e| PolicyError::new(0, format!("{}: {e}", path.display())))?;
    Ok(true)
}

/// Parent dir created if missing; tmp file (0600, or the old file's mode) + fsync + rename.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mode = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "relay.toml".into());
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Add (`add`) or remove an exact rule in `allow`, keeping comments. `true` = the file changed.
/// Rules compare by their canonical spelling (`a -> b cap, cap`), which is also what is written.
pub fn edit_allow(path: &Path, rule: &str, add: bool) -> Result<bool, PolicyError> {
    let want = canonical(&parse_rule(rule).map_err(|m| PolicyError::new(0, m))?);
    edit(path, |doc| {
        if !doc.contains_key("allow") {
            if !add {
                return Ok(());
            }
            // Keep `allow` above any [table] header so it stays a root key.
            doc.insert("allow", toml_edit::value(toml_edit::Array::new()));
        }
        let arr = doc["allow"].as_array_mut().ok_or_else(|| PolicyError::new(0, "allow must be an array of strings"))?;
        let pos = arr.iter().position(|v| v.as_str().and_then(|s| parse_rule(s).ok()).is_some_and(|r| canonical(&r) == want));
        match (pos, add) {
            (Some(_), true) | (None, false) => {}
            (None, true) => {
                // Multi-line arrays: indent the new line like the last one.
                let prefix = arr.iter().last().and_then(|v| v.decor().prefix()).and_then(|p| p.as_str()).filter(|p| p.contains('\n')).map(|p| {
                    let indent = p.rsplit('\n').next().unwrap_or("");
                    format!("\n{indent}")
                });
                arr.push(want.as_str());
                if let (Some(p), Some(v)) = (prefix, arr.iter_mut().last()) {
                    v.decor_mut().set_prefix(p);
                }
            }
            (Some(i), false) => {
                remove_keep_comments(arr, i);
                if arr.is_empty() {
                    arr.set_trailing_comma(false);
                }
            }
        }
        Ok(())
    })
}

/// Remove `arr[i]`; comments in its prefix move to whatever follows it.
fn remove_keep_comments(arr: &mut toml_edit::Array, i: usize) {
    let keep = arr.get(i).and_then(|v| v.decor().prefix()).and_then(|p| p.as_str()).filter(|p| p.contains('#')).map(str::to_owned);
    arr.remove(i);
    let Some(keep) = keep else { return };
    let keep = keep.trim_end_matches([' ', '\t']);
    match arr.get_mut(i) {
        Some(next) => {
            let rest = next.decor().prefix().and_then(|p| p.as_str()).unwrap_or("").trim_start_matches([' ', '\t']).to_owned();
            next.decor_mut().set_prefix(format!("{keep}{}", if rest.starts_with('\n') { rest } else { format!("\n{rest}") }));
        }
        None => {
            let trail = arr.trailing().as_str().unwrap_or("").to_owned();
            arr.set_trailing(format!("{keep}{trail}"));
        }
    }
}

/// Add `spec` and/or remove the bridge with id `remove_id`. `true` = the file changed.
/// Removal runs first, so `remove_id == spec.id` replaces a bridge. Adding an id that
/// already exists is a no-op when the endpoints match and an error otherwise.
/// An empty `spec.id` means the default id (and no `id` key is written).
pub fn edit_bridge(path: &Path, spec: Option<&BridgeSpec>, remove_id: Option<&str>) -> Result<bool, PolicyError> {
    let spec = match spec {
        Some(s) => {
            let mut s = s.clone();
            for (n, p) in [(&s.from_node, s.from_port), (&s.to_node, s.to_port)] {
                if !node_name_valid(n) || p == 0 {
                    return Err(PolicyError::new(0, format!("bad bridge endpoint {n}:{p}")));
                }
            }
            if s.id.is_empty() {
                s.id = s.default_id();
            } else if !node_name_valid(&s.id) {
                return Err(PolicyError::new(0, format!("bad bridge id {:?}", s.id)));
            }
            Some(s)
        }
        None => None,
    };
    edit(path, |doc| {
        let ids = |doc: &DocumentMut| -> Vec<BridgeSpec> {
            // `edit` checked the file parses, so this is the parsed bridge list in order.
            parse(&doc.to_string()).map(|c| c.bridges).unwrap_or_default()
        };
        if doc.get("bridge").is_some_and(|b| !b.is_array_of_tables()) {
            return Err(PolicyError::new(0, "bridge must be [[bridge]] tables to edit"));
        }
        if let Some(rid) = remove_id {
            let list = ids(doc);
            if let Some(i) = list.iter().position(|b| b.id == rid) {
                let aot = doc["bridge"].as_array_of_tables_mut().expect("checked above");
                aot.remove(i);
                if aot.is_empty() {
                    doc.remove("bridge");
                }
            }
        }
        if let Some(s) = &spec {
            if let Some(old) = ids(doc).into_iter().find(|b| b.id == s.id) {
                return if old == *s { Ok(()) } else { Err(PolicyError::new(0, format!("bridge id {:?} already exists", s.id))) };
            }
            let mut t = Table::new();
            if s.id != s.default_id() {
                t.insert("id", toml_edit::value(s.id.as_str()));
            }
            t.insert("from", toml_edit::value(format!("{}:{}", s.from_node, s.from_port)));
            t.insert("to", toml_edit::value(format!("{}:{}", s.to_node, s.to_port)));
            if !doc.contains_key("bridge") {
                doc.insert("bridge", Item::ArrayOfTables(ArrayOfTables::new()));
            }
            doc["bridge"].as_array_of_tables_mut().expect("checked above").push(t);
        }
        Ok(())
    })
}

/// Same dir? Exact after `~` expansion, else both canonicalize to the same path.
fn same_dir(entry: &str, dir: &Path) -> bool {
    let e = expand_tilde(entry);
    e == dir || matches!((e.canonicalize(), dir.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Add `add` to and/or remove `remove` from `[push] <node>`, keeping comments. `true` =
/// the file changed. Removal runs first; adding a dir already listed is a no-op; removing
/// the last dir drops the node key, and an emptied `[push]` table goes too. `add` is
/// written as given (callers pass an absolute path); `remove` matches an entry after `~`
/// expansion or when both canonicalize to the same dir. Works on `[push]`, dotted
/// `push.node` and inline `push = {..}` forms; multi-line arrays keep their indent.
pub fn edit_push(path: &Path, node: &str, add: Option<&Path>, remove: Option<&Path>) -> Result<bool, PolicyError> {
    if !node_name_valid(node) {
        return Err(PolicyError::new(0, format!("push: bad node {node:?}")));
    }
    let add = match add {
        Some(p) => Some(p.to_str().filter(|s| !s.is_empty()).ok_or_else(|| PolicyError::new(0, format!("push: bad path {}", p.display())))?.to_owned()),
        None => None,
    };
    edit(path, |doc| {
        if let Some(rm) = remove {
            let Some(t) = doc.get_mut("push").and_then(Item::as_table_like_mut) else { return push_add(doc, node, add.as_deref()) };
            if let Some(arr) = t.get_mut(node).and_then(Item::as_array_mut) {
                loop {
                    let hit = arr.iter().position(|v| v.as_str().is_some_and(|s| same_dir(s, rm)));
                    let Some(i) = hit else { break };
                    remove_keep_comments(arr, i);
                }
                if arr.is_empty() {
                    t.remove(node);
                }
            }
            if t.is_empty() {
                doc.remove("push");
            }
        }
        push_add(doc, node, add.as_deref())
    })
}

fn push_add(doc: &mut DocumentMut, node: &str, add: Option<&str>) -> Result<(), PolicyError> {
    let Some(add) = add else { return Ok(()) };
    if !doc.contains_key("push") {
        doc.insert("push", Item::Table(Table::new()));
    }
    let t = doc["push"].as_table_like_mut().ok_or_else(|| PolicyError::new(0, "push must be a table of node = [dirs]"))?;
    if t.get(node).is_none() {
        t.insert(node, toml_edit::value(toml_edit::Array::new()));
    }
    let arr = t.get_mut(node).and_then(Item::as_array_mut).ok_or_else(|| PolicyError::new(0, format!("push.{node} must be an array of paths")))?;
    if arr.iter().any(|v| v.as_str().is_some_and(|s| expand_tilde(s) == Path::new(add))) {
        return Ok(());
    }
    let prefix = arr.iter().last().and_then(|v| v.decor().prefix()).and_then(|p| p.as_str()).filter(|p| p.contains('\n')).map(|p| format!("\n{}", p.rsplit('\n').next().unwrap_or("")));
    arr.push(add);
    if let (Some(p), Some(v)) = (prefix, arr.iter_mut().last()) {
        v.decor_mut().set_prefix(p);
    }
    Ok(())
}
