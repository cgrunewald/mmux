//! Fleet data types (CONTRACTS §6.2, §7.3, §8.3, §9). Frozen after f01: later
//! beads fill the functions in their modules, never these shapes.
//!
//! Every map is a `BTreeMap` / `BTreeSet` so signed doc bodies encode
//! canonically (msgpack named; encode → decode → encode is byte-identical).
//! No `deny_unknown_fields`: docs from a newer controller must still decode;
//! unknown-key checks for app.toml / network.toml live in f03 / f05.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use mmux_proto::fleet::{Facts, PathHop, Power};

// ------------------------------------------------------------------ grants + needs

/// A capability an app role may use on one machine, granted per machine by
/// consent (CONTRACTS §7.2.4, §9.4). Wire form = [`Grant::as_str`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Grant {
    /// `pane.spawn`
    PaneSpawn,
    /// `pane.read`
    PaneRead,
    /// `pane.write`
    PaneWrite,
    /// `agents.read`
    AgentsRead,
    AgentsSpawn,   // f49: `agents.spawn` (CONTRACTS §17.8)
    AgentsControl, // f49: `agents.control`
    AgentsApprove, // f49: `agents.approve`
    AgentsTag,     // f49: `agents.tag`
    AgentsTools,   // f49: `agents.tools`
    /// `fs.read`
    FsRead,
    /// `net`
    Net,
    /// `kv`
    Kv,
    /// `queue`
    Queue,
    /// `stream`
    Stream,
    /// `secrets:<name>`
    Secrets(String),
    UiCommands,        // f63: `ui.commands` (CONTRACTS §19.3): the app may run commands on this node's UI
    UiCommand(String), // f63: `ui.commands:<name>`: allowlist entry (only listed commands run; implies `ui.commands`)
    /// `blobs`: put / get / pin this app's content-addressed blobs (docs/apps.md §16; quota and
    /// ttl from `[blobs]`, shown at consent).
    Blobs,
}

impl Grant {
    /// Every grant without a parameter.
    pub const SIMPLE: &'static [Grant] = &[
        Grant::PaneSpawn,
        Grant::PaneRead,
        Grant::PaneWrite,
        Grant::AgentsRead,
        Grant::AgentsSpawn, Grant::AgentsControl, Grant::AgentsApprove, Grant::AgentsTag, Grant::AgentsTools, // f49
        Grant::FsRead,
        Grant::Net,
        Grant::Kv,
        Grant::Queue,
        Grant::Stream,
        Grant::UiCommands, // f63
        Grant::Blobs,
    ];

    pub fn as_str(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Grant::PaneSpawn => "pane.spawn",
            Grant::PaneRead => "pane.read",
            Grant::PaneWrite => "pane.write",
            Grant::AgentsRead => "agents.read",
            Grant::AgentsSpawn => "agents.spawn", Grant::AgentsControl => "agents.control", Grant::AgentsApprove => "agents.approve", Grant::AgentsTag => "agents.tag", Grant::AgentsTools => "agents.tools", // f49
            Grant::FsRead => "fs.read",
            Grant::Net => "net",
            Grant::Kv => "kv",
            Grant::Queue => "queue",
            Grant::Stream => "stream",
            Grant::Blobs => "blobs",
            Grant::Secrets(n) => return Cow::Owned(format!("secrets:{n}")),
            Grant::UiCommands => "ui.commands",                                         // f63
            Grant::UiCommand(n) => return Cow::Owned(format!("ui.commands:{n}")), // f63
        })
    }
}

impl fmt::Display for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.as_str()) }
}

impl FromStr for Grant {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if let Some(name) = s.strip_prefix("secrets:") {
            let ok = !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
            return if ok { Ok(Grant::Secrets(name.to_owned())) } else { Err(format!("bad secret name in grant `{s}`")) };
        }
        if let Some(name) = s.strip_prefix("ui.commands:") { return crate::commands::allow_entry(name).map(|n| Grant::UiCommand(n.to_owned())).ok_or_else(|| format!("bad command name in grant `{s}` ([a-z0-9._-], ≤ 64)")); } // f63
        Grant::SIMPLE.iter().find(|g| g.as_str() == s).cloned().ok_or_else(|| format!("unknown grant `{s}`"))
    }
}

