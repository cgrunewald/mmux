//! The daemon's trust anchor (CONTRACTS §9.1, §9.2, §6.3; bead f18): machine
//! identity, enrollment (fleet-key pin + machine key), the signed doc store,
//! and the bus signer / verifier.
//!
//! ```text
//!  <state_dir>/fleet/  fleet.pub (pin)  machine.key (0600, at enroll)  <kind>.signed (DocStore)
//!
//!  fleet.enroll{node, fleet_pub} ─► caller check ─► pin (other key → fleet_mismatch, names --replace-key)
//!                                                 ─► MachineKey::load_or_create ─► Bus::set_signer
//!  fleet.replace_key{node, fleet_pub} ─► the same caller check ─► other key pinned?
//!        ─► drop pin + docs + machine.key ─► refresh view ─► on_docs_changed (no placement: placed apps stop)
//!        ─► pin fleet_pub ─► new machine key ─► Bus::set_signer         (never over the bus: not a FleetSink topic)
//!  fleet.push{docs}  ─► caller check ─► DocStore::accept per doc (sig, pin, version) ─► outcome per doc
//!                      any changed ─► refresh roster view ─► Apps::on_docs_changed + event fleet.docs
//!  bus request mmux.fleet.push|docs|get ─► FleetSink: from must be a roster control node
//!  bus.deliver ─► RosterVerifier: relay-mac fabric: unsigned ok, signed must verify
//!                                 other fabrics: must be signed by `from`'s roster key
//!  boot (Apps::bind) ─► signer (if enrolled), verifier, FleetSink installed on the bus
//! ```
//!
//! Who may call `fleet.enroll` / `fleet.replace_key` / `fleet.push` directly: the `peer::Others::App`
//! rule — a local process outside every pane of this daemon (the app, its ssh
//! bridge, `mmux` tooling) or a connection without a local process (QUIC,
//! the attached relay). Plugins and processes of a pane → `PermissionDenied`.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock, Weak,
    },
};

use async_trait::async_trait;
use mmux_fleet::{
    msgsig::{sign_msg, verify_msg},
    network::LINK_RELAY_MAC,
    signed::body_sha,
    DocKind, DocStore, FleetPolicy, MachineKey, NetworkConfig, Placement, PublicKey, Roster, SignedDoc,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{
        fleet_error, reason, t, topics, DocPushOutcome, DocVersion, FleetDocsChanged, FleetDocsResult, FleetEnrollParams, FleetGetParams, FleetGetResult, FleetPushParams,
        FleetPushResult, MachineIdentity,
    },
    relay::BusMsg,
    value::{from_value, to_value, Value},
    Event,
};
use serde::de::DeserializeOwned;

use crate::{
    bus::{BusSink, MsgSigner, MsgVerifier, DEFAULT_FABRIC},
    daemon::Daemon,
    server::ConnCtx,
};

/// `<state_dir>/fleet/machine.key`.
pub const MACHINE_KEY_FILE: &str = "machine.key";
/// The bus sink source the fleet request topics are served under.
pub const SINK_SOURCE: &str = "fleet";

/// The fleet docs of this daemon.
pub struct FleetDocs {
    inner: Arc<Inner>,
}

struct Inner {
    /// `<state_dir>/fleet`.
    dir: PathBuf,
    /// Opened at boot when the dir exists, else at the first enroll / push.
    store: Mutex<Option<Arc<DocStore>>>,
    /// The machine key, once enrolled (loaded at boot if the file exists).
    key: Mutex<Option<Arc<MachineKey>>>,
    /// What the verifier needs, derived from the held docs.
    view: RwLock<View>,
    /// Pushes that changed at least one doc (each triggered a reconcile).
    changes: AtomicU64,
    /// The owning daemon ([`FleetDocs::boot`]).
    daemon: OnceLock<Weak<Daemon>>,
}

