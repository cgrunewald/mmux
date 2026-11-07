//! network.toml, topology and cross-fabric paths (CONTRACTS §6.5, §6.6, §9.8;
//! bead f05).
//!
//! * [`parse`]: schema (known keys, types) and every §9.8 validation, each
//!   failure a [`Diag`] with the line/col of the offending key or value.
//! * [`Topology`]: fabric membership (selectors against roster names/labels,
//!   plus each fabric's hub node and the gateways on it), link plans per node,
//!   gateways, and the fewest-gateways path between two nodes.
//! * [`format_path`]: `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms`.
//!
//! The Mac is the node literally named [`MAC`] (`hub = "mac"`, `on = "mac"`).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::{
    error::Diag,
    types::{AuthDecl, AuthKind, FabricDecl, NetworkConfig, PathHop, Roster, Topology},
};

/// The fabric of the legacy single relay (`RelayAttachParams.fabric = ""`).
pub const DEFAULT_FABRIC: &str = "default";
/// `hub = "mac"` / `link = "relay-mac"`.
pub const MAC: &str = "mac";
pub const LINK_RELAY_MAC: &str = "relay-mac";
pub const LINK_WS: &str = "ws";
/// `via` of the hop where a gateway crosses fabrics.
pub const VIA_GATEWAY: &str = "gateway";
/// Default heartbeat.
pub const DEFAULT_HEARTBEAT_MS: u64 = 15_000;

// ====================================================================== parse

/// Parse and validate network.toml text. Every problem is reported (not just
/// the first), sorted by position.
pub fn parse(text: &str) -> Result<NetworkConfig, Vec<Diag>> {
    let root: SV = toml::from_str(text).map_err(|e| vec![Diag::from_toml(text, &e)])?;
    let mut cx = Cx { text, diags: Vec::new(), spans: BTreeMap::new() };
    cx.schema(&root);
    if !cx.diags.is_empty() {
        return Err(cx.finish());
    }
    let cfg: NetworkConfig = toml::from_str(text).map_err(|e| vec![Diag::from_toml(text, &e)])?;
    cx.semantics(&cfg);
    if cx.diags.is_empty() {
        Ok(cfg)
    } else {
        Err(cx.finish())
    }
}

/// A TOML value; every nested value and key carries its span.
#[derive(Debug)]
enum V {
    Str,
    Int,
    Float,
    Bool,
    Arr(Vec<SV>),
    Table(Vec<(SKey, SV)>),
}

impl V {
    fn kind(&self) -> &'static str {
        match self {
            V::Str => "a string",
            V::Int => "an integer",
            V::Float => "a float",
            V::Bool => "a boolean",
            V::Arr(_) => "an array",
            V::Table(_) => "a table",
        }
    }
}

/// A value and where it is written. Implicit tables (`machines` in
/// `[machines.x]`) have no span of their own: the parent fills in the key's.
#[derive(Debug)]
struct SV {
    v: V,
    span: Option<Range<usize>>,
}

impl SV {
    fn get_ref(&self) -> &V { &self.v }
    fn span(&self) -> Range<usize> { self.span.clone().unwrap_or(0..0) }
}

// serde_spanned's protocol (what `toml::Spanned` asks the deserializer for).
// `toml::Spanned` itself refuses span-less keys and implicit tables, so keys
// and values here speak it by hand and fall back to plain values.
const SPANNED: &str = "$__serde_spanned_private_Spanned";
const SPAN_START: &str = "$__serde_spanned_private_start";
const SPAN_END: &str = "$__serde_spanned_private_end";
const SPAN_VALUE: &str = "$__serde_spanned_private_value";
const SPAN_FIELDS: &[&str] = &[SPAN_START, SPAN_END, SPAN_VALUE];

