//! app.toml parse + validate; plugin.toml loads as a one-role app (CONTRACTS
//! §0.9, §7.1, §7.3, §8.3, §9.3.2; bead f03).
//!
//! [`AppManifest::parse`] runs, in order: the size limit, the TOML syntax, the
//! unknown-key check (every known section, so a typo never silently drops a
//! grant), the typed serde parse, then every validation rule of
//! [`AppManifest::validate`]. Each problem is a [`Diag`] with the 1-based
//! line/col of the offending key or value (spans from `toml::Spanned`).
//! `validate()` on a value built in code runs the same rules with no positions.

use std::{collections::BTreeSet, path::Path};

use mmux_proto::relay::{pattern_valid, topic_matches, topic_valid};

use crate::{
    error::Diag,
    types::{AppManifest, CommandDecl, ConfigField, ConfigType, Grant, Health, PanelDecl, Place, Role, Runtime, Service},
};

/// Max manifest size.
pub const MAX_MANIFEST: usize = 64 * 1024;
/// `app.toml`.
pub const APP_TOML: &str = "app.toml";
/// `plugin.toml`.
pub const PLUGIN_TOML: &str = "plugin.toml";
/// Max roles per app.
pub const MAX_ROLES: usize = 16;
/// Max `[talk]` rules per app.
pub const MAX_TALK_RULES: usize = 64;
/// Max `[config]` fields per app.
pub const MAX_CONFIG_FIELDS: usize = 64;
/// `failover_after` default.
pub const DEFAULT_FAILOVER_AFTER_MS: u64 = 120_000;
/// The role a plugin.toml becomes.
pub const PLUGIN_ROLE: &str = "main";
/// Panel kinds: `web` plus the declared view kinds.
pub const PANEL_KINDS: &[&str] = &["web", "tree", "list", "table", "markdown", "form"];
/// Minimum `[ui] status.every`.
pub const MIN_STATUS_EVERY_MS: u64 = 5_000;

impl AppManifest {
    /// Parse and validate app.toml text. Every diagnostic carries the
    /// line/col of the key or value it is about (sorted by position).
    pub fn parse(text: &str) -> Result<AppManifest, Vec<Diag>> {
        if text.len() > MAX_MANIFEST {
            return Err(vec![Diag::whole(format!("manifest is {} bytes (max {MAX_MANIFEST})", text.len()))]);
        }
        let tree: tree::Node = toml::from_str(text).map_err(|e| vec![Diag::from_toml(text, &e)])?;
        let mut cx = Cx { text: Some(text), tree: Some(&tree), diags: Vec::new() };
        unknown_keys(&mut cx, &tree);
        let m: AppManifest = match toml::from_str(text) {
            Ok(m) => m,
            Err(e) => {
                cx.diags.push(Diag::from_toml(text, &e));
                return Err(cx.finish());
            }
        };
        check(&mut cx, &m);
        if cx.diags.is_empty() {
            Ok(m)
        } else {
            Err(cx.finish())
        }
    }

    /// Read `<dir>/app.toml` and [`AppManifest::parse`] it.
    pub fn load(dir: &Path) -> Result<AppManifest, Vec<Diag>> {
        let path = dir.join(APP_TOML);
        let text = read_capped(&path)?;
        Self::parse(&text)
    }

    /// A plugin.toml as a one-role app: role `main`, `place = {every = true}`,
    /// `runtime = plugin` (or `wasm`), `serve` = `[bus] serve`, `on` =
    /// `signal:` activations, grants from permissions, contributes kept as
    /// `[ui] commands` (topic = command id) and panels (declared views).
    pub fn from_plugin(m: &mmux_plugin_host::manifest::Manifest) -> AppManifest {
        use mmux_plugin_host::manifest::Runtime as PluginRuntime;
        let mut grants: Vec<Grant> = Vec::new();
        for p in &m.permissions {
            // bus.publish needs no grant (talk rules decide); git.write has no
            // fleet grant: the plugin host keeps enforcing plugin.toml itself.
            let g = match p.as_str() {
                "pane.read" => Grant::PaneRead,
                "pane.write" => Grant::PaneWrite,
                "pane.spawn" => Grant::PaneSpawn,
                "fs.read" | "git.read" => Grant::FsRead,
                "net" => Grant::Net,
                _ => continue,
            };
            if !grants.contains(&g) {
                grants.push(g);
            }
        }
        let role = Role {
            place: Place { every: true, ..Place::default() },
            service: Service {
                exec: m.exec.clone(),
                runtime: if m.runtime == PluginRuntime::Wasm { Runtime::Wasm } else { Runtime::Plugin },
                limits: crate::types::Limits { memory_mb: m.limits.memory_mb, cpu_secs: m.limits.cpu_secs, nofile: None },
                ..Service::default()
            },
            serve: m.serve_patterns(),
            on: m.signal_patterns(),
            grants,
            ..Role::default()
        };
        let mut app = AppManifest {
            name: m.name.clone(),
            version: m.version.clone(),
            description: m.description.clone(),
            ..AppManifest::default()
        };
        app.roles.insert(PLUGIN_ROLE.to_owned(), role);
        app.ui.commands = m.contributes.commands.iter().map(|c| CommandDecl { title: c.title.clone(), topic: c.id.clone(), role: Some(PLUGIN_ROLE.to_owned()) }).collect();
        app.ui.panel = m
            .contributes
            .views
            .iter()
            .map(|v| PanelDecl {
                id: v.id.clone(),
                kind: serde_json::to_value(v.kind).ok().and_then(|k| k.as_str().map(str::to_owned)).unwrap_or_default(),
                entry: None,
                where_: Some(v.location.clone()),
                title: Some(v.title.clone()),
            })
            .collect();
        app
    }

    /// Every validation rule of f03 (no positions: line/col 0); `Ok` = valid.
    pub fn validate(&self) -> Result<(), Vec<Diag>> {
        let mut cx = Cx { text: None, tree: None, diags: Vec::new() };
        check(&mut cx, self);
        if cx.diags.is_empty() {
            Ok(())
        } else {
            Err(cx.finish())
        }
    }
}

