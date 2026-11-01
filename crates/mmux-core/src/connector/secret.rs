//! R-SSHPASS: remembered ssh passwords. macOS Keychain (generic password,
//! service `mmux ssh`, account `user@host`); elsewhere nothing is stored.
//! Tests use a file store (`MMUX_TEST_SECRET_STORE=<path>`) or [`MemStore`].
//!
//! Secrets travel as [`Secret`], whose `Debug`/`Display` never show the value.

use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Keychain service name.
pub const SERVICE: &str = "mmux ssh";

/// A password. Formatting it prints `•••` (redacted), never the value.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self { Self(s.into()) }
    /// The value, for the one place that hands it to ssh.
    pub fn expose(&self) -> &str { &self.0 }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Secret(•••)") }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("•••") }
}

/// Replace every occurrence of `secret` in `text` (debug output, errors).
pub fn redact(text: &str, secret: &Secret) -> String {
    if secret.0.is_empty() {
        return text.to_owned();
    }
    text.replace(&secret.0, "•••")
}

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Option<Secret>;
    fn set(&self, account: &str, secret: &Secret) -> Result<(), String>;
    fn delete(&self, account: &str);
}

pub type DynStore = Arc<dyn SecretStore>;

/// The store for this process: `MMUX_TEST_SECRET_STORE` (tests), else the
/// macOS Keychain, else none.
pub fn default_store() -> Option<DynStore> {
    if let Some(p) = std::env::var_os("MMUX_TEST_SECRET_STORE") {
        return Some(Arc::new(FileStore(PathBuf::from(p))));
    }
    #[cfg(target_os = "macos")]
    {
        Some(Arc::new(keychain::Keychain))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// In-memory store (unit tests).
#[derive(Default)]
pub struct MemStore(pub Mutex<BTreeMap<String, String>>);

impl SecretStore for MemStore {
    fn get(&self, account: &str) -> Option<Secret> { self.0.lock().unwrap().get(account).cloned().map(Secret) }
    fn set(&self, account: &str, s: &Secret) -> Result<(), String> {
        self.0.lock().unwrap().insert(account.into(), s.0.clone());
        Ok(())
    }
    fn delete(&self, account: &str) { self.0.lock().unwrap().remove(account); }
}

/// JSON file store, for tests only (`MMUX_TEST_SECRET_STORE`).
pub struct FileStore(pub PathBuf);

impl FileStore {
    fn load(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.0).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    fn save(&self, m: &BTreeMap<String, String>) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.0.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut f, serde_json::to_string(m).unwrap().as_bytes()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.0).map_err(|e| e.to_string())
    }
}

impl SecretStore for FileStore {
    fn get(&self, account: &str) -> Option<Secret> { self.load().get(account).cloned().map(Secret) }
    fn set(&self, account: &str, s: &Secret) -> Result<(), String> {
        let mut m = self.load();
        m.insert(account.into(), s.0.clone());
        self.save(&m)
    }
    fn delete(&self, account: &str) {
        let mut m = self.load();
        if m.remove(account).is_some() {
            let _ = self.save(&m);
        }
    }
}

#[cfg(target_os = "macos")]
pub mod keychain {
    //! Generic-password items through the Security framework C API (the
    //! password never appears in argv or the environment).
    use std::{ffi::c_void, ptr};

    use super::{Secret, SecretStore, SERVICE};