/// Scalars and arrays (shared by [`V`] and [`SV`]).
macro_rules! scalar_visits {
    ($ty:ty, $wrap:expr) => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> { Ok($wrap(V::Bool)) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> { Ok($wrap(V::Int)) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> { Ok($wrap(V::Int)) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> { Ok($wrap(V::Float)) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<$ty, E> { Ok($wrap(V::Str)) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<$ty, A::Error> {
            let mut out = Vec::new();
            while let Some(v) = a.next_element::<SV>()? {
                out.push(v);
            }
            Ok($wrap(V::Arr(out)))
        }
    };
}

/// The rest of a table whose first key (if any) was already read.
fn table_rest<'de, A: MapAccess<'de>>(first: Option<RawKey>, a: &mut A) -> Result<V, A::Error> {
    let mut out = Vec::new();
    let mut next = first;
    while let Some(k) = next {
        let mut v = a.next_value::<SV>()?;
        let span = k.span.or_else(|| v.span.clone()).unwrap_or(0..0);
        if v.span.is_none() {
            v.span = Some(span.clone());
        }
        out.push((SKey { name: k.name, span }, v));
        next = a.next_key::<RawKey>()?;
    }
    Ok(V::Table(out))
}

impl<'de> Deserialize<'de> for V {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<V, D::Error> {
        struct Vis;
        impl<'de> Visitor<'de> for Vis {
            type Value = V;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a TOML value") }
            scalar_visits!(V, |v| v);
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<V, A::Error> {
                let first = a.next_key::<RawKey>()?;
                table_rest(first, &mut a)
            }
        }
        d.deserialize_any(Vis)
    }
}

impl<'de> Deserialize<'de> for SV {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<SV, D::Error> {
        struct Vis;
        impl<'de> Visitor<'de> for Vis {
            type Value = SV;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a TOML value") }
            scalar_visits!(SV, |v| SV { v, span: None });
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<SV, A::Error> {
                let first = a.next_key::<RawKey>()?;
                if first.as_ref().is_some_and(|k| k.name == SPAN_START) {
                    let start = a.next_value::<usize>()?;
                    let (mut end, mut v) = (start, None);
                    while let Some(k) = a.next_key::<RawKey>()? {
                        match k.name.as_str() {
                            SPAN_END => end = a.next_value::<usize>()?,
                            SPAN_VALUE => v = Some(a.next_value::<V>()?),
                            other => return Err(de::Error::custom(format!("unexpected span field `{other}`"))),
                        }
                    }
                    let v = v.ok_or_else(|| de::Error::custom("spanned value without a value"))?;
                    return Ok(SV { v, span: Some(start..end) });
                }
                Ok(SV { v: table_rest(first, &mut a)?, span: None })
            }
        }
        d.deserialize_struct(SPANNED, SPAN_FIELDS, Vis)
    }
}

/// A table key and where it is written.
#[derive(Debug)]
struct SKey {
    name: String,
    span: Range<usize>,
}

impl SKey {
    fn get_ref(&self) -> &String { &self.name }
    fn span(&self) -> Range<usize> { self.span.clone() }
}

/// A key as the toml deserializer hands it out: spanned for `k = v` keys,
/// plain for table-header keys (`toml::Spanned<String>` refuses those).
struct RawKey {
    name: String,
    span: Option<Range<usize>>,
}

impl<'de> Deserialize<'de> for RawKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<RawKey, D::Error> {
        // serde_spanned's protocol (what `toml::Spanned` asks for); a
        // deserializer that does not know it falls back to a plain string.
        struct Vis;
        impl<'de> Visitor<'de> for Vis {
            type Value = RawKey;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a key") }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<RawKey, E> { Ok(RawKey { name: s.to_owned(), span: None }) }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<RawKey, A::Error> {
                let (mut start, mut end, mut name) = (None, None, None);
                while let Some(k) = a.next_key::<String>()? {
                    match k.as_str() {
                        SPAN_START => start = Some(a.next_value::<usize>()?),
                        SPAN_END => end = Some(a.next_value::<usize>()?),
                        SPAN_VALUE => name = Some(a.next_value::<String>()?),
                        _ => return Err(de::Error::custom(format!("unexpected key field `{k}`"))),
                    }
                }
                let name = name.ok_or_else(|| de::Error::custom("key without a value"))?;
                Ok(RawKey { name, span: start.zip(end).map(|(s, e)| s..e) })
            }
        }
        d.deserialize_struct(SPANNED, SPAN_FIELDS, Vis)
    }
}

/// What a key's value must be.
#[derive(Clone, Copy)]
enum Ty {
    Str,
    Bool,
    StrArr,
    /// `auth = {kind, env, file}`
    Auth,
    /// `tls = "self-signed" | {cert, key}`
    Tls,
}

const FABRIC_KEYS: &[(&str, Ty)] = &[
    ("name", Ty::Str),
    ("machines", Ty::StrArr),
    ("link", Ty::Str),
    ("hub", Ty::Str),
    ("auth", Ty::Auth),
    ("heartbeat", Ty::Str),
    ("resume", Ty::Bool),
    ("hub_pin", Ty::Str),
    ("proxy", Ty::Str),
];
const HUB_KEYS: &[(&str, Ty)] = &[("fabric", Ty::Str), ("on", Ty::Str), ("listen", Ty::Str), ("tls", Ty::Tls)];
const GATEWAY_KEYS: &[(&str, Ty)] = &[("on", Ty::Str), ("fabrics", Ty::StrArr)];
const LINK_KEYS: &[(&str, Ty)] = &[("name", Ty::Str), ("driver", Ty::Str), ("url", Ty::Str), ("fabric", Ty::Str)];
const DRIVER_KEYS: &[(&str, Ty)] = &[("name", Ty::Str), ("exec", Ty::StrArr), ("sha256", Ty::Str)];
const MACHINE_KEYS: &[(&str, Ty)] = &[("links", Ty::StrArr)];
const AUTH_KEYS: &[(&str, Ty)] = &[("kind", Ty::Str), ("env", Ty::Str), ("file", Ty::Str)];
const TLS_KEYS: &[(&str, Ty)] = &[("cert", Ty::Str), ("key", Ty::Str)];

/// Array-of-tables sections and their keys.
const SECTIONS: &[(&str, &[(&str, Ty)])] = &[
    ("fabric", FABRIC_KEYS),
    ("hub", HUB_KEYS),
    ("gateway", GATEWAY_KEYS),
    ("link", LINK_KEYS),
    ("driver", DRIVER_KEYS),
];

struct Cx<'a> {
    text: &'a str,
    diags: Vec<Diag>,
    /// `fabric.0.name` → value span; `fabric.0` → table span; `machines.x.links.1` → element span.
    spans: BTreeMap<String, Range<usize>>,
}

impl Cx<'_> {
    fn err(&mut self, span: Range<usize>, msg: impl Into<String>) { self.diags.push(Diag::at(self.text, span.start, msg)); }

    /// Error at the span recorded for `path` (or its closest recorded parent).
    fn err_at(&mut self, path: &str, msg: impl Into<String>) {
        let mut p = path;
        loop {
            if let Some(s) = self.spans.get(p) {
                let s = s.clone();
                return self.err(s, msg);
            }
            match p.rfind('.') {
                Some(i) => p = &p[..i],
                None => return self.diags.push(Diag::whole(msg)),
            }
        }
    }

    fn finish(mut self) -> Vec<Diag> {
        self.diags.sort();
        self.diags.dedup();
        self.diags
    }

    // ------------------------------------------------------------ schema pass

    fn schema(&mut self, root: &SV) {
        let V::Table(top) = root.get_ref() else { return self.err(root.span(), "network.toml must be a table") };
        for (k, v) in top {
            let key = k.get_ref().as_str();
            if let Some((_, keys)) = SECTIONS.iter().find(|(n, _)| *n == key) {
                let V::Arr(items) = v.get_ref() else {
                    self.err(v.span(), format!("`{key}` must be an array of tables (`[[{key}]]`), found {}", v.get_ref().kind()));
                    continue;
                };
                for (i, item) in items.iter().enumerate() {
                    let path = format!("{key}.{i}");
                    self.table(&path, item, keys, &format!("[[{key}]]"));
                }
            } else if key == "machines" {
                let V::Table(ms) = v.get_ref() else {
                    self.err(v.span(), format!("`machines` must be a table of `[machines.<node>]`, found {}", v.get_ref().kind()));
                    continue;
                };
                for (node, mv) in ms {
                    if !is_name(node.get_ref()) {
                        self.err(node.span(), format!("`[machines.{}]`: not a node name", node.get_ref()));
                    }
                    self.table(&format!("machines.{}", node.get_ref()), mv, MACHINE_KEYS, &format!("[machines.{}]", node.get_ref()));
                }
            } else {
                self.err(k.span(), format!("unknown key `{key}` (expected fabric, hub, gateway, link, driver or machines)"));
            }
        }
    }

    fn table(&mut self, path: &str, v: &SV, keys: &[(&str, Ty)], what: &str) {
        self.spans.insert(path.to_owned(), v.span());
        let V::Table(entries) = v.get_ref() else {
            return self.err(v.span(), format!("{what} must be a table, found {}", v.get_ref().kind()));
        };
        for (k, val) in entries {
            let key = k.get_ref().as_str();
            let Some(&(_, ty)) = keys.iter().find(|(n, _)| *n == key) else {
                let known: Vec<&str> = keys.iter().map(|(n, _)| *n).collect();
                self.err(k.span(), format!("{what}: unknown key `{key}` (expected one of: {})", known.join(", ")));
                continue;
            };
            let vpath = format!("{path}.{key}");
            self.spans.insert(vpath.clone(), val.span());
            self.typed(&vpath, val, ty, &format!("{what} `{key}`"));
        }
    }

    fn typed(&mut self, path: &str, v: &SV, ty: Ty, what: &str) {
        match (ty, v.get_ref()) {
            (Ty::Str, V::Str) | (Ty::Bool, V::Bool) => {}
            (Ty::StrArr, V::Arr(items)) => {
                for (i, it) in items.iter().enumerate() {
                    self.spans.insert(format!("{path}.{i}"), it.span());
                    if !matches!(it.get_ref(), V::Str) {
                        self.err(it.span(), format!("{what}: expected strings, found {}", it.get_ref().kind()));
                    }
                }
            }
            (Ty::Auth, V::Table(_)) => self.table(path, v, AUTH_KEYS, what),
            (Ty::Tls, V::Str) => {}
            (Ty::Tls, V::Table(_)) => {
                self.table(path, v, TLS_KEYS, what);
                if let V::Table(e) = v.get_ref() {
                    for need in ["cert", "key"] {
                        if !e.iter().any(|(k, _)| k.get_ref() == need) {
                            self.err(v.span(), format!("{what}: missing `{need}`"));
                        }
                    }
                }
            }
            (ty, found) => {
                let want = match ty {
                    Ty::Str => "a string",
                    Ty::Bool => "a boolean",
                    Ty::StrArr => "an array of strings",
                    Ty::Auth => "a table `{kind, env, file}`",
                    Ty::Tls => "`\"self-signed\"` or `{cert, key}`",
                };
                self.err(v.span(), format!("{what}: expected {want}, found {}", found.kind()));
            }
        }
    }

    // ------------------------------------------------------------ semantics

    fn semantics(&mut self, cfg: &NetworkConfig) {
        // Unique, well-formed names.
        let mut seen: BTreeMap<&str, String> = BTreeMap::new();
        let named = cfg
            .fabric
            .iter()
            .enumerate()
            .map(|(i, f)| ("fabric", i, f.name.as_str()))
            .chain(cfg.link.iter().enumerate().map(|(i, l)| ("link", i, l.name.as_str())))
            .chain(cfg.driver.iter().enumerate().map(|(i, d)| ("driver", i, d.name.as_str())));
        for (sec, i, name) in named {
            let path = format!("{sec}.{i}.name");
            if name.is_empty() {
                self.err_at(&format!("{sec}.{i}"), format!("[[{sec}]] needs a `name`"));
                continue;
            }
            if !is_name(name) {
                self.err_at(&path, format!("[[{sec}]] name `{name}`: use letters, digits, `.`, `_`, `-`"));
            }
            if [LINK_WS, LINK_RELAY_MAC, MAC, VIA_GATEWAY].contains(&name) && sec != "fabric" {
                self.err_at(&path, format!("[[{sec}]] name `{name}` is reserved"));
            }
            match seen.get(name) {
                Some(prev) if prev == sec => self.err_at(&path, format!("duplicate {sec} name `{name}`")),
                Some(prev) => self.err_at(&path, format!("[[{sec}]] name `{name}` is already a {prev} name")),
                None => {
                    seen.insert(name, sec.to_owned());
                }
            }
        }
        let fabrics: BTreeSet<&str> = cfg.fabric.iter().map(|f| f.name.as_str()).collect();
        let links: BTreeSet<&str> = cfg.link.iter().map(|l| l.name.as_str()).collect();
        let drivers: BTreeSet<&str> = cfg.driver.iter().map(|d| d.name.as_str()).collect();

        // [[hub]]: fabric exists, one per fabric, `on` a node, listen URL.
        let mut hub_decl: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, h) in cfg.hub.iter().enumerate() {
            let p = format!("hub.{i}");
            if h.fabric.is_empty() {
                self.err_at(&p, "[[hub]] needs a `fabric`");
            } else if !fabrics.contains(h.fabric.as_str()) {
                self.err_at(&format!("{p}.fabric"), format!("[[hub]] fabric `{}` is not a [[fabric]]", h.fabric));
            } else if hub_decl.insert(h.fabric.as_str(), i).is_some() {
                self.err_at(&format!("{p}.fabric"), format!("fabric `{}` has more than one [[hub]]", h.fabric));
            }
            if h.on.is_empty() {
                self.err_at(&p, "[[hub]] needs `on = \"<node>\"`");
            } else if !is_name(&h.on) {
                self.err_at(&format!("{p}.on"), format!("[[hub]] on `{}`: not a node name", h.on));
            }
            if h.listen.is_empty() {
                self.err_at(&p, "[[hub]] needs `listen = \"wss://0.0.0.0:8443/bus\"`");
            } else if !is_ws_url(&h.listen) {
                self.err_at(&format!("{p}.listen"), format!("[[hub]] listen `{}`: expected wss://host:port/path", h.listen));
            }
            if let crate::types::HubTls::Mode(m) = &h.tls {
                if m != "self-signed" && m != "plain" {
                    self.err_at(&format!("{p}.tls"), format!("[[hub]] tls `{m}`: expected \"self-signed\", \"plain\" or {{cert, key}}"));
                }
            }
        }

        // [[fabric]].
        for (i, f) in cfg.fabric.iter().enumerate() {
            let p = format!("fabric.{i}");
            self.fabric(&p, f, cfg, &links, &drivers, hub_decl.get(f.name.as_str()).copied());
        }

        // [[gateway]].
        for (i, g) in cfg.gateway.iter().enumerate() {
            let p = format!("gateway.{i}");
            if g.on.is_empty() {
                self.err_at(&p, "[[gateway]] needs `on = \"<node>\"`");
            } else if !is_name(&g.on) {
                self.err_at(&format!("{p}.on"), format!("[[gateway]] on `{}`: not a node name", g.on));
            }
            let mut uniq = BTreeSet::new();
            for (j, fab) in g.fabrics.iter().enumerate() {
                let fp = format!("{p}.fabrics.{j}");
                if !fabrics.contains(fab.as_str()) {
                    self.err_at(&fp, format!("[[gateway]] fabric `{fab}` is not a [[fabric]]"));
                } else if !uniq.insert(fab.as_str()) {
                    self.err_at(&fp, format!("[[gateway]] lists fabric `{fab}` twice"));
                }
            }
            if g.fabrics.len() < 2 {
                self.err_at(&format!("{p}.fabrics"), "[[gateway]] joins at least 2 fabrics");
            }
        }

        // [[link]].
        for (i, l) in cfg.link.iter().enumerate() {
            let p = format!("link.{i}");
            if l.fabric.is_empty() {
                self.err_at(&p, format!("[[link]] `{}` needs a `fabric`", l.name));
            } else if !fabrics.contains(l.fabric.as_str()) {
                self.err_at(&format!("{p}.fabric"), format!("[[link]] fabric `{}` is not a [[fabric]]", l.fabric));
            }
            if l.driver.is_empty() {
                self.err_at(&p, format!("[[link]] `{}` needs `driver = \"ws\"` or a [[driver]] name", l.name));
            } else if l.driver != LINK_WS && !drivers.contains(l.driver.as_str()) {
                self.err_at(&format!("{p}.driver"), format!("[[link]] driver `{}`: expected \"ws\" or a [[driver]] name", l.driver));
            }
            if l.driver == LINK_WS {
                if l.url.is_empty() {
                    self.err_at(&p, format!("[[link]] `{}`: a ws link needs `url = \"wss://…\"`", l.name));
                } else if !is_ws_url(&l.url) {
                    self.err_at(&format!("{p}.url"), format!("[[link]] url `{}`: expected wss://host:port/path", l.url));
                }
            }
        }

        // [[driver]].
        for (i, d) in cfg.driver.iter().enumerate() {
            let p = format!("driver.{i}");
            if d.exec.is_empty() || d.exec[0].is_empty() {
                self.err_at(&format!("{p}.exec"), format!("[[driver]] `{}` needs `exec = [\"program\", …]`", d.name));
            }
            if d.sha256.is_empty() {
                self.err_at(&p, format!("[[driver]] `{}` needs `sha256` (the program's pin)", d.name));
            } else if !is_hex(&d.sha256, 64) {
                self.err_at(&format!("{p}.sha256"), format!("[[driver]] sha256 `{}`: expected 64 lowercase hex", d.sha256));
            }
        }

        // [machines.<node>] links.
        let kinds: BTreeSet<&str> = cfg.fabric.iter().map(|f| f.link.as_str()).collect();
        for (node, m) in &cfg.machines {
            let mut uniq = BTreeSet::new();
            for (j, l) in m.links.iter().enumerate() {
                let p = format!("machines.{node}.links.{j}");
                let known = links.contains(l.as_str()) || fabrics.contains(l.as_str()) || kinds.contains(l.as_str());
                if !known {
                    self.err_at(&p, format!("[machines.{node}] link `{l}` is not a [[link]], a [[fabric]] or a fabric's link"));
                } else if !uniq.insert(l.as_str()) {
                    self.err_at(&p, format!("[machines.{node}] lists `{l}` twice"));
                }
            }
        }
    }

    fn fabric(&mut self, p: &str, f: &FabricDecl, cfg: &NetworkConfig, links: &BTreeSet<&str>, drivers: &BTreeSet<&str>, hub_decl: Option<usize>) {
        let name = &f.name;
        // link
        if f.link.is_empty() {
            self.err_at(p, format!("fabric `{name}` needs `link` (\"ws\", \"relay-mac\" or a [[link]]/[[driver]] name)"));
        } else if f.link != LINK_WS && f.link != LINK_RELAY_MAC && !links.contains(f.link.as_str()) && !drivers.contains(f.link.as_str()) {
            self.err_at(&format!("{p}.link"), format!("fabric `{name}` link `{}`: expected \"ws\", \"relay-mac\" or a [[link]]/[[driver]] name", f.link));
        } else if let Some(l) = cfg.link.iter().find(|l| l.name == f.link) {
            if l.fabric != *name {
                self.err_at(&format!("{p}.link"), format!("fabric `{name}` link `{}` belongs to fabric `{}`", f.link, l.fabric));
            }
        }
        // hub: exactly one
        if f.hub.is_empty() {
            self.err_at(p, format!("fabric `{name}` needs `hub` (\"mac\", \"wss://…\" or a node)"));
        } else if f.hub == MAC {
            if let Some(i) = hub_decl {
                self.err_at(&format!("hub.{i}.fabric"), format!("fabric `{name}` has hub = \"mac\" and a [[hub]]: a fabric has exactly one hub"));
            }
        } else if is_ws_url(&f.hub) || is_name(&f.hub) {
            match hub_decl.map(|i| (i, &cfg.hub[i])) {
                None => self.err_at(&format!("{p}.hub"), format!("fabric `{name}` hub `{}` needs a [[hub]] with fabric = \"{name}\"", f.hub)),
                Some((i, h)) if !is_ws_url(&f.hub) && h.on != f.hub => {
                    self.err_at(&format!("hub.{i}.on"), format!("fabric `{name}` hub is `{}` but its [[hub]] is on `{}`", f.hub, h.on));
                }
                Some(_) => {}
            }
        } else {
            self.err_at(&format!("{p}.hub"), format!("fabric `{name}` hub `{}`: expected \"mac\", wss://… or a node name", f.hub));
        }
        if f.link == LINK_RELAY_MAC && !f.hub.is_empty() && f.hub != MAC {
            self.err_at(&format!("{p}.link"), format!("fabric `{name}`: link \"relay-mac\" needs hub = \"mac\""));
        }
        // machines: selectors or names
        for (j, m) in f.machines.iter().enumerate() {
            if let Err(e) = MemberSel::parse(m) {
                self.err_at(&format!("{p}.machines.{j}"), format!("fabric `{name}` machines: {e}"));
            }
        }
        // auth
        self.auth(&format!("{p}.auth"), name, &f.auth);
        // durations, pins, proxy
        if let Some(hb) = &f.heartbeat {
            if parse_duration_ms(hb).is_none() {
                self.err_at(&format!("{p}.heartbeat"), format!("fabric `{name}` heartbeat `{hb}`: expected a duration like \"15s\", \"500ms\", \"2m\""));
            }
        }
        if let Some(pin) = &f.hub_pin {
            let ok = pin.strip_prefix("sha256:").is_some_and(|h| is_hex(h, 32) || is_hex(h, 64));
            if !ok {
                self.err_at(&format!("{p}.hub_pin"), format!("fabric `{name}` hub_pin `{pin}`: expected sha256:<32 or 64 lowercase hex>"));
            }
        }
        if let Some(px) = &f.proxy {
            if px != "env" && !(px.starts_with("http://") && px.len() > "http://".len()) {
                self.err_at(&format!("{p}.proxy"), format!("fabric `{name}` proxy `{px}`: expected \"env\" or http://host:port"));
            }
        }
    }

    fn auth(&mut self, p: &str, fabric: &str, a: &AuthDecl) {
        if let Some(env) = &a.env {
            if !is_env_name(env) {
                self.err_at(&format!("{p}.env"), format!("fabric `{fabric}` auth env `{env}`: expected [A-Z_][A-Z0-9_]*"));
            }
        }
        match a.kind {
            AuthKind::Token if a.env.is_none() && a.file.is_none() => {
                self.err_at(p, format!("fabric `{fabric}` auth kind \"token\" needs `env` or `file`"));
            }
            AuthKind::Mtls if a.file.is_none() => self.err_at(p, format!("fabric `{fabric}` auth kind \"mtls\" needs `file`")),
            AuthKind::None if a.env.is_some() || a.file.is_some() => {
                self.err_at(p, format!("fabric `{fabric}` auth kind \"none\" takes no `env`/`file`"));
            }
            _ => {}
        }
    }
}

