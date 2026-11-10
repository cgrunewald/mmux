//! QR pairing: one-time tokens a new device (a phone) trades for a pin.
//!
//! 1. The Mac asks the host (over ssh: `mmuxd quic-provision --pair-token`)
//!    for a token: 32 random bytes, shown once; only `sha256(token)` is
//!    stored, in `<quic dir>/pair_tokens` (0600), with a label and an expiry.
//! 2. The phone connects over QUIC with its own (unpaired) client cert. While
//!    an unexpired token exists the daemon admits unpaired certs into a
//!    restricted pre-auth state whose only allowed request is
//!    [`PAIR_CLAIM`] ([`PairClaimParams`]).
//! 3. A valid, unexpired, unused token pins the cert's fingerprint in
//!    `authorized_clients` with the token's label, consumes the token, and
//!    the same connection carries on as authorized (`hello` next).
//!
//! No private key is in the QR: the phone keeps its own.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::identity::{ensure_private_dir, write_private, AuthorizedClients, Fingerprint};

/// The pre-auth request's method name.
pub const PAIR_CLAIM: &str = "pair.claim";
/// Default token lifetime.
pub const DEFAULT_TTL: Duration = Duration::from_secs(600);
/// Longest allowed token lifetime.
pub const MAX_TTL: Duration = Duration::from_secs(24 * 3600);

/// `pair.claim` params (MessagePack map, like every request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PairClaimParams {
    /// The token from the QR code (base64url).
    pub token: String,
    /// The device's own name (e.g. "Calvin's iPhone"); kept beside the token's label.
    pub label: String,
}

/// `pair.claim` result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PairClaimResult {
    /// The claiming cert's fingerprint, now pinned.
    pub fingerprint: String,
    /// The token's label (what `mmux quic clients` shows).
    pub label: String,
    pub paired_at_ms: u64,
}

pub fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// One stored token (hash only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenEntry {
    /// sha256 of the token bytes as given (the base64url string), hex.
    pub hash: String,
    pub label: String,
    pub created_ms: u64,
    pub expires_ms: u64,
    /// What a claim grants; only "client" (a full client pin) today.
    #[serde(default = "client_scope")]
    pub scope: String,
}

fn client_scope() -> String { "client".into() }

/// Why a claim failed. The wire message is the same for all of them (no oracle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    /// No stored token matches.
    Invalid,
    Expired,
    Io,
}

impl ClaimError {
    pub fn outcome(&self) -> &'static str {
        match self {
            ClaimError::Invalid => "invalid",
            ClaimError::Expired => "expired",
            ClaimError::Io => "io-error",
        }
    }
}

/// Wire message of a failed claim.
pub const CLAIM_REFUSED: &str = "pair.claim: invalid, expired or already used token";
/// Wire message for any other request from an unpaired certificate.
pub const NOT_PAIRED: &str = "client certificate not authorized: the first request must be pair.claim";
/// Wire message once a source is rate limited.
pub const TOO_MANY: &str = "too many pairing attempts; try again later";

fn hash(token: &str) -> [u8; 32] { Sha256::digest(token.trim().as_bytes()).into() }

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

fn unhex(s: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if s.len() != 64 {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Constant-time equality (no early exit on the first differing byte).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    std::hint::black_box(d) == 0
}

/// The token store, `<dir>/pair_tokens` (JSON, 0600).
pub struct PairTokens;

impl PairTokens {
    pub fn path(dir: &Path) -> PathBuf { dir.join("pair_tokens") }

    fn load(path: &Path) -> io::Result<Vec<TokenEntry>> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b).unwrap_or_default()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn save(path: &Path, v: &[TokenEntry]) -> io::Result<()> { write_private(path, &serde_json::to_vec(v).unwrap_or_default()) }

    /// `flock` the store for a read-modify-write (claims race each other).
    fn locked<T>(dir: &Path, f: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
        use std::os::fd::AsRawFd;
        ensure_private_dir(dir)?;
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("pair_tokens.lock"))?;
        // SAFETY: a valid fd for the file's lifetime; released on close.
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
        f(&Self::path(dir))
    }

    /// A new token for `label`, valid for `ttl` (clamped to [`MAX_TTL`]).
    /// Returns the token itself; only its hash is kept. Expired entries are pruned.
    pub fn create(dir: &Path, label: &str, ttl: Duration, scope: &str) -> io::Result<(String, TokenEntry)> {
        let mut raw = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut raw).map_err(|_| io::Error::other("no system randomness"))?;
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let now = now_ms();
        let ttl = ttl.min(MAX_TTL);
        let e = TokenEntry { hash: hex(&hash(&token)), label: label.trim().to_owned(), created_ms: now, expires_ms: now + ttl.as_millis() as u64, scope: if scope.is_empty() { client_scope() } else { scope.to_owned() } };
        Self::locked(dir, |p| {
            let mut v = Self::load(p)?;
            v.retain(|x| x.expires_ms > now);
            v.push(e.clone());
            Self::save(p, &v)
        })?;
        Ok((token, e))
    }

    /// Any unexpired token? (Gates admitting unpaired certs at all.)
    pub fn any_live(dir: &Path) -> bool {
        let now = now_ms();
        Self::load(&Self::path(dir)).map(|v| v.iter().any(|e| e.expires_ms > now)).unwrap_or(false)
    }

    /// Consume `token`: on success the entry is removed (single use).
    /// Every stored hash is compared in constant time.
    pub fn consume(dir: &Path, token: &str) -> Result<TokenEntry, ClaimError> {
        let want = hash(token);
        let now = now_ms();
        Self::locked(dir, |p| {
            let mut v = Self::load(p)?;
            let mut hit = None;
            for (i, e) in v.iter().enumerate() {
                if unhex(&e.hash).is_some_and(|h| ct_eq(&h, &want)) {
                    hit = Some(i);
                }
            }
            let r = match hit {
                None => Err(ClaimError::Invalid),
                Some(i) if v[i].expires_ms <= now => Err(ClaimError::Expired),
                Some(i) => Ok(v[i].clone()),
            };
            let before = v.len();
            v.retain(|x| x.expires_ms > now && r.as_ref().map_or(true, |hit| hit.hash != x.hash));
            if v.len() != before {
                Self::save(p, &v)?;
            }
            Ok(r)
        })
        .map_err(|_| ClaimError::Io)?
    }

    /// Claim: consume `token` and pin `fp` with the token's label (and the
    /// device's own name in the client metadata).
    pub fn claim(dir: &Path, token: &str, fp: Fingerprint, device: &str) -> Result<PairClaimResult, ClaimError> {
        let e = Self::consume(dir, token)?;
        AuthorizedClients::authorize(&AuthorizedClients::path(dir), fp, &e.label).map_err(|_| ClaimError::Io)?;
        let at = now_ms();
        ClientMeta::update(dir, |m| {
            let c = m.entry(fp.to_string()).or_default();
            c.paired_at_ms = Some(at);
            c.via = Some("pair-token".into());
            c.device = Some(device.trim().to_owned()).filter(|d| !d.is_empty());
        });
        Ok(PairClaimResult { fingerprint: fp.to_string(), label: e.label, paired_at_ms: at })
    }
}

