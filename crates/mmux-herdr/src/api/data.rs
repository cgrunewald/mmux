//! Live-data reads over `DataSnapshot`, plus the file-backed reads of the `herdr` module (h09): `keys()`,
//! `settings()`, `layoutOptions()`, `layouts()`, `knownAgents()` rows, `updates()` defaults.
//! The bridge trait lives in `crate::types` (h01), re-exported here. Everything here is pure (no Boa).

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::formats::keys::{Action, KeysFile};
use crate::formats::programs::ProgramsFile;
pub use crate::types::{DataSnapshot, ExecReq, ExecResult, HerdrData};

/// `exec` default timeout (ms).
pub const EXEC_DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// `exec` timeout cap (ms).
pub const EXEC_MAX_TIMEOUT_MS: u64 = 600_000;
/// `exec` output cap per stream (bytes).
pub const EXEC_OUTPUT_CAP: usize = 8 * 1024 * 1024;
/// `knownAgents` cache per machine (host ms).
pub const KNOWN_AGENTS_TTL_MS: u64 = 60_000;

/// `timeout` option → effective ms (default 30 s, capped at 600 s, at least 1 ms).
pub fn exec_timeout(requested: Option<f64>) -> u64 {
    match requested {
        Some(t) if t.is_finite() && t > 0.0 => (t as u64).clamp(1, EXEC_MAX_TIMEOUT_MS),
        _ => EXEC_DEFAULT_TIMEOUT_MS,
    }
}

