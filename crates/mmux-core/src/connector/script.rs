//! Script connector protocol (§7):
//!
//! - Invoked as `<path> stream|exec|prepare`, with the `[hosts.X]` table as
//!   JSON on fd 3 (then EOF). `exec` also gets the remote argv after `--` and
//!   the remote command line in `$MMUX_CMD`; its stdin/stdout/stderr are the
//!   command's.
//! - `stream`: after setup, the process's stdin/stdout is the byte stream to
//!   `mmuxd bridge` (most scripts end with `exec some-tool … mmuxd bridge`).
//! - Prompts/progress: JSON lines on fd 4, answers as JSON lines on fd 5:
//!   `{"step":"Checking VPN","state":"ok"}`,
//!   `{"prompt":"Okta verification code","secret":true,"id":"otp"}` →
//!   `{"id":"otp","value":"482913"}` (cancel: `{"id":"otp","cancelled":true}`),
//!   `{"open_url":"https://…"}`, `{"notify":"Cert valid until 18:40"}`.
//! - stderr is captured and shown on failure. Exit codes: 0 ok, 75 retry,
//!   77 reauth, anything else fatal.
//!
//! Env: `MMUX_HOST` (host name), `MMUX_TARGET`, `MMUX_REMOTE_MMUXD`.

use std::{
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{json, Value as Json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::{
    classify::{self, ReauthRule},
    config::HostConfig,
    prepare::{Need, PrepareCache},
    process::{self, ProcHandle, Tail},
    template, Class, Connector, Failure, Output, StepState, Stream, Ui, UiPrompt, REMOTE_MMUXD,
};

pub struct ScriptConnector {
    pub name: String,
    pub path: PathBuf,
    pub host: HostConfig,
    pub rules: Vec<ReauthRule>,
    pub session_ttl: Option<Duration>,
    /// UI last passed to prepare/open_stream; [`Connector::exec`] has no UI
    /// parameter (§7 trait), so exec-time prompts go here.
    pub last_ui: std::sync::Mutex<Option<Ui>>,
}

/// Aborts the fd 4/5 protocol task when the process handle goes away.
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) { self.0.abort(); }
}

fn pipe_cloexec() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (r, w) = nix::unistd::pipe().map_err(std::io::Error::from)?;
    for fd in [&r, &w] {
        nix::fcntl::fcntl(fd.as_raw_fd(), nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC))
            .map_err(std::io::Error::from)?;
    }
    Ok((r, w))
}

/// Handle one fd-4 message; returns the fd-5 answer line, if any.
pub async fn handle_message(ui: &Ui, line: &str) -> Option<String> {
    let v: Json = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => {
            tracing::trace!("script: non-JSON fd-4 line");
            ui.log(&format!("script: {line}"));
            return None;
        }
    };
    if let Some(step) = v.get("step").and_then(Json::as_str) {
        ui.step(step, StepState::parse(v.get("state").and_then(Json::as_str).unwrap_or("")));
        None
    } else if let Some(text) = v.get("prompt").and_then(Json::as_str) {
        let p = UiPrompt {
            id: v.get("id").and_then(Json::as_str).unwrap_or(text).to_owned(),
            text: text.to_owned(),
            secret: v.get("secret").and_then(Json::as_bool).unwrap_or(false),
            remember: false,
        };
        // the prompt id only: never the answer
        tracing::debug!(prompt = %p.id, masked = p.secret, "script: prompt");
        let ans = match ui.prompt(&p).await {
            Some(value) => json!({"id": p.id, "value": value}),
            None => {
                tracing::debug!(prompt = %p.id, "script: prompt cancelled");
                json!({"id": p.id, "cancelled": true})
            }
        };
        Some(ans.to_string())
    } else if let Some(url) = v.get("open_url").and_then(Json::as_str) {
        ui.open_url(url).await;
        None
    } else if let Some(text) = v.get("notify").and_then(Json::as_str) {
        ui.notify(text);
        None
    } else {
        tracing::debug!("script: unknown fd-4 message");
        ui.log(&format!("script: unknown message {line}"));
        None
    }
}