/// `[A-Za-z0-9][A-Za-z0-9._-]*`
fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphanumeric()) && c.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// `[A-Z_][A-Z0-9_]*`
fn is_env_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_uppercase() || f == '_') && c.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

fn is_hex(s: &str, len: usize) -> bool { s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }

fn is_ws_url(s: &str) -> bool {
    let rest = s.strip_prefix("wss://").or_else(|| s.strip_prefix("ws://"));
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/') && !r.contains(char::is_whitespace))
}

/// `"15s"`, `"500ms"`, `"2m"`, `"1h"` → ms (> 0).
pub fn parse_duration_ms(s: &str) -> Option<u64> {
    let digits = s.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = s.split_at(digits);
    let n: u64 = n.parse().ok()?;
    let mult = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    let ms = n.checked_mul(mult)?;
    (ms > 0).then_some(ms)
}

/// A fabric `machines` entry: a node name, `node:<n>`, `label:<l>`, optionally
/// negated with `!`. Other placement selectors (`os:`, `gpu`, …) need facts the
/// roster does not carry, so network.toml refuses them.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MemberSel {
    Node(String),
    Label(String),
    Not(Box<MemberSel>),
}

impl MemberSel {
    fn parse(s: &str) -> Result<MemberSel, String> {
        if let Some(rest) = s.strip_prefix('!') {
            return match MemberSel::parse(rest)? {
                MemberSel::Not(_) => Err(format!("`{s}`: double negation")),
                inner => Ok(MemberSel::Not(Box::new(inner))),
            };
        }
        if let Some(n) = s.strip_prefix("node:") {
            return if is_name(n) { Ok(MemberSel::Node(n.into())) } else { Err(format!("`{s}`: not a node name")) };
        }
        if let Some(l) = s.strip_prefix("label:") {
            return if is_name(l) { Ok(MemberSel::Label(l.into())) } else { Err(format!("`{s}`: not a label")) };
        }
        if crate::selector::PREFIXES.iter().any(|p| s.starts_with(p)) {
            return Err(format!("`{s}`: only node names, node:<n> and label:<l> select fabric members"));
        }
        if is_name(s) {
            Ok(MemberSel::Node(s.into()))
        } else {
            Err(format!("`{s}`: not a selector or node name"))
        }
    }

