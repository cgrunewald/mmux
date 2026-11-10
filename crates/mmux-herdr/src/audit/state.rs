//! The approvals store: `<home>/.state/approvals.json`.
//!
//! - A **bundle** is what one `mmux herdr add` installed (its layouts, mods, themes), or, for content that was
//!   there before mod review existed, a group made at migration (a layout + the mods it names, else one mod).
//! - Approval is per bundle: the hash of each of its mods at approval time + the capability kinds approved. A
//!   call is allowed only while every mod of the bundle still hashes the same ([`decide`]).
//! - **First-party**: mods mmux seeds (`crates/mmux-herdr/defaults/`) whose files equal the embedded copy, or
//!   equal a copy that was verified as embedded earlier (so an mmux upgrade that changes a default does not
//!   strand the old seeded copy, which seeding never overwrites).
//! - **Grandfathered**: on the first run with this feature, every other mod already in the home is recorded at
//!   its current hash, all kinds allowed, and a one-time notice lists them. Any later change needs approval.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::bundle::{self, Origin};
use super::{kind_summary, Finding, Kind};

pub const FILE: &str = ".state/approvals.json";
pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Reviewed and approved by the person (`add` / `approve`).
    Approved,
    /// Installed before mod review existed; allowed at the hash it had then.
    Grandfathered,
    /// Installed but not approved (files kept from an earlier install, or approval refused later).
    Pending,
    /// Approval taken back (`revoke`).
    Revoked,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Approved => "approved",
            Status::Grandfathered => "grandfathered",
            Status::Pending => "pending",
            Status::Revoked => "revoked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleRec {
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// Mod → hash when approved / recorded.
    #[serde(default)]
    pub mods: BTreeMap<String, String>,
    #[serde(default)]
    pub layouts: Vec<String>,
    #[serde(default)]
    pub themes: Vec<String>,
    /// Kinds allowed: kind names, or `"*"` (grandfathered, or a dynamic finding was approved).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// [`bundle::bundle_hash`] of `mods`.
    #[serde(default)]
    pub hash: String,
    /// Hash of the mods as fetched from `origin` (GitHub links are valid while the files still match it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_hash: Option<String>,
    /// `"12 exec, 2 hc"` at approval time.
    #[serde(default)]
    pub summary: String,
    /// Unix seconds.
    #[serde(default)]
    pub at: u64,
}

