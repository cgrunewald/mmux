//! The phone's client identity: a self-signed ECDSA P-256 certificate whose
//! sha256 fingerprint the host pins (`authorized_clients`). The private key is
//! generated on the device and never leaves it.
//!
//! Storage goes through [`KeyStore`] so the app picks where the key lives:
//! - [`FileKeyStore`]: `<dir>/client.{cert,key}.der` (0600 in a 0700 dir), the
//!   same layout as `mmux_quic::default_dir()` on desktops. On iOS pass a
//!   directory inside the app container (Application Support, excluded from
//!   backup); on Android `Context.getNoBackupFilesDir()`.
//! - Keychain / Android Keystore: implement [`KeyStore`] in Swift/Kotlin (the
//!   bindings expose it as a foreign trait) and store the two blobs as a
//!   keychain item (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`).
//!   The TLS stack needs the PKCS#8 bytes in memory while connecting, so a
//!   Secure-Enclave-only key is not possible with rustls today.

use std::{io, path::PathBuf, sync::Mutex};

use mmux_quic::{Fingerprint, Identity};

use crate::Error;

/// A stored identity: DER certificate + PKCS#8 private key.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredIdentity {
    pub cert_der: Vec<u8>,
    pub key_pkcs8: Vec<u8>,
}

impl std::fmt::Debug for StoredIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StoredIdentity({}, key: {} bytes)", Fingerprint::of(&self.cert_der), self.key_pkcs8.len())
    }
}

/// Where the identity lives. `load` returns `None` on first run.
pub trait KeyStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredIdentity>, Error>;
    fn save(&self, id: &StoredIdentity) -> Result<(), Error>;
}

/// `<dir>/client.cert.der` + `<dir>/client.key.der`.
#[derive(Debug, Clone)]
pub struct FileKeyStore {
    pub dir: PathBuf,
}

impl FileKeyStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self { Self { dir: dir.into() } }
}

const ROLE: &str = "client";

impl KeyStore for FileKeyStore {
    fn load(&self) -> Result<Option<StoredIdentity>, Error> {
        match Identity::load(&self.dir, ROLE) {
            Ok(id) => Ok(Some(StoredIdentity { cert_der: id.cert.to_vec(), key_pkcs8: id.key.secret_pkcs8_der().to_vec() })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Identity(format!("{}: {e}", self.dir.display()))),
        }
    }

    fn save(&self, id: &StoredIdentity) -> Result<(), Error> {
        use std::{
            io::Write,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        };
        let e = |x: io::Error| Error::Identity(format!("{}: {x}", self.dir.display()));
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir).map_err(e)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700)).map_err(e)?;
        for (name, data) in [(format!("{ROLE}.key.der"), &id.key_pkcs8), (format!("{ROLE}.cert.der"), &id.cert_der)] {
            let path = self.dir.join(&name);
            let tmp = self.dir.join(format!("{name}.tmp{}", std::process::id()));
            let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp).map_err(e)?;
            f.write_all(data).map_err(e)?;
            f.sync_all().map_err(e)?;
            std::fs::rename(&tmp, &path).map_err(e)?;
        }
        Ok(())
    }
}

/// In memory only (tests, or an app that wraps its own storage around
/// [`ClientIdentity::stored`]).
#[derive(Debug, Default)]
pub struct MemoryKeyStore(pub Mutex<Option<StoredIdentity>>);

impl KeyStore for MemoryKeyStore {
    fn load(&self) -> Result<Option<StoredIdentity>, Error> { Ok(self.0.lock().unwrap().clone()) }
    fn save(&self, id: &StoredIdentity) -> Result<(), Error> {
        *self.0.lock().unwrap() = Some(id.clone());
        Ok(())
    }
}

/// This device's identity.
#[derive(Clone)]
pub struct ClientIdentity {
    pub(crate) id: Identity,
}

impl std::fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "ClientIdentity({})", self.fingerprint()) }
}

impl ClientIdentity {
    /// Load from `store`, or generate one (named `device_name` in the
    /// certificate, e.g. "Calvin's iPhone") and save it.
    pub fn load_or_create(store: &dyn KeyStore, device_name: &str) -> Result<Self, Error> {
        if let Some(s) = store.load()? {
            return Self::from_stored(s);
        }
        let name = sanitize(device_name);
        let id = Identity::generate(&name).map_err(|e| Error::Identity(format!("generate: {e}")))?;
        let me = Self { id };
        store.save(&me.stored())?;
        Ok(me)
    }

    /// `FileKeyStore::new(dir)` + [`ClientIdentity::load_or_create`].
    pub fn in_dir(dir: impl Into<PathBuf>, device_name: &str) -> Result<Self, Error> { Self::load_or_create(&FileKeyStore::new(dir), device_name) }

    pub fn from_stored(s: StoredIdentity) -> Result<Self, Error> {
        if s.cert_der.is_empty() || s.key_pkcs8.is_empty() {
            return Err(Error::Identity("stored identity is empty".into()));
        }
        let id = Identity { cert: s.cert_der.into(), key: s.key_pkcs8.into() };
        // fail now (not at the first connect) if the key does not fit the certificate
        mmux_quic::net::client_config(&id, id.fingerprint()).map_err(|e| Error::Identity(format!("stored identity unusable: {e}")))?;
        Ok(Self { id })
    }

    /// What the host pins: `sha256:<hex>`.
    pub fn fingerprint(&self) -> Fingerprint { self.id.fingerprint() }

    /// The blobs to persist (for a custom [`KeyStore`]).
    pub fn stored(&self) -> StoredIdentity { StoredIdentity { cert_der: self.id.cert.to_vec(), key_pkcs8: self.id.key.secret_pkcs8_der().to_vec() } }
}

/// Certificate SAN: a DNS-ish label (the name is cosmetic; the pin is the hash).
fn sanitize(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.trim_matches('-');
    let s = if s.is_empty() { "phone" } else { s };
    format!("mmux-{}", &s[..s.len().min(48)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_is_stable_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("id");
        let a = ClientIdentity::in_dir(&dir, "Calvin's iPhone").unwrap();
        let b = ClientIdentity::in_dir(&dir, "other name").unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint(), "loaded, not regenerated");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("client.key.der")), 0o600);
        // same layout as mmux-quic's desktop identity dir
        assert_eq!(Identity::load(&dir, "client").unwrap().fingerprint(), a.fingerprint());
    }

    #[test]
    fn custom_store_and_bad_blobs() {
        let s = MemoryKeyStore::default();
        let a = ClientIdentity::load_or_create(&s, "").unwrap();
        assert_eq!(ClientIdentity::load_or_create(&s, "x").unwrap().fingerprint(), a.fingerprint());
        let mut bad = a.stored();
        bad.key_pkcs8 = ClientIdentity::load_or_create(&MemoryKeyStore::default(), "y").unwrap().stored().key_pkcs8;
        assert!(ClientIdentity::from_stored(bad).is_err(), "key of another certificate");
        assert!(ClientIdentity::from_stored(StoredIdentity { cert_der: vec![], key_pkcs8: vec![] }).is_err());
        assert_eq!(sanitize("Calvin's iPhone 15"), "mmux-calvin-s-iphone-15");
        assert_eq!(sanitize("☃"), "mmux-phone");
    }
}