impl Serialize for Grant {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(&self.as_str()) }
}

impl<'de> Deserialize<'de> for Grant {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// What an app needs from the network (`[network] needs`), never how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Need {
    Request,
    Signal,
    Durable,
    Stream,
}

// ------------------------------------------------------------------ selectors

/// A placement selector (CONTRACTS §9.5.2). Parsed by `Selector::parse`
/// (selector.rs, f06); manifests keep the raw strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Selector {
    /// `label:x`
    Label(String),
    /// `os:linux|macos`
    Os(String),
    /// `arch:arm64|x86_64`
    Arch(String),
    /// `fabric:<name>`
    Fabric(String),
    /// `node:<name>`
    Node(String),
    /// `role:<r>` (this app's role r is placed there)
    Role(String),
    /// `gpu`
    Gpu,
    /// `power:ac`
    PowerAc,
    /// `mem>=<GiB>`
    MemAtLeastGib(u64),
    /// `!<selector>`
    Not(Box<Selector>),
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Label(x) => write!(f, "label:{x}"),
            Selector::Os(x) => write!(f, "os:{x}"),
            Selector::Arch(x) => write!(f, "arch:{x}"),
            Selector::Fabric(x) => write!(f, "fabric:{x}"),
            Selector::Node(x) => write!(f, "node:{x}"),
            Selector::Role(x) => write!(f, "role:{x}"),
            Selector::Gpu => f.write_str("gpu"),
            Selector::PowerAc => f.write_str("power:ac"),
            Selector::MemAtLeastGib(n) => write!(f, "mem>={n}"),
            Selector::Not(s) => write!(f, "!{s}"),
        }
    }
}

// ------------------------------------------------------------------ signed docs

/// Kinds of signed docs (CONTRACTS §9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocKind {
    Roster,
    /// Rules + consent ([`FleetPolicy`]).
    Policy,
    Placement,
    Network,
}

impl DocKind {
    pub const ALL: [DocKind; 4] = [DocKind::Roster, DocKind::Policy, DocKind::Placement, DocKind::Network];

    pub fn as_str(self) -> &'static str {
        match self {
            DocKind::Roster => "roster",
            DocKind::Policy => "policy",
            DocKind::Placement => "placement",
            DocKind::Network => "network",
        }
    }
}

impl fmt::Display for DocKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for DocKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        DocKind::ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| format!("unknown doc kind `{s}`"))
    }
}

/// A signed doc (CONTRACTS §9.1). Serializes as [`mmux_proto::fleet::SignedDocWire`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "mmux_proto::fleet::SignedDocWire", try_from = "mmux_proto::fleet::SignedDocWire")]
pub struct SignedDoc {
    pub kind: DocKind,
    pub version: u64,
    pub issued_ms: u64,
    /// msgpack(named) of the typed doc, BTreeMap only.
    pub body: Vec<u8>,
    /// Fleet key fingerprint.
    pub signer: String,
    /// `ed25519:<b64>` over `msgpack([1, kind, version, issued_ms, sha256(body)])`.
    pub sig: String,
}

impl From<SignedDoc> for mmux_proto::fleet::SignedDocWire {
    fn from(d: SignedDoc) -> Self {
        Self { kind: d.kind.as_str().to_owned(), version: d.version, issued_ms: d.issued_ms, body: d.body, signer: d.signer, sig: d.sig }
    }
}

impl TryFrom<mmux_proto::fleet::SignedDocWire> for SignedDoc {
    type Error = String;
    fn try_from(w: mmux_proto::fleet::SignedDocWire) -> Result<Self, String> {
        Ok(Self { kind: w.kind.parse()?, version: w.version, issued_ms: w.issued_ms, body: w.body, signer: w.signer, sig: w.sig })
    }
}

// ------------------------------------------------------------------ roster