impl BundleRec {
    pub fn allows(&self, k: Kind) -> bool {
        self.kinds.iter().any(|x| x == "*" || x == k.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub version: u32,
    /// The pre-feature contents were grandfathered (done once per home).
    #[serde(default)]
    pub migrated: bool,
    /// Seeded mods verified equal to an embedded copy: mod → hash.
    #[serde(default)]
    pub first_party: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub bundles: BTreeMap<String, BundleRec>,
    /// No one-time grandfathering notice for this home: someone already told the user (the UI test fixture
    /// homes stand for setups that migrated earlier and carry `{"quiet": true}`). Grandfathering still happens.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
}

pub fn path(root: &Path) -> PathBuf {
    root.join(FILE)
}

/// The store; `Ok(None)` when there is none yet. A file that does not parse is an error (callers fail closed).
pub fn load(root: &Path) -> Result<Option<State>, String> {
    let p = path(root);
    match std::fs::read_to_string(&p) {
        Ok(t) => serde_json::from_str(&t)
            .map(Some)
            .map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Writes the store atomically (temp file + rename).
pub fn save(root: &Path, s: &State) -> Result<(), String> {
    let p = path(root);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = p.with_extension(format!("json.tmp{}", std::process::id()));
    let mut text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    text.push('\n');
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Embedded defaults (`seed.rs` `FILES`) → mod → hash, hashed exactly like a mod folder in a home.
pub fn embedded_hashes(files: &[(&str, &[u8])]) -> BTreeMap<String, String> {
    let mut by_mod: BTreeMap<&str, Vec<(&str, &[u8])>> = BTreeMap::new();
    for (p, b) in files {
        let Some((name, file)) = p.strip_prefix("mods/").and_then(|r| r.split_once('/')) else {
            continue;
        };
        if name.is_empty() || file.rsplit('/').next() == Some(".DS_Store") {
            continue;
        }
        by_mod.entry(name).or_default().push((p, b));
    }
    by_mod
        .into_iter()
        .map(|(m, files)| (m.to_string(), bundle::hash_bytes(files)))
        .collect()
}

impl State {
    /// An empty store of the current version.
    pub fn fresh() -> State {
        State {
            version: VERSION,
            ..State::default()
        }
    }

    /// The bundle that owns `module` (last `add` wins; a mod is in one bundle).
    pub fn owner(&self, module: &str) -> Option<(&String, &BundleRec)> {
        self.bundles
            .iter()
            .find(|(_, b)| b.mods.contains_key(module))
    }

    /// Whether `module` with current hash `h` is first-party.
    pub fn is_first_party(
        &self,
        embedded: &BTreeMap<String, String>,
        module: &str,
        h: &str,
    ) -> bool {
        embedded.get(module).is_some_and(|e| e == h)
            || self.first_party.get(module).is_some_and(|s| s.contains(h))
    }

    /// Removes `mods` from every bundle but `keep` (a new `add` took them over). A bundle left with nothing is
    /// dropped.
    pub fn take_over(&mut self, keep: &str, mods: &[String]) {
        for (name, b) in self.bundles.iter_mut() {
            if name == keep {
                continue;
            }
            let before = b.mods.len();
            for m in mods {
                b.mods.remove(m);
            }
            if b.mods.len() != before {
                b.hash = bundle::bundle_hash(&b.mods);
            }
        }
        self.bundles
            .retain(|n, b| n == keep || !b.mods.is_empty() || !b.layouts.is_empty());
    }
}

/// Kinds to approve for `findings`: each kind found; `*` when a dynamic finding is approved (it can be any).
pub fn kinds_for(findings: &[Finding]) -> Vec<String> {
    if findings.iter().any(|f| f.kind == Kind::Dynamic) {
        return vec!["*".into()];
    }
    let set: BTreeSet<&str> = findings.iter().map(|f| f.kind.as_str()).collect();
    set.into_iter().map(str::to_string).collect()
}

/// A record for an approved bundle.
pub fn approved_rec(
    origin: Option<Origin>,
    mods: BTreeMap<String, String>,
    contents: &bundle::Contents,
    findings: &[Finding],
    origin_hash: Option<String>,
) -> BundleRec {
    BundleRec {
        status: Status::Approved,
        origin,
        hash: bundle::bundle_hash(&mods),
        mods,
        layouts: contents.layouts.clone(),
        themes: contents.themes.clone(),
        kinds: kinds_for(findings),
        origin_hash,
        summary: kind_summary(findings),
        at: now_secs(),
    }
}

// ---------------------------------------------------------------------------------------------- prepare

/// What [`prepare`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prepared {
    /// Bundles grandfathered now: (name, mods, capability summary).
    pub grandfathered: Vec<(String, Vec<String>, String)>,
    /// The store could not be read: everything but first-party mods is denied until it is fixed.
    pub error: Option<String>,
    /// The home asked for no notice ([`State::quiet`]).
    pub quiet: bool,
}

/// How many bundle names a toast lists before "+N more".
const TOAST_NAMES: usize = 3;

impl Prepared {
    /// Grandfathered bundles whose code can run something (exec, hc, fetch, file writes).
    fn capable(&self) -> Vec<&(String, Vec<String>, String)> {
        self.grandfathered
            .iter()
            .filter(|(_, _, s)| s != "none")
            .collect()
    }

    /// The one-time notice in full (the CLI prints it; the app logs it): every grandfathered bundle that can
    /// run something, with its counts. `None` when nothing was grandfathered, nothing can run anything, or the
    /// home is quiet.
    pub fn notice(&self) -> Option<String> {
        let caps = self.capable();
        if self.quiet || caps.is_empty() {
            return None;
        }
        let list: Vec<String> = caps.iter().map(|(n, _, s)| format!("{n} ({s})")).collect();
        Some(format!(
            "mod review is on. Installed before it and still allowed as they are now: {}. Review: mmux herdr audit \
             {} (all: mmux herdr audit --installed); revoke: mmux herdr revoke <name>. Any change to them needs \
             mmux herdr approve <name>.",
            list.join(", "),
            caps[0].0
        ))
    }

    /// The same notice, short enough for a toast: how many, the first few names, where to look.
    pub fn toast(&self) -> Option<String> {
        let caps = self.capable();
        if self.quiet || caps.is_empty() {
            return None;
        }
        let names: Vec<&str> = caps
            .iter()
            .take(TOAST_NAMES)
            .map(|(n, _, _)| n.as_str())
            .collect();
        let more = caps.len().saturating_sub(TOAST_NAMES);
        Some(format!(
            "Mod review is on. {} installed {} can run commands — still allowed: {}{}. Review them: mmux herdr audit --installed",
            caps.len(),
            if caps.len() == 1 { "skin" } else { "skins" },
            names.join(", "),
            if more > 0 { format!(" (+{more} more)") } else { String::new() }
        ))
    }
}

/// Run by every entry point before mods run (the app's engine start, every `mmux herdr` command but `check`):
/// grandfathers a home's pre-feature contents once, and records seeded mods that match the embedded copy.
pub fn prepare(root: &Path, embedded: &BTreeMap<String, String>) -> Prepared {
    let mut out = Prepared::default();
    let mut st = match load(root) {
        Ok(Some(s)) => s,
        Ok(None) => State::fresh(),
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    let before = st.clone();
    out.quiet = st.quiet;
    let mods = bundle::contents(root).mods;
    let hashes = bundle::mod_hashes(root, &mods);
    for (m, h) in &hashes {
        if embedded.get(m).is_some_and(|e| e == h) {
            st.first_party
                .entry(m.clone())
                .or_default()
                .insert(h.clone());
        }
    }
    if !st.migrated {
        st.migrated = true;
        for (name, group) in grandfather_groups(root, embedded, &st, &hashes) {
            let mods: BTreeMap<String, String> = group
                .iter()
                .filter_map(|m| hashes.get(m).map(|h| (m.clone(), h.clone())))
                .collect();
            let findings = bundle::audit_mods(root, &group);
            let summary = kind_summary(&findings);
            out.grandfathered
                .push((name.clone(), group.clone(), summary.clone()));
            let layouts = if root.join("layouts").join(format!("{name}.json")).is_file() {
                vec![name.clone()]
            } else {
                Vec::new()
            };
            st.bundles.insert(
                name,
                BundleRec {
                    status: Status::Grandfathered,
                    origin: None,
                    hash: bundle::bundle_hash(&mods),
                    mods,
                    layouts,
                    themes: Vec::new(),
                    kinds: vec!["*".into()],
                    origin_hash: None,
                    summary,
                    at: now_secs(),
                },
            );
        }
    }
    if !out.grandfathered.is_empty() {
        tracing::info!(target: "mmux_herdr", bundles = out.grandfathered.len(), "mod review: grandfathered pre-existing mods");
    }
    if st != before {
        if let Err(e) = save(root, &st) {
            tracing::error!(target: "mmux_herdr", err = %e, "mod review: saving the approvals store failed");
            out.error = Some(e);
        }
    }
    out
}

/// Pre-feature mods (not first-party, not in a bundle) grouped for grandfathering: each layout takes the mods
/// it names (and the mods those name in their code, by literal `"name"`), sorted by layout; the rest stand
/// alone. Grouping is presentation only: each group is still checked file by file.
fn grandfather_groups(
    root: &Path,
    embedded: &BTreeMap<String, String>,
    st: &State,
    hashes: &BTreeMap<String, String>,
) -> BTreeMap<String, Vec<String>> {
    let cands: BTreeSet<String> = hashes
        .iter()
        .filter(|(m, h)| !st.is_first_party(embedded, m, h) && st.owner(m).is_none())
        .map(|(m, _)| m.clone())
        .collect();
    let mut left = cands.clone();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // mod → the candidate mods its JS names
    let names_in_code = |m: &str| -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for (rel, abs) in bundle::mod_files(root, m) {
            if !(rel.ends_with(".js") || rel.ends_with(".mjs")) {
                continue;
            }
            let Ok(src) = std::fs::read_to_string(abs) else {
                continue;
            };
            for c in &cands {
                if c != m && (src.contains(&format!("\"{c}\"")) || src.contains(&format!("'{c}'")))
                {
                    found.insert(c.clone());
                }
            }
        }
        found
    };
    for layout in bundle::contents(root).layouts {
        let Ok(text) = std::fs::read_to_string(root.join("layouts").join(format!("{layout}.json")))
        else {
            continue;
        };
        let mut named: BTreeSet<String> = BTreeSet::new();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            collect_strings(&v, &mut |s| {
                if left.contains(s) {
                    named.insert(s.to_string());
                }
            });
        }
        // closure through names in code
        let mut queue: Vec<String> = named.iter().cloned().collect();
        while let Some(m) = queue.pop() {
            for n in names_in_code(&m) {
                if left.contains(&n) && named.insert(n.clone()) {
                    queue.push(n);
                }
            }
        }
        if named.is_empty() {
            continue;
        }
        for m in &named {
            left.remove(m);
        }
        groups.insert(layout, named.into_iter().collect());
    }
    for m in left {
        groups.entry(m.clone()).or_default().push(m);
    }
    groups
}

fn collect_strings(v: &serde_json::Value, f: &mut impl FnMut(&str)) {
    match v {
        serde_json::Value::String(s) => f(s),
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_strings(x, f)),
        serde_json::Value::Object(o) => o.values().for_each(|x| collect_strings(x, f)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------- decide

/// Why a call is denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deny {
    /// Code not attributable to a mod.
    NoMod,
    /// The store could not be read.
    Store(String),
    /// The mod is in no bundle (dropped into the home by hand).
    Unknown { module: String },
    /// The bundle is pending or revoked.
    NotApproved { bundle: String, status: Status },
    /// A mod of the bundle changed (or is gone) since approval.
    Changed { bundle: String, mods: Vec<String> },
    /// The bundle was approved, but not for this kind.
    Kind { bundle: String },
}

impl Deny {
    /// The name to pass to `mmux herdr audit`.
    pub fn subject(&self, module: Option<&str>) -> String {
        match self {
            Deny::NotApproved { bundle, .. }
            | Deny::Changed { bundle, .. }
            | Deny::Kind { bundle } => bundle.clone(),
            Deny::Unknown { module } => module.clone(),
            _ => module.unwrap_or("--installed").to_string(),
        }
    }

    pub fn message(&self, module: Option<&str>, kind: Kind) -> String {
        let who = match module {
            Some(m) => format!("mod {m:?}"),
            None => "code outside a mod".to_string(),
        };
        let s = self.subject(module);
        let why = match self {
            Deny::NoMod => "it is not attributable to a mod".to_string(),
            Deny::Store(e) => format!("the approvals file cannot be read ({e})"),
            Deny::Unknown { .. } => {
                "it was not installed with mmux herdr add, so nobody approved it".to_string()
            }
            Deny::NotApproved { bundle, status } => {
                format!("bundle {bundle} is {}", status.as_str())
            }
            Deny::Changed { bundle, mods } => format!(
                "bundle {bundle} changed since it was approved (an update or an edit of {})",
                mods.join(", ")
            ),
            Deny::Kind { bundle } => format!("bundle {bundle} was not approved for {kind}"),
        };
        match self {
            Deny::NoMod => format!("{kind} blocked for {who}: {why}. See: mmux herdr audit --installed"),
            Deny::Store(_) => format!(
                "{kind} blocked for {who}: {why}. Fix or delete {FILE} in the herdr home, then: mmux herdr audit --installed"
            ),
            _ => format!(
                "{kind} blocked for {who}: {why}. Review: mmux herdr audit {s} — then allow it: mmux herdr approve {s}"
            ),
        }
    }
}

/// The decision for a call of `kind` by `module`. `hash` returns a mod's current hash (cached by the gate).
pub fn decide(
    st: &State,
    embedded: &BTreeMap<String, String>,
    module: Option<&str>,
    kind: Kind,
    hash: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<(), Deny> {
    let Some(m) = module else {
        return Err(Deny::NoMod);
    };
    let cur = hash(m);
    if let Some(h) = &cur {
        if st.is_first_party(embedded, m, h) {
            return Ok(());
        }
    }
    let Some((name, b)) = st.owner(m) else {
        return Err(Deny::Unknown {
            module: m.to_string(),
        });
    };
    if !matches!(b.status, Status::Approved | Status::Grandfathered) {
        return Err(Deny::NotApproved {
            bundle: name.clone(),
            status: b.status,
        });
    }
    let changed: Vec<String> = b
        .mods
        .iter()
        .filter(|(bm, bh)| {
            let now = if bm.as_str() == m {
                cur.clone()
            } else {
                hash(bm)
            };
            now.as_deref() != Some(bh.as_str())
        })
        .map(|(bm, _)| bm.clone())
        .collect();
    if !changed.is_empty() {
        return Err(Deny::Changed {
            bundle: name.clone(),
            mods: changed,
        });
    }
    if !b.allows(kind) {
        return Err(Deny::Kind {
            bundle: name.clone(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------- status

/// One row of `audit --installed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub name: String,
    /// `first-party`, `approved`, `grandfathered`, `pending`, `revoked`, `changed`, `unapproved`.
    pub status: String,
    pub mods: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl Row {
    /// Runs as is (first-party, or approved/grandfathered and unchanged).
    pub fn ok(&self) -> bool {
        matches!(
            self.status.as_str(),
            "first-party" | "approved" | "grandfathered"
        )
    }
}

/// Status of everything in a home: bundles from the store, first-party mods, and unowned mods.
pub fn rows(root: &Path, st: &State, embedded: &BTreeMap<String, String>) -> Vec<Row> {
    let mods = bundle::contents(root).mods;
    let hashes = bundle::mod_hashes(root, &mods);
    let mut out = Vec::new();
    let mut owned: BTreeSet<&str> = BTreeSet::new();
    for (name, b) in &st.bundles {
        let changed: Vec<String> = b
            .mods
            .iter()
            .filter(|(m, h)| hashes.get(*m) != Some(*h))
            .map(|(m, _)| m.clone())
            .collect();
        owned.extend(b.mods.keys().map(String::as_str));
        let status = if !changed.is_empty()
            && matches!(b.status, Status::Approved | Status::Grandfathered)
        {
            "changed".to_string()
        } else {
            b.status.as_str().to_string()
        };
        out.push(Row {
            name: name.clone(),
            status,
            mods: b.mods.keys().cloned().collect(),
            changed,
            summary: b.summary.clone(),
            origin: b.origin.as_ref().map(Origin::describe),
        });
    }
    let mut first = Vec::new();
    for (m, h) in &hashes {
        if owned.contains(m.as_str()) {
            continue;
        }
        if st.is_first_party(embedded, m, h) {
            first.push(m.clone());
            continue;
        }
        let findings = bundle::audit_mods(root, std::slice::from_ref(m));
        out.push(Row {
            name: m.clone(),
            status: "unapproved".into(),
            mods: vec![m.clone()],
            changed: Vec::new(),
            summary: kind_summary(&findings),
            origin: None,
        });
    }
    if !first.is_empty() {
        out.push(Row {
            name: "(mmux defaults)".into(),
            status: "first-party".into(),
            summary: "seeded by mmux, unchanged".into(),
            mods: first,
            changed: Vec::new(),
            origin: None,
        });
    }
    out
}
