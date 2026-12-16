//! Enrollment, signing and pushing docs, hub acks, the failover loop
//! (CONTRACTS §9.1, §9.2, §9.6, §9.8; bead f27).
//!
//! ```text
//!  <state_dir>/docs/                        (0700)
//!     fleet.pub, <kind>.signed              DocStore: the newest signed roster / policy / placement / network
//!     labels.toml                           `mmux fleet label` overrides (win over config.toml labels)
//!     apps.json                             registered manifests (talk rules, failover settings)
//!     fences.json                           control failovers in flight (survive a restart)
//!
//!  enroll(node) ─► fleet.enroll{node, fleet_pub} ─► MachineIdentity ─► roster v+1 (labels, control, hub)
//!               └► policy v1 (built-ins) if none ─► push_docs
//!  push_docs    ─► fleet.push{every held doc} on every reachable node + every hub ─► acks (versions held)
//!               ─► (f58) a target that failed for a passing reason (no route, timeout, dropped link) or
//!                  acked older versions is pushed again (backoff) for up to PUSH_RETRY; still behind
//!                  then = an error in the report, never a silent success
//!  tick(now)    1. reachability (FleetLink::reachable) ─► NodeDown / NodeUp, down_since
//!               2. re-push to nodes behind (unreachable before) ─► Pushed
//!               3. fences: every hub of the app's fabrics acked v+1? ─► commit v+2 ─► Committed
//!                                                         else ─► WaitingForHubs{missing}
//!               4. failover_due (control roles, holder down ≥ failover_after) ─► solve without
//!                  the holder ─► fence v+1 (committed: false) ─► push ─► Fenced
//!               5. GH #13: a node up again ─► replace (install.rs)
//!  set_labels / enroll ─► roster v+1 ─► push ─► GH #13 replace (install.rs): placement follows the
//!               roster; a moved count role is fenced here (sign_placement), committed when its hubs acked
//! ```
//!
//! A fence commits only when **every** hub has acked it (§0 planner 8): a hub
//! that never acks keeps the role fenced (`WaitingForHubs` every tick). The
//! fleet key comes from the [`KeyProvider`](crate::KeyProvider) for each
//! signing and is never stored here, printed or put into an error.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mmux_fleet::{
    network, placement,
    signed::sign_doc,
    talk, AppManifest, Consent, Diag, DocKind, DocStore, Facts, FleetKey, FleetPolicy, Machine, NetworkConfig, Placement, Roster, Topology,
};
use mmux_proto::fleet::{FleetPushParams, FleetPushResult, MachineIdentity, SignedDocWire};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::{
    api::{Controller, CtlError, CtlEvent, FleetLink, NodePush, PushReport, Result},
    install::Replaced,
};

/// f58: how long an explicit push (enroll, label, network, docs update, `push_docs`) keeps
/// re-sending to a target that has not acked every held version. Ticks re-push on their own.
pub const PUSH_RETRY: Duration = Duration::from_secs(6);
/// First wait between push rounds (doubles, at most 2 s).
const PUSH_BACKOFF: Duration = Duration::from_millis(250);

/// A failed push worth repeating: the link (unreachable, timed out: no §13 reason) or no_route. A node that
/// refused the docs (fleet_mismatch, bad_signature, …) refuses them again.
fn transient(np: &NodePush) -> bool {
    use mmux_proto::fleet::reason;
    np.error.is_some() && np.reason.as_deref().is_none_or(|r| r == reason::NO_ROUTE)
}

/// Dir under the controller state dir holding the docs.
pub const DOCS_DIR: &str = "docs";
/// `mmux fleet label` overrides.
pub const LABELS_FILE: &str = "labels.toml";
/// Registered app manifests.
pub const APPS_FILE: &str = "apps.json";
/// Control failovers in flight.
pub const FENCES_FILE: &str = "fences.json";

/// The controller's configuration (from the Mac's `config.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtlConfig {
    /// The control node's name (its roster entry gets `control = true`).
    pub control: Option<String>,
    /// `[hosts.<name>] labels = [...]`. `set_labels` overrides win.
    pub labels: BTreeMap<String, BTreeSet<String>>,
    /// Keep the built-in `* -> mac topic:agent.*, topic:notify.agent` rule.
    pub agents: bool,
}

impl Default for CtlConfig {
    fn default() -> Self { Self { control: None, labels: BTreeMap::new(), agents: true } }
}

/// A control failover in flight: placement `version` fenced the role
/// (`committed: false`, `epoch`) onto `holder`; it commits once every hub in
/// `hubs` holds a placement ≥ `version`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Fence {
    pub app: String,
    pub role: String,
    pub version: u64,
    pub epoch: u64,
    pub holder: String,
    /// The holders it moved away from.
    pub from: Vec<String>,
    /// Every hub of every fabric the app's roles use.
    pub hubs: Vec<String>,
}

/// GH #13: a `count` role a re-placement moves to `holder` (from `from`): fenced like a failover.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Move {
    pub app: String,
    pub role: String,
    pub holder: String,
    pub from: Vec<String>,
}

