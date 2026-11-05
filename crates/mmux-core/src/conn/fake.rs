//! In-process fake daemon for tests (feature `fake`), speaking mmux-proto
//! exactly like mmuxd should (as far as the client side cares):
//!
//! - `hello` → `welcome` (or `incompatible`), `host.info`, `host.subscribe`
//!   (exact names + `prefix.*` / `*` globs), `session.list/create/kill`,
//!   `pane.spawn/attach/detach/resize/snapshot/kill`.
//! - Pane output has a running `seq`, a replay buffer (default 256 KiB) for
//!   `pane.attach{resume_seq}`, otherwise a snapshot.
//! - DATA is sent only within CREDIT the client granted (initial window 0),
//!   so a client that never grants never gets bytes.
//! - Panes: `kind = shell` is a tiny line-echo shell (`$ ` prompt, `echo X`,
//!   `seq N`, `exit`); `argv` runs a real process (stdout/stderr = output,
//!   INPUT = stdin) and the pane exits with it.
//! - Services ([`FakeServices`], wave 7): `git.diff/stage/unstage/discard`,
//!   `repo.add`, `worktree.list/create`, `nvim.open`, `plugin.view/command`,
//!   `resource.open` (page → FETCH channel served from `files`, file → inline),
//!   `resource.close`, `layout.get/put` (put emits `session.changed` with the blob).
//!   Every service call is recorded in `calls` as (method, JSON params).
//! - Fault injection: [`FakeDaemon::drop_connections`] (network loss),
//!   [`FakeConnector`] with queued open_stream failures + prepare counting.
//! - Paste (CONTRACTS §10): `file.put.begin/chunk/commit/abort` into
//!   [`FakeDaemon::paste_dir`] (a temp dir), same naming / `have` dedupe /
//!   in-order + sha rules as mmuxd, recorded in `calls` (chunk data as its
//!   length only). [`FakeOpts::files`] = false drops the `files` cap (an old
//!   daemon: the methods are `unknown_method`); [`FakeOpts::put_delay_ms`]
//!   slows every chunk. Defaults come from `MMUX_FAKE_FILES=0` and
//!   `MMUX_FAKE_PUT_DELAY_MS` (ui-test `paste-old-daemon` / `paste-progress`).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use mmux_proto::{
    envelope::{Envelope, Event, Request, Response},
    error::{ErrorCode, RpcError},
    events::{self as ev, EventData, Topic},
    frame::{Frame, FrameCodec, FrameKind},
    handshake::{caps, Welcome, PROTO_VERSION},
    ids::{HostId, PaneId, SessionId},
    methods::{Call, Empty, PaneAttachResult, PaneSpawnResult, SessionListResult, Snapshot, AttachStart},
    model::{ExitStatus, HostInfo, Pane, PaneKind, PaneState, Session, Size},
    stream::CloseReason,
    value::to_value,
    ChannelAllocator, ChannelId,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, watch},
};
use tokio_util::codec::Framed;

use crate::connector::{classify, Class, Connector, Failure, Need, Output, ReauthRule, Stream, Ui};

#[derive(Debug, Clone)]
pub struct FakeOpts {
    pub replay_cap: usize,
    pub proto: u32,
    pub daemon_version: String,
    /// Bytes of history a snapshot carries (default 4096).
    pub snapshot_tail: usize,
    /// Chunk snapshots like mmuxd (F1): (inline bytes, bytes per chunk).
    pub chunk: Option<(usize, usize)>,
    /// Advertise `caps::FILES` and accept `file.put.*` (default: unless `MMUX_FAKE_FILES=0`).
    pub files: bool,
    /// Delay before answering each `file.put.chunk`, ms (default: `MMUX_FAKE_PUT_DELAY_MS`, else 0).
    pub put_delay_ms: u64,
}

impl Default for FakeOpts {
    fn default() -> Self {
        Self {
            replay_cap: 256 * 1024,
            proto: PROTO_VERSION,
            daemon_version: "0.1.0-fake".into(),
            snapshot_tail: 4096,
            chunk: None,
            files: std::env::var("MMUX_FAKE_FILES").map_or(true, |v| v.trim() != "0"),
            put_delay_ms: std::env::var("MMUX_FAKE_PUT_DELAY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0),
        }
    }
}

/// One open `file.put` upload in the fake.
struct FakeUpload {
    begin: mmux_proto::files::FilePutBeginParams,
    /// `have` path: the bytes are already there.
    have: Option<String>,
    data: Vec<u8>,
}

/// `file.put.*` state (shared by every connection of one fake daemon).
#[derive(Default)]
struct FakeFiles {
    dir: Option<std::path::PathBuf>,
    next: u64,
    open: HashMap<String, FakeUpload>,
}

struct FakePane {
    info: Pane,
    hist: Vec<u8>,
    base: u64,
    /// (end seq, exited)
    end: watch::Sender<(u64, bool)>,
    input: mpsc::UnboundedSender<Bytes>,
}

impl FakePane {
    fn end_seq(&self) -> u64 { self.base + self.hist.len() as u64 }
}

/// A live connection's event sender and its subscribed topics.
type Sub = (mpsc::UnboundedSender<Event>, Arc<Mutex<Vec<String>>>);

#[derive(Default)]
struct State {
    sessions: BTreeMap<SessionId, Session>,
    panes: HashMap<PaneId, FakePane>,
    conns: Vec<tokio::task::JoinHandle<()>>,
    /// Event senders of live connections with their topics.
    subs: Vec<Sub>,
}

/// Scriptable state behind the non-pane methods (tests poke it directly).
#[derive(Default)]
pub struct FakeServices {
    /// worktree → (unstaged, staged) diff.
    pub diffs: BTreeMap<mmux_proto::ids::WorktreeId, (mmux_proto::methods::GitDiffResult, mmux_proto::methods::GitDiffResult)>,
    pub repos: Vec<mmux_proto::model::Repo>,
    pub worktrees: Vec<mmux_proto::model::Worktree>,
    /// Absolute path → (mime, bytes): page FETCH + file resources.
    pub files: BTreeMap<String, (String, Vec<u8>)>,
    /// Declared view id (`pr-status.panel`) → (kind, content JSON).
    pub plugin_views: BTreeMap<String, (mmux_proto::model::ViewKind, serde_json::Value)>,
    /// (method, params as JSON).
    pub calls: Vec<(String, serde_json::Value)>,
    /// nvim pane per worktree (reused by later `nvim.open`s).
    pub nvim: BTreeMap<mmux_proto::ids::WorktreeId, PaneId>,
}

impl FakeServices {
    pub fn calls_to(&self, m: &str) -> Vec<serde_json::Value> {
        self.calls.iter().filter(|(x, _)| x == m).map(|(_, v)| v.clone()).collect()
    }
}

#[derive(Clone)]
pub struct FakeDaemon {
    /// Non-pane services (git, nvim, plugins, resources, layouts).
    pub svc: Arc<Mutex<FakeServices>>,
    st: Arc<Mutex<State>>,
    pub opts: FakeOpts,
    /// Live proto / version (tests flip them to simulate an upgrade).
    live: Arc<Mutex<(u32, String)>>,
    pub host_id: HostId,
    pub connections: Arc<AtomicU32>,
    /// CLOSE frames received from clients (dropped views).
    pub closes: Arc<AtomicU32>,
    /// `snapshot.chunk` events sent.
    pub chunks_sent: Arc<AtomicU32>,
    /// `file.put.*` uploads and the paste dir.
    files: Arc<Mutex<FakeFiles>>,
}

impl Default for FakeDaemon {
    fn default() -> Self { Self::new(FakeOpts::default()) }
}

fn topic_match(subs: &[String], topic: &str) -> bool {
    subs.iter().any(|s| s == "*" || s == topic || s.strip_suffix('*').is_some_and(|p| topic.starts_with(p)))
}

impl FakeDaemon {
    pub fn new(opts: FakeOpts) -> Self {
        let live = Arc::new(Mutex::new((opts.proto, opts.daemon_version.clone())));
        Self { svc: Arc::default(), st: Arc::default(), opts, live, host_id: HostId::new(), connections: Arc::default(), closes: Arc::default(), chunks_sent: Arc::default(), files: Arc::default() }
    }

