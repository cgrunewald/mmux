//! Fleet blobs (docs/apps.md §16, CONTRACTS §21): content-addressed bytes for apps, the fleet
//! abstracted away. This machine's store is [`mmux_appstate::blobs`]; this file is the app socket
//! (`blob.*`), the control socket (`blobs.*`: the CLI and the Mac's panels), the daemon-to-daemon
//! bus topics (`mmux.blob.*`) and the gc loop.
//!
//! ```text
//!  service ─ blob.put{type, name} ─► {upload, path}: one-shot socket; raw bytes, EOF ─► Writer
//!             (sha256 as they go, ≤ max_bytes, ≤ quota) ─► one JSON line back {ok: ref} | {error}
//!  service ─ blob.get{id, offset?, len?, from?} ─► ensure_local ─► {path, size, type}: one-shot
//!             socket with the bytes of [offset, offset+len)
//!  ensure_local(app, id):
//!     the app's ref here ─► done (ttl restarts)
//!     else holders: ask mmux.blob.stat{id} as the app to `from`, the app's role machines and the
//!          control node, at once (≤ ASK_MS) ─► those that hold it, in that order
//!     each holder: mmux.blob.read{id, offset, len ≤ CHUNK} × n, WINDOW in flight, in order ─► Writer
//!          ─► finish(expect = id): hash ≠ id ─► Corrupt: tell the holder (mmux.blob.verify: it
//!             re-hashes and evicts a bad copy), try the next holder ─► all bad: verify_failed
//!          ─► ref (cached = true): this machine is a holder now (copy on read)
//!  holder (BlobSink, to == this node): signed by a roster machine · app message · the app holds
//!     `blobs` on the sender (or the sender is the control node) · the app has a ref HERE, else
//!     NotFound (another app's blob looks absent)
//!  gc: every [apps] blob_gc_ms ─► unpinned refs untouched for the app's ttl ─► files nobody refs
//! ```
//!
//! Scoping is per app and enforced here: every read names the app from the socket identity (or
//! the signed bus message, or the control caller's `app` param) and the store answers only refs
//! of that app. Blob bytes are never logged (ids and sizes only).

use std::{
    collections::{BTreeSet, HashMap},
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures::StreamExt;
use mmux_appstate::blobs::{parse_id, BlobError, BlobRef, BlobStore, GcReport, Limits, PutMeta, Writer};
use mmux_fleet::{consent::grants_for, msgsig::verify_msg, Grant};
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
    methods::Call,
    relay::{BusKind, BusMsg, BusPublishParams},
    value::Value,
};
use serde_json::{json, Value as Json};
use tokio::net::UnixListener;

use super::{appsock::AppIdent, jobs::Clock};
use crate::{
    bus::{AppOrigin, BusSink},
    config::AppsSection,
    daemon::Daemon,
    server::ConnCtx,
};

/// The bus sink source of the `mmux.blob.*` sink.
pub const SINK_SOURCE: &str = "blobs";
pub const TOPIC_STAT: &str = "mmux.blob.stat";
pub const TOPIC_READ: &str = "mmux.blob.read";
pub const TOPIC_VERIFY: &str = "mmux.blob.verify";
/// Bytes per `mmux.blob.read` / `blobs.read` (fits `MAX_BUS_DATA` with the envelope).
pub const CHUNK: u64 = mmux_proto::fleet::CHUNK as u64;
/// `mmux.blob.read`s in flight per fetch.
pub const WINDOW: usize = 4;
/// How long a holder query waits for each machine.
pub const ASK_MS: u64 = 5_000;
/// How long one chunk may take.
pub const READ_MS: u64 = 30_000;
/// A control-socket upload (`blobs.put.*`) idle this long is dropped.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(300);
/// A one-shot socket's reads / writes give up after this long without progress.
pub const SOCKET_IDLE: Duration = Duration::from_secs(60);
/// `blob.list` / `blobs.ls` default page.
pub const LIST_DEFAULT: usize = 200;

/// The control-socket methods (`mmux blobs …`, the Mac's panel blob URLs).
pub const CONTROL_METHODS: &[&str] = &["blobs.ls", "blobs.stat", "blobs.where", "blobs.pin", "blobs.unpin", "blobs.gc", "blobs.read", "blobs.put.begin", "blobs.put.chunk", "blobs.put.end"];

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

/// A store error as the wire sees it.
pub fn blob_rpc(app: &str, e: BlobError) -> RpcError {
    match e {
        BlobError::NotFound(id) => rpc(ErrorCode::NotFound, format!("no blob {id} for app {app}")),
        BlobError::TooLarge { max } => fleet_error(ErrorCode::InvalidParams, reason::TOO_LARGE, format!("blob is larger than this machine's limit ({max} bytes)")),
        BlobError::Quota { used, quota, need } => fleet_error(ErrorCode::InvalidParams, reason::QUOTA, format!("app {app}'s blob quota on this machine is full: {used} of {quota} bytes used, {need} more needed (unpin or wait for gc; [blobs] quota_mb)")),
        BlobError::Corrupt { expected, got } => fleet_error(ErrorCode::Internal, reason::VERIFY_FAILED, format!("bytes for {expected} hash to {got}")),
        BlobError::Invalid(m) => rpc(ErrorCode::InvalidParams, m),
        BlobError::Io(m) | BlobError::Db(m) => rpc(ErrorCode::Internal, format!("blob store: {m}")),
    }
}