impl ScriptConnector {
    /// Spawn `<path> <mode> [-- argv]` with fds 3/4/5 wired up.
    fn spawn(&self, mode: &str, argv: &[&str], ui: &Ui, stdin_piped: bool) -> Result<ProcHandle, Failure> {
        let stage = if mode == "stream" { "stream" } else { mode };
        let io = |e: std::io::Error| Failure::io(stage, &e);
        // f58: no other fork while these pipes (and the child's) exist without FD_CLOEXEC
        let spawning = process::spawn_guard();
        let (r3, w3) = pipe_cloexec().map_err(io)?;
        let (r4, w4) = pipe_cloexec().map_err(io)?;
        let (r5, w5) = pipe_cloexec().map_err(io)?;
        let child_fds: [RawFd; 3] = [r3.as_raw_fd(), w4.as_raw_fd(), r5.as_raw_fd()];

        let mut c = tokio::process::Command::new(&self.path);
        c.arg(mode);
        if mode == "exec" {
            c.arg("--").args(argv).env("MMUX_CMD", template::remote_join(argv));
        }
        process::prepare_cmd(&mut c);
        c.env("MMUX_HOST", &self.host.name)
            .env("MMUX_TARGET", &self.host.target)
            .env("MMUX_REMOTE_MMUXD", self.host.remote_mmuxd.as_deref().unwrap_or(REMOTE_MMUXD))
            .stdin(if stdin_piped { std::process::Stdio::piped() } else { std::process::Stdio::null() })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // SAFETY: only async-signal-safe calls (fcntl, dup2, close).
        unsafe {
            c.pre_exec(move || {
                // Move out of the way first so dup2 can't clobber a source.
                let mut tmp = [0; 3];
                for (i, fd) in child_fds.iter().enumerate() {
                    tmp[i] = libc::fcntl(*fd, libc::F_DUPFD, 10);
                    if tmp[i] < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                for (i, fd) in tmp.iter().enumerate() {
                    if libc::dup2(*fd, 3 + i as i32) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(*fd);
                }
                Ok(())
            });
        }
        let mut child = c.spawn().map_err(|e| {
            tracing::warn!(host = %self.host.name, mode, script = %self.path.display(), err = %e, "script connector: spawn failed");
            Failure::new(stage, format!("{}: {e}", self.path.display()))
        })?;
        tracing::debug!(host = %self.host.name, mode, args = argv.len(), pid = child.id(), "script connector: started");
        drop(spawning); // f58
        drop((r3, w4, r5));

        // fd 3: host JSON, then EOF.
        let host_json = self.host.to_json().to_string();
        let mut s3 = tokio::net::unix::pipe::Sender::from_owned_fd(w3).map_err(io)?;
        tokio::spawn(async move {
            let _ = s3.write_all(host_json.as_bytes()).await;
            let _ = s3.write_all(b"\n").await;
        });

        // fd 4 → ui, answers → fd 5.
        let rx4 = tokio::net::unix::pipe::Receiver::from_owned_fd(r4).map_err(io)?;
        let mut tx5 = tokio::net::unix::pipe::Sender::from_owned_fd(w5).map_err(io)?;
        let ui = ui.clone();
        let proto = tokio::spawn(async move {
            let mut lines = BufReader::new(rx4).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(ans) = handle_message(&ui, line.trim()).await {
                    let _ = tx5.write_all(format!("{ans}\n").as_bytes()).await;
                    let _ = tx5.flush().await;
                }
            }
        });

        let tail = Tail::default();
        let drain = tail.drain(child.stderr.take().unwrap(), None);
        let mut h = ProcHandle::new(child, tail, Some(drain));
        h.keep.push(Box::new(AbortOnDrop(proto)));
        Ok(h)
    }

    async fn run_mode(&self, mode: &str, argv: &[&str], ui: &Ui, stdin: Option<Bytes>) -> Result<Output, Failure> {
        let mut h = self.spawn(mode, argv, ui, stdin.is_some())?;
        if let (Some(data), Some(mut w)) = (stdin, h.child.stdin.take()) {
            tokio::spawn(async move {
                let _ = w.write_all(&data).await;
                let _ = w.shutdown().await;
            });
        }
        let mut stdout = h.child.stdout.take().unwrap();
        let out_task = tokio::spawn(async move {
            let mut v = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut v).await;
            v
        });
        let t0 = std::time::Instant::now();
        let st = h.child.wait().await.map_err(|e| Failure::io(mode, &e))?;
        let stdout = out_task.await.unwrap_or_default();
        let (_, stderr) = h.finish(Duration::from_millis(500)).await;
        tracing::debug!(host = %self.host.name, mode, status = process::exit_code(&st), dur_ms = t0.elapsed().as_millis() as u64, "script connector: finished");
        Ok(Output { status: process::exit_code(&st), stdout: Bytes::from(stdout), stderr })
    }

    async fn exec_with(&self, argv: &[&str], stdin: Option<Bytes>, ui: &Ui) -> Result<Output, Failure> {
        self.run_mode("exec", argv, ui, stdin).await
    }
}

#[async_trait]
impl Connector for ScriptConnector {
    fn kind(&self) -> &'static str { "script" }

    async fn prepare(&self, ui: &Ui, need: Need) -> Result<(), Failure> {
        *self.last_ui.lock().unwrap() = Some(ui.clone());
        PrepareCache::global()
            .run(&format!("script:{}", self.name), self.session_ttl, need, || async {
                let out = self.run_mode("prepare", &[], ui, None).await?;
                for l in out.stdout_str().lines() {
                    ui.log(l);
                }
                out.check("prepare").map(|_| ())
            })
            .await
            .map(|_| ())
    }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        // exec has no UI parameter in the trait (§7): use the last UI seen
        // (prompts are answered as cancelled if there is none).
        let ui: Ui = self.last_ui.lock().unwrap().clone().unwrap_or_else(|| Arc::new(super::ui::NullUi));
        self.exec_with(argv, stdin, &ui).await
    }

    async fn open_stream(&self, ui: &Ui) -> Result<Stream, Failure> {
        *self.last_ui.lock().unwrap() = Some(ui.clone());
        let mut h = self.spawn("stream", &[], ui, true)?;
        let r = h.child.stdout.take().unwrap();
        let w = h.child.stdin.take().unwrap();
        Ok(Stream {
            io: Box::new(process::ChildIo { r, w }),
            proc: Some(h),
            describe: format!("script {} stream ({})", self.path.display(), self.host.name),
        })
    }

    fn session_ttl(&self) -> Option<Duration> { self.session_ttl }

    fn classify(&self, f: &Failure) -> Class { classify::classify_script(&self.rules, f) }

    fn has_prepare(&self) -> bool { true }
}

impl ScriptConnector {
    /// exec with prompts routed to `ui`.
    pub async fn exec_ui(&self, argv: &[&str], stdin: Option<Bytes>, ui: &Ui) -> Result<Output, Failure> {
        self.exec_with(argv, stdin, ui).await
    }
}
