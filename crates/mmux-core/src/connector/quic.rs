//! QUIC connector (design.html task H2, §7 Transport): straight to a daemon
//! running `mmuxd serve --quic` (or daemon.toml `[quic] listen`), no ssh.
//!
//! ```toml
//! [connectors.atlas-quic]
//! kind = "quic"
//! addr = "{target}:7787"          # default "{target}" (port 7787); {target}/{host.<key>} expand
//! fingerprint = "mmux-quic:v1:sha256:…"   # `mmuxd quic-pair` on the host
//! identity = "~/.config/mmux/quic"        # optional: client.cert.der/client.key.der dir
//! ```
//!
//! The client certificate (created on first use) must be pinned on the
//! daemon: `mmuxd quic-pair --client` here, `mmuxd quic-pair --authorize
//! <fp>` there. The stream carries the same framed protocol as the ssh
//! bridge, so reconnect/resume is [`crate::conn::HostConn`]'s resume_seq
//! logic unchanged; a network change within the idle timeout is absorbed by
//! QUIC connection migration (no reconnect at all).
//!
//! No exec/upload/bootstrap: QUIC carries only the protocol, so the daemon
//! must already be installed and serving (`remote()` is false).

use std::path::PathBuf;

use async_trait::async_trait;
use bytes::Bytes;
use mmux_quic::{ClientOpts, Fingerprint, Identity, QuicError};

use super::{classify, Class, Connector, Failure, Output, Stream, Ui};

#[derive(Debug, Clone)]
pub struct QuicConnector {
    /// `[connectors.X]` name.
    pub name: String,
    /// `host:port` (port defaults to [`mmux_quic::DEFAULT_PORT`]).
    pub addr: String,
    /// The daemon's certificate fingerprint.
    pub pin: Fingerprint,
    /// Client identity dir (default [`mmux_quic::default_dir`]).
    pub identity_dir: Option<PathBuf>,
    pub connect_timeout: std::time::Duration,
}

impl QuicConnector {
    pub fn new(name: &str, addr: &str, pin: Fingerprint) -> Self {
        Self { name: name.into(), addr: addr.into(), pin, identity_dir: None, connect_timeout: std::time::Duration::from_secs(10) }
    }

    pub fn identity_dir(&self) -> PathBuf { self.identity_dir.clone().unwrap_or_else(mmux_quic::default_dir) }

    /// This machine's client identity (created on first use).
    pub fn identity(&self) -> Result<Identity, Failure> {
        let d = self.identity_dir();
        Identity::load_or_create(&d, "client").map_err(|e| Failure::new("prepare", format!("QUIC client identity in {}: {e}", d.display())))
    }
}

