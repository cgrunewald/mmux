//! Neovim broker (§9, tasks N1/N2). nvim panes run
//! `nvim --listen <runtime>/mmux/nvim-<pane>.sock`; once the socket appears
//! the broker connects with a small msgpack-rpc client (nvim-rs is LGPL, so
//! not used), emits `nvim.attached`, and keeps `:mksession` current in
//! `<state>/nvim/<pane>.vim` on idle and at shutdown (§15 program restore).
//!
//! msgpack-rpc: request `[0, id, method, params]`, response
//! `[1, id, error, result]`, notification `[2, method, params]`.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use bytes::{Buf, BytesMut};
use mmux_proto::{ids::PaneId, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{unix::OwnedWriteHalf, UnixStream},
    sync::oneshot,
};

type Reply = Result<Value, String>;

/// Sink for nvim → broker notifications `(method, params)`.
pub type NotifyFn = Box<dyn Fn(&str, &[Value]) + Send + Sync>;

pub struct NvimClient {
    w: tokio::sync::Mutex<OwnedWriteHalf>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    next: AtomicU64,
    closed: Arc<AtomicBool>,
    on_notify: Mutex<Option<NotifyFn>>,
}

fn incomplete(e: &rmpv::decode::Error) -> bool {
    match e {
        rmpv::decode::Error::InvalidMarkerRead(e) | rmpv::decode::Error::InvalidDataRead(e) => e.kind() == io::ErrorKind::UnexpectedEof,
        _ => false,
    }
}

fn err_text(v: &Value) -> String {
    match v {
        Value::Array(a) if a.len() == 2 => a[1].as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        other => other.as_str().map(str::to_owned).unwrap_or_else(|| other.to_string()),
    }
}

impl NvimClient {
    pub async fn connect(path: &Path) -> io::Result<Arc<Self>> {
        let s = UnixStream::connect(path).await?;
        let (mut r, w) = s.into_split();
        let c = Arc::new(Self { w: tokio::sync::Mutex::new(w), pending: Mutex::new(HashMap::new()), next: AtomicU64::new(1), closed: Arc::new(AtomicBool::new(false)), on_notify: Mutex::new(None) });
        let weak = Arc::downgrade(&c);
        let closed = c.closed.clone();
        tokio::spawn(async move {
            let mut buf = BytesMut::with_capacity(64 * 1024);
            'outer: loop {
                match r.read_buf(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                loop {
                    let mut cur = &buf[..];
                    match rmpv::decode::read_value(&mut cur) {
                        Ok(v) => {
                            let used = buf.len() - cur.len();
                            buf.advance(used);
                            let Some(c) = weak.upgrade() else { break 'outer };
                            c.on_message(v).await;
                        }
                        Err(e) if incomplete(&e) => break,
                        Err(e) => {
                            tracing::warn!(err = %e, "nvim rpc decode");
                            break 'outer;
                        }
                    }
                }
            }
            closed.store(true, Ordering::Relaxed);
            if let Some(c) = weak.upgrade() {
                c.pending.lock().unwrap().clear();
            }
        });
        Ok(c)
    }

    pub fn is_closed(&self) -> bool { self.closed.load(Ordering::Relaxed) }

    /// Route nvim notifications (`[2, method, params]`) to `f`.
    pub fn set_notify(&self, f: NotifyFn) { *self.on_notify.lock().unwrap() = Some(f); }

    /// `nvim_set_client_info("mmux", {}, "remote", {}, {})`: names this
    /// channel so the mmux.nvim plugin (plugins/nvim) finds it and starts
    /// sending `mmux_buffer` / `mmux_cursor` / `mmux_diagnostics`.
    pub async fn set_client_info(&self) -> Result<(), String> {
        let empty = || Value::Map(vec![]);
        self.call("nvim_set_client_info", vec![CLIENT_NAME.into(), empty(), "remote".into(), empty(), empty()]).await.map(|_| ())
    }

    async fn on_message(&self, v: Value) {
        let Value::Array(a) = v else { return };
        match a.first().and_then(Value::as_u64) {
            Some(1) if a.len() == 4 => {
                let id = a[1].as_u64().unwrap_or(0);
                if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                    let r = if a[2].is_nil() { Ok(a[3].clone()) } else { Err(err_text(&a[2])) };
                    let _ = tx.send(r);
                }
            }
            Some(0) if a.len() == 4 => {
                // nvim → us requests are not served; answer so nvim doesn't wait.
                let resp = Value::Array(vec![1.into(), a[1].clone(), Value::from("mmuxd: not supported"), Value::Nil]);
                let _ = self.write(&resp).await;
            }
            Some(2) if a.len() == 3 => {
                let (Some(method), Value::Array(params)) = (a[1].as_str(), &a[2]) else { return };
                if let Some(f) = self.on_notify.lock().unwrap().as_ref() {
                    f(method, params);
                }
            }
            _ => {}
        }
    }

    async fn write(&self, v: &Value) -> io::Result<()> {
        let mut b = Vec::new();
        rmpv::encode::write_value(&mut b, v).map_err(io::Error::other)?;
        self.w.lock().await.write_all(&b).await
    }