fn want_id(p: &Json) -> Result<String, RpcError> {
    let id = p.get("id").and_then(Json::as_str).unwrap_or_default();
    match parse_id(id) {
        Some(_) => Ok(id.to_owned()),
        None => Err(rpc(ErrorCode::InvalidParams, format!("bad blob id {id:?} (want sha256-<64 lowercase hex>)"))),
    }
}

fn opt_str(p: &Json, k: &str) -> Option<String> { p.get(k).and_then(Json::as_str).filter(|s| !s.is_empty()).map(str::to_owned) }

fn ref_json(r: &BlobRef) -> Json { serde_json::to_value(r).unwrap_or(Json::Null) }

/// A control-socket upload in progress.
struct Upload {
    app: String,
    writer: Option<Writer>,
    meta: PutMeta,
    last: Instant,
}

/// This daemon's blobs.
pub struct Blobs {
    dir: PathBuf,
    store: OnceLock<Result<Arc<BlobStore>, String>>,
    clock: Mutex<Arc<dyn Clock>>,
    /// One fetch per id at a time on this machine.
    fetching: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    uploads: Mutex<HashMap<String, Upload>>,
    max_bytes: AtomicU64,
    quota_ceiling_mb: u64,
    ttl_ceiling_ms: u64,
    gc_ms: u64,
    daemon: OnceLock<Weak<Daemon>>,
}

impl Blobs {
    /// `<data_dir>/blobs`, limits from `[apps]`.
    pub fn new(data_dir: &std::path::Path, cfg: &AppsSection) -> Blobs {
        Blobs {
            dir: data_dir.join("blobs"),
            store: OnceLock::new(),
            clock: Mutex::new(Arc::new(super::jobs::SystemClock::default())),
            fetching: Mutex::new(HashMap::new()),
            uploads: Mutex::new(HashMap::new()),
            max_bytes: AtomicU64::new(cfg.blob_max_bytes.max(1)),
            quota_ceiling_mb: cfg.blob_quota_ceiling_mb.max(1),
            ttl_ceiling_ms: cfg.blob_ttl_ceiling_ms.max(60_000),
            gc_ms: cfg.blob_gc_ms,
            daemon: OnceLock::new(),
        }
    }