/// Expand `{target}`, `{name}`, `{user}` and `{host.<key>}` in an `addr`
/// (no shell is involved, so values are inserted verbatim).
pub fn expand_addr(tpl: &str, host: &super::HostConfig) -> Result<String, Failure> {
    let mut fields = host.template_fields();
    if let Some(u) = &host.user {
        fields.insert("user".into(), u.clone());
    }
    let mut out = String::new();
    let mut rest = tpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let end = rest[i..].find('}').ok_or_else(|| Failure::new("config", format!("[hosts.{}] quic addr {tpl:?}: unterminated {{", host.name)))? + i;
        let key = rest[i + 1..end].trim();
        let key = key.strip_prefix("host.").unwrap_or(key);
        let v = fields.get(key).ok_or_else(|| Failure::new("config", format!("[hosts.{}] quic addr {tpl:?}: unknown {{{key}}}", host.name)))?;
        out.push_str(v);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Failure message prefix for authentication errors (classified Fatal).
pub const AUTH: &str = "QUIC authentication failed";

fn failure(e: QuicError) -> Failure {
    if e.is_auth() {
        Failure::new("stream", format!("{AUTH}: {e}"))
    } else {
        Failure::new("stream", e.to_string())
    }
}

#[async_trait]
impl Connector for QuicConnector {
    fn kind(&self) -> &'static str { "quic" }

    async fn prepare(&self, _ui: &Ui, _need: super::Need) -> Result<(), Failure> { self.identity().map(|_| ()) }

    async fn exec(&self, argv: &[&str], _stdin: Option<Bytes>) -> Result<Output, Failure> {
        Err(Failure::new(
            "exec",
            format!("[connectors.{}] kind = \"quic\" carries only the mmux protocol; cannot run {:?} (use ssh for install/commands)", self.name, argv.first().unwrap_or(&"")),
        ))
    }

    async fn open_stream(&self, _ui: &Ui) -> Result<Stream, Failure> {
        let mut opts = ClientOpts::new(self.identity()?, self.pin);
        opts.connect_timeout = self.connect_timeout;
        let t0 = std::time::Instant::now();
        tracing::debug!(connector = %self.name, addr = %self.addr, "quic: dialing");
        let s = match mmux_quic::connect(&self.addr, &opts).await {
            Ok(s) => s,
            Err(e) => {
                let auth = e.is_auth();
                let f = failure(e);
                tracing::warn!(connector = %self.name, addr = %self.addr, auth, err = %f, dur_ms = t0.elapsed().as_millis() as u64, "quic: dial failed");
                return Err(f);
            }
        };
        tracing::debug!(connector = %self.name, addr = %self.addr, peer = %s.remote_address(), dur_ms = t0.elapsed().as_millis() as u64, "quic: connected");
        let describe = format!("quic {} ({})", self.addr, s.remote_address());
        Ok(Stream::new(Box::new(s), describe))
    }

    /// Pin mismatch / unpaired certificate / ALPN: Fatal (pair again).
    /// Incompatible daemon: Fatal (no bootstrap over QUIC). Network errors,
    /// timeouts and drops: Retry.
    fn classify(&self, f: &Failure) -> Class {
        if f.stage == classify::STAGE_INCOMPATIBLE || f.stage == classify::STAGE_UPGRADE || f.stage == "exec" || f.stage == "prepare" {
            return Class::Fatal;
        }
        let text = format!("{} {}", f.message, f.stderr);
        if text.contains(AUTH) || mmux_quic::net::is_auth_message(&text) {
            return Class::Fatal;
        }
        Class::Retry
    }

    /// The daemon isn't ours to install over QUIC.
    fn remote(&self) -> bool { false }

    fn transport(&self) -> Option<super::TransportInfo> { Some(super::TransportInfo { transport: "quic", reason: None, addr: self.addr.clone() }) }

    async fn restart_daemon(&self) -> Result<Output, Failure> {
        Err(Failure::new(classify::STAGE_UPGRADE, "QUIC connector cannot restart the daemon; upgrade it over ssh"))
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use super::*;
    use crate::{
        conn::{ConnectOpts, HostConn},
        connector::{config::Config, ui::NullUi, Registry},
    };
    use mmux_quic::{ClientAuth, Listener};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn ui() -> Ui { Arc::new(NullUi) }

    #[test]
    fn config_and_registry() {
        let fp = Identity::generate("s").unwrap().fingerprint();
        let text = format!(
            "[hosts.atlas]\nconnect = \"q\"\ntarget = \"10.0.0.5\"\n[hosts.box]\nconnect = \"q2\"\n\
             [connectors.q]\nkind = \"quic\"\nfingerprint = \"{}\"\nidentity = \"/tmp/x\"\n\
             [connectors.q2]\nkind = \"quic\"\naddr = \"{{target}}.ts.net:9000\"\nfingerprint = \"{fp}\"\n",
            fp.pairing_blob()
        );
        let c = Config::parse(&text).unwrap();
        let r = Registry::new(c);
        let k = r.connector_for(&r.host("atlas")).unwrap();
        assert_eq!(k.kind(), "quic");
        assert!(!k.remote());
        let k2 = r.connector_for(&r.host("box")).unwrap();
        assert_eq!(k2.kind(), "quic");
        assert_eq!(expand_addr("{target}", &r.host("atlas")).unwrap(), "10.0.0.5");
        assert_eq!(expand_addr("{target}.ts.net:9000", &r.host("box")).unwrap(), "box.ts.net:9000");
        assert_eq!(expand_addr("{host.name}:1", &r.host("box")).unwrap(), "box:1");
        assert!(expand_addr("{nope}", &r.host("box")).is_err());
        // missing / bad fingerprint
        assert!(Config::parse("[connectors.q]\nkind = \"quic\"\naddr = \"a\"").is_err());
        assert!(Config::parse("[connectors.q]\nkind = \"quic\"\nfingerprint = \"sha256:00\"").is_err());
    }

    #[test]
    fn classification() {
        let k = QuicConnector::new("q", "a", Identity::generate("s").unwrap().fingerprint());
        let f = |stage: &str, m: &str| Failure::new(stage, m);
        assert_eq!(k.classify(&f("stream", &format!("{AUTH}: pin"))), Class::Fatal);
        assert_eq!(k.classify(&f("handshake", "frame: io: connection lost: aborted by peer: the cryptographic handshake failed: error 49: invalid peer certificate")), Class::Fatal);
        assert_eq!(k.classify(&f("stream", "timed out after 10s")), Class::Retry);
        assert_eq!(k.classify(&f("drop", "EOF")), Class::Retry);
        assert_eq!(k.classify(&f("drop", "connection lost: timed out")), Class::Retry);
        assert_eq!(k.classify(&f(classify::STAGE_INCOMPATIBLE, "x")), Class::Fatal);
    }

    /// A QUIC echo endpoint pinned to `client`.
    fn echo(client: Fingerprint) -> (std::net::SocketAddr, Fingerprint, Arc<AtomicUsize>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let n = attempts.clone();
        let id = Identity::generate("mmuxd").unwrap();
        let l = Arc::new(Listener::bind("127.0.0.1:0".parse().unwrap(), &id, ClientAuth::Set([client].into_iter().collect())).unwrap());
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Some(inc) = l.accept().await {
                n.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    if let Ok(a) = Listener::handshake(inc, Duration::from_secs(5)).await {
                        let (mut r, mut w) = tokio::io::split(a.stream);
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                    }
                });
            }
        });
        (addr, id.fingerprint(), attempts)
    }

    #[tokio::test]
    async fn open_stream_pins_and_creates_identity() {
        let d = tempfile::tempdir().unwrap();
        let idir = d.path().join("quic");
        let client = Identity::load_or_create(&idir, "client").unwrap();
        let (addr, server_fp, _) = echo(client.fingerprint());
        let mut k = QuicConnector::new("q", &addr.to_string(), server_fp);
        k.identity_dir = Some(idir.clone());
        let mut s = k.open_stream(&ui()).await.unwrap();
        assert!(s.describe.starts_with("quic "));
        s.io.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        s.io.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
        // wrong pin → Fatal, not a retry loop
        k.pin = Identity::generate("other").unwrap().fingerprint();
        let f = k.open_stream(&ui()).await.err().expect("wrong pin");
        assert_eq!(k.classify(&f), Class::Fatal, "{f}");
        assert!(f.message.contains("fingerprint mismatch"), "{f}");
        // nothing listening → Retry
        let dead = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let mut k2 = QuicConnector::new("q", &dead.to_string(), server_fp);
        k2.identity_dir = Some(idir);
        k2.connect_timeout = Duration::from_millis(500);
        let f = k2.open_stream(&ui()).await.err().expect("nothing there");
        assert_eq!(k2.classify(&f), Class::Retry, "{f}");
        // exec is refused
        assert!(k2.exec(&["true"], None).await.is_err());
    }

    fn k_class(f: &Failure) -> Class { QuicConnector::new("q", "a", Identity::generate("s").unwrap().fingerprint()).classify(f) }

    /// An unpaired client: HostConn gives up (Fatal) instead of retrying.
    #[tokio::test]
    async fn unpaired_client_is_fatal_for_host_conn() {
        let d = tempfile::tempdir().unwrap();
        let other = Identity::generate("someone-else").unwrap();
        let (addr, server_fp, attempts) = echo(other.fingerprint());
        let mut k = QuicConnector::new("q", &addr.to_string(), server_fp);
        k.identity_dir = Some(d.path().to_owned());
        let opts = ConnectOpts { bootstrap: None, handshake_timeout: Duration::from_secs(5), ..Default::default() };
        let r = tokio::time::timeout(Duration::from_secs(20), HostConn::connect("atlas", Arc::new(k), ui(), opts)).await.unwrap();
        let f = r.err().expect("unpaired must fail");
        println!("unpaired via HostConn: {f}");
        assert_eq!(k_class(&f), Class::Fatal, "{f}");
        assert_eq!(attempts.load(Ordering::SeqCst), 1, "Fatal on the first attempt: no retry loop");
    }
}
