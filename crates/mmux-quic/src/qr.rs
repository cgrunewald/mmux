//! Phone pairing QR (docs/mobile.md; the `pair.claim` wire types are in
//! the sibling daemon-side pairing module): the QR payload the Mac app's "Pair a
//! phone…" sheet and `mmux pair --qr` show, and `mmux-client` scans.
//!
//! ```text
//! mmux://pair?p=<base64url(JSON)>
//!   {"v":1,"label":"iPhone",
//!    "hosts":[{"name":"atlas","addr":["atlas.tail1.ts.net:7787","100.101.1.2:7787"],
//!              "fp":["sha256:…daemon cert"],"token":"<one-time>","exp":1765400000000}, …]}
//! ```
//!
//! [`PairingPayload::parse`] also takes a single host's token URI as `mmux
//! quic pair-token` prints it (`mmux://pair?v=1&host=…&fp=…&addr=…&token=…&exp=…`).
//!
//! Scan and done: the phone makes its own key on the device, dials each host
//! over the tailnet presenting its certificate, and claims the host's
//! one-time token (`pair.claim{token,label}`); the daemon then trusts that
//! certificate and the connection carries on.
//!
//! - No private key and no long-lived secret: tokens are single use and
//!   expire (`exp`, unix ms; 10 minutes). A QR photographed later is
//!   useless; one used by someone else first fails for the phone, visibly.
//! - The phone pins each daemon's certificate fingerprint (`fp`): a token
//!   is only ever sent to the daemon that issued it.
//! - `v` is checked first: a newer layout fails as "update the app".

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::identity::Fingerprint;

/// Current payload version.
pub const VERSION: u32 = 1;
/// URI prefix of the QR payload.
pub const URI_PREFIX: &str = "mmux://pair?p=";
/// Largest payload accepted (QR codes hold < 3 KB anyway).
pub const MAX_LEN: usize = 4096;
/// Most hosts one QR may carry.
pub const MAX_HOSTS: usize = 16;
/// Pairing token lifetime the issuers use.
pub const TOKEN_TTL_SECS: u64 = 600;

/// Where a host is and who it is: what the phone keeps after pairing and
/// hands to `Connection::connect`. Public data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEndpoint {
    /// Display name (`[hosts.<name>]` on the Mac).
    pub name: String,
    /// `host:port` candidates, best first: MagicDNS name, then Tailscale IPs.
    pub addr: Vec<String>,
    /// Daemon certificate fingerprints (`sha256:<hex>`), first = current.
    pub fp: Vec<String>,
}

/// One host in a pairing QR: its endpoint and a one-time claim token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairHost {
    #[serde(flatten)]
    pub endpoint: HostEndpoint,
    /// One-time pairing token (base64url), from the host's daemon.
    pub token: String,
    /// Token expiry, unix ms.
    pub exp: u64,
}

/// What the QR carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPayload {
    /// Format version ([`VERSION`]).
    pub v: u32,
    /// Suggested device label for `authorized_clients` ("iPhone"); the phone may override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub hosts: Vec<PairHost>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error("not an mmux pairing code (want {URI_PREFIX}… or its JSON)")]
    NotPairing,
    #[error("pairing payload too large ({0} bytes, max {MAX_LEN})")]
    TooLarge(usize),
    #[error("pairing payload is not valid: {0}")]
    Malformed(String),
    #[error("pairing payload version {0} is newer than this app understands (max {VERSION}): update the app")]
    UnsupportedVersion(u32),
    #[error("pairing payload names no host")]
    NoHosts,
    #[error("pairing payload names {0} hosts (max {MAX_HOSTS})")]
    TooManyHosts(usize),
    #[error("{0}: no daemon fingerprint")]
    NoFingerprint(String),
    #[error("{0}: fingerprint {1:?} is not sha256:<64 hex>")]
    BadFingerprint(String, String),
    #[error("{0}: no address to dial")]
    NoAddress(String),
    #[error("{0}: address {1:?} is not host:port")]
    BadAddress(String, String),
    #[error("{0}: pairing token is missing or malformed")]
    BadToken(String),
    #[error("{0}: host name is empty or too long")]
    BadName(String),
}