    /// Wire into the daemon (from `Apps::bind`): the `mmux.blob.*` sink and the gc loop.
    pub fn boot(&self, d: &Arc<Daemon>) {
        let _ = self.daemon.set(Arc::downgrade(d));
        d.bus.set_sinks(SINK_SOURCE, vec![Arc::new(BlobSink { daemon: Arc::downgrade(d) }) as Arc<dyn BusSink>]);
        if self.gc_ms > 0 {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(gc_loop(Arc::downgrade(d), self.gc_ms));
            }
        }
    }

    /// `<data_dir>/blobs`.
    pub fn dir(&self) -> &std::path::Path { &self.dir }

    /// Tests: the clock ttls count with (`FakeFleet::fake_clock` hands the jobs' one).
    pub fn set_clock(&self, c: Arc<dyn Clock>) { *self.clock.lock().unwrap() = c; }

    fn now(&self) -> u64 { self.clock.lock().unwrap().wall_ms() }

    /// Tests: the largest blob this machine takes (production: `[apps] blob_max_bytes`, 2 GiB).
    pub fn set_max_bytes(&self, n: u64) { self.max_bytes.store(n.max(1), Ordering::SeqCst); }

    /// The store (opened on first use).
    pub fn store(&self) -> Result<Arc<BlobStore>, RpcError> {
        self.store.get_or_init(|| BlobStore::open(&self.dir).map_err(|e| e.to_string())).clone().map_err(|e| rpc(ErrorCode::Internal, format!("blob store {}: {e}", self.dir.display())))
    }

    /// `(Limits, ttl_ms)` of `app` here: its `[blobs]` (active bundle; defaults without one), capped
    /// by this machine's ceilings.
    pub fn limits(&self, d: &Daemon, app: &str) -> (Limits, u64) {
        let (quota_mb, ttl_ms) = d.apps.state.manifest(d, app).map(|m| m.blob_limits()).unwrap_or_else(|| mmux_fleet::AppManifest::default().blob_limits());
        let quota = quota_mb.min(self.quota_ceiling_mb).saturating_mul(1 << 20);
        (Limits { max_bytes: self.max_bytes.load(Ordering::SeqCst), quota_bytes: quota }, ttl_ms.min(self.ttl_ceiling_ms))
    }

    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, RpcError> + Send + 'static) -> Result<T, RpcError> { tokio::task::spawn_blocking(f).await.map_err(|e| rpc(ErrorCode::Internal, format!("blob task: {e}")))? }

    /// One gc pass now.
    pub async fn gc(&self, d: &Arc<Daemon>) -> Result<GcReport, RpcError> {
        let store = self.store()?;
        let now = self.now();
        let d2 = d.clone();
        let rep = Self::blocking(move || {
            let mut ttls: HashMap<String, u64> = HashMap::new();
            store.gc(now, |app| *ttls.entry(app.to_owned()).or_insert_with(|| d2.apps.blobs.limits(&d2, app).1)).map_err(|e| blob_rpc("*", e))
        })
        .await?;
        if rep != GcReport::default() {
            tracing::info!(refs = rep.refs, files = rep.files, bytes = rep.bytes, tmp = rep.tmp, "blobs: gc");
        }
        Ok(rep)
    }

    /// `app`'s ref here, if any.
    async fn local(&self, app: &str, id: &str) -> Result<Option<BlobRef>, RpcError> {
        let store = self.store()?;
        let (a, i) = (app.to_owned(), id.to_owned());
        Self::blocking(move || {
            let r = store.stat(&a, &i).map_err(|e| blob_rpc(&a, e))?;
            // the ref without its file (deleted by hand): not here
            Ok(r.filter(|_| parse_id(&i).is_some_and(|h| store.path_of(h).is_file())))
        })
        .await
    }

    /// Holders of `app`'s `id` other than this machine, in ask order (`hint` first, then the app's
    /// role machines, then the control node): `(node, Ok(stat) | Err(why))` for every machine asked.
    pub async fn holders(&self, d: &Arc<Daemon>, app: &str, role: &str, id: &str, hint: Option<&str>) -> Vec<(String, Result<Json, RpcError>)> {
        let me = d.bus.node();
        let mut order: Vec<String> = Vec::new();
        let roster = d.apps.fleetdocs.roster().map(|(_, r)| r);
        let known = |n: &str| roster.as_ref().is_none_or(|r| r.machines.contains_key(n));
        if let Some(h) = hint.filter(|h| known(h)) {
            order.push(h.to_owned());
        }
        if let Some((_, p)) = d.apps.fleetdocs.placement() {
            let nodes: BTreeSet<String> = p.apps.get(app).into_iter().flat_map(|a| a.roles.values().flat_map(|rp| rp.nodes.iter().cloned())).collect();
            order.extend(nodes);
        }
        if let Some(r) = &roster {
            order.extend(r.machines.iter().filter(|(_, m)| m.control).map(|(n, _)| n.clone()));
        }
        let mut seen = BTreeSet::new();
        order.retain(|n| !n.is_empty() && *n != me && seen.insert(n.clone()));
        let asks = order.iter().map(|n| {
            let n = n.clone();
            async move {
                let r = ask(d, app, role, &n, TOPIC_STAT, json!({"id": id}), ASK_MS).await.map(|v| mp_to_json(&v));
                (n, r)
            }
        });
        futures::future::join_all(asks).await
    }

    /// `app`'s `id` on this machine: its ref, fetched from a holder first if needed (module doc).
    pub async fn ensure_local(&self, d: &Arc<Daemon>, app: &str, role: &str, id: &str, hint: Option<&str>) -> Result<BlobRef, RpcError> {
        let lock = self.fetching.lock().unwrap().entry(id.to_owned()).or_default().clone();
        let _g = lock.lock().await;
        let r = self.ensure_local_locked(d, app, role, id, hint).await;
        drop(_g);
        let mut f = self.fetching.lock().unwrap();
        if f.get(id).is_some_and(|l| Arc::strong_count(l) <= 2) {
            f.remove(id);
        }
        r
    }

    async fn ensure_local_locked(&self, d: &Arc<Daemon>, app: &str, role: &str, id: &str, hint: Option<&str>) -> Result<BlobRef, RpcError> {
        if self.local(app, id).await?.is_some() {
            let store = self.store()?;
            let (a, i, now) = (app.to_owned(), id.to_owned(), self.now());
            return Self::blocking(move || store.touch(&a, &i, now).map_err(|e| blob_rpc(&a, e))).await;
        }
        let asked = self.holders(d, app, role, id, hint).await;
        let holders: Vec<(String, Json)> = asked.iter().filter_map(|(n, r)| r.as_ref().ok().map(|s| (n.clone(), s.clone()))).collect();
        if holders.is_empty() {
            let tried: Vec<String> = asked.iter().map(|(n, r)| match r {
                Ok(_) => n.clone(),
                Err(e) if e.code == ErrorCode::NotFound => format!("{n}: no"),
                Err(e) => format!("{n}: {}", e.message),
            }).collect();
            let tried = if tried.is_empty() { "no other machine to ask".to_owned() } else { format!("asked {}", tried.join("; ")) };
            return Err(rpc(ErrorCode::NotFound, format!("no blob {id} for app {app} on this machine or any reachable one ({tried})")));
        }
        let (limits, _) = self.limits(d, app);
        let mut last: Option<RpcError> = None;
        let mut corrupt = 0;
        for (node, stat) in holders {
            let size = stat.get("size").and_then(Json::as_u64).unwrap_or(0);
            if size > limits.max_bytes {
                return Err(blob_rpc(app, BlobError::TooLarge { max: limits.max_bytes }));
            }
            let meta = PutMeta { type_: opt_str(&stat, "type"), name: opt_str(&stat, "name"), origin: opt_str(&stat, "origin").unwrap_or_else(|| node.clone()), cached: true };
            let t0 = Instant::now();
            match self.fetch_from(d, app, role, id, &node, size, limits, meta).await {
                Ok(r) => {
                    tracing::info!(%app, blob = %id, from = %node, bytes = size, ms = t0.elapsed().as_millis() as u64, "blobs: fetched and verified");
                    return Ok(r);
                }
                Err(e) => {
                    let why = mmux_proto::fleet::reason_of(&e).map(str::to_owned);
                    match why.as_deref() {
                        Some(reason::QUOTA) | Some(reason::TOO_LARGE) => return Err(e),
                        Some(reason::VERIFY_FAILED) => {
                            corrupt += 1;
                            tracing::warn!(%app, blob = %id, holder = %node, "blobs: the holder's copy does not hash to its id; trying the next holder");
                            // the holder re-hashes its copy and drops it when bad (fire and forget)
                            let (d2, a, r, n, i) = (d.clone(), app.to_owned(), role.to_owned(), node.clone(), id.to_owned());
                            tokio::spawn(async move {
                                let _ = ask(&d2, &a, &r, &n, TOPIC_VERIFY, json!({"id": i}), ASK_MS).await;
                            });
                        }
                        _ => tracing::info!(%app, blob = %id, holder = %node, err = %e, "blobs: fetch failed; trying the next holder"),
                    }
                    last = Some(e);
                }
            }
        }
        if corrupt > 0 && last.as_ref().and_then(mmux_proto::fleet::reason_of) == Some(reason::VERIFY_FAILED) {
            return Err(fleet_error(ErrorCode::Internal, reason::VERIFY_FAILED, format!("every holder's copy of {id} failed the hash check ({corrupt})")));
        }
        Err(last.unwrap_or_else(|| rpc(ErrorCode::NotFound, format!("no blob {id} for app {app}"))))
    }

    /// Pull `id` from `node` in chunks (WINDOW in flight, written in order), verify, ref it here.
    #[allow(clippy::too_many_arguments)]
    async fn fetch_from(&self, d: &Arc<Daemon>, app: &str, role: &str, id: &str, node: &str, size: u64, limits: Limits, meta: PutMeta) -> Result<BlobRef, RpcError> {
        let store = self.store()?;
        let a = app.to_owned();
        let mut w = Self::blocking({
            let store = store.clone();
            move || store.writer(&a, limits).map_err(|e| blob_rpc(&a, e))
        })
        .await?;
        let offsets: Vec<u64> = (0..size.div_ceil(CHUNK)).map(|i| i * CHUNK).collect();
        let mut chunks = futures::stream::iter(offsets)
            .map(|off| {
                let len = CHUNK.min(size - off);
                async move {
                    let r = ask(d, app, role, node, TOPIC_READ, json!({"id": id, "offset": off, "len": len}), READ_MS).await?;
                    let bytes = bin(&r).ok_or_else(|| rpc(ErrorCode::Internal, format!("{node}: mmux.blob.read without bytes")))?;
                    if bytes.len() as u64 != len {
                        // the holder's copy is not the size its ref says: a bad copy
                        return Err(fleet_error(ErrorCode::Internal, reason::VERIFY_FAILED, format!("{node}: short read at {off}: {} of {len} bytes", bytes.len())));
                    }
                    Ok::<Vec<u8>, RpcError>(bytes)
                }
            })
            .buffered(WINDOW);
        while let Some(c) = chunks.next().await {
            let c = c?;
            let a = app.to_owned();
            w = Self::blocking(move || {
                w.write(&c).map_err(|e| blob_rpc(&a, e))?;
                Ok(w)
            })
            .await?;
        }
        let hex = parse_id(id).unwrap_or_default().to_owned();
        let (a, now) = (app.to_owned(), self.now());
        Self::blocking(move || w.finish(meta, Some(&hex), now).map_err(|e| blob_rpc(&a, e))).await
    }

    // ------------------------------------------------------------------ app socket

    /// An app socket `blob.*` call (the `blobs` grant was checked by `appsock::handle`).
    pub async fn app_call(&self, d: &Arc<Daemon>, ident: &AppIdent, method: &str, p: Json) -> Result<Json, RpcError> {
        let (app, role) = (ident.app.as_str(), ident.role.as_str());
        match method {
            "blob.put" => {
                let meta = PutMeta { type_: opt_str(&p, "type"), name: opt_str(&p, "name"), origin: d.bus.node(), cached: false };
                self.put_socket(d, app, meta).await
            }
            "blob.get" => {
                let id = want_id(&p)?;
                let r = self.ensure_local(d, app, role, &id, opt_str(&p, "from").as_deref()).await?;
                let offset = p.get("offset").and_then(Json::as_u64).unwrap_or(0).min(r.size);
                let len = p.get("len").and_then(Json::as_u64).unwrap_or(u64::MAX).min(r.size - offset);
                let path = self.get_socket(d, app, &id, offset, len).await?;
                Ok(json!({"path": path, "id": r.id, "size": r.size, "type": r.type_, "name": r.name, "offset": offset, "len": len}))
            }
            m => self.common(d, app, role, &m["blob.".len()..], &p).await,
        }
    }

    /// The calls the app socket and the control socket share: `stat`, `where`, `pin`, `unpin`, `list`.
    async fn common(&self, d: &Arc<Daemon>, app: &str, role: &str, op: &str, p: &Json) -> Result<Json, RpcError> {
        let store = self.store()?;
        let a = app.to_owned();
        match op {
            "stat" => {
                let id = want_id(p)?;
                if let Some(r) = self.local(app, &id).await? {
                    let mut v = ref_json(&r);
                    v["local"] = json!(true);
                    return Ok(v);
                }
                let asked = self.holders(d, app, role, &id, opt_str(p, "from").as_deref()).await;
                match asked.into_iter().find_map(|(n, r)| r.ok().map(|v| (n, v))) {
                    Some((n, mut v)) => {
                        v["local"] = json!(false);
                        v["holder"] = json!(n);
                        Ok(v)
                    }
                    None => Err(rpc(ErrorCode::NotFound, format!("no blob {id} for app {app}"))),
                }
            }
            "where" => {
                let id = want_id(p)?;
                let mut holders = Vec::new();
                if let Some(r) = self.local(app, &id).await? {
                    holders.push(json!({"node": d.bus.node(), "size": r.size, "type": r.type_, "pinned": r.pinned(), "cached": r.cached}));
                }
                let mut missing = Vec::new();
                for (n, r) in self.holders(d, app, role, &id, None).await {
                    match r {
                        Ok(v) => holders.push(json!({"node": n, "size": v["size"], "type": v["type"], "pinned": v["pinned"], "cached": v["cached"]})),
                        Err(e) if e.code == ErrorCode::NotFound => {}
                        Err(e) => missing.push(json!({"node": n, "error": e.message})),
                    }
                }
                Ok(json!({"id": id, "holders": holders, "unreachable": missing}))
            }
            "pin" => {
                let id = want_id(p)?;
                let label = opt_str(p, "label").unwrap_or_else(|| "pinned".to_owned());
                self.ensure_local(d, app, role, &id, opt_str(p, "from").as_deref()).await?;
                Self::blocking(move || store.pin(&a, &id, &label).map(|r| ref_json(&r)).map_err(|e| blob_rpc(&a, e))).await
            }
            "unpin" => {
                let id = want_id(p)?;
                let (label, now) = (opt_str(p, "label"), self.now());
                Self::blocking(move || store.unpin(&a, &id, label.as_deref(), now).map(|r| ref_json(&r)).map_err(|e| blob_rpc(&a, e))).await
            }
            "list" | "ls" => {
                let (label, after) = (opt_str(p, "label"), opt_str(p, "after"));
                let limit = p.get("limit").and_then(Json::as_u64).map_or(LIST_DEFAULT, |n| n as usize);
                let (limits, ttl) = self.limits(d, app);
                Self::blocking(move || {
                    let refs = store.list(&a, label.as_deref(), after.as_deref(), limit).map_err(|e| blob_rpc(&a, e))?;
                    let used = store.usage(&a).map_err(|e| blob_rpc(&a, e))?;
                    Ok(json!({"blobs": refs, "used": used, "quota": limits.quota_bytes, "ttl_ms": ttl, "max_bytes": limits.max_bytes}))
                })
                .await
            }
            other => Err(rpc(ErrorCode::UnknownMethod, format!("blob.{other} is not a blob method"))),
        }
    }

    /// `blob.put`: a one-shot socket that takes the bytes (module doc).
    async fn put_socket(&self, d: &Arc<Daemon>, app: &str, meta: PutMeta) -> Result<Json, RpcError> {
        let store = self.store()?;
        let (limits, _) = self.limits(d, app);
        let a = app.to_owned();
        let w = Self::blocking({
            let store = store.clone();
            move || store.writer(&a, limits).map_err(|e| blob_rpc(&a, e))
        })
        .await?;
        let (upload, path, listener) = one_shot(d, "bp")?;
        let (wait, uid, now) = (accept_wait(d), d.cfg.allowed_uid, self.clock.lock().unwrap().clone());
        let app = app.to_owned();
        let p2 = path.clone();
        tokio::spawn(async move {
            let Some(sock) = accept_once(listener, &p2, wait, uid).await else { return };
            let _ = tokio::task::spawn_blocking(move || {
                let r = take_upload(&sock, w, meta, now.as_ref(), &app);
                let line = match &r {
                    Ok(b) => json!({"ok": ref_json(b)}),
                    Err(e) => json!({"error": super::appsock::to_jsonrpc_error(e)}),
                };
                match &r {
                    Ok(b) => tracing::info!(%app, blob = %b.id, bytes = b.size, "blobs: put"),
                    Err(e) => tracing::info!(%app, err = %e, "blobs: put refused"),
                }
                let mut s = &sock;
                let _ = s.write_all(format!("{line}\n").as_bytes());
                let _ = sock.shutdown(std::net::Shutdown::Both);
            })
            .await;
        });
        Ok(json!({"upload": upload, "path": path.to_string_lossy()}))
    }

    /// `blob.get`: a one-shot socket that gives `[offset, offset+len)` of the blob, then EOF.
    async fn get_socket(&self, d: &Arc<Daemon>, app: &str, id: &str, offset: u64, len: u64) -> Result<String, RpcError> {
        let store = self.store()?;
        let (_, path, listener) = one_shot(d, "bg")?;
        let (wait, uid) = (accept_wait(d), d.cfg.allowed_uid);
        let (app, id) = (app.to_owned(), id.to_owned());
        let p2 = path.clone();
        tokio::spawn(async move {
            let Some(sock) = accept_once(listener, &p2, wait, uid).await else { return };
            let _ = tokio::task::spawn_blocking(move || {
                let r = store.open_blob(&app, &id).map_err(|e| e.to_string()).and_then(|(f, _)| copy_range(f, &sock, offset, len).map_err(|e| e.to_string()));
                if let Err(e) = r {
                    tracing::debug!(%app, blob = %id, err = %e, "blobs: get socket ended early");
                }
                let _ = sock.shutdown(std::net::Shutdown::Both);
            })
            .await;
        });
        Ok(path.to_string_lossy().into_owned())
    }

    /// Up to `len` bytes of `app`'s `id` at `offset` (fetched here first if needed).
    #[allow(clippy::too_many_arguments)]
    pub async fn read(&self, d: &Arc<Daemon>, app: &str, role: &str, id: &str, offset: u64, len: u64, hint: Option<&str>) -> Result<(BlobRef, Vec<u8>), RpcError> {
        self.ensure_local(d, app, role, id, hint).await?;
        let store = self.store()?;
        let (a, i) = (app.to_owned(), id.to_owned());
        let len = len.min(CHUNK);
        Self::blocking(move || {
            let (f, r) = store.open_blob(&a, &i).map_err(|e| blob_rpc(&a, e))?;
            let off = offset.min(r.size);
            let mut buf = Vec::new();
            copy_range(f, &mut buf, off, len.min(r.size - off)).map_err(|e| rpc(ErrorCode::Internal, format!("blob read: {e}")))?;
            Ok((r, buf))
        })
        .await
    }

    // ------------------------------------------------------------------ control socket

    /// `blobs.*` on the control socket (the user: `mmux blobs`, the Mac's panel blob URLs). `None`:
    /// not one of them.
    pub async fn control_call(&self, d: &Arc<Daemon>, conn: &Arc<ConnCtx>, c: &Call) -> Option<Result<Value, RpcError>> {
        let Call::Unknown { method, params } = c else { return None };
        if !CONTROL_METHODS.contains(&method.as_str()) {
            return None;
        }
        if conn.internal {
            return Some(Err(fleet_error(ErrorCode::PermissionDenied, reason::DENIED, format!("{method}: the user's (control socket) or the control node's"))));
        }
        let p = if matches!(params, Value::Nil) { json!({}) } else { mp_to_json(params) };
        let r = self.control(d, method, params, &p).await;
        if let Err(e) = &r {
            tracing::debug!(%method, err = %e, "blobs: control call failed");
        }
        Some(r)
    }

    async fn control(&self, d: &Arc<Daemon>, method: &str, raw: &Value, p: &Json) -> Result<Value, RpcError> {
        if method == "blobs.gc" {
            return Ok(json_to_mp(&serde_json::to_value(self.gc(d).await?).unwrap_or(Json::Null)));
        }
        if method == "blobs.put.chunk" || method == "blobs.put.end" {
            return self.upload_step(method, raw, p).await;
        }
        let app = opt_str(p, "app").ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("{method} needs `app`")))?;
        if !mmux_appstate::blobs::valid_app(&app) {
            return Err(rpc(ErrorCode::InvalidParams, format!("bad app name {app:?}")));
        }
        if !app_uses_blobs(d, &app) {
            return Err(fleet_error(ErrorCode::PermissionDenied, reason::GRANT_MISSING, format!("app {app} holds no `blobs` grant on any machine (grants = [\"blobs\"] in its app.toml, then install)")));
        }
        match method {
            "blobs.read" => {
                let id = want_id(p)?;
                let offset = p.get("offset").and_then(Json::as_u64).unwrap_or(0);
                let len = p.get("len").and_then(Json::as_u64).unwrap_or(CHUNK);
                let (r, bytes) = self.read(d, &app, "", &id, offset, len, opt_str(p, "from").as_deref()).await?;
                let mut v = json_to_mp(&json!({"id": r.id, "size": r.size, "type": r.type_, "name": r.name, "offset": offset.min(r.size)}));
                if let Value::Map(m) = &mut v {
                    m.push((Value::from("bytes"), Value::Binary(bytes)));
                }
                Ok(v)
            }
            "blobs.put.begin" => {
                let store = self.store()?;
                let (limits, _) = self.limits(d, &app);
                let a = app.clone();
                let w = Self::blocking(move || store.writer(&a, limits).map_err(|e| blob_rpc(&a, e))).await?;
                let id = format!("up{}", ulid::Ulid::new().to_string().to_lowercase());
                let meta = PutMeta { type_: opt_str(p, "type"), name: opt_str(p, "name"), origin: d.bus.node(), cached: false };
                let mut ups = self.uploads.lock().unwrap();
                ups.retain(|_, u| u.last.elapsed() < UPLOAD_IDLE);
                ups.insert(id.clone(), Upload { app, writer: Some(w), meta, last: Instant::now() });
                Ok(json_to_mp(&json!({"upload": id, "max_bytes": limits.max_bytes, "quota": limits.quota_bytes})))
            }
            m => {
                let op = &m["blobs.".len()..];
                self.common(d, &app, "", op, p).await.map(|v| json_to_mp(&v))
            }
        }
    }

    /// `blobs.put.chunk{upload, bytes}` / `blobs.put.end{upload}`.
    async fn upload_step(&self, method: &str, raw: &Value, p: &Json) -> Result<Value, RpcError> {
        let id = opt_str(p, "upload").ok_or_else(|| rpc(ErrorCode::InvalidParams, format!("{method} needs `upload`")))?;
        let (app, w, meta) = {
            let mut ups = self.uploads.lock().unwrap();
            let u = ups.get_mut(&id).ok_or_else(|| rpc(ErrorCode::NotFound, format!("no upload {id} (it ended, failed or sat idle > {} s)", UPLOAD_IDLE.as_secs())))?;
            let w = u.writer.take().ok_or_else(|| rpc(ErrorCode::Busy, format!("upload {id}: one chunk at a time")))?;
            u.last = Instant::now();
            (u.app.clone(), w, u.meta.clone())
        };
        if method == "blobs.put.end" {
            self.uploads.lock().unwrap().remove(&id);
            let now = self.now();
            let a = app.clone();
            let r = Self::blocking(move || w.finish(meta, None, now).map_err(|e| blob_rpc(&a, e))).await?;
            tracing::info!(%app, blob = %r.id, bytes = r.size, "blobs: put (control)");
            return Ok(json_to_mp(&ref_json(&r)));
        }
        let bytes = match raw {
            Value::Map(m) => m.iter().find(|(k, _)| k.as_str() == Some("bytes")).and_then(|(_, v)| match v {
                Value::Binary(b) => Some(b.clone()),
                Value::Array(a) => a.iter().map(|x| x.as_u64().map(|b| b as u8)).collect(),
                _ => None,
            }),
            _ => None,
        }
        .ok_or_else(|| rpc(ErrorCode::InvalidParams, "blobs.put.chunk needs `bytes`"))?;
        let a = app.clone();
        let r = Self::blocking(move || {
            let mut w = w;
            w.write(&bytes).map_err(|e| blob_rpc(&a, e))?;
            Ok(w)
        })
        .await;
        match r {
            Ok(w) => {
                let size = w.size();
                if let Some(u) = self.uploads.lock().unwrap().get_mut(&id) {
                    u.writer = Some(w);
                }
                Ok(json_to_mp(&json!({"size": size})))
            }
            Err(e) => {
                self.uploads.lock().unwrap().remove(&id);
                Err(e)
            }
        }
    }

    /// `apps rm`: the app's refs here go (files at the next gc).
    pub fn purge(&self, app: &str) {
        if let Ok(store) = self.store() {
            match store.purge_app(app) {
                Ok(n) if n > 0 => tracing::info!(%app, refs = n, "blobs: app removed; its refs dropped"),
                Ok(_) => {}
                Err(e) => tracing::warn!(%app, err = %e, "blobs: purge failed"),
            }
        }
    }
}