/// Per-client metadata beside `authorized_clients` (`clients.json`): when it
/// was paired, how, and when it was last seen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientInfo {
    pub paired_at_ms: Option<u64>,
    pub last_seen_ms: Option<u64>,
    pub via: Option<String>,
    pub device: Option<String>,
}

pub struct ClientMeta;

impl ClientMeta {
    pub fn path(dir: &Path) -> PathBuf { dir.join("clients.json") }

    pub fn load(dir: &Path) -> BTreeMap<String, ClientInfo> { std::fs::read(Self::path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }

    /// Read-modify-write (best effort: metadata only).
    pub fn update(dir: &Path, f: impl FnOnce(&mut BTreeMap<String, ClientInfo>)) {
        let r = PairTokens::locked(dir, |_| {
            let mut m = Self::load(dir);
            f(&mut m);
            write_private(&Self::path(dir), &serde_json::to_vec_pretty(&m).unwrap_or_default())
        });
        if let Err(e) = r {
            tracing::debug!(err = %e, "clients.json not written");
        }
    }

    /// Record a connection (at most one write per client per minute).
    pub fn seen(dir: &Path, fp: &Fingerprint) {
        let now = now_ms();
        if Self::load(dir).get(&fp.to_string()).and_then(|c| c.last_seen_ms).is_some_and(|t| now.saturating_sub(t) < 60_000) {
            return;
        }
        Self::update(dir, |m| m.entry(fp.to_string()).or_default().last_seen_ms = Some(now));
    }
}

/// Per-source limiter for failed claims: `max` failures per `window`, then
/// that source's unpaired connections are dropped until the window passes.
#[derive(Debug)]
pub struct ClaimLimiter {
    max: usize,
    window: Duration,
    fails: std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, Vec<std::time::Instant>>>,
}

impl ClaimLimiter {
    pub fn new(max: usize, window: Duration) -> Self { Self { max, window, fails: Default::default() } }

    fn prune(&self, ip: std::net::IpAddr) -> usize {
        let mut m = self.fails.lock().unwrap();
        let w = self.window;
        let v = m.entry(ip).or_default();
        v.retain(|t| t.elapsed() < w);
        let n = v.len();
        if n == 0 {
            m.remove(&ip);
        }
        n
    }

    pub fn limited(&self, ip: std::net::IpAddr) -> bool { self.prune(ip) >= self.max }

    pub fn fail(&self, ip: std::net::IpAddr) { self.fails.lock().unwrap().entry(ip).or_default().push(std::time::Instant::now()); }
}

impl Default for ClaimLimiter {
    fn default() -> Self { Self::new(5, Duration::from_secs(60)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_single_use_hashed_and_expire() {
        let d = tempfile::tempdir().unwrap();
        assert!(!PairTokens::any_live(d.path()));
        let (t, e) = PairTokens::create(d.path(), "iphone", DEFAULT_TTL, "").unwrap();
        assert_eq!(t.len(), 43);
        let stored = std::fs::read_to_string(PairTokens::path(d.path())).unwrap();
        assert!(!stored.contains(&t), "the token itself is never stored");
        assert!(stored.contains(&e.hash));
        assert!(PairTokens::any_live(d.path()));
        assert_eq!(PairTokens::consume(d.path(), "nope"), Err(ClaimError::Invalid));
        assert_eq!(PairTokens::consume(d.path(), &t).unwrap().label, "iphone");
        assert_eq!(PairTokens::consume(d.path(), &t), Err(ClaimError::Invalid), "single use");
        let (t2, _) = PairTokens::create(d.path(), "old", Duration::ZERO, "").unwrap();
        assert_eq!(PairTokens::consume(d.path(), &t2), Err(ClaimError::Expired));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(PairTokens::path(d.path())).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"ab", b"abc"));
    }

    #[test]
    fn limiter_counts_failures_per_source() {
        let l = ClaimLimiter::new(2, Duration::from_secs(60));
        let a = "100.64.0.1".parse().unwrap();
        let b = "100.64.0.2".parse().unwrap();
        l.fail(a);
        assert!(!l.limited(a));
        l.fail(a);
        assert!(l.limited(a) && !l.limited(b));
    }
}