    pub async fn call(&self, method: &str, args: Vec<Value>) -> Reply {
        if self.is_closed() {
            return Err("nvim connection closed".into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let req = Value::Array(vec![0.into(), id.into(), method.into(), Value::Array(args)]);
        self.write(&req).await.map_err(|e| e.to_string())?;
        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("nvim connection closed".into()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("nvim {method} timed out"))
            }
        }
    }

    pub async fn command(&self, cmd: &str) -> Result<(), String> { self.call("nvim_command", vec![cmd.into()]).await.map(|_| ()) }

    /// `nvim_exec2(src, {output = true})` → captured output.
    pub async fn exec(&self, src: &str) -> Result<String, String> {
        let opts = Value::Map(vec![("output".into(), true.into())]);
        let r = self.call("nvim_exec2", vec![src.into(), opts]).await?;
        Ok(match r {
            Value::Map(m) => m.iter().find(|(k, _)| k.as_str() == Some("output")).and_then(|(_, v)| v.as_str()).unwrap_or("").to_owned(),
            _ => String::new(),
        })
    }

    pub async fn fnameescape(&self, path: &str) -> Result<String, String> {
        let v = self.call("nvim_call_function", vec!["fnameescape".into(), Value::Array(vec![path.into()])]).await?;
        Ok(v.as_str().unwrap_or(path).to_owned())
    }

    /// `:drop <path>` then move the cursor.
    pub async fn open(&self, path: &str, line: Option<u32>, col: Option<u32>) -> Result<(), String> {
        let p = self.fnameescape(path).await?;
        self.command(&format!("drop {p}")).await?;
        if let Some(l) = line {
            self.command(&format!("call cursor({}, {})", l.max(1), col.unwrap_or(1).max(1))).await?;
        }
        Ok(())
    }

    pub async fn mksession(&self, file: &Path) -> Result<(), String> {
        let p = self.fnameescape(&file.to_string_lossy()).await?;
        self.command(&format!("mksession! {p}")).await
    }
}

/// Client name the plugin looks for (`M.config.client_name`).
pub const CLIENT_NAME: &str = "mmux";

/// Map a mmux.nvim plugin notification to a host event for `pane`.
/// Unknown methods and malformed payloads → `None`.
pub fn plugin_event(pane: PaneId, method: &str, params: &[Value]) -> Option<mmux_proto::events::EventData> {
    use mmux_proto::events::{EventData, NvimBuffer, NvimCursor, NvimDiagnostics};
    let Some(Value::Map(m)) = params.first() else { return None };
    let mut m = m.clone();
    m.retain(|(k, _)| k.as_str() != Some("pane"));
    m.push(("pane".into(), mmux_proto::value::to_value(&pane).ok()?));
    let v = Value::Map(m);
    let r = match method {
        "mmux_buffer" => mmux_proto::value::from_value::<NvimBuffer>(&v).map(EventData::NvimBuffer),
        "mmux_cursor" => mmux_proto::value::from_value::<NvimCursor>(&v).map(EventData::NvimCursor),
        "mmux_diagnostics" => mmux_proto::value::from_value::<NvimDiagnostics>(&v).map(EventData::NvimDiagnostics),
        _ => return None,
    };
    match r {
        Ok(e) => Some(e),
        Err(e) => {
            tracing::debug!(%pane, %method, err = %e, "nvim notification: bad payload");
            None
        }
    }
}

/// A brokered nvim pane.
pub struct NvimPane {
    pub pane: PaneId,
    pub socket: PathBuf,
    pub session_file: PathBuf,
    pub client: Mutex<Option<Arc<NvimClient>>>,
    pub attached: tokio::sync::Notify,
}

impl NvimPane {
    pub fn client(&self) -> Option<Arc<NvimClient>> { self.client.lock().unwrap().clone().filter(|c| !c.is_closed()) }

    /// Wait (≤ `t`) for the broker to connect.
    pub async fn wait_client(&self, t: Duration) -> Option<Arc<NvimClient>> {
        let deadline = tokio::time::Instant::now() + t;
        loop {
            if let Some(c) = self.client() {
                return Some(c);
            }
            let n = self.attached.notified();
            if tokio::time::timeout_at(deadline, n).await.is_err() {
                return self.client();
            }
        }
    }
}

/// Socket path for an nvim pane.
pub fn socket_for(runtime_dir: &Path, pane: PaneId) -> PathBuf { runtime_dir.join(format!("nvim-{pane}.sock")) }

/// Session file for an nvim pane.
pub fn session_file_for(state_dir: &Path, pane: PaneId) -> PathBuf { state_dir.join("nvim").join(format!("{pane}.vim")) }

/// argv for an nvim pane: `nvim --listen <sock> [user args…]`.
pub fn nvim_argv(user: Option<&[String]>, socket: &Path) -> Vec<String> {
    let mut v = vec!["nvim".to_owned()];
    let rest: &[String] = match user {
        Some(u) if !u.is_empty() => {
            v[0] = u[0].clone();
            &u[1..]
        }
        _ => &[],
    };
    v.push("--listen".into());
    v.push(socket.to_string_lossy().into_owned());
    v.extend(rest.iter().cloned());
    v
}
