//! herdr command name → mmux command table (h09), and the dispatcher that classifies a `run(name, args)` /
//! keys.json action.
//!
//! Every row of INVENTORY §3b tiered P0, P0-keys or P1 is here; P2 commands are absent (unmapped: a warning once
//! per name, `run` returns `null`). A row says where the command goes ([`Route`]):
//! - [`Route::Mmux`]: `HerdrData::run(mmux, args)`. `mmux` is the mmux command verb (mmux's command language,
//!   e.g. `"session new"`, `"focus agent next"`); `args` is the herdr argument object with [`CommandSpec::renames`]
//!   applied (herdr `machine` → mmux `host`). The bridge (h13) turns verb + args into the real mmux action.
//! - [`Route::Engine`]: the herdr layout engine's own state (layout show/hide/resize/select/toggle/set). Queued
//!   for the engine (`HerdrApi::take_engine_commands`).
//! - [`Route::Ui`]: the overlay layer (h12): `mod.open`, `overlay.close`, `terminal.peek`, `terminal.right_click`,
//!   `app.help`. Queued as `UiRequest::Command`.
//!
//! Commands that need a person's input ([`Ask`]) return [`Dispatch::NeedsInput`] instead: a rename without
//! `name` opens the shipped `prompt` mod, `space.close` without `confirmed: true` opens the `confirm` mod; both
//! mods re-run the command with the answer (`{...args, name}` / `args` incl. `confirmed: true`).
//!
//! `"<mod>.<cmd>"` (first segment not an app namespace) is a mod command: [`Dispatch::ModCommand`], delivered to
//! that mod's `nextCommand()`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::formats::keys::Action;
use crate::types::DataSnapshot;

/// INVENTORY §3b tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    P0,
    /// Needed by the shipped default key bindings.
    P0Keys,
    P1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgSpec {
    pub name: &'static str,
    pub required: bool,
}

/// Where a command goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// `HerdrData::run(<verb>, args)`.
    Mmux(&'static str),
    /// The herdr layout engine (h04/h13).
    Engine,
    /// The overlay layer (h12).
    Ui,
}

/// Input a command asks the person for when it is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    None,
    /// `name` absent → prompt (`""` is a real answer: back to the automatic name). `what` = "space" | "tab" | "pane".
    Name {
        what: &'static str,
    },
    /// `confirmed` not `true` → confirm.
    Confirm {
        what: &'static str,
    },
}

/// One row of the command table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CommandSpec {
    /// herdr name (`space.new`).
    pub name: &'static str,
    pub tier: Tier,
    /// Arguments in docs/commands.md order (a keys.json `"name:arg"` fills the first one).
    pub args: &'static [ArgSpec],
    pub route: Route,
    pub ask: Ask,
    /// herdr arg key → mmux arg key.
    pub renames: &'static [(&'static str, &'static str)],
    /// One line for `commands()`.
    pub about: &'static str,
}

const fn a(name: &'static str) -> ArgSpec {
    ArgSpec {
        name,
        required: false,
    }
}
const fn r(name: &'static str) -> ArgSpec {
    ArgSpec {
        name,
        required: true,
    }
}

macro_rules! row {
    ($name:literal, $tier:ident, [$($arg:expr),*], $route:expr, $ask:expr, [$($ren:expr),*], $about:literal) => {
        CommandSpec {
            name: $name,
            tier: Tier::$tier,
            args: &[$($arg),*],
            route: $route,
            ask: $ask,
            renames: &[$($ren),*],
            about: $about,
        }
    };
}

use Route::{Engine, Mmux, Ui};
const NO: Ask = Ask::None;