    fn matches(&self, node: &str, labels: &BTreeSet<String>) -> bool {
        match self {
            MemberSel::Node(n) => n == node,
            MemberSel::Label(l) => labels.contains(l),
            MemberSel::Not(s) => !s.matches(node, labels),
        }
    }

    fn positive_node(&self) -> Option<&str> {
        match self {
            MemberSel::Node(n) => Some(n),
            _ => None,
        }
    }
}

// ====================================================================== topology

/// Topology internals, owned by f05 (wrapped by the opaque [`Topology`]).
#[derive(Debug, Clone, Default)]
pub struct TopologyData {
    pub(crate) config: NetworkConfig,
    /// fabric → member nodes (selectors ∪ hub node ∪ gateway nodes on it).
    members: BTreeMap<String, BTreeSet<String>>,
    /// node → fabrics it is a member of, in declaration order.
    node_fabrics: BTreeMap<String, Vec<String>>,
    /// fabric → hub.
    hubs: BTreeMap<String, HubRef>,
}

/// Where a fabric's hub runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HubRef {
    /// The hub's node (`"mac"` for the Mac relay, `[[hub]].on` otherwise).
    pub node: Option<String>,
    /// URL members dial (`hub = "wss://…"`); `None` for the Mac and node hubs.
    pub url: Option<String>,
    /// The Mac relay (`hub = "mac"`).
    pub mac: bool,
}

