//! f64 (harness/apps/CONTRACTS.md §19.5): JS key bindings on Boa.
//!
//! ```text
//!  key ─▶ `js "<snippet>"` | `js-file <path>` | [[keys.command]] type = "js"
//!     ─▶ Effect::RunJs ─▶ Engine::run ─▶ thread "mmux-js": ONE warm Boa context (globals survive runs)
//!          (async () => { <snippet> })()          limits (limits.rs, the vendored Boa interrupt): every
//!            │  mmux.commands.run / .list           loop back edge, JS call and builtin loop is a check point;
//!            │  mmux.machine(n).call/request/...    every 1024 the poll reads Esc + the CPU clock, the heap
//!            │  mmux.notify / state / prompt        meter (heap.rs) flags growth past [js] memory_mb at once.
//!            ▼                                      Callbacks of builtins and promise jobs included.
//!          Host (UI: mmux-ffi; headless: `mmux js`) answers each call (sync, or later via Reply)
//!     ◀─ Outcome { Ok(json) | Error | Killed | Cancelled | OutOfMemory }  ─▶ Host::finished (toast + log)
//! ```
//!
//! Sandbox: the context has no fs, process, network, timers or module loader; the only way out is
//! the [`Host`]. Identity of a snippet = the user (the same authority as the `mmux` CLI on the
//! user's own machines). Logs never carry snippet text, `console.log` arguments or error messages
//! above `trace` (they can quote the snippet); `debug` has ids, sizes, outcome kinds and timings.
//! A run that is killed (budget) or cancelled mid-execution leaves the VM mid-instruction, so the
//! context is dropped and rebuilt for the next run (globals are lost then, and on config reload).

mod engine;
pub mod heap;
pub mod json;
pub mod limits;
mod natives;
pub mod nesting;
mod path;

use std::path::PathBuf;
use std::sync::mpsc;

pub use engine::{Engine, NEVER_SETTLES};

/// Every binary that links mmux-js meters its heap per thread (heap.rs): the JS memory caps need it.
#[cfg(feature = "metered-alloc")]
#[global_allocator]
static GLOBAL: heap::MeteredAlloc = heap::MeteredAlloc;
pub use path::resolve_js_file;
use serde_json::Value;

/// Builtins replaced by JS versions, evaluated into every context before user code: Array / TypedArray `sort` +
/// `toSorted` (Boa's panic on a comparator that is not a total order) and `Array.prototype.join` (Boa's up-front
/// reservation for a whole array length, native recursion). The herdr engine installs it too.
pub const BUILTINS_JS: &str = include_str!("builtins.js");
/// `JSON.stringify` in JS (same reservation / recursion problems), for mmux-js contexts only (slower).
pub const JSON_JS: &str = include_str!("json.js");

/// `[js] budget_ms` default: CPU time one run may use (waiting on the host is free).
pub const DEFAULT_BUDGET_MS: u64 = 2000;
/// `[js] memory_mb` default: heap growth one run may cause.
pub const DEFAULT_MEMORY_MB: u64 = 256;
/// Iterations one JS frame may loop before Boa throws an uncatchable limit error. A backstop: the CPU budget
/// (the interrupt) stops loops anywhere, callbacks and promise jobs included.
pub const LOOP_BACKSTOP: u64 = 10_000_000;
/// Snippets and js-files larger than this are refused.
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// Native stack of the JS thread. Boa's parser and builtins recurse natively (see [`nesting`]); virtual
/// memory, touched only as deep as a run goes.
pub const STACK_BYTES: usize = 64 * 1024 * 1024;
/// Runs waiting behind the current one; more are refused (`busy`).
pub const MAX_QUEUED: usize = 16;
/// Default timeout of one machine call (`mmux.machine(n).call`, `{timeout_ms}` overrides).
pub const CALL_TIMEOUT_MS: u64 = 30_000;