/// Does `app` hold the `blobs` grant on any machine (the signed Policy)?
pub fn app_uses_blobs(d: &Daemon, app: &str) -> bool {
    d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(app).map(|c| c.grants.keys().any(|n| grants_for(c, n).contains(&Grant::Blobs)))).unwrap_or(false)
}

/// The bytes of a `{bytes: bin}` reply.
fn bin(v: &Value) -> Option<Vec<u8>> {
    let Value::Map(m) = v else { return None };
    m.iter().find(|(k, _)| k.as_str() == Some("bytes")).and_then(|(_, v)| match v {
        Value::Binary(b) => Some(b.clone()),
        _ => None,
    })
}

/// One `mmux.blob.*` request to `node` as `app` (signed by this daemon).
async fn ask(d: &Arc<Daemon>, app: &str, role: &str, node: &str, topic: &str, data: Json, timeout_ms: u64) -> Result<Value, RpcError> {
    let origin = AppOrigin { app: app.to_owned(), role: role.to_owned(), node: d.bus.node(), conn: 0 };
    let bp = BusPublishParams { topic: topic.to_owned(), kind: BusKind::Request, to: Some(node.to_owned()), data: json_to_mp(&data), timeout_ms, ..Default::default() };
    match d.bus.publish_app(origin, bp).await {
        Ok(r) => Ok(r.reply.unwrap_or(Value::Nil)),
        Err(e) => Err(super::remotecall::caller_error(node, e)),
    }
}