/// One way for a node to reach a fabric, in try order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkPlan {
    pub fabric: String,
    /// `ws` | `relay-mac` | `[[link]]` name | `[[driver]]` name.
    pub link: String,
    /// The transport behind a `[[link]]` (`ws` or a `[[driver]]` name), or the
    /// `[[driver]]` a fabric uses directly; `None` for built-in fabric links.
    pub driver: Option<String>,
    pub url: Option<String>,
    pub auth: AuthDecl,
    pub proxy: Option<String>,
    pub pin: Option<String>,
    pub heartbeat_ms: u64,
    pub order: u32,
}

/// No path between two nodes.
#[derive(Debug, Clone, PartialEq, Eq, Default, thiserror::Error)]
#[error("no route from {from} to {to}")]
pub struct NoRoute {
    pub from: String,
    pub to: String,
}

impl Topology {
    /// Fabric membership by selector against roster labels/names. A node named
    /// explicitly (bare name / `node:`) is a member even if not enrolled yet;
    /// each fabric's hub node and every gateway on it are members too.
    pub fn build(cfg: &NetworkConfig, roster: &Roster) -> Topology {
        let mut members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut hubs = BTreeMap::new();
        let empty = BTreeSet::new();
        for f in &cfg.fabric {
            let sels: Vec<MemberSel> = f.machines.iter().filter_map(|m| MemberSel::parse(m).ok()).collect();
            // Member = any positive entry matches (all machines if there is none)
            // and no `!` entry excludes it.
            let (neg, pos): (Vec<&MemberSel>, Vec<&MemberSel>) = sels.iter().partition(|s| matches!(s, MemberSel::Not(_)));
            let selected = |node: &str| {
                let labels = roster.machines.get(node).map_or(&empty, |m| &m.labels);
                (pos.is_empty() || pos.iter().any(|s| s.matches(node, labels))) && neg.iter().all(|s| s.matches(node, labels))
            };
            let mut set = BTreeSet::new();
            if !sels.is_empty() {
                for node in roster.machines.keys() {
                    if selected(node) {
                        set.insert(node.clone());
                    }
                }
                for n in pos.iter().filter_map(|s| s.positive_node()) {
                    if selected(n) {
                        set.insert(n.to_owned());
                    }
                }
            }
            let hub = hub_ref(cfg, f);
            if let Some(n) = &hub.node {
                set.insert(n.clone());
            }
            hubs.insert(f.name.clone(), hub);
            members.insert(f.name.clone(), set);
        }
        for g in &cfg.gateway {
            for fab in &g.fabrics {
                if let Some(set) = members.get_mut(fab) {
                    set.insert(g.on.clone());
                }
            }
        }
        let mut node_fabrics: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for f in &cfg.fabric {
            for n in &members[&f.name] {
                node_fabrics.entry(n.clone()).or_default().push(f.name.clone());
            }
        }
        Topology(TopologyData { config: cfg.clone(), members, node_fabrics, hubs })
    }

