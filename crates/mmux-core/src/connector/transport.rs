//! QUIC-by-default plumbing for ssh hosts (`[hosts.X] transport = "auto"`):
//! the per-host transport state this Mac keeps, the network key UDP failures
//! are remembered under, and provisioning over the host's connector (ssh):
//! `mmuxd quic-provision`, which pins a client certificate, enables the
//! daemon's QUIC listener and reports the daemon's fingerprint.
//!
//! ```text
//! $XDG_DATA_HOME/mmux/transport.json   (not config.toml; `$MMUX_TRANSPORT_STATE` overrides)
//!   hosts.<name>: server_fp, port, client_fp   ← learned over ssh (provisioning)
//!                 tailnet, dns_name, listen    ← the host's Tailscale address(es): what QUIC dials
//!                 udp_failed.<network key>     ← QUIC failed here: ssh until quic_retry / a network change
//!                 active                       ← transport in use + why (mmux hosts / host test / net status)
//! ```
//!
//! Reusable entry points (the CLI's `mmux quic …`, mobile clients pairing a
//! phone): [`authorize_client`], [`revoke_client`], [`list_clients`], [`unpair`],
//! [`create_pair_token`] (QR pairing).

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mmux_quic::{Fingerprint, Identity, ProvisionClient, ProvisionReport};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Connector, Failure, Need, Registry, Ui, REMOTE_MMUXD};

/// QUIC handshake budget before `auto` falls back to ssh.
pub const DEFAULT_QUIC_TIMEOUT: Duration = Duration::from_millis(1500);
/// After QUIC failed on a network, try it there again after this long.
pub const DEFAULT_QUIC_RETRY: Duration = Duration::from_secs(600);
/// A provisioning run that failed (old mmuxd, host opted out) is retried after this long.
pub const PROVISION_RETRY: Duration = Duration::from_secs(3600);

pub fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// `$MMUX_TRANSPORT_STATE`, else `$XDG_DATA_HOME/mmux/transport.json`, else `~/.local/share/mmux/transport.json`.
pub fn state_path() -> PathBuf {
    let env = |v: &str| std::env::var_os(v).filter(|x| !x.is_empty()).map(PathBuf::from);
    if let Some(p) = env("MMUX_TRANSPORT_STATE") {
        return p;
    }
    env("XDG_DATA_HOME").filter(|p| p.is_absolute()).unwrap_or_else(|| super::config::home().join(".local/share")).join("mmux/transport.json")
}

/// A transport attempt that failed on one network.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Failed {
    pub at_ms: u64,
    pub err: String,
}

/// What the last connect used, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Active {
    /// `quic` | `ssh`.
    pub transport: String,
    /// Why not QUIC (fallback / not provisioned / opted out); None on QUIC.
    pub reason: Option<String>,
    /// `host:port` (QUIC) or the ssh target.
    pub addr: String,
    pub at_ms: u64,
    pub network: String,
}

/// Everything this Mac knows about one host's QUIC endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostRecord {
    /// ssh target the record was provisioned through (another target = provision again).
    pub target: String,
    /// The daemon's certificate fingerprint (`sha256:<hex>`), learned over ssh.
    pub server_fp: Option<String>,
    pub port: Option<u16>,
    /// The host's `[quic] listen` (`tailnet:7787`, or an explicit `quic_bind`).
    pub listen: Option<String>,
    /// The host's Tailscale IPs (IPv4 first) at the last provisioning: what QUIC dials.
    pub tailnet: Vec<String>,
    /// Its MagicDNS name, if known.
    pub dns_name: Option<String>,
    /// This Mac's client fingerprint the host pinned.
    pub client_fp: Option<String>,
    pub provisioned_ms: Option<u64>,
    /// Provision again before the next QUIC attempt (the daemon refused our certificate).
    pub needs_provision: bool,
    pub provision_error: Option<String>,
    pub provision_failed_ms: Option<u64>,
    /// Network key → when/why QUIC failed there.
    pub udp_failed: BTreeMap<String, Failed>,
    pub active: Option<Active>,
}