fn accept_wait(d: &Daemon) -> Duration { Duration::from_millis(d.cfg.daemon.apps.stream_accept_ms.max(100)) }

/// A one-shot socket under the runtime dir (`0600`, dir `0700`): `(id, path, listener)`.
fn one_shot(d: &Daemon, prefix: &str) -> Result<(String, PathBuf, UnixListener), RpcError> {
    use std::os::unix::fs::PermissionsExt;
    let id = format!("{prefix}{}", ulid::Ulid::new().to_string().to_lowercase());
    let dir = d.apps.runtime_dir().to_owned();
    crate::paths::ensure_private_dir(&dir).map_err(|e| rpc(ErrorCode::Internal, format!("blob socket dir: {e}")))?;
    let path = dir.join(format!("{id}.sock"));
    let l = UnixListener::bind(&path).map_err(|e| rpc(ErrorCode::Internal, format!("blob socket: {e}")))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| rpc(ErrorCode::Internal, format!("blob socket: {e}")))?;
    Ok((id, path, l))
}

/// The one connection (daemon uid only, within `wait`) as a blocking std socket; the path goes.
async fn accept_once(l: UnixListener, path: &std::path::Path, wait: Duration, uid: u32) -> Option<std::os::unix::net::UnixStream> {
    let r = tokio::time::timeout(wait, l.accept()).await;
    let _ = std::fs::remove_file(path);
    drop(l);
    let Ok(Ok((s, _))) = r else { return None };
    if !s.peer_cred().is_ok_and(|c| crate::server::peer_allowed(c.uid(), uid)) {
        tracing::warn!("blob socket: connection from a foreign uid refused");
        return None;
    }
    let s = s.into_std().ok()?;
    s.set_nonblocking(false).ok()?;
    s.set_read_timeout(Some(SOCKET_IDLE)).ok()?;
    s.set_write_timeout(Some(SOCKET_IDLE)).ok()?;
    Some(s)
}