/// The enrolled machines (CONTRACTS §9.2). Signed as [`DocKind::Roster`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Roster {
    /// Fleet public key, base64 std no pad.
    pub fleet: String,
    pub machines: BTreeMap<String, Machine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    /// Machine Ed25519 public key, base64 std no pad.
    pub sign_pub: String,
    pub labels: BTreeSet<String>,
    /// The control node (the Mac / headless controller).
    pub control: bool,
    /// Runs a fabric hub.
    pub hub: bool,
    pub enrolled_ms: u64,
}

// ------------------------------------------------------------------ policy + consent

/// One end of a fleet rule (CONTRACTS §9.3.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Node(String),
    Role { app: String, role: String },
    /// The control node.
    Mac,
    #[default]
    Any,
}

/// A fleet talk rule (CONTRACTS §9.3.1). `app: None` only for built-ins.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetRule {
    pub app: Option<String>,
    pub from: End,
    pub to: End,
    /// Topic patterns (`beads.*`; the `topic:` prefix stripped).
    pub caps: Vec<String>,
    /// Human text, `"beads-fleet: worker -> server topic:beads.*"`.
    pub text: String,
}

/// Signed as [`DocKind::Policy`] (CONTRACTS §9.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetPolicy {
    pub rules: Vec<FleetRule>,
    /// By app.
    pub consent: BTreeMap<String, Consent>,
}

/// An approved consent for one app version (CONTRACTS §9.4).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Consent {
    pub app: String,
    pub version: String,
    /// By node.
    pub grants: BTreeMap<String, BTreeSet<Grant>>,
    /// `(node, grant)` revoked after approval.
    pub revoked: BTreeSet<(String, Grant)>,
    /// Approved driver sha256s.
    pub drivers: BTreeSet<String>,
    /// f43: approved `agents.tools` tool names by node, so an update that adds a tool asks again. // f43
    #[serde(skip_serializing_if = "BTreeMap::is_empty")] // f43
    pub tools: BTreeMap<String, BTreeSet<String>>, // f43
}

/// What one machine is asked to allow.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineConsent {
    pub roles: Vec<String>,
    pub grants: BTreeSet<Grant>,
    /// `[talk]` lines that involve this machine's roles.
    pub talk: Vec<String>,
    /// Driver name → sha256.
    pub drivers: BTreeMap<String, String>,
    pub secrets: Vec<String>,
    /// `agents.tools` tool names the machine's roles declare (`[[roles.<r>.agent_tools]]`). // f52
    #[serde(skip_serializing_if = "Vec::is_empty")] // f52
    pub tools: Vec<AgentToolDecl>, // f52
}

/// A warning in a consent plan (`old_daemon`, unreachable, missing secret…).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanWarning {
    pub node: Option<String>,
    /// §13 reason or a short key (`old_daemon`, `unreachable`, `secret_missing`).
    pub reason: String,
    pub text: String,
}

/// The consent sheet's content (CONTRACTS §9.4).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentPlan {
    pub app: String,
    pub version: String,
    /// By node.
    pub machines: BTreeMap<String, MachineConsent>,
    pub warnings: Vec<PlanWarning>,
    /// vs the installed version: grants / talk / drivers added (`"forge: pane.write"`) …
    pub added: Vec<String>,
    /// … and removed.
    pub removed: Vec<String>,
    /// Anything added → the user must approve again.
    pub needs_prompt: bool,
    /// Scheduled job roles, in plain words (the sheet and `apps install` show them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<ScheduleConsent>,
    /// The `blobs` grant in plain words, with the quota and ttl (`None`: no role uses blobs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blobs: Option<String>,
}

/// One scheduled job role on the consent sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleConsent {
    pub role: String,
    /// `every day at 03:00 local on machines labelled devbox (3 now)`.
    pub text: String,
    /// `runs ./backup.sh · up to 5m later per machine · stopped after 30m · …`.
    pub detail: String,
    /// The machines it runs on now.
    pub nodes: Vec<String>,
}

/// Context of one message for the fleet policy check (CONTRACTS §9.3.4).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MsgCtx {
    /// `""` = not an app message.
    pub app: String,
    pub from: String,
    /// Resolved node (or `mac`).
    pub to: String,
    pub topic: String,
}

