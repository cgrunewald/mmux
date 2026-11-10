//! `mmux quic …` and `mmux host unpair`: QUIC pins on hosts, over each host's
//! connector (ssh). Wraps mmux-core `connector::transport::{authorize_client,
//! revoke_client, list_clients, unpair}`.
//!
//! ```text
//! mmux quic authorize <sha256:fp> --label <name> [--host H]… | --all-hosts   pin a client (a phone) + enable QUIC
//! mmux quic revoke <sha256:fp> [--host H]… | --all-hosts                     drop a pin
//! mmux quic clients [--host H]…                                              pinned clients per host
//! mmux host unpair <host>                                                    revoke this Mac there + forget locally
//! ```

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use mmux_core::connector::{
    transport::{self, Store},
    ConnectorConfig, Registry, Ui,
};
use mmux_quic::Fingerprint;

#[derive(Subcommand)]
pub enum QuicCmd {
    /// Pin a client certificate (e.g. a phone's) on hosts and enable their QUIC listener.
    Authorize {
        /// The client's certificate fingerprint (sha256:<hex>).
        fingerprint: String,
        #[arg(long)]
        label: String,
        /// Host(s); repeat or comma-separate.
        #[arg(long = "host", value_delimiter = ',')]
        hosts: Vec<String>,
        /// Every configured host reachable by a command-capable connector (ssh, command, script).
        #[arg(long)]
        all_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove a pinned client certificate from hosts.
    Revoke {
        fingerprint: String,
        #[arg(long = "host", value_delimiter = ',')]
        hosts: Vec<String>,
        #[arg(long)]
        all_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// The client certificates each host pins (default: every configured host).
    Clients {
        #[arg(long = "host", value_delimiter = ',')]
        hosts: Vec<String>,
        #[arg(long)]
        json: bool,
    },
}

/// Configured hosts whose connector can run commands (provisioning needs exec).
fn exec_hosts(reg: &Registry) -> Vec<String> {
    reg.hosts()
        .into_iter()
        .filter(|h| h.name != "local" && !matches!(reg.config.connector(&h.connect), Some(ConnectorConfig::Local | ConnectorConfig::Quic { .. }) | None))
        .map(|h| h.name)
        .collect()
}

fn pick(reg: &Registry, hosts: Vec<String>, all: bool, default_all: bool) -> Result<Vec<String>> {
    if all || (hosts.is_empty() && default_all) {
        let v = exec_hosts(reg);
        if v.is_empty() {
            bail!("no configured ssh hosts in {}", mmux_core::connector::config::default_path().display());
        }
        return Ok(v);
    }
    if hosts.is_empty() {
        bail!("name hosts with --host H (repeatable) or use --all-hosts");
    }
    Ok(hosts)
}

fn fp(s: &str) -> Result<Fingerprint> { s.parse().map_err(|e| anyhow!("{e}")) }

pub async fn run(reg: &Registry, ui: &Ui, cmd: QuicCmd) -> Result<i32> {
    let mut code = 0;
    let mut out = Vec::new();
    match cmd {
        QuicCmd::Authorize { fingerprint, label, hosts, all_hosts, json } => {
            let f = fp(&fingerprint)?;
            for h in pick(reg, hosts, all_hosts, false)? {
                match transport::authorize_client(reg, &h, &f, &label, ui).await {
                    Ok(r) => {
                        if !json {
                            let what = if r.authorized == Some(true) { "authorized" } else { "already authorized" };
                            let listen = match (r.port, r.listening) {
                                (Some(p), true) => format!("QUIC on udp {p}"),
                                (Some(p), false) => format!("QUIC udp {p} not listening yet: {}", r.note.clone().unwrap_or_default()),
                                (None, _) => format!("QUIC off: {}", r.note.clone().unwrap_or_default()),
                            };
                            println!("{h}: {what} {f} ({label}) · daemon {} · {listen}", r.fingerprint);
                        }
                        out.push(serde_json::json!({"host": h, "report": r}));
                    }
                    Err(e) => {
                        code = 1;
                        eprintln!("{h}: {e}");
                        out.push(serde_json::json!({"host": h, "error": e.to_string()}));
                    }
                }
            }
            if json {
                println!("{}", serde_json::Value::Array(out));
            }
        }
        QuicCmd::Revoke { fingerprint, hosts, all_hosts, json } => {
            let f = fp(&fingerprint)?;
            for h in pick(reg, hosts, all_hosts, false)? {
                match transport::revoke_client(reg, &h, &f, ui).await {
                    Ok(r) => {
                        if !json {
                            println!("{h}: {} {f}", if r.revoked == Some(true) { "revoked" } else { "was not authorized:" });
                        }
                        out.push(serde_json::json!({"host": h, "report": r}));
                    }
                    Err(e) => {
                        code = 1;
                        eprintln!("{h}: {e}");
                        out.push(serde_json::json!({"host": h, "error": e.to_string()}));
                    }
                }
            }
            if json {
                println!("{}", serde_json::Value::Array(out));
            }
        }
        QuicCmd::Clients { hosts, json } => {
            for h in pick(reg, hosts, false, true)? {
                match transport::list_clients(reg, &h, ui).await {
                    Ok(cs) => {
                        if !json {
                            if cs.is_empty() {
                                println!("{h}: no QUIC clients");
                            }
                            for c in &cs {
                                println!("{h}  {}  {}", c.fingerprint, c.label);
                            }
                        }
                        out.push(serde_json::json!({"host": h, "clients": cs}));
                    }
                    Err(e) => {
                        code = 1;
                        eprintln!("{h}: {e}");
                        out.push(serde_json::json!({"host": h, "error": e.to_string()}));
                    }
                }
            }
            if json {
                println!("{}", serde_json::Value::Array(out));
            }
        }
    }
    Ok(code)
}

/// `mmux host unpair <host>`.
pub async fn unpair(reg: &Registry, ui: &Ui, host: &str) -> Result<i32> {
    match transport::unpair(reg, host, ui, &Store::default(), None).await {
        Ok(r) => {
            println!(
                "{host}: {} this Mac's QUIC certificate; local QUIC state cleared{}",
                if r.revoked == Some(true) { "revoked" } else { "host had not pinned" },
                if reg.host(host).transport == mmux_core::connector::Transport::Ssh { "" } else { " (the next connect provisions again; transport = \"ssh\" opts out)" }
            );
            Ok(0)
        }
        Err(e) => {
            eprintln!("{host}: local QUIC state cleared, but revoking on the host failed: {e}");
            Ok(1)
        }
    }
}

/// `mmux hosts`'s transport column: what the last connect used (from the state file).
pub fn describe_host(reg: &Registry, name: &str, store: &Store) -> String {
    let h = reg.host(name);
    match reg.config.connector(&h.connect) {
        Some(ConnectorConfig::Ssh { .. }) => {}
        Some(c) => return c.kind().to_owned(),
        None => return "?".into(),
    }
    if h.transport == mmux_core::connector::Transport::Ssh {
        return "ssh (transport = \"ssh\")".into();
    }
    let r = store.get(name);
    match r.describe() {
        Some(d) => format!("{} {d}", h.transport.as_str()),
        None if r.endpoint().is_some() => format!("{} (QUIC provisioned, not connected yet)", h.transport.as_str()),
        None => format!("{} (not connected yet)", h.transport.as_str()),
    }
}