/// Docs to replace in one go (f28's install / rm / rollback / rollout, `mmux
/// apps revoke`). Every `Some` field replaces the held value; the docs it
/// changes get one new version each, then everything is pushed.
#[derive(Debug, Clone, Default)]
pub struct DocUpdate {
    /// Every installed app's manifest (talk rules + failover settings).
    pub apps: Option<BTreeMap<String, AppManifest>>,
    /// Consent by app (inside the policy doc).
    pub consent: Option<BTreeMap<String, Consent>>,
    pub placement: Option<Placement>,
}

#[derive(Debug, Default)]
struct Inner {
    config: CtlConfig,
    labels: BTreeMap<String, BTreeSet<String>>,
    apps: BTreeMap<String, AppManifest>,
    fences: Vec<Fence>,
    /// node → kind → version the node said it holds after our last push.
    acked: BTreeMap<String, BTreeMap<DocKind, u64>>,
    down_since: BTreeMap<String, u64>,
    facts: BTreeMap<String, Facts>,
}

/// f27's controller state (latest signed docs, labels, fence progress).
pub struct DocsState {
    dir: PathBuf,
    store: DocStore,
    inner: Mutex<Inner>,
    /// Serializes enroll / push / tick / updates (versions are bumped under it).
    op: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for DocsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("DocsState").field("dir", &self.dir).field("versions", &self.store.versions()).finish_non_exhaustive() }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct LabelsFile {
    hosts: BTreeMap<String, HostLabels>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct HostLabels {
    labels: BTreeSet<String>,
}

impl DocsState {
    /// Resume from `<state_dir>/docs/`.
    pub fn load(state_dir: &Path) -> Result<DocsState> {
        let dir = state_dir.join(DOCS_DIR);
        let store = DocStore::open(&dir)?;
        let mut inner = Inner::default();
        if let Ok(text) = std::fs::read_to_string(dir.join(LABELS_FILE)) {
            let f: LabelsFile = toml::from_str(&text).map_err(|e| CtlError::Other(format!("{}: {}", dir.join(LABELS_FILE).display(), e.message())))?;
            inner.labels = f.hosts.into_iter().map(|(k, v)| (k, v.labels)).collect();
        }
        if let Ok(bytes) = std::fs::read(dir.join(APPS_FILE)) {
            inner.apps = serde_json::from_slice(&bytes).map_err(|e| CtlError::Other(format!("{}: {e}", dir.join(APPS_FILE).display())))?;
        }
        if let Ok(bytes) = std::fs::read(dir.join(FENCES_FILE)) {
            inner.fences = serde_json::from_slice(&bytes).map_err(|e| CtlError::Other(format!("{}: {e}", dir.join(FENCES_FILE).display())))?;
        }
        Ok(DocsState { dir, store, inner: Mutex::new(inner), op: tokio::sync::Mutex::new(()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> { self.inner.lock().unwrap_or_else(|e| e.into_inner()) }

    fn current<T: serde::de::DeserializeOwned>(&self, kind: DocKind) -> Option<(u64, T)> { self.store.current(kind) }

    fn version(&self, kind: DocKind) -> u64 { self.store.versions().get(&kind).copied().unwrap_or(0) }

    fn save_labels(&self, labels: &BTreeMap<String, BTreeSet<String>>) -> Result<()> {
        let f = LabelsFile { hosts: labels.iter().map(|(k, v)| (k.clone(), HostLabels { labels: v.clone() })).collect() };
        let text = toml::to_string(&f).map_err(|e| CtlError::Other(format!("labels.toml: {e}")))?;
        write_atomic(&self.dir, LABELS_FILE, text.as_bytes())
    }

    fn save_apps(&self, apps: &BTreeMap<String, AppManifest>) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(apps).map_err(|e| CtlError::Other(format!("apps.json: {e}")))?;
        write_atomic(&self.dir, APPS_FILE, &bytes)
    }

    fn save_fences(&self, fences: &[Fence]) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(fences).map_err(|e| CtlError::Other(format!("fences.json: {e}")))?;
        write_atomic(&self.dir, FENCES_FILE, &bytes)
    }
}

/// `<dir>/<name>` = `bytes`, `0600`: tmp + fsync + rename + fsync dir.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let res = (|| -> Result<()> {
        let mut f = o.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Wall clock (issued_ms, enrolled_ms).
fn wall_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

/// Label text: `[A-Za-z0-9][A-Za-z0-9._:-]*`, ≤ 64 bytes.
fn label_ok(l: &str) -> bool {
    l.len() <= 64 && l.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Topology of `net` (an empty config = every node on the legacy `default` fabric).
fn topology(net: Option<&NetworkConfig>, roster: &Roster) -> Topology { Topology::build(net.unwrap_or(&NetworkConfig::default()), roster) }

/// Hub nodes per the network doc (`[[hub]] on`, `hub = "<node>"`), not the Mac.
fn hub_nodes(net: Option<&NetworkConfig>, roster: &Roster) -> BTreeSet<String> {
    let Some(net) = net else { return BTreeSet::new() };
    let topo = topology(Some(net), roster);
    net.fabric.iter().filter_map(|f| topo.hub_of(&f.name)?.node).filter(|n| n != network::MAC).collect()
}

/// `roster` with every machine's `control` / `hub` flag from the config and
/// network doc, and the fleet key.
fn with_flags(mut roster: Roster, fleet_pub: &str, cfg: &CtlConfig, net: Option<&NetworkConfig>) -> Roster {
    roster.fleet = fleet_pub.to_owned();
    let hubs = hub_nodes(net, &roster);
    for (name, m) in roster.machines.iter_mut() {
        m.control = cfg.control.as_deref() == Some(name.as_str());
        m.hub = hubs.contains(name);
    }
    roster
}

/// Every hub of every fabric the nodes of `app` use, in `placements`
/// (`hub = "mac"` and the legacy default fabric → the roster's control nodes).
fn hubs_for_app(app: &str, placements: &[&Placement], roster: &Roster, net: Option<&NetworkConfig>) -> Vec<String> {
    let topo = topology(net, roster);
    let nodes: BTreeSet<&String> = placements.iter().filter_map(|p| p.apps.get(app)).flat_map(|ap| ap.roles.values()).flat_map(|rp| &rp.nodes).collect();
    let mut fabrics = BTreeSet::new();
    for n in nodes {
        let f = topo.fabrics_of(n);
        if f.is_empty() {
            fabrics.insert(network::DEFAULT_FABRIC.to_owned());
        }
        fabrics.extend(f);
    }
    let mut hubs = BTreeSet::new();
    for f in fabrics {
        match topo.hub_of(&f) {
            Some(h) if !h.mac => hubs.extend(h.node),
            _ => hubs.extend(roster.controls()),
        }
    }
    hubs.into_iter().collect()
}

/// The policy rules: built-ins + every app's `[talk]` (f07: `allows` checks
/// only the rules in the doc).
fn policy_rules(apps: &BTreeMap<String, AppManifest>, agents: bool) -> Vec<mmux_fleet::FleetRule> {
    let mut rules = talk::builtin_rules(agents);
    for m in apps.values() {
        rules.extend(talk::compile_talk(m));
    }
    rules
}

fn push_outcome(r: Result<serde_json::Value>) -> NodePush {
    match r.and_then(|v| serde_json::from_value::<FleetPushResult>(v).map_err(|e| CtlError::Other(format!("fleet.push result: {e}")))) {
        Ok(res) => {
            let mut np = NodePush::default();
            for o in res.docs {
                np.versions.insert(o.kind.clone(), o.version);
                if np.error.is_none() {
                    if let Some(e) = o.error {
                        np.error = Some(format!("{} v{}: {e}", o.kind, o.version));
                        np.reason = Some(e);
                    }
                }
            }
            np
        }
        Err(e) => NodePush { versions: BTreeMap::new(), reason: e.reason(), error: Some(e.to_string()) },
    }
}

impl Controller {
    // ------------------------------------------------------------ reads

    /// The newest signed roster.
    pub fn roster(&self) -> Option<(u64, Roster)> { self.docs.current(DocKind::Roster) }

    /// The newest signed policy (rules + consent).
    pub fn policy(&self) -> Option<(u64, FleetPolicy)> { self.docs.current(DocKind::Policy) }

    /// The newest signed placement.
    pub fn placement(&self) -> Option<(u64, Placement)> { self.docs.current(DocKind::Placement) }

    /// The newest signed network config.
    pub fn network(&self) -> Option<(u64, NetworkConfig)> { self.docs.current(DocKind::Network) }

    /// Versions of the held signed docs.
    pub fn doc_versions(&self) -> BTreeMap<DocKind, u64> { self.docs.store.versions() }

    /// The newest signed doc of `kind` (as pushed).
    pub fn signed_doc(&self, kind: DocKind) -> Option<mmux_fleet::SignedDoc> { self.docs.store.get(kind) }

    /// The topology of the held network + roster docs.
    pub fn topology(&self) -> Topology {
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        topology(self.network().map(|n| n.1).as_ref(), &roster)
    }

    /// Registered app manifests.
    pub fn apps(&self) -> BTreeMap<String, AppManifest> { self.docs.lock().apps.clone() }

    /// Facts gathered from nodes (`fleet.facts`), by node.
    pub fn facts(&self) -> BTreeMap<String, Facts> { self.docs.lock().facts.clone() }

    /// Control failovers in flight.
    pub fn fences(&self) -> Vec<Fence> { self.docs.lock().fences.clone() }

    /// node → unreachable since (ms, the `now_ms` of the tick that saw it).
    pub fn down_since(&self) -> BTreeMap<String, u64> { self.docs.lock().down_since.clone() }

    /// The labels `node` gets on enrollment: `set_labels` override, else config.
    pub fn labels_for(&self, node: &str) -> BTreeSet<String> {
        let g = self.docs.lock();
        g.labels.get(node).or_else(|| g.config.labels.get(node)).cloned().unwrap_or_default()
    }

    pub fn config(&self) -> CtlConfig { self.docs.lock().config.clone() }

    /// Set the configuration (control node, config.toml labels). Takes effect
    /// on the next roster change (enroll, set_labels, set_network).
    pub fn set_config(&self, cfg: CtlConfig) { self.docs.lock().config = cfg; }

    // ------------------------------------------------------------ signing

    fn key(&self) -> Result<FleetKey> {
        let key = self.keys.fleet_key()?;
        // first signing pins the key in the controller's own store; another
        // key later → fleet_mismatch (never sign over docs of another fleet)
        self.docs.store.pin(&key.public())?;
        Ok(key)
    }

    fn sign<T: Serialize>(&self, key: &FleetKey, kind: DocKind, doc: &T) -> Result<u64> {
        let version = self.docs.version(kind) + 1;
        let signed = sign_doc(kind, version, doc, key, wall_ms())?;
        self.docs.store.accept(&signed, &key.public())?;
        tracing::info!(kind = kind.as_str(), version, "fleetctl: signed");
        Ok(version)
    }

    /// Sign `doc` as a new version of `kind` unless it equals the held one.
    fn sign_if_changed<T: Serialize + serde::de::DeserializeOwned + PartialEq>(&self, key: &FleetKey, kind: DocKind, doc: &T) -> Result<bool> {
        if self.docs.current::<T>(kind).is_some_and(|(_, held)| held == *doc) {
            return Ok(false);
        }
        self.sign(key, kind, doc)?;
        Ok(true)
    }

    /// Re-derive the roster flags (control, hub, fleet key) and sign when they changed.
    fn refresh_roster(&self, key: &FleetKey, roster: Roster) -> Result<bool> {
        let cfg = self.config();
        let net = self.network().map(|n| n.1);
        let r = with_flags(roster, key.public().as_b64(), &cfg, net.as_ref());
        self.sign_if_changed(key, DocKind::Roster, &r)
    }

    /// The policy doc with built-ins exists (signed v1 on first use).
    fn ensure_policy(&self, key: &FleetKey) -> Result<()> {
        if self.policy().is_none() {
            let (apps, agents) = {
                let g = self.docs.lock();
                (g.apps.clone(), g.config.agents)
            };
            self.sign(key, DocKind::Policy, &FleetPolicy { rules: policy_rules(&apps, agents), consent: BTreeMap::new() })?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ pushing

    fn held_docs(&self) -> Vec<SignedDocWire> { DocKind::ALL.into_iter().filter_map(|k| self.docs.store.get(k)).map(Into::into).collect() }

    /// Push every held doc to `targets` concurrently; record what each acked.
    async fn push_to(&self, targets: &BTreeSet<String>) -> BTreeMap<String, NodePush> {
        let docs = self.held_docs();
        let mut out = BTreeMap::new();
        if docs.is_empty() || targets.is_empty() {
            return out;
        }
        let params = match serde_json::to_value(FleetPushParams { docs }) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(err = %e, "fleetctl: encode fleet.push params");
                for t in targets {
                    out.insert(t.clone(), NodePush { error: Some(format!("encode: {e}")), ..Default::default() });
                }
                return out;
            }
        };
        let mut set = JoinSet::new();
        for node in targets {
            let (link, node, params): (Arc<dyn FleetLink>, String, serde_json::Value) = (self.link.clone(), node.clone(), params.clone());
            set.spawn(async move {
                let r = link.call(&node, "fleet.push", params).await;
                (node, push_outcome(r))
            });
        }
        while let Some(j) = set.join_next().await {
            let Ok((node, np)) = j else { continue };
            if np.error.is_some() {
                tracing::warn!(%node, err = np.error.as_deref().unwrap_or_default(), reason = np.reason.as_deref().unwrap_or_default(), "fleetctl: doc push failed");
            }
            let mut g = self.docs.lock();
            let acked = g.acked.entry(node.clone()).or_default();
            for (k, v) in &np.versions {
                if let Ok(kind) = k.parse::<DocKind>() {
                    acked.insert(kind, *v);
                }
            }
            drop(g);
            out.insert(node, np);
        }
        out
    }

    /// Every roster node reachable now, plus every hub node (tried even when
    /// not reported reachable: a hub may be reached through another link).
    fn push_targets(&self) -> (BTreeSet<String>, BTreeSet<String>) {
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let reach = self.link.reachable();
        let hubs: BTreeSet<String> = roster.hubs().into_iter().collect();
        let mut targets = BTreeSet::new();
        let mut skipped = BTreeSet::new();
        for n in roster.machines.keys() {
            if reach.contains(n) || hubs.contains(n) {
                targets.insert(n.clone());
            } else {
                skipped.insert(n.clone());
            }
        }
        (targets, skipped)
    }

    async fn push_locked(&self) -> PushReport {
        let (targets, skipped) = self.push_targets();
        let mut report = PushReport { nodes: self.push_to(&targets).await };
        // f58: delivered = the node acked every held version; repeat until it did or PUSH_RETRY ran out
        let again = |r: &PushReport, n: &String| r.nodes.get(n).is_none_or(transient) || r.nodes.get(n).is_some_and(|np| np.error.is_none() && self.behind(n));
        let end = Instant::now() + PUSH_RETRY;
        let mut wait = PUSH_BACKOFF;
        loop {
            let retry: BTreeSet<String> = targets.iter().filter(|n| again(&report, n)).cloned().collect();
            if retry.is_empty() || Instant::now() + wait > end {
                break;
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(2));
            tracing::info!(nodes = ?retry, "fleetctl: push: again (not every held doc acked)");
            report.nodes.extend(self.push_to(&retry).await);
        }
        let held = self.docs.store.versions();
        for n in &targets {
            if let Some(np) = report.nodes.get_mut(n) {
                if np.error.is_none() && self.behind(n) {
                    let have: Vec<String> = held.iter().map(|(k, v)| format!("{} v{} (holds v{})", k.as_str(), v, self.acked(n, *k))).collect();
                    tracing::warn!(node = %n, held = %have.join(", "), "fleetctl: node did not ack every doc within the retry window");
                    np.error = Some(format!("{n} did not take every doc within {} s: {}", PUSH_RETRY.as_secs(), have.join(", ")));
                }
            }
        }
        if !skipped.is_empty() {
            tracing::debug!(nodes = ?skipped, "fleetctl: push skipped unreachable nodes");
        }
        for n in skipped {
            report.nodes.insert(n.clone(), NodePush { error: Some(format!("{n} is unreachable")), ..Default::default() });
        }
        report
    }

    /// Is `node` behind (has not acked every held doc version)?
    fn behind(&self, node: &str) -> bool {
        let held = self.docs.store.versions();
        let g = self.docs.lock();
        let acked = g.acked.get(node);
        held.iter().any(|(k, v)| acked.and_then(|a| a.get(k)).is_none_or(|a| a < v))
    }

    fn acked(&self, node: &str, kind: DocKind) -> u64 { self.docs.lock().acked.get(node).and_then(|a| a.get(&kind)).copied().unwrap_or(0) }

    async fn fetch_facts(&self, node: &str) {
        match self.link.call(node, "fleet.facts", serde_json::json!({})).await.and_then(|v| serde_json::from_value::<Facts>(v).map_err(|e| CtlError::Other(e.to_string()))) {
            Ok(f) => {
                self.docs.lock().facts.insert(node.to_owned(), f);
            }
            Err(e) => tracing::debug!(%node, "fleetctl: fleet.facts: {e}"),
        }
    }

    // ------------------------------------------------------------ API

    /// §9.2: `fleet.enroll` on `node`, add it to the roster, sign, push.
    pub async fn enroll(&self, node: &str) -> Result<MachineIdentity> {
        let _op = self.docs.op.lock().await;
        if !label_ok(node) {
            return Err(CtlError::Invalid(vec![Diag::whole(format!("bad node name `{node}`"))]));
        }
        let key = self.key()?;
        let id = self.enroll_locked(&key, node, "fleet.enroll").await?;
        drop(_op);
        self.follow_roster("enroll").await; // GH #13: a new machine may match `every` roles
        Ok(id)
    }

    /// `mmux fleet enroll <node> --replace-key` (GH #6): like [`enroll`](Self::enroll),
    /// but `node` replaces the fleet key it has pinned with this controller's
    /// (`fleet.replace_key`: it drops the old fleet's docs and the app instances
    /// they placed). The caller has confirmed (tty or `--yes`).
    ///
    /// When the controller's own doc store is pinned to another key (the old
    /// fleet key is lost but its docs are still here) those docs can never be
    /// signed again: they are dropped too, with the registered apps and fences
    /// that went with them (`labels.toml` stays). Only the key from
    /// [`KeyProvider`](crate::KeyProvider) is ever sent.
    pub async fn enroll_replacing_key(&self, node: &str) -> Result<MachineIdentity> {
        let _op = self.docs.op.lock().await;
        if !label_ok(node) {
            return Err(CtlError::Invalid(vec![Diag::whole(format!("bad node name `{node}`"))]));
        }
        let key = self.keys.fleet_key()?;
        if self.docs.store.replace_pin(&key.public())? {
            tracing::warn!(fleet = %key.public().fingerprint(), "fleetctl: the controller's docs were signed by another fleet key: dropped");
            self.docs.save_apps(&BTreeMap::new())?;
            self.docs.save_fences(&[])?;
            let mut g = self.docs.lock();
            g.apps.clear();
            g.fences.clear();
            g.acked.clear();
        }
        let key = self.key()?;
        let id = self.enroll_locked(&key, node, "fleet.replace_key").await?;
        drop(_op);
        self.follow_roster("enroll").await; // GH #13
        Ok(id)
    }

    /// `method` (`fleet.enroll` | `fleet.replace_key`) on `node`, then the roster, policy and push.
    async fn enroll_locked(&self, key: &FleetKey, node: &str, method: &str) -> Result<MachineIdentity> {
        let fleet_pub = key.public().as_b64().to_owned();
        let v = self.link.call(node, method, serde_json::json!({ "node": node, "fleet_pub": fleet_pub })).await?;
        let id: MachineIdentity = serde_json::from_value(v).map_err(|e| CtlError::Other(format!("{node}: {method} result: {e}")))?;
        if id.sign_pub.is_empty() {
            return Err(CtlError::Other(format!("{node}: enrolled without a machine key")));
        }
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let prev = roster.machine(node).cloned();
        let enrolled_ms = prev.as_ref().filter(|p| p.sign_pub == id.sign_pub).map_or_else(wall_ms, |p| p.enrolled_ms);
        let m = Machine { sign_pub: id.sign_pub.clone(), labels: self.labels_for(node), enrolled_ms, ..Default::default() };
        self.refresh_roster(key, roster.with_machine(node, m))?;
        self.ensure_policy(key)?;
        if method == "fleet.replace_key" {
            // it holds none of our docs now: push every version again
            self.docs.lock().acked.remove(node);
        }
        self.fetch_facts(node).await;
        self.push_locked().await;
        Ok(id)
    }

    /// Push the newest docs to every reachable node and every hub.
    pub async fn push_docs(&self) -> Result<PushReport> {
        let _op = self.docs.op.lock().await;
        Ok(self.push_locked().await)
    }

    /// Replace an enrolled machine's labels (a new roster version; also kept in
    /// `labels.toml`). A machine not in the roster → an error naming `mmux
    /// fleet enroll` and nothing is stored (GH #5: labels on a machine that
    /// never enrolled place nothing).
    ///
    /// GH #13: placement follows: a changed roster re-places every installed app
    /// ([`replace`](Self::replace)): instances on machines that no longer match stop,
    /// `every` roles start on machines that now match. What moved is returned; a
    /// re-placement that fails is logged and in [`Replaced::warnings`] (the labels stay).
    pub async fn set_labels(&self, node: &str, labels: BTreeSet<String>) -> Result<Replaced> {
        let bad: Vec<Diag> = labels.iter().filter(|l| !label_ok(l)).map(|l| Diag::whole(format!("bad label `{l}` (letters, digits, . _ : -)"))).collect();
        if !bad.is_empty() {
            return Err(CtlError::Invalid(bad));
        }
        {
            let _op = self.docs.op.lock().await;
            let Some((_, roster)) = self.roster().filter(|(_, r)| r.machine(node).is_some()) else {
                return Err(CtlError::Other(format!("{node} is not enrolled: run mmux fleet enroll {node}")));
            };
            let all = {
                let mut g = self.docs.lock();
                g.labels.insert(node.to_owned(), labels.clone());
                g.labels.clone()
            };
            self.docs.save_labels(&all)?;
            let key = self.key()?;
            if !self.refresh_roster(&key, roster.set_labels(node, labels))? {
                return Ok(Replaced::default());
            }
            self.push_locked().await;
        }
        Ok(self.follow_roster("labels").await)
    }

    /// Parse network.toml (any `Diag` → refused, nothing pushed), sign, push.
    pub async fn set_network(&self, text: &str) -> Result<()> {
        let net = network::parse(text).map_err(CtlError::Invalid)?;
        let _op = self.docs.op.lock().await;
        let key = self.key()?;
        let mut changed = self.sign_if_changed(&key, DocKind::Network, &net)?;
        if let Some((_, roster)) = self.roster() {
            changed |= self.refresh_roster(&key, roster)?;
        }
        if changed {
            self.push_locked().await;
        }
        Ok(())
    }

    /// Replace apps / consent / placement (each `Some` field); the docs that
    /// change get one new version each; then push. f28's seam.
    pub async fn update_docs(&self, u: DocUpdate) -> Result<PushReport> {
        let _op = self.docs.op.lock().await;
        let key = self.key()?;
        if let Some(apps) = &u.apps {
            self.docs.save_apps(apps)?;
            self.docs.lock().apps = apps.clone();
        }
        if u.apps.is_some() || u.consent.is_some() {
            let (apps, agents) = {
                let g = self.docs.lock();
                (g.apps.clone(), g.config.agents)
            };
            let consent = u.consent.clone().or_else(|| self.policy().map(|p| p.1.consent)).unwrap_or_default();
            self.sign_if_changed(&key, DocKind::Policy, &FleetPolicy { rules: policy_rules(&apps, agents), consent })?;
        }
        if let Some(p) = &u.placement {
            self.sign_if_changed(&key, DocKind::Placement, p)?;
        }
        Ok(self.push_locked().await)
    }

    /// Reachability, retries, failover (fence → all hubs ack → commit).
    /// GH #13: a machine reachable again → re-place (a label it got while it
    /// was down, or a bundle it could not take then, places it now).
    pub async fn tick(&self, now_ms: u64) -> Result<Vec<CtlEvent>> {
        let events = self.tick_locked(now_ms).await?;
        if events.iter().any(|e| matches!(e, CtlEvent::NodeUp { .. })) {
            self.follow_roster("node up").await;
        }
        Ok(events)
    }

    async fn tick_locked(&self, now_ms: u64) -> Result<Vec<CtlEvent>> {
        let _op = self.docs.op.lock().await;
        let mut events = Vec::new();
        let Some((_, roster)) = self.roster() else { return Ok(events) };

        // 1. reachability
        let reach = self.link.reachable();
        {
            let mut g = self.docs.lock();
            for n in roster.machines.keys() {
                if reach.contains(n) {
                    if g.down_since.remove(n).is_some() {
                        tracing::info!(node = %n, "fleetctl: node reachable again");
                        events.push(CtlEvent::NodeUp { node: n.clone() });
                    }
                } else if !g.down_since.contains_key(n) {
                    g.down_since.insert(n.clone(), now_ms);
                    tracing::warn!(node = %n, "fleetctl: node unreachable");
                    events.push(CtlEvent::NodeDown { node: n.clone(), since_ms: now_ms });
                }
            }
        }
        let need_facts: Vec<String> = {
            let g = self.docs.lock();
            reach.iter().filter(|n| roster.machines.contains_key(*n) && !g.facts.contains_key(*n)).cloned().collect()
        };
        for n in need_facts {
            self.fetch_facts(&n).await;
        }

        // 2. nodes behind (unreachable at the last push, or after a restart)
        let (targets, _) = self.push_targets();
        let behind: BTreeSet<String> = targets.into_iter().filter(|n| self.behind(n)).collect();
        for (node, np) in self.push_to(&behind).await {
            if np.error.is_none() {
                events.push(CtlEvent::Pushed { node, versions: np.versions });
            }
        }

        // 3. fences in flight: commit when every hub acked the fence
        if self.check_fences(&mut events)? {
            let (targets, _) = self.push_targets();
            self.push_to(&targets).await;
        }

        // 4. failover
        self.failover(now_ms, &reach, &mut events).await?;
        Ok(events)
    }

    async fn failover(&self, now_ms: u64, reach: &BTreeSet<String>, events: &mut Vec<CtlEvent>) -> Result<()> {
        let (Some((_, roster)), Some((_, current))) = (self.roster(), self.placement()) else { return Ok(()) };
        let net = self.network().map(|n| n.1);
        let topo = topology(net.as_ref(), &roster);
        let (apps, fences, down_since, facts) = {
            let g = self.docs.lock();
            (g.apps.clone(), g.fences.clone(), g.down_since.clone(), g.facts.clone())
        };
        let mut placement = current.clone();
        let mut fenced = Vec::new();
        for (app, ap) in &current.apps {
            let Some(m) = apps.get(app) else { continue };
            for (role, rp) in &ap.roles {
                let Some(r) = m.roles.get(role) else { continue };
                if fences.iter().any(|f| f.app == *app && f.role == *role) {
                    continue;
                }
                let down: Vec<&String> = rp.nodes.iter().filter(|n| !reach.contains(*n)).collect();
                let since = down.iter().filter_map(|n| down_since.get(*n)).min().copied();
                if !placement::failover_due(rp, since, now_ms, placement::failover_after_ms(r), r.effective_failover()) {
                    continue;
                }
                tracing::info!(%app, %role, down = ?down, "fleetctl: failover due");
                // solve this app alone with the holder down: sticky drops it
                let one: BTreeMap<String, (AppManifest, String)> = [(app.clone(), (m.clone(), ap.bundle.clone()))].into();
                let input = placement::SolveInput { manifests: &one, roster: &roster, facts: &facts, topology: &topo, current: Some(&current), reachable: reach, down_since: &down_since, now_ms };
                let solved = match placement::solve(&input) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(%app, %role, "fleetctl: failover: no new holder: {}", e.iter().map(|e| format!("{} {}", e.reason, e.detail)).collect::<Vec<_>>().join("; "));
                        continue;
                    }
                };
                let nodes: Vec<String> = solved.apps.get(app).and_then(|a| a.roles.get(role)).map(|rp| rp.nodes.iter().filter(|n| reach.contains(*n)).cloned().collect()).unwrap_or_default();
                let Some(holder) = nodes.first().cloned() else {
                    tracing::warn!(%app, %role, "fleetctl: failover: no reachable candidate");
                    continue;
                };
                // f06's fence moves the role to one holder; a count > 1 role keeps every new node
                placement = placement::fence(&placement, app, role, &holder);
                let epoch = match placement.apps.get_mut(app).and_then(|a| a.roles.get_mut(role)) {
                    Some(f) => {
                        f.nodes = nodes;
                        f.epoch
                    }
                    None => continue,
                };
                fenced.push(Fence { app: app.clone(), role: role.clone(), version: 0, epoch, holder, from: down.into_iter().cloned().collect(), hubs: Vec::new() });
            }
        }
        if fenced.is_empty() {
            return Ok(());
        }
        let key = self.key()?;
        let version = self.sign(&key, DocKind::Placement, &placement)?;
        for f in &mut fenced {
            f.version = version;
            f.hubs = hubs_for_app(&f.app, &[&current, &placement], &roster, net.as_ref());
            tracing::info!(app = %f.app, role = %f.role, version, holder = %f.holder, hubs = ?f.hubs, "fleetctl: fenced");
            events.push(CtlEvent::Fenced { app: f.app.clone(), role: f.role.clone(), version, new_holder: f.holder.clone() });
        }
        let all = {
            let mut g = self.docs.lock();
            g.fences.extend(fenced.iter().cloned());
            g.fences.clone()
        };
        self.docs.save_fences(&all)?;
        let (targets, _) = self.push_targets();
        let hubs: BTreeSet<String> = fenced.iter().flat_map(|f| f.hubs.iter().cloned()).collect();
        self.push_to(&targets.union(&hubs).cloned().collect()).await;
        for f in &fenced {
            let missing = self.missing_acks(f);
            if !missing.is_empty() {
                events.push(CtlEvent::WaitingForHubs { app: f.app.clone(), role: f.role.clone(), version: f.version, missing });
            }
        }
        Ok(())
    }

    /// GH #13: sign `placement` (a re-placement after a roster change or an operator hold),
    /// fencing each of `moves` exactly as a control failover does: the role's epoch is
    /// already bumped and `committed = false` in `placement`; a [`Fence`] per move waits for
    /// every hub of the app's fabrics. Push; the fences whose hubs all acked commit at once
    /// (v+2, pushed again), the others on a later [`tick`](Self::tick). Unchanged → nothing.
    pub(crate) async fn sign_placement(&self, placement: &Placement, moves: Vec<Move>) -> Result<(PushReport, Vec<CtlEvent>)> {
        let _op = self.docs.op.lock().await;
        let mut events = Vec::new();
        let key = self.key()?;
        let before = self.placement().map(|p| p.1).unwrap_or_default();
        if !self.sign_if_changed(&key, DocKind::Placement, placement)? {
            return Ok((PushReport::default(), events));
        }
        let version = self.docs.version(DocKind::Placement);
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let net = self.network().map(|n| n.1);
        let mut fenced = Vec::new();
        for m in moves {
            let Some(rp) = placement.apps.get(&m.app).and_then(|a| a.roles.get(&m.role)).filter(|rp| !rp.committed) else { continue };
            let hubs = hubs_for_app(&m.app, &[&before, placement], &roster, net.as_ref());
            tracing::info!(app = %m.app, role = %m.role, version, holder = %m.holder, from = ?m.from, hubs = ?hubs, "fleetctl: re-placed: fenced");
            events.push(CtlEvent::Fenced { app: m.app.clone(), role: m.role.clone(), version, new_holder: m.holder.clone() });
            fenced.push(Fence { app: m.app, role: m.role, version, epoch: rp.epoch, holder: m.holder, from: m.from, hubs });
        }
        if !fenced.is_empty() {
            let all = {
                let mut g = self.docs.lock();
                g.fences.retain(|f| !fenced.iter().any(|n| n.app == f.app && n.role == f.role));
                g.fences.extend(fenced);
                g.fences.clone()
            };
            self.docs.save_fences(&all)?;
        }
        let mut report = self.push_locked().await;
        if self.check_fences(&mut events)? {
            report = self.push_locked().await;
        }
        Ok((report, events))
    }

    /// Hubs of `f` that have not acked placement ≥ `f.version`.
    fn missing_acks(&self, f: &Fence) -> Vec<String> { f.hubs.iter().filter(|h| self.acked(h, DocKind::Placement) < f.version).cloned().collect() }

    /// Commit every fence all of whose hubs acked; report the others.
    /// `true` = a new placement was signed (push it).
    fn check_fences(&self, events: &mut Vec<CtlEvent>) -> Result<bool> {
        let fences = self.fences();
        if fences.is_empty() {
            return Ok(false);
        }
        let mut keep = Vec::new();
        let mut commit = Vec::new();
        let current = self.placement().map(|p| p.1).unwrap_or_default();
        for f in fences {
            let still = current.apps.get(&f.app).and_then(|a| a.roles.get(&f.role)).is_some_and(|rp| !rp.committed && rp.epoch == f.epoch);
            if !still {
                tracing::info!(app = %f.app, role = %f.role, "fleetctl: fence superseded by a newer placement");
                continue;
            }
            let missing = self.missing_acks(&f);
            if missing.is_empty() {
                commit.push(f);
            } else {
                events.push(CtlEvent::WaitingForHubs { app: f.app.clone(), role: f.role.clone(), version: f.version, missing });
                keep.push(f);
            }
        }
        let committed = !commit.is_empty();
        if committed {
            let key = self.key()?;
            let mut p = current;
            for f in &commit {
                p = placement::commit(&p, &f.app, &f.role);
            }
            let version = self.sign(&key, DocKind::Placement, &p)?;
            for f in &commit {
                tracing::info!(app = %f.app, role = %f.role, version, holder = %f.holder, "fleetctl: committed");
                events.push(CtlEvent::Committed { app: f.app.clone(), role: f.role.clone(), version, holder: f.holder.clone() });
            }
        }
        self.docs.lock().fences = keep.clone();
        self.docs.save_fences(&keep)?;
        Ok(committed)
    }
}