/// Policy decision.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Decision {
    pub allow: bool,
    /// Text of the matching rule.
    pub rule: Option<String>,
    /// §13 reason when denied (`denied`, `app_scope`).
    pub reason: String,
    /// The `[talk]` line (or `mmux relay allow …`) that would allow it.
    pub hint: Option<String>,
}

// ------------------------------------------------------------------ placement

/// Signed as [`DocKind::Placement`] (CONTRACTS §9.5).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    /// When the controller last froze placement (0 = never).
    pub frozen_ms: u64,
    pub apps: BTreeMap<String, AppPlacement>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPlacement {
    /// Tree sha of the bundle every node runs …
    pub bundle: String,
    /// … except these (canary rollout overrides).
    pub bundle_by_node: BTreeMap<String, String>,
    pub roles: BTreeMap<String, RolePlacement>,
    /// GH #13: operator holds (`mmux apps stop <app>/<role> [--node N]`): role → machines its
    /// instance must not run on, or [`HOLD_ALL`] (the role is paused everywhere). The solver
    /// leaves held machines out of `roles[role].nodes` and carries the holds over; `mmux apps
    /// start` removes them. Not serialized when empty (older docs decode unchanged).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub held: BTreeMap<String, BTreeSet<String>>,
    /// Live settings (`mmux apps config <app> k=v`): `[config]` overrides for every machine, on top
    /// of the bundle's values (manifest default, install `--set`). Not part of the bundle: a change
    /// restarts only the instances whose values change ([`crate::config::effective`]). Not
    /// serialized when empty; an older mmuxd ignores it (its instances keep the bundle values).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, serde_json::Value>,
    /// `mmux apps config <app> k=v --on <machine>`: machine → overrides that win over [`config`](Self::config) there.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config_on: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

/// [`AppPlacement::held`] entry: the whole role is stopped, on every machine.
pub const HOLD_ALL: &str = "*";

impl AppPlacement {
    /// The bundle tree `node` runs.
    pub fn bundle_for(&self, node: &str) -> &str { self.bundle_by_node.get(node).map_or(self.bundle.as_str(), String::as_str) }

    /// Is `role` held on `node` (a hold on that machine or on the whole role)?
    pub fn held_on(&self, role: &str, node: &str) -> bool { self.held.get(role).is_some_and(|h| h.contains(HOLD_ALL) || h.contains(node)) }

    /// Is the whole of `role` held ([`HOLD_ALL`])?
    pub fn held_all(&self, role: &str) -> bool { self.held.get(role).is_some_and(|h| h.contains(HOLD_ALL)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolePlacement {
    /// In placement order.
    pub nodes: Vec<String>,
    pub epoch: u64,
    /// `false` = fenced during control failover (§9.6): route nothing to it.
    pub committed: bool,
}

impl Default for RolePlacement {
    fn default() -> Self { Self { nodes: Vec::new(), epoch: 0, committed: true } }
}

// ------------------------------------------------------------------ network

/// `network.toml` (CONTRACTS §9.8). Parsed and validated by `network::parse` (f05).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub fabric: Vec<FabricDecl>,
    pub hub: Vec<HubDecl>,
    pub gateway: Vec<GatewayDecl>,
    pub link: Vec<LinkDecl>,
    pub driver: Vec<DriverDecl>,
    /// Per-machine overrides.
    pub machines: BTreeMap<String, MachineNet>,
}

/// `[[fabric]]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FabricDecl {
    pub name: String,
    /// Selectors or node names.
    pub machines: Vec<String>,
    /// `ws` | `relay-mac` | a `[[driver]]` / `[[link]]` name.
    pub link: String,
    /// `wss://…` | `mac` | `<node>`.
    pub hub: String,
    pub auth: AuthDecl,
    /// Duration, `"15s"`.
    pub heartbeat: Option<String>,
    pub resume: Option<bool>,
    /// `sha256:<hex>`.
    pub hub_pin: Option<String>,
    /// `env` | `http://host:port`.
    pub proxy: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    #[default]
    None,
    Token,
    Mtls,
}

/// `auth = {kind, env?, file?}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthDecl {
    pub kind: AuthKind,
    /// Env var holding the token, `[A-Z_][A-Z0-9_]*`.
    pub env: Option<String>,
    pub file: Option<String>,
}

/// `[[hub]]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HubDecl {
    pub fabric: String,
    pub on: String,
    /// `wss://0.0.0.0:8443/bus`.
    pub listen: String,
    pub tls: HubTls,
}

