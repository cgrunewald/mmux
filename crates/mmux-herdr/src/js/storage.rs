//! `localStorage` / `sessionStorage`, scoped per (mod, props-hash) so views of the same mod with the same props
//! share live values (AG "Views with the same mod and props share live `localStorage` values").
//!
//! `localStorage` persists to `<home>/.state/storage/<mod>-<propshash>.json` (a JSON object of string → string),
//! written atomically (tmp + rename) on every change, so `flush()` resolves at once. `sessionStorage` lives in
//! memory for the life of the `Runtime`.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

/// Stable 64-bit FNV-1a over the canonical JSON of `props` (serde_json maps are key-sorted).
pub fn props_hash(props: &serde_json::Value) -> u64 {
    let s = serde_json::to_string(props).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Storage scope name: `<mod>-<props hash as 16 hex digits>`; mod names are sanitized to `[A-Za-z0-9_.-]`.
pub fn scope(mod_name: &str, props: &serde_json::Value) -> String {
    let clean: String = mod_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{clean}-{:016x}", props_hash(props))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Local,
    Session,
}

type Map = BTreeMap<String, String>;

#[derive(Debug)]
pub struct StorageStore {
    dir: PathBuf,
    local: HashMap<String, Map>,
    session: HashMap<String, Map>,
}

impl StorageStore {
    /// `dir` = `<home>/.state/storage`. Created on the first write.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        StorageStore {
            dir: dir.into(),
            local: HashMap::new(),
            session: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file(&self, scope: &str) -> PathBuf {
        self.dir.join(format!("{scope}.json"))
    }

    fn map(&mut self, kind: Kind, scope: &str) -> &mut Map {
        match kind {
            Kind::Session => self.session.entry(scope.to_string()).or_default(),
            Kind::Local => {
                if !self.local.contains_key(scope) {
                    let loaded = std::fs::read(self.file(scope))
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Map>(&b).ok())
                        .unwrap_or_default();
                    self.local.insert(scope.to_string(), loaded);
                }
                self.local.get_mut(scope).expect("inserted above")
            }
        }
    }

    pub fn get(&mut self, kind: Kind, scope: &str, key: &str) -> Option<String> {
        self.map(kind, scope).get(key).cloned()
    }

    pub fn set(&mut self, kind: Kind, scope: &str, key: &str, value: &str) -> io::Result<()> {
        self.map(kind, scope)
            .insert(key.to_string(), value.to_string());
        self.persist(kind, scope)
    }

    pub fn remove(&mut self, kind: Kind, scope: &str, key: &str) -> io::Result<()> {
        if self.map(kind, scope).remove(key).is_some() {
            self.persist(kind, scope)?;
        }
        Ok(())
    }

    pub fn clear(&mut self, kind: Kind, scope: &str) -> io::Result<()> {
        let m = self.map(kind, scope);
        if !m.is_empty() {
            m.clear();
            self.persist(kind, scope)?;
        }
        Ok(())
    }

    /// Keys in a consistent (sorted) order, for `length` / `key(i)`.
    pub fn keys(&mut self, kind: Kind, scope: &str) -> Vec<String> {
        self.map(kind, scope).keys().cloned().collect()
    }

    fn persist(&mut self, kind: Kind, scope: &str) -> io::Result<()> {
        if kind == Kind::Session {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&self.local[scope]).map_err(io::Error::other)?;
        std::fs::create_dir_all(&self.dir)?;
        let file = self.file(scope);
        let tmp = file.with_extension(format!("json.tmp{}", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &file)
    }
}
