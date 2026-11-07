//! The daemon's trust anchor (CONTRACTS §9.1, §9.2, §6.3; bead f18): machine
//! identity, enrollment (fleet-key pin), the signed doc store, and the bus
//! signer / verifier.
//!
//! ```text
//!  <state_dir>/fleet/  machine.key (f18, at enroll)   <kind>.signed (DocStore)
//!  fleet.push{docs} ─► DocStore::accept (verify: f04/f18) ─► per-doc outcome
//!  fleet.docs / fleet.get{kind} ◄─ held docs
//! ```
//!
//! f01b: **minimal real** `push` / `docs` / `get` through the f04 `DocStore`
//! (verifies against the pinned fleet key), and a minimal `enroll` that only
//! pins the fleet key (first time; another key → `fleet_mismatch`). The
//! machine key, `identity.sign_pub`, caller checks, the signer and verifier
//! are f18's. No directory is created before the first enroll / push.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use mmux_fleet::{signed::body_sha, DocKind, DocStore, FleetPolicy, NetworkConfig, Placement, PublicKey, Roster, SignedDoc};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{DocPushOutcome, DocVersion, FleetDocsResult, FleetEnrollParams, FleetGetParams, FleetGetResult, FleetPushParams, FleetPushResult, MachineIdentity},
};
use serde::de::DeserializeOwned;

use crate::bus::{MsgSigner, MsgVerifier};

/// The fleet docs of this daemon.
pub struct FleetDocs {
    /// `<state_dir>/fleet`.
    dir: PathBuf,
    /// Opened at boot when the dir exists, else at the first push.
    store: Mutex<Option<Arc<DocStore>>>,
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

impl FleetDocs {
    /// Load `<state_dir>/fleet` if present (nothing is created here).
    pub fn open(state_dir: &Path) -> FleetDocs {
        let dir = state_dir.join("fleet");
        let store = if dir.is_dir() {
            match DocStore::open(&dir) {
                Ok(s) => Some(Arc::new(s)),
                Err(e) => {
                    tracing::warn!("fleet docs at {}: {e}", dir.display());
                    None
                }
            }
        } else {
            None
        };
        FleetDocs { dir, store: Mutex::new(store) }
    }

    /// `<state_dir>/fleet`.
    pub fn dir(&self) -> &Path { &self.dir }

    fn store(&self) -> Option<Arc<DocStore>> { self.store.lock().unwrap().clone() }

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

    /// `fleet.identity`: before enrollment `sign_pub` and `fingerprint` are empty.
    pub fn identity(&self, node: &str, caps: Vec<String>) -> MachineIdentity {
        // stub: f18 (machine key → sign_pub, fingerprint)
        MachineIdentity { node: node.to_owned(), version: crate::VERSION.to_owned(), caps, fleet: self.store().and_then(|s| s.pinned()).map(|k| k.fingerprint()), ..Default::default() }
    }

    /// `fleet.enroll{node, fleet_pub}`: pin the fleet key (first time only;
    /// a different key → `PermissionDenied` reason `fleet_mismatch`).
    pub fn enroll(&self, p: FleetEnrollParams, caps: Vec<String>) -> Result<MachineIdentity, RpcError> {
        // stub: f18 (machine key at <state_dir>/fleet/machine.key, bus node name, who may call)
        let store = self.store_or_create()?;
        store.pin(&PublicKey(p.fleet_pub)).map_err(|e| match e.reason() {
            Some(r) => mmux_proto::fleet::fleet_error(ErrorCode::PermissionDenied, r, format!("fleet.enroll: {e}")),
            None => rpc(ErrorCode::InvalidParams, format!("fleet.enroll: {e}")),
        })?;
        Ok(self.identity(&p.node, caps))
    }

    /// `fleet.push{docs}`: store each newer doc. Refusals are per doc
    /// (`error` = §13 reason), never the whole push; an undecodable doc kind
    /// fails the call (`InvalidParams`).
    pub fn push(&self, p: FleetPushParams) -> Result<FleetPushResult, RpcError> {
        let docs: Vec<SignedDoc> = p.docs.into_iter().map(SignedDoc::try_from).collect::<Result<_, _>>().map_err(|e| rpc(ErrorCode::InvalidParams, format!("fleet.push: {e}")))?;
        let store = self.store_or_create()?;
        // no pin yet → every doc is refused by the store ("enroll first")
        let key = store.pinned().unwrap_or_default();
        let outcomes = docs
            .iter()
            .map(|d| match store.accept(d, &key) {
                Ok(a) => DocPushOutcome { kind: a.kind.as_str().to_owned(), version: a.version, changed: a.changed, error: None },
                Err(e) => DocPushOutcome {
                    kind: d.kind.as_str().to_owned(),
                    version: store.versions().get(&d.kind).copied().unwrap_or(0),
                    changed: false,
                    error: Some(e.reason().map(str::to_owned).unwrap_or_else(|| e.to_string())),
                },
            })
            .collect();
        Ok(FleetPushResult { docs: outcomes })
    }

    /// `fleet.docs`: the held versions.
    pub fn docs(&self) -> FleetDocsResult {
        let Some(store) = self.store() else { return FleetDocsResult::default() };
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
        Ok(FleetGetResult { doc: self.store().and_then(|s| s.get(kind)).map(Into::into) })
    }

    fn current<T: DeserializeOwned>(&self, kind: DocKind) -> Option<(u64, T)> { self.store()?.current(kind) }

    /// Newest placement `(version, doc)`.
    pub fn placement(&self) -> Option<(u64, Placement)> { self.current(DocKind::Placement) }

    pub fn roster(&self) -> Option<(u64, Roster)> { self.current(DocKind::Roster) }

    pub fn policy(&self) -> Option<(u64, FleetPolicy)> { self.current(DocKind::Policy) }

    pub fn network(&self) -> Option<(u64, NetworkConfig)> { self.current(DocKind::Network) }

    /// The pinned fleet key.
    pub fn pinned(&self) -> Option<PublicKey> { self.store()?.pinned() }

    /// The machine-key signer for the bus, once enrolled.
    pub fn signer(&self) -> Option<Arc<dyn MsgSigner>> {
        // stub: f18
        None
    }

    /// The roster verifier for the bus, once a roster is held.
    pub fn verifier(&self) -> Option<Arc<dyn MsgVerifier>> {
        // stub: f18
        None
    }
}
