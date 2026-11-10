//! Self-signed identities, fingerprints, the pairing blob and the daemon's
//! `authorized_clients` file.
//!
//! Layout of [`default_dir`] (`$XDG_CONFIG_HOME/mmux/quic` or `~/.config/mmux/quic`, 0700):
//! - `server.cert.der` / `server.key.der`: the daemon identity
//! - `client.cert.der` / `client.key.der`: this machine's client identity
//! - `authorized_clients`: one `sha256:<hex> [label]` per line (`#` comments)

use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    str::FromStr,
};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};

/// Pairing blob prefix: `mmux-quic:v1:sha256:<hex>`.
pub const PAIR_PREFIX: &str = "mmux-quic:v1:";

/// SHA-256 of a DER certificate.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(cert_der: &[u8]) -> Self { Self(Sha256::digest(cert_der).into()) }

    pub fn hex(&self) -> String { self.0.iter().map(|b| format!("{b:02x}")).collect() }

    /// `mmux-quic:v1:sha256:<hex>`: what `mmuxd quic-pair` prints.
    pub fn pairing_blob(&self) -> String { format!("{PAIR_PREFIX}{self}") }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "sha256:{}", self.hex()) }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "Fingerprint({self})") }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("bad fingerprint {0:?}: want sha256:<64 hex>, <64 hex> or a mmux-quic:v1: pairing blob")]
pub struct ParseFingerprintError(pub String);

/// Accepts `sha256:<hex>`, bare `<hex>`, the pairing blob, and hex with `:`
/// separators (openssl style). Case-insensitive.
impl FromStr for Fingerprint {
    type Err = ParseFingerprintError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || ParseFingerprintError(s.to_owned());
        let t = s.trim();
        let t = t.strip_prefix(PAIR_PREFIX).unwrap_or(t);
        let t = t.strip_prefix("sha256:").or_else(|| t.strip_prefix("SHA256:")).unwrap_or(t);
        let hex: String = t.chars().filter(|c| *c != ':').collect();
        if hex.len() != 64 {
            return Err(bad());
        }
        let mut out = [0u8; 32];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
        }
        Ok(Self(out))
    }
}

/// A self-signed certificate and its PKCS#8 key.
#[derive(Debug)]
pub struct Identity {
    pub cert: CertificateDer<'static>,
    pub key: PrivatePkcs8KeyDer<'static>,
}

impl Clone for Identity {
    fn clone(&self) -> Self { Self { cert: self.cert.clone(), key: self.key.clone_key() } }
}

/// `$XDG_CONFIG_HOME/mmux/quic`, else `~/.config/mmux/quic`.
pub fn default_dir() -> PathBuf {
    let env = |v: &str| std::env::var_os(v).filter(|x| !x.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    env("XDG_CONFIG_HOME")
        .unwrap_or_else(|| env("HOME").unwrap_or_else(|| PathBuf::from("/")).join(".config"))
        .join("mmux/quic")
}

pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Write `data` to `path` (mode 0600) atomically.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

impl Identity {
    /// Fresh ECDSA P-256 self-signed cert for `name` (also its SAN).
    pub fn generate(name: &str) -> Result<Self, rcgen::Error> {
        let key = rcgen::KeyPair::generate()?;
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])?;
        params.distinguished_name.push(rcgen::DnType::CommonName, format!("mmux {name}"));
        let cert = params.self_signed(&key)?;
        Ok(Self { cert: cert.der().clone(), key: PrivatePkcs8KeyDer::from(key.serialize_der()) })
    }

    pub fn fingerprint(&self) -> Fingerprint { Fingerprint::of(&self.cert) }

    pub fn key_der(&self) -> PrivateKeyDer<'static> { PrivateKeyDer::Pkcs8(self.key.clone_key()) }

    fn paths(dir: &Path, role: &str) -> (PathBuf, PathBuf) {
        (dir.join(format!("{role}.cert.der")), dir.join(format!("{role}.key.der")))
    }

    /// Load `<dir>/<role>.{cert,key}.der`.
    pub fn load(dir: &Path, role: &str) -> io::Result<Self> {
        let (c, k) = Self::paths(dir, role);
        Ok(Self { cert: CertificateDer::from(std::fs::read(c)?), key: PrivatePkcs8KeyDer::from(std::fs::read(k)?) })
    }

    /// Load, or generate and save (dir 0700, key 0600). `role` is
    /// `server` or `client`.
    pub fn load_or_create(dir: &Path, role: &str) -> io::Result<Self> {
        match Self::load(dir, role) {
            Ok(id) => return Ok(id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        ensure_private_dir(dir)?;
        let name = if role == "server" { crate::SERVER_NAME.to_owned() } else { format!("mmux-{role}") };
        let id = Self::generate(&name).map_err(io::Error::other)?;
        let (c, k) = Self::paths(dir, role);
        write_private(&k, id.key.secret_pkcs8_der())?;
        write_private(&c, &id.cert)?;
        Ok(id)
    }
}

/// The daemon's pinned client certificates (`authorized_clients`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthorizedClients {
    pub entries: Vec<(Fingerprint, String)>,
}