/// The held roster, and the fabrics whose link is `relay-mac` per the network doc.
#[derive(Default)]
struct View {
    roster: Option<Arc<Roster>>,
    relay_mac: BTreeSet<String>,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn denied(r: &str, m: impl Into<String>) -> RpcError { fleet_error(ErrorCode::PermissionDenied, r, m) }

impl FleetDocs {
    /// Load `<state_dir>/fleet` if present (nothing is created here): the
    /// pin, the held docs, and the machine key if one was made at enrollment.
    pub fn open(state_dir: &Path) -> FleetDocs {
        let dir = state_dir.join("fleet");
        let store = if dir.is_dir() {
            match DocStore::open(&dir) {
                Ok(s) => Some(Arc::new(s)),
                Err(e) => {
                    tracing::warn!(dir = %dir.display(), err = %e, "fleet docs unreadable");
                    None
                }
            }
        } else {
            None
        };
        let key_path = dir.join(MACHINE_KEY_FILE);
        let key = if key_path.exists() {
            // existing file only: load_or_create never replaces it, and refuses a group/other-readable one
            match MachineKey::load_or_create(&key_path) {
                Ok(k) => Some(Arc::new(k)),
                Err(e) => {
                    tracing::warn!(path = %key_path.display(), err = %e, "machine key unreadable; not enrolled");
                    None
                }
            }
        } else {
            None
        };
        let inner = Inner { dir, store: Mutex::new(store), key: Mutex::new(key), view: RwLock::default(), changes: AtomicU64::new(0), daemon: OnceLock::new() };
        inner.refresh_view();
        FleetDocs { inner: Arc::new(inner) }
    }