/// Version probe: parse `v` before the rest so a newer layout fails as
/// [`PairingError::UnsupportedVersion`], not as a shape error.
#[derive(Deserialize)]
struct VersionOnly {
    v: Option<u32>,
}

impl HostEndpoint {
    pub fn new(name: &str, fps: &[Fingerprint], addrs: &[String]) -> Self {
        Self { name: name.to_owned(), fp: fps.iter().map(|f| f.to_string()).collect(), addr: addrs.to_vec() }
    }

    pub fn validate(&self) -> Result<(), PairingError> {
        let n = || self.name.clone();
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err(PairingError::BadName(n()));
        }
        if self.fp.is_empty() {
            return Err(PairingError::NoFingerprint(n()));
        }
        for f in &self.fp {
            // strict here: sha256:<hex> only (the blob and colon forms are for humans typing)
            let hex = f.strip_prefix("sha256:").ok_or_else(|| PairingError::BadFingerprint(n(), f.clone()))?;
            if hex.len() != 64 || f.parse::<Fingerprint>().is_err() {
                return Err(PairingError::BadFingerprint(n(), f.clone()));
            }
        }
        if self.addr.is_empty() {
            return Err(PairingError::NoAddress(n()));
        }
        for a in &self.addr {
            if !valid_addr(a) {
                return Err(PairingError::BadAddress(n(), a.clone()));
            }
        }
        Ok(())
    }

    /// Parsed fingerprints (validated by [`HostEndpoint::validate`]).
    pub fn fingerprints(&self) -> Vec<Fingerprint> { self.fp.iter().filter_map(|f| f.parse().ok()).collect() }

    /// Any address on the tailnet (Tailscale IP or MagicDNS name).
    pub fn on_tailnet(&self) -> bool { self.addr.iter().any(|a| is_tailnet_addr(a)) }

    pub fn to_json(&self) -> String { serde_json::to_string(self).expect("endpoint serializes") }

    pub fn from_json(s: &str) -> Result<Self, PairingError> {
        let e: Self = serde_json::from_str(s).map_err(|e| PairingError::Malformed(e.to_string()))?;
        e.validate()?;
        Ok(e)
    }
}

impl PairHost {
    pub fn is_expired(&self, now_ms: u64) -> bool { now_ms >= self.exp }
}

impl PairingPayload {
    pub fn new(label: Option<&str>, hosts: Vec<PairHost>) -> Self { Self { v: VERSION, label: label.map(str::to_owned), hosts } }

    /// Compact JSON (what the URI encodes).
    pub fn to_json(&self) -> String { serde_json::to_string(self).expect("pairing payload serializes") }