/// `<dir>/app.toml`, else `<dir>/plugin.toml` via [`AppManifest::from_plugin`]
/// (validated as an app too).
pub fn load_any(dir: &Path) -> Result<AppManifest, Vec<Diag>> {
    if dir.join(APP_TOML).is_file() {
        return AppManifest::load(dir);
    }
    let path = dir.join(PLUGIN_TOML);
    if !path.is_file() {
        return Err(vec![Diag::whole(format!("{}: no {APP_TOML} or {PLUGIN_TOML}", dir.display()))]);
    }
    let text = read_capped(&path)?;
    let pm: mmux_plugin_host::manifest::Manifest = toml::from_str(&text).map_err(|e| vec![Diag::from_toml(&text, &e)])?;
    pm.validate().map_err(|e| vec![Diag::whole(format!("{PLUGIN_TOML}: {e}"))])?;
    let app = AppManifest::from_plugin(&pm);
    app.validate()?;
    Ok(app)
}

/// App / role name: `[a-z][a-z0-9-]{0,31}`.
pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 32 && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Queue / KV / stream names: `[a-z0-9_-]{1,32}`.
pub fn valid_store_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

/// `"500ms"`, `"90s"`, `"2m"`, `"1h"` → milliseconds (> 0). A unit is required.
pub fn parse_duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let mul = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(mul).filter(|&ms| ms > 0)
}

/// `[blobs] quota_mb` when unset (per machine).
pub const BLOB_DEFAULT_QUOTA_MB: u64 = 256;
/// `[blobs] ttl` when unset.
pub const BLOB_DEFAULT_TTL: &str = "7d";
/// The largest `quota_mb` a manifest may ask for (each machine also caps it, daemon.toml).
pub const BLOB_MAX_QUOTA_MB: u64 = 1 << 20;
/// The longest `ttl` a manifest may ask for.
pub const BLOB_MAX_TTL_MS: u64 = 365 * 86_400_000;

/// A blob ttl: [`parse_duration_ms`] plus days (`"7d"`), at least one minute.
pub fn blob_ttl_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let ms = match s.strip_suffix('d') {
        Some(n) => n.parse::<u64>().ok()?.checked_mul(86_400_000)?,
        None => parse_duration_ms(s)?,
    };
    (60_000..=BLOB_MAX_TTL_MS).contains(&ms).then_some(ms)
}

impl AppManifest {
    /// Whether any role holds the `blobs` grant.
    pub fn uses_blobs(&self) -> bool { self.roles.values().any(|r| r.grants.contains(&Grant::Blobs)) }

    /// `(quota_mb, ttl_ms)` this app asks for (defaults filled in; before a machine's ceilings).
    pub fn blob_limits(&self) -> (u64, u64) {
        let d = self.blobs.clone().unwrap_or_default();
        let quota = d.quota_mb.unwrap_or(BLOB_DEFAULT_QUOTA_MB);
        let ttl = d.ttl.as_deref().and_then(blob_ttl_ms).unwrap_or_else(|| blob_ttl_ms(BLOB_DEFAULT_TTL).unwrap_or(7 * 86_400_000));
        (quota, ttl)
    }
}

/// `7d`, `12h`, `30m`: a ttl in the largest whole unit.
pub fn ttl_words(ms: u64) -> String {
    for (unit, n) in [("d", 86_400_000), ("h", 3_600_000), ("m", 60_000), ("s", 1_000)] {
        if ms >= n && ms % n == 0 {
            return format!("{}{unit}", ms / n);
        }
    }
    format!("{ms}ms")
}

fn check_blobs(cx: &mut Cx, m: &AppManifest) {
    let Some(b) = &m.blobs else { return };
    if let Some(q) = b.quota_mb {
        if q == 0 || q > BLOB_MAX_QUOTA_MB {
            cx.err(&[K("blobs"), K("quota_mb")], At::Val, format!("blobs.quota_mb = {q}: want 1..={BLOB_MAX_QUOTA_MB}"));
        }
    }
    if let Some(t) = &b.ttl {
        if blob_ttl_ms(t).is_none() {
            cx.err(&[K("blobs"), K("ttl")], At::Val, format!("blobs.ttl = {t:?}: want a duration from 1m to 365d (\"30m\", \"12h\", \"7d\")"));
        }
    }
    if !m.uses_blobs() {
        cx.err(&[K("blobs")], At::Key, "[blobs] but no role has grants = [\"blobs\"]");
    }
}

/// A role's `failover_after` in ms (default 120 s; an unparsable value is a
/// validation error, here also the default).
pub fn failover_after_ms(role: &Role) -> u64 { role.failover_after.as_deref().and_then(parse_duration_ms).unwrap_or(DEFAULT_FAILOVER_AFTER_MS) }

fn read_capped(path: &Path) -> Result<String, Vec<Diag>> {
    let meta = std::fs::metadata(path).map_err(|e| vec![Diag::whole(format!("{}: {e}", path.display()))])?;
    if meta.len() > MAX_MANIFEST as u64 {
        return Err(vec![Diag::whole(format!("{}: manifest is {} bytes (max {MAX_MANIFEST})", path.display(), meta.len()))]);
    }
    std::fs::read_to_string(path).map_err(|e| vec![Diag::whole(format!("{}: {e}", path.display()))])
}

// ------------------------------------------------------------------ spans

/// A spanned TOML tree: just enough structure to find keys and values.
///
/// Speaks serde_spanned's private protocol (what `toml::Spanned` asks the
/// deserializer for) by hand, because toml has no span for implicit tables
/// (`roles` in `[roles.server]`), where `toml::Spanned` would fail.
mod tree {
    use std::{fmt, ops::Range};

    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

    const SPANNED: &str = "$__serde_spanned_private_Spanned";
    const START: &str = "$__serde_spanned_private_start";
    const END: &str = "$__serde_spanned_private_end";
    const VALUE: &str = "$__serde_spanned_private_value";
    const FIELDS: &[&str] = &[START, END, VALUE];

    pub(super) enum Node {
        Table(Vec<(Key, Item)>),
        Array(Vec<Item>),
        Leaf,
    }

    /// A value and its span, when toml has one.
    pub(super) struct Item {
        pub(super) span: Option<Range<usize>>,
        pub(super) node: Node,
    }

    /// A table key and its span, when toml has one.
    pub(super) struct Key {
        pub(super) name: String,
        pub(super) span: Option<Range<usize>>,
    }

    impl Key {
        /// The key's start, else its value's.
        pub(super) fn start(&self, val: &Item) -> Option<usize> { self.span.as_ref().or(val.span.as_ref()).map(|s| s.start) }
    }

    impl<'de> Deserialize<'de> for Key {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { d.deserialize_struct(SPANNED, FIELDS, KeyV) }
    }