    /// Install the bus signer (if enrolled), the verifier and the fleet
    /// request topics on `d`'s bus. Called once when the daemon is built.
    /// `[apps] enabled = false`: nothing (the bus stays as an old daemon's).
    pub fn boot(&self, d: &Arc<Daemon>) {
        let _ = self.inner.daemon.set(Arc::downgrade(d));
        if !d.apps.enabled() {
            return;
        }
        d.bus.set_verifier(Arc::new(RosterVerifier(self.inner.clone())));
        if let Some(s) = self.signer() {
            d.bus.set_signer(s);
        }
        d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(FleetSink(Arc::downgrade(d))) as Arc<dyn BusSink>]);
    }

    /// `<state_dir>/fleet`.
    pub fn dir(&self) -> &Path { &self.inner.dir }

    /// `fleet.identity`: before enrollment `sign_pub` and `fingerprint` are
    /// empty and `fleet` is `None` (not enrolled).
    pub fn identity(&self, node: &str, caps: Vec<String>) -> MachineIdentity {
        let key = self.inner.key();
        MachineIdentity {
            node: node.to_owned(),
            sign_pub: key.as_ref().map(|k| k.public().0).unwrap_or_default(),
            fingerprint: key.as_ref().map(|k| k.public().fingerprint()).unwrap_or_default(),
            version: crate::VERSION.to_owned(),
            caps,
            fleet: self.pinned().map(|k| k.fingerprint()),
        }
    }

    /// Enrolled: a fleet key is pinned and this machine has its key.
    pub fn enrolled(&self) -> bool { self.pinned().is_some() && self.inner.key().is_some() }

    /// `fleet.enroll{node, fleet_pub}` from `conn`: pin the fleet key (first
    /// time; the same key again is idempotent; another → `PermissionDenied`
    /// `fleet_mismatch`), create the machine key, sign outbound bus messages
    /// from now on.
    pub fn enroll(&self, d: &Arc<Daemon>, conn: &ConnCtx, p: FleetEnrollParams) -> Result<MachineIdentity, RpcError> {
        check_caller(d, conn, "fleet.enroll")?;
        if p.node.is_empty() {
            return Err(rpc(ErrorCode::InvalidParams, "fleet.enroll: `node` is empty"));
        }
        let store = self.inner.store_or_create()?;
        store.pin(&PublicKey(p.fleet_pub.clone())).map_err(|e| match e.reason() {
            Some(r) => fleet_error(
                ErrorCode::PermissionDenied,
                r,
                format!(
                    "fleet.enroll: {e} (this machine is enrolled in another fleet); if that fleet's key is lost, replace it with `mmux fleet enroll {} --replace-key` (drops this machine's old fleet docs and the apps they placed)",
                    p.node
                ),
            ),
            None => rpc(ErrorCode::InvalidParams, format!("fleet.enroll: {e}")),
        })?;
        self.finish_enroll(d, p.node)
    }

    /// `fleet.replace_key{node, fleet_pub}` from `conn` (`mmux fleet enroll
    /// --replace-key`, GH #6): the same caller check as `fleet.enroll` (never
    /// a plugin or a pane's process, never a bus message), then, when another
    /// fleet key is pinned: drop that pin and every doc it signed (in memory
    /// and on disk), drop the machine key (a new one is made), stop the app
    /// instances the old placement put here, and enroll under `fleet_pub`. The
    /// same key (or no pin) = a plain enroll. No daemon restart: the store,
    /// the verifier's view and the bus signer are replaced in place.
    pub fn replace_key(&self, d: &Arc<Daemon>, conn: &ConnCtx, p: FleetEnrollParams) -> Result<MachineIdentity, RpcError> {
        check_caller(d, conn, "fleet.replace_key")?;
        if p.node.is_empty() {
            return Err(rpc(ErrorCode::InvalidParams, "fleet.replace_key: `node` is empty"));
        }
        let store = self.inner.store_or_create()?;
        let old = store.pinned();
        let replaced = store.replace_pin(&PublicKey(p.fleet_pub.clone())).map_err(|e| rpc(ErrorCode::InvalidParams, format!("fleet.replace_key: {e}")))?;
        if replaced {
            // the old fleet's machine identity goes with it (only this method's caller check guards it)
            *self.inner.key.lock().unwrap() = None;
            let path = self.inner.dir.join(MACHINE_KEY_FILE);
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(rpc(ErrorCode::Internal, format!("fleet.replace_key: machine key {}: {e}", path.display())));
                }
            }
            tracing::warn!(
                node = %p.node,
                old = %old.map(|k| k.fingerprint()).unwrap_or_default(),
                new = %PublicKey(p.fleet_pub.clone()).fingerprint(),
                "fleet key replaced: old fleet docs dropped, placed apps stop"
            );
            self.inner.refresh_view();
            self.inner.changes.fetch_add(1, Ordering::SeqCst);
            // no placement now: reconcile stops every instance the old one put here
            d.apps.on_docs_changed();
        }
        self.finish_enroll(d, p.node)
    }

    /// The machine key (made on first enrollment) signs outbound bus messages.
    fn finish_enroll(&self, d: &Arc<Daemon>, node: String) -> Result<MachineIdentity, RpcError> {
        let key = {
            let mut k = self.inner.key.lock().unwrap();
            match k.as_ref() {
                Some(k) => k.clone(),
                None => {
                    let path = self.inner.dir.join(MACHINE_KEY_FILE);
                    let made = Arc::new(MachineKey::load_or_create(&path).map_err(|e| rpc(ErrorCode::Internal, format!("fleet.enroll: machine key {}: {e}", path.display())))?);
                    *k = Some(made.clone());
                    made
                }
            }
        };
        d.bus.set_signer(Arc::new(KeySigner(key)));
        // stub: f17 (Bus has no node setter yet; the node name comes from relay.attach)
        tracing::info!(node = %node, fingerprint = %self.pinned().map(|k| k.fingerprint()).unwrap_or_default(), "enrolled in fleet");
        let node = if d.bus.node().is_empty() { node } else { d.bus.node() };
        Ok(self.identity(&node, d.advertised_caps()))
    }

    /// `fleet.push{docs}` from `conn`: store each newer doc. Refusals are per
    /// doc (`error` = §13 reason), never the whole push; an undecodable doc
    /// kind fails the call (`InvalidParams`). Any change → reconcile + event.
    pub fn push(&self, d: &Arc<Daemon>, conn: &ConnCtx, p: FleetPushParams) -> Result<FleetPushResult, RpcError> {
        check_caller(d, conn, "fleet.push")?;
        self.push_docs(d, p)
    }

    fn push_docs(&self, d: &Daemon, p: FleetPushParams) -> Result<FleetPushResult, RpcError> {
        let docs: Vec<SignedDoc> = p.docs.into_iter().map(SignedDoc::try_from).collect::<Result<_, _>>().map_err(|e| rpc(ErrorCode::InvalidParams, format!("fleet.push: {e}")))?;
        let store = self.inner.store_or_create()?;
        // no pin yet → every doc is refused by the store ("enroll first")
        let key = store.pinned().unwrap_or_default();
        let mut changed = Vec::new();
        let outcomes = docs
            .iter()
            .map(|doc| match store.accept(doc, &key) {
                Ok(a) => {
                    if a.changed {
                        changed.push(DocVersion { kind: a.kind.as_str().to_owned(), version: a.version, issued_ms: doc.issued_ms, sha: body_sha(&doc.body) });
                    }
                    DocPushOutcome { kind: a.kind.as_str().to_owned(), version: a.version, changed: a.changed, error: None }
                }
                Err(e) => {
                    let why = e.reason().map(str::to_owned).unwrap_or_else(|| e.to_string());
                    tracing::info!(kind = doc.kind.as_str(), version = doc.version, err = %e, "fleet.push: doc refused");
                    DocPushOutcome { kind: doc.kind.as_str().to_owned(), version: store.versions().get(&doc.kind).copied().unwrap_or(0), changed: false, error: Some(why) }
                }
            })
            .collect();
        if !changed.is_empty() {
            for c in &changed {
                tracing::info!(kind = %c.kind, version = c.version, "fleet doc updated");
            }
            self.inner.refresh_view();
            self.inner.changes.fetch_add(1, Ordering::SeqCst);
            d.apps.on_docs_changed();
            for doc in changed {
                if let Ok(ev) = Event::typed::<t::FleetDocs>(&FleetDocsChanged { doc }) {
                    let _ = d.events.send(ev);
                }
            }
        }
        Ok(FleetPushResult { docs: outcomes })
    }

    /// Pushes that changed a doc (and so triggered `Apps::on_docs_changed`).
    pub fn changes(&self) -> u64 { self.inner.changes.load(Ordering::SeqCst) }

    /// `fleet.docs`: the held versions.
    pub fn docs(&self) -> FleetDocsResult {
        let Some(store) = self.inner.store() else { return FleetDocsResult::default() };
        let docs = DocKind::ALL
            .into_iter()
            .filter_map(|k| store.get(k))
            .map(|d| DocVersion { kind: d.kind.as_str().to_owned(), version: d.version, issued_ms: d.issued_ms, sha: body_sha(&d.body) })
            .collect();
        FleetDocsResult { fleet: store.pinned().map(|k| k.fingerprint()), docs }
    }

    /// `fleet.get{kind}`.
    pub fn get(&self, p: &FleetGetParams) -> Result<FleetGetResult, RpcError> {
        let kind: DocKind = p.kind.parse().map_err(|e: String| rpc(ErrorCode::InvalidParams, e))?;
        Ok(FleetGetResult { doc: self.inner.store().and_then(|s| s.get(kind)).map(Into::into) })
    }

    fn current<T: DeserializeOwned>(&self, kind: DocKind) -> Option<(u64, T)> { self.inner.current(kind) }

    /// Newest placement `(version, doc)`.
    pub fn placement(&self) -> Option<(u64, Placement)> { self.current(DocKind::Placement) }

    pub fn roster(&self) -> Option<(u64, Roster)> { self.current(DocKind::Roster) }

    pub fn policy(&self) -> Option<(u64, FleetPolicy)> { self.current(DocKind::Policy) }

    pub fn network(&self) -> Option<(u64, NetworkConfig)> { self.current(DocKind::Network) }

    /// The pinned fleet key.
    pub fn pinned(&self) -> Option<PublicKey> { self.inner.store()?.pinned() }

    /// The machine-key signer for the bus, once enrolled.
    pub fn signer(&self) -> Option<Arc<dyn MsgSigner>> {
        self.pinned()?;
        Some(Arc::new(KeySigner(self.inner.key()?)))
    }

    /// The roster verifier for the bus (CONTRACTS §6.3.4).
    pub fn verifier(&self) -> Arc<dyn MsgVerifier> { Arc::new(RosterVerifier(self.inner.clone())) }

    /// A `mmux.fleet.push|docs|get` bus request: only from a control node of
    /// the held roster, never from this node itself, never an app message.
    async fn serve_topic(&self, d: &Daemon, msg: &BusMsg) -> Result<Value, RpcError> {
        let controls = self.inner.view.read().unwrap().roster.as_ref().map(|r| r.controls()).unwrap_or_default();
        if !msg.app.is_empty() {
            return Err(denied(reason::DENIED, format!("{}: apps may not call fleet methods (app {})", msg.topic, msg.app)));
        }
        if msg.from == d.bus.node() {
            return Err(denied(reason::DENIED, format!("{}: from this node itself; call the method directly", msg.topic)));
        }
        if !controls.contains(&msg.from) {
            return Err(denied(reason::DENIED, format!("{}: {:?} is not a control node in the roster", msg.topic, msg.from)));
        }
        let enc = |v: Result<Value, _>| v.map_err(|e: mmux_proto::error::ProtoError| e.to_rpc());
        match msg.topic.as_str() {
            topics::FLEET_PUSH => {
                let p: FleetPushParams = from_value(&msg.data).map_err(|e| e.to_rpc())?;
                enc(to_value(&self.push_docs(d, p)?))
            }
            topics::FLEET_DOCS => enc(to_value(&self.docs())),
            topics::FLEET_GET => {
                let p: FleetGetParams = from_value(&msg.data).map_err(|e| e.to_rpc())?;
                enc(to_value(&self.get(&p)?))
            }
            other => Err(rpc(ErrorCode::UnknownMethod, format!("{other} is not a fleet topic"))),
        }
    }
}