    /// The network config this topology was built from.
    pub fn config(&self) -> &NetworkConfig { &self.0.config }

    /// Fabrics `node` is a member of, in declaration order. (`[[link]]`-only
    /// reach is in [`Topology::links_for`], not here.)
    pub fn fabrics_of(&self, node: &str) -> Vec<String> { self.0.node_fabrics.get(node).cloned().unwrap_or_default() }

    /// Member nodes of `fabric`.
    pub fn members(&self, fabric: &str) -> BTreeSet<String> { self.0.members.get(fabric).cloned().unwrap_or_default() }

    pub fn hub_of(&self, fabric: &str) -> Option<HubRef> { self.0.hubs.get(fabric).cloned() }

    /// How `node` attaches, in try order: its `[machines.<node>] links` first,
    /// then every remaining member fabric in declaration order. A `[[link]]`
    /// reaches its fabric even when the node is not a member by selector.
    pub fn links_for(&self, node: &str) -> Vec<LinkPlan> {
        let cfg = &self.0.config;
        let mine = self.fabrics_of(node);
        let mut out: Vec<LinkPlan> = Vec::new();
        let push = |mut p: LinkPlan, out: &mut Vec<LinkPlan>| {
            if !out.iter().any(|q| q.fabric == p.fabric && q.link == p.link) {
                p.order = out.len() as u32;
                out.push(p);
            }
        };
        if let Some(m) = cfg.machines.get(node) {
            for entry in &m.links {
                if let Some(l) = cfg.link.iter().find(|l| l.name == *entry) {
                    if let Some(f) = self.fabric(&l.fabric) {
                        let mut p = fabric_plan(cfg, f);
                        p.link = l.name.clone();
                        p.driver = Some(l.driver.clone());
                        p.url = (!l.url.is_empty()).then(|| l.url.clone());
                        push(p, &mut out);
                    }
                } else if mine.contains(entry) {
                    if let Some(f) = self.fabric(entry) {
                        push(fabric_plan(cfg, f), &mut out);
                    }
                } else {
                    // A link kind (`relay-mac`, `ws`, a driver): every member fabric using it.
                    for fname in &mine {
                        if let Some(f) = self.fabric(fname).filter(|f| f.link == *entry) {
                            push(fabric_plan(cfg, f), &mut out);
                        }
                    }
                }
            }
        }
        for fname in &mine {
            let covered = out.iter().any(|p| p.fabric == *fname);
            if !covered {
                if let Some(f) = self.fabric(fname) {
                    push(fabric_plan(cfg, f), &mut out);
                }
            }
        }
        out
    }

