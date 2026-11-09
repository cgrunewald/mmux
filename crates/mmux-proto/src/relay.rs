//! Relay + bus wire types (docs/relay.html "Wire additions"; harness/CONTRACTS.md
//! "Wire protocol").
//!
//! ```text
//!  process / hook / plugin on atlas            the Mac relay                 forge
//!  bus.publish ──► mmuxd(atlas) ══ bus.outbound ══► Relay ══ bus.deliver ══► mmuxd(forge) ──► sinks, listeners
//!                       ▲                              │  (from := "atlas", ACL)        │
//!                       └════════ bus.reply / bus.ack ═┘◄═══════ reply ═════════════════┘
//! ```
//!
//! - Topics are dotted: 1..=8 segments of `[a-z0-9_-]{1,32}`, ≤ [`MAX_TOPIC_LEN`].
//! - Patterns: literal segments, `*` (exactly one segment), a final `**` (one or
//!   more remaining segments). See [`topic_matches`], [`pattern_specificity`].
//! - Hook / plugin bundles are content-addressed with [`bundle_sha256`].
//!
//! mmux-proto has no sha2 dependency, so [`bundle_sha256`] uses the small
//! FIPS 180-4 SHA-256 in [`sha256`] (tested against the standard vectors).

use serde::{Deserialize, Serialize};

use crate::{channel::ChannelId, error::RpcError, value::Value};

// ---------------------------------------------------------------- limits

/// Max msgpack-encoded size of `BusMsg.data`.
pub const MAX_BUS_DATA: usize = 256 * 1024;
/// Max topic length (bytes).
pub const MAX_TOPIC_LEN: usize = 128;
/// Max topic segments.
pub const MAX_TOPIC_SEGMENTS: usize = 8;
/// Max length of one topic segment.
pub const MAX_SEGMENT_LEN: usize = 32;
/// The relay drops messages whose `hops` would exceed this.
pub const MAX_HOPS: u8 = 4;
/// Default TTL of durable messages.
pub const DEFAULT_TTL_MS: u64 = 3_600_000;
/// Default wait for a request's reply.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
/// Non-durable signals give up after this.
pub const SIGNAL_TTL_MS: u64 = 30_000;
/// `hook.install` payload cap (sum of file bytes).
pub const MAX_BUNDLE_BYTES: usize = 768 * 1024;
/// Receiver dedupe window (message ids).
pub const SEEN_IDS: usize = 4096;
/// `bus.publish` rate per daemon connection (messages per second) …
pub const PUBLISH_RATE: u32 = 50;
/// … and burst.
pub const PUBLISH_BURST: u32 = 200;

// ------------------------------------------------------ topics / patterns

fn segment_valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_SEGMENT_LEN && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A publishable topic: 1..=8 segments of `[a-z0-9_-]{1,32}` joined by `.`, ≤ 128 bytes.
pub fn topic_valid(t: &str) -> bool {
    if t.is_empty() || t.len() > MAX_TOPIC_LEN {
        return false;
    }
    let mut n = 0;
    for s in t.split('.') {
        n += 1;
        if n > MAX_TOPIC_SEGMENTS || !segment_valid(s) {
            return false;
        }
    }
    true
}

/// A subscribable pattern: like a topic, but a segment may be `*`, and the last
/// segment may be `**`.
pub fn pattern_valid(p: &str) -> bool {
    if p.is_empty() || p.len() > MAX_TOPIC_LEN {
        return false;
    }
    let segs: Vec<&str> = p.split('.').collect();
    if segs.len() > MAX_TOPIC_SEGMENTS {
        return false;
    }
    let last = segs.len() - 1;
    segs.iter().enumerate().all(|(i, s)| *s == "*" || (*s == "**" && i == last) || segment_valid(s))
}

/// Does `pattern` match `topic`? Segments: literal, `*` = exactly one segment,
/// final `**` = one or more remaining segments. `deploy.*` matches
/// `deploy.done`, not `deploy.a.b`; `deploy.**` matches both (not `deploy`);
/// `*` matches any one-segment topic. A `**` that is not last never matches.
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    let mut ps = pattern.split('.').peekable();
    let mut ts = topic.split('.');
    while let Some(p) = ps.next() {
        if p == "**" {
            // one or more remaining segments, and only as the last pattern segment
            return ps.peek().is_none() && ts.next().is_some();
        }
        match ts.next() {
            Some(t) if p == "*" || p == t => {}
            _ => return false,
        }
    }
    ts.next().is_none()
}

/// `(literal segments, total segments)`: higher wins when several request
/// handlers match one topic (`db.migrate` beats `db.*` beats `db.**`).
pub fn pattern_specificity(p: &str) -> (u32, u32) {
    let mut lit = 0;
    let mut total = 0;
    for s in p.split('.') {
        total += 1;
        if s != "*" && s != "**" {
            lit += 1;
        }
    }
    (lit, total)
}

// ----------------------------------------------------------------- types

/// Signal (fire-and-forget) or request (exactly one reply).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusKind {
    #[default]
    Signal,
    Request,
}

