//! `mmux quic …` and `mmux host unpair`: QUIC pins on hosts, over each host's
//! connector (ssh). Wraps mmux-core `connector::transport::{authorize_client,
//! revoke_client, list_clients, unpair, create_pair_token}`.
//!
//! ```text
//! mmux quic authorize <sha256:fp> --label <name> [--host H]… | --all-hosts   pin a client (a phone) + enable QUIC
//! mmux quic revoke <sha256:fp|label> [--host H]… | --all-hosts               drop a pin (a phone by label)
//! mmux quic clients [--host H]…                                              pinned clients per host (paired / last seen)
//! mmux quic pair-token --label <name> [--host H]… | --all-hosts [--ttl 10m]  one-time QR pairing link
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
    /// Remove a pinned client from hosts: a fingerprint, or a label (every client with it).
    Revoke {
        #[arg(value_name = "FINGERPRINT|LABEL")]
        fingerprint: String,
        #[arg(long = "host", value_delimiter = ',')]
        hosts: Vec<String>,
        #[arg(long)]
        all_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// A one-time pairing token for a new device (shown as an mmux://pair link
    /// for a QR code): the device claims it over QUIC and is pinned with --label.
    PairToken {
        #[arg(long)]
        label: String,
        #[arg(long = "host", value_delimiter = ',')]
        hosts: Vec<String>,
        #[arg(long)]
        all_hosts: bool,
        /// Lifetime (`10m`, `90s`, `1h`; max 24h).
        #[arg(long, default_value = "10m")]
        ttl: String,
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

/// `600`, `90s`, `10m`, `1h`.
fn parse_ttl(s: &str) -> Result<std::time::Duration> {
    let s = s.trim();
    let (n, mul) = match s.char_indices().last() {
        Some((i, 's')) => (&s[..i], 1),
        Some((i, 'm')) => (&s[..i], 60),
        Some((i, 'h')) => (&s[..i], 3600),
        _ => (s, 1),
    };
    let n: u64 = n.trim().parse().map_err(|_| anyhow!("--ttl {s:?}: want e.g. 10m, 90s, 1h"))?;
    if n == 0 {
        bail!("--ttl must be positive");
    }
    Ok(std::time::Duration::from_secs(n * mul).min(mmux_quic::pairing::MAX_TTL))
}

fn human(secs: u64) -> String {
    match secs {
        0..=89 => format!("{secs}s"),
        90..=5399 => format!("{}m", secs / 60),
        5400..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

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
        QuicCmd::Revoke { fingerprint: who, hosts, all_hosts, json } => {
            if who.trim().is_empty() {
                bail!("revoke what? a fingerprint (sha256:…) or a label");
            }
            for h in pick(reg, hosts, all_hosts, false)? {
                match transport::revoke_client(reg, &h, &who, ui).await {
                    Ok(r) => {
                        if !json {
                            if r.revoked == Some(true) {
                                println!("{h}: revoked {}", r.revoked_fps.join(", "));
                            } else {
                                println!("{h}: was not authorized: {who}");
                            }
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
        QuicCmd::PairToken { label, hosts, all_hosts, ttl, json } => {
            let ttl = parse_ttl(&ttl)?;
            for h in pick(reg, hosts, all_hosts, false)? {
                match transport::create_pair_token(reg, &h, &label, ttl, ui).await {
                    Ok(t) => {
                        if !json {
                            println!("{h}: {}", t.uri());
                            println!("{h}: one-time, for {label:?}, expires in {} s; addrs {}", t.expires_ms.saturating_sub(mmux_quic::pairing::now_ms()) / 1000, t.addrs.join(" "));
                        }
                        out.push(serde_json::json!({"host": h, "token": {
                            "token": t.token, "host": t.host, "label": t.label, "daemon_fp": t.daemon_fp, "addrs": t.addrs,
                            "dns_name": t.dns_name, "port": t.port, "expires_ms": t.expires_ms, "uri": t.uri(),
                        }}));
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
                                let ago = |t: Option<u64>| t.map(|t| format!("{} ago", human(mmux_quic::pairing::now_ms().saturating_sub(t) / 1000))).unwrap_or_else(|| "-".into());
                                println!("{h}  {}  {:<16} paired {:<10} last seen {:<10} {}", c.fingerprint, c.label, ago(c.paired_at_ms), ago(c.last_seen_ms), c.via.as_deref().unwrap_or(""));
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