/// Cuts `s` to at most `cap` bytes on a char boundary.
pub fn cap_output(mut s: String, cap: usize) -> String {
    if s.len() > cap {
        let mut end = cap;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// `ExecResult` with both streams capped at [`EXEC_OUTPUT_CAP`], as the d.ts JSON shape.
pub fn exec_result_json(r: ExecResult) -> Value {
    json!({
        "code": r.code,
        "stdout": cap_output(r.stdout, EXEC_OUTPUT_CAP),
        "stderr": cap_output(r.stderr, EXEC_OUTPUT_CAP),
    })
}

/// A keys.json action as the string `keys()` reports (`"pane.split:right"`, `"send:…"`, `"terminal"`).
pub fn action_string(a: &Action) -> String {
    match a {
        Action::Command {
            name,
            arg: Some(arg),
        } => format!("{name}:{arg}"),
        Action::Command { name, arg: None } => name.clone(),
        Action::CommandArgs { name, args } => {
            if args.is_empty() {
                name.clone()
            } else {
                format!("{name} {}", Value::Object(args.clone()))
            }
        }
        Action::Send(t) => format!("send:{t}"),
        Action::Terminal => "terminal".into(),
    }
}

/// `keys()` rows `{section, keys, action}` in file order.
pub fn keys_rows(keys: &KeysFile) -> Vec<Value> {
    keys.sections
        .iter()
        .flat_map(|s| {
            let sec = s.scope.name();
            s.bindings.iter().map(move |b| {
                json!({"section": sec, "keys": b.keys, "action": action_string(&b.action)})
            })
        })
        .collect()
}

/// Root look keys of a layout that `settings()` reports (layout values override settings.json).
pub const LOOK_KEYS: &[&str] = &[
    "theme",
    "font",
    "font_size",
    "font_weight",
    "font_weight_bold",
    "ui_font",
    "ui_font_size",
    "terminal_padding",
    "terminal_opacity",
    "terminal_line_height",
    "terminal_cell_width",
    "terminal_scroll_speed",
];

/// `settings()`: settings.json as written, the shown layout's root look keys over it, then the host's live
/// values (`DataSnapshot::settings`, e.g. zoom) over both. Metric defaults filled (1), font sizes default to
/// [`DEFAULT_FONT_SIZE`].
pub fn settings_json(
    file: &Map<String, Value>,
    layout: &Value,
    live: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = file.clone();
    if let Some(root) = layout.as_object() {
        for k in LOOK_KEYS {
            if let Some(v) = root.get(*k) {
                out.insert((*k).to_string(), v.clone());
            }
        }
    }
    for (k, v) in live {
        out.insert(k.clone(), v.clone());
    }
    for k in [
        "terminal_line_height",
        "terminal_cell_width",
        "terminal_scroll_speed",
    ] {
        out.entry(k.to_string()).or_insert(Value::from(1));
    }
    // "what the app runs with": mods size text from these (Pixel HQ's `changes`: `rowHeight(font_size)`), so an
    // unset size is the engine's default text size, never undefined
    for k in ["font_size", "ui_font_size"] {
        out.entry(k.to_string())
            .or_insert(Value::from(DEFAULT_FONT_SIZE));
    }
    out
}

/// `settings().font_size` / `ui_font_size` when neither settings.json nor the layout sets them (the engine's
/// default text size).
pub const DEFAULT_FONT_SIZE: f64 = 13.0;

/// `layoutOptions()`: the layout's declared options (`switch` → bool, `choice` → string) with valid values
/// chosen in settings.json (`layouts.<layout>.<key>`) applied. Unsupported kinds are left out.
pub fn layout_options(
    layout_name: Option<&str>,
    layout: &Value,
    settings: &Map<String, Value>,
) -> Value {
    let mut out = Map::new();
    let Some(opts) = layout.get("options").and_then(Value::as_object) else {
        return Value::Object(out);
    };
    let chosen = layout_name
        .and_then(|n| settings.get("layouts")?.get(n)?.as_object())
        .cloned()
        .unwrap_or_default();
    for (key, decl) in opts {
        match decl.get("kind").and_then(Value::as_str) {
            Some("switch") => {
                let Some(default) = decl.get("default").and_then(Value::as_bool) else {
                    continue;
                };
                let v = chosen.get(key).and_then(Value::as_bool).unwrap_or(default);
                out.insert(key.clone(), Value::Bool(v));
            }
            Some("choice") => {
                let Some(default) = decl.get("default").and_then(Value::as_str) else {
                    continue;
                };
                let values: Vec<&str> = decl
                    .get("choices")
                    .and_then(Value::as_array)
                    .map(|cs| {
                        cs.iter()
                            .filter_map(|c| c.get("value").and_then(Value::as_str))
                            .collect()
                    })
                    .unwrap_or_default();
                let v = chosen
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|v| values.contains(v))
                    .unwrap_or(default);
                out.insert(key.clone(), Value::from(v));
            }
            _ => {}
        }
    }
    Value::Object(out)
}

/// `layouts()`: names with `main` first, the rest sorted.
pub fn layouts_list(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    if let Some(i) = names.iter().position(|n| n == "main") {
        let m = names.remove(i);
        names.insert(0, m);
    }
    names
}

/// `updates()` when the host has nothing to report: a build that never updates.
pub fn default_updates() -> Value {
    json!({
        "app": {"version": env!("CARGO_PKG_VERSION"), "ready": null, "updates": false},
        "notes": [],
        "core": {"version": null, "managed": null, "ready": null, "updating": false, "error": null},
        "checked": null,
        "checks": false,
        "checking": false,
    })
}

/// Agents people can start (programs.json entries with `run`), as `Program & {run}` without `installed`.
pub fn startable_programs(p: &ProgramsFile) -> Vec<(String, Value, Vec<String>)> {
    p.programs
        .iter()
        .filter_map(|(key, prog)| {
            let run = prog.run.clone().filter(|r| !r.is_empty())?;
            let shell = p.shells.iter().any(|s| s == key);
            let v = json!({
                "key": key,
                "name": prog.name.clone().unwrap_or_else(|| key.clone()),
                "icon": prog.icon,
                "tint": prog.tint.unwrap_or(false),
                "tile": prog.tile.map(|c| c.to_hex()),
                "color": prog.color.map(|c| c.to_hex()),
                "shell": shell,
                "agent": true,
                "run": run,
            });
            Some((key.clone(), v, run))
        })
        .collect()
}

/// The shell script `knownAgents` runs: prints each installed program name, one per line.
pub fn which_script(cmds: &[String]) -> String {
    let mut s = String::from("for c in");
    for c in cmds {
        s.push_str(" '");
        s.push_str(&c.replace('\'', "'\\''"));
        s.push('\'');
    }
    s.push_str("; do command -v \"$c\" >/dev/null 2>&1 && printf '%s\\n' \"$c\"; done; exit 0");
    s
}

/// Joins `which_script` output back onto the program rows.
pub fn known_agents_json(rows: &[(String, Value, Vec<String>)], stdout: &str) -> Value {
    let found: Vec<&str> = stdout.lines().map(str::trim).collect();
    Value::Array(
        rows.iter()
            .map(|(_, v, run)| {
                let mut v = v.clone();
                let installed = run.first().is_some_and(|c| found.contains(&c.as_str()));
                v["installed"] = Value::Bool(installed);
                v
            })
            .collect(),
    )
}

/// `~` / `~/x` → the user's home; other paths as given.
pub fn expand_path(p: &str, user_home: &Path) -> PathBuf {
    if p == "~" {
        return user_home.to_path_buf();
    }
    match p.strip_prefix("~/") {
        Some(rest) => user_home.join(rest),
        None => PathBuf::from(p),
    }
}