    /// Where committed `file.put` files land: a temp dir per fake daemon
    /// (`$TMPDIR/mmux-fake-paste-<pid>-<host id>`), created on first use.
    pub fn paste_dir(&self) -> std::path::PathBuf {
        let mut f = self.files.lock().unwrap();
        f.dir.get_or_insert_with(|| std::env::temp_dir().join(format!("mmux-fake-paste-{}-{}", std::process::id(), self.host_id))).clone()
    }

    /// Uploads begun and not yet committed or aborted.
    pub fn open_uploads(&self) -> usize { self.files.lock().unwrap().open.len() }

    /// One `file.put.*` call (CONTRACTS §10, the parts a client sees): `begin`
    /// dedupes by sha (`have`), chunks must come in order, `commit` checks
    /// size + sha256 and writes `<sha8>-<safe name>`; `abort` drops the upload.
    fn file_call(&self, fc: mmux_proto::files::FileCall) -> Result<mmux_proto::Value, RpcError> {
        use mmux_proto::files::{FileCall, FilePutBeginResult, FilePutResult, CHUNK, MAX_FILE, MAX_UPLOADS};
        use sha2::{Digest, Sha256};
        let bad = |m: &str| RpcError::new(ErrorCode::InvalidParams, m);
        let val = |v: Result<mmux_proto::Value, mmux_proto::ProtoError>| v.map_err(|e| e.to_rpc());
        let dir = self.paste_dir();
        let mut f = self.files.lock().unwrap();
        match fc {
            FileCall::Begin(p) => {
                if p.size > MAX_FILE {
                    return Err(bad("file too large"));
                }
                if p.sha256.len() != 64 || !p.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad("sha256 must be 64 hex digits"));
                }
                if f.open.len() >= MAX_UPLOADS {
                    return Err(RpcError::new(ErrorCode::Busy, "too many uploads"));
                }
                let path = dir.join(format!("{}-{}", &p.sha256[..8], fake_safe_name(&p.name, &p.mime)));
                let have = std::fs::read(&path).ok().filter(|b| hex(&Sha256::digest(b)) == p.sha256).map(|_| path.display().to_string());
                f.next += 1;
                let upload = format!("u{}", f.next);
                let r = FilePutBeginResult { upload: upload.clone(), have: have.clone(), chunk: CHUNK };
                f.open.insert(upload, FakeUpload { begin: p, have, data: vec![] });
                val(to_value(&r))
            }
            FileCall::Chunk(p) => {
                let Some(u) = f.open.get_mut(&p.upload) else { return Err(RpcError::new(ErrorCode::NotFound, "no such upload")) };
                if u.have.is_some() {
                    return Err(bad("upload already complete (have)"));
                }
                if p.offset != u.data.len() as u64 || u.data.len() as u64 + p.data.len() as u64 > u.begin.size {
                    return Err(bad("chunk out of order"));
                }
                u.data.extend_from_slice(&p.data);
                val(to_value(&Empty {}))
            }
            FileCall::Commit(p) => {
                let Some(u) = f.open.remove(&p.upload) else { return Err(RpcError::new(ErrorCode::NotFound, "no such upload")) };
                let path = dir.join(format!("{}-{}", &u.begin.sha256[..8], fake_safe_name(&u.begin.name, &u.begin.mime)));
                if u.have.is_none() {
                    if u.data.len() as u64 != u.begin.size || hex(&Sha256::digest(&u.data)) != u.begin.sha256 {
                        return Err(bad("sha256 mismatch"));
                    }
                    std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, &u.data)).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
                }
                val(to_value(&FilePutResult { path: path.display().to_string(), size: u.begin.size, sha256: u.begin.sha256 }))
            }
            FileCall::Abort(p) => {
                f.open.remove(&p.upload);
                val(to_value(&Empty {}))
            }
        }
    }

    /// Split `s` like mmuxd's snapwire when `opts.chunk` is set; the
    /// `snapshot.chunk` events go to `trailer` (sent right after the response).
    fn chunked(&self, mut s: Snapshot, trailer: &mut Vec<Frame>) -> Snapshot {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let Some((inline, chunk)) = self.opts.chunk else { return s };
        if s.bytes.len() <= inline {
            return s;
        }
        let id = u64::from(NEXT.fetch_add(1, Ordering::SeqCst));
        let total = s.bytes.len();
        let rest = s.bytes.split_off(inline);
        s.total_len = Some(total as u64);
        s.chunk_id = Some(id);
        let n = rest.chunks(chunk).count();
        for (i, c) in rest.chunks(chunk).enumerate() {
            let data = to_value(&ev::SnapshotChunk { chunk_id: id, offset: (inline + i * chunk) as u64, bytes: c.to_vec(), last: i + 1 == n }).unwrap();
            trailer.push(Frame::ctrl(&Envelope::Event(Event { topic: "snapshot.chunk".into(), data })).unwrap());
        }
        self.chunks_sent.fetch_add(n as u32, Ordering::SeqCst);
        s
    }

    /// Change what new handshakes report (simulated daemon restart/upgrade).
    pub fn set_daemon(&self, proto: u32, version: &str) { *self.live.lock().unwrap() = (proto, version.to_owned()); }

    /// Serve one connection (spawned; tracked for [`Self::drop_connections`]).
    pub fn serve<T: AsyncRead + AsyncWrite + Send + 'static>(&self, io: T) {
        let me = self.clone();
        self.connections.fetch_add(1, Ordering::SeqCst);
        let h = tokio::spawn(async move { me.conn(io).await });
        self.st.lock().unwrap().conns.push(h);
    }

    /// Listen on a unix socket (for CLI tests via the local connector).
    pub fn listen_unix(&self, path: &std::path::Path) -> std::io::Result<tokio::task::JoinHandle<()>> {
        let l = tokio::net::UnixListener::bind(path)?;
        let me = self.clone();
        Ok(tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                me.serve(s);
            }
        }))
    }

    /// Kill every live connection (simulated network loss). Panes keep running.
    pub fn drop_connections(&self) {
        let mut st = self.st.lock().unwrap();
        for h in st.conns.drain(..) {
            h.abort();
        }
        st.subs.clear();
    }

    /// Append output to a pane (as if the program wrote it).
    pub fn pane_output(&self, pane: PaneId, b: &[u8]) { push_output(&self.st, self.opts.replay_cap, pane, b) }

    pub fn pane_end_seq(&self, pane: PaneId) -> Option<u64> { self.st.lock().unwrap().panes.get(&pane).map(|p| p.end_seq()) }

    /// Full output of a pane still in the replay buffer.
    pub fn pane_history(&self, pane: PaneId) -> Vec<u8> {
        self.st.lock().unwrap().panes.get(&pane).map(|p| p.hist.clone()).unwrap_or_default()
    }

    pub fn panes(&self) -> Vec<PaneId> { self.st.lock().unwrap().panes.keys().copied().collect() }

    /// Send an event to every subscribed connection (tests).
    pub fn emit_event(&self, data: EventData) { self.emit(data) }

    fn emit(&self, data: EventData) {
        let Ok(e) = Event::from_data(&data) else { return };
        let st = self.st.lock().unwrap();
        for (tx, topics) in &st.subs {
            if topic_match(&topics.lock().unwrap(), &e.topic) {
                let _ = tx.send(e.clone());
            }
        }
    }

    async fn conn<T: AsyncRead + AsyncWrite + Send + 'static>(self, io: T) {
        let (mut sink, mut src) = Framed::new(io, FrameCodec).split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Frame>();
        let writer = tokio::spawn(async move {
            while let Some(f) = out_rx.recv().await {
                if sink.send(f).await.is_err() {
                    return;
                }
            }
        });
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
        let topics = Arc::new(Mutex::new(Vec::<String>::new()));
        self.st.lock().unwrap().subs.push((ev_tx, topics.clone()));
        let out2 = out.clone();
        let evw = tokio::spawn(async move {
            while let Some(e) = ev_rx.recv().await {
                if let Ok(f) = Frame::ctrl(&Envelope::Event(e)) {
                    let _ = out2.send(f);
                }
            }
        });

        let mut alloc = ChannelAllocator::new();
        // channel -> (pane, credit granted total, pump)
        let mut chans: HashMap<ChannelId, (PaneId, watch::Sender<u64>, tokio::task::JoinHandle<()>)> = HashMap::new();
        let mut hello_done = false;
        // FETCH channels: channel → page directory
        let mut fetch: HashMap<ChannelId, String> = HashMap::new();
        // Abort pumps when the connection task ends (incl. abort).
        struct Guard(Vec<tokio::task::JoinHandle<()>>);
        impl Drop for Guard {
            fn drop(&mut self) {
                for h in &self.0 {
                    h.abort();
                }
            }
        }
        // file.put.* run in order on their own task (a slow chunk must not stall pane input)
        let (files_tx, mut files_rx) = mpsc::unbounded_channel::<(Request, mmux_proto::files::FileCall)>();
        let (me, out3) = (self.clone(), out.clone());
        let filew = tokio::spawn(async move {
            while let Some((req, fc)) = files_rx.recv().await {
                if matches!(fc, mmux_proto::files::FileCall::Chunk(_)) && me.opts.put_delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(me.opts.put_delay_ms)).await;
                }
                let resp = match me.file_call(fc) {
                    Ok(v) => Response::ok_raw(req.id, v),
                    Err(e) => Response::err(req.id, e),
                };
                let _ = out3.send(Frame::ctrl(&Envelope::Response(resp)).unwrap());
            }
        });
        let mut guard = Guard(vec![writer, evw, filew]);

        while let Some(Ok(f)) = src.next().await {
            match f.kind {
                FrameKind::Credit => {
                    if let (Some(n), Some((_, c, _))) = (f.as_credit(), chans.get(&f.channel)) {
                        c.send_modify(|g| *g += n as u64);
                    }
                }
                FrameKind::Input => {
                    if let Some((pane, _, _)) = chans.get(&f.channel) {
                        if let Some(p) = self.st.lock().unwrap().panes.get(pane) {
                            let _ = p.input.send(f.payload.clone());
                        }
                    }
                }
                FrameKind::Close => {
                    // client-side detach (dropped view)
                    if let Some((_, _, pump)) = chans.remove(&f.channel) {
                        pump.abort();
                        self.closes.fetch_add(1, Ordering::SeqCst);
                    }
                }
                FrameKind::Fetch => {
                    let (Some(root), Ok(mmux_proto::stream::FetchMsg::Request { req, path })) = (fetch.get(&f.channel), f.fetch_msg()) else { continue };
                    let full = format!("{}/{}", root.trim_end_matches('/'), path.trim_start_matches('/'));
                    let hit = self.svc.lock().unwrap().files.get(&full).cloned();
                    let (status, mime, body) = match hit {
                        Some((m, b)) if !path.contains("..") => (200, Some(m), b),
                        _ if path.contains("..") => (403, None, vec![]),
                        _ => (404, Some("text/plain".to_string()), b"not found".to_vec()),
                    };
                    // split like mmuxd: ≤ 64 KiB per response
                    let chunks: Vec<Vec<u8>> = if body.is_empty() { vec![vec![]] } else { body.chunks(64 * 1024).map(|c| c.to_vec()).collect() };
                    let n = chunks.len();
                    for (k, c) in chunks.into_iter().enumerate() {
                        let m = mmux_proto::stream::FetchMsg::Response { req, status, mime: mime.clone(), body: c, more: k + 1 < n };
                        if let Ok(fr) = Frame::fetch(f.channel, &m) {
                            let _ = out.send(fr);
                        }
                    }
                }
                FrameKind::Ctrl => {
                    let Ok(Envelope::Request(req)) = f.envelope() else { continue };
                    if let (true, true, Ok(call)) = (hello_done, self.opts.files, req.call()) {
                        if let Some(fc) = mmux_proto::files::decode(&call) {
                            let pj = match &fc {
                                // never the bytes: upload, offset and length
                                Ok(mmux_proto::files::PasteCall::File(mmux_proto::files::FileCall::Chunk(c))) => {
                                    serde_json::json!({"upload": c.upload, "offset": c.offset, "len": c.data.len()})
                                }
                                _ => call.params_value().ok().and_then(|v| mmux_proto::value::from_value::<serde_json::Value>(&v).ok()).unwrap_or_default(),
                            };
                            self.svc.lock().unwrap().calls.push((call.method().to_string(), pj));
                            match fc {
                                Ok(mmux_proto::files::PasteCall::File(fc)) => {
                                    let _ = files_tx.send((req, fc));
                                }
                                Ok(mmux_proto::files::PasteCall::Clip(_)) => {
                                    let r = Response::err(req.id, RpcError::new(ErrorCode::UnknownMethod, call.method()));
                                    let _ = out.send(Frame::ctrl(&Envelope::Response(r)).unwrap());
                                }
                                Err(e) => {
                                    let _ = out.send(Frame::ctrl(&Envelope::Response(Response::err(req.id, e.to_rpc()))).unwrap());
                                }
                            }
                            continue;
                        }
                    }
                    let mut trailer = Vec::new();
                    if let Some(r) = self.service(&req, &mut alloc, &mut fetch) {
                        let _ = out.send(Frame::ctrl(&Envelope::Response(r)).unwrap());
                        continue;
                    }
                    let resp = self.handle(&req, &mut hello_done, &topics, &mut alloc, &mut chans, &out, &mut trailer);
                    let close = matches!(&resp.result, Err(e) if e.code == ErrorCode::Incompatible);
                    let _ = out.send(Frame::ctrl(&Envelope::Response(resp)).unwrap());
                    for f in trailer {
                        let _ = out.send(f);
                    }
                    if close {
                        break;
                    }
                }
                _ => {}
            }
        }
        for (_, (_, _, pump)) in chans.drain() {
            pump.abort();
        }
        // give the writer a moment to flush the last response
        tokio::task::yield_now().await;
        guard.0.clear();
    }

    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    fn handle(
        &self,
        req: &Request,
        hello_done: &mut bool,
        topics: &Arc<Mutex<Vec<String>>>,
        alloc: &mut ChannelAllocator,
        chans: &mut HashMap<ChannelId, (PaneId, watch::Sender<u64>, tokio::task::JoinHandle<()>)>,
        out: &mpsc::UnboundedSender<Frame>,
        trailer: &mut Vec<Frame>,
    ) -> Response {
        let err = |code, msg: &str| Response::err(req.id, RpcError::new(code, msg));
        let call = match req.call() {
            Ok(c) => c,
            Err(e) => return Response::err(req.id, e.to_rpc()),
        };
        if !*hello_done && !matches!(call, Call::Hello(_)) {
            return err(ErrorCode::InvalidParams, "hello first");
        }
        let ok = |v: Result<mmux_proto::Value, _>| match v {
            Ok(v) => Response::ok_raw(req.id, v),
            Err(e) => Response::err(req.id, mmux_proto::ProtoError::to_rpc(&e)),
        };
        match call {
            Call::Hello(h) => {
                let (proto, version) = self.live.lock().unwrap().clone();
                if h.proto != proto {
                    return err(ErrorCode::Incompatible, &format!("client proto {} != daemon proto {}", h.proto, proto));
                }
                *hello_done = true;
                ok(to_value(&Welcome {
                    proto,
                    daemon_version: version,
                    host_id: self.host_id,
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                    caps: if self.opts.files { vec![caps::RESUME.into(), caps::FILES.into()] } else { vec![caps::RESUME.into()] },
                    ghostty_rev: "fake".into(),
                }))
            }
            Call::HostInfo(_) => ok(to_value(&HostInfo {
                host_id: self.host_id,
                name: "fake".into(),
                daemon_version: self.live.lock().unwrap().1.clone(),
                ..Default::default()
            })),
            Call::HostSubscribe(p) => {
                *topics.lock().unwrap() = p.topics;
                ok(to_value(&Empty {}))
            }
            Call::SessionList(_) => {
                let sessions = self.st.lock().unwrap().sessions.values().cloned().collect();
                ok(to_value(&SessionListResult { sessions }))
            }
            Call::SessionCreate(p) => {
                let s = Session { id: SessionId::new(), name: p.name, cwd: p.cwd.unwrap_or_default(), ..Default::default() };
                self.st.lock().unwrap().sessions.insert(s.id, s.clone());
                self.emit(EventData::SessionChanged(ev::SessionChanged { id: s.id, session: Some(s.clone()) }));
                ok(to_value(&s))
            }
            Call::SessionKill(p) => {
                self.st.lock().unwrap().sessions.remove(&p.session);
                ok(to_value(&Empty {}))
            }
            Call::PaneSpawn(p) => {
                if let Ok(j) = serde_json::to_value(&p) {
                    self.svc.lock().unwrap().calls.push(("pane.spawn".into(), j));
                }
                if !self.st.lock().unwrap().sessions.contains_key(&p.session) {
                    return err(ErrorCode::NotFound, "no such session");
                }
                let pane = self.spawn_pane_in(p.session, p.kind, p.argv.unwrap_or_default(), p.size, p.cwd.clone());
                let ch = alloc.allocate().unwrap();
                self.start_pump(ch, pane.id, 0, chans, out);
                self.emit(EventData::PaneSpawned(ev::PaneSpawned { pane: pane.clone() }));
                ok(to_value(&PaneSpawnResult { pane, channel: ch }))
            }
            Call::PaneAttach(p) => {
                let start = {
                    let st = self.st.lock().unwrap();
                    let Some(pane) = st.panes.get(&p.pane) else { return err(ErrorCode::NotFound, "no such pane") };
                    let end = pane.end_seq();
                    match p.resume_seq {
                        Some(s) if s >= pane.base && s <= end => AttachStart::Resumed { seq: s },
                        _ => {
                            // Fake snapshot: clear screen + the buffered tail.
                            let tail = &pane.hist[pane.hist.len().saturating_sub(self.opts.snapshot_tail)..];
                            let mut bytes = b"\x1b[H\x1b[2J".to_vec();
                            bytes.extend_from_slice(tail);
                            AttachStart::Snapshot(self.chunked(Snapshot { seq: end, size: pane.info.size, bytes, ..Default::default() }, trailer))
                        }
                    }
                };
                let from = match &start {
                    AttachStart::Resumed { seq } => *seq,
                    AttachStart::Snapshot(s) => s.seq,
                };
                let ch = alloc.allocate().unwrap();
                self.start_pump(ch, p.pane, from, chans, out);
                ok(to_value(&PaneAttachResult { channel: ch, start }))
            }
            Call::PaneDetach(p) => {
                chans.retain(|_, (pane, _, pump)| {
                    if *pane == p.pane {
                        pump.abort();
                        false
                    } else {
                        true
                    }
                });
                ok(to_value(&Empty {}))
            }
            Call::PaneResize(p) => {
                if let Some(x) = self.st.lock().unwrap().panes.get_mut(&p.pane) {
                    x.info.size = Size { cols: p.cols, rows: p.rows };
                }
                ok(to_value(&Empty {}))
            }
            Call::PaneSnapshot(p) => {
                let st = self.st.lock().unwrap();
                let Some(pane) = st.panes.get(&p.pane) else { return err(ErrorCode::NotFound, "no such pane") };
                let snap = Snapshot { seq: pane.end_seq(), size: pane.info.size, bytes: pane.hist.clone(), ..Default::default() };
                drop(st);
                ok(to_value(&self.chunked(snap, trailer)))
            }
            Call::PaneKill(p) => {
                let exists = self.st.lock().unwrap().panes.contains_key(&p.pane);
                if !exists {
                    return err(ErrorCode::NotFound, "no such pane");
                }
                self.exit_pane(p.pane, ExitStatus { code: None, signal: Some(p.signal.unwrap_or(1)) });
                ok(to_value(&Empty {}))
            }
            Call::PaneWrite(p) => {
                let st = self.st.lock().unwrap();
                let Some(pane) = st.panes.get(&p.pane) else { return err(ErrorCode::NotFound, "no such pane") };
                let _ = pane.input.send(Bytes::from(p.bytes));
                ok(to_value(&Empty {}))
            }
            Call::SessionForget(p) => {
                let mut st = self.st.lock().unwrap();
                if st.sessions.remove(&p.session).is_none() {
                    return err(ErrorCode::NotFound, "no such session");
                }
                ok(to_value(&Empty {}))
            }
            Call::Unknown { method, .. } => err(ErrorCode::UnknownMethod, &method),
            other => err(ErrorCode::UnknownMethod, other.method()),
        }
    }

    /// Wave-7 services; None = not a service method (or hello not done: `handle` answers).
    fn service(&self, req: &Request, alloc: &mut ChannelAllocator, fetch: &mut HashMap<ChannelId, String>) -> Option<Response> {
        use mmux_proto::methods::*;
        use mmux_proto::model::{ResourceKind, Worktree};
        let call = req.call().ok()?;
        let method = call.method().to_string();
        let services = [
            "git.diff", "git.stage", "git.unstage", "git.discard", "repo.add", "repo.list", "worktree.list", "worktree.create", "nvim.open",
            "plugin.view", "plugin.command", "resource.open", "resource.close", "layout.get", "layout.put",
        ];
        if !services.contains(&method.as_str()) {
            return None;
        }
        let pj: serde_json::Value = call.params_value().ok().and_then(|v| mmux_proto::value::from_value(&v).ok()).unwrap_or(serde_json::Value::Null);
        self.svc.lock().unwrap().calls.push((method.clone(), pj.clone()));
        let ok = |v: Result<mmux_proto::Value, mmux_proto::ProtoError>| match v {
            Ok(v) => Response::ok_raw(req.id, v),
            Err(e) => Response::err(req.id, e.to_rpc()),
        };
        let err = |code, msg: &str| Response::err(req.id, RpcError::new(code, msg));
        let changed = |wt: mmux_proto::ids::WorktreeId| {
            self.emit(EventData::GitChanged(ev::GitChanged { worktree: wt, summary: Default::default() }));
        };
        Some(match call {
            Call::GitDiff(p) => {
                let d = self.svc.lock().unwrap().diffs.get(&p.worktree).cloned();
                match d {
                    Some((u, s)) => ok(to_value(if p.scope == mmux_proto::model::DiffScope::Staged { &s } else { &u })),
                    None => err(ErrorCode::NotFound, "no such worktree"),
                }
            }
            Call::GitStage(p) | Call::GitUnstage(p) => {
                let stage = method == "git.stage";
                {
                    let mut g = self.svc.lock().unwrap();
                    let Some((u, s)) = g.diffs.get_mut(&p.worktree) else { return Some(err(ErrorCode::NotFound, "no such worktree")) };
                    let (from, to) = if stage { (u, s) } else { (s, u) };
                    move_changes(from, to, &p.paths, &p.hunks.iter().map(|h| h.0.clone()).collect::<Vec<_>>());
                }
                changed(p.worktree);
                ok(to_value(&Empty {}))
            }
            Call::GitDiscard(p) => {
                {
                    let mut g = self.svc.lock().unwrap();
                    let Some((u, _)) = g.diffs.get_mut(&p.worktree) else { return Some(err(ErrorCode::NotFound, "no such worktree")) };
                    move_changes(u, &mut GitDiffResult::default(), &p.paths, &p.hunks.iter().map(|h| h.0.clone()).collect::<Vec<_>>());
                }
                changed(p.worktree);
                ok(to_value(&Empty {}))
            }
            Call::RepoAdd(p) => {
                let mut g = self.svc.lock().unwrap();
                let wt = g.worktrees.iter().find(|w| p.path == w.path || p.path.starts_with(&format!("{}/", w.path))).cloned();
                let repo = match wt.and_then(|w| g.repos.iter().find(|r| r.id == w.repo_id).cloned()) {
                    Some(r) => r,
                    // R3 N18: like git, a home directory (or `~`) outside any known worktree is no repo
                    None if is_home(&p.path) => return Some(err(ErrorCode::NotFound, &format!("not a git repository: {}", p.path))),
                    None => {
                        let r = mmux_proto::model::Repo { id: mmux_proto::ids::RepoId::new(), path: p.path.clone(), name: p.path.rsplit('/').next().unwrap_or("").into(), remotes: vec![] };
                        g.repos.push(r.clone());
                        g.worktrees.push(Worktree { id: mmux_proto::ids::WorktreeId::new(), repo_id: r.id, path: p.path.clone(), branch: Some("main".into()), is_main: true, ..Default::default() });
                        r
                    }
                };
                ok(to_value(&repo))
            }
            Call::RepoList(_) => ok(to_value(&RepoListResult { repos: self.svc.lock().unwrap().repos.clone() })),
            Call::WorktreeList(p) => {
                let worktrees = self.svc.lock().unwrap().worktrees.iter().filter(|w| w.repo_id == p.repo).cloned().collect();
                ok(to_value(&WorktreeListResult { worktrees }))
            }
            Call::WorktreeCreate(p) => {
                let (repo_path, path) = {
                    let g = self.svc.lock().unwrap();
                    let Some(r) = g.repos.iter().find(|r| r.id == p.repo) else { return Some(err(ErrorCode::NotFound, "no such repo")) };
                    // sibling of the main worktree: `~/src/mmux` → `~/src/mmux.worktrees/<branch>` (no `..`)
                    let parent = r.path.trim_end_matches('/').rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_else(|| ".".into());
                    let path = p.path.clone().unwrap_or_else(|| format!("{parent}/{}.worktrees/{}", r.name, p.branch));
                    (r.path.clone(), path)
                };
                let _ = repo_path;
                let wt = Worktree { id: mmux_proto::ids::WorktreeId::new(), repo_id: p.repo, path, branch: Some(p.branch.clone()), ..Default::default() };
                self.svc.lock().unwrap().worktrees.push(wt.clone());
                let session = p.create_session.then(|| {
                    let s = Session { id: SessionId::new(), name: p.branch.clone(), worktree_id: Some(wt.id), cwd: wt.path.clone(), ..Default::default() };
                    self.st.lock().unwrap().sessions.insert(s.id, s.clone());
                    s
                });
                ok(to_value(&WorktreeCreateResult { worktree: wt, session }))
            }
            Call::NvimOpen(p) => {
                let existing = self.svc.lock().unwrap().nvim.get(&p.worktree).copied().filter(|id| self.st.lock().unwrap().panes.contains_key(id));
                let (pane, spawned) = match existing {
                    Some(id) => (id, false),
                    None => {
                        let sid = {
                            let mut st = self.st.lock().unwrap();
                            match st.sessions.values().find(|s| s.worktree_id == Some(p.worktree)).or(st.sessions.values().next()).map(|s| s.id) {
                                Some(id) => id,
                                None => {
                                    let s = Session { id: SessionId::new(), name: "nvim".into(), ..Default::default() };
                                    st.sessions.insert(s.id, s.clone());
                                    s.id
                                }
                            }
                        };
                        let pn = self.spawn_pane(sid, PaneKind::Nvim, vec![], Size { cols: 80, rows: 24 });
                        self.svc.lock().unwrap().nvim.insert(p.worktree, pn.id);
                        (pn.id, true)
                    }
                };
                self.pane_output(pane, format!("\r\n\"{}\" line {}\r\n", p.path, p.line.unwrap_or(1)).as_bytes());
                self.emit(EventData::PaneFocusRequest(ev::PaneOnly { pane }));
                ok(to_value(&NvimOpenResult { pane, spawned }))
            }
            Call::PluginView(p) => {
                let v = self.svc.lock().unwrap().plugin_views.get(&p.view).cloned();
                match v {
                    Some((kind, content)) => {
                        let content = mmux_proto::value::to_value(&content).unwrap_or(mmux_proto::Value::Nil);
                        ok(to_value(&mmux_proto::model::PluginViewContent { plugin: p.plugin, view: p.view, kind, content }))
                    }
                    None => err(ErrorCode::NotFound, "no such view"),
                }
            }
            Call::PluginCommand(_) => ok(to_value(&PluginCommandResult { result: mmux_proto::Value::from("ok") })),
            Call::ResourceOpen(p) => {
                let path = p.uri.clone();
                match p.kind {
                    ResourceKind::Page => {
                        if !self.svc.lock().unwrap().files.contains_key(&path) {
                            return Some(err(ErrorCode::NotFound, &path));
                        }
                        let ch = alloc.allocate().unwrap();
                        let dir = path.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
                        fetch.insert(ch, dir);
                        ok(to_value(&ResourceOpenResult { id: mmux_proto::ids::ResourceId::new(), content: ResourceContent::Stream { channel: ch, kind: StreamKind::Fetch } }))
                    }
                    ResourceKind::File | ResourceKind::Log | ResourceKind::Pr => match self.svc.lock().unwrap().files.get(&path).cloned() {
                        Some((mime, bytes)) => ok(to_value(&ResourceOpenResult { id: mmux_proto::ids::ResourceId::new(), content: ResourceContent::Inline { mime, bytes } })),
                        None => err(ErrorCode::NotFound, &path),
                    },
                    _ => err(ErrorCode::InvalidParams, "fake: page|file|log only"),
                }
            }
            Call::ResourceClose(_) => ok(to_value(&Empty {})),
            Call::LayoutGet(p) => {
                let blob = self.st.lock().unwrap().sessions.get(&p.session).and_then(|s| s.layout_blob.clone());
                ok(to_value(&LayoutGetResult { blob }))
            }
            Call::LayoutPut(p) => {
                let s = {
                    let mut st = self.st.lock().unwrap();
                    let Some(s) = st.sessions.get_mut(&p.session) else { return Some(err(ErrorCode::NotFound, "no such session")) };
                    s.layout_blob = Some(p.blob);
                    s.clone()
                };
                self.emit(EventData::SessionChanged(ev::SessionChanged { id: s.id, session: Some(s) }));
                ok(to_value(&Empty {}))
            }
            _ => return None,
        })
    }

    /// Test helper: create a session directly (as another client would).
    pub fn add_session(&self, name: &str) -> SessionId {
        let s = Session { id: SessionId::new(), name: name.into(), ..Default::default() };
        self.st.lock().unwrap().sessions.insert(s.id, s.clone());
        s.id
    }

    /// Test helper: spawn a pane in `session` (as another client would).
    pub fn add_pane(&self, session: SessionId) -> PaneId {
        self.spawn_pane(session, PaneKind::Shell, vec![], Size { cols: 80, rows: 24 }).id
    }

    /// Test helper: the session's layout blob.
    pub fn layout_blob(&self, session: SessionId) -> Option<Vec<u8>> {
        self.st.lock().unwrap().sessions.get(&session).and_then(|s| s.layout_blob.clone())
    }

    /// Test helper: another client's `layout.put` (emits `session.changed`).
    pub fn put_layout(&self, session: SessionId, blob: Vec<u8>) {
        let s = {
            let mut st = self.st.lock().unwrap();
            let Some(s) = st.sessions.get_mut(&session) else { return };
            s.layout_blob = Some(blob);
            s.clone()
        };
        self.emit(EventData::SessionChanged(ev::SessionChanged { id: s.id, session: Some(s) }));
    }

    fn start_pump(
        &self,
        ch: ChannelId,
        pane: PaneId,
        from: u64,
        chans: &mut HashMap<ChannelId, (PaneId, watch::Sender<u64>, tokio::task::JoinHandle<()>)>,
        out: &mpsc::UnboundedSender<Frame>,
    ) {
        let (credit_tx, mut credit_rx) = watch::channel(0u64);
        let mut end_rx = match self.st.lock().unwrap().panes.get(&pane) {
            Some(p) => p.end.subscribe(),
            None => return,
        };
        let st = self.st.clone();
        let out = out.clone();
        let pump = tokio::spawn(async move {
            let mut sent = from;
            let mut used = 0u64;
            loop {
                let (end, exited) = *end_rx.borrow_and_update();
                let granted = *credit_rx.borrow_and_update();
                let allowed = granted.saturating_sub(used);
                if sent < end && allowed > 0 {
                    let chunk = {
                        let g = st.lock().unwrap();
                        let Some(p) = g.panes.get(&pane) else { return };
                        if sent < p.base {
                            sent = p.base; // fell out of the buffer (fake: skip)
                        }
                        let off = (sent - p.base) as usize;
                        let n = (p.hist.len() - off).min(allowed as usize).min(16 * 1024);
                        p.hist[off..off + n].to_vec()
                    };
                    if out.send(Frame::data(ch, sent, &chunk)).is_err() {
                        return;
                    }
                    sent += chunk.len() as u64;
                    used += chunk.len() as u64;
                    continue;
                }
                if exited && sent >= end {
                    let _ = out.send(Frame::close(ch, &CloseReason { code: None, message: "pane exited".into() }).unwrap());
                    return;
                }
                tokio::select! {
                    r = end_rx.changed() => if r.is_err() { return },
                    r = credit_rx.changed() => if r.is_err() { return },
                }
            }
        });
        chans.insert(ch, (pane, credit_tx, pump));
    }

    fn spawn_pane(&self, session: SessionId, kind: PaneKind, argv: Vec<String>, size: Size) -> Pane {
        self.spawn_pane_in(session, kind, argv, size, None)
    }

    /// R2 N13: a spawned pane has a cwd (asked for, else its session's, else `~`) like a real shell.
    fn spawn_pane_in(&self, session: SessionId, kind: PaneKind, argv: Vec<String>, size: Size, cwd: Option<String>) -> Pane {
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Bytes>();
        let cwd = cwd.filter(|c| !c.is_empty()).or_else(|| self.st.lock().unwrap().sessions.get(&session).map(|s| s.cwd.clone()).filter(|c| !c.is_empty())).unwrap_or_else(|| "~".into());
        let info = Pane { id: PaneId::new(), session_id: session, kind, argv: argv.clone(), size, state: PaneState::Running, cwd, ..Default::default() };
        let pane = FakePane { info: info.clone(), hist: Vec::new(), base: 0, end: watch::channel((0, false)).0, input: in_tx };
        {
            let mut st = self.st.lock().unwrap();
            st.panes.insert(info.id, pane);
            if let Some(s) = st.sessions.get_mut(&session) {
                s.panes.push(info.id);
            }
        }
        let me = self.clone();
        let id = info.id;
        if argv.is_empty() {
            tokio::spawn(async move { me.fake_shell(id, in_rx).await });
        } else {
            tokio::spawn(async move { me.run_process(id, argv, in_rx).await });
        }
        info
    }

    fn exit_pane(&self, pane: PaneId, status: ExitStatus) {
        {
            let mut st = self.st.lock().unwrap();
            let Some(p) = st.panes.get_mut(&pane) else { return };
            if p.end.borrow().1 {
                return;
            }
            p.info.state = PaneState::Exited;
            p.info.exit_status = Some(status);
            let end = p.end_seq();
            p.end.send_replace((end, true));
        }
        self.emit(EventData::PaneExited(ev::PaneExited { pane, status }));
    }

    async fn fake_shell(self, pane: PaneId, mut input: mpsc::UnboundedReceiver<Bytes>) {
        self.pane_output(pane, b"$ ");
        let mut line = Vec::new();
        while let Some(b) = input.recv().await {
            for &c in b.iter() {
                if self.st.lock().unwrap().panes.get(&pane).is_none_or(|p| p.end.borrow().1) {
                    return;
                }
                match c {
                    b'\r' | b'\n' => {
                        self.pane_output(pane, b"\r\n");
                        let cmd = String::from_utf8_lossy(&line).into_owned();
                        line.clear();
                        let cmd = cmd.trim();
                        if cmd == "exit" {
                            self.exit_pane(pane, ExitStatus { code: Some(0), signal: None });
                            return;
                        } else if let Some(rest) = cmd.strip_prefix("echo ") {
                            self.pane_output(pane, format!("{rest}\r\n").as_bytes());
                        } else if let Some(n) = cmd.strip_prefix("seq ").and_then(|n| n.trim().parse::<u32>().ok()) {
                            for i in 1..=n {
                                self.pane_output(pane, format!("{i}\r\n").as_bytes());
                            }
                        } else if !cmd.is_empty() {
                            self.pane_output(pane, format!("fake-sh: {cmd}: not found\r\n").as_bytes());
                        }
                        self.pane_output(pane, b"$ ");
                    }
                    0x7f => {
                        line.pop();
                        self.pane_output(pane, b"\x08 \x08");
                    }
                    c => {
                        line.push(c);
                        self.pane_output(pane, &[c]);
                    }
                }
            }
        }
    }

    async fn run_process(self, pane: PaneId, argv: Vec<String>, mut input: mpsc::UnboundedReceiver<Bytes>) {
        let mut c = tokio::process::Command::new(&argv[0]);
        c.args(&argv[1..]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.pane_output(pane, format!("spawn {}: {e}\r\n", argv[0]).as_bytes());
                self.exit_pane(pane, ExitStatus { code: Some(127), signal: None });
                return;
            }
        };
        let mut stdin = child.stdin.take().unwrap();
        tokio::spawn(async move {
            while let Some(b) = input.recv().await {
                if stdin.write_all(&b).await.is_err() {
                    return;
                }
            }
        });
        let pump = |mut r: Box<dyn AsyncRead + Unpin + Send>, me: FakeDaemon| {
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                while let Ok(n) = r.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    me.pane_output(pane, &buf[..n]);
                }
            })
        };
        let a = pump(Box::new(child.stdout.take().unwrap()), self.clone());
        let b = pump(Box::new(child.stderr.take().unwrap()), self.clone());
        let st = child.wait().await;
        let _ = a.await;
        let _ = b.await;
        let code = st.ok().map(|s| crate::connector::process::exit_code(&s));
        self.exit_pane(pane, ExitStatus { code, signal: None });
    }
}