impl HostRecord {
    /// The pinned endpoint, if provisioning succeeded.
    pub fn endpoint(&self) -> Option<(Fingerprint, u16)> {
        let fp = self.server_fp.as_deref()?.parse().ok()?;
        Some((fp, self.port?))
    }

    /// The host listens on its Tailscale addresses only (the default).
    pub fn tailnet_only(&self) -> bool { self.listen.as_deref().is_none_or(|l| l.starts_with("tailnet")) }

    /// `ip:port` to dial on the tailnet (IPv4 first).
    pub fn tailnet_addrs(&self) -> Vec<String> {
        let Some(p) = self.port else { return Vec::new() };
        self.tailnet.iter().filter_map(|ip| ip.parse::<std::net::IpAddr>().ok()).map(|ip| std::net::SocketAddr::new(ip, p).to_string()).collect()
    }

    /// QUIC failed on `network` within `retry`: the error.
    pub fn udp_blocked(&self, network: &str, retry: Duration, now: u64) -> Option<&Failed> {
        self.udp_failed.get(network).filter(|f| now.saturating_sub(f.at_ms) < retry.as_millis() as u64)
    }

    /// One line for `mmux hosts` / `host test` / `net status`: `quic 1.2.3.4:7787`,
    /// `ssh (fallback: …)`.
    pub fn describe(&self) -> Option<String> {
        let a = self.active.as_ref()?;
        Some(match &a.reason {
            None => format!("{} {}", a.transport, a.addr),
            Some(r) => format!("{} ({r})", a.transport),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub hosts: BTreeMap<String, HostRecord>,
}

/// The state file; every update is read-modify-write under an flock (the app
/// and CLI processes share it).
#[derive(Debug, Clone)]
pub struct Store {
    pub path: PathBuf,
}

impl Default for Store {
    fn default() -> Self { Self { path: state_path() } }
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self { Self { path: path.into() } }

    pub fn load(&self) -> State {
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!(path = %self.path.display(), err = %e, "transport state unreadable; starting over");
                State::default()
            }),
            Err(_) => State::default(),
        }
    }

    pub fn get(&self, host: &str) -> HostRecord { self.load().hosts.get(host).cloned().unwrap_or_default() }

    /// Apply `f` to `host`'s record (created if missing) and save.
    pub fn update<R>(&self, host: &str, f: impl FnOnce(&mut HostRecord) -> R) -> R {
        let _lock = self.lock();
        let mut st = self.load();
        let r = f(st.hosts.entry(host.to_owned()).or_default());
        self.save(&st);
        r
    }

    /// Forget `host` (unpair). Returns whether there was a record.
    pub fn remove(&self, host: &str) -> bool {
        let _lock = self.lock();
        let mut st = self.load();
        let had = st.hosts.remove(host).is_some();
        self.save(&st);
        had
    }

    fn lock(&self) -> Option<std::fs::File> {
        let d = self.path.parent()?;
        std::fs::create_dir_all(d).ok()?;
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(self.path.with_extension("lock")).ok()?;
        // SAFETY: plain flock on an fd we own; released when `f` drops.
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&f), libc::LOCK_EX) };
        Some(f)
    }

    fn save(&self, st: &State) {
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        let r = (|| {
            if let Some(d) = self.path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(st).unwrap_or_default())?;
            std::fs::rename(&tmp, &self.path)
        })();
        if let Err(e) = r {
            tracing::warn!(path = %self.path.display(), err = %e, "transport state not saved");
        }
    }
}