    type OSStatus = i32;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain: *const c_void,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            password_len: *mut u32,
            password: *mut *mut c_void,
            item: *mut *mut c_void,
        ) -> OSStatus;
        fn SecKeychainAddGenericPassword(
            keychain: *const c_void,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            password_len: u32,
            password: *const c_void,
            item: *mut *mut c_void,
        ) -> OSStatus;
        fn SecKeychainItemModifyAttributesAndData(item: *mut c_void, attrs: *const c_void, len: u32, data: *const c_void) -> OSStatus;
        fn SecKeychainItemFreeContent(attrs: *mut c_void, data: *mut c_void) -> OSStatus;
        fn SecKeychainItemDelete(item: *mut c_void) -> OSStatus;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub struct Keychain;

    /// Find the item; returns (password, item ref) — the caller releases the ref.
    fn find(account: &str, want_data: bool) -> Result<(Option<Vec<u8>>, *mut c_void), OSStatus> {
        let mut len = 0u32;
        let mut data: *mut c_void = ptr::null_mut();
        let mut item: *mut c_void = ptr::null_mut();
        // SAFETY: lengths match the buffers; out-pointers are valid.
        let st = unsafe {
            SecKeychainFindGenericPassword(
                ptr::null(),
                SERVICE.len() as u32,
                SERVICE.as_ptr(),
                account.len() as u32,
                account.as_ptr(),
                if want_data { &mut len } else { ptr::null_mut() },
                if want_data { &mut data } else { ptr::null_mut() },
                &mut item,
            )
        };
        if st != 0 {
            return Err(st);
        }
        let pw = if want_data && !data.is_null() {
            // SAFETY: Security returned `len` bytes at `data`; freed right after copying.
            let v = unsafe { std::slice::from_raw_parts(data as *const u8, len as usize).to_vec() };
            unsafe { SecKeychainItemFreeContent(ptr::null_mut(), data) };
            Some(v)
        } else {
            None
        };
        Ok((pw, item))
    }

    impl SecretStore for Keychain {
        fn get(&self, account: &str) -> Option<Secret> {
            let (pw, item) = find(account, true).ok()?;
            if !item.is_null() {
                unsafe { CFRelease(item) };
            }
            String::from_utf8(pw?).ok().map(Secret)
        }

        fn set(&self, account: &str, s: &Secret) -> Result<(), String> {
            let pw = s.0.as_bytes();
            match find(account, false) {
                Ok((_, item)) => {
                    // SAFETY: item is a valid keychain item ref.
                    let st = unsafe { SecKeychainItemModifyAttributesAndData(item, ptr::null(), pw.len() as u32, pw.as_ptr() as *const c_void) };
                    unsafe { CFRelease(item) };
                    if st != 0 {
                        return Err(format!("keychain update failed ({st})"));
                    }
                    Ok(())
                }
                Err(ERR_SEC_ITEM_NOT_FOUND) => {
                    let st = unsafe {
                        SecKeychainAddGenericPassword(
                            ptr::null(),
                            SERVICE.len() as u32,
                            SERVICE.as_ptr(),
                            account.len() as u32,
                            account.as_ptr(),
                            pw.len() as u32,
                            pw.as_ptr() as *const c_void,
                            ptr::null_mut(),
                        )
                    };
                    if st != 0 {
                        return Err(format!("keychain add failed ({st})"));
                    }
                    Ok(())
                }
                Err(st) => Err(format!("keychain lookup failed ({st})")),
            }
        }

        fn delete(&self, account: &str) {
            if let Ok((_, item)) = find(account, false) {
                unsafe {
                    SecKeychainItemDelete(item);
                    CFRelease(item);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_never_formats_its_value() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?} {s}"), "Secret(•••) •••");
        assert_eq!(redact("auth with hunter2 failed: hunter2", &s), "auth with ••• failed: •••");
        assert_eq!(redact("x", &Secret::default()), "x");
    }

    #[test]
    fn file_store_round_trip_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let f = FileStore(d.path().join("s.json"));
        assert!(f.get("dev@h").is_none());
        f.set("dev@h", &Secret::new("pw")).unwrap();
        assert_eq!(f.get("dev@h"), Some(Secret::new("pw")));
        assert_eq!(std::fs::metadata(&f.0).unwrap().permissions().mode() & 0o777, 0o600);
        f.delete("dev@h");
        assert!(f.get("dev@h").is_none());
    }
}