fn push_output(st: &Arc<Mutex<State>>, cap: usize, pane: PaneId, b: &[u8]) {
    let mut g = st.lock().unwrap();
    let Some(p) = g.panes.get_mut(&pane) else { return };
    p.hist.extend_from_slice(b);
    if p.hist.len() > cap {
        let cut = p.hist.len() - cap;
        p.hist.drain(..cut);
        p.base += cut as u64;
    }
    let end = p.end_seq();
    let exited = p.end.borrow().1;
    p.end.send_replace((end, exited));
}

/// Connector whose streams go to a [`FakeDaemon`] over in-memory pipes.
pub struct FakeConnector {
    pub daemon: FakeDaemon,
    /// Failures returned by the next `open_stream` calls, in order.
    pub fail_next: Mutex<VecDeque<Failure>>,
    pub prepares: AtomicU32,
    pub streams: AtomicU32,
    pub rules: Vec<ReauthRule>,
    /// Shared-prepare key (None = no prepare).
    pub prepare_key: Option<String>,
    /// Pretend to be remote (bootstrap path).
    pub remote: bool,
    /// `restart_daemon` calls (re-bootstrap after incompatible).
    pub restarts: AtomicU32,
    /// What a restart turns the daemon into: (proto, version); None = no change.
    pub restart_to: Mutex<Option<(u32, String)>>,
    /// `session_ttl` of the fake prepare.
    pub ttl: Option<std::time::Duration>,
    /// exec runs locally with HOME set to this (bootstrap tests).
    pub home: Option<std::path::PathBuf>,
}

