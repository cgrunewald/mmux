//! TLS configs for the ws driver (CONTRACTS §5.3.1; bead f14). rustls with the
//! explicit ring provider (`builder_with_provider(ring::default_provider())`),
//! never the process default.
//!
//! ```text
//!  client: pin set ──▶ PinVerifier (sha256 of the leaf DER; signatures still checked, ring algs)
//!          no pin ──▶ Native │ Pem(file) roots ──▶ WebPki verifier     PinOnly + no pin ──▶ Tls error
//!  server: Files{cert,key} │ SelfSigned{dir} (hub.crt / hub.key, 0600, made once) │ Plain
//! ```

use std::{
    fs,
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms},
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use sha2::{Digest, Sha256};

use crate::{
    driver::LinkError,
    ws::{Roots, ServerTls},
};

/// Fingerprint prefix (same format as `mmux_fleet::keys::fingerprint`, §9.1.2).
pub const FP_PREFIX: &str = "sha256:";
/// Self-signed cert file in `SelfSigned{dir}`.
pub const HUB_CRT: &str = "hub.crt";
/// Self-signed key file in `SelfSigned{dir}`.
pub const HUB_KEY: &str = "hub.key";

/// The ring provider, explicitly (never the process default).
pub fn provider() -> Arc<CryptoProvider> { Arc::new(rustls::crypto::ring::default_provider()) }

/// `"sha256:<first 16 bytes of sha256(der), hex>"` of a certificate's DER
/// (the hub pin; the fleet fingerprint format of §9.1.2).
pub fn fingerprint(der: &[u8]) -> String {
    let d = Sha256::digest(der);
    let hex: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{FP_PREFIX}{hex}")
}

fn tls_err(what: &str, e: impl std::fmt::Display) -> LinkError { LinkError::Tls(format!("{what}: {e}")) }

/// Normalize a pin (`sha256:<hex>`, case-insensitive) or refuse it.
fn parse_pin(pin: &str) -> Result<String, LinkError> {
    let p = pin.trim().to_ascii_lowercase();
    match p.strip_prefix(FP_PREFIX) {
        Some(hex) if hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(p),
        _ => Err(LinkError::Tls(format!("bad pin {pin:?}: want sha256:<32 hex>"))),
    }
}

/// Checks the leaf cert's fingerprint against a pin; chain and name checks are
/// skipped (the pin is the trust), handshake signatures are still verified.
#[derive(Debug)]
struct PinVerifier {
    pin: String,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = fingerprint(end_entity.as_ref());
        // Not secret (a public cert hash), but compare without early exit anyway.
        let same = got.len() == self.pin.len() && got.bytes().zip(self.pin.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
        if !same {
            return Err(rustls::Error::General(format!("pin mismatch: server cert is {got}, pinned {}", self.pin)));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.algs.supported_schemes() }
}

/// OS roots, loaded once per process.
fn native_roots() -> Result<Arc<RootCertStore>, LinkError> {
    static ROOTS: OnceLock<Result<Arc<RootCertStore>, String>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let r = rustls_native_certs::load_native_certs();
            let mut store = RootCertStore::empty();
            let (added, _ignored) = store.add_parsable_certificates(r.certs);
            if added == 0 {
                return Err(format!("no native root certificates ({} load errors)", r.errors.len()));
            }
            Ok(Arc::new(store))
        })
        .clone()
        .map_err(LinkError::Tls)
}

fn pem_roots(path: &Path) -> Result<Arc<RootCertStore>, LinkError> {
    let bytes = fs::read(path).map_err(|e| tls_err(&format!("read {}", path.display()), e))?;
    let mut store = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(&bytes) {
        let c = c.map_err(|e| tls_err(&format!("parse {}", path.display()), e))?;
        store.add(c).map_err(|e| tls_err(&format!("add root from {}", path.display()), e))?;
    }
    if store.is_empty() {
        return Err(LinkError::Tls(format!("no certificates in {}", path.display())));
    }
    Ok(Arc::new(store))
}

/// Client config for `roots`, checking `pin` when set. With a pin the pin is the
/// only trust (chain validation skipped); `PinOnly` without a pin is refused.
pub fn client_config(roots: &Roots, pin: Option<&str>) -> Result<Arc<rustls::ClientConfig>, LinkError> {
    let p = provider();
    let builder = rustls::ClientConfig::builder_with_provider(p.clone()).with_safe_default_protocol_versions().map_err(|e| tls_err("protocol versions", e))?;
    let cfg = match pin {
        Some(pin) => {
            let verifier = PinVerifier { pin: parse_pin(pin)?, algs: p.signature_verification_algorithms };
            builder.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth()
        }
        None => {
            let store = match roots {
                Roots::Native => native_roots()?,
                Roots::Pem(path) => pem_roots(path)?,
                Roots::PinOnly => return Err(LinkError::Tls("roots = PinOnly but the target has no pin".into())),
            };
            let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(store, p).build().map_err(|e| tls_err("verifier", e))?;
            builder.with_webpki_verifier(verifier).with_no_client_auth()
        }
    };
    Ok(Arc::new(cfg))
}

