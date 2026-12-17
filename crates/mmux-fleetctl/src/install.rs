//! Plan (placement + consent), apply, remove, rollback, rollout (CONTRACTS
//! §9.4, §9.5, §9.7; bead f28).
//!
//! ```text
//!  plan(staged)   fleet.facts on every reachable node (old daemons → warning) ─► solve (sticky, current
//!                 placement; other apps untouched) ─► consent::plan vs the installed consent + talk_diff
//!                 ─► warnings (old_daemon, unreachable, driver, secret_missing). Mutates nothing.
//!  apply(plan, approval)
//!     declined ─► ConsentRequired (nothing pushed)
//!     1. every node (≤ 4 at once): have ─► put missing (≤ 4 in flight) ─► commit
//!        any node fails ─► report, STOP: no docs, nothing activated anywhere
//!     2. update_docs{apps, consent, placement} (f27: sign policy + placement, push)
//!     3. bundle.activate on every node the docs reached
//!     4. wait ≤ 60 s: every placed (role, node) `running` at the new tree8 (app.status); while the only
//!        unmet instances are `starting` at that tree8, up to 5 min (GH #1: a slow first exec is not a failure)
//!        GH #12: an `every` role on no machine has no (role, node) to wait for: not a failure, a plan
//!        warning (`empty_role`)
//!     ─► InstallReport{per node ok | error, instances, chunks_sent}
//!  replace(only?)  GH #13, also after every roster change (labels, enroll, node up): solve again (holds
//!                  carried) ─► the bundle (cache) to machines new to an app ─► sign placement, a moved count
//!                  role fenced as failover fences it ─► push (commit when every hub acked) ─► activate
//!  hold(app, role, node?, stop|start)   `mmux apps stop|start`: AppPlacement.held in the signed placement
//!                  ─► replace(app) (a held count role with nowhere to go is refused, nothing changed)
//!  rollback(app, tree)   one of the last 3 installed trees (cache) ─► plan ─► apply (no new grants)
//!  rollout(app, nodes)   the newest staged tree on `nodes` only (AppPlacement.bundle_by_node)
//!  remove(app)           docs without the app ─► instances stop ─► bundle.remove{app} everywhere
//! ```
//!
//! A retry of an interrupted apply resumes: `have` skips the chunks already
//! on a node and `commit` of a committed tree is a no-op.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use mmux_fleet::{consent, placement, seal::SecretDocs, AppManifest, AppPlacement, Consent, ConsentPlan, Diag, Facts, Grant, PlanWarning, Runtime};
use mmux_proto::{
    fleet::{reason, AppStatusParams, AppStatusResult, BundleActivateParams, BundleInfo, BundleRemoveParams, InstanceState, InstanceStatus},
    handshake::caps,
    ErrorCode, RpcError,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::{
    api::{Approval, Controller, CtlError, FleetLink, InstallPlan, InstallReport, NodeOutcome, Result, Staged},
    docs::DocUpdate,
    push::{call, push_bundle, NODES_IN_FLIGHT},
    stage::{self, KEEP},
};

/// How long `apply` waits for every instance to run.
pub const WAIT_RUNNING: Duration = Duration::from_secs(60);
/// GH #1: how many [`WAIT_RUNNING`]s (the controller's running wait) `apply` keeps waiting while every unmet
/// instance is `starting` at the wanted version. `starting` is a state the supervisor leaves on its own (spawn →
/// `running`, or `running` at most `ready_wait` after the spawn), but the spawn itself is the OS exec of a
/// binary the node just received, and macOS holds the first exec of a new file while it assesses it: tens of
/// seconds, more on a loaded machine. That is a slow start, not a failed one; a crash (`backoff`, `failed`), a
/// missing instance or an unreachable node is still reported when the running wait ends.
pub const STARTING_WAITS: u32 = 5;
/// `fleet.facts` per node during `plan`.
pub const FACTS_TIMEOUT: Duration = Duration::from_secs(5);
/// `app.status` poll interval while waiting.
pub const POLL: Duration = Duration::from_millis(200);

/// [`PlanWarning::reason`]s besides §13 `old_daemon` / `not_in_roster`.
pub mod warn {
    pub const OLD_DAEMON: &str = mmux_proto::fleet::reason::OLD_DAEMON;
    /// A roster node did not answer (not considered for new placement).
    pub const UNREACHABLE: &str = "unreachable";
    /// The app ships a link driver (exec pinned by sha256).
    pub const DRIVER: &str = "driver";
    /// A `[[secrets]]` entry has no value in the control node's store.
    pub const SECRET_MISSING: &str = "secret_missing";
    /// GH #12: an `every` role matches no machine now (an empty pool; the install still goes ahead).
    pub const EMPTY_ROLE: &str = "empty_role";
    /// GH #13: a role is stopped on some machines (or everywhere) by `mmux apps stop`; the install keeps it so.
    pub const HELD: &str = "held";
}

/// f28's controller state: installs are serialized; the running wait is tunable.
#[derive(Debug)]
pub struct InstallState {
    pub(crate) op: tokio::sync::Mutex<()>,
    wait_ms: AtomicU64,
}

impl Default for InstallState {
    fn default() -> Self { Self { op: tokio::sync::Mutex::new(()), wait_ms: AtomicU64::new(WAIT_RUNNING.as_millis() as u64) } }
}

pub(crate) fn invalid(msg: impl Into<String>) -> CtlError { CtlError::Invalid(vec![Diag::whole(msg)]) }

fn wall_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

fn tree8(t: &str) -> &str { &t[..t.len().min(8)] }

/// A process role the supervisor runs (plugin / wasm roles go to the plugin host).
fn supervised(m: &AppManifest, role: &str) -> bool { m.roles.get(role).is_some_and(|r| r.service.runtime == Runtime::Process) }

/// One plugin.toml role (plugin / wasm runtime): installable via `hook.install` on old daemons.
fn plugin_only(m: &AppManifest) -> bool { m.roles.len() == 1 && m.roles.values().all(|r| r.service.runtime != Runtime::Process) }

fn active(s: InstanceState) -> bool { matches!(s, InstanceState::Starting | InstanceState::Running | InstanceState::Unhealthy | InstanceState::Backoff | InstanceState::Scheduled) }

/// Up as installed: a service `running`, a scheduled job `scheduled` (or already `running` a run).
fn up(s: InstanceState) -> bool { matches!(s, InstanceState::Running | InstanceState::Scheduled) }

/// `talk_diff` merged into a consent plan (f07 note: Consent has no talk).
fn merge_talk(cp: &mut ConsentPlan, old: Option<&AppManifest>, new: &AppManifest, previous: Option<&Consent>) {
    if let (Some(old), Some(_)) = (old, previous) {
        let (added, removed) = consent::talk_diff(old, new);
        cp.needs_prompt |= !added.is_empty();
        cp.added.extend(added);
        cp.removed.extend(removed);
    }
}

/// GH #21: `ap` with each held role also on the machines it is held on, for the consent plan
/// only: the machines it would run on without its holds (`free`: the same app solved with the
/// holds lifted, as `apps start` places it) plus each machine named by a `--node` hold that is
/// still enrolled. A role with no hold keeps exactly its placed machines.
fn consent_placement(ap: &AppPlacement, free: Option<&AppPlacement>, roster: &mmux_fleet::Roster) -> AppPlacement {
    let mut out = ap.clone();
    for (role, held) in &ap.held {
        let Some(rp) = out.roles.get_mut(role) else { continue };
        let mut nodes: BTreeSet<String> = rp.nodes.iter().cloned().collect();
        nodes.extend(free.and_then(|f| f.roles.get(role)).into_iter().flat_map(|f| f.nodes.iter().cloned()));
        nodes.extend(held.iter().filter(|n| n.as_str() != mmux_fleet::HOLD_ALL && roster.machines.contains_key(*n)).cloned());
        let extra: Vec<String> = nodes.into_iter().filter(|n| !rp.nodes.contains(n)).collect();
        tracing::debug!(%role, held = ?held, extra = ?extra, "fleetctl: plan: held machines kept in the consent (GH #21)");
        rp.nodes.extend(extra);
    }
    out
}

/// The approved consent; earlier revokes stay revoked (an upgrade never undoes one).
fn approved(cp: &ConsentPlan, deselected: &[(String, Grant)], previous: Option<&Consent>) -> Consent {
    let mut c = consent::approve(cp, deselected);
    if let Some(p) = previous {
        c.revoked = p.revoked.clone();
    }
    c
}

/// What one deploy does: push `staged` to `nodes`, sign `ap` + `consent`, activate on `nodes`.
struct Deploy {
    staged: Arc<Staged>,
    ap: AppPlacement,
    consent: Consent,
    nodes: Vec<String>,
}

impl Controller {
    /// How long `apply` / `rollback` / `rollout` wait for instances to run (default 60 s); [`STARTING_WAITS`] times
    /// that while the only unmet instances are still `starting`.
    pub fn set_wait_running(&self, d: Duration) { self.install.wait_ms.store(d.as_millis() as u64, Ordering::SeqCst); }

    fn wait_running_for(&self) -> Duration { Duration::from_millis(self.install.wait_ms.load(Ordering::SeqCst)) }

    /// Facts of every reachable node (roster or not) plus cached facts of the
    /// unreachable roster nodes → (facts of apps-capable nodes, old daemons, unreachable).
    async fn gather_facts(&self, roster_nodes: &BTreeSet<String>) -> (BTreeMap<String, Facts>, BTreeSet<String>, BTreeSet<String>) {
        let reach = self.link.reachable();
        let mut set = JoinSet::new();
        for n in &reach {
            let (link, n) = (self.link.clone(), n.clone());
            set.spawn(async move {
                let r = tokio::time::timeout(FACTS_TIMEOUT, link.call(&n, "fleet.facts", serde_json::json!({}))).await;
                (n, r)
            });
        }
        let cached = self.facts();
        let (mut facts, mut old, mut down) = (BTreeMap::new(), BTreeSet::new(), BTreeSet::new());
        while let Some(j) = set.join_next().await {
            let Ok((n, r)) = j else { continue };
            match r {
                Ok(Ok(v)) => match serde_json::from_value::<Facts>(v) {
                    Ok(f) if f.caps.iter().any(|c| c == caps::APPS) && f.caps.iter().any(|c| c == caps::BUNDLES2) => {
                        facts.insert(n, f);
                    }
                    _ => {
                        old.insert(n);
                    }
                },
                Ok(Err(CtlError::Rpc { error, .. })) if error.code == ErrorCode::UnknownMethod || mmux_proto::fleet::reason_of(&error) == Some(reason::OLD_DAEMON) => {
                    old.insert(n);
                }
                Ok(Err(e)) => {
                    tracing::debug!(node = %n, "fleetctl: plan: fleet.facts: {e}");
                    down.insert(n);
                }
                Err(_) => {
                    down.insert(n);
                }
            }
        }
        for n in roster_nodes {
            if !reach.contains(n) {
                down.insert(n.clone());
            }
        }
        for n in &down {
            if roster_nodes.contains(n) {
                if let Some(f) = cached.get(n) {
                    facts.insert(n.clone(), f.clone());
                }
            }
        }
        down.retain(|n| roster_nodes.contains(n));
        (facts, old, down)
    }

    /// Facts, placement and consent plan; never mutates anything.
    pub async fn plan(&self, staged: &Staged) -> Result<InstallPlan> {
        let m = &staged.manifest;
        let app = m.name.clone();
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let current = self.placement().map(|p| p.1).unwrap_or_default();
        let policy = self.policy().map(|p| p.1).unwrap_or_default();
        let registered = self.apps();
        let roster_nodes: BTreeSet<String> = roster.machines.keys().cloned().collect();
        let (facts, old, down) = self.gather_facts(&roster_nodes).await;

        let mut warnings = Vec::new();
        for n in &old {
            let text = if plugin_only(m) {
                format!("{n} runs an mmuxd without app bundles (old daemon): {app} is not installed there (plugin-only apps need `hook.install`)")
            } else {
                format!("{n} runs an mmuxd without app bundles (old daemon): multi-role app {app} is refused there")
            };
            warnings.push(PlanWarning { node: Some(n.clone()), reason: warn::OLD_DAEMON.into(), text });
        }
        for n in &down {
            warnings.push(PlanWarning { node: Some(n.clone()), reason: warn::UNREACHABLE.into(), text: format!("{n} is unreachable: no new roles are placed there") });
        }

        // solve every app for the load numbers; only this app's result is used
        let mut manifests: BTreeMap<String, (AppManifest, String)> =
            registered.iter().filter(|(a, _)| **a != app).filter_map(|(a, mm)| current.apps.get(a).map(|ap| (a.clone(), (mm.clone(), ap.bundle.clone())))).collect();
        manifests.insert(app.clone(), (m.clone(), staged.tree.clone()));
        let topo = self.topology();
        let reach = self.link.reachable();
        let down_since = self.down_since();
        let now_ms = wall_ms();
        let solve = |manifests: &BTreeMap<String, (AppManifest, String)>| {
            placement::solve(&placement::SolveInput { manifests, roster: &roster, facts: &facts, topology: &topo, current: Some(&current), reachable: &reach, down_since: &down_since, now_ms })
        };
        let place_err = |errs: Vec<placement::PlaceError>| CtlError::Invalid(errs.into_iter().filter(|e| e.app == app).map(|e| Diag::whole(format!("role {}: {} ({})", e.role, e.reason, e.detail))).collect());
        let solved = match solve(&manifests) {
            Ok(p) => p,
            Err(errs) if errs.iter().any(|e| e.app == app) => {
                for e in errs.iter().filter(|e| e.app == app) {
                    tracing::warn!(%app, role = %e.role, reason = %e.reason, detail = %e.detail, "fleetctl: plan: role cannot be placed");
                }
                return Err(place_err(errs));
            }
            // another app no longer fits: place this one alone
            Err(errs) => {
                tracing::warn!(%app, others = ?errs.iter().map(|e| format!("{}/{}", e.app, e.role)).collect::<Vec<_>>(), "fleetctl: plan: other apps no longer fit; placing this app alone");
                solve(&[(app.clone(), (m.clone(), staged.tree.clone()))].into()).map_err(place_err)?
            }
        };
        let mut ap = solved.apps.get(&app).cloned().ok_or_else(|| invalid(format!("{app}: nothing placed")))?;
        ap.bundle = staged.tree.clone();
        ap.bundle_by_node.clear();
        let mut proposed = current.clone();
        proposed.apps.insert(app.clone(), ap.clone());

        let previous = policy.consent.get(&app);
        // GH #21: a stopped (held) role keeps its consent: its held machines count for the grants
        // (not for instances), so the policy signed here still grants it and `apps start` needs no new consent
        let for_consent = if ap.held.is_empty() {
            ap.clone()
        } else {
            let mut unheld = current.clone();
            if let Some(a) = unheld.apps.get_mut(&app) {
                a.held.clear();
            }
            let alone: BTreeMap<String, (AppManifest, String)> = [(app.clone(), (m.clone(), staged.tree.clone()))].into();
            let free = placement::solve(&placement::SolveInput { manifests: &alone, roster: &roster, facts: &facts, topology: &topo, current: Some(&unheld), reachable: &reach, down_since: &down_since, now_ms });
            consent_placement(&ap, free.ok().as_ref().and_then(|p| p.apps.get(&app)), &roster)
        };
        let mut cp = consent::plan(m, &for_consent, &roster, previous);
        // the schedules say where a job runs now: not on its held machines
        for s in cp.schedules.iter_mut() {
            s.nodes = ap.roles.get(&s.role).map(|rp| rp.nodes.clone()).unwrap_or_default();
            if let Some(r) = m.roles.get(&s.role) {
                (s.text, s.detail) = consent::schedule_words(r, &s.nodes);
            }
        }
        merge_talk(&mut cp, registered.get(&app), m, previous);
        for d in &m.driver {
            warnings.push(PlanWarning { node: None, reason: warn::DRIVER.into(), text: format!("ships link driver {} (sha256 {}…), started by mmuxd on its machines", d.name, tree8(&d.sha256)) });
        }
        for s in &m.secrets {
            if self.secrets.get(&app, &s.name).is_none() {
                warnings.push(PlanWarning { node: None, reason: warn::SECRET_MISSING.into(), text: format!("secret {} has no value yet: `mmux apps secret set {app} {}`", s.name, s.name) });
            }
        }
        for (role, held) in &ap.held {
            let on = if held.contains(mmux_fleet::HOLD_ALL) { "every machine".to_owned() } else { held.iter().cloned().collect::<Vec<_>>().join(", ") };
            let start = if held.contains(mmux_fleet::HOLD_ALL) { format!("mmux apps start {app}/{role}") } else { format!("mmux apps start {app}/{role} --node <machine>") };
            warnings.push(PlanWarning { node: None, reason: warn::HELD.into(), text: format!("role {role}: stopped on {on} (`mmux apps stop`); the install keeps it stopped: `{start}`") });
        }
        for (role, _) in ap.roles.iter().filter(|(r, rp)| rp.nodes.is_empty() && !ap.held.contains_key(*r)) {
            let wh = m.roles.get(role).map(|r| r.place.where_.join(", ")).unwrap_or_default();
            // GH #13: placement follows label changes: a machine that gets the label gets an instance
            let text = if wh.is_empty() { format!("role {role}: 0 machines can run it now; no {role} instance runs") } else { format!("role {role}: 0 machines match {wh}; a {role} instance starts on each machine that comes to match") };
            tracing::info!(%app, %role, r#where = %wh, "fleetctl: plan: every role on no machine (GH #12: not an error)");
            warnings.push(PlanWarning { node: None, reason: warn::EMPTY_ROLE.into(), text });
        }
        cp.warnings.extend(warnings);
        let nodes: Vec<String> = ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
        for (role, rp) in &ap.roles {
            tracing::debug!(%app, %role, nodes = ?rp.nodes, "fleetctl: plan: placed");
        }
        tracing::debug!(%app, version = %m.version, tree = %tree8(&staged.tree), nodes = ?nodes, old = old.len(), down = down.len(), warnings = cp.warnings.len(), needs_consent = cp.needs_prompt, "fleetctl: plan");
        Ok(InstallPlan { staged: staged.clone(), placement: proposed, warnings: cp.warnings.clone(), consent: cp, nodes })
    }

    /// Declined → `ConsentRequired`, nothing pushed; else push bundles, sign
    /// policy + placement, push docs, activate, wait for `running`.
    pub async fn apply(&self, plan: &InstallPlan, approval: Approval) -> Result<InstallReport> {
        let app = plan.staged.manifest.name.clone();
        if !approval.approved {
            tracing::info!(%app, "fleetctl: install declined");
            return Err(CtlError::ConsentRequired);
        }
        let _op = self.install.op.lock().await;
        let mut ap = plan.placement.apps.get(&app).cloned().ok_or_else(|| invalid(format!("the plan has no placement for {app}")))?;
        ap.bundle = plan.staged.tree.clone();
        ap.bundle_by_node.clear();
        let previous = self.policy().and_then(|p| p.1.consent.get(&app).cloned());
        let consent = approved(&plan.consent, &approval.deselected, previous.as_ref());
        self.deploy(Deploy { staged: Arc::new(plan.staged.clone()), ap, consent, nodes: plan.nodes.clone() }).await
    }

    /// Push to every node (≤ [`NODES_IN_FLIGHT`] at once).
    async fn push_all(&self, staged: &Arc<Staged>, nodes: &[String]) -> BTreeMap<String, Result<(BundleInfo, u64)>> {
        let sem = Arc::new(tokio::sync::Semaphore::new(NODES_IN_FLIGHT));
        let mut set = JoinSet::new();
        for n in nodes {
            let (link, staged, n, sem): (Arc<dyn FleetLink>, _, _, _) = (self.link.clone(), staged.clone(), n.clone(), sem.clone());
            set.spawn(async move {
                let _permit = sem.acquire_owned().await;
                let r = push_bundle(&*link, &n, &staged).await;
                (n, r)
            });
        }
        let mut out = BTreeMap::new();
        while let Some(j) = set.join_next().await {
            if let Ok((n, r)) = j {
                if let Err(e) = &r {
                    tracing::warn!(node = %n, "fleetctl: bundle push: {e}");
                }
                out.insert(n, r);
            }
        }
        out
    }

    async fn deploy(&self, d: Deploy) -> Result<InstallReport> {
        let m = d.staged.manifest.clone();
        let app = m.name.clone();
        let tree = d.staged.tree.clone();
        let mut report = InstallReport { app: app.clone(), version: m.version.clone(), tree: tree.clone(), ..Default::default() };
        let started = std::time::Instant::now();
        tracing::info!(%app, version = %m.version, tree = %tree8(&tree), nodes = ?d.nodes, "fleetctl: deploy start");

        // 1. bundles everywhere first; one failure stops everything before any doc or activation
        let pushed = self.push_all(&d.staged, &d.nodes).await;
        report.chunks_sent = pushed.values().filter_map(|r| r.as_ref().ok()).map(|(_, n)| n).sum();
        let failed: Vec<String> = pushed.iter().filter(|(_, r)| r.is_err()).map(|(n, _)| n.clone()).collect();
        if !failed.is_empty() {
            for (n, r) in pushed {
                let o = match r {
                    Ok(_) => NodeOutcome { ok: false, error: Some(format!("not activated: the bundle push failed on {}", failed.join(", "))), reason: None },
                    Err(e) => NodeOutcome { ok: false, reason: e.reason(), error: Some(e.to_string()) },
                };
                report.nodes.insert(n, o);
            }
            tracing::warn!(%app, failed = ?failed, "fleetctl: install stopped before the doc push; nothing activated");
            return Ok(report);
        }

        // 2. sign + push policy (rules + consent) and placement
        let mut placement = self.placement().map(|p| p.1).unwrap_or_default();
        placement.apps.insert(app.clone(), d.ap.clone());
        let mut apps = self.apps();
        apps.insert(app.clone(), m.clone());
        let mut consents = self.policy().map(|p| p.1.consent).unwrap_or_default();
        consents.insert(app.clone(), d.consent.clone());
        let push = match self.update_docs(DocUpdate { apps: Some(apps), consent: Some(consents), placement: Some(placement) }).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(%app, err = %e, "fleetctl: deploy: signing/pushing docs failed");
                return Err(e);
            }
        };
        let mut rec = stage::load_record(&self.state_dir, &app);
        rec.history.retain(|t| *t != tree);
        rec.history.push(tree.clone());
        let extra = rec.history.len().saturating_sub(KEEP);
        rec.history.drain(..extra);
        stage::save_record(&self.state_dir, &app, &rec, &self.placed_trees(&app))?;

        // 3. activate where the docs arrived
        let mut activate = Vec::new();
        for n in &d.nodes {
            match push.nodes.get(n).and_then(|np| np.error.clone().map(|e| (e, np.reason.clone()))) {
                Some((e, reason)) => {
                    tracing::warn!(%app, node = %n, err = %e, "fleetctl: deploy: docs not delivered; not activating");
                    report.nodes.insert(n.clone(), NodeOutcome { ok: false, error: Some(format!("docs not delivered: {e}")), reason });
                }
                None => activate.push(n.clone()),
            }
        }
        let mut set = JoinSet::new();
        for n in activate {
            let (link, p): (Arc<dyn FleetLink>, _) = (self.link.clone(), BundleActivateParams { app: app.clone(), tree: tree.clone() });
            set.spawn(async move {
                let r: Result<BundleInfo> = call(&*link, &n, "bundle.activate", &p).await;
                (n, r)
            });
        }
        while let Some(j) = set.join_next().await {
            if let Ok((n, Err(e))) = j {
                tracing::warn!(%app, node = %n, err = %e, "fleetctl: deploy: bundle.activate failed");
                report.nodes.insert(n, NodeOutcome { ok: false, reason: e.reason(), error: Some(format!("activate: {e}")) });
            }
        }

        // 4. wait for every placed instance
        let (waited, instances) = self.wait_running(&m, &d.ap).await;
        let all: BTreeSet<String> = d.ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).chain(d.nodes.iter().cloned()).collect();
        for n in all {
            if report.nodes.contains_key(&n) {
                continue;
            }
            let o = match waited.get(&n) {
                Some(e) => {
                    tracing::warn!(%app, node = %n, err = %e, "fleetctl: deploy: instance not running after the wait");
                    NodeOutcome { ok: false, error: Some(e.clone()), reason: None }
                }
                None => NodeOutcome { ok: true, ..Default::default() },
            };
            report.nodes.insert(n, o);
        }
        report.instances = instances;
        tracing::info!(%app, tree = %tree8(&tree), sent = report.chunks_sent, ok = report.nodes.values().all(|o| o.ok), dur_ms = started.elapsed().as_millis() as u64, "fleetctl: deployed");
        Ok(report)
    }

    /// `app.status{app}` on `node` (instance `node` = the node asked).
    async fn instances_on(&self, app: &str, node: &str) -> Result<Vec<InstanceStatus>> {
        let r: AppStatusResult = call(&*self.link, node, "app.status", &AppStatusParams { app: Some(app.to_owned()) }).await?;
        Ok(r.instances.into_iter().filter(|i| i.app == app).map(|mut i| {
            i.node = node.to_owned();
            i
        }).collect())
    }

    /// Until every supervised placed `(role, node)` runs its `bundle_for(node)`
    /// tree8, or the wait runs out → node → error text (only failing nodes), instances.
    async fn wait_running(&self, m: &AppManifest, ap: &AppPlacement) -> (BTreeMap<String, String>, Vec<InstanceStatus>) {
        let mut want: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for (role, rp) in &ap.roles {
            if !rp.committed || !supervised(m, role) {
                continue;
            }
            for n in &rp.nodes {
                want.entry(n.clone()).or_default().push((role.clone(), tree8(ap.bundle_for(n)).to_owned()));
            }
        }
        let nodes: BTreeSet<String> = ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).collect();
        let (t0, wait) = (tokio::time::Instant::now(), self.wait_running_for());
        let (deadline, starting_deadline) = (t0 + wait, t0 + wait * STARTING_WAITS); // GH #1
        let mut last: BTreeMap<String, Result<Vec<InstanceStatus>, String>> = BTreeMap::new();
        let mut extended = false;
        loop {
            for n in &nodes {
                if last.get(n).is_some_and(|r| r.as_ref().is_ok_and(|is| satisfied(want.get(n), is))) {
                    continue;
                }
                last.insert(n.clone(), self.instances_on(&m.name, n).await.map_err(|e| e.to_string()));
            }
            let done = nodes.iter().all(|n| last.get(n).is_some_and(|r| r.as_ref().is_ok_and(|is| satisfied(want.get(n), is))));
            let now = tokio::time::Instant::now();
            if done || now >= starting_deadline {
                break;
            }
            if now >= deadline {
                // GH #1: past the running wait, only a start still in progress everywhere keeps us waiting
                let starting = nodes.iter().all(|n| last.get(n).is_some_and(|r| r.as_ref().is_ok_and(|is| only_starting(want.get(n), is))));
                if !starting {
                    break;
                }
                if !extended {
                    extended = true;
                    tracing::info!(app = %m.name, waited_ms = wait.as_millis() as u64, "fleetctl: deploy: instances still starting after the running wait; waiting longer");
                }
            }
            tokio::time::sleep(POLL).await;
        }
        let mut errors = BTreeMap::new();
        let mut instances = Vec::new();
        for n in &nodes {
            match last.remove(n) {
                Some(Ok(is)) => {
                    if !satisfied(want.get(n), &is) {
                        let missing: Vec<String> = want.get(n).into_iter().flatten().filter(|(r, v)| !is.iter().any(|i| i.role == *r && i.version == *v && up(i.state))).map(|(r, v)| {
                            match is.iter().find(|i| i.role == *r) {
                                Some(i) => format!("{r}: {} at {}{}", i.state.as_str(), i.version, i.reason.as_deref().map(|x| format!(" ({x})")).unwrap_or_default()),
                                None => format!("{r}: not running (wanted {v})"),
                            }
                        }).collect();
                        errors.insert(n.clone(), missing.join("; "));
                    }
                    instances.extend(is);
                }
                Some(Err(e)) => {
                    errors.insert(n.clone(), e);
                }
                None => {}
            }
        }
        (errors, instances)
    }

    /// Placement without the app, bundles removed, rules dropped.
    pub async fn remove(&self, app: &str) -> Result<()> {
        let _op = self.install.op.lock().await;
        let current = self.placement().map(|p| p.1).unwrap_or_default();
        let mut apps = self.apps();
        let mut consents = self.policy().map(|p| p.1.consent).unwrap_or_default();
        let had = current.apps.get(app).cloned();
        if had.is_none() && !apps.contains_key(app) && !consents.contains_key(app) {
            return Err(invalid(format!("{app} is not installed")));
        }
        let mut placement = current.clone();
        placement.apps.remove(app);
        apps.remove(app);
        consents.remove(app);
        self.update_docs(DocUpdate { apps: Some(apps), consent: Some(consents), placement: Some(placement) }).await?;

        // instances stop on the doc push; wait before deleting their files
        let placed: BTreeSet<String> = had.iter().flat_map(|ap| ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).chain(ap.bundle_by_node.keys().cloned())).collect();
        let deadline = tokio::time::Instant::now() + self.wait_running_for();
        let mut stuck: BTreeSet<String> = placed.clone();
        loop {
            let mut still = BTreeSet::new();
            for n in &stuck {
                match self.instances_on(app, n).await {
                    Ok(is) if is.iter().any(|i| active(i.state)) => {
                        still.insert(n.clone());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(node = %n, %app, "fleetctl: rm: {e}; it stops the app when the docs reach it");
                    }
                }
            }
            stuck = still;
            if stuck.is_empty() || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let reach = self.link.reachable();
        let targets: BTreeSet<String> = placed.iter().cloned().chain(roster.machines.keys().filter(|n| reach.contains(*n)).cloned()).collect();
        let mut errors: Vec<String> = stuck.iter().map(|n| format!("{n}: {app} did not stop; its bundles stay")).collect();
        for n in targets.iter().filter(|n| !stuck.contains(*n)) {
            let r: Result<serde_json::Value> = call(&*self.link, n, "bundle.remove", &BundleRemoveParams { app: app.to_owned(), tree: None }).await;
            match r {
                Ok(_) => {}
                Err(e) if !placed.contains(n) || e.reason().as_deref() == Some(reason::OLD_DAEMON) || matches!(e, CtlError::Unreachable(_)) => {
                    tracing::debug!(node = %n, %app, "fleetctl: rm: bundle.remove: {e}");
                }
                Err(e) => errors.push(format!("{n}: {e}")),
            }
        }
        stage::forget(&self.state_dir, app);
        tracing::info!(%app, "fleetctl: removed");
        if errors.is_empty() { Ok(()) } else { Err(CtlError::Other(errors.join("; "))) }
    }

    /// Activate one of the last 3 trees (full sha or a unique prefix ≥ 8).
    /// A version needing grants not approved now → `ConsentRequired`.
    pub async fn rollback(&self, app: &str, tree: &str) -> Result<InstallReport> {
        let rec = stage::load_record(&self.state_dir, app);
        let recent: Vec<&String> = rec.history.iter().rev().take(KEEP).collect();
        let hits: Vec<&&String> = recent.iter().filter(|t| t.as_str() == tree || (tree.len() >= 8 && t.starts_with(tree))).collect();
        let [full] = hits.as_slice() else {
            return Err(invalid(format!("{tree} is not one of the last {KEEP} installed versions of {app}: {}", recent.iter().map(|t| tree8(t)).collect::<Vec<_>>().join(", "))));
        };
        let full: &str = full.as_str();
        let dir = stage::stage_dir(&self.state_dir, app, full);
        if !dir.is_dir() {
            return Err(invalid(format!("{app} {} is not in the controller cache", tree8(full))));
        }
        let source = format!("rollback {app} {}", tree8(full));
        let staged = tokio::task::spawn_blocking(move || stage::scan(&dir, &source)).await.map_err(|e| CtlError::Other(format!("rollback: {e}")))??;
        if staged.tree != full {
            return Err(CtlError::Other(format!("{app} {}: the cached copy changed (tree {})", tree8(full), tree8(&staged.tree))));
        }
        tracing::info!(%app, tree = %tree8(full), "fleetctl: rollback");
        let plan = self.plan(&staged).await?;
        if plan.consent.needs_prompt {
            tracing::info!(%app, added = ?plan.consent.added, "fleetctl: rollback needs consent");
            return Err(CtlError::ConsentRequired);
        }
        self.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await
    }

    /// Canary: the staged tree on `nodes` only (`AppPlacement.bundle_by_node`).
    /// New grants on those nodes → `ConsentRequired` (see [`Controller::rollout_with`]).
    pub async fn rollout(&self, app: &str, nodes: &[String]) -> Result<InstallReport> { self.rollout_with(app, nodes, Approval::default()).await }

    /// `rollout` with an answer to the consent sheet; consulted only when the
    /// canary nodes need new grants / talk / drivers.
    pub async fn rollout_with(&self, app: &str, nodes: &[String], approval: Approval) -> Result<InstallReport> {
        let _op = self.install.op.lock().await;
        let rec = stage::load_record(&self.state_dir, app);
        if rec.staged.is_empty() {
            return Err(invalid(format!("nothing staged for {app}: stage a new version first")));
        }
        let current = self.placement().map(|p| p.1).unwrap_or_default();
        let Some(cur) = current.apps.get(app).cloned() else {
            return Err(invalid(format!("{app} is not installed: install it before a rollout")));
        };
        let dir = stage::stage_dir(&self.state_dir, app, &rec.staged);
        let source = format!("rollout {app} {}", tree8(&rec.staged));
        let staged = tokio::task::spawn_blocking(move || stage::scan(&dir, &source)).await.map_err(|e| CtlError::Other(format!("rollout: {e}")))??;
        let m = staged.manifest.clone();
        let placed: BTreeSet<&String> = cur.roles.values().flat_map(|rp| &rp.nodes).collect();
        let canary: BTreeSet<String> = nodes.iter().cloned().collect();
        if canary.is_empty() {
            return Err(invalid("name at least one node for the rollout"));
        }
        if let Some(n) = canary.iter().find(|n| !placed.contains(n)) {
            return Err(invalid(format!("{n} runs no role of {app}")));
        }
        // the canary nodes' roles as the new manifest sees them
        let mut sub = cur.clone();
        for (role, rp) in sub.roles.iter_mut() {
            rp.nodes.retain(|n| canary.contains(n));
            if !rp.nodes.is_empty() && !m.roles.contains_key(role) {
                return Err(invalid(format!("the staged {app} {} has no role {role}", m.version)));
            }
        }
        sub.roles.retain(|_, rp| !rp.nodes.is_empty());
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let previous = self.policy().and_then(|p| p.1.consent.get(app).cloned());
        let mut cp = consent::plan(&m, &sub, &roster, previous.as_ref());
        merge_talk(&mut cp, self.apps().get(app), &m, previous.as_ref());
        if cp.needs_prompt && !approval.approved {
            tracing::info!(%app, added = ?cp.added, "fleetctl: rollout needs consent");
            return Err(CtlError::ConsentRequired);
        }
        tracing::info!(%app, version = %m.version, tree = %tree8(&staged.tree), nodes = ?canary, "fleetctl: rollout");
        let fresh = approved(&cp, &approval.deselected, previous.as_ref());
        let mut consent = previous.unwrap_or_default();
        consent.app = app.to_owned();
        consent.version = m.version.clone();
        for n in &canary {
            consent.grants.insert(n.clone(), fresh.grants.get(n).cloned().unwrap_or_default());
            consent.tools.insert(n.clone(), fresh.tools.get(n).cloned().unwrap_or_default()); // f43
        }
        consent.tools.retain(|_, t| !t.is_empty()); // f43
        consent.drivers.extend(fresh.drivers);
        let mut ap = cur;
        for n in &canary {
            if ap.bundle == staged.tree {
                ap.bundle_by_node.remove(n);
            } else {
                ap.bundle_by_node.insert(n.clone(), staged.tree.clone());
            }
        }
        self.deploy(Deploy { staged: Arc::new(staged), ap, consent, nodes: canary.into_iter().collect() }).await
    }

    /// The control node's `mmux.secret.get` handler (f26): the signed docs
    /// held here + the registered app's `[[secrets]]`. The Mac host (f34, f38)
    /// serves it as a bus sink on the control node's daemon; `requester` is the
    /// hub-verified `msg.from`.
    pub fn serve_secret_get(&self, requester: &str, data: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let placement = self.placement().map(|p| p.1).unwrap_or_default();
        let policy = self.policy().map(|p| p.1).unwrap_or_default();
        let app = data.get("app").and_then(|a| a.as_str()).unwrap_or_default();
        let decls = self.apps().get(app).map(|m| m.secrets.clone()).unwrap_or_default();
        crate::secrets::serve_secret_get(&*self.secrets, &SecretDocs { roster: &roster, placement: &placement, policy: &policy }, &decls, requester, data)
    }
}