/// One bus message as it travels origin → relay → target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BusMsg {
    /// ULID string, minted by the origin daemon.
    pub id: String,
    pub topic: String,
    pub kind: BusKind,
    /// The relay overwrites this with the arrival node's name.
    pub from: String,
    /// `None` = broadcast (signals only); requests need `Some`.
    pub to: Option<String>,
    /// msgpack value; JSON-compatible.
    pub data: Value,
    /// Signals only.
    pub durable: bool,
    /// 0 → default ([`DEFAULT_TTL_MS`] durable, [`SIGNAL_TTL_MS`] else, the request timeout for requests).
    pub ttl_ms: u64,
    /// Unix ms at the origin.
    pub sent_ms: u64,
    /// The relay increments this on each delivery.
    pub hops: u8,
    /// The origin already dispatched this copy to its own listeners, so the
    /// relay must not deliver it back to the origin (no echo). Set only by the
    /// daemon's `agent.state` copy toward `mac`; every other message, including
    /// `mmux signal X --to mac` on the Mac's own daemon, is delivered back as
    /// usual. Omitted on the wire when false (old peers read it as false).
    #[serde(skip_serializing_if = "is_false")]
    pub local_done: bool,
    /// Fleet app this message belongs to (CONTRACTS §6.1); `""` = not an app
    /// message. Set by the origin daemon from the app socket identity, never
    /// from params. Omitted when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// Idempotency key, ≤ 64 B `[A-Za-z0-9._:-]`; `""` = none. Omitted when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// `"ed25519:<base64 std, no pad>"` by the `from` machine; `""` = unsigned
    /// (legacy relay-mac only). Omitted when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sig: String,
    /// Hubs + gateways traversed, appended by each; a hub/gateway seeing itself
    /// drops the message (reason `loop`). Not signed. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route: Vec<String>,
    /// Placement version the origin resolved a role target with; 0 = n/a.
    /// Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub pv: u64,
}

fn is_false(b: &bool) -> bool { !*b }

fn is_zero(n: &u64) -> bool { *n == 0 }

impl Default for BusMsg {
    fn default() -> Self {
        Self {
            id: String::new(),
            topic: String::new(),
            kind: BusKind::Signal,
            from: String::new(),
            to: None,
            data: Value::Nil,
            durable: false,
            ttl_ms: 0,
            sent_ms: 0,
            hops: 0,
            local_done: false,
            app: String::new(),
            key: String::new(),
            sig: String::new(),
            route: Vec::new(),
            pv: 0,
        }
    }
}

impl BusMsg {
    /// `ttl_ms`, or the default for this kind of message when 0.
    pub fn effective_ttl_ms(&self) -> u64 {
        match (self.ttl_ms, self.kind, self.durable) {
            (t, _, _) if t > 0 => t,
            (_, BusKind::Request, _) => DEFAULT_REQUEST_TIMEOUT_MS,
            (_, BusKind::Signal, true) => DEFAULT_TTL_MS,
            (_, BusKind::Signal, false) => SIGNAL_TTL_MS,
        }
    }
}

/// `bus.publish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BusPublishParams {
    pub topic: String,
    pub kind: BusKind,
    pub to: Option<String>,
    pub data: Value,
    pub durable: bool,
    pub ttl_ms: u64,
    /// Requests: how long to wait for the reply; 0 → [`DEFAULT_REQUEST_TIMEOUT_MS`].
    pub timeout_ms: u64,
    /// Causality: the `hops` of the message being handled when this one is
    /// published (hooks: `$MMUX_BUS_HOPS`; SDKs pass it inside a handler), so
    /// a hook or plugin that republishes cannot loop forever. 0 = a fresh
    /// message (old clients omit it). `> MAX_HOPS` → `InvalidParams`.
    pub hops: u8,
    /// Copied to [`BusMsg::local_done`]: the publisher already dispatched this
    /// signal locally, so the relay skips the origin. Omitted when false.
    #[serde(skip_serializing_if = "is_false")]
    pub local_done: bool,
    /// Idempotency key copied to [`BusMsg::key`] (CONTRACTS §6.4); `""` = none.
    /// Omitted when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
}

impl Default for BusPublishParams {
    fn default() -> Self {
        Self {
            topic: String::new(),
            kind: BusKind::Signal,
            to: None,
            data: Value::Nil,
            durable: false,
            ttl_ms: 0,
            timeout_ms: 0,
            hops: 0,
            local_done: false,
            key: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusPublishResult {
    pub id: String,
    /// Durable message kept in the origin's queue (no relay attached).
    pub queued: bool,
    /// Requests: the reply.
    pub reply: Option<Value>,
}

/// `bus.deliver` (relay → target daemon).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusDeliverParams {
    pub msg: BusMsg,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusDeliverResult {
    /// Sinks + listeners the message was handed to.
    pub handlers: u32,
    /// Already seen (dedupe by id): nothing was run.
    pub duplicate: bool,
    /// Requests: the serving sink's reply.
    pub reply: Option<Value>,
}

/// `bus.reply` (relay → origin daemon): completes a waiting request.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusReplyParams {
    pub id: String,
    pub ok: Option<Value>,
    pub err: Option<RpcError>,
}

/// `bus.ack` (relay → origin daemon): durable ids done; drop them from the queue.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusAckParams {
    pub ids: Vec<String>,
}

/// `bus.listen`: replaces this connection's pattern set; `[]` = stop.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusListenParams {
    pub patterns: Vec<String>,
}

