//! `fetch` via `/usr/bin/curl` (CONTRACTS decision 8: no HTTP crate). Each request runs curl on its own thread;
//! `Runtime::tick` polls [`Net::poll`] and settles the JS promise with the copy that started it as origin.
//!
//! Request: `fetch(url, {method?, headers?, body?})`; only `http://` / `https://` URLs; `Host` and
//! `Content-Length` headers are refused (d.ts: client-managed framing). Response: `{status, ok, url, text(),
//! json()}`; `ok` = 200..=299. Redirects are followed (`-L`); 60 s overall timeout. A transport failure
//! (connection refused, DNS, timeout) rejects with `TypeError("fetch failed: …")`.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use super::timers::CopyId;

pub const CURL: &str = "/usr/bin/curl";
const TRAILER: &str = "\n@@mmux-fetch@@";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchReq {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResp {
    pub status: u16,
    /// Final URL after redirects.
    pub url: String,
    pub body: String,
}

impl FetchReq {
    /// Validates the request before any process starts.
    pub fn validate(&self) -> Result<(), String> {
        if !(self.url.starts_with("http://") || self.url.starts_with("https://")) {
            return Err(format!(
                "fetch: only http(s) URLs are supported: {:?}",
                self.url
            ));
        }
        if self.url.chars().any(|c| c.is_control() || c == ' ') {
            return Err("fetch: URL contains whitespace or control characters".into());
        }
        if self.method.is_empty() || !self.method.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(format!("fetch: bad method {:?}", self.method));
        }
        for (k, v) in &self.headers {
            let lk = k.to_ascii_lowercase();
            if lk == "host" || lk == "content-length" || lk == "transfer-encoding" {
                return Err(format!("fetch: header {k:?} is managed by the client"));
            }
            if k.is_empty()
                || k.bytes().any(|b| !(b.is_ascii_graphic() && b != b':'))
                || v.chars().any(|c| c == '\r' || c == '\n')
            {
                return Err(format!("fetch: bad header {k:?}"));
            }
        }
        Ok(())
    }
}

/// Runs one request synchronously through curl.
pub fn curl_fetch(req: &FetchReq) -> Result<FetchResp, String> {
    req.validate()?;
    let mut cmd = Command::new(CURL);
    cmd.args(["-sS", "-L", "--max-time", "60", "-X", &req.method])
        .arg("-w")
        .arg(format!("{TRAILER}%{{http_code}} %{{url_effective}}"));
    for (k, v) in &req.headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    if req.body.is_some() {
        cmd.args(["--data-binary", "@-"]);
    }
    cmd.arg("--").arg(&req.url);
    cmd.stdin(if req.body.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("fetch failed: {CURL}: {e}"))?;
    if let (Some(body), Some(mut stdin)) = (&req.body, child.stdin.take()) {
        stdin
            .write_all(body)
            .map_err(|e| format!("fetch failed: writing body: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("fetch failed: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, trailer) = stdout.rsplit_once(TRAILER).ok_or_else(|| {
        format!(
            "fetch failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })?;
    let (code, url) = trailer.split_once(' ').unwrap_or((trailer, ""));
    let status: u16 = code.trim().parse().unwrap_or(0);
    if status == 0 || !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "fetch failed: {}",
            if err.is_empty() {
                "no response".into()
            } else {
                err
            }
        ));
    }
    Ok(FetchResp {
        status,
        url: if url.is_empty() {
            req.url.clone()
        } else {
            url.trim().to_string()
        },
        body: body.to_string(),
    })
}

pub type FetchResult = Result<FetchResp, String>;

/// In-flight requests. `origin` is the copy that started the request (`0` = none).
#[derive(Default)]
pub struct Net {
    next_id: u64,
    pending: Vec<(u64, CopyId, mpsc::Receiver<FetchResult>)>,
    /// Every request fails at once (no curl): tests and UI goldens must not depend on the network
    /// (Pixel HQ checks GitHub for updates and toasts when one is out).
    pub offline: bool,
}

/// `MMUX_HERDR_OFFLINE=1`: `fetch` fails without touching the network (UI tests, `herdr check`-like runs).
pub const OFFLINE_ENV: &str = "MMUX_HERDR_OFFLINE";

impl Net {
    pub fn new() -> Self {
        Net {
            offline: std::env::var(OFFLINE_ENV).is_ok_and(|v| !v.is_empty() && v != "0"),
            ..Self::default()
        }
    }

    /// Starts `req` on a background thread; returns its id.
    pub fn start(&mut self, req: FetchReq, origin: CopyId) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let (tx, rx) = mpsc::channel();
        if self.offline {
            let _ = tx.send(Err(format!("fetch failed: offline ({OFFLINE_ENV})")));
            self.pending.push((id, origin, rx));
            return id;
        }
        let spawned = std::thread::Builder::new()
            .name("herdr-fetch".into())
            .spawn({
                let tx = tx.clone();
                move || {
                    let _ = tx.send(curl_fetch(&req));
                }
            });
        if let Err(e) = spawned {
            let _ = tx.send(Err(format!("fetch failed: {e}")));
        }
        self.pending.push((id, origin, rx));
        id
    }

    /// Completed requests since the last poll: `(id, origin, result)`.
    pub fn poll(&mut self) -> Vec<(u64, CopyId, FetchResult)> {
        let mut done = Vec::new();
        self.pending.retain(|(id, origin, rx)| match rx.try_recv() {
            Ok(r) => {
                done.push((*id, *origin, r));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                done.push((*id, *origin, Err("fetch failed: worker died".into())));
                false
            }
        });
        done
    }

    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }
}