// ------------------------------------------------------------------ GH #13: re-placement, holds

/// One role whose machines a re-placement changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleChange {
    pub app: String,
    pub role: String,
    /// Machines that gained an instance.
    pub added: Vec<String>,
    /// Machines whose instance stops.
    pub removed: Vec<String>,
    /// A `count` role moved: fenced (`committed = false`) until every hub acked, like a failover.
    pub fenced: bool,
}

/// What [`Controller::replace`] / [`Controller::hold`] changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Replaced {
    pub changes: Vec<RoleChange>,
    /// What could not be applied (a machine the bundle did not reach, an app that no longer fits).
    pub warnings: Vec<String>,
    /// The placement version signed (0 = nothing changed).
    pub version: u64,
}

/// How [`Controller::hold`] changes a role's holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// `mmux apps stop`.
    Stop,
    /// `mmux apps start`.
    Start,
}

impl Controller {
    /// Re-solve the placement of every installed app (`only`: one app) against the current
    /// roster, facts and operator holds, and apply the difference: a machine that no longer
    /// matches a role's `where` (or is held) loses its instance; an `every` role starts on each
    /// machine that now matches (its bundle is pushed from the controller cache and activated
    /// there); a `count` role that must move is fenced exactly as a control failover moves it
    /// (`epoch + 1`, `committed = false`, committed once every hub acked). Roles with a failover
    /// fence in flight are left alone. An unchanged bundle needs no new chunks: this is what a
    /// re-install of the same tree does too. GH #13.
    pub async fn replace(&self, only: Option<&str>) -> Result<Replaced> {
        let _op = self.install.op.lock().await;
        self.replace_locked(only, None).await
    }

