//! Fleet blobs (docs/apps.md §16): content-addressed bytes, the fleet abstracted away. Needs the
//! `blobs` grant on the role.
//!
//! ```text
//!  put:  blob.put{type, name} → {path}: write the bytes to that one-shot socket, shut down the
//!        write half, read one JSON line back: {ok: BlobInfo} | {error}
//!  get:  blob.get{id, offset?, len?, from?} → {path, size, type}: the daemon fetched it from a
//!        holder (hash verified, cached here) if this machine had none; read the socket to EOF
//!  stat / pin / unpin / list / where: plain calls
//!  url:  mmux-app://<app>/_blob/<id> (a panel of this app shows it: <img src=…>)
//! ```

use std::{
    io::{BufRead, BufReader, Read},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use mmux_plugin_sdk::jsonrpc::JsonRpcError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app::App,
    error::{AppError, ErrorCode},
};

/// How long a get may take (the daemon may fetch up to 2 GB from another machine first).
pub const GET_TIMEOUT: Duration = Duration::from_secs(600);
const CALL: Duration = Duration::from_secs(30);

/// One blob as this app sees it on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BlobInfo {
    /// `sha256-<hex>`.
    pub id: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub type_: String,
    pub name: Option<String>,
    /// Pin labels here (`stat` / `list`).
    pub labels: Vec<String>,
    pub created_ms: u64,
    pub touched_ms: u64,
    /// The machine that wrote it.
    pub origin: String,
    /// A copy fetched from another machine.
    pub cached: bool,
    /// `stat`: whether this machine holds it (else `holder` does).
    pub local: Option<bool>,
    pub holder: Option<String>,
}

/// `put` options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutOpts {
    /// MIME type (`image/png`); default `application/octet-stream`.
    pub type_: Option<String>,
    pub name: Option<String>,
}

impl PutOpts {
    pub fn typed(t: impl Into<String>) -> Self { PutOpts { type_: Some(t.into()), name: None } }
    pub fn name(mut self, n: impl Into<String>) -> Self {
        self.name = Some(n.into());
        self
    }
}

/// `list`: this app's blobs on this machine, its use and quota here.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct BlobList {
    pub blobs: Vec<BlobInfo>,
    pub used: u64,
    pub quota: u64,
    pub ttl_ms: u64,
    pub max_bytes: u64,
}

/// A blob's bytes (or a range of them), read from the daemon's one-shot socket.
pub struct BlobReader {
    pub info: BlobInfo,
    /// Where the range starts and how long it is.
    pub offset: u64,
    pub len: u64,
    sock: UnixStream,
}

impl Read for BlobReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.sock.read(buf) }
}

/// `app.blobs()`.
pub struct Blobs<'a> {
    app: &'a App,
}

fn connect(v: &Value, what: &str) -> Result<UnixStream, AppError> {
    let path = v.get("path").and_then(Value::as_str).ok_or_else(|| AppError::bad_reply(what, v))?;
    let s = UnixStream::connect(path).map_err(|e| AppError::new(ErrorCode::RelayDown, format!("{what} socket {path}: {e}")))?;
    s.set_read_timeout(Some(Duration::from_secs(120))).ok();
    Ok(s)
}

fn info(v: Value, what: &str) -> Result<BlobInfo, AppError> { serde_json::from_value(v.clone()).map_err(|e| AppError::bad_reply(what, format!("{e}: {v}"))) }

impl App {
    /// This app's blobs (docs/apps.md §16).
    pub fn blobs(&self) -> Blobs<'_> { Blobs { app: self } }
}

