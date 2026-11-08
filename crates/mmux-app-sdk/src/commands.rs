//! Run mmux commands in the UI (harness/apps/CONTRACTS.md §19.3; bead f63). MIT.
//!
//! ```no_run
//! use mmux_app_sdk::App;
//! let app = App::from_env()?;
//! // the UI node (`mac`); needs the `ui.commands` grant there (or `ui.commands:<verb>` entries)
//! let r = app.commands().run(&["split right; focus left"])?;
//! assert!(r.ok);
//! // another node with a UI (§18: authorized on that node)
//! app.machine("studio").commands().run(&["open-url https://example.com/pr/1"])?;
//! # Ok::<(), mmux_app_sdk::AppError>(())
//! ```
//!
//! `ui.commands.run {commands, context?}` → `{ok, results: [{command, ok, error?}], node}`. The
//! target refuses with `PermissionDenied`: reason `grant_missing` (local) /
//! `grant_missing_on_target` (remote) without the grant, `denied` for a command outside the
//! allowlist or one apps can never run (`install-cli`, `exec-and-forget`, `apps consent`, …).
//! `NotFound` reason `no_ui`: no mmux app is open on that node.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{remote::Machine, App, RemoteError};

/// The node `App::commands` targets: the Mac (the fleet's UI node; the relay names it `mac`).
pub const UI_NODE: &str = "mac";
/// The app-socket method.
pub const METHOD: &str = "ui.commands.run";

/// One command's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandResult {
    pub command: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunResult {
    /// Every command ran without an error.
    pub ok: bool,
    pub results: Vec<CommandResult>,
    /// The node whose UI ran them.
    pub node: String,
}

/// `app.commands()` / `app.machine(n).commands()`.
#[derive(Debug, Clone)]
pub struct Commands {
    machine: Machine,
}

impl App {
    /// Commands in the UI node's app (`mac`).
    pub fn commands(&self) -> Commands { self.machine(UI_NODE).commands() }
}

impl Machine {
    /// Commands in the app running on this node.
    pub fn commands(&self) -> Commands { Commands { machine: self.clone() } }
}

impl Commands {
    /// The node the commands run on.
    pub fn node(&self) -> &str { self.machine.node() }

    /// Run `commands` (each may be a chain `a; b`), in order; stops at the first that fails.
    pub fn run<S: AsRef<str>>(&self, commands: &[S]) -> Result<RunResult, RemoteError> { self.run_with(commands, Value::Null) }

    /// [`Commands::run`] with a `context` the UI records with the run.
    pub fn run_with<S: AsRef<str>>(&self, commands: &[S], context: Value) -> Result<RunResult, RemoteError> {
        let cmds: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
        let v = self.machine.call(METHOD, json!({"commands": cmds, "context": context}))?;
        serde_json::from_value(v.clone()).map_err(|_| RemoteError::Call { node: self.node().to_owned(), error: crate::AppError::bad_reply(METHOD, &v) })
    }
}
