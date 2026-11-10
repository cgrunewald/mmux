//! The runtime gate: the engine asks it before each capability call a mod makes (`exec`, `hc`,
//! `writeTextFile` in `api/herdr_mod.rs`, `fetch` in `js/host.rs`).
//!
//! The calling mod is the one whose code runs (`js::runtime::current_mod`: the view copy's mod, the mod being
//! evaluated, or the copy an `await` continuation / timer belongs to). The gate is off until the host installs
//! it ([`Engine::set_mod_gate`]); the app does at engine start, tests and `mmux herdr check` (which never runs
//! `exec`/`hc`) do not. A denied call does not run: `exec`/`hc` resolve `{code: 126, stderr: <why>}`, `fetch`
//! and `writeTextFile` reject, and a warning naming the bundle and `mmux herdr audit <name>` is filed (once per
//! bundle per [`NOTICE_EVERY_MS`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Instant, SystemTime};

use boa_engine::Context;

use super::bundle::{self, Fingerprint};
use super::state::{self, Deny, State};
use super::Kind;
use crate::js::host;
use crate::js::runtime::current_mod;
use crate::types::Diag;

/// The `file` of the one-time mod review notice diagnostic (the app toasts it as info, as it is).
pub const NOTICE_FILE: &str = "mod-review";

/// One notice per bundle per minute.
pub const NOTICE_EVERY_MS: u128 = 60_000;

pub struct Gate {
    root: PathBuf,
    embedded: BTreeMap<String, String>,
    state: Result<State, String>,
    state_fp: Option<(u64, Option<SystemTime>)>,
    /// mod → (fingerprint of its files, file list, hash).
    hashes: HashMap<String, Cached>,
    notices: HashMap<String, Instant>,
    /// Calls decided (for tests / diagnostics): (mod, kind, allowed).
    pub log: Vec<(Option<String>, Kind, bool)>,
}

pub type GateRef = Rc<RefCell<Gate>>;

/// A mod's files when last hashed, their stats, and the hash.
type Cached = (Fingerprint, Vec<(String, PathBuf)>, String);