    /// `(gateway node, fabrics it joins)`, one per `[[gateway]]`, sorted by node.
    pub fn gateways(&self) -> Vec<(String, Vec<String>)> {
        let mut g: Vec<(String, Vec<String>)> = self.0.config.gateway.iter().map(|g| (g.on.clone(), g.fabrics.clone())).collect();
        g.sort();
        g
    }

    pub fn is_gateway_between(&self, node: &str, fa: &str, fb: &str) -> bool {
        fa != fb && self.0.config.gateway.iter().any(|g| g.on == node && g.fabrics.iter().any(|f| f == fa) && g.fabrics.iter().any(|f| f == fb))
    }

    /// Fewest gateways; ties by fabric then gateway name. Same fabric →
    /// `from ─link→ hub ─link→ to` (the hub leg collapses when an end is the hub).
    pub fn path(&self, from: &str, to: &str) -> Result<Vec<PathHop>, NoRoute> {
        let no = || NoRoute { from: from.to_owned(), to: to.to_owned() };
        let starts = self.fabrics_of(from);
        let goals: BTreeSet<String> = self.fabrics_of(to).into_iter().collect();
        let chain = self.fabric_chain(&starts, &goals).ok_or_else(no)?;
        let mut hops = Vec::new();
        let mut at = from.to_owned();
        for (i, (fabric, _)) in chain.iter().enumerate() {
            let exit = match chain.get(i + 1) {
                Some((_, gw)) => gw.clone(),
                None => to.to_owned(),
            };
            self.segment(&mut hops, &at, &exit, fabric);
            if let Some((next_fabric, gw)) = chain.get(i + 1) {
                hops.push(PathHop { node: gw.clone(), via: VIA_GATEWAY.into(), fabric: next_fabric.clone() });
                at = gw.clone();
            }
        }
        let last = chain.last().map(|(f, _)| f.clone()).unwrap_or_default();
        hops.push(PathHop { node: to.to_owned(), via: String::new(), fabric: last });
        Ok(hops)
    }

