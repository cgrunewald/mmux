//! Placement selectors (CONTRACTS §9.5.2; bead f06).
//!
//! Grammar: `label:<x>`, `os:linux|macos`, `arch:arm64|x86_64`,
//! `fabric:<name>`, `node:<name>`, `role:<r>`, `gpu`, `power:ac`,
//! `mem>=<GiB>`, each optionally prefixed by one `!`. Anything else is a
//! parse error (a typo must never silently match nothing).

use std::collections::BTreeSet;

use mmux_proto::fleet::Power;

use crate::types::{Facts, Selector};

/// Known selector prefixes (`label:`, `os:`, …, `gpu`, `mem>=`).
pub const PREFIXES: &[&str] = &["label:", "os:", "arch:", "fabric:", "node:", "role:", "gpu", "power:", "mem>="];

/// Values `os:` accepts.
pub const OS_VALUES: &[&str] = &["linux", "macos"];
/// Values `arch:` accepts.
pub const ARCH_VALUES: &[&str] = &["arm64", "x86_64"];

const GIB: u64 = 1 << 30;

/// What a selector is matched against.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidate {
    pub node: String,
    pub labels: BTreeSet<String>,
    pub facts: Facts,
    pub fabrics: BTreeSet<String>,
    /// Roles of this app already placed on the node.
    pub roles_here: BTreeSet<String>,
}

impl Selector {
    /// `label:x`, `os:`, `arch:`, `fabric:`, `node:`, `role:<r>`, `gpu`,
    /// `power:ac`, `mem>=<GiB>`, `!` prefix. Unknown → error.
    pub fn parse(s: &str) -> Result<Selector, String> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix('!') {
            if rest.starts_with('!') {
                return Err(format!("selector `{s}`: double negation"));
            }
            return parse_one(s, rest).map(|sel| Selector::Not(Box::new(sel)));
        }
        parse_one(s, s)
    }

    pub fn matches(&self, c: &Candidate) -> bool { matches(self, c) }
}

fn parse_one(whole: &str, s: &str) -> Result<Selector, String> {
    match s {
        "gpu" => return Ok(Selector::Gpu),
        "" => return Err("empty selector".into()),
        _ => {}
    }
    if let Some(n) = s.strip_prefix("mem>=") {
        let n = n.trim().strip_suffix("GiB").unwrap_or(n.trim());
        return n.parse::<u64>().map(Selector::MemAtLeastGib).map_err(|_| format!("selector `{whole}`: mem>= takes whole GiB (`mem>=16`)"));
    }
    let Some((key, value)) = s.split_once(':') else {
        return Err(format!("unknown selector `{whole}` (label:, os:, arch:, fabric:, node:, role:, gpu, power:ac, mem>=)"));
    };
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c == ':') {
        return Err(format!("selector `{whole}`: bad value `{value}`"));
    }
    let v = value.to_owned();
    match key {
        "label" => Ok(Selector::Label(v)),
        "fabric" => Ok(Selector::Fabric(v)),
        "node" => Ok(Selector::Node(v)),
        "role" => Ok(Selector::Role(v)),
        "os" if OS_VALUES.contains(&value) => Ok(Selector::Os(v)),
        "os" => Err(format!("selector `{whole}`: os is linux | macos")),
        "arch" if ARCH_VALUES.contains(&value) => Ok(Selector::Arch(v)),
        "arch" => Err(format!("selector `{whole}`: arch is arm64 | x86_64")),
        "power" if value == "ac" => Ok(Selector::PowerAc),
        "power" => Err(format!("selector `{whole}`: only power:ac")),
        _ => Err(format!("unknown selector `{whole}` (label:, os:, arch:, fabric:, node:, role:, gpu, power:ac, mem>=)")),
    }
}

fn norm_os(os: &str) -> &str {
    match os {
        "darwin" | "macOS" => "macos",
        other => other,
    }
}

fn norm_arch(arch: &str) -> &str {
    match arch {
        "aarch64" => "arm64",
        "amd64" | "x86-64" => "x86_64",
        other => other,
    }
}

/// Does `c` satisfy `sel`?
pub fn matches(sel: &Selector, c: &Candidate) -> bool {
    match sel {
        Selector::Label(x) => c.labels.contains(x),
        Selector::Os(x) => norm_os(&c.facts.os) == x,
        Selector::Arch(x) => norm_arch(&c.facts.arch) == x,
        Selector::Fabric(x) => c.fabrics.contains(x),
        Selector::Node(x) => &c.node == x,
        Selector::Role(x) => c.roles_here.contains(x),
        Selector::Gpu => !c.facts.gpu.is_empty(),
        Selector::PowerAc => c.facts.power == Power::Ac,
        Selector::MemAtLeastGib(n) => c.facts.mem_bytes >= n.saturating_mul(GIB),
        Selector::Not(s) => !matches(s, c),
    }
}
