//! `plugin.toml` (design §10 "Manifest").
//!
//! ```toml
//! name = "pr-status"
//! version = "0.1.0"
//! exec = ["node", "dist/main.js"]           # run from the plugin dir; `./x` is plugin-relative
//! activation = ["worktree:*", "command:pr-status.*"]
//! permissions = ["git.read", "net"]
//!
//! [[contributes.commands]]
//! id = "pr-status.open"
//! title = "Open PR in browser"
//!
//! [[contributes.views]]
//! id = "pr-status.panel"
//! title = "Pull request"
//! location = "sidebar.worktree"
//! kind = "tree"
//! ```
//!
//! Bus (docs/relay.html "Plugin bus"): `activation = ["signal:deploy.**"]`
//! subscribes to bus signals (and starts the plugin lazily on the first one);
//! `[bus] serve = ["db.migrate"]` answers bus requests. Patterns use the bus
//! grammar ([`mmux_proto::relay::pattern_valid`]). Publishing needs the
//! `bus.publish` permission.
//!
//! WASM plugins (task H4) set `runtime = "wasm"` and name a component in the
//! plugin dir: `exec = ["plugin.wasm"]` (one plugin-relative `.wasm` path).
//! See `wasm` in the host and `crates/mmux-plugin-wit/wit/plugin.wit`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mmux_plugin_sdk::Permission;
use mmux_proto::model::{PluginCommandDecl, PluginViewDecl};
use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "plugin.toml";

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contributes {
    #[serde(default)]
    pub commands: Vec<PluginCommandDecl>,
    #[serde(default)]
    pub views: Vec<PluginViewDecl>,
}

/// `[bus]`: bus request patterns this plugin answers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusDecl {
    #[serde(default)]
    pub serve: Vec<String>,
}

/// How a plugin runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// Subprocess speaking JSON-RPC over stdio (design D8).
    #[default]
    Process,
    /// wasmtime component (`mmux:plugin/plugin` world), sandboxed: no WASI fs/net
    /// unless granted, epoch deadline per call, memory cap.
    Wasm,
}

/// Optional per-plugin limit overrides (host defaults apply otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub memory_mb: Option<u64>,
    pub cpu_secs: Option<u64>,
    /// Plugin→host requests per second (token bucket rate). The host caps it at `HostConfig::max_request_rate`.
    pub requests_per_sec: Option<u32>,
    /// Token bucket size. Capped at `HostConfig::max_request_burst`.
    pub request_burst: Option<u32>,
    /// Requests the host works on at once for this plugin. Capped at `HostConfig::max_in_flight_ceiling`.
    pub max_in_flight: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    pub exec: Vec<String>,
    #[serde(default)]
    pub runtime: Runtime,
    #[serde(default)]
    pub activation: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub contributes: Contributes,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub bus: BusDecl,
}

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("read {path}: {err}")]
    Io { path: PathBuf, err: std::io::Error },
    #[error("parse {path}: {err}")]
    Parse { path: PathBuf, err: String },
    #[error("invalid manifest: {0}")]
    Invalid(String),
}

/// Plugin names: `[a-z0-9][a-z0-9._-]*`, at most 64 chars (also used as a dir name).
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && !n.contains("..")
}