impl AuthorizedClients {
    pub fn path(dir: &Path) -> PathBuf { dir.join("authorized_clients") }

    pub fn parse(text: &str) -> Self {
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (fp, label) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            match fp.parse() {
                Ok(fp) => entries.push((fp, label.trim().to_owned())),
                Err(e) => tracing::warn!("authorized_clients: {e}; line ignored"),
            }
        }
        Self { entries }
    }

    /// Missing file = nobody authorized.
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Self::parse(&s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn set(&self) -> BTreeSet<Fingerprint> { self.entries.iter().map(|(f, _)| *f).collect() }

    pub fn contains(&self, fp: &Fingerprint) -> bool { self.entries.iter().any(|(f, _)| f == fp) }

    /// Add `fp` (no-op if present) and save. Returns whether it was new.
    pub fn authorize(path: &Path, fp: Fingerprint, label: &str) -> io::Result<bool> {
        if let Some(d) = path.parent() {
            ensure_private_dir(d)?;
        }
        let mut cur = Self::load(path)?;
        if cur.contains(&fp) {
            return Ok(false);
        }
        cur.entries.push((fp, label.trim().to_owned()));
        cur.save(path)?;
        Ok(true)
    }

    /// Remove `fp` and save. Returns whether it was present.
    pub fn revoke(path: &Path, fp: &Fingerprint) -> io::Result<bool> {
        let mut cur = Self::load(path)?;
        let n = cur.entries.len();
        cur.entries.retain(|(f, _)| f != fp);
        if cur.entries.len() == n {
            return Ok(false);
        }
        cur.save(path)?;
        Ok(true)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let mut s = String::from("# mmuxd QUIC: pinned client certificates (sha256 of the DER cert). `mmuxd quic-pair --authorize <fp>`\n");
        for (f, l) in &self.entries {
            s.push_str(&format!("{f} {l}\n").replace(" \n", "\n"));
        }
        write_private(path, s.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_forms() {
        let id = Identity::generate("t").unwrap();
        let fp = id.fingerprint();
        assert_eq!(fp.to_string().len(), 7 + 64);
        for s in [fp.to_string(), fp.hex(), fp.pairing_blob(), fp.hex().to_uppercase(), format!("SHA256:{}", fp.hex())] {
            assert_eq!(s.parse::<Fingerprint>().unwrap(), fp, "{s}");
        }
        let colons: Vec<String> = fp.0.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(colons.join(":").parse::<Fingerprint>().unwrap(), fp);
        for bad in ["", "sha256:", "sha256:zz", &fp.hex()[..62], "mmux-quic:v1:nope"] {
            assert!(bad.parse::<Fingerprint>().is_err(), "{bad}");
        }
    }

    #[test]
    fn load_or_create_is_stable_and_private() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("quic");
        let a = Identity::load_or_create(&dir, "server").unwrap();
        let b = Identity::load_or_create(&dir, "server").unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        let c = Identity::load_or_create(&dir, "client").unwrap();
        assert_ne!(a.fingerprint(), c.fingerprint());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("server.key.der")), 0o600);
    }

    #[test]
    fn authorized_clients_file() {
        let d = tempfile::tempdir().unwrap();
        let p = AuthorizedClients::path(d.path());
        assert!(AuthorizedClients::load(&p).unwrap().entries.is_empty());
        let a = Identity::generate("a").unwrap().fingerprint();
        let b = Identity::generate("b").unwrap().fingerprint();
        assert!(AuthorizedClients::authorize(&p, a, "laptop").unwrap());
        assert!(!AuthorizedClients::authorize(&p, a, "again").unwrap());
        assert!(AuthorizedClients::authorize(&p, b, "").unwrap());
        let l = AuthorizedClients::load(&p).unwrap();
        assert_eq!(l.entries, vec![(a, "laptop".into()), (b, String::new())]);
        assert!(AuthorizedClients::revoke(&p, &a).unwrap());
        assert!(!AuthorizedClients::revoke(&p, &a).unwrap());
        assert_eq!(AuthorizedClients::load(&p).unwrap().set(), [b].into_iter().collect());
        let parsed = AuthorizedClients::parse(&format!("# c\n\n{a}   desk mac\nnot-a-fp\n{}\n", b.pairing_blob()));
        assert_eq!(parsed.entries, vec![(a, "desk mac".into()), (b, String::new())]);
    }
}