/// Which network this Mac is on: a short hash of its interface addresses
/// (IPv4 when it has any, else IPv6; loopback and link-local left out). A
/// Wi-Fi change, a VPN coming up or a new DHCP lease is a new key, so QUIC is
/// tried again there. `$MMUX_NETWORK_KEY` overrides (tests).
pub fn network_key() -> String {
    if let Some(k) = std::env::var("MMUX_NETWORK_KEY").ok().filter(|k| !k.is_empty()) {
        return k;
    }
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    // SAFETY: getifaddrs/freeifaddrs pair; every pointer is checked before use.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) == 0 {
            let mut p = head;
            while !p.is_null() {
                let ifa = &*p;
                p = ifa.ifa_next;
                let up = ifa.ifa_flags & libc::IFF_UP as u32 != 0;
                let lo = ifa.ifa_flags & libc::IFF_LOOPBACK as u32 != 0;
                if !up || lo || ifa.ifa_addr.is_null() {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                match (*ifa.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        v4.push(format!("{name}={}", std::net::Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr))));
                    }
                    libc::AF_INET6 => {
                        let a = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                        let ip = std::net::Ipv6Addr::from(a.sin6_addr.s6_addr);
                        if ip.segments()[0] & 0xffc0 != 0xfe80 {
                            v6.push(format!("{name}={ip}"));
                        }
                    }
                    _ => {}
                }
            }
            libc::freeifaddrs(head);
        }
    }
    let mut all = if v4.is_empty() { v6 } else { v4 };
    all.sort();
    all.dedup();
    let h = Sha256::digest(all.join(",").as_bytes());
    h.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// This Mac's QUIC client identity in `dir` (default `~/.config/mmux/quic`), created on first use.
pub fn client_identity(dir: Option<&Path>) -> Result<Identity, Failure> {
    let d = dir.map(Path::to_path_buf).unwrap_or_else(mmux_quic::default_dir);
    Identity::load_or_create(&d, "client").map_err(|e| Failure::new("prepare", format!("QUIC client identity in {}: {e}", d.display())))
}

/// The label a host stores with this Mac's fingerprint: its short host name.
pub fn this_machine() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes into buf.
    let n = if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 { buf.iter().position(|b| *b == 0).unwrap_or(buf.len()) } else { 0 };
    let s = String::from_utf8_lossy(&buf[..n]);
    let short = s.split('.').next().unwrap_or("").trim().to_ascii_lowercase();
    if short.is_empty() { "mac".into() } else { short }
}

/// This Mac is on a tailnet (has a Tailscale address).
pub fn on_tailnet() -> bool { !mmux_quic::tailnet::local_tailnet_addrs().is_empty() }

/// One `mmuxd quic-provision` request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProvisionReq {
    pub authorize: Option<(Fingerprint, String)>,
    /// A fingerprint, or a label (every client with it).
    pub revoke: Option<String>,
    pub list: bool,
    /// Enable the host's QUIC listener (when it is off).
    pub listen: bool,
    pub port: Option<u16>,
    /// `quic_bind`: listen here instead of the Tailscale addresses.
    pub bind: Option<String>,
    /// One-time pairing token (label, ttl).
    pub pair_token: Option<(String, Duration)>,
}

impl ProvisionReq {
    pub fn args(&self) -> Vec<String> {
        let mut a = vec!["quic-provision".to_owned()];
        if let Some((fp, label)) = &self.authorize {
            a.extend(["--authorize".into(), fp.to_string(), "--label".into(), label.clone()]);
        }
        if let Some(who) = &self.revoke {
            a.extend(["--revoke".into(), who.clone()]);
        }
        if let Some(b) = &self.bind {
            a.extend(["--bind".into(), b.clone()]);
        }
        if let Some((label, ttl)) = &self.pair_token {
            a.extend(["--pair-token".into(), "--label".into(), label.clone(), "--ttl".into(), ttl.as_secs().max(1).to_string()]);
        }
        if self.list {
            a.push("--list".into());
        }
        if !self.listen {
            a.push("--no-listen".into());
        }
        if let Some(p) = self.port {
            a.extend(["--port".into(), p.to_string()]);
        }
        a
    }
}

