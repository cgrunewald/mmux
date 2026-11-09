//! Streams (CONTRACTS §7.5; daemon/relay side f24): duplex byte streams
//! between instances of this app, handed to the service as a connected
//! `UnixStream`.
//!
//! ```text
//!  opener: stream.open{to: role:<app>/<role>, name} → {stream, path} → connect(path)
//!  target: notification stream.incoming{stream, name, from, role, path}
//!          → streams_accept → stream.accept{stream} → {path} → connect(path)
//! ```
//! Each path is a one-shot socket (`0600`, one connection, gone after 10 s
//! unused). The target role must list the name in its `streams`. Either side
//! closing ends both. ≤ 64 live streams per instance (`Busy`).

use std::{os::unix::net::UnixStream, time::{Duration, Instant}};

use serde_json::{json, Value};

use crate::{
    app::{lock, App, Target},
    error::{AppError, ErrorCode},
};

/// How long `stream.open` may take (the daemon gives up after 15 s).
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);

/// A `stream.incoming` notification, not accepted yet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Incoming {
    /// Stream id (`stream:<ulid>`).
    pub stream: String,
    pub name: String,
    /// The opener's node.
    pub from: String,
    /// The opener's role.
    pub role: String,
    pub(crate) path: String,
}

impl Incoming {
    pub(crate) fn from_json(p: &Value) -> Option<Incoming> {
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let i = Incoming { stream: s("stream"), name: s("name"), from: s("from"), role: s("role"), path: s("path") };
        (!i.stream.is_empty()).then_some(i)
    }
}

/// An accepted stream.
#[derive(Debug)]
pub struct Stream {
    pub info: Incoming,
    pub socket: UnixStream,
}

fn connect(path: &str) -> Result<UnixStream, AppError> { UnixStream::connect(path).map_err(|e| AppError::new(ErrorCode::RelayDown, format!("stream socket {path}: {e}"))) }

fn path_of(v: &Value, what: &str) -> Result<String, AppError> { v.get("path").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| AppError::bad_reply(what, v)) }

impl App {
    /// Open stream `name` to a role of this app (`Target::Role`); → the bytes.
    pub fn streams_open(&self, to: &Target, name: &str) -> Result<UnixStream, AppError> {
        let v = self.inner.call("stream.open", json!({"to": to.to_wire(&self.inner.app), "name": name}), OPEN_TIMEOUT)?;
        connect(&path_of(&v, "stream.open")?)
    }

    /// Wait for an incoming stream (named `name`, or any) and accept it.
    /// `timeout: None` = until the app stops. Others stay queued.
    pub fn streams_accept(&self, name: Option<&str>, timeout: Option<Duration>) -> Result<Stream, AppError> {
        let end = timeout.map(|t| Instant::now() + t);
        let (q, cv) = &self.inner.incoming;
        let mut g = lock(q);
        let info = loop {
            if let Some(i) = g.iter().position(|i| name.is_none_or(|n| n == i.name)) {
                break g.remove(i).unwrap_or_default();
            }
            if self.should_stop() {
                return Err(AppError::new(ErrorCode::RelayDown, "the app is stopping"));
            }
            let wait = match end {
                Some(e) => {
                    let left = e.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(AppError::new(ErrorCode::Timeout, format!("no incoming stream{} in {} ms", name.map(|n| format!(" {n:?}")).unwrap_or_default(), timeout.unwrap_or_default().as_millis())));
                    }
                    left.min(Duration::from_millis(200))
                }
                None => Duration::from_millis(200),
            };
            g = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0;
        };
        drop(g);
        let v = self.inner.call("stream.accept", json!({"stream": info.stream}), OPEN_TIMEOUT)?;
        let socket = connect(&path_of(&v, "stream.accept").unwrap_or_else(|_| info.path.clone()))?;
        Ok(Stream { info, socket })
    }
}
