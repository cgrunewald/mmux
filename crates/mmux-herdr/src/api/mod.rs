//! The `herdr` native module (h09): every P0/P1 export of `herdr.d.ts` (INVENTORY §2), P2 stubs, the command
//! table ([`commands`]), shared state ([`shared`]), and coarse, coalesced invalidation.
//!
//! Host contract (h13 wires it; h12 consumes the UI queue):
//! 1. `let api = HerdrApi::install(&mut rt, home, data);` once, before any mod is imported.
//! 2. Inputs: [`HerdrApi::set_theme_tokens`] (h03's derived tokens), [`HerdrApi::set_layout`] (name + the layout
//!    JSON as written), [`HerdrApi::set_themes`], [`HerdrApi::set_placement`], [`HerdrApi::set_checking`],
//!    [`HerdrApi::data_changed`] (the bridge's live data moved).
//! 3. Every frame: `rt.tick(now)`, then [`HerdrApi::poll`] (settles exec/hc/readTextFile/knownAgents, delivers
//!    mod commands, polls watched folders and the home's files every [`WATCH_POLL_MS`], then applies at most one
//!    `invalidate_all` for everything that changed since the last poll), then render `rt.take_dirty()`.
//! 4. Drain: [`HerdrApi::take_ui`] (overlays, toasts, prompt/confirm asks, UI commands → h12),
//!    [`HerdrApi::take_effects`] (sound, badge, title → app), [`HerdrApi::take_engine_commands`] (layout.* → the
//!    layout engine), [`HerdrApi::take_diags`]. Keys: [`HerdrApi::run_action`] / [`HerdrApi::run`].

pub mod commands;
pub mod data;
pub mod herdr_mod;
pub mod shared;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use boa_engine::builtins::promise::ResolvingFunctions;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::formats::keys::Action;
use crate::formats::programs::ProgramsFile;
use crate::js::{CopyId, Runtime};
use crate::types::{DataSnapshot, Diag, Effect, ExecResult, HerdrData};
use crate::Home;
use commands::{Dispatch, NeedsInput};
use shared::{SharedStore, TreeState};

/// Folder watches and the home's files are polled this often (host ms).
pub const WATCH_POLL_MS: u64 = 500;
/// At most this many folders await changes at once; the oldest is released (resolves `[]`) to make room.
pub const MAX_WATCHES: usize = 64;
/// A mod's undelivered `nextCommand` queue keeps the newest this many.
pub const MOD_QUEUE_CAP: usize = 64;
/// `hc` timeout (host ms).
pub const HC_TIMEOUT_MS: u64 = 30_000;

/// Work for the overlay layer (h12), in call order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum UiRequest {
    /// `openOverlay(spec)` → `id` (already returned to the mod). `spec` is the OverlaySpec as given; `opener` = the
    /// calling mod. h12 opens it and passes `props: {...spec.props, overlay: id}` to the mod (or the layout's mods).
    OpenOverlay {
        id: String,
        spec: Value,
        opener: Option<String>,
    },
    /// `closeOverlay(id)`.
    CloseOverlay { id: String },
    /// `notify(n)` → `id`. `note` = `{title, body?, level?, timeout?, icon?, action?}` as given; h12 shows it with
    /// the `toast` mod (props `{...note, overlay}`) and closes it after `timeout`.
    Notify { id: String, note: Value },
    /// A command needs the person: open `ask.mod_name` as a dialog with `ask.props`.
    Ask(NeedsInput),
    /// `mod.open`, `overlay.close`, `terminal.peek`, `terminal.right_click`, `app.help` with their args.
    Command { name: String, args: Value },
}

pub(crate) enum OpKind {
    /// `exec` / `hc`: resolve with `{code, stdout, stderr}`.
    Exec,
    /// `readTextFile` with `on`: `cat` on that machine; code 0 → text, else null.
    ReadRemote,
    /// `knownAgents`: program rows joined with the `command -v` output; cached per machine.
    KnownAgents {
        machine: Option<String>,
        rows: Vec<(String, Value, Vec<String>)>,
    },
}

pub(crate) struct PendingOp {
    pub copy: CopyId,
    pub rx: oneshot::Receiver<ExecResult>,
    pub deadline_ms: u64,
    pub timeout_ms: u64,
    pub kind: OpKind,
    pub resolvers: ResolvingFunctions,
}