impl Blobs<'_> {
    /// Store `bytes`; → its id (`sha256-<hex>`), size, type.
    pub fn put(&self, bytes: &[u8], opts: PutOpts) -> Result<BlobInfo, AppError> { self.put_reader(bytes, opts) }

    /// Store the file at `path` (streamed; never read whole).
    pub fn put_path(&self, path: &Path, mut opts: PutOpts) -> Result<BlobInfo, AppError> {
        let f = std::fs::File::open(path).map_err(|e| AppError::new(ErrorCode::InvalidParams, format!("{}: {e}", path.display())))?;
        if opts.name.is_none() {
            opts.name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        self.put_reader(f, opts)
    }

    /// Store everything `r` yields (streamed).
    pub fn put_reader(&self, mut r: impl Read, opts: PutOpts) -> Result<BlobInfo, AppError> {
        let v = self.app.inner.call("blob.put", json!({"type": opts.type_, "name": opts.name}), CALL)?;
        let mut s = connect(&v, "blob.put")?;
        // a refused write (over the quota) shows up as a broken pipe: the daemon's line says why
        let copied = std::io::copy(&mut r, &mut s);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut line = String::new();
        let _ = BufReader::new(&s).read_line(&mut line);
        let reply: Value = serde_json::from_str(line.trim()).map_err(|_| match &copied {
            Err(e) => AppError::new(ErrorCode::Internal, format!("blob.put: {e}")),
            Ok(_) => AppError::new(ErrorCode::Internal, "blob.put: the daemon closed the upload without an answer"),
        })?;
        if let Some(e) = reply.get("error") {
            let e: JsonRpcError = serde_json::from_value(e.clone()).map_err(|x| AppError::bad_reply("blob.put", x))?;
            return Err(AppError::from_rpc(&e));
        }
        if let Err(e) = copied {
            return Err(AppError::new(ErrorCode::Internal, format!("blob.put: {e}")));
        }
        info(reply.get("ok").cloned().unwrap_or(Value::Null), "blob.put")
    }

    /// The whole blob as a reader (fetched to this machine first when another one holds it).
    pub fn get(&self, id: &str) -> Result<BlobReader, AppError> { self.get_range(id, 0, None, None) }

    /// `[offset, offset + len)` (`len: None` = to the end); `from`: a machine known to hold it.
    pub fn get_range(&self, id: &str, offset: u64, len: Option<u64>, from: Option<&str>) -> Result<BlobReader, AppError> {
        let v = self.app.inner.call("blob.get", json!({"id": id, "offset": offset, "len": len, "from": from}), GET_TIMEOUT)?;
        let sock = connect(&v, "blob.get")?;
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        let (offset, len) = (n("offset"), n("len"));
        let info = info(json!({"id": v["id"], "size": v["size"], "type": v["type"], "name": v["name"]}), "blob.get")?;
        Ok(BlobReader { info, offset, len, sock })
    }

    /// The whole blob in memory (small blobs; prefer [`Blobs::get`] for big ones).
    pub fn get_bytes(&self, id: &str) -> Result<Vec<u8>, AppError> {
        let mut r = self.get(id)?;
        let mut out = Vec::with_capacity(r.len as usize);
        r.read_to_end(&mut out).map_err(|e| AppError::new(ErrorCode::Internal, format!("blob.get: {e}")))?;
        if out.len() as u64 != r.len {
            return Err(AppError::new(ErrorCode::Internal, format!("blob.get: {} of {} bytes", out.len(), r.len)));
        }
        Ok(out)
    }

    /// Size, type, labels; `local: false` when only another machine holds it (no fetch).
    pub fn stat(&self, id: &str) -> Result<BlobInfo, AppError> { info(self.app.inner.call("blob.stat", json!({"id": id}), CALL)?, "blob.stat") }

    /// Keep it on this machine (fetched first if needed) until every label is unpinned.
    pub fn pin(&self, id: &str, label: &str) -> Result<BlobInfo, AppError> { info(self.app.inner.call("blob.pin", json!({"id": id, "label": label}), GET_TIMEOUT)?, "blob.pin") }

    /// Drop `label` (`None`: all); unpinned blobs go after the app's ttl.
    pub fn unpin(&self, id: &str, label: Option<&str>) -> Result<BlobInfo, AppError> { info(self.app.inner.call("blob.unpin", json!({"id": id, "label": label}), CALL)?, "blob.unpin") }

    /// This app's blobs on this machine (optionally only those pinned with `label`).
    pub fn list(&self, label: Option<&str>) -> Result<BlobList, AppError> {
        let v = self.app.inner.call("blob.list", json!({"label": label}), CALL)?;
        serde_json::from_value(v).map_err(|e| AppError::bad_reply("blob.list", e))
    }

    /// Which machines hold it: `{id, holders: [{node, size, type, pinned, cached}], unreachable}`.
    pub fn where_(&self, id: &str) -> Result<Value, AppError> { self.app.inner.call("blob.where", json!({"id": id}), CALL) }

    /// The URL a panel of this app loads it from (`<img src>`, `<video src>`: Range works).
    pub fn url(&self, id: &str) -> String { format!("mmux-app://{}/_blob/{id}", self.app.app()) }
}