    /// Every node in any fabric.
    pub fn nodes(&self) -> BTreeSet<String> { self.0.node_fabrics.keys().cloned().collect() }

    /// The fabric sequence from any of `starts` to any of `goals`:
    /// `[(F0, ""), (F1, gateway F0→F1), …]`. Fewest gateways; among those the
    /// lexicographically smallest `(fabric, gateway)` sequence.
    pub fn fabric_chain(&self, starts: &[String], goals: &BTreeSet<String>) -> Option<Vec<(String, String)>> {
        type Key = Vec<(String, String)>;
        let mut best: BTreeMap<String, Key> = BTreeMap::new();
        let mut layer: Vec<String> = Vec::new();
        for s in starts {
            if self.0.members.contains_key(s) && !best.contains_key(s) {
                best.insert(s.clone(), vec![(s.clone(), String::new())]);
                layer.push(s.clone());
            }
        }
        let gws = self.gateways();
        loop {
            let found = layer.iter().filter(|f| goals.contains(*f)).filter_map(|f| best.get(f)).min().cloned();
            if found.is_some() {
                return found;
            }
            // Next layer: every fabric one gateway further, keeping the smallest key.
            let mut next: BTreeMap<String, Key> = BTreeMap::new();
            for f in &layer {
                let key = &best[f];
                for (gw, fabs) in &gws {
                    if !fabs.contains(f) {
                        continue;
                    }
                    for nf in fabs {
                        if best.contains_key(nf) {
                            continue;
                        }
                        let mut cand = key.clone();
                        cand.push((nf.clone(), gw.clone()));
                        match next.get(nf) {
                            Some(k) if *k <= cand => {}
                            _ => {
                                next.insert(nf.clone(), cand);
                            }
                        }
                    }
                }
            }
            if next.is_empty() {
                return None;
            }
            layer = next.keys().cloned().collect();
            best.extend(next);
        }
    }

    fn fabric(&self, name: &str) -> Option<&FabricDecl> { self.0.config.fabric.iter().find(|f| f.name == name) }

    /// How `node` attaches to `fabric` (the `via` of hops leaving or entering it).
    fn link_in(&self, node: &str, fabric: &str) -> String {
        if let Some(p) = self.links_for(node).into_iter().find(|p| p.fabric == fabric) {
            return p.link;
        }
        self.fabric(fabric).map(|f| f.link.clone()).unwrap_or_default()
    }

    /// Hops from `a` to `b` inside `fabric` (excluding `b`'s own hop).
    fn segment(&self, hops: &mut Vec<PathHop>, a: &str, b: &str, fabric: &str) {
        if a == b {
            return;
        }
        let hub = self.hub_of(fabric).and_then(|h| h.node);
        match hub.as_deref() {
            Some(h) if h != a && h != b => {
                hops.push(PathHop { node: a.into(), via: self.link_in(a, fabric), fabric: fabric.into() });
                hops.push(PathHop { node: h.into(), via: self.link_in(b, fabric), fabric: fabric.into() });
            }
            Some(h) if h == b => hops.push(PathHop { node: a.into(), via: self.link_in(a, fabric), fabric: fabric.into() }),
            // a is the hub (or the hub has no node): the hub delivers over b's link.
            _ => hops.push(PathHop { node: a.into(), via: self.link_in(b, fabric), fabric: fabric.into() }),
        }
    }
}

fn hub_ref(cfg: &NetworkConfig, f: &FabricDecl) -> HubRef {
    if f.hub == MAC {
        return HubRef { node: Some(MAC.into()), url: None, mac: true };
    }
    let decl = cfg.hub.iter().find(|h| h.fabric == f.name);
    if is_ws_url(&f.hub) {
        HubRef { node: decl.map(|h| h.on.clone()), url: Some(f.hub.clone()), mac: false }
    } else {
        HubRef { node: Some(f.hub.clone()), url: None, mac: false }
    }
}

fn fabric_plan(cfg: &NetworkConfig, f: &FabricDecl) -> LinkPlan {
    let hub = hub_ref(cfg, f);
    let mut p = LinkPlan {
        fabric: f.name.clone(),
        link: f.link.clone(),
        driver: None,
        url: hub.url,
        auth: f.auth.clone(),
        proxy: f.proxy.clone(),
        pin: f.hub_pin.clone(),
        heartbeat_ms: f.heartbeat.as_deref().and_then(parse_duration_ms).unwrap_or(DEFAULT_HEARTBEAT_MS),
        order: 0,
    };
    if let Some(l) = cfg.link.iter().find(|l| l.name == f.link) {
        p.driver = Some(l.driver.clone());
        if !l.url.is_empty() {
            p.url = Some(l.url.clone());
        }
    } else if cfg.driver.iter().any(|d| d.name == f.link) {
        p.driver = Some(f.link.clone());
    }
    p
}

/// `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms` (CONTRACTS §6.6.4).
/// Hops count link legs; the gateway crossing is not a hop.
pub fn format_path(hops: &[PathHop], ms: Option<u32>) -> String {
    if hops.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    let mut n = 0;
    for h in hops {
        s.push_str(&h.node);
        if !h.via.is_empty() {
            s.push_str(" ─");
            s.push_str(&h.via);
            s.push_str("→ ");
            if h.via != VIA_GATEWAY {
                n += 1;
            }
        }
    }
    s.push_str(&format!("   {n} {}", if n == 1 { "hop" } else { "hops" }));
    if let Some(ms) = ms {
        s.push_str(&format!(" · {ms} ms"));
    }
    s
}