/// Engine settings (`[js]` in config.toml + where js-files live).
#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    pub budget_ms: u64,
    /// `[js] memory_mb`: heap growth one run may cause before it is stopped.
    pub memory_mb: u64,
    /// `js-file <path>` resolves under this directory only (None: js-file is refused).
    pub config_dir: Option<PathBuf>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig { budget_ms: DEFAULT_BUDGET_MS, memory_mb: DEFAULT_MEMORY_MB, config_dir: None }
    }
}

impl EngineConfig {
    /// Defaults with this CPU budget.
    pub fn with_budget(budget_ms: u64) -> Self {
        EngineConfig { budget_ms, ..Default::default() }
    }
}

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub enum Script {
    /// `js "<snippet>"`: the snippet text (the body of an async function: `await`, `return`).
    Inline(String),
    /// `js-file <path>`: a file under the config dir (same wrapping).
    File(String),
}

impl Script {
    pub fn kind(&self) -> &'static str {
        match self {
            Script::Inline(_) => "inline",
            Script::File(_) => "file",
        }
    }
}

/// One run's id (never 0).
pub type RunId = u64;

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The snippet's return value (`null` for `undefined` / values JSON can't hold).
    Ok(Value),
    /// A thrown error / rejected promise / syntax error / refused js-file (message for the toast).
    Error(String),
    /// Over the CPU budget: stopped.
    Killed { budget_ms: u64 },
    /// Esc (or `js cancel`).
    Cancelled,
    /// Grew the heap past `[js] memory_mb`: stopped.
    OutOfMemory { memory_mb: u64 },
}

impl Outcome {
    /// Short word for logs / events.
    pub fn kind(&self) -> &'static str {
        match self {
            Outcome::Ok(_) => "ok",
            Outcome::Error(_) => "error",
            Outcome::Killed { .. } => "killed",
            Outcome::Cancelled => "cancelled",
            Outcome::OutOfMemory { .. } => "out_of_memory",
        }
    }

    /// The toast text for a failed run (None when it succeeded).
    pub fn failure(&self) -> Option<String> {
        match self {
            Outcome::Ok(_) => None,
            Outcome::Error(m) => Some(m.clone()),
            Outcome::Killed { budget_ms } => Some(format!("stopped: over the {budget_ms} ms CPU budget ([js] budget_ms)")),
            Outcome::Cancelled => Some("cancelled".into()),
            Outcome::OutOfMemory { memory_mb } => Some(format!("stopped: out of memory (over the {memory_mb} MiB cap, [js] memory_mb)")),
        }
    }

    /// fu-ui: the Mac toast for a failed run, in plain words (no engine names like `RuntimeLimitError`); the
    /// detail ([`Self::failure`]) goes to the log at debug. None when it succeeded.
    pub fn toast(&self) -> Option<String> { // fu-ui
        match self { // fu-ui
            Outcome::Ok(_) => None, // fu-ui
            Outcome::Cancelled => Some("Script cancelled".into()), // fu-ui
            Outcome::Killed { budget_ms } => Some(format!("Script stopped: it ran longer than {}", duration_words(*budget_ms))), // fu-ui
            Outcome::Error(m) => Some(plain_error(m)), // fu-ui
            Outcome::OutOfMemory { memory_mb } => Some(format!("Script stopped: it used more than {memory_mb} MiB of memory")),
        } // fu-ui
    } // fu-ui
}

/// fu-ui: `2000` → `2 s`, `300` → `300 ms`.
fn duration_words(ms: u64) -> String { // fu-ui
    if ms >= 1000 && ms.is_multiple_of(1000) { format!("{} s", ms / 1000) } else if ms >= 1000 { format!("{:.1} s", ms as f64 / 1000.0) } else { format!("{ms} ms") } // fu-ui
} // fu-ui