/// Run `<remote_mmuxd> quic-provision …` through `c` (ssh, command, script:
/// anything with exec) and parse its JSON line.
pub async fn provision(c: &dyn Connector, remote_mmuxd: &str, req: &ProvisionReq) -> Result<ProvisionReport, Failure> {
    let args = req.args();
    let mut argv: Vec<&str> = vec![remote_mmuxd];
    argv.extend(args.iter().map(String::as_str));
    let t0 = std::time::Instant::now();
    let out = c.exec(&argv, None).await?;
    let line = out.stdout_str().lines().rev().find(|l| l.trim_start().starts_with('{')).map(str::to_owned);
    let v: Option<serde_json::Value> = line.as_deref().and_then(|l| serde_json::from_str(l).ok());
    if let Some(e) = v.as_ref().and_then(|v| v.get("error")).and_then(|e| e.as_str()) {
        return Err(Failure::new("provision", format!("mmuxd quic-provision: {e}")));
    }
    if !out.success() || v.is_none() {
        let mut f = Failure::exit("provision", out.status, out.stderr.clone());
        f.message = if out.success() {
            "mmuxd quic-provision printed no report".into()
        } else {
            format!("mmuxd quic-provision failed (exit {}; mmuxd older than QUIC provisioning?)", out.status)
        };
        return Err(f);
    }
    let rep: ProvisionReport = serde_json::from_value(v.unwrap_or_default()).map_err(|e| Failure::new("provision", format!("quic-provision report: {e}")))?;
    tracing::debug!(fingerprint = %rep.fingerprint, port = ?rep.port, listening = rep.listening, dur_ms = t0.elapsed().as_millis() as u64, "quic-provision done");
    Ok(rep)
}

/// Prepare `host`'s connector (prompts through `ui`) and run one provisioning request on it.
async fn provision_on(reg: &Registry, host: &str, ui: &Ui, req: &ProvisionReq) -> Result<ProvisionReport, Failure> {
    let h = reg.host(host);
    let c = reg.connector_for(&h)?;
    c.prepare(ui, Need::Cached).await?;
    let remote = h.remote_mmuxd.clone().unwrap_or_else(|| REMOTE_MMUXD.into());
    let r = provision(&*c, &remote, req).await;
    match &r {
        Ok(rep) => tracing::info!(host, authorized = ?rep.authorized, revoked = ?rep.revoked, listening = rep.listening, "quic: provisioning request done"),
        Err(e) => tracing::warn!(host, err = %e, "quic: provisioning request failed"),
    }
    r
}

/// Pin client certificate `fp` (labelled `label`) on `host` and enable its QUIC
/// listener, over the host's connector (ssh; prompts via `ui`). Idempotent.
/// The report carries what the new client pins: `fingerprint` (the daemon's)
/// and `port`. For a phone: `authorize_client(&reg, "atlas", &phone_fp, "iphone", &ui)`.
pub async fn authorize_client(reg: &Registry, host: &str, fp: &Fingerprint, label: &str, ui: &Ui) -> Result<ProvisionReport, Failure> {
    let h = reg.host(host);
    provision_on(reg, host, ui, &ProvisionReq { authorize: Some((*fp, label.to_owned())), listen: true, port: h.quic_port, bind: h.quic_bind.clone(), list: true, ..Default::default() }).await
}

/// Remove a client from `host`'s pins: `who` is a fingerprint (`sha256:…`)
/// or a label (every client with it, e.g. a phone's). The listener stays as is.
pub async fn revoke_client(reg: &Registry, host: &str, who: &str, ui: &Ui) -> Result<ProvisionReport, Failure> {
    provision_on(reg, host, ui, &ProvisionReq { revoke: Some(who.trim().to_owned()), list: true, ..Default::default() }).await
}