impl Inner {
    fn store(&self) -> Option<Arc<DocStore>> { self.store.lock().unwrap().clone() }

    fn key(&self) -> Option<Arc<MachineKey>> { self.key.lock().unwrap().clone() }

    fn store_or_create(&self) -> Result<Arc<DocStore>, RpcError> {
        let mut s = self.store.lock().unwrap();
        if let Some(s) = s.as_ref() {
            return Ok(s.clone());
        }
        crate::paths::ensure_private_dir(&self.dir).map_err(|e| rpc(ErrorCode::Internal, format!("{}: {e}", self.dir.display())))?;
        let store = Arc::new(DocStore::open(&self.dir).map_err(|e| rpc(ErrorCode::Internal, format!("fleet docs: {e}")))?);
        *s = Some(store.clone());
        Ok(store)
    }

    fn current<T: DeserializeOwned>(&self, kind: DocKind) -> Option<(u64, T)> { self.store()?.current(kind) }

    /// Re-derive the verifier's view from the held roster and network docs.
    fn refresh_view(&self) {
        let roster = self.current::<Roster>(DocKind::Roster).map(|(_, r)| Arc::new(r));
        let relay_mac = self
            .current::<NetworkConfig>(DocKind::Network)
            .map(|(_, n)| n.fabric.into_iter().filter(|f| f.link == LINK_RELAY_MAC).map(|f| f.name).collect())
            .unwrap_or_default();
        *self.view.write().unwrap() = View { roster, relay_mac };
    }
}