/// The table (INVENTORY §3b P0 + P0-keys + P1).
pub static COMMANDS: &[CommandSpec] = &[
    // ---- spaces (= mmux sessions)
    row!(
        "space.new",
        P0,
        [
            a("name"),
            a("folder"),
            a("tab"),
            a("argv"),
            a("task"),
            a("machine"),
            a("focus")
        ],
        Mmux("session new"),
        NO,
        [("machine", "host")],
        "Make a space (an mmux session)."
    ),
    row!(
        "space.close",
        P0,
        [a("id"), a("confirmed")],
        Mmux("session close"),
        Ask::Confirm { what: "space" },
        [],
        "Close a space and end its terminals (asks first unless confirmed)."
    ),
    row!(
        "space.rename",
        P0,
        [a("id"), a("name")],
        Mmux("session rename"),
        Ask::Name { what: "space" },
        [],
        "Rename a space (asks when no name)."
    ),
    row!(
        "space.move",
        P0,
        [r("id"), r("index")],
        Mmux("session move"),
        NO,
        [],
        "Move a space to a position (1 = first)."
    ),
    row!(
        "space.select",
        P0,
        [a("index"), a("id")],
        Mmux("session select"),
        NO,
        [],
        "Show a space by index or id."
    ),
    row!(
        "space.next",
        P0Keys,
        [],
        Mmux("session next"),
        NO,
        [],
        "Show the next space."
    ),
    row!(
        "space.prev",
        P0Keys,
        [],
        Mmux("session prev"),
        NO,
        [],
        "Show the previous space."
    ),
    // ---- tabs (one per space in mmux)
    row!(
        "tab.new",
        P0,
        [
            a("name"),
            a("space"),
            a("folder"),
            a("argv"),
            a("task"),
            a("mod"),
            a("props"),
            a("focus")
        ],
        Mmux("tab new"),
        NO,
        [],
        "Make a tab in a space."
    ),
    row!(
        "tab.close",
        P0,
        [a("id"), a("confirmed")],
        Mmux("tab close"),
        NO,
        [],
        "Close a tab and end its terminals."
    ),
    row!(
        "tab.rename",
        P0,
        [a("id"), a("name")],
        Mmux("tab rename"),
        Ask::Name { what: "tab" },
        [],
        "Rename a tab (asks when no name)."
    ),
    row!(
        "tab.move",
        P0,
        [a("id"), a("index"), a("by")],
        Mmux("tab move"),
        NO,
        [],
        "Move a tab."
    ),
    row!(
        "tab.select",
        P0,
        [a("index"), a("id")],
        Mmux("tab select"),
        NO,
        [],
        "Select a tab by index or id."
    ),
    row!(
        "tab.next",
        P0,
        [],
        Mmux("tab next"),
        NO,
        [],
        "Select the next tab."
    ),
    row!(
        "tab.prev",
        P0,
        [],
        Mmux("tab prev"),
        NO,
        [],
        "Select the previous tab."
    ),
    row!(
        "tab.settle",
        P1,
        [a("id")],
        Mmux("tab settle"),
        NO,
        [],
        "Put a tab away on this screen."
    ),
    // ---- panes
    row!(
        "pane.split",
        P0,
        [r("direction"), a("pane"), a("argv"), a("mod"), a("props")],
        Mmux("split"),
        NO,
        [],
        "Split a pane right or down."
    ),
    row!(
        "pane.close",
        P0,
        [a("pane")],
        Mmux("pane close"),
        NO,
        [],
        "Close a pane and end its terminal."
    ),
    row!(
        "pane.zoom",
        P0,
        [a("pane")],
        Mmux("zoom"),
        NO,
        [],
        "Zoom a pane (toggle)."
    ),
    row!(
        "pane.rename",
        P0,
        [a("pane"), a("name")],
        Mmux("pane rename"),
        Ask::Name { what: "pane" },
        [],
        "Rename a pane (asks when no name)."
    ),
    row!(
        "pane.focus",
        P0,
        [a("pane"), a("terminal")],
        Mmux("focus pane"),
        NO,
        [],
        "Focus a pane or terminal."
    ),
    row!(
        "pane.go",
        P0Keys,
        [r("direction")],
        Mmux("focus"),
        NO,
        [],
        "Move focus left/right/up/down."
    ),
    row!(
        "pane.swap",
        P0Keys,
        [a("direction"), a("pane"), a("target")],
        Mmux("swap"),
        NO,
        [],
        "Swap two panes."
    ),
    // ---- terminals
    row!(
        "terminal.right_click",
        P0,
        [r("to"), a("terminal")],
        Ui,
        NO,
        [],
        "Right-click to the program or the menu."
    ),
    row!(
        "terminal.pin",
        P0,
        [r("terminal"), r("pinned")],
        Mmux("pane pin"),
        NO,
        [],
        "Pin or unpin a terminal (label herdr.pinned)."
    ),
    row!(
        "terminal.kill",
        P1,
        [r("terminal")],
        Mmux("pane kill"),
        NO,
        [],
        "End a terminal."
    ),
    row!(
        "terminal.peek",
        P0,
        [r("terminal")],
        Ui,
        NO,
        [],
        "Peek at a terminal over the tab."
    ),
    row!(
        "terminal.select_all",
        P0Keys,
        [a("terminal")],
        Mmux("terminal select-all"),
        NO,
        [],
        "Select all."
    ),
    row!(
        "terminal.copy",
        P0Keys,
        [],
        Mmux("terminal copy"),
        NO,
        [],
        "Copy the selection."
    ),
    row!(
        "terminal.paste",
        P0Keys,
        [],
        Mmux("terminal paste"),
        NO,
        [],
        "Paste."
    ),
    row!(
        "terminal.paste_image",
        P0Keys,
        [],
        Mmux("terminal paste-image"),
        NO,
        [],
        "Paste an image."
    ),
    row!(
        "terminal.search",
        P0Keys,
        [],
        Mmux("terminal search"),
        NO,
        [],
        "Search the terminal."
    ),
    // ---- agents
    row!(
        "agent.focus",
        P0,
        [r("terminal")],
        Mmux("focus pane"),
        NO,
        [],
        "Focus an agent's terminal."
    ),
    row!(
        "agent.next",
        P0Keys,
        [],
        Mmux("focus agent next"),
        NO,
        [],
        "Focus the next agent."
    ),
    row!(
        "agent.prev",
        P0Keys,
        [],
        Mmux("focus agent prev"),
        NO,
        [],
        "Focus the previous agent."
    ),
    // ---- layout
    row!(
        "layout.switch",
        P0Keys,
        [a("name")],
        Mmux("herdr layout"),
        NO,
        [],
        "Switch layout (no name: the next one)."
    ),
    row!(
        "layout.set",
        P1,
        [r("layout")],
        Engine,
        NO,
        [],
        "Replace the shown layout's tree."
    ),
    row!(
        "layout.toggle",
        P0Keys,
        [r("id")],
        Engine,
        NO,
        [],
        "Toggle a block."
    ),
    row!(
        "layout.show",
        P0,
        [r("id")],
        Engine,
        NO,
        [],
        "Show a block."
    ),
    row!(
        "layout.hide",
        P0,
        [r("id")],
        Engine,
        NO,
        [],
        "Hide a block."
    ),
    row!(
        "layout.resize",
        P0,
        [r("id"), a("px"), a("weight")],
        Engine,
        NO,
        [],
        "Resize a block."
    ),
    row!(
        "layout.select",
        P0,
        [r("stack"), r("child")],
        Engine,
        NO,
        [],
        "Select a stack's child."
    ),
    // ---- app / overlays
    row!(
        "mod.open",
        P0,
        [r("name")],
        Ui,
        NO,
        [],
        "Open a mod as an overlay."
    ),
    row!(
        "overlay.close",
        P0,
        [a("id")],
        Ui,
        NO,
        [],
        "Close an overlay (default: the top one)."
    ),
    row!("app.help", P0, [], Ui, NO, [], "Show help."),
    row!(
        "app.palette",
        P0,
        [],
        Mmux("palette"),
        NO,
        [],
        "Open the command palette."
    ),
    row!(
        "app.settings",
        P0,
        [a("section")],
        Mmux("app settings"),
        NO,
        [],
        "Open settings."
    ),
    row!(
        "app.theme",
        P0,
        [r("name")],
        Mmux("herdr theme"),
        NO,
        [],
        "Use a theme."
    ),
    row!(
        "app.zoom_in",
        P0Keys,
        [],
        Mmux("app zoom-in"),
        NO,
        [],
        "Zoom in."
    ),
    row!(
        "app.zoom_out",
        P0Keys,
        [],
        Mmux("app zoom-out"),
        NO,
        [],
        "Zoom out."
    ),
    row!(
        "app.zoom_reset",
        P0Keys,
        [],
        Mmux("app zoom-reset"),
        NO,
        [],
        "Reset zoom."
    ),
    row!("app.quit", P0Keys, [], Mmux("app quit"), NO, [], "Quit."),
    row!(
        "app.hide",
        P0Keys,
        [],
        Mmux("app hide"),
        NO,
        [],
        "Hide the app."
    ),
    row!(
        "app.hide_others",
        P0Keys,
        [],
        Mmux("app hide-others"),
        NO,
        [],
        "Hide other apps."
    ),
    row!(
        "window.close",
        P0,
        [],
        Mmux("window close"),
        NO,
        [],
        "Close the window."
    ),
    row!(
        "window.minimize",
        P0,
        [],
        Mmux("window minimize"),
        NO,
        [],
        "Minimize the window."
    ),
    row!(
        "window.maximize",
        P0,
        [],
        Mmux("window maximize"),
        NO,
        [],
        "Maximize the window."
    ),
];