/// A one-time pairing token for a new device (the Mac app's QR sheet).
#[derive(Clone, PartialEq, Eq)]
pub struct PairToken {
    /// 32 random bytes, base64url (43 chars). Secret: show it once, never log it.
    pub token: String,
    /// `[hosts.X]` name.
    pub host: String,
    /// Stored with the device's fingerprint on the host.
    pub label: String,
    /// The daemon's certificate fingerprint (`sha256:<hex>`): the device pins it.
    pub daemon_fp: String,
    /// `ip:port` to dial: the host's Tailscale addresses (IPv4 first), or for a
    /// `quic_bind` host its ssh target.
    pub addrs: Vec<String>,
    /// MagicDNS name (no trailing dot), if the host has one.
    pub dns_name: Option<String>,
    pub port: u16,
    /// Unix ms.
    pub expires_ms: u64,
}

/// Debug without the secret.
impl std::fmt::Debug for PairToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairToken").field("token", &"<secret>").field("host", &self.host).field("label", &self.label).field("daemon_fp", &self.daemon_fp).field("addrs", &self.addrs).field("dns_name", &self.dns_name).field("port", &self.port).field("expires_ms", &self.expires_ms).finish()
    }
}

fn pct(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~:".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }

fn unpct(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3).ok_or("truncated %-escape")?;
            out.push(u8::from_str_radix(h, 16).map_err(|e| format!("%{h}: {e}"))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|e| e.to_string())
}

impl PairToken {
    /// The QR payload: `mmux://pair?v=1&host=…&label=…&fp=sha256:…&addr=<ip:port>[&addr=…][&dns=…]&port=…&token=…&exp=<ms>`
    /// (values percent-encoded; `[`, `]` of IPv6 too).
    pub fn uri(&self) -> String {
        let mut q = vec![("v", "1".to_owned()), ("host", self.host.clone()), ("label", self.label.clone()), ("fp", self.daemon_fp.clone())];
        q.extend(self.addrs.iter().map(|a| ("addr", a.clone())));
        if let Some(d) = &self.dns_name {
            q.push(("dns", d.clone()));
        }
        q.extend([("port", self.port.to_string()), ("token", self.token.clone()), ("exp", self.expires_ms.to_string())]);
        format!("mmux://pair?{}", q.iter().map(|(k, v)| format!("{k}={}", pct(v))).collect::<Vec<_>>().join("&"))
    }

    /// Inverse of [`PairToken::uri`] (unknown keys ignored).
    pub fn parse_uri(s: &str) -> Result<PairToken, String> {
        let q = s.trim().strip_prefix("mmux://pair?").ok_or("not an mmux://pair link")?;
        let mut t = PairToken { token: String::new(), host: String::new(), label: String::new(), daemon_fp: String::new(), addrs: Vec::new(), dns_name: None, port: 0, expires_ms: 0 };
        let mut v = None;
        for kv in q.split('&').filter(|x| !x.is_empty()) {
            let (k, val) = kv.split_once('=').unwrap_or((kv, ""));
            let val = unpct(val)?;
            match k {
                "v" => v = Some(val),
                "host" => t.host = val,
                "label" => t.label = val,
                "fp" => t.daemon_fp = val,
                "addr" => t.addrs.push(val),
                "dns" => t.dns_name = Some(val),
                "port" => t.port = val.parse().map_err(|e| format!("port: {e}"))?,
                "token" => t.token = val,
                "exp" => t.expires_ms = val.parse().map_err(|e| format!("exp: {e}"))?,
                _ => {}
            }
        }
        if v.as_deref() != Some("1") {
            return Err(format!("unsupported pairing link version {v:?}"));
        }
        if t.token.is_empty() || t.daemon_fp.parse::<Fingerprint>().is_err() || (t.addrs.is_empty() && t.dns_name.is_none()) {
            return Err("pairing link lacks token, fp or addr".into());
        }
        Ok(t)
    }
}