pub(crate) struct Waiter {
    pub copy: CopyId,
    pub module: String,
    pub resolvers: ResolvingFunctions,
}

pub(crate) struct Watch {
    pub id: u64,
    pub copy: CopyId,
    pub root: PathBuf,
    pub state: TreeState,
    pub truncated: bool,
    pub resolvers: ResolvingFunctions,
}

/// A settlement to run inside a host call for `copy`.
pub(crate) enum Settle {
    Resolve(Value),
    Reject(String),
}

type Fingerprint = Vec<Option<(u64, Option<SystemTime>)>>;

#[derive(Default)]
pub(crate) struct FileCache {
    pub fp: Option<Fingerprint>,
    pub settings: Option<Map<String, Value>>,
    pub keys: Option<Vec<Value>>,
    pub programs: Option<ProgramsFile>,
    pub layouts: Option<Vec<String>>,
}

/// Everything the module's native functions share. Lives in the Boa context's host data as [`ApiRef`].
/// Rule: never hold a borrow while calling into JS.
pub struct ApiState {
    pub(crate) home: Home,
    pub(crate) user_home: PathBuf,
    pub(crate) data: Arc<dyn HerdrData>,
    pub(crate) snap: Rc<DataSnapshot>,
    pub(crate) have_snap: bool,
    pub(crate) data_dirty: bool,
    pub(crate) invalidate: bool,
    pub(crate) theme: Value,
    pub(crate) themes: Value,
    pub(crate) layout_name: Option<String>,
    pub(crate) layout: Value,
    pub(crate) placements: HashMap<CopyId, Value>,
    pub(crate) shared: SharedStore,
    pub(crate) checking: bool,
    pub(crate) agent_order: Vec<String>,
    pub(crate) ui: Vec<UiRequest>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) engine: Vec<(String, Value)>,
    pub(crate) next_id: u64,
    pub(crate) warned: HashSet<String>,
    pub(crate) diags: Vec<Diag>,
    pub(crate) pending: Vec<PendingOp>,
    pub(crate) mod_queues: HashMap<String, VecDeque<String>>,
    pub(crate) waiters: Vec<Waiter>,
    pub(crate) ready: Vec<(CopyId, ResolvingFunctions, Settle)>,
    pub(crate) watches: Vec<Watch>,
    pub(crate) last_watch_ms: Option<u64>,
    pub(crate) files: FileCache,
    pub(crate) known_agents: HashMap<Option<String>, (u64, Value)>,
}

pub type ApiRef = Rc<RefCell<ApiState>>;

impl ApiState {
    fn new(home: Home, data: Arc<dyn HerdrData>) -> Self {
        let shared = SharedStore::load(home.root());
        let user_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        ApiState {
            home,
            user_home,
            data,
            snap: Rc::new(DataSnapshot::default()),
            have_snap: false,
            data_dirty: true,
            invalidate: false,
            theme: Value::Object(Map::new()),
            themes: Value::Array(Vec::new()),
            layout_name: None,
            layout: Value::Null,
            placements: HashMap::new(),
            shared,
            checking: false,
            agent_order: Vec::new(),
            ui: Vec::new(),
            effects: Vec::new(),
            engine: Vec::new(),
            next_id: 0,
            warned: HashSet::new(),
            diags: Vec::new(),
            pending: Vec::new(),
            mod_queues: HashMap::new(),
            waiters: Vec::new(),
            ready: Vec::new(),
            watches: Vec::new(),
            last_watch_ms: None,
            files: FileCache::default(),
            known_agents: HashMap::new(),
        }
    }