    /// `mmux://pair?p=<base64url JSON>`: what the QR code holds.
    pub fn to_uri(&self) -> String { format!("{URI_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.to_json())) }

    /// Parse a scanned QR: the URI, or the bare JSON (`mmux pair --qr --json`).
    /// Validates version, hosts, fingerprints, addresses and token shape
    /// (not expiry: the app tells "expired, regenerate on the Mac" apart).
    pub fn parse(s: &str) -> Result<Self, PairingError> {
        let s = s.trim();
        if s.len() > MAX_LEN {
            return Err(PairingError::TooLarge(s.len()));
        }
        if let Some(q) = s.strip_prefix("mmux://pair?").filter(|q| !q.starts_with("p=")) {
            return Self::parse_token_uri(q);
        }
        let json = if let Some(b64) = s.strip_prefix(URI_PREFIX) {
            let b64 = b64.split('&').next().unwrap_or("");
            let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(b64.trim_end_matches('='))
                .map_err(|e| PairingError::Malformed(format!("base64: {e}")))?;
            String::from_utf8(raw).map_err(|_| PairingError::Malformed("not UTF-8".into()))?
        } else if s.starts_with('{') {
            s.to_owned()
        } else {
            return Err(PairingError::NotPairing);
        };
        let v: VersionOnly = serde_json::from_str(&json).map_err(|e| PairingError::Malformed(e.to_string()))?;
        match v.v {
            None => return Err(PairingError::Malformed("missing \"v\"".into())),
            Some(VERSION) => {}
            Some(n) => return Err(PairingError::UnsupportedVersion(n)),
        }
        let p: PairingPayload = serde_json::from_str(&json).map_err(|e| PairingError::Malformed(e.to_string()))?;
        p.validate()?;
        Ok(p)
    }

    /// `v=1&host=<h>&label=<l>&fp=<fp>&addr=<a>[&addr=…][&dns=<name>]&port=<p>&token=<t>&exp=<ms>`
    /// (`PairToken::uri` on the daemon side: one host, values percent-encoded,
    /// unknown keys ignored; `dns` dials on `port`, else the first addr's).
    fn parse_token_uri(q: &str) -> Result<Self, PairingError> {
        let mut v = None;
        let (mut host, mut label, mut token, mut exp, mut dns) = (String::new(), None, String::new(), 0u64, None);
        let (mut fp, mut addr, mut port) = (Vec::new(), Vec::new(), None);
        for kv in q.split('&').filter(|kv| !kv.is_empty()) {
            let (k, val) = kv.split_once('=').unwrap_or((kv, ""));
            let val = percent_decode(val).ok_or_else(|| PairingError::Malformed(format!("bad escape in {k}")))?;
            match k {
                "v" => v = Some(val.parse::<u32>().map_err(|_| PairingError::Malformed("v".into()))?),
                "host" => host = val,
                "label" => label = Some(val),
                "fp" => fp.push(val),
                "addr" => addr.push(val),
                "dns" => dns = Some(val),
                "port" => port = Some(val),
                "token" => token = val,
                "exp" => exp = val.parse().map_err(|_| PairingError::Malformed("exp".into()))?,
                _ => {}
            }
        }
        match v {
            None => return Err(PairingError::Malformed("missing \"v\"".into())),
            Some(VERSION) => {}
            Some(n) => return Err(PairingError::UnsupportedVersion(n)),
        }
        if let Some(d) = dns {
            let port = port
                .or_else(|| addr.first().and_then(|a| a.rsplit_once(':')).map(|(_, p)| p.to_owned()))
                .unwrap_or_else(|| crate::DEFAULT_PORT.to_string());
            addr.insert(0, format!("{}:{port}", d.trim_end_matches('.')));
        }
        let p = Self::new(label.as_deref(), vec![PairHost { endpoint: HostEndpoint { name: host, addr, fp }, token, exp }]);
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<(), PairingError> {
        if self.v != VERSION {
            return Err(PairingError::UnsupportedVersion(self.v));
        }
        if self.hosts.is_empty() {
            return Err(PairingError::NoHosts);
        }
        if self.hosts.len() > MAX_HOSTS {
            return Err(PairingError::TooManyHosts(self.hosts.len()));
        }
        for h in &self.hosts {
            h.endpoint.validate()?;
            if !valid_token(&h.token) {
                return Err(PairingError::BadToken(h.endpoint.name.clone()));
            }
        }
        Ok(())
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// base64url, 16..=128 chars (the daemon issues 32 random bytes → 43 chars).
pub fn valid_token(t: &str) -> bool {
    (16..=128).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Tailscale's address space: CGNAT 100.64.0.0/10 and the ULA fd7a:115c:a1e0::/48.
pub fn is_tailnet_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => {
            let o = v.octets();
            o[0] == 100 && (64..128).contains(&o[1])
        }
        std::net::IpAddr::V6(v) => {
            let s = v.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// A pairing address on the tailnet: a Tailscale IP or a MagicDNS name (`*.ts.net`).
pub fn is_tailnet_addr(addr: &str) -> bool {
    let full = crate::net::with_default_port(addr);
    let host = full.rsplit_once(':').map(|(h, _)| h).unwrap_or(&full).trim_start_matches('[').trim_end_matches(']');
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => is_tailnet_ip(ip),
        Err(_) => host.trim_end_matches('.').to_ascii_lowercase().ends_with(".ts.net"),
    }
}

/// `host:port`, `[v6]:port`, or `host` (default port). No spaces, no scheme.
fn valid_addr(a: &str) -> bool {
    let a = a.trim();
    if a.is_empty() || a.len() > 255 || a.contains(char::is_whitespace) || a.contains('/') || a.contains('@') {
        return false;
    }
    let full = crate::net::with_default_port(a);
    match full.rsplit_once(':') {
        Some((h, p)) => !h.is_empty() && p.parse::<u16>().is_ok_and(|p| p != 0),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;

    fn fp() -> Fingerprint { Identity::generate("t").unwrap().fingerprint() }
    const TOK: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn host(name: &str, addr: &[&str]) -> PairHost {
        PairHost { endpoint: HostEndpoint::new(name, &[fp()], &addr.iter().map(|a| a.to_string()).collect::<Vec<_>>()), token: TOK.into(), exp: 1_800_000_000_000 }
    }

    #[test]
    fn roundtrip_uri_and_json() {
        let p = PairingPayload::new(Some("iPhone"), vec![host("atlas", &["atlas.tail1.ts.net:7787", "100.101.1.2:7787"]), host("box", &["100.101.1.3"])]);
        let uri = p.to_uri();
        assert!(uri.starts_with(URI_PREFIX) && !uri[URI_PREFIX.len()..].contains(['=', '+', '/']), "{uri}");
        assert_eq!(PairingPayload::parse(&uri).unwrap(), p);
        assert_eq!(PairingPayload::parse(&p.to_json()).unwrap(), p);
        assert_eq!(PairingPayload::parse(&format!("  {uri}\n")).unwrap(), p, "whitespace from a scanner");
        assert!(p.to_json().contains(r#""name":"atlas","addr":["#), "flat host objects: {}", p.to_json());
        assert!(uri.len() < 1200, "two hosts fit a small QR: {}", uri.len());
        let e = &p.hosts[0].endpoint;
        assert_eq!(HostEndpoint::from_json(&e.to_json()).unwrap(), *e);
        assert!(e.on_tailnet());
        assert!(p.hosts[0].is_expired(1_800_000_000_000) && !p.hosts[0].is_expired(1_799_999_999_999));
    }

    #[test]
    fn single_host_token_uri() {
        let f = fp().to_string();
        let uri = format!("mmux://pair?v=1&host=atlas&label=Calvin%27s%20iPhone&fp={}&addr=100.101.1.2:7787&addr=%5Bfd7a:115c:a1e0::2%5D:7787&dns=atlas.tail1.ts.net&port=7787&future=ignored&token={TOK}&exp=1800000000000", f.replace(':', "%3A"));
        let p = PairingPayload::parse(&uri).unwrap();
        assert_eq!(p.label.as_deref(), Some("Calvin's iPhone"));
        let h = &p.hosts[0];
        assert_eq!((h.endpoint.name.as_str(), h.endpoint.fp.clone(), h.token.as_str(), h.exp), ("atlas", vec![f.clone()], TOK, 1_800_000_000_000));
        assert_eq!(h.endpoint.addr, ["atlas.tail1.ts.net:7787", "100.101.1.2:7787", "[fd7a:115c:a1e0::2]:7787"]);
        assert_eq!(PairingPayload::parse("mmux://pair?v=2&host=x"), Err(PairingError::UnsupportedVersion(2)));
        assert_eq!(PairingPayload::parse(&format!("mmux://pair?v=1&host=a&fp={f}&addr=a:1&exp=1")), Err(PairingError::BadToken("a".into())));
        assert!(matches!(PairingPayload::parse("mmux://pair?v=1&host=%zz"), Err(PairingError::Malformed(_))));
    }

    #[test]
    fn rejects_bad_payloads() {
        let good = fp().to_string();
        let j = |s: &str| PairingPayload::parse(s);
        let one = |fp: &str, addr: &str, token: &str| format!(r#"{{"v":1,"hosts":[{{"name":"h","fp":[{fp}],"addr":[{addr}],"token":"{token}","exp":1}}]}}"#);
        let q = |s: &str| format!("\"{s}\"");
        assert_eq!(j("hello"), Err(PairingError::NotPairing));
        assert_eq!(j("https://example.com/?p=x"), Err(PairingError::NotPairing));
        assert!(matches!(j("mmux://pair?p=!!!"), Err(PairingError::Malformed(_))));
        assert!(matches!(j(r#"{"hosts":[]}"#), Err(PairingError::Malformed(_))));
        assert_eq!(j(r#"{"v":2,"totally":"different"}"#), Err(PairingError::UnsupportedVersion(2)), "version checked before shape");
        assert_eq!(j(r#"{"v":0,"hosts":[]}"#), Err(PairingError::UnsupportedVersion(0)));
        assert_eq!(j(r#"{"v":1,"hosts":[]}"#), Err(PairingError::NoHosts));
        assert_eq!(j(&one("", &q("a:1"), TOK)), Err(PairingError::NoFingerprint("h".into())));
        for bad in ["sha256:00", "deadbeef", &good[7..], &format!("{good}00"), &format!("sha256:{}", "z".repeat(64)), &fp().pairing_blob()] {
            assert_eq!(j(&one(&q(bad), &q("a:1"), TOK)), Err(PairingError::BadFingerprint("h".into(), bad.to_owned())), "{bad}");
        }
        assert_eq!(j(&one(&q(&good), "", TOK)), Err(PairingError::NoAddress("h".into())));
        for bad in ["", "a b:1", "a:0", "a:99999", "ssh://a:1", "me@a:1"] {
            assert_eq!(j(&one(&q(&good), &q(bad), TOK)), Err(PairingError::BadAddress("h".into(), bad.to_owned())), "{bad}");
        }
        for bad in ["", "short", "has space in it here!!", &"A".repeat(129), "AAAAAAAAAAAAAAAA+AAAAAAA"] {
            assert_eq!(j(&one(&q(&good), &q("a:1"), bad)), Err(PairingError::BadToken("h".into())), "{bad}");
        }
        assert!(matches!(j(&one(&q(&good), &q("a:1"), TOK).replace(r#""token""#, r#""tok""#)), Err(PairingError::Malformed(_))), "token is required");
        let many = PairingPayload::new(None, (0..=MAX_HOSTS).map(|i| host(&format!("h{i}"), &["a:1"])).collect());
        assert_eq!(many.validate(), Err(PairingError::TooManyHosts(MAX_HOSTS + 1)));
        assert!(matches!(j(&format!("{URI_PREFIX}{}", "A".repeat(MAX_LEN))), Err(PairingError::TooLarge(_))));
        // fine: bare host (default port), v6
        assert!(j(&one(&q(&good), r#""atlas","[fd7a::1]:7787","fd7a::2""#, TOK)).is_ok());
    }

    #[test]
    fn tailnet_addresses() {
        for a in ["100.64.0.1:7787", "100.127.255.254", "[fd7a:115c:a1e0::1]:7787", "fd7a:115c:a1e0:ab12::5", "mac.tail1234.ts.net:7787", "Box.Tail1234.TS.NET."] {
            assert!(is_tailnet_addr(a), "{a}");
        }
        for a in ["100.63.255.255:1", "100.128.0.1", "192.168.1.5:7787", "127.0.0.1:7787", "[fd7a:115c:a1e1::1]:1", "atlas.local:7787", "ts.net.example.com"] {
            assert!(!is_tailnet_addr(a), "{a}");
        }
    }

}