/// A one-time pairing token on `host` for a device labelled `label`, valid
/// for `ttl` (10 min is the CLI default; at most 24 h), over the host's
/// connector (ssh; prompts via `ui`). Also enables the host's QUIC listener
/// (Tailscale addresses unless `quic_bind`). Show [`PairToken::uri`] as a QR
/// code; the device claims it with `pair.claim` over QUIC ([`mmux_quic::pairing`]).
pub async fn create_pair_token(reg: &Registry, host: &str, label: &str, ttl: Duration, ui: &Ui) -> Result<PairToken, Failure> {
    let h = reg.host(host);
    let req = ProvisionReq { listen: true, port: h.quic_port, bind: h.quic_bind.clone(), pair_token: Some((label.to_owned(), ttl)), ..Default::default() };
    let rep = provision_on(reg, host, ui, &req).await?;
    let tok = rep.pair_token.clone().ok_or_else(|| Failure::new("provision", "mmuxd quic-provision returned no pairing token (mmuxd older than QR pairing?)"))?;
    let port = rep.port.ok_or_else(|| Failure::new("provision", rep.note.clone().unwrap_or_else(|| "QUIC is off on this host".into())))?;
    let tailnet_only = rep.listen.as_deref().is_none_or(|l| l.starts_with("tailnet"));
    let mut addrs: Vec<String> = match &h.quic_addr {
        Some(a) => vec![mmux_quic::net::with_default_port(&super::quic::expand_addr(a, &h)?)],
        None if tailnet_only => rep.tailnet.iter().filter_map(|ip| ip.parse::<std::net::IpAddr>().ok()).map(|ip| std::net::SocketAddr::new(ip, port).to_string()).collect(),
        None => Vec::new(),
    };
    if addrs.is_empty() && !tailnet_only {
        let target = h.target.rsplit('@').next().unwrap_or(&h.target).to_owned();
        addrs.push(format!("{target}:{port}"));
    }
    if addrs.is_empty() && rep.dns_name.is_none() {
        return Err(Failure::new("provision", format!("{host} has no Tailscale address: a device can't reach its QUIC listener (install Tailscale there, or set quic_bind)")));
    }
    tracing::info!(host, label = %tok.label, addrs = ?addrs, expires_ms = tok.expires_ms, "quic: pairing token created");
    Ok(PairToken { token: tok.token, host: host.to_owned(), label: tok.label, daemon_fp: rep.fingerprint, addrs, dns_name: rep.dns_name, port, expires_ms: tok.expires_ms })
}

/// The client certificates `host` has pinned.
pub async fn list_clients(reg: &Registry, host: &str, ui: &Ui) -> Result<Vec<ProvisionClient>, Failure> {
    Ok(provision_on(reg, host, ui, &ProvisionReq { list: true, ..Default::default() }).await?.clients.unwrap_or_default())
}