    /// `mmux apps stop|start <app>/<role> [--node N]` (GH #13): an operator hold in the signed
    /// placement ([`AppPlacement::held`]), so it survives daemon restarts, re-installs and
    /// failover. `stop` with a node holds that machine; without one the whole role
    /// ([`HOLD_ALL`](mmux_fleet::HOLD_ALL)): no instance anywhere, and failover does not move a
    /// paused `count` role. A held machine is no candidate for the role: an `every` role just
    /// stops there; a `count` role moves to another matching machine (fenced like a failover),
    /// and when none is left the stop is refused (`no_candidate`; stop the whole role instead).
    /// `start` removes the hold (with a node: that machine's; a whole-role hold is lifted only
    /// by `start` without one). Then the role is placed again ([`replace`](Self::replace)).
    pub async fn hold(&self, app: &str, role: &str, node: Option<&str>, how: Hold) -> Result<Replaced> {
        let _op = self.install.op.lock().await;
        let mut current = self.placement().map(|p| p.1).unwrap_or_default();
        let manifest = self.apps().get(app).cloned();
        let (Some(ap), Some(m)) = (current.apps.get_mut(app), manifest) else { return Err(invalid(format!("{app} is not installed ({})", reason::NO_INSTANCE))) };
        if !m.roles.contains_key(role) {
            return Err(invalid(format!("{app} has no role {role} (roles: {})", m.roles.keys().cloned().collect::<Vec<_>>().join(", "))));
        }
        if let Some(n) = node {
            if !self.roster().is_some_and(|r| r.1.machines.contains_key(n)) {
                return Err(invalid(format!("{n} is not enrolled (machines: {})", self.roster().map(|r| r.1.machines.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default())));
            }
        }
        let all = mmux_fleet::HOLD_ALL.to_owned();
        let held = ap.held.entry(role.to_owned()).or_default();
        match (how, node) {
            (Hold::Stop, None) => *held = BTreeSet::from([all]),
            (Hold::Stop, Some(n)) => {
                if !held.contains(&all) {
                    held.insert(n.to_owned());
                }
            }
            (Hold::Start, None) => held.clear(),
            (Hold::Start, Some(n)) => {
                if held.contains(&all) {
                    return Err(invalid(format!("{app}/{role} is stopped on every machine: `mmux apps start {app}/{role}` starts it everywhere")));
                }
                held.remove(n);
            }
        }
        if held.is_empty() {
            ap.held.remove(role);
        }
        tracing::info!(%app, %role, node = node.unwrap_or("*"), how = ?how, held = ?current.apps.get(app).map(|a| &a.held), "fleetctl: hold");
        self.replace_locked(Some(app), Some(current)).await
    }

    /// GH #13: re-place after a roster change (`why`: labels, enroll, node up); failures are
    /// logged and returned as warnings, never an error of the roster change itself.
    pub(crate) async fn follow_roster(&self, why: &str) -> Replaced {
        match self.replace(None).await {
            Ok(r) => {
                for c in &r.changes {
                    tracing::info!(app = %c.app, role = %c.role, added = ?c.added, removed = ?c.removed, fenced = c.fenced, %why, "fleetctl: placement follows the roster");
                }
                r
            }
            Err(e) => {
                tracing::warn!(%why, err = %e, "fleetctl: re-placement after a roster change failed");
                Replaced { warnings: vec![e.to_string()], ..Default::default() }
            }
        }
    }

    /// [`replace`](Self::replace) under `install.op`; `base` = the placement to start from
    /// (holds edited) instead of the signed one. An error in `only`'s app → `Invalid`, nothing changed.
    async fn replace_locked(&self, only: Option<&str>, base: Option<mmux_fleet::Placement>) -> Result<Replaced> {
        let edited = base.is_some();
        let Some(current) = base.or_else(|| self.placement().map(|p| p.1)) else { return Ok(Replaced::default()) };
        let registered = self.apps();
        let scope: BTreeMap<String, (AppManifest, String)> = current
            .apps
            .iter()
            .filter(|(a, _)| only.is_none_or(|o| o == a.as_str()))
            .filter_map(|(a, ap)| registered.get(a).map(|m| (a.clone(), (m.clone(), ap.bundle.clone()))))
            .collect();
        if scope.is_empty() {
            return match only {
                Some(a) => Err(invalid(format!("{a} is not installed ({})", reason::NO_INSTANCE))),
                None => Ok(Replaced::default()),
            };
        }
        let roster = self.roster().map(|r| r.1).unwrap_or_default();
        let roster_nodes: BTreeSet<String> = roster.machines.keys().cloned().collect();
        let (facts, _old, _down) = self.gather_facts(&roster_nodes).await;
        let topo = self.topology();
        let reach = self.link.reachable();
        let down_since = self.down_since();
        let now_ms = wall_ms();
        let solve = |manifests: &BTreeMap<String, (AppManifest, String)>| {
            placement::solve(&placement::SolveInput { manifests, roster: &roster, facts: &facts, topology: &topo, current: Some(&current), reachable: &reach, down_since: &down_since, now_ms })
        };
        let mut out = Replaced::default();
        let solved = match solve(&scope) {
            Ok(p) => p,
            Err(errs) => {
                let bad: BTreeSet<String> = errs.iter().map(|e| e.app.clone()).collect();
                if let Some(a) = only.filter(|a| bad.contains(*a)) {
                    return Err(CtlError::Invalid(errs.into_iter().filter(|e| e.app == a).map(|e| Diag::whole(format!("role {}: {} ({})", e.role, e.reason, e.detail))).collect()));
                }
                for e in &errs {
                    tracing::warn!(app = %e.app, role = %e.role, reason = %e.reason, detail = %e.detail, "fleetctl: re-place: the app no longer fits; its placement is kept");
                    out.warnings.push(format!("{}/{}: {} ({}); placement kept", e.app, e.role, e.reason, e.detail));
                }
                let rest: BTreeMap<String, (AppManifest, String)> = scope.iter().filter(|(a, _)| !bad.contains(*a)).map(|(a, v)| (a.clone(), v.clone())).collect();
                if rest.is_empty() {
                    return Ok(out);
                }
                solve(&rest).map_err(|errs| CtlError::Other(errs.iter().map(|e| format!("{}/{}: {}", e.app, e.role, e.reason)).collect::<Vec<_>>().join("; ")))?
            }
        };
        let fences = self.fences();
        let mut next = current.clone();
        let mut moves = Vec::new();
        // (app, node) → the tree it must get: machines new to the app
        let mut gained: BTreeMap<(String, String), String> = BTreeMap::new();
        for (app, sap) in &solved.apps {
            let Some(cap) = current.apps.get(app) else { continue };
            let m = &scope[app].0;
            let had: BTreeSet<&String> = cap.roles.values().flat_map(|rp| &rp.nodes).collect();
            let mut nap = cap.clone();
            nap.held = sap.held.clone();
            nap.bundle_by_node = sap.bundle_by_node.clone();
            for (role, srp) in &sap.roles {
                let Some(crp) = cap.roles.get(role) else { continue };
                let Some(r) = m.roles.get(role) else { continue };
                if fences.iter().any(|f| f.app == *app && f.role == *role) {
                    continue; // a failover is moving it: leave it to the fence
                }
                let mut nodes = srp.nodes.clone();
                // a machine we know nothing about now (no facts: unreachable since this controller
                // started) keeps what it runs until it is seen again (tick: node up → re-place); a hold still applies
                let unknown = |n: &String| !facts.contains_key(n) && roster.machine(n).is_some() && !sap.held_on(role, n);
                if r.place.every {
                    let keep: Vec<String> = crp.nodes.iter().filter(|n| !nodes.contains(n) && unknown(n)).cloned().collect();
                    nodes.extend(keep);
                } else if crp.nodes.iter().any(|n| !nodes.contains(n) && unknown(n)) {
                    tracing::info!(%app, %role, holders = ?crp.nodes, "fleetctl: re-place: a holder is unknown now (no facts); the count role stays");
                    continue;
                }
                if nodes == crp.nodes {
                    continue;
                }
                let added: Vec<String> = nodes.iter().filter(|n| !crp.nodes.contains(n)).cloned().collect();
                let removed: Vec<String> = crp.nodes.iter().filter(|n| !nodes.contains(n)).cloned().collect();
                for n in added.iter().filter(|n| !had.contains(n)) {
                    gained.insert((app.clone(), n.clone()), cap.bundle_for(n).to_owned());
                }
                let fenced = !r.place.every && !nodes.is_empty();
                let rp = nap.roles.get_mut(role).expect("role in the current placement");
                rp.nodes = nodes.clone();
                if fenced {
                    rp.epoch = crp.epoch + 1;
                    rp.committed = false;
                    moves.push(crate::docs::Move { app: app.clone(), role: role.clone(), holder: nodes[0].clone(), from: removed.clone() });
                } else if !r.place.every {
                    rp.epoch = crp.epoch + 1;
                }
                out.changes.push(RoleChange { app: app.clone(), role: role.clone(), added, removed, fenced });
            }
            next.apps.insert(app.clone(), nap);
        }

        // the bundle on every machine new to an app, before the docs place anything there
        let mut staged: BTreeMap<String, Result<Arc<Staged>, String>> = BTreeMap::new();
        let mut pushed: BTreeSet<(String, String)> = BTreeSet::new();
        let mut failed: BTreeMap<(String, String), String> = BTreeMap::new();
        for ((app, node), tree) in &gained {
            let s = match staged.get(tree) {
                Some(s) => s.clone(),
                None => {
                    let dir = stage::stage_dir(&self.state_dir, app, tree);
                    let source = format!("{app} {}", tree8(tree));
                    let s = match tokio::task::spawn_blocking(move || stage::scan(&dir, &source)).await {
                        Ok(Ok(s)) if s.tree == *tree => Ok(Arc::new(s)),
                        Ok(Ok(s)) => Err(format!("{app} {}: the cached copy changed (tree {}): install it again", tree8(tree), tree8(&s.tree))),
                        Ok(Err(e)) => Err(format!("{app} {} is not in the controller cache ({e}): install it again", tree8(tree))),
                        Err(e) => Err(e.to_string()),
                    };
                    staged.insert(tree.clone(), s.clone());
                    s
                }
            };
            let r = match s {
                Ok(s) => push_bundle(&*self.link, node, &s).await.map(|_| ()).map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => {
                    pushed.insert((app.clone(), node.clone()));
                }
                Err(e) => {
                    tracing::warn!(%app, %node, err = %e, "fleetctl: re-place: bundle push failed; not placed there");
                    failed.insert((app.clone(), node.clone()), e);
                }
            }
        }
        if !failed.is_empty() {
            // not placed where the bundle did not arrive: an every role leaves the machine out, a count role stays
            for ((app, node), e) in &failed {
                out.warnings.push(format!("{app}: not placed on {node}: {e}; it is placed when it is reachable again or {app} is installed again"));
                let (Some(nap), Some(cap)) = (next.apps.get_mut(app), current.apps.get(app)) else { continue };
                for (role, rp) in nap.roles.iter_mut() {
                    if !rp.nodes.contains(node) {
                        continue;
                    }
                    let every = scope[app].0.roles.get(role).is_some_and(|r| r.place.every);
                    let crp = &cap.roles[role];
                    if every {
                        rp.nodes.retain(|n| n != node);
                    } else {
                        *rp = crp.clone();
                        moves.retain(|mv| !(mv.app == *app && mv.role == *role));
                    }
                    if let Some(c) = out.changes.iter_mut().find(|c| c.app == *app && c.role == *role) {
                        c.added.retain(|n| n != node);
                        if !every {
                            c.removed.clear();
                            c.fenced = false;
                        }
                    }
                }
            }
            out.changes.retain(|c| !c.added.is_empty() || !c.removed.is_empty());
        }
        if next == current && !edited {
            return Ok(out);
        }
        let (push, _events) = self.sign_placement(&next, moves).await?;
        out.version = self.placement().map_or(0, |p| p.0);
        // activate where the bundle went and the docs arrived (the placement starts it)
        for (app, node) in pushed {
            if let Some(e) = push.nodes.get(&node).and_then(|np| np.error.clone()) {
                out.warnings.push(format!("{app}: {node} did not take the docs yet ({e})"));
                continue;
            }
            let tree = gained[&(app.clone(), node.clone())].clone();
            let r: Result<BundleInfo> = call(&*self.link, &node, "bundle.activate", &BundleActivateParams { app: app.clone(), tree }).await;
            if let Err(e) = r {
                tracing::warn!(%app, %node, err = %e, "fleetctl: re-place: bundle.activate failed");
                out.warnings.push(format!("{app}: activate on {node}: {e}"));
            }
        }
        Ok(out)
    }
}

/// Every wanted `(role, tree8)` runs.
fn satisfied(want: Option<&Vec<(String, String)>>, is: &[InstanceStatus]) -> bool {
    want.is_none_or(|w| w.iter().all(|(r, v)| is.iter().any(|i| i.role == *r && i.version == *v && up(i.state))))
}

/// GH #1: every wanted `(role, tree8)` that is not up is `starting` at that tree8 (a start in progress).
fn only_starting(want: Option<&Vec<(String, String)>>, is: &[InstanceStatus]) -> bool {
    want.is_none_or(|w| w.iter().all(|(r, v)| is.iter().any(|i| i.role == *r && i.version == *v && (up(i.state) || i.state == InstanceState::Starting))))
}