/// The bytes from `sock` until EOF into `w`, then finish.
fn take_upload(sock: &std::os::unix::net::UnixStream, mut w: Writer, meta: PutMeta, clock: &dyn Clock, app: &str) -> Result<BlobRef, RpcError> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut s = sock;
    loop {
        let n = match s.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(rpc(ErrorCode::Internal, format!("blob upload: {e}"))),
        };
        if n == 0 {
            break;
        }
        w.write(&buf[..n]).map_err(|e| blob_rpc(app, e))?;
    }
    w.finish(meta, None, clock.wall_ms()).map_err(|e| blob_rpc(app, e))
}

/// `len` bytes of `f` from `offset` into `out`.
fn copy_range(mut f: std::fs::File, mut out: impl Write, offset: u64, len: u64) -> std::io::Result<()> {
    f.seek(SeekFrom::Start(offset))?;
    let n = std::io::copy(&mut f.take(len), &mut out)?;
    if n != len {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, format!("{n} of {len} bytes")));
    }
    out.flush()
}

// ------------------------------------------------------------------ holder side

struct BlobSink {
    daemon: Weak<Daemon>,
}

#[async_trait]
impl BusSink for BlobSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { vec!["mmux.blob.*".to_owned()] }

    /// Only requests addressed to this node by name.
    fn accepts(&self, msg: &BusMsg) -> bool {
        let node = self.daemon.upgrade().map(|d| d.bus.node()).unwrap_or_default();
        !node.is_empty() && msg.to.as_deref() == Some(node.as_str())
    }

    async fn signal(&self, _msg: &BusMsg) {}

    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let d = self.daemon.upgrade().ok_or_else(|| rpc(ErrorCode::RelayDown, "the daemon is shutting down"))?;
        let r = serve(&d, msg).await;
        if let Err(e) = &r {
            if e.code != ErrorCode::NotFound {
                tracing::debug!(req = %msg.id, peer = %msg.from, app = %msg.app, topic = %msg.topic, err = %e, "blobs: request refused");
            }
        }
        r
    }
}