/// `mmux host unpair <host>`: revoke this Mac's certificate on `host` and
/// forget the host's QUIC endpoint here. The next connect provisions again
/// unless the host has `transport = "ssh"`.
pub async fn unpair(reg: &Registry, host: &str, ui: &Ui, store: &Store, identity_dir: Option<&Path>) -> Result<ProvisionReport, Failure> {
    let me = client_identity(identity_dir)?.fingerprint();
    let r = revoke_client(reg, host, &me.to_string(), ui).await;
    // forget locally either way: a stale pin must not outlive an explicit unpair
    let had = store.remove(host);
    tracing::info!(host, had_state = had, ok = r.is_ok(), "quic: unpaired");
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_round_trip_and_describe() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path().join("t/transport.json"));
        assert_eq!(s.get("atlas"), HostRecord::default());
        let fp = Identity::generate("x").unwrap().fingerprint();
        s.update("atlas", |r| {
            r.server_fp = Some(fp.to_string());
            r.port = Some(7787);
            r.udp_failed.insert("net1".into(), Failed { at_ms: 1_000, err: "timed out".into() });
            r.active = Some(Active { transport: "ssh".into(), reason: Some("fallback: UDP timed out".into()), addr: "atlas".into(), at_ms: 1, network: "net1".into() });
        });
        let r = s.get("atlas");
        assert_eq!(r.endpoint(), Some((fp, 7787)));
        assert!(r.udp_blocked("net1", Duration::from_secs(10), 5_000).is_some());
        assert!(r.udp_blocked("net1", Duration::from_secs(1), 5_000).is_none(), "retry window over");
        assert!(r.udp_blocked("net2", Duration::from_secs(10), 5_000).is_none(), "another network: try QUIC");
        assert_eq!(r.describe().unwrap(), "ssh (fallback: UDP timed out)");
        assert!(s.remove("atlas"));
        assert!(!s.remove("atlas"));
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&s.path).unwrap().permissions()) & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn network_key_is_stable() {
        let a = network_key();
        assert_eq!(a.len(), 12);
        assert_eq!(a, network_key());
    }

    #[test]
    fn provision_args() {
        let fp = Identity::generate("x").unwrap().fingerprint();
        let r = ProvisionReq { authorize: Some((fp, "mac".into())), listen: true, port: Some(9000), ..Default::default() };
        assert_eq!(r.args(), ["quic-provision", "--authorize", &fp.to_string(), "--label", "mac", "--port", "9000"]);
        let r = ProvisionReq { revoke: Some(fp.to_string()), list: true, ..Default::default() };
        assert_eq!(r.args(), ["quic-provision", "--revoke", &fp.to_string(), "--list", "--no-listen"]);
        let r = ProvisionReq { listen: true, bind: Some("0.0.0.0:7787".into()), pair_token: Some(("iphone".into(), Duration::from_secs(600))), ..Default::default() };
        assert_eq!(r.args(), ["quic-provision", "--bind", "0.0.0.0:7787", "--pair-token", "--label", "iphone", "--ttl", "600"]);
    }

    #[test]
    fn pair_token_uri_round_trips() {
        let fp = Identity::generate("x").unwrap().fingerprint().to_string();
        let t = PairToken {
            token: "abc-_DEF".into(),
            host: "atlas".into(),
            label: "Calvin's iPhone".into(),
            daemon_fp: fp.clone(),
            addrs: vec!["100.101.102.103:7787".into(), "[fd7a:115c:a1e0::1]:7787".into()],
            dns_name: Some("atlas.tail1234.ts.net".into()),
            port: 7787,
            expires_ms: 1_800_000_000_000,
        };
        let u = t.uri();
        assert!(u.starts_with("mmux://pair?v=1&host=atlas&label=Calvin%27s%20iPhone&fp=sha256:"), "{u}");
        assert!(u.contains("addr=%5Bfd7a:115c:a1e0::1%5D:7787"), "{u}");
        assert_eq!(PairToken::parse_uri(&u).unwrap(), t);
        assert!(!format!("{t:?}").contains("abc-_DEF"), "Debug hides the token");
        assert!(PairToken::parse_uri("mmux://pair?v=2&token=x").is_err());
        assert!(PairToken::parse_uri(&u.replace("token=abc-_DEF", "")).is_err());
    }

    #[test]
    fn tailnet_record() {
        let r = HostRecord { port: Some(7787), listen: Some("tailnet:7787".into()), tailnet: vec!["100.64.1.2".into(), "fd7a:115c:a1e0::2".into()], ..Default::default() };
        assert!(r.tailnet_only());
        assert_eq!(r.tailnet_addrs(), ["100.64.1.2:7787", "[fd7a:115c:a1e0::2]:7787"]);
        assert!(!HostRecord { listen: Some("0.0.0.0:7787".into()), ..Default::default() }.tailnet_only());
    }
}