    pub(crate) fn next_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}-{}", self.next_id)
    }

    /// The current snapshot (fetched lazily the first time).
    pub(crate) fn snapshot(&mut self) -> Rc<DataSnapshot> {
        if !self.have_snap {
            self.snap = Rc::new(self.data.snapshot());
            self.have_snap = true;
            self.data_dirty = false;
        }
        self.snap.clone()
    }

    pub(crate) fn warn_once(&mut self, key: String, d: Diag) -> Option<Diag> {
        self.warned.insert(key).then_some(d)
    }

    /// `"<mod>.<cmd>"`: hand to every copy of `module` waiting in `nextCommand()`, else queue (newest 64).
    pub(crate) fn deliver(&mut self, module: &str, command: &str) {
        let (waiting, rest): (Vec<Waiter>, Vec<Waiter>) = std::mem::take(&mut self.waiters)
            .into_iter()
            .partition(|w| w.module == module);
        self.waiters = rest;
        if waiting.is_empty() {
            let q = self.mod_queues.entry(module.to_string()).or_default();
            q.push_back(command.to_string());
            while q.len() > MOD_QUEUE_CAP {
                q.pop_front();
            }
            return;
        }
        for w in waiting {
            self.ready
                .push((w.copy, w.resolvers, Settle::Resolve(Value::from(command))));
        }
    }

    /// Runs one command (from a mod's `run()` or a key). Returns a diag to file, if any.
    pub(crate) fn dispatch(&mut self, name: &str, args: &Value, from: &str) -> Option<Diag> {
        let snap = self.snapshot();
        match commands::route(name, args, &snap) {
            Dispatch::Mmux { cmd, args } => match self.data.run(&cmd, args) {
                Ok(_) => None,
                Err(e) => Some(Diag::warn(from, format!("{name}: {e}"))),
            },
            Dispatch::Engine { name, args } => {
                self.engine.push((name, args));
                None
            }
            Dispatch::Ui { name, args } => {
                self.ui.push(UiRequest::Command { name, args });
                None
            }
            Dispatch::NeedsInput(ask) => {
                self.ui.push(UiRequest::Ask(ask));
                None
            }
            Dispatch::ModCommand { module, command } => {
                self.deliver(&module, &command);
                None
            }
            Dispatch::Unmapped { name } => self.warn_once(
                format!("unmapped:{name}"),
                Diag::warn(
                    from,
                    format!("run({name:?}): no such command in mmux; ignored"),
                ),
            ),
            Dispatch::BadArgs { name, msg } => {
                self.warn_once(format!("args:{name}:{msg}"), Diag::warn(from, msg))
            }
        }
    }

    fn file_fingerprint(&self) -> Fingerprint {
        let root = self.home.root();
        let fp = |p: PathBuf| {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.len(), m.modified().ok()))
        };
        vec![
            fp(root.join("settings.json")),
            fp(root.join("keys.json")),
            fp(root.join("keys.macos.json")),
            fp(root.join("programs.json")),
            fp(self.home.layouts_dir()),
        ]
    }

    pub(crate) fn settings_file(&mut self) -> Map<String, Value> {
        if self.files.settings.is_none() {
            let v = match self.home.load_settings() {
                Ok(p) => p.value.raw,
                Err(ds) => {
                    self.diags.extend(ds);
                    Map::new()
                }
            };
            self.files.settings = Some(v);
        }
        self.files.settings.clone().unwrap_or_default()
    }

    pub(crate) fn keys_rows(&mut self) -> Vec<Value> {
        if !self.snapshot().keys.is_empty() {
            return self.snap.keys.clone();
        }
        if self.files.keys.is_none() {
            let rows = match self.home.load_keys(cfg!(target_os = "macos")) {
                Ok(p) => data::keys_rows(&p.value),
                Err(ds) => {
                    self.diags.extend(ds);
                    Vec::new()
                }
            };
            self.files.keys = Some(rows);
        }
        self.files.keys.clone().unwrap_or_default()
    }

    pub(crate) fn programs(&mut self) -> ProgramsFile {
        if self.files.programs.is_none() {
            let p = match self.home.load_programs() {
                Ok(p) => p.value,
                Err(ds) => {
                    self.diags.extend(ds);
                    ProgramsFile::default()
                }
            };
            self.files.programs = Some(p);
        }
        self.files.programs.clone().unwrap_or_default()
    }

    pub(crate) fn layouts(&mut self) -> Vec<String> {
        if self.files.layouts.is_none() {
            self.files.layouts = Some(data::layouts_list(self.home.layouts()));
        }
        self.files.layouts.clone().unwrap_or_default()
    }
}

/// The Rust-side handle to the `herdr` module (cheap to clone; `!Send`, lives with the [`Runtime`]).
#[derive(Clone)]
pub struct HerdrApi {
    state: ApiRef,
}

impl HerdrApi {
    /// Registers the `herdr` module in `rt` and puts its state in the context's host data.
    pub fn install(rt: &mut Runtime, home: Home, data: Arc<dyn HerdrData>) -> HerdrApi {
        let state: ApiRef = Rc::new(RefCell::new(ApiState::new(home, data)));
        rt.context().insert_data(state.clone());
        rt.register_native_module("herdr", herdr_mod::build_exports);
        HerdrApi { state }
    }