/// `tls = {cert, key}` | `"self-signed"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HubTls {
    /// `"self-signed"` (or `"plain"` for loopback tests).
    Mode(String),
    Files { cert: String, key: String },
}

impl Default for HubTls {
    fn default() -> Self { HubTls::Mode("self-signed".into()) }
}

/// `[[gateway]]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayDecl {
    pub on: String,
    pub fabrics: Vec<String>,
}

/// `[[link]]`: a named way into a fabric (`tailscale`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkDecl {
    pub name: String,
    /// `ws` or a `[[driver]]` name.
    pub driver: String,
    pub url: String,
    pub fabric: String,
}

/// `[machines.<node>]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineNet {
    /// `[[link]]` or fabric names, tried in order; wins over the fabric.
    pub links: Vec<String>,
}

/// Built topology (network.rs, f05). Opaque: its contents live in
/// [`crate::network::TopologyData`], which f05 owns.
#[derive(Debug, Clone, Default)]
pub struct Topology(pub(crate) crate::network::TopologyData);

/// Where a message to a target leaves this daemon (CONTRACTS §6.5).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NextHop {
    pub fabric: String,
    pub via_gateway: Option<String>,
}

// ------------------------------------------------------------------ app manifest

/// `app.toml` (CONTRACTS §0, §7, §8, §9.3.2; f03 parses and validates).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppManifest {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub roles: BTreeMap<String, Role>,
    /// `"worker -> server" = ["topic:beads.*"]`.
    pub talk: BTreeMap<String, Vec<String>>,
    pub network: NetworkNeeds,
    pub ui: UiDecl,
    pub config: BTreeMap<String, ConfigField>,
    pub secrets: Vec<SecretDecl>,
    pub driver: Vec<DriverDecl>,
    /// `[[commands]]`: commands this app registers in the UI as `<app>.<name>` (CONTRACTS §19.4). // f63
    #[serde(skip_serializing_if = "Vec::is_empty")] // f63
    pub commands: Vec<crate::commands::AppCommandDecl>, // f63
    /// `[blobs]`: this app's blob quota and ttl per machine (docs/apps.md §16).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blobs: Option<BlobsDecl>,
}

/// `[blobs]` in app.toml. Both keys optional: defaults [`crate::manifest::BLOB_DEFAULT_QUOTA_MB`],
/// [`crate::manifest::BLOB_DEFAULT_TTL`]; each machine caps them at its own ceilings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BlobsDecl {
    /// Bytes this app may hold on one machine, in MB (pinned + cached + unpinned).
    pub quota_mb: Option<u64>,
    /// How long an unpinned blob is kept after its last put / read / unpin: `"30m"`, `"12h"`, `"7d"`.
    pub ttl: Option<String>,
}

/// `[network]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkNeeds {
    pub needs: Vec<Need>,
}

/// `[roles.<r>]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Role {
    pub place: Place,
    pub service: Service,
    /// Request topic patterns this role serves.
    pub serve: Vec<String>,
    /// Signal topic patterns this role listens to.
    pub on: Vec<String>,
    /// A queue hosted by this role (`[a-z0-9_-]{1,32}`).
    pub queue: Option<String>,
    /// Hosts the app's fleet KV.
    pub kv: bool,
    pub grants: Vec<Grant>,
    /// Named service ports: `{ ui = 8080 }`.
    pub exposes: BTreeMap<String, u16>,
    /// Stream names this role accepts.
    pub streams: Vec<String>,
    /// `None` = default per §0 planner 8 ([`Role::effective_failover`]).
    pub failover: Option<Failover>,
    /// Duration, `"120s"` default.
    pub failover_after: Option<String>,
    /// `[[roles.<r>.agent_tools]]`: the MCP tools this role injects into agent sessions (§17.7). // f52
    /// Declared → the consent sheet names them and the daemon refuses any other name. // f52
    #[serde(skip_serializing_if = "Vec::is_empty")] // f52
    pub agent_tools: Vec<AgentToolDecl>, // f52
    /// Scheduled job: `schedule = { cron, … }` + `run = { exec }` instead of `service` (docs/apps.md §15).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    /// What a scheduled job runs (one process per fire).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<RunDecl>,
}