/// First segments that are app commands; any other `<x>.<y>` is a mod command.
pub const APP_NAMESPACES: &[&str] = &[
    "space", "tab", "pane", "terminal", "agent", "layout", "mod", "overlay", "app", "window",
];

pub fn lookup(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// `"<mod>.<cmd>"` → `(mod, cmd)` when the first segment is not an app namespace.
pub fn mod_command(name: &str) -> Option<(&str, &str)> {
    let (m, c) = name.split_once('.')?;
    (!m.is_empty() && !c.is_empty() && !APP_NAMESPACES.contains(&m)).then_some((m, c))
}

/// Which input a command asks for, handed to the overlay layer (h12): open `mod_name` (`"prompt"` / `"confirm"`)
/// as a dialog with `props` (plus `overlay` = the overlay id). Props are the shipped mods' contracts:
/// prompt `{title, hint, value, command: {name, args}}`, confirm `{title, detail, command: {name, args}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NeedsInput {
    pub kind: AskKind,
    pub mod_name: String,
    pub props: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Prompt,
    Confirm,
}

/// What `run(name, args)` turns into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum Dispatch {
    /// `HerdrData::run(cmd, args)`.
    Mmux { cmd: String, args: Value },
    /// Herdr layout engine command (herdr name + args).
    Engine { name: String, args: Value },
    /// Overlay-layer command (herdr name + args).
    Ui { name: String, args: Value },
    /// Ask the person first.
    NeedsInput(NeedsInput),
    /// Deliver `command` to mod `module`'s `nextCommand()`.
    ModCommand { module: String, command: String },
    /// Not in the table (P2 or unknown). Warn once, return null.
    Unmapped { name: String },
    /// A required argument is missing (the message names it).
    BadArgs { name: String, msg: String },
}