/// Who may ask: a signed app message from a roster machine where the app holds `blobs` (or the control node).
fn authorize(d: &Daemon, msg: &BusMsg) -> Result<(), RpcError> {
    let deny = |r: &str, why: String| {
        tracing::info!(req = %msg.id, peer = %msg.from, app = %msg.app, reason = r, why = %why, "blobs: request refused");
        Err(fleet_error(ErrorCode::PermissionDenied, r, format!("{} from {}: {why}", msg.topic, msg.from)))
    };
    if msg.app.is_empty() || !mmux_appstate::blobs::valid_app(&msg.app) {
        return deny(reason::DENIED, "blob requests carry an app identity".into());
    }
    let Some((_, roster)) = d.apps.fleetdocs.roster() else { return deny(reason::NOT_IN_ROSTER, "this node holds no roster".into()) };
    if let Err(r) = verify_msg(msg, &roster) {
        return deny(r, format!("signature check failed ({r})"));
    }
    if super::bundles::is_control(Some(&roster), &msg.from) {
        return Ok(());
    }
    let granted = d.apps.fleetdocs.policy().and_then(|(_, p)| p.consent.get(&msg.app).map(|c| grants_for(c, &msg.from).contains(&Grant::Blobs))).unwrap_or(false);
    if !granted {
        return deny(reason::GRANT_MISSING, format!("app {} has no `blobs` grant on {}", msg.app, msg.from));
    }
    Ok(())
}