/// Server config + the cert fingerprint; `Plain` → `(None, None)`.
pub fn server_config(tls: &ServerTls) -> Result<(Option<Arc<rustls::ServerConfig>>, Option<String>), LinkError> { server_config_for(tls, None) }

/// [`server_config`] with the listen IP added to a newly made self-signed
/// cert's SANs (hostname + `localhost` + `listen_ip`).
pub fn server_config_for(tls: &ServerTls, listen_ip: Option<IpAddr>) -> Result<(Option<Arc<rustls::ServerConfig>>, Option<String>), LinkError> {
    let (cert_pem, key_pem, origin) = match tls {
        ServerTls::Plain => return Ok((None, None)),
        ServerTls::Files { cert, key } => (read(cert)?, read(key)?, cert.clone()),
        ServerTls::SelfSigned { dir } => {
            let (c, k) = self_signed(dir, listen_ip)?;
            (c, k, dir.join(HUB_CRT))
        }
    };
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&cert_pem).collect::<Result<_, _>>().map_err(|e| tls_err(&format!("parse {}", origin.display()), e))?;
    let leaf = chain.first().ok_or_else(|| LinkError::Tls(format!("no certificate in {}", origin.display())))?;
    let fp = fingerprint(leaf.as_ref());
    let key = PrivateKeyDer::from_pem_slice(&key_pem).map_err(|e| tls_err("parse key", e))?;
    let cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| tls_err("protocol versions", e))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| tls_err("server cert", e))?;
    Ok((Some(Arc::new(cfg)), Some(fp)))
}

fn read(path: &Path) -> Result<Vec<u8>, LinkError> { fs::read(path).map_err(|e| tls_err(&format!("read {}", path.display()), e)) }

/// Load `dir/hub.{crt,key}`, or make them once (rcgen, `0600`, dir `0700`).
fn self_signed(dir: &Path, listen_ip: Option<IpAddr>) -> Result<(Vec<u8>, Vec<u8>), LinkError> {
    let (crt, key) = (dir.join(HUB_CRT), dir.join(HUB_KEY));
    if crt.exists() && key.exists() {
        return Ok((read(&crt)?, read(&key)?));
    }
    create_dir_private(dir)?;
    let mut sans = vec!["localhost".to_string()];
    if let Some(h) = hostname() {
        sans.insert(0, h);
    }
    if let Some(ip) = listen_ip.filter(|ip| !ip.is_unspecified()) {
        sans.push(ip.to_string());
    }
    sans.push("127.0.0.1".into());
    sans.dedup();
    let kp = rcgen::KeyPair::generate().map_err(|e| tls_err("generate key", e))?;
    let mut params = rcgen::CertificateParams::new(sans).map_err(|e| tls_err("cert params", e))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "mmux hub");
    let cert = params.self_signed(&kp).map_err(|e| tls_err("self-sign", e))?;
    let (cert_pem, key_pem) = (cert.pem(), kp.serialize_pem());
    // Key first: a crash between the two leaves no cert without its key.
    write_private(&key, key_pem.as_bytes())?;
    write_private(&crt, cert_pem.as_bytes())?;
    Ok((cert_pem.into_bytes(), key_pem.into_bytes()))
}

fn hostname() -> Option<String> {
    let valid = |h: &str| !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if let Ok(h) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let h = h.trim().to_string();
        if valid(&h) {
            return Some(h);
        }
    }
    let out = std::process::Command::new("hostname").output().ok()?;
    let h = String::from_utf8(out.stdout).ok()?.trim().to_string();
    valid(&h).then_some(h)
}

fn create_dir_private(dir: &Path) -> Result<(), LinkError> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir).map_err(|e| tls_err(&format!("create {}", dir.display()), e))
}

/// Atomic `0600` write (temp file + rename).
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), LinkError> {
    let tmp: PathBuf = path.with_extension("tmp");
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let res = (|| {
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, path)
    })();
    res.map_err(|e| tls_err(&format!("write {}", path.display()), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_the_fleet_format() {
        let fp = fingerprint(b"abc");
        // sha256("abc") = ba7816bf8f01cfea414140de5dae2223...
        assert_eq!(fp, "sha256:ba7816bf8f01cfea414140de5dae2223");
        assert!(parse_pin(&fp.to_uppercase().replace("SHA256:", "sha256:")).is_ok());
        assert!(parse_pin("sha256:abc").is_err());
        assert!(parse_pin("md5:ba7816bf8f01cfea414140de5dae2223").is_err());
    }

    #[test]
    fn pin_only_without_a_pin_is_refused() {
        assert!(matches!(client_config(&Roots::PinOnly, None), Err(LinkError::Tls(_))));
        assert!(client_config(&Roots::PinOnly, Some("sha256:ba7816bf8f01cfea414140de5dae2223")).is_ok());
    }
}