/// fu-ui: an engine error as a sentence a user can act on. A thrown `Error("x")` keeps its message; the engine's
/// own limits and error class names become words.
fn plain_error(m: &str) -> String { // fu-ui
    let m = m.trim(); // fu-ui
    if m.contains("RuntimeLimitError") { // fu-ui
        return if m.contains("recurs") { "Script stopped: it called itself too many times".into() } else { "Script stopped: a loop ran too many times".into() }; // fu-ui
    } // fu-ui
    if m.contains(crate::engine::NEVER_SETTLES) { return "Script stopped: it waited for something that never finished".into(); } // fu-ui
    if let Some(rest) = m.strip_prefix("js-file: ") { return format!("Script file: {rest}"); } // fu-ui: already plain
    let first = m.lines().next().unwrap_or(m); // fu-ui
    for (class, lead) in [("SyntaxError: ", "Script has a mistake: "), ("ReferenceError: ", "Script error: "), ("TypeError: ", "Script error: "), ("RangeError: ", "Script error: "), ("Uncaught ", "Script error: "), ("Error: ", "Script error: ")] { // fu-ui
        if let Some(rest) = first.strip_prefix(class) { return format!("{lead}{rest}"); } // fu-ui
    } // fu-ui
    format!("Script error: {first}") // fu-ui
} // fu-ui

/// An error a host call fails with. In JS: an `Error` with `.code`.
#[derive(Debug, Clone, PartialEq)]
pub struct HostError {
    pub code: String,
    pub message: String,
}

impl HostError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        HostError { code: code.into(), message: message.into() }
    }
    /// `mmux.state()` / `mmux.prompt()` without a UI (`mmux js`).
    pub fn ui_only(what: &str) -> Self {
        HostError::new(code::UI_ONLY, format!("{what} needs the mmux app (not available in `mmux js`)"))
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

/// `HostError.code` values (JS `err.code`).
pub mod code {
    pub const UI_ONLY: &str = "ui_only";
    pub const UNREACHABLE: &str = "unreachable";
    pub const DENIED: &str = "denied";
    pub const TIMEOUT: &str = "timeout";
    pub const NOT_FOUND: &str = "not_found";
    pub const INVALID: &str = "invalid";
    pub const BUSY: &str = "busy";
    pub const INTERNAL: &str = "internal";
    pub const NO_UI: &str = "no_ui";
}

/// One SDK call from JS to the host.
#[derive(Debug, Clone, PartialEq)]
pub enum HostCall {
    /// `mmux.commands.run(cmds)` (async): command-language strings, run in order → per-command results.
    CommandsRun { commands: Vec<String> },
    /// `mmux.commands.list(source?)` (sync): the registry (`mmux commands --json` rows).
    CommandsList { source: Option<String> },
    /// `mmux.machine(node).call(method, params)` (async): one control-socket method on that machine,
    /// as the user. `node: None` = the local machine.
    Call { node: Option<String>, method: String, params: Value, timeout_ms: u64 },
    /// `mmux.machines(sel)` (sync): the machine names a selector means (`"*"`, `[names]`, `{nodes}`).
    Nodes { selector: Value },
    /// `mmux.notify(title, body?)` (sync): a toast / notification.
    Notify { title: String, body: String },
    /// `mmux.state()` (sync): read-only focus / pane / workspace snapshot (UI only).
    State,
    /// `mmux.prompt(title, placeholder?)` (async): palette text input → string, or null on Esc (UI only).
    Prompt { title: String, placeholder: String },
    /// `mmux.sh.run(cmd, {onOutput, timeout})` (async): the user's login shell (`$SHELL -lc`) →
    /// `{code, stdout, stderr}`. Output chunks go to `onOutput` through [`Reply::progress`] when
    /// `stream`. Only the user's own config (key bindings, hooks, js-files) reaches this engine:
    /// apps can't run `js` (mmux-fleet FORBIDDEN) and herdr mods have their own engine.
    ShRun { cmd: String, timeout_ms: u64, stream: bool },
    /// `mmux.ui.sheet({title, message, buttons})` (sync) → the sheet's id (UI only).
    UiSheet { opts: Value },
    /// `handle.update({title, message, buttons, state, status})` / `.output(text)` / `.close()` (sync).
    UiSheetOp { id: u64, op: String, opts: Value },
    /// `handle.wait()` (async): the key of the button pressed, or null when the sheet closed.
    UiSheetWait { id: u64 },
    /// `mmux.ui.toast(text, {level})` (sync).
    UiToast { text: String, level: String },
}

impl HostCall {
    /// Name for logs (never the arguments).
    pub fn name(&self) -> &'static str {
        match self {
            HostCall::CommandsRun { .. } => "commands.run",
            HostCall::CommandsList { .. } => "commands.list",
            HostCall::Call { .. } => "call",
            HostCall::Nodes { .. } => "nodes",
            HostCall::Notify { .. } => "notify",
            HostCall::State => "state",
            HostCall::Prompt { .. } => "prompt",
            HostCall::ShRun { .. } => "sh.run",
            HostCall::UiSheet { .. } => "ui.sheet",
            HostCall::UiSheetOp { .. } => "ui.sheet.op",
            HostCall::UiSheetWait { .. } => "ui.sheet.wait",
            HostCall::UiToast { .. } => "ui.toast",
        }
    }
}