    struct KeyV;

    impl<'de> Visitor<'de> for KeyV {
        type Value = Key;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a TOML key") }
        fn visit_str<E>(self, s: &str) -> Result<Key, E> { Ok(Key { name: s.to_owned(), span: None }) }
        fn visit_string<E>(self, s: String) -> Result<Key, E> { Ok(Key { name: s, span: None }) }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Key, A::Error> {
            let (mut start, mut end, mut name) = (None, None, None);
            while let Some(k) = m.next_key::<String>()? {
                match k.as_str() {
                    START => start = Some(m.next_value::<usize>()?),
                    END => end = Some(m.next_value::<usize>()?),
                    _ => name = Some(m.next_value::<String>()?),
                }
            }
            let name = name.ok_or_else(|| serde::de::Error::missing_field(VALUE))?;
            Ok(Key { name, span: start.zip(end).map(|(s, e)| s..e) })
        }
    }

    impl<'de> Deserialize<'de> for Item {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { d.deserialize_struct(SPANNED, FIELDS, ItemV) }
    }

    struct ItemV;

    impl<'de> Visitor<'de> for ItemV {
        type Value = Item;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a TOML value") }
        fn visit_bool<E>(self, _: bool) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_i64<E>(self, _: i64) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_u64<E>(self, _: u64) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_f64<E>(self, _: f64) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_str<E>(self, _: &str) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_string<E>(self, _: String) -> Result<Item, E> { Ok(Item { span: None, node: Node::Leaf }) }
        fn visit_seq<A: SeqAccess<'de>>(self, s: A) -> Result<Item, A::Error> { Ok(Item { span: None, node: V.visit_seq(s)? }) }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Item, A::Error> {
            let Some(first) = m.next_key::<Key>()? else { return Ok(Item { span: None, node: Node::Table(Vec::new()) }) };
            if first.name != START {
                // a table without a span: `first` is its first key
                return Ok(Item { span: None, node: table(Some(first), m)? });
            }
            let start = m.next_value::<usize>()?;
            let (mut end, mut node) = (start, Node::Leaf);
            while let Some(k) = m.next_key::<String>()? {
                if k == END {
                    end = m.next_value::<usize>()?;
                } else {
                    node = m.next_value::<Node>()?;
                }
            }
            Ok(Item { span: Some(start..end), node })
        }
    }

    impl<'de> Deserialize<'de> for Node {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> { d.deserialize_any(V) }
    }

    struct V;

    impl<'de> Visitor<'de> for V {
        type Value = Node;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a TOML value") }
        fn visit_bool<E>(self, _: bool) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_i64<E>(self, _: i64) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_u64<E>(self, _: u64) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_f64<E>(self, _: f64) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_str<E>(self, _: &str) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_string<E>(self, _: String) -> Result<Node, E> { Ok(Node::Leaf) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Node, A::Error> {
            let mut v = Vec::new();
            while let Some(x) = s.next_element()? {
                v.push(x);
            }
            Ok(Node::Array(v))
        }
        fn visit_map<A: MapAccess<'de>>(self, m: A) -> Result<Node, A::Error> { table(None, m) }
    }

    fn table<'de, A: MapAccess<'de>>(first: Option<Key>, mut m: A) -> Result<Node, A::Error> {
        let mut v = Vec::new();
        let mut next = first;
        if next.is_none() {
            next = m.next_key::<Key>()?;
        }
        while let Some(k) = next {
            // a datetime arrives as a one-key map: not a table
            if k.name.starts_with("$__toml_private") {
                let _ = m.next_value::<serde::de::IgnoredAny>()?;
                return Ok(Node::Leaf);
            }
            let val = m.next_value::<Item>()?;
            v.push((k, val));
            next = m.next_key::<Key>()?;
        }
        Ok(Node::Table(v))
    }

    impl Node {
        pub(super) fn entries(&self) -> &[(Key, Item)] {
            match self {
                Node::Table(e) => e,
                _ => &[],
            }
        }
    }
}

use tree::Node;

/// One step of a path into the manifest.
#[derive(Clone, Copy)]
enum P<'a> {
    K(&'a str),
    I(usize),
}
use P::{I, K};

/// Where a diagnostic points: the value at a path, or the key naming it.
#[derive(Clone, Copy, PartialEq)]
enum At {
    Val,
    Key,
}

struct Cx<'a> {
    text: Option<&'a str>,
    tree: Option<&'a Node>,
    diags: Vec<Diag>,
}

impl Cx<'_> {
    /// Byte offset of `path` (the deepest prefix that exists).
    fn offset(&self, path: &[P], at: At) -> Option<usize> {
        let mut cur = self.tree?;
        let mut best = None;
        for (i, seg) in path.iter().enumerate() {
            let last = i + 1 == path.len();
            match (*seg, cur) {
                (K(k), Node::Table(entries)) => {
                    let Some((key, val)) = entries.iter().find(|(key, _)| key.name == k) else { return best };
                    let pos = if last && at == At::Val { val.span.as_ref().map(|s| s.start).or(key.start(val)) } else { key.start(val) };
                    best = pos.or(best);
                    cur = &val.node;
                }
                (I(n), Node::Array(items)) => {
                    let Some(item) = items.get(n) else { return best };
                    best = item.span.as_ref().map(|s| s.start).or(best);
                    cur = &item.node;
                }
                // `panel = {…}`: one table stands for a one-item array
                (I(0), Node::Table(_)) => {}
                _ => return best,
            }
        }
        best
    }

    fn err(&mut self, path: &[P], at: At, msg: impl Into<String>) {
        let d = match (self.text, self.offset(path, at)) {
            (Some(text), Some(off)) => Diag::at(text, off, msg),
            _ => Diag::whole(msg),
        };
        self.diags.push(d);
    }

    fn finish(mut self) -> Vec<Diag> {
        self.diags.sort();
        self.diags.dedup();
        self.diags
    }
}

// ------------------------------------------------------------------ unknown keys