async fn serve(d: &Arc<Daemon>, msg: &BusMsg) -> Result<Value, RpcError> {
    authorize(d, msg)?;
    let p = mp_to_json(&msg.data);
    let id = want_id(&p)?;
    let blobs = &d.apps.blobs;
    let store = blobs.store()?;
    let app = msg.app.clone();
    match msg.topic.as_str() {
        TOPIC_STAT => {
            let r = blobs.local(&app, &id).await?.ok_or_else(|| rpc(ErrorCode::NotFound, format!("no blob {id} here")))?;
            Ok(json_to_mp(&json!({"id": r.id, "size": r.size, "type": r.type_, "name": r.name, "origin": r.origin, "pinned": r.pinned(), "cached": r.cached})))
        }
        TOPIC_READ => {
            let offset = p.get("offset").and_then(Json::as_u64).unwrap_or(0);
            let len = p.get("len").and_then(Json::as_u64).unwrap_or(CHUNK).min(CHUNK);
            let (size, bytes) = Blobs::blocking(move || {
                let (f, r) = store.open_blob(&app, &id).map_err(|e| blob_rpc(&app, e))?;
                let have = f.metadata().map(|m| m.len()).unwrap_or(0);
                if have != r.size {
                    // truncated or grown since it was verified: never serve it
                    let hex = parse_id(&id).unwrap_or_default().to_owned();
                    let _ = store.evict(&hex);
                    tracing::warn!(blob = %id, have, want = r.size, "blobs: this machine's copy has the wrong size; evicted");
                    return Err(fleet_error(ErrorCode::Internal, reason::VERIFY_FAILED, format!("{id}: the copy here is {have} bytes, not {}", r.size)));
                }
                let off = offset.min(r.size);
                let mut buf = Vec::with_capacity(len.min(r.size - off) as usize);
                copy_range(f, &mut buf, off, len.min(r.size - off)).map_err(|e| rpc(ErrorCode::Internal, format!("blob read: {e}")))?;
                Ok((r.size, buf))
            })
            .await?;
            let mut v = json_to_mp(&json!({"size": size}));
            if let Value::Map(m) = &mut v {
                m.push((Value::from("bytes"), Value::Binary(bytes)));
            }
            Ok(v)
        }
        TOPIC_VERIFY => {
            // a reader found this machine's copy bad: re-hash, drop it when it is
            if blobs.local(&app, &id).await?.is_none() {
                return Err(rpc(ErrorCode::NotFound, format!("no blob {id} here")));
            }
            let hex = parse_id(&id).unwrap_or_default().to_owned();
            let ok = Blobs::blocking(move || {
                let ok = store.verify(&hex).map_err(|e| blob_rpc(&app, e))?;
                if !ok {
                    store.evict(&hex).map_err(|e| blob_rpc(&app, e))?;
                }
                Ok(ok)
            })
            .await?;
            if !ok {
                tracing::warn!(blob = %id, reporter = %msg.from, "blobs: this machine's copy failed its hash check; evicted");
            }
            Ok(json_to_mp(&json!({"ok": ok})))
        }
        t => Err(rpc(ErrorCode::NotFound, format!("no handler for {t}"))),
    }
}

async fn gc_loop(d: Weak<Daemon>, every_ms: u64) {
    loop {
        tokio::time::sleep(Duration::from_millis(every_ms)).await;
        let Some(d) = d.upgrade() else { return };
        if d.apps.blobs.store.get().is_none() && !d.apps.blobs.dir.join(mmux_appstate::blobs::REFS_FILE).exists() {
            continue; // never used on this machine
        }
        if let Err(e) = d.apps.blobs.gc(&d).await {
            tracing::warn!(err = %e, "blobs: gc failed");
        }
    }
}