/// Activation entries: `*` / `startup`, `event:<topic-glob>`, `worktree:<glob>`,
/// `command:<id-glob>`, `view:<id-glob>`, `signal:<bus pattern>`.
pub const ACTIVATION_KINDS: &[&str] = &["event", "worktree", "command", "view", "signal"];

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
        m.validate()?;
        Ok(m)
    }

    pub fn load(dir: &Path) -> Result<Manifest, ManifestError> {
        let path = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path).map_err(|err| ManifestError::Io { path: path.clone(), err })?;
        Manifest::parse(&text).map_err(|err| ManifestError::Parse { path, err })
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!("bad plugin name `{}` (want [a-z0-9][a-z0-9._-]*)", self.name));
        }
        if self.version.trim().is_empty() {
            return Err("version is empty".into());
        }
        if self.exec.is_empty() || self.exec[0].is_empty() {
            return Err("exec must name a program".into());
        }
        if self.runtime == Runtime::Wasm {
            let p = Path::new(&self.exec[0]);
            let relative = p.is_relative() && p.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir));
            if self.exec.len() != 1 || !relative || !self.exec[0].ends_with(".wasm") {
                return Err("runtime = \"wasm\" needs exec = [\"<plugin-relative path>.wasm\"]".into());
            }
        }
        let prefix = format!("{}.", self.name);
        let mut ids = HashSet::new();
        for c in &self.contributes.commands {
            if !c.id.starts_with(&prefix) || c.id.len() == prefix.len() {
                return Err(format!("command id `{}` must start with `{prefix}`", c.id));
            }
            if !ids.insert(c.id.clone()) {
                return Err(format!("duplicate command id `{}`", c.id));
            }
        }
        let mut vids = HashSet::new();
        for v in &self.contributes.views {
            if !v.id.starts_with(&prefix) || v.id.len() == prefix.len() {
                return Err(format!("view id `{}` must start with `{prefix}`", v.id));
            }
            if !vids.insert(v.id.clone()) {
                return Err(format!("duplicate view id `{}`", v.id));
            }
            if v.location.is_empty() {
                return Err(format!("view `{}` needs a location", v.id));
            }
        }
        for a in &self.activation {
            if a == "*" || a == "startup" {
                continue;
            }
            match a.split_once(':') {
                Some(("signal", pat)) if !mmux_proto::relay::pattern_valid(pat) => {
                    return Err(format!("bad signal pattern `{pat}` (want dotted [a-z0-9_-] segments, `*`, final `**`)"))
                }
                Some((k, pat)) if ACTIVATION_KINDS.contains(&k) && !pat.is_empty() => {}
                _ => {
                    return Err(format!(
                        "bad activation `{a}` (want *, event:<topic>, worktree:<glob>, command:<id>, view:<id>, signal:<pattern>)"
                    ))
                }
            }
        }
        let mut serves = HashSet::new();
        for p in &self.bus.serve {
            if !mmux_proto::relay::pattern_valid(p) {
                return Err(format!("bad [bus] serve pattern `{p}` (want dotted [a-z0-9_-] segments, `*`, final `**`)"));
            }
            if !serves.insert(p) {
                return Err(format!("duplicate [bus] serve pattern `{p}`"));
            }
        }
        let mut seen = HashSet::new();
        for p in &self.permissions {
            if !seen.insert(*p) {
                return Err(format!("duplicate permission `{p}`"));
            }
        }
        Ok(())
    }

    /// Bus signal patterns (`signal:<pattern>` activation entries).
    pub fn signal_patterns(&self) -> Vec<String> {
        self.activation.iter().filter_map(|a| a.strip_prefix("signal:")).map(str::to_owned).collect()
    }

    /// Bus request patterns (`[bus] serve`).
    pub fn serve_patterns(&self) -> Vec<String> { self.bus.serve.clone() }

    pub fn command_ids(&self) -> Vec<String> { self.contributes.commands.iter().map(|c| c.id.clone()).collect() }

    pub fn view(&self, id: &str) -> Option<&PluginViewDecl> { self.contributes.views.iter().find(|v| v.id == id) }

    pub fn has_command(&self, id: &str) -> bool { self.contributes.commands.iter().any(|c| c.id == id) }

    /// Resolve `exec[0]` relative to the plugin dir when it is a path (`./x`, `bin/x`);
    /// bare names (`node`) are left for `PATH` lookup.
    pub fn program(&self, dir: &Path) -> PathBuf {
        let p = Path::new(&self.exec[0]);
        if p.is_absolute() {
            p.to_path_buf()
        } else if self.exec[0].contains('/') {
            dir.join(p)
        } else {
            p.to_path_buf()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmux_proto::model::ViewKind;

    const SPEC: &str = r#"
name = "pr-status"
version = "0.1.0"
exec = ["./pr-status"]
activation = ["worktree:*", "command:pr-status.*"]
permissions = ["git.read", "pane.read", "net"]

[[contributes.commands]]
id = "pr-status.open"
title = "Open PR in browser"

[[contributes.views]]
id = "pr-status.panel"
title = "Pull request"
location = "sidebar.worktree"
kind = "tree"
"#;

    #[test]
    fn parses_spec_example() {
        let m = Manifest::parse(SPEC).unwrap();
        assert_eq!(m.name, "pr-status");
        assert_eq!(m.permissions, vec![Permission::GitRead, Permission::PaneRead, Permission::Net]);
        assert_eq!(m.contributes.commands[0].title, "Open PR in browser");
        assert_eq!(m.contributes.views[0].kind, ViewKind::Tree);
        assert_eq!(m.contributes.views[0].location, "sidebar.worktree");
        assert_eq!(m.program(Path::new("/p")), PathBuf::from("/p/./pr-status"));
        assert!(m.has_command("pr-status.open"));
    }

    #[test]
    fn bare_exec_uses_path() {
        let m = Manifest::parse(&SPEC.replace(r#"["./pr-status"]"#, r#"["node", "main.js"]"#)).unwrap();
        assert_eq!(m.program(Path::new("/p")), PathBuf::from("node"));
    }

    #[track_caller]
    fn bad(from: &str, to: &str, needle: &str) {
        let e = Manifest::parse(&SPEC.replace(from, to)).unwrap_err();
        assert!(e.contains(needle), "{e} should contain {needle}");
    }

    #[test]
    fn rejects_invalid() {
        bad(r#""git.read", "pane.read""#, r#""git.read", "root""#, "unknown variant");
        bad(r#"name = "pr-status""#, r#"name = "Bad/Name""#, "bad plugin name");
        bad(r#"exec = ["./pr-status"]"#, "exec = []", "exec");
        bad(r#"id = "pr-status.open""#, r#"id = "other.open""#, "must start with");
        bad(r#""worktree:*""#, r#""on-save""#, "bad activation");
        bad(r#"kind = "tree""#, r#"kind = "webview""#, "unknown variant");
        bad(r#"version = "0.1.0""#, "version = \"0.1.0\"\nbogus = 1", "unknown field");
        bad(r#""net"]"#, r#""net", "net"]"#, "duplicate permission");
    }

    #[test]
    fn wasm_runtime() {
        let w = SPEC.replace(r#"exec = ["./pr-status"]"#, "exec = [\"plugin.wasm\"]\nruntime = \"wasm\"");
        let m = Manifest::parse(&w).unwrap();
        assert_eq!(m.runtime, Runtime::Wasm);
        assert_eq!(Manifest::parse(SPEC).unwrap().runtime, Runtime::Process);
        for bad_exec in [r#"["/abs/p.wasm"]"#, r#"["../p.wasm"]"#, r#"["p.so"]"#, r#"["p.wasm", "arg"]"#] {
            let t = SPEC.replace(r#"["./pr-status"]"#, bad_exec).replace("activation", "runtime = \"wasm\"\nactivation");
            let e = Manifest::parse(&t).unwrap_err();
            assert!(e.contains("runtime = \"wasm\""), "{bad_exec}: {e}");
        }
        let e = Manifest::parse(&SPEC.replace("activation", "runtime = \"jvm\"\nactivation")).unwrap_err();
        assert!(e.contains("unknown variant"), "{e}");
    }

    #[test]
    fn bus_declarations() {
        let t = SPEC.replace(r#""command:pr-status.*"]"#, r#""command:pr-status.*", "signal:deploy.**", "signal:*"]"#)
            + "\n[bus]\nserve = [\"db.migrate\", \"echo.**\"]\n";
        let m = Manifest::parse(&t).unwrap();
        assert_eq!(m.signal_patterns(), vec!["deploy.**", "*"]);
        assert_eq!(m.serve_patterns(), vec!["db.migrate", "echo.**"]);
        assert!(Manifest::parse(SPEC).unwrap().serve_patterns().is_empty());
        bad(r#""worktree:*""#, r#""signal:Deploy.x""#, "bad signal pattern");
        bad(r#""worktree:*""#, r#""signal:a.**.b""#, "bad signal pattern");
        bad(r#""worktree:*""#, r#""signal:""#, "bad signal pattern");
        for (serve, needle) in [(r#"["a..b"]"#, "bad [bus] serve"), (r#"["x", "x"]"#, "duplicate [bus] serve"), (r#"[]"#, "")] {
            let t = format!("{SPEC}\n[bus]\nserve = {serve}\n");
            match Manifest::parse(&t) {
                Ok(_) => assert!(needle.is_empty(), "{serve} should fail"),
                Err(e) => assert!(!needle.is_empty() && e.contains(needle), "{serve}: {e}"),
            }
        }
        let e = Manifest::parse(&format!("{SPEC}\n[bus]\npublish = true\n")).unwrap_err();
        assert!(e.contains("unknown field"), "{e}");
    }

    #[test]
    fn names() {
        assert!(valid_name("pr-status") && valid_name("a.b_c-1"));
        assert!(!valid_name("") && !valid_name("-x") && !valid_name("a/b") && !valid_name("A") && !valid_name("a..b"));
    }
}