fn file_fp(p: &std::path::Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(p)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

impl Gate {
    /// `embedded`: [`state::embedded_hashes`] of the defaults this binary seeds.
    pub fn new(root: impl Into<PathBuf>, embedded: BTreeMap<String, String>) -> Gate {
        let root = root.into();
        let mut g = Gate {
            root,
            embedded,
            state: Ok(State::fresh()),
            state_fp: None,
            hashes: HashMap::new(),
            notices: HashMap::new(),
            log: Vec::new(),
        };
        g.reload_state(true);
        g
    }

    /// Re-reads the store when it changed on disk (`mmux herdr approve` while the app runs).
    fn reload_state(&mut self, force: bool) {
        let p = state::path(&self.root);
        let fp = file_fp(&p);
        if !force && fp == self.state_fp {
            return;
        }
        self.state_fp = fp;
        self.state = match state::load(&self.root) {
            Ok(Some(s)) => Ok(s),
            Ok(None) => Ok(State::fresh()),
            Err(e) => Err(e),
        };
    }

    /// Current hash of `module` (re-hashed only when a file's size or mtime changed, or files came or went).
    fn hash(&mut self, module: &str) -> Option<String> {
        if let Some((fp, files, h)) = self.hashes.get(module) {
            // same file list + same stats → same hash; a new/removed file in the folder shows in the walk below
            let dir_files = bundle::mod_files_shallow(&self.root, module);
            let same_list = dir_files
                .iter()
                .all(|(r, _)| files.iter().any(|(fr, _)| fr == r))
                && files
                    .iter()
                    .filter(|(r, _)| r.starts_with(&format!("mods/{module}/")))
                    .count()
                    == dir_files.len();
            if same_list && bundle::fingerprint(files) == *fp {
                return Some(h.clone());
            }
        }
        let files = bundle::mod_files(&self.root, module);
        if files.is_empty() {
            self.hashes.remove(module);
            return None;
        }
        let h = bundle::hash_files(&files);
        let fp = bundle::fingerprint(&files);
        self.hashes
            .insert(module.to_string(), (fp, files, h.clone()));
        Some(h)
    }

    /// Allowed, or why not.
    pub fn decide(&mut self, module: Option<&str>, kind: Kind) -> Result<(), Deny> {
        self.reload_state(false);
        let st = match &self.state {
            Ok(s) => s.clone(),
            Err(e) => {
                // fail closed, except for first-party mods
                let e = e.clone();
                if let Some(m) = module {
                    if let Some(h) = self.hash(m) {
                        if self.embedded.get(m) == Some(&h) {
                            return Ok(());
                        }
                    }
                }
                return Err(Deny::Store(e));
            }
        };
        let embedded = self.embedded.clone();
        let r = state::decide(&st, &embedded, module, kind, &mut |m| self.hash(m));
        self.log.push((module.map(str::to_string), kind, r.is_ok()));
        r
    }

    /// Whether a notice for `subject` is due now (and records it).
    fn notice_due(&mut self, subject: &str) -> bool {
        let now = Instant::now();
        match self.notices.get(subject) {
            Some(t) if now.duration_since(*t).as_millis() < NOTICE_EVERY_MS => false,
            _ => {
                self.notices.insert(subject.to_string(), now);
                true
            }
        }
    }
}

/// Checks a capability call by the mod whose code is running. `Ok` when allowed (or no gate is installed);
/// `Err(message)` when denied (a rate-limited warning is filed too).
pub fn check(ctx: &Context, kind: Kind) -> Result<(), String> {
    let Some(g) = ctx.get_data::<GateRef>().cloned() else {
        return Ok(());
    };
    let module = current_mod(ctx);
    let r = g.borrow_mut().decide(module.as_deref(), kind);
    let Err(deny) = r else {
        return Ok(());
    };
    let msg = deny.message(module.as_deref(), kind);
    let subject = deny.subject(module.as_deref());
    tracing::debug!(target: "mmux_herdr", module = module.as_deref().unwrap_or("-"), kind = ?kind, "mod capability denied");
    if g.borrow_mut().notice_due(&subject) {
        // rate-limited like the user's warning: one line per subject per notice window
        tracing::warn!(target: "mmux_herdr", module = module.as_deref().unwrap_or("-"), kind = ?kind, reason = %msg, "mod capability denied by the review gate");
        let file = module
            .as_deref()
            .map(|m| format!("mods/{m}"))
            .unwrap_or_else(|| "herdr".into());
        host::push_diag(ctx, Diag::warn(file, msg.clone()));
    }
    Err(msg)
}

/// The gate installed in `ctx`, if any (tests read its log).
pub fn installed(ctx: &Context) -> Option<GateRef> {
    ctx.get_data::<GateRef>().cloned()
}

impl crate::Engine {
    /// Turns the mod review gate on for this engine (mod-audit). `notice`: a one-time message for the user (the
    /// grandfathering notice from [`state::prepare`]): an info diagnostic from file [`NOTICE_FILE`], which the
    /// app shows as an info toast.
    pub fn set_mod_gate(&mut self, gate: Gate, notice: Option<String>) {
        let ctx = self.rt.context();
        ctx.insert_data::<GateRef>(Rc::new(RefCell::new(gate)));
        if let Some(n) = notice {
            host::push_diag(ctx, Diag::info(NOTICE_FILE, n));
        }
    }

    /// The installed gate (tests).
    pub fn mod_gate(&mut self) -> Option<GateRef> {
        installed(self.rt.context())
    }
}

/// What the app does at engine start: [`state::prepare`] (grandfathering once, first-party records), then
/// installs the gate on the engine thread before any mod runs (jobs run in order, so this precedes the first
/// layout load). `embedded_files`: the defaults this binary seeds (`seed.rs` `FILES`). The short one-time notice
/// reaches the app with the first frame's diagnostics; the full one goes to the log.
pub fn install(
    handle: &crate::EngineHandle,
    root: &std::path::Path,
    embedded_files: &[(&str, &[u8])],
) {
    let embedded = state::embedded_hashes(embedded_files);
    let prep = state::prepare(root, &embedded);
    let toast = match &prep.error {
        Some(e) => Some({
            tracing::error!(target: "mmux_herdr", err = %e, "mod review store unreadable; only first-party mods may run commands");
            format!(
            "Mod review: cannot read {e}. Only mmux's own mods may run commands until it is fixed or removed"
        )
        }),
        None => {
            if let Some(full) = prep.notice() {
                tracing::info!("{full}");
            }
            prep.toast()
        }
    };
    let root = root.to_path_buf();
    handle.post(move |e| e.set_mod_gate(Gate::new(root, embedded), toast));
}