    pub fn state(&self) -> &ApiRef {
        &self.state
    }

    /// `theme()`: the derived theme tokens (h03). Every copy re-renders.
    pub fn set_theme_tokens(&self, tokens: BTreeMap<String, String>) {
        let mut s = self.state.borrow_mut();
        s.theme = Value::Object(
            tokens
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect(),
        );
        s.invalidate = true;
    }

    /// `themes()` rows `{name, light, colors}` (P2; `[]` until set).
    pub fn set_themes(&self, themes: Value) {
        let mut s = self.state.borrow_mut();
        s.themes = themes;
        s.invalidate = true;
    }

    /// The shown layout: its name (`shared("layout")`, `layoutOptions()` choices) and its tree as written with
    /// saved clicks (`layout()`). `None` = herdr off.
    pub fn set_layout(&self, name: Option<String>, tree: Value) {
        let mut s = self.state.borrow_mut();
        s.layout_name = name;
        s.layout = tree;
        s.invalidate = true;
    }

    /// `placement()` for a floating copy (`None` = not floating → `null`).
    pub fn set_placement(&self, copy: CopyId, placement: Option<Value>) {
        let mut s = self.state.borrow_mut();
        match placement {
            Some(p) => s.placements.insert(copy, p),
            None => s.placements.remove(&copy),
        };
        s.invalidate = true;
    }

    /// `checking()`.
    pub fn set_checking(&self, on: bool) {
        self.state.borrow_mut().checking = on;
    }

    /// The bridge's live data changed: the next [`Self::poll`] re-reads the snapshot and, when its `generation`
    /// moved, re-renders every copy (once).
    pub fn data_changed(&self) {
        self.state.borrow_mut().data_dirty = true;
    }

    /// The order `setAgentOrder` last set.
    pub fn agent_order(&self) -> Vec<String> {
        self.state.borrow().agent_order.clone()
    }

    /// Delivers `command` to `module`'s `nextCommand()` (a key bound to `"<mod>.<cmd>"`, or `"focus"`).
    pub fn deliver(&self, module: &str, command: &str) {
        self.state.borrow_mut().deliver(module, command);
    }

    /// Runs a command as a key would. Diags go to [`Self::take_diags`].
    pub fn run(&self, name: &str, args: &Value) {
        let mut s = self.state.borrow_mut();
        if let Some(d) = s.dispatch(name, args, "keys.json") {
            s.diags.push(d);
        }
    }

    /// Runs a keys.json action. `false` for `send:`/`terminal` actions (not commands: the caller handles them).
    pub fn run_action(&self, action: &Action) -> bool {
        match commands::action_args(action) {
            Some((name, args)) => {
                self.run(&name, &args);
                true
            }
            None => false,
        }
    }

    pub fn take_ui(&self) -> Vec<UiRequest> {
        std::mem::take(&mut self.state.borrow_mut().ui)
    }

    pub fn take_effects(&self) -> Vec<Effect> {
        std::mem::take(&mut self.state.borrow_mut().effects)
    }

    /// `(herdr name, args)` of layout commands for the layout engine.
    pub fn take_engine_commands(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.state.borrow_mut().engine)
    }

    /// Diags filed outside a JS call (file parse errors, key-run warnings). JS-side warnings go to the runtime's.
    pub fn take_diags(&self) -> Vec<Diag> {
        std::mem::take(&mut self.state.borrow_mut().diags)
    }

    /// Pending async calls (exec, hc, remote reads, knownAgents) not yet settled.
    pub fn pending_ops(&self) -> usize {
        self.state.borrow().pending.len()
    }

    /// Folders awaiting changes.
    pub fn watch_count(&self) -> usize {
        self.state.borrow().watches.len()
    }

    /// Once per frame, after `rt.tick(now)`: settles finished async calls, delivers mod commands, polls watched
    /// folders and the home's files (every [`WATCH_POLL_MS`]), refreshes the snapshot when the data changed, and
    /// marks every copy dirty at most once for all invalidations since the last poll.
    pub fn poll(&self, rt: &mut Runtime) {
        herdr_mod::poll(&self.state, rt);
    }
}