const TOP_KEYS: &[&str] = &["name", "version", "description", "roles", "talk", "network", "ui", "config", "secrets", "driver", "commands", "blobs"]; // f63: commands; blobs (§16)
const BLOBS_KEYS: &[&str] = &["quota_mb", "ttl"];
const ROLE_KEYS: &[&str] = &["place", "service", "serve", "on", "queue", "kv", "grants", "exposes", "streams", "failover", "failover_after", "agent_tools", "schedule", "run"]; // f52: agent_tools; jobs: schedule, run
const PLACE_KEYS: &[&str] = &["count", "every", "where", "prefer"];
const SERVICE_KEYS: &[&str] = &["exec", "restart", "health", "env", "limits", "runtime"];
const LIMITS_KEYS: &[&str] = &["memory_mb", "cpu_secs", "nofile"];
const SCHEDULE_KEYS: &[&str] = &["cron", "tz", "jitter", "catch_up", "overlap", "timeout"];
const RUN_KEYS: &[&str] = &["exec", "env", "limits"];
const NETWORK_KEYS: &[&str] = &["needs"];
const UI_KEYS: &[&str] = &["panel", "status", "commands", "badges", "notifications"];
const PANEL_KEYS: &[&str] = &["id", "kind", "entry", "where", "title"];
const STATUS_KEYS: &[&str] = &["command", "role", "every"];
const COMMAND_KEYS: &[&str] = &["title", "topic", "role"];
const CONFIG_KEYS: &[&str] = &["type", "default", "per_machine", "min", "max", "enum", "description"];
const SECRET_KEYS: &[&str] = &["name", "roles", "persist"];
const DRIVER_KEYS: &[&str] = &["name", "exec", "sha256"];
const AGENT_TOOL_KEYS: &[&str] = &["name", "description"]; // f52