/// Signs every outbound bus message with the machine key (CONTRACTS §6.3.2).
struct KeySigner(Arc<MachineKey>);

impl MsgSigner for KeySigner {
    fn sign(&self, msg: &mut BusMsg) { sign_msg(msg, &self.0) }
}

/// Checks `bus.deliver` / `bus.forward` against the held roster (CONTRACTS §6.3.3–4).
///
/// | arrival | unsigned | signed |
/// | --- | --- | --- |
/// | relay-mac (`default`, `""`, or `link = "relay-mac"`) | accepted (legacy) | verified when a roster is held |
/// | any other fabric | `unsigned` | `bad_signature` / `not_in_roster` unless it verifies |
struct RosterVerifier(Arc<Inner>);

impl MsgVerifier for RosterVerifier {
    fn verify(&self, msg: &BusMsg, fabric: &str) -> Result<(), RpcError> {
        let view = self.0.view.read().unwrap();
        let relay_mac = fabric.is_empty() || fabric == DEFAULT_FABRIC || view.relay_mac.contains(fabric);
        if relay_mac && msg.sig.is_empty() {
            return Ok(());
        }
        let r = match (&view.roster, relay_mac) {
            (Some(roster), _) => verify_msg(msg, roster),
            // signed on relay-mac but nothing to check it with: the Mac hub checked it
            (None, true) => Ok(()),
            (None, false) if msg.sig.is_empty() => Err(reason::UNSIGNED),
            (None, false) => Err(reason::NOT_IN_ROSTER),
        };
        r.map_err(|why| {
            tracing::info!(req = %msg.id, peer = %msg.from, topic = %msg.topic, %fabric, reason = why, "bus message refused");
            denied(why, format!("bus message {} from {:?} on fabric {fabric:?}: {why}", msg.id, msg.from))
        })
    }
}

