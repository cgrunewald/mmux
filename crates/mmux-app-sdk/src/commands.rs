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

/// GH #3: what a `[ui] status` handler replies. A plain string still works; reply with this to flag
/// that something needs the user: `attention: true` marks the app's status-bar item and its panels'
/// sidebar rows like a waiting session (the text is what the row says). A later reply without it
/// clears it.
///
/// ```no_run
/// use mmux_app_sdk::{App, StatusReply};
/// let app = App::from_env()?;
/// app.serve("factory.summary", |_msg| {
///     let (need, flight) = (2, 3);
///     Ok(StatusReply::new(format!("{need} need you · {flight} in flight")).attention(need > 0).into())
/// })?;
/// # Ok::<(), mmux_app_sdk::AppError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusReply {
    pub text: String,
    /// Omitted when false (the reply is then `{text}`, read like a plain string).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub attention: bool,
}

impl StatusReply {
    /// `{text}`: no attention.
    pub fn new(text: impl Into<String>) -> Self {
        StatusReply { text: text.into(), attention: false }
    }

    /// Set whether something needs the user.
    pub fn attention(mut self, on: bool) -> Self {
        self.attention = on;
        self
    }
}

impl From<StatusReply> for Value {
    fn from(r: StatusReply) -> Value {
        serde_json::to_value(r).unwrap_or(Value::Null)
    }
}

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

#[cfg(test)]
mod status_reply_tests {
    use super::*;

    #[test]
    fn status_reply_json() {
        assert_eq!(Value::from(StatusReply::new("3 in flight")), json!({"text": "3 in flight"}), "no attention: text only");
        assert_eq!(Value::from(StatusReply::new("2 need you").attention(true)), json!({"text": "2 need you", "attention": true}));
        assert_eq!(Value::from(StatusReply::new("0 need you").attention(false)), json!({"text": "0 need you"}));
        let back: StatusReply = serde_json::from_value(json!({"text": "x", "attention": true})).unwrap();
        assert_eq!(back, StatusReply::new("x").attention(true));
        let plain: StatusReply = serde_json::from_value(json!({"text": "x"})).unwrap();
        assert!(!plain.attention);
    }
}
