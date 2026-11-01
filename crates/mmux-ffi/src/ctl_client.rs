//! Client for the ctl socket (used by `mmux-ctl` and tests).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// `$MMUX_CTL`, else `~/Library/Application Support/mmux/ctl.sock`.
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_CTL") {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join("Library/Application Support/mmux/ctl.sock")
}

pub struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    next: u64,
    pub agent: String,
}

impl Client {
    pub fn connect(path: &Path) -> std::io::Result<Client> {
        let s = UnixStream::connect(path)?;
        let w = s.try_clone()?;
        Ok(Client {
            r: BufReader::new(s),
            w,
            next: 1,
            agent: std::env::var("MMUX_AGENT").unwrap_or_else(|_| "agent".into()),
        })
    }

    pub fn set_timeout(&self, t: Option<Duration>) {
        let _ = self.r.get_ref().set_read_timeout(t);
    }

    /// Send one raw request (an `id` is added if missing).
    pub fn send_raw(&mut self, mut req: Value) -> std::io::Result<u64> {
        let id = self.next;
        self.next += 1;
        if let Value::Object(o) = &mut req {
            o.entry("id").or_insert(json!(id));
            o.entry("agent").or_insert(json!(self.agent));
        }
        writeln!(self.w, "{req}")?;
        Ok(id)
    }

    pub fn read_line(&mut self) -> std::io::Result<Value> {
        let mut l = String::new();
        if self.r.read_line(&mut l)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "ctl socket closed",
            ));
        }
        serde_json::from_str(&l)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Request → reply.
    pub fn call(&mut self, cmd: &str, args: Value) -> std::io::Result<Value> {
        self.send_raw(json!({"cmd": cmd, "args": args}))?;
        self.read_line()
    }

    /// `events --follow`: calls `f` per event until it returns false.
    pub fn follow(
        &mut self,
        topics: Option<Vec<String>>,
        mut f: impl FnMut(Value) -> bool,
    ) -> std::io::Result<()> {
        self.send_raw(json!({"cmd": "events", "args": {"follow": true, "topics": topics}}))?;
        let _ack = self.read_line()?;
        loop {
            let v = self.read_line()?;
            if let Some(e) = v.get("event") {
                if !f(e.clone()) {
                    return Ok(());
                }
            }
        }
    }
}