/// Serves `mmux.fleet.push|docs|get` on the bus for the control node.
struct FleetSink(Weak<Daemon>);

#[async_trait]
impl BusSink for FleetSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { [topics::FLEET_PUSH, topics::FLEET_DOCS, topics::FLEET_GET].map(str::to_owned).to_vec() }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.0.upgrade().ok_or_else(|| rpc(ErrorCode::Internal, "daemon is shutting down"))?;
        d.apps.fleetdocs.serve_topic(&d, msg).await
    }
}

/// May `conn` call `method` (`fleet.enroll`, `fleet.push`) directly? The
/// `peer::Others::App` rule without a pane: a local process outside every
/// pane, or a connection with no local process (QUIC, the attached relay).
/// Plugins and processes of any pane → `PermissionDenied`.
pub(crate) fn check_caller(d: &Daemon, conn: &ConnCtx, method: &str) -> Result<(), RpcError> {
    let deny = |who: String, why: String| {
        tracing::info!(method, peer = %who, why = %why, "fleet call refused");
        Err(rpc(ErrorCode::PermissionDenied, format!("{method}: {who} {why}; only the app, tools outside every pane and the attached relay may call it")))
    };
    if conn.internal {
        return deny("a plugin".into(), "may not change this machine's fleet trust".into());
    }
    let Some(p) = &conn.peer else { return Ok(()) };
    let who = format!("pid {}", p.pid);
    if !p.current() {
        return deny(who, "exited (or its pid now names another process) since it connected".into());
    }
    let roots: Vec<_> = d.panes.lock().unwrap().values().filter_map(|h| h.info.lock().unwrap().pane.pid.map(|r| (h.id, r as i32))).collect();
    let pane = roots.iter().find(|(_, r)| crate::peer::of_pane(p.pid, *r)).map(|(id, _)| *id);
    // the walk read process state by pid: still the same process?
    if !p.current() {
        return deny(who, "exited (or its pid now names another process) since it connected".into());
    }
    match pane {
        Some(pane) => deny(who, format!("is a process of pane {pane}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{outq::ConnOut, Config};

    /// A plugin's connection (daemon-internal) may not enroll or push; a
    /// connection without a local process (QUIC) may.
    #[tokio::test]
    async fn plugins_may_not_change_fleet_trust() {
        let dir = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
        let mut cfg = Config::new(dir.path().join("s.sock"));
        cfg.state_dir = dir.path().join("state");
        cfg.shell_integration_dir = Some(dir.path().join("si"));
        cfg.plugins_dir = Some(dir.path().join("plugins"));
        let d = Daemon::new(cfg);
        let conn = |internal| ConnCtx::new(7, Arc::new(ConnOut::new(7).0), internal);
        let e = check_caller(&d, &conn(true), "fleet.push").unwrap_err();
        assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
        assert!(e.message.contains("plugin"), "{e:?}");
        let p = FleetEnrollParams { node: "n".into(), fleet_pub: mmux_fleet::FleetKey::generate().unwrap().public().0 };
        assert_eq!(d.apps.fleetdocs.enroll(&d, &conn(true), p.clone()).unwrap_err().code, ErrorCode::PermissionDenied);
        assert_eq!(d.apps.fleetdocs.replace_key(&d, &conn(true), p.clone()).unwrap_err().code, ErrorCode::PermissionDenied, "--replace-key: the same caller check");
        assert!(d.apps.fleetdocs.pinned().is_none(), "nothing pinned for a plugin");
        assert_eq!(d.apps.fleetdocs.push(&d, &conn(true), FleetPushParams::default()).unwrap_err().code, ErrorCode::PermissionDenied);
        check_caller(&d, &conn(false), "fleet.push").expect("no local process: QUIC / relay");
        assert!(d.apps.fleetdocs.enroll(&d, &conn(false), p).is_ok());
    }
}