/// `schedule = { cron = "0 3 * * *", tz = "local", jitter = "5m", catch_up = "once", overlap = "skip", timeout = "30m" }`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// 5-field cron, `@daily`…, or `@every <duration>` ([`crate::schedule`]).
    pub cron: String,
    /// `local` (default) or an IANA zone name.
    pub tz: Option<String>,
    /// Up to this much later per machine, deterministic per (app, role, node); ≤ the period.
    pub jitter: Option<String>,
    pub catch_up: CatchUp,
    pub overlap: Overlap,
    /// Kill the run's process group after this long (none = no limit).
    pub timeout: Option<String>,
}

/// Fires missed while the machine slept, was off or its daemon was down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatchUp {
    /// Run once on return (however many were missed).
    #[default]
    Once,
    /// Record them as skipped; wait for the next slot.
    Skip,
}

/// A fire while the previous run is still going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overlap {
    /// Do not start another (recorded as skipped).
    #[default]
    Skip,
    /// Start it when the running one ends (at most one waits).
    Queue,
    /// Stop the running one (its process group), then start.
    Kill,
}

/// `run = { exec, env, limits }`: one process per fire, with the role's env, cwd, grants and bus.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunDecl {
    pub exec: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub limits: Limits,
}

impl RunDecl {
    /// As a [`Service`] that is never restarted (what the job runner spawns).
    pub fn as_service(&self) -> Service { Service { exec: self.exec.clone(), restart: Restart::Never, health: Health::None, env: self.env.clone(), limits: self.limits, runtime: Runtime::Process } }
}

/// `[[roles.<r>.agent_tools]] name = "lookup", description = "…"` (f52). // f52
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)] // f52
#[serde(default)] // f52
pub struct AgentToolDecl { // f52
    /// `[a-z0-9_]{1,48}` (as `ToolDecl.name`). // f52
    pub name: String, // f52
    /// One line for the consent sheet (≤ 1 KiB). // f52
    pub description: String, // f52
} // f52

impl Role {
    /// A scheduled job (`schedule` + `run`), not a long-running service.
    pub fn is_job(&self) -> bool { self.schedule.is_some() }

    /// `failover`, or `none` for roles hosting a queue or KV, else `control`.
    pub fn effective_failover(&self) -> Failover {
        self.failover.unwrap_or(if self.queue.is_some() || self.kv { Failover::None } else { Failover::Control })
    }
}

/// `place = {count | every, where, prefer}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub count: Option<u32>,
    pub every: bool,
    /// Selectors every candidate must match.
    #[serde(rename = "where")]
    pub where_: Vec<String>,
    /// Selectors that score candidates.
    pub prefer: Vec<String>,
}

/// `service = {exec, restart, health, env, limits, runtime}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Service {
    pub exec: Vec<String>,
    pub restart: Restart,
    pub health: Health,
    pub env: BTreeMap<String, String>,
    pub limits: Limits,
    pub runtime: Runtime,
}

/// Restart policy (CONTRACTS §7.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    Always,
    #[default]
    OnFailure,
    Never,
}

/// How the service runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// Any process (default).
    #[default]
    Process,
    /// From plugin.toml: handed to the plugin host.
    Plugin,
    /// Third-party WASM via the plugin host.
    Wasm,
}

/// Health check (CONTRACTS §7.3.2). Wire form: `none`, `req:<topic>`,
/// `tcp:<port>`, `exec:<argv, space separated>`, `push`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum Health {
    #[default]
    None,
    Req(String),
    Tcp(u16),
    Exec(Vec<String>),
    Push,
}