impl FakeConnector {
    pub fn new(daemon: FakeDaemon) -> Self {
        Self {
            daemon,
            fail_next: Mutex::default(),
            prepares: AtomicU32::new(0),
            streams: AtomicU32::new(0),
            rules: classify::parse_rules(&["exit:255 && stderr~=(?i)token expired"]).unwrap(),
            prepare_key: None,
            remote: false,
            restarts: AtomicU32::new(0),
            restart_to: Mutex::new(None),
            ttl: None,
            home: None,
        }
    }

    pub fn fail_with(&self, f: Failure) { self.fail_next.lock().unwrap().push_back(f); }
}

#[async_trait]
impl Connector for FakeConnector {
    fn kind(&self) -> &'static str { "fake" }

    async fn prepare(&self, ui: &Ui, need: Need) -> Result<(), Failure> {
        match &self.prepare_key {
            None => Ok(()),
            Some(k) => crate::connector::prepare::PrepareCache::global()
                .run(k, self.ttl, need, || async {
                    self.prepares.fetch_add(1, Ordering::SeqCst);
                    ui.step("fake prepare", crate::connector::StepState::Ok);
                    Ok(())
                })
                .await
                .map(|_| ()),
        }
    }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        let mut c = crate::connector::process::sh(&crate::connector::template::remote_join(argv));
        if let Some(h) = &self.home {
            c.env("HOME", h);
        }
        crate::connector::process::run(c, stdin, "exec").await
    }

    async fn open_stream(&self, _ui: &Ui) -> Result<Stream, Failure> {
        if let Some(f) = self.fail_next.lock().unwrap().pop_front() {
            return Err(f);
        }
        self.streams.fetch_add(1, Ordering::SeqCst);
        let (a, b) = tokio::io::duplex(64 * 1024);
        self.daemon.serve(b);
        Ok(Stream::new(Box::new(a), "fake"))
    }

    fn classify(&self, f: &Failure) -> Class { classify::classify_command(&self.rules, f) }

    fn remote(&self) -> bool { self.remote }

    fn session_ttl(&self) -> Option<std::time::Duration> { self.ttl }

    async fn restart_daemon(&self) -> Result<Output, Failure> {
        self.restarts.fetch_add(1, Ordering::SeqCst);
        if let Some((p, v)) = self.restart_to.lock().unwrap().clone() {
            self.daemon.set_daemon(p, &v);
        }
        Ok(Output { status: 0, stdout: Bytes::new(), stderr: String::new() })
    }
}