fn unknown_keys(cx: &mut Cx, root: &Node) {
    keys_in(cx, root, TOP_KEYS, "the top level");
    for (k, v) in root.entries() {
        let v = &v.node;
        match k.name.as_str() {
            "roles" => {
                for (r, role) in v.entries() {
                    let role = &role.node;
                    keys_in(cx, role, ROLE_KEYS, &format!("[roles.{}]", r.name));
                    for (k2, v2) in role.entries() {
                        let v2 = &v2.node;
                        match k2.name.as_str() {
                            "place" => keys_in(cx, v2, PLACE_KEYS, &format!("roles.{}.place", r.name)),
                            "agent_tools" => array_keys(cx, v2, AGENT_TOOL_KEYS, &format!("[[roles.{}.agent_tools]]", r.name)), // f52
                            "service" => {
                                keys_in(cx, v2, SERVICE_KEYS, &format!("roles.{}.service", r.name));
                                if let Some((_, l)) = v2.entries().iter().find(|(k3, _)| k3.name == "limits") {
                                    keys_in(cx, &l.node, LIMITS_KEYS, &format!("roles.{}.service.limits", r.name));
                                }
                            }
                            "schedule" => keys_in(cx, v2, SCHEDULE_KEYS, &format!("roles.{}.schedule", r.name)),
                            "run" => {
                                keys_in(cx, v2, RUN_KEYS, &format!("roles.{}.run", r.name));
                                if let Some((_, l)) = v2.entries().iter().find(|(k3, _)| k3.name == "limits") {
                                    keys_in(cx, &l.node, LIMITS_KEYS, &format!("roles.{}.run.limits", r.name));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "network" => keys_in(cx, v, NETWORK_KEYS, "[network]"),
            "blobs" => keys_in(cx, v, BLOBS_KEYS, "[blobs]"),
            "ui" => {
                keys_in(cx, v, UI_KEYS, "[ui]");
                for (k2, v2) in v.entries() {
                    match (k2.name.as_str(), &v2.node) {
                        ("panel", Node::Array(items)) => items.iter().for_each(|p| keys_in(cx, &p.node, PANEL_KEYS, "ui.panel")),
                        ("panel", t) => keys_in(cx, t, PANEL_KEYS, "ui.panel"),
                        ("status", t) => keys_in(cx, t, STATUS_KEYS, "ui.status"),
                        ("commands", Node::Array(items)) => items.iter().for_each(|c| keys_in(cx, &c.node, COMMAND_KEYS, "ui.commands")),
                        _ => {}
                    }
                }
            }
            "config" => {
                for (f, field) in v.entries() {
                    keys_in(cx, &field.node, CONFIG_KEYS, &format!("config.{}", f.name));
                }
            }
            "secrets" => array_keys(cx, v, SECRET_KEYS, "[[secrets]]"),
            "driver" => array_keys(cx, v, DRIVER_KEYS, "[[driver]]"),
            "commands" => { array_keys(cx, v, crate::commands::DECL_KEYS, "[[commands]]"); if let Node::Array(items) = v { items.iter().flat_map(|c| c.node.entries()).filter(|(k, _)| k.name == "args").for_each(|(_, a)| array_keys(cx, &a.node, crate::commands::ARG_KEYS, "[[commands]] args")); } } // f63
            _ => {}
        }
    }
}

fn array_keys(cx: &mut Cx, v: &Node, known: &[&str], what: &str) {
    if let Node::Array(items) = v {
        items.iter().for_each(|x| keys_in(cx, &x.node, known, what));
    }
}

fn keys_in(cx: &mut Cx, table: &Node, known: &[&str], what: &str) {
    for (k, v) in table.entries() {
        let k_str = &k.name;
        if known.contains(&k_str.as_str()) {
            continue;
        }
        let hint = known.iter().filter(|c| edit_distance(c, k_str) <= 2).min_by_key(|c| edit_distance(c, k_str));
        let msg = match hint {
            Some(h) => format!("unknown key `{k_str}` in {what} (did you mean `{h}`?)"),
            None => format!("unknown key `{k_str}` in {what} (known: {})", known.join(", ")),
        };
        match (cx.text, k.start(v)) {
            (Some(text), Some(off)) => cx.diags.push(Diag::at(text, off, msg)),
            _ => cx.diags.push(Diag::whole(msg)),
        }
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

// ------------------------------------------------------------------ rules

fn reserved(p: &str) -> bool { mmux_proto::fleet::is_reserved(p) }

/// A serve/on/talk topic pattern: the bus grammar, not under `mmux.`.
fn check_pattern(cx: &mut Cx, path: &[P], p: &str, what: &str) {
    if !pattern_valid(p) {
        cx.err(path, At::Val, format!("bad {what} pattern `{p}` (want dotted [a-z0-9_-] segments, `*`, final `**`)"));
    } else if reserved(p) {
        cx.err(path, At::Val, format!("{what} pattern `{p}` is reserved: `mmux.*` belongs to built-in fleet services"));
    }
}

fn check_topic(cx: &mut Cx, path: &[P], t: &str, what: &str) {
    if !topic_valid(t) {
        cx.err(path, At::Val, format!("bad {what} topic `{t}` (want dotted [a-z0-9_-] segments)"));
    } else if reserved(t) {
        cx.err(path, At::Val, format!("{what} topic `{t}` is reserved: `mmux.*` belongs to built-in fleet services"));
    }
}

/// `label:x`, `os:linux|macos`, `arch:arm64|x86_64`, `fabric:<name>`,
/// `node:<name>`, `role:<r>`, `gpu`, `power:ac`, `mem>=<GiB>`, `!` prefix.
/// (Checked here, not with f06's `Selector::parse`, so manifests validate
/// without the solver.)
fn selector_error(s: &str, roles: &BTreeSet<&str>) -> Option<String> {
    let body = s.strip_prefix('!').unwrap_or(s);
    if body == "gpu" {
        return None;
    }
    if let Some(n) = body.strip_prefix("mem>=") {
        return match n.parse::<u64>() {
            Ok(_) => None,
            Err(_) => Some(format!("bad selector `{s}`: mem>= wants whole GiB")),
        };
    }
    let Some((kind, val)) = body.split_once(':') else {
        return Some(format!("bad selector `{s}` (want label:|os:|arch:|fabric:|node:|role:|power:<v>, gpu, mem>=<GiB>, optional `!`)"));
    };
    if val.is_empty() {
        return Some(format!("bad selector `{s}`: empty value"));
    }
    match kind {
        "label" | "fabric" | "node" => None,
        "os" if matches!(val, "linux" | "macos") => None,
        "os" => Some(format!("bad selector `{s}`: os is linux or macos")),
        "arch" if matches!(val, "arm64" | "x86_64") => None,
        "arch" => Some(format!("bad selector `{s}`: arch is arm64 or x86_64")),
        "power" if val == "ac" => None,
        "power" => Some(format!("bad selector `{s}`: only power:ac")),
        "role" if roles.contains(val) => None,
        "role" => Some(format!("bad selector `{s}`: no role `{val}` in this app")),
        _ => Some(format!("bad selector `{s}`: unknown kind `{kind}` (want label|os|arch|fabric|node|role|gpu|power|mem>=)")),
    }
}

fn check(cx: &mut Cx, m: &AppManifest) {
    if !valid_name(&m.name) {
        cx.err(&[K("name")], At::Val, format!("bad app name `{}` (want [a-z][a-z0-9-]{{0,31}})", m.name));
    }
    if m.version.trim().is_empty() {
        cx.err(&[K("version")], At::Val, "version is empty");
    }
    let roles: BTreeSet<&str> = m.roles.keys().map(String::as_str).collect();
    if m.roles.is_empty() {
        cx.err(&[K("roles")], At::Key, "an app needs at least one [roles.<name>]");
    } else if m.roles.len() > MAX_ROLES {
        cx.err(&[K("roles")], At::Key, format!("{} roles (max {MAX_ROLES})", m.roles.len()));
    }
    let secrets: BTreeSet<&str> = m.secrets.iter().map(|s| s.name.as_str()).collect();
    let mut queues: BTreeSet<&str> = BTreeSet::new();
    let mut kv_role: Option<&str> = None;
    for (name, role) in &m.roles {
        check_role(cx, name, role, &roles, &secrets);
        if let Some(q) = &role.queue {
            if !queues.insert(q) {
                cx.err(&[K("roles"), K(name), K("queue")], At::Val, format!("queue `{q}` is hosted by two roles"));
            }
        }
        if role.kv {
            match kv_role {
                Some(other) => cx.err(&[K("roles"), K(name), K("kv")], At::Val, format!("fleet KV is already hosted by role `{other}`")),
                None => kv_role = Some(name),
            }
        }
    }
    check_talk(cx, m, &roles);
    check_ui(cx, m, &roles);
    check_config(cx, m);
    check_blobs(cx, m);
    let mut seen = BTreeSet::new();
    for (i, s) in m.secrets.iter().enumerate() {
        let p = [K("secrets"), I(i), K("name")];
        if format!("secrets:{}", s.name).parse::<Grant>().is_err() {
            cx.err(&p, At::Val, format!("bad secret name `{}` (want [A-Za-z0-9_.-]{{1,64}})", s.name));
        } else if !seen.insert(&s.name) {
            cx.err(&p, At::Val, format!("duplicate secret `{}`", s.name));
        }
        if s.roles.is_empty() {
            cx.err(&[K("secrets"), I(i)], At::Val, format!("secret `{}` names no roles", s.name));
        }
        for (j, r) in s.roles.iter().enumerate() {
            if !roles.contains(r.as_str()) {
                cx.err(&[K("secrets"), I(i), K("roles"), I(j)], At::Val, format!("secret `{}`: no role `{r}` in this app", s.name));
            }
        }
    }
    let mut seen = BTreeSet::new();
    for (i, d) in m.driver.iter().enumerate() {
        if !valid_name(&d.name) {
            cx.err(&[K("driver"), I(i), K("name")], At::Val, format!("bad driver name `{}`", d.name));
        } else if !seen.insert(&d.name) {
            cx.err(&[K("driver"), I(i), K("name")], At::Val, format!("duplicate driver `{}`", d.name));
        }
        if d.exec.is_empty() || d.exec[0].is_empty() {
            cx.err(&[K("driver"), I(i)], At::Val, format!("driver `{}` needs exec", d.name));
        }
        if d.sha256.is_empty() {
            cx.err(&[K("driver"), I(i)], At::Val, format!("driver `{}` needs sha256 (64 hex) pinning its exec", d.name));
        } else if d.sha256.len() != 64 || !d.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            cx.err(&[K("driver"), I(i), K("sha256")], At::Val, format!("driver `{}`: sha256 must be 64 hex chars", d.name));
        }
    }
}

fn check_role(cx: &mut Cx, name: &str, role: &Role, roles: &BTreeSet<&str>, secrets: &BTreeSet<&str>) {
    let rp = |rest: &'static str| [K("roles"), K(name), K(rest)];
    if !valid_name(name) {
        cx.err(&[K("roles"), K(name)], At::Key, format!("bad role name `{name}` (want [a-z][a-z0-9-]{{0,31}})"));
    }
    // place
    let place = &role.place;
    match (place.count, place.every) {
        (Some(_), true) => cx.err(&[K("roles"), K(name), K("place"), K("every")], At::Key, format!("role `{name}`: place has both count and every (pick one)")),
        (Some(0), false) => cx.err(&[K("roles"), K(name), K("place"), K("count")], At::Val, format!("role `{name}`: count must be ≥ 1")),
        (None, false) => cx.err(&rp("place"), At::Key, format!("role `{name}`: place needs count = <n> or every = true")),
        _ => {}
    }
    for (field, list) in [("where", &place.where_), ("prefer", &place.prefer)] {
        for (i, s) in list.iter().enumerate() {
            if let Some(e) = selector_error(s, roles) {
                cx.err(&[K("roles"), K(name), K("place"), K(field), I(i)], At::Val, e);
            }
        }
    }
    if role.schedule.is_some() || role.run.is_some() {
        check_job(cx, name, role);
    } else {
        check_service(cx, name, role);
    }
    check_role_rest(cx, name, role, secrets);
}

fn check_service(cx: &mut Cx, name: &str, role: &Role) {
    // service
    let svc = &role.service;
    if svc.exec.is_empty() || svc.exec[0].is_empty() {
        cx.err(&[K("roles"), K(name), K("service")], At::Key, format!("role `{name}`: service.exec must name a program (or make it a scheduled job: schedule = {{ cron = … }} + run = {{ exec = […] }})"));
    }
    match &svc.health {
        Health::Req(t) => {
            let p = [K("roles"), K(name), K("service"), K("health")];
            if !topic_valid(t) {
                cx.err(&p, At::Val, format!("role `{name}`: bad health topic `{t}`"));
            } else if !role.serve.iter().any(|s| s == t || topic_matches(s, t)) {
                cx.err(&p, At::Val, format!("role `{name}`: health req:{t} is not in this role's serve"));
            }
        }
        Health::Tcp(0) => cx.err(&[K("roles"), K(name), K("service"), K("health")], At::Val, format!("role `{name}`: health tcp port 0")),
        _ => {}
    }
    for (k, v) in &svc.env {
        let ok = !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !k.as_bytes()[0].is_ascii_digit();
        if !ok || v.contains('\0') {
            cx.err(&[K("roles"), K(name), K("service"), K("env"), K(k)], At::Key, format!("role `{name}`: bad env var `{k}`"));
        }
    }
    for (field, val) in [("memory_mb", svc.limits.memory_mb), ("nofile", svc.limits.nofile), ("cpu_secs", svc.limits.cpu_secs)] {
        if val == Some(0) {
            cx.err(&[K("roles"), K(name), K("service"), K("limits"), K(field)], At::Val, format!("role `{name}`: limits.{field} must be > 0"));
        }
    }
}

fn check_role_rest(cx: &mut Cx, name: &str, role: &Role, secrets: &BTreeSet<&str>) {
    let rp = |rest: &'static str| [K("roles"), K(name), K(rest)];
    // topics
    for (i, p) in role.serve.iter().enumerate() {
        check_pattern(cx, &[K("roles"), K(name), K("serve"), I(i)], p, "serve");
    }
    for (i, p) in role.on.iter().enumerate() {
        check_pattern(cx, &[K("roles"), K(name), K("on"), I(i)], p, "on");
    }
    if let Some(q) = &role.queue {
        if !valid_store_name(q) {
            cx.err(&rp("queue"), At::Val, format!("role `{name}`: bad queue name `{q}` (want [a-z0-9_-]{{1,32}})"));
        }
    }
    for (i, s) in role.streams.iter().enumerate() {
        if !valid_store_name(s) {
            cx.err(&[K("roles"), K(name), K("streams"), I(i)], At::Val, format!("role `{name}`: bad stream name `{s}` (want [a-z0-9_-]{{1,32}})"));
        }
    }
    for (k, port) in &role.exposes {
        if !valid_store_name(k) {
            cx.err(&[K("roles"), K(name), K("exposes"), K(k)], At::Key, format!("role `{name}`: bad exposes name `{k}`"));
        } else if *port == 0 {
            cx.err(&[K("roles"), K(name), K("exposes"), K(k)], At::Val, format!("role `{name}`: exposes `{k}` port 0"));
        }
    }
    // grants (unknown grants already failed the typed parse with their span)
    for (i, g) in role.grants.iter().enumerate() {
        if let Grant::Secrets(s) = g {
            if !secrets.contains(s.as_str()) {
                cx.err(&[K("roles"), K(name), K("grants"), I(i)], At::Val, format!("role `{name}`: grant `{g}` names no declared [[secrets]]"));
            }
        }
    }
    check_agent_tools(cx, name, role); // f52
    if let Some(d) = &role.failover_after {
        if parse_duration_ms(d).is_none() {
            cx.err(&rp("failover_after"), At::Val, format!("role `{name}`: bad failover_after `{d}` (want e.g. \"90s\", \"2m\")"));
        }
    }
}

fn check_env(cx: &mut Cx, name: &str, section: &'static str, env: &std::collections::BTreeMap<String, String>) {
    for (k, v) in env {
        let ok = !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !k.as_bytes()[0].is_ascii_digit();
        if !ok || v.contains('\0') {
            cx.err(&[K("roles"), K(name), K(section), K("env"), K(k)], At::Key, format!("role `{name}`: bad env var `{k}`"));
        }
    }
}

/// A scheduled job role: `schedule` + `run`, never `service`; nothing that needs a process
/// between runs (serve, on, queue, kv, streams, exposes).
fn check_job(cx: &mut Cx, name: &str, role: &Role) {
    let sp = |k: &'static str| [K("roles"), K(name), K("schedule"), K(k)];
    if role.service != Service::default() {
        cx.err(&[K("roles"), K(name), K("service")], At::Key, format!("role `{name}`: has both service and schedule/run; a role is a long-running service or a scheduled job (schedule + run), not both"));
    }
    match (&role.schedule, &role.run) {
        (Some(_), None) => cx.err(&[K("roles"), K(name), K("schedule")], At::Key, format!("role `{name}`: schedule needs run = {{ exec = [...] }} (what to run)")),
        (None, Some(_)) => cx.err(&[K("roles"), K(name), K("run")], At::Key, format!("role `{name}`: run needs schedule = {{ cron = \"…\" }} (when to run), or use service for a long-running process")),
        _ => {}
    }
    if let Some(run) = &role.run {
        if run.exec.is_empty() || run.exec[0].is_empty() {
            cx.err(&[K("roles"), K(name), K("run")], At::Key, format!("role `{name}`: run.exec must name a program"));
        }
        check_env(cx, name, "run", &run.env);
        for (field, val) in [("memory_mb", run.limits.memory_mb), ("nofile", run.limits.nofile), ("cpu_secs", run.limits.cpu_secs)] {
            if val == Some(0) {
                cx.err(&[K("roles"), K(name), K("run"), K("limits"), K(field)], At::Val, format!("role `{name}`: limits.{field} must be > 0"));
            }
        }
    }
    if let Some(sch) = &role.schedule {
        let cron = match crate::schedule::parse(&sch.cron) {
            Ok(c) => Some(c),
            Err(e) => {
                cx.err(&sp("cron"), At::Val, format!("role `{name}`: schedule.cron: {e}"));
                None
            }
        };
        if let Err(e) = crate::schedule::time_zone(sch.tz.as_deref()) {
            cx.err(&sp("tz"), At::Val, format!("role `{name}`: schedule.tz: {e}"));
        }
        if let Some(j) = &sch.jitter {
            match parse_duration_ms(j) {
                None if j.trim() == "0s" || j.trim() == "0" => {}
                None => cx.err(&sp("jitter"), At::Val, format!("role `{name}`: bad schedule.jitter `{j}` (want e.g. \"5m\")")),
                Some(ms) => {
                    if let Some(p) = cron.as_ref().map(|c| c.min_period_ms()).filter(|p| ms > *p) {
                        cx.err(&sp("jitter"), At::Val, format!("role `{name}`: schedule.jitter `{j}` is longer than the schedule's period ({}); runs would pile up", crate::schedule::dur_words(p)));
                    }
                }
            }
        }
        if let Some(t) = &sch.timeout {
            match parse_duration_ms(t) {
                Some(ms) if ms >= 1_000 => {}
                _ => cx.err(&sp("timeout"), At::Val, format!("role `{name}`: bad schedule.timeout `{t}` (want a duration ≥ 1s, e.g. \"30m\")")),
            }
        }
    }
    let not_for_jobs: [(&'static str, bool); 6] = [
        ("serve", !role.serve.is_empty()),
        ("on", !role.on.is_empty()),
        ("queue", role.queue.is_some()),
        ("kv", role.kv),
        ("streams", !role.streams.is_empty()),
        ("exposes", !role.exposes.is_empty()),
    ];
    for (k, set) in not_for_jobs {
        if set {
            cx.err(&[K("roles"), K(name), K(k)], At::Key, format!("role `{name}`: a scheduled job cannot use `{k}` (nothing runs between its runs); move it to a service role"));
        }
    }
}

/// f52: `[[roles.<r>.agent_tools]]`: names as `ToolDecl` (`[a-z0-9_]{1,48}`), unique, a // f52
/// description ≤ 1 KiB, and only on a role that holds the `agents.tools` grant. // f52
fn check_agent_tools(cx: &mut Cx, name: &str, role: &Role) { // f52
    let mut seen = BTreeSet::new(); // f52
    for (i, t) in role.agent_tools.iter().enumerate() { // f52
        let p = [K("roles"), K(name), K("agent_tools"), I(i), K("name")]; // f52
        if t.name.is_empty() || t.name.len() > 48 || !t.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') { // f52
            cx.err(&p, At::Val, format!("role `{name}`: bad agent tool name `{}` (want [a-z0-9_]{{1,48}})", t.name)); // f52
        } else if !seen.insert(t.name.as_str()) { // f52
            cx.err(&p, At::Val, format!("role `{name}`: agent tool `{}` declared twice", t.name)); // f52
        } // f52
        if t.description.len() > 1024 { // f52
            cx.err(&[K("roles"), K(name), K("agent_tools"), I(i), K("description")], At::Val, format!("role `{name}`: agent tool `{}`: description over 1 KiB", t.name)); // f52
        } // f52
    } // f52
    if !role.agent_tools.is_empty() && !role.grants.contains(&Grant::AgentsTools) { // f52
        cx.err(&[K("roles"), K(name), K("agent_tools")], At::Key, format!("role `{name}`: agent_tools needs the `agents.tools` grant")); // f52
    } // f52
} // f52

fn check_talk(cx: &mut Cx, m: &AppManifest, roles: &BTreeSet<&str>) {
    if m.talk.len() > MAX_TALK_RULES {
        cx.err(&[K("talk")], At::Key, format!("{} talk rules (max {MAX_TALK_RULES})", m.talk.len()));
    }
    for (rule, caps) in &m.talk {
        let kp = [K("talk"), K(rule)];
        match rule.split_once("->").map(|(a, b)| (a.trim(), b.trim())) {
            None => cx.err(&kp, At::Key, format!("bad talk rule `{rule}` (want \"<role|mac|*> -> <role|mac>\")")),
            Some((from, to)) => {
                if !(from == "*" || from == "mac" || roles.contains(from)) {
                    cx.err(&kp, At::Key, format!("talk `{rule}`: unknown role `{from}`"));
                }
                if to == "*" {
                    cx.err(&kp, At::Key, format!("talk `{rule}`: the target must be a role or mac, not *"));
                } else if !(to == "mac" || roles.contains(to)) {
                    cx.err(&kp, At::Key, format!("talk `{rule}`: unknown role `{to}`"));
                }
            }
        }
        if caps.is_empty() {
            cx.err(&kp, At::Val, format!("talk `{rule}` allows nothing"));
        }
        for (i, cap) in caps.iter().enumerate() {
            let p = [K("talk"), K(rule), I(i)];
            match cap.split_once(':') {
                Some(("topic", pat)) => check_pattern(cx, &p, pat, "talk"),
                Some(("port", _)) => cx.err(&p, At::Val, format!("talk cap `{cap}`: ports are not talk caps, use exposes")),
                _ => cx.err(&p, At::Val, format!("talk cap `{cap}`: want topic:<pattern>")),
            }
        }
    }
}

fn check_ui(cx: &mut Cx, m: &AppManifest, roles: &BTreeSet<&str>) {
    let mut ids = BTreeSet::new();
    for (i, p) in m.ui.panel.iter().enumerate() {
        let pp = |f: &'static str| [K("ui"), K("panel"), I(i), K(f)];
        if p.id.is_empty() {
            cx.err(&[K("ui"), K("panel"), I(i)], At::Val, "ui panel needs an id");
        } else if !ids.insert(&p.id) {
            cx.err(&pp("id"), At::Val, format!("duplicate ui panel `{}`", p.id));
        }
        if !PANEL_KINDS.contains(&p.kind.as_str()) {
            cx.err(&pp("kind"), At::Val, format!("ui panel `{}`: kind `{}` (want {})", p.id, p.kind, PANEL_KINDS.join("|")));
        }
        match &p.entry {
            Some(e) => {
                let path = Path::new(e);
                let bad = e.is_empty() || e.contains('\\') || path.is_absolute() || path.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir));
                if bad {
                    cx.err(&pp("entry"), At::Val, format!("ui panel `{}`: entry `{e}` must be a relative path inside the bundle (no `..`)", p.id));
                }
            }
            None if p.kind == "web" => cx.err(&[K("ui"), K("panel"), I(i)], At::Val, format!("ui panel `{}`: kind web needs entry", p.id)),
            None => {}
        }
    }
    if let Some(s) = &m.ui.status {
        check_topic(cx, &[K("ui"), K("status"), K("command")], &s.command, "ui status");
        check_role_ref(cx, &[K("ui"), K("status"), K("role")], s.role.as_deref(), roles);
        if let Some(e) = &s.every {
            match parse_duration_ms(e) {
                Some(ms) if ms >= MIN_STATUS_EVERY_MS => {}
                _ => cx.err(&[K("ui"), K("status"), K("every")], At::Val, format!("ui status every `{e}`: want a duration ≥ 5s")),
            }
        }
    }
    for (i, c) in m.ui.commands.iter().enumerate() {
        if c.title.trim().is_empty() {
            cx.err(&[K("ui"), K("commands"), I(i)], At::Val, "ui command needs a title");
        }
        check_topic(cx, &[K("ui"), K("commands"), I(i), K("topic")], &c.topic, "ui command");
        check_role_ref(cx, &[K("ui"), K("commands"), I(i), K("role")], c.role.as_deref(), roles);
    }
    for (i, d) in m.commands.iter().enumerate() { for (f, msg) in crate::commands::check_decl(m, d) { cx.err(&[K("commands"), I(i), K(f)], At::Val, msg); } } // f63: [[commands]]
    for n in crate::commands::duplicates(m) { cx.err(&[K("commands")], At::Key, format!("command `{n}` is declared twice")); } // f63
    if let Some(b) = &m.ui.badges {
        check_pattern(cx, &[K("ui"), K("badges")], b, "ui badges");
    }
    for (i, n) in m.ui.notifications.iter().enumerate() {
        check_pattern(cx, &[K("ui"), K("notifications"), I(i)], n, "ui notifications");
    }
}

fn check_role_ref(cx: &mut Cx, path: &[P], role: Option<&str>, roles: &BTreeSet<&str>) {
    if let Some(r) = role {
        if !roles.contains(r) {
            cx.err(path, At::Val, format!("no role `{r}` in this app"));
        }
    }
}

fn check_config(cx: &mut Cx, m: &AppManifest) {
    if m.config.len() > MAX_CONFIG_FIELDS {
        cx.err(&[K("config")], At::Key, format!("{} config fields (max {MAX_CONFIG_FIELDS})", m.config.len()));
    }
    for (name, f) in &m.config {
        let fp = |k: &'static str| [K("config"), K(name), K(k)];
        let ok_name = name.len() <= 64 && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok_name {
            cx.err(&[K("config"), K(name)], At::Key, format!("bad config name `{name}` (want [a-z][a-z0-9_]{{0,63}})"));
        }
        let numeric = matches!(f.ty, ConfigType::Int | ConfigType::Float);
        if let Some(d) = &f.default {
            if !type_ok(f, d) {
                cx.err(&fp("default"), At::Val, format!("config `{name}`: default {d} is not {}", ty_name(f.ty)));
            } else if let Some(e) = range_error(f, d) {
                cx.err(&fp("default"), At::Val, format!("config `{name}`: default {e}"));
            }
        }
        for (field, bound) in [("min", f.min), ("max", f.max)] {
            if bound.is_some() && !numeric {
                cx.err(&fp(field), At::Key, format!("config `{name}`: {field} only applies to int or float"));
            }
            if let (Some(b), ConfigType::Int) = (bound, f.ty) {
                if b.fract() != 0.0 {
                    cx.err(&fp(field), At::Val, format!("config `{name}`: {field} {b} is not an int"));
                }
            }
        }
        if let (Some(lo), Some(hi)) = (f.min, f.max) {
            if lo > hi {
                cx.err(&fp("min"), At::Val, format!("config `{name}`: min {lo} > max {hi}"));
            }
        }
        if !f.choices.is_empty() {
            if f.ty == ConfigType::Bool {
                cx.err(&fp("enum"), At::Key, format!("config `{name}`: enum does not apply to bool"));
            }
            let mut seen = Vec::new();
            for (i, c) in f.choices.iter().enumerate() {
                if !type_ok(f, c) {
                    cx.err(&[K("config"), K(name), K("enum"), I(i)], At::Val, format!("config `{name}`: enum value {c} is not {}", ty_name(f.ty)));
                } else if seen.contains(&c) {
                    cx.err(&[K("config"), K(name), K("enum"), I(i)], At::Val, format!("config `{name}`: duplicate enum value {c}"));
                }
                seen.push(c);
            }
            if let Some(d) = &f.default {
                if type_ok(f, d) && !f.choices.iter().any(|c| json_eq(c, d)) {
                    cx.err(&fp("default"), At::Val, format!("config `{name}`: default {d} is not one of the enum values"));
                }
            }
        }
    }
}

pub(crate) fn ty_name(t: ConfigType) -> &'static str {
    match t {
        ConfigType::Int => "an int",
        ConfigType::Float => "a float",
        ConfigType::Bool => "a bool",
        ConfigType::String => "a string",
    }
}

pub(crate) fn type_ok(f: &ConfigField, v: &serde_json::Value) -> bool {
    match f.ty {
        ConfigType::Int => v.is_i64() || v.is_u64(),
        ConfigType::Float => v.is_number(),
        ConfigType::Bool => v.is_boolean(),
        ConfigType::String => v.is_string(),
    }
}

pub(crate) fn json_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

pub(crate) fn range_error(f: &ConfigField, v: &serde_json::Value) -> Option<String> {
    let x = v.as_f64()?;
    if f.min.is_some_and(|lo| x < lo) {
        return Some(format!("{v} is below min {}", f.min.unwrap_or_default()));
    }
    if f.max.is_some_and(|hi| x > hi) {
        return Some(format!("{v} is above max {}", f.max.unwrap_or_default()));
    }
    None
}