impl fmt::Display for Health {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Health::None => f.write_str("none"),
            Health::Req(t) => write!(f, "req:{t}"),
            Health::Tcp(p) => write!(f, "tcp:{p}"),
            Health::Exec(argv) => write!(f, "exec:{}", argv.join(" ")),
            Health::Push => f.write_str("push"),
        }
    }
}

impl FromStr for Health {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.split_once(':') {
            None if s == "none" => Ok(Health::None),
            None if s == "push" => Ok(Health::Push),
            Some(("req", t)) if !t.is_empty() => Ok(Health::Req(t.to_owned())),
            Some(("tcp", p)) => p.parse().map(Health::Tcp).map_err(|_| format!("bad port in health `{s}`")),
            Some(("exec", argv)) if !argv.trim().is_empty() => Ok(Health::Exec(argv.split_whitespace().map(str::to_owned).collect())),
            _ => Err(format!("unknown health check `{s}` (none | req:<topic> | tcp:<port> | exec:<argv> | push)")),
        }
    }
}

impl Serialize for Health {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_str(self) }
}

impl<'de> Deserialize<'de> for Health {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// `limits = {memory_mb, cpu_secs, nofile}`; `None` → defaults 1024 MB / none / 4096.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub memory_mb: Option<u64>,
    pub cpu_secs: Option<u64>,
    pub nofile: Option<u64>,
}

impl Limits {
    pub const DEFAULT_MEMORY_MB: u64 = 1024;
    pub const DEFAULT_NOFILE: u64 = 4096;
}

/// Per-role failover (CONTRACTS §0 planner 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Failover {
    Control,
    App,
    None,
}

/// `[ui]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiDecl {
    /// `panel = {…}` or `[[ui.panel]]`.
    #[serde(deserialize_with = "one_or_many")]
    pub panel: Vec<PanelDecl>,
    pub status: Option<StatusDecl>,
    pub commands: Vec<CommandDecl>,
    /// Signal topic carrying pane badges `{pane, text, tone}`.
    pub badges: Option<String>,
    /// Signal topics shown as notifications.
    pub notifications: Vec<String>,
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<PanelDecl>, D::Error> {
    // `Many` first: a struct also deserializes from a sequence (msgpack
    // arrays), so `One` would swallow `[]`.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<PanelDecl>),
        One(PanelDecl),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(p) => vec![p],
        OneOrMany::Many(v) => v,
    })
}

/// A UI panel: `{ id = "board", kind = "web", entry = "ui/index.html", where = "inspector" }`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelDecl {
    pub id: String,
    /// `web` | a declared view kind (`tree`, `table`, `form`, `markdown`).
    pub kind: String,
    /// Relative, no `..` (web panels).
    pub entry: Option<String>,
    /// `inspector` (default).
    #[serde(rename = "where")]
    pub where_: Option<String>,
    pub title: Option<String>,
}

/// `status = { command = "beads.summary" }`: a request polled for the status item text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusDecl {
    /// Request topic.
    pub command: String,
    /// Role to ask; `None` = the role that serves `command`.
    pub role: Option<String>,
    /// Poll interval, `"10s"` (≥ 5 s).
    pub every: Option<String>,
}

/// A palette command: `<app>: <title>` sends request `topic` to `role`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandDecl {
    pub title: String,
    pub topic: String,
    pub role: Option<String>,
}

/// Config field type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigType {
    Int,
    Float,
    Bool,
    #[default]
    String,
}

/// `[config] max_agents = { type = "int", default = 2, per_machine = true }`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigField {
    #[serde(rename = "type")]
    pub ty: ConfigType,
    pub default: Option<serde_json::Value>,
    pub per_machine: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(rename = "enum")]
    pub choices: Vec<serde_json::Value>,
    pub description: Option<String>,
}

/// `[[secrets]] name = "DB_TOKEN", roles = ["server"]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretDecl {
    pub name: String,
    pub roles: Vec<String>,
    /// Write the value under the app state dir (`0600`) when consent allows.
    pub persist: bool,
}

/// `[[driver]]` (app.toml and network.toml): a sha256-pinned link driver program.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DriverDecl {
    pub name: String,
    pub exec: Vec<String>,
    /// 64 hex.
    pub sha256: String,
}