/// Topic name helper for tests.
pub fn topic<T: Topic>() -> String { T::NAME.to_owned() }

/// Move whole files (`paths`) and single hunks between two diffs (stage / unstage / discard).
fn move_changes(from: &mut mmux_proto::methods::GitDiffResult, to: &mut mmux_proto::methods::GitDiffResult, paths: &[String], hunks: &[String]) {
    for f in from.files.iter_mut() {
        let whole = paths.contains(&f.path);
        let (mv, keep): (Vec<_>, Vec<_>) = f.hunks.drain(..).partition(|h| whole || hunks.contains(&h.id.0));
        f.hunks = keep;
        if mv.is_empty() && !(whole && f.binary) {
            continue;
        }
        match to.files.iter_mut().find(|t| t.path == f.path) {
            Some(t) => t.hunks.extend(mv),
            None => {
                let mut nf = f.clone();
                nf.hunks = mv;
                to.files.push(nf);
            }
        }
    }
    from.files.retain(|f| !f.hunks.is_empty() || (f.binary && !paths.contains(&f.path)));
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// mmuxd's paste name rule (CONTRACTS §10.2), enough for the fake:
/// `[A-Za-z0-9._-]` only, ≤ 64 B, `paste` when empty, `.png` etc. from the mime.
fn fake_safe_name(name: &str, mime: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    let kept = kept.trim_start_matches(['.', '-']).trim_end_matches('.');
    let ext = match mime.split(';').next().unwrap_or("").trim() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "application/pdf" => Some("pdf"),
        "text/plain" => Some("txt"),
        _ => None,
    };
    let stem = match ext {
        Some(_) => kept.rsplit_once('.').map_or(kept, |(s, _)| s),
        None => kept,
    };
    let stem = if stem.is_empty() { "paste" } else { stem };
    let stem = &stem[..stem.len().min(56)];
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_owned(),
    }
}

/// `~`, `/Users/<u>`, `/home/<u>`, `/root` (with or without a trailing slash).
fn is_home(p: &str) -> bool {
    let p = p.trim_end_matches('/');
    if p == "~" || p == "/root" || p.is_empty() {
        return true;
    }
    ["/Users/", "/home/"].iter().any(|pre| p.strip_prefix(pre).is_some_and(|rest| !rest.is_empty() && !rest.contains('/')))
}