fn label_of(snap: &DataSnapshot, what: &str, args: &Map<String, Value>) -> Option<String> {
    let name_of = |v: &Value| v.get("name").and_then(Value::as_str).map(str::to_string);
    match what {
        "space" => {
            let id = args.get("id").and_then(Value::as_str);
            snap.spaces
                .iter()
                .find(|s| match id {
                    Some(id) => s.get("id").and_then(Value::as_str) == Some(id),
                    None => s.get("active").and_then(Value::as_bool) == Some(true),
                })
                .and_then(name_of)
        }
        "tab" => {
            let id = args.get("id").and_then(Value::as_str);
            snap.spaces
                .iter()
                .flat_map(|s| {
                    s.get("tabs")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .find(|t| match id {
                    Some(id) => t.get("id").and_then(Value::as_str) == Some(id),
                    None => t.get("active").and_then(Value::as_bool) == Some(true),
                })
                .and_then(|t| name_of(&t))
        }
        "pane" => {
            let id = args.get("pane").and_then(Value::as_str);
            snap.panes
                .iter()
                .find(|p| match id {
                    Some(id) => p.get("pane").and_then(Value::as_str) == Some(id),
                    None => p.get("focused").and_then(Value::as_bool) == Some(true),
                })
                .and_then(|p| {
                    p.get("name")
                        .and_then(Value::as_str)
                        .or_else(|| p.get("title").and_then(Value::as_str))
                        .map(str::to_string)
                })
        }
        _ => None,
    }
}

/// Routes `name` with `args` (an object, or null/absent = `{}`) against the current snapshot (rename prompts
/// show the current name).
pub fn route(name: &str, args: &Value, snap: &DataSnapshot) -> Dispatch {
    let mut obj = match args {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    let Some(spec) = lookup(name) else {
        if let Some((m, c)) = mod_command(name) {
            return Dispatch::ModCommand {
                module: m.to_string(),
                command: c.to_string(),
            };
        }
        return Dispatch::Unmapped {
            name: name.to_string(),
        };
    };
    match spec.ask {
        Ask::Name { what } if !obj.contains_key("name") || obj["name"].is_null() => {
            obj.remove("name");
            let current = label_of(snap, what, &obj).unwrap_or_default();
            return Dispatch::NeedsInput(NeedsInput {
                kind: AskKind::Prompt,
                mod_name: "prompt".into(),
                props: json!({
                    "title": format!("rename {what}"),
                    "hint": format!("An empty name gives the {what} its automatic name again."),
                    "value": current,
                    "command": {"name": name, "args": Value::Object(obj)},
                }),
            });
        }
        Ask::Confirm { what } if obj.get("confirmed") != Some(&Value::Bool(true)) => {
            let label = label_of(snap, what, &obj).unwrap_or_else(|| format!("this {what}"));
            obj.insert("confirmed".into(), Value::Bool(true));
            return Dispatch::NeedsInput(NeedsInput {
                kind: AskKind::Confirm,
                mod_name: "confirm".into(),
                props: json!({
                    "title": format!("Close {what}?"),
                    "detail": format!("{label} and every terminal in it will end."),
                    "command": {"name": name, "args": Value::Object(obj)},
                }),
            });
        }
        _ => {}
    }
    if let Some(missing) = spec
        .args
        .iter()
        .find(|a| a.required && obj.get(a.name).is_none_or(Value::is_null))
    {
        return Dispatch::BadArgs {
            name: name.to_string(),
            msg: format!("{name}: missing required argument `{}`", missing.name),
        };
    }
    match spec.route {
        Route::Mmux(cmd) => {
            for (from, to) in spec.renames {
                if let Some(v) = obj.remove(*from) {
                    obj.insert((*to).to_string(), v);
                }
            }
            Dispatch::Mmux {
                cmd: cmd.to_string(),
                args: Value::Object(obj),
            }
        }
        Route::Engine => Dispatch::Engine {
            name: name.to_string(),
            args: Value::Object(obj),
        },
        Route::Ui => Dispatch::Ui {
            name: name.to_string(),
            args: Value::Object(obj),
        },
    }
}

/// Numeric-looking positional values for numeric arguments become numbers (`space.select:3` → `{index: 3}`).
fn positional(arg_name: &str, s: &str) -> Value {
    if matches!(arg_name, "index" | "by" | "px" | "weight") {
        if let Ok(n) = s.parse::<i64>() {
            return Value::from(n);
        }
        if let Ok(f) = s.parse::<f64>() {
            return Value::from(f);
        }
    }
    if arg_name == "pinned" {
        if let Ok(b) = s.parse::<bool>() {
            return Value::from(b);
        }
    }
    Value::from(s)
}

/// A keys.json action → `(name, args)` for [`route`]. `"pane.split:right"` fills the first declared argument
/// (for mod commands and unknown names: `arg`). `send:` / `terminal` actions are not commands (`None`).
pub fn action_args(action: &Action) -> Option<(String, Value)> {
    match action {
        Action::Command { name, arg } => {
            let mut m = Map::new();
            if let Some(arg) = arg {
                let first = lookup(name).and_then(|s| s.args.first()).map(|a| a.name);
                let key = first.unwrap_or("arg");
                m.insert(key.to_string(), positional(key, arg));
            }
            Some((name.clone(), Value::Object(m)))
        }
        Action::CommandArgs { name, args } => Some((name.clone(), Value::Object(args.clone()))),
        Action::Send(_) | Action::Terminal => None,
    }
}

/// `commands()` rows (`{name, args: [{name, required}], about}`), table order.
pub fn commands_json() -> Value {
    Value::Array(
        COMMANDS
            .iter()
            .map(|c| {
                json!({
                    "name": c.name,
                    "args": c.args.iter().map(|a| json!({"name": a.name, "required": a.required})).collect::<Vec<_>>(),
                    "about": c.about,
                })
            })
            .collect(),
    )
}
