//! Phone pairing, Mac side (docs/mobile.md): one QR for one or more hosts.
//!
//! ```text
//! pair_qr(hosts, label) ── per host ──► transport::create_pair_token (ssh: mmuxd
//!                                        quic-provision --pair-token; one-time, 10 min)
//!                      ◄── PairToken {token, daemon_fp, addrs, dns_name, port, expires_ms}
//!   → PairingPayload {v:1, label, hosts:[{name, addr:[dns, ips…], fp, token, exp}]} → mmux://pair?p=…
//! ```
//!
//! Used by `mmux pair --qr` and the app's "Pair a phone…" sheet. The phone
//! (`mmux-client`) claims each token over QUIC (`pair.claim`).

use std::time::Duration;

use mmux_quic::qr::{HostEndpoint, PairHost, PairingPayload};
use serde::Deserialize;

use super::{Failure, Registry, Ui};

/// Default token lifetime.
pub const TTL: Duration = Duration::from_secs(mmux_quic::qr::TOKEN_TTL_SECS);

pub use super::transport::PairToken;

/// `t`'s QR entry under `name`: MagicDNS name first, then the addresses.
pub fn pair_host(t: &PairToken, name: &str) -> PairHost {
    let mut addr: Vec<String> = t.dns_name.iter().map(|d| format!("{}:{}", d.trim_end_matches('.'), t.port)).collect();
    addr.extend(t.addrs.iter().cloned());
    PairHost { endpoint: HostEndpoint { name: name.to_owned(), addr, fp: vec![t.daemon_fp.clone()] }, token: t.token.clone(), exp: t.expires_ms }
}

/// Test/fixture hook: a JSON array of tokens (the [`PairToken`] fields) served
/// instead of asking the daemons (CLI tests, the app's ui-test `pair-phone` golden).
pub const FIXTURE_ENV: &str = "MMUX_PAIR_TOKEN_FIXTURE";

#[derive(Deserialize)]
struct FixtureToken {
    token: String,
    host: String,
    daemon_fp: String,
    addrs: Vec<String>,
    #[serde(default)]
    dns_name: Option<String>,
    port: u16,
    expires_ms: u64,
}

/// A one-time pairing token from `host`'s daemon ([`super::transport::create_pair_token`]:
/// `mmuxd quic-provision --pair-token` over the host's connector), or from
/// [`FIXTURE_ENV`] when set.
pub async fn create_pair_token(reg: &Registry, host: &str, label: &str, ttl: Duration, ui: &Ui) -> Result<PairToken, Failure> {
    if let Ok(path) = std::env::var(FIXTURE_ENV) {
        let text = std::fs::read_to_string(&path).map_err(|e| Failure::new("pair", format!("{path}: {e}")))?;
        let all: Vec<FixtureToken> = serde_json::from_str(&text).map_err(|e| Failure::new("pair", format!("{path}: {e}")))?;
        return all
            .into_iter()
            .find(|t| t.host == host)
            .map(|t| PairToken { token: t.token, host: t.host, label: label.to_owned(), daemon_fp: t.daemon_fp, addrs: t.addrs, dns_name: t.dns_name, port: t.port, expires_ms: t.expires_ms })
            .ok_or_else(|| Failure::new("pair", format!("{host}: not in {path}")));
    }
    super::transport::create_pair_token(reg, host, label, ttl, ui).await
}

/// One QR for `hosts`.
#[derive(Debug, Clone)]
pub struct PairQr {
    pub payload: PairingPayload,
    /// `mmux://pair?p=…`: what the QR encodes.
    pub uri: String,
    /// Earliest token expiry (unix ms): when the QR stops working.
    pub expires_ms: u64,
    /// Hosts that could not issue a token: (host, reason).
    pub failed: Vec<(String, String)>,
}

/// Tokens from every host in `hosts` (concurrently) → one payload. `addrs`
/// (host:port) replaces each host's addresses (tests, loopback). Fails only
/// if no host issued a token.
pub async fn pair_qr(reg: &Registry, hosts: &[String], label: &str, ttl: Duration, addrs: &[String], ui: &Ui) -> Result<PairQr, String> {
    let label = if label.trim().is_empty() { "phone" } else { label.trim() };
    let results = futures::future::join_all(hosts.iter().map(|h| async move { (h.clone(), create_pair_token(reg, h, label, ttl, ui).await) })).await;
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for (h, r) in results {
        match r {
            Ok(t) => {
                let mut ph = pair_host(&t, &display_name(reg, &h));
                if !addrs.is_empty() {
                    ph.endpoint.addr = addrs.to_vec();
                }
                ok.push(ph);
            }
            Err(f) => failed.push((h, f.to_string())),
        }
    }
    if ok.is_empty() {
        let why = failed.iter().map(|(h, e)| format!("{h}: {e}")).collect::<Vec<_>>().join("; ");
        return Err(if why.is_empty() { "no host to pair with".into() } else { why });
    }
    let payload = PairingPayload::new(Some(label), ok);
    payload.validate().map_err(|e| e.to_string())?;
    let expires_ms = payload.hosts.iter().map(|h| h.exp).min().unwrap_or(0);
    Ok(PairQr { uri: payload.to_uri(), payload, expires_ms, failed })
}

/// The name the phone lists: "local" means nothing there, use the machine's name.
fn display_name(reg: &Registry, host: &str) -> String {
    if host == "local" || reg.host(host).connect == "local" {
        if let Some(h) = hostname() {
            return h.trim_end_matches(".local").to_owned();
        }
    }
    host.to_owned()
}

fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: buf is valid for its length; gethostname NUL-terminates on success.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return None;
    }
    let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..n]).into_owned();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_to_qr_entry() {
        let t = PairToken {
            token: "A".repeat(43),
            host: "atlas".into(),
            label: "iPhone".into(),
            daemon_fp: format!("sha256:{}", "ab".repeat(32)),
            addrs: vec!["100.101.1.2:7787".into(), "[fd7a:115c:a1e0::2]:7787".into()],
            dns_name: Some("atlas.tail1.ts.net.".into()),
            port: 7787,
            expires_ms: 1_800_000_000_000,
        };
        let h = pair_host(&t, "atlas");
        assert_eq!(h.endpoint.addr, ["atlas.tail1.ts.net:7787", "100.101.1.2:7787", "[fd7a:115c:a1e0::2]:7787"]);
        assert_eq!(h.exp, t.expires_ms);
        let p = PairingPayload::new(Some("iPhone"), vec![h]);
        assert_eq!(PairingPayload::parse(&p.to_uri()).unwrap(), p);
    }
}