/// `relay.attach`: this connection becomes the daemon's relay (last wins).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayAttachParams {
    /// The relay's own name, e.g. `mac`.
    pub relay: String,
    /// This daemon's node name as the relay knows it.
    pub node: String,
    /// The fabric this attachment serves (CONTRACTS §6.1); `""` = the legacy
    /// single relay, fabric `"default"`. Omitted when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fabric: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayAttachResult {
    /// Durable messages waiting in the queue (emitted as `bus.outbound` next).
    pub queued: u32,
}

/// `relay.listen`: bind `127.0.0.1:port` on this node for a bridge.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayListenParams {
    pub id: String,
    /// 0 = any free port.
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayListenResult {
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayUnlistenParams {
    pub id: String,
}

/// One file of a hook / plugin bundle.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleFile {
    /// Relative, no `..`, no leading `/`.
    pub path: String,
    pub mode: u32,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleKind {
    #[default]
    Hook,
    Plugin,
}

/// `hook.install`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookInstallParams {
    pub name: String,
    pub kind: BundleKind,
    /// [`bundle_sha256`] of `files`.
    pub sha256: String,
    pub files: Vec<BundleFile>,
}

/// An installed bundle (`hook.install` result, `hook.list` entry).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookInfo {
    pub name: String,
    pub kind: BundleKind,
    pub sha256: String,
    /// Signal patterns.
    pub on: Vec<String>,
    /// Request patterns.
    pub serve: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookListResult {
    pub hooks: Vec<HookInfo>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookRemoveParams {
    pub name: String,
}

// ---------------------------------------------------------------- events

/// `relay.accepted`: a bridge listener accepted a TCP connection; `channel`
/// (a PORTFWD channel on the relay connection) is already open daemon-side.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayAccepted {
    /// The `relay.listen` id.
    pub listener: String,
    pub channel: ChannelId,
    /// The local port that accepted.
    pub port: u16,
}

/// `relay.detached`: another connection attached as the relay.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayDetached {
    /// The new relay's name.
    pub by: String,
}

// ---------------------------------------------------------------- bundles

/// Content hash of a bundle (lowercase hex SHA-256). Files are sorted by
/// path; each contributes `path \0 mode(decimal) \0 len(decimal) \0 bytes`.
pub fn bundle_sha256(files: &[BundleFile]) -> String {
    let mut sorted: Vec<&BundleFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = sha256::Sha256::new();
    for f in sorted {
        h.update(f.path.as_bytes());
        h.update(b"\0");
        h.update(f.mode.to_string().as_bytes());
        h.update(b"\0");
        h.update(f.bytes.len().to_string().as_bytes());
        h.update(b"\0");
        h.update(&f.bytes);
    }
    h.finish().iter().map(|b| format!("{b:02x}")).collect()
}

/// Minimal streaming SHA-256 (FIPS 180-4).
pub mod sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    const H0: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

    pub struct Sha256 {
        h: [u32; 8],
        buf: [u8; 64],
        len: usize,
        total: u64,
    }

    impl Default for Sha256 {
        fn default() -> Self { Self::new() }
    }

    impl Sha256 {
        pub fn new() -> Self { Self { h: H0, buf: [0; 64], len: 0, total: 0 } }

        pub fn update(&mut self, mut data: &[u8]) {
            self.total = self.total.wrapping_add(data.len() as u64);
            while !data.is_empty() {
                let n = (64 - self.len).min(data.len());
                self.buf[self.len..self.len + n].copy_from_slice(&data[..n]);
                self.len += n;
                data = &data[n..];
                if self.len == 64 {
                    let block = self.buf;
                    self.block(&block);
                    self.len = 0;
                }
            }
        }

        pub fn finish(mut self) -> [u8; 32] {
            let bits = self.total.wrapping_mul(8);
            self.update(&[0x80]);
            while self.len != 56 {
                self.update(&[0]);
            }
            self.update(&bits.to_be_bytes());
            let mut out = [0u8; 32];
            for (i, w) in self.h.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
            }
            out
        }

        #[allow(clippy::needless_range_loop)]
        fn block(&mut self, b: &[u8; 64]) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            }
            let [mut a, mut b_, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b_) ^ (a & c) ^ (b_ & c);
                let t2 = s0.wrapping_add(maj);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b_;
                b_ = a;
                a = t1.wrapping_add(t2);
            }
            for (x, y) in self.h.iter_mut().zip([a, b_, c, d, e, f, g, h]) {
                *x = x.wrapping_add(y);
            }
        }
    }

    /// One-shot digest.
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(data);
        h.finish()
    }
}