/// The answer channel of one async host call. Send exactly once, from any thread; dropping it
/// unanswered rejects the call (`internal`).
pub struct Reply {
    op: u64,
    run: RunId,
    tx: Option<mpsc::Sender<engine::Msg>>,
}

/// Progress values of one call ([`Reply::progress_sender`]); dropped silently after the call settled.
#[derive(Clone)]
pub struct Progress {
    op: u64,
    tx: Option<mpsc::Sender<engine::Msg>>,
}

impl Progress {
    pub fn send(&self, v: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(engine::Msg::Event { op: self.op, value: v });
        }
    }
}

impl Reply {
    /// The run that made the call (a host can tie work to it: kill a process when the run ends).
    pub fn run(&self) -> RunId {
        self.run
    }

    /// A progress value for the call's listener (`mmux.sh.run`'s `onOutput`); the call stays open.
    pub fn progress(&self, v: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(engine::Msg::Event { op: self.op, value: v });
        }
    }

    /// A sender for progress values that outlives this reply's borrow (another thread streams).
    pub fn progress_sender(&self) -> Progress {
        Progress { op: self.op, tx: self.tx.clone() }
    }

    pub fn send(mut self, r: Result<Value, HostError>) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(engine::Msg::Reply { op: self.op, result: r });
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(engine::Msg::Reply { op: self.op, result: Err(HostError::new(code::INTERNAL, "the host dropped the call")) });
        }
    }
}

/// What a snippet can reach. Called on the JS thread; must not block for long (start async
/// work and answer through the [`Reply`]).
pub trait Host: Send + Sync + 'static {
    /// A synchronous call (`commands.list`, `nodes`, `notify`, `state`).
    fn sync(&self, call: HostCall) -> Result<Value, HostError>;
    /// [`Host::sync`] for run `run` (default: `sync`); `mmux.ui.sheet` ties the sheet to its run.
    fn sync_of(&self, _run: RunId, call: HostCall) -> Result<Value, HostError> {
        self.sync(call)
    }
    /// An async call (`commands.run`, `call`, `prompt`): answer via `reply` now or later.
    fn start(&self, call: HostCall, reply: Reply);
    /// `console.log` & co. (text already formatted). The engine itself logs only the length.
    fn console(&self, _level: &str, _text: &str) {}
    /// `console.*` of run `run` (default: [`Host::console`]); a hook's sheet shows its run's lines.
    fn console_of(&self, _run: RunId, level: &str, text: &str) {
        self.console(level, text)
    }
    /// A run ended (UI: toast on failure).
    fn finished(&self, _run: RunId, _outcome: &Outcome) {}
    /// A run started (true) / the engine went idle (false). UI: the Esc binding's `js.running`.
    fn running(&self, _running: bool) {}
}
