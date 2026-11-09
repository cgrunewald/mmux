//! `mmux apps new <name> --template cli-tool` (bead f61): the generated app validates, its own
//! test (`node --test test/`, a fake tool on PATH) passes, bad combinations write nothing, and
//! the plain scaffold is unchanged. Every run gets a temp HOME/XDG; nothing touches the real home.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use mmux_fleet::AppManifest;

fn mmux(home: &Path, args: &[&str]) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    c.args(args).current_dir(home).stdin(Stdio::null());
    for k in ["MMUXD_SOCKET", "MMUX_SOCKET", "MMUX_VERBOSE", "MMUX_FLEET_CONTROL"] {
        c.env_remove(k);
    }
    for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "cfg"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
        c.env(k, home.join(sub));
    }
    c.env("MMUX_CONFIG", home.join("config.toml")).env("MMUX_CTL", home.join("no-app.sock")).env("MMUX_BOOTSTRAP", "never").env("MMUX_AGENTS_TTY", "0");
    let o = c.output().unwrap();
    let r = (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
    eprintln!("$ mmux {}\n-> {}\n{}{}", args.join(" "), r.0, r.1, r.2);
    r
}

fn node_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("GH_PRS_NODE") {
        return p.into();
    }
    ["/opt/homebrew/bin/node", "/usr/local/bin/node", "/usr/bin/node"].iter().map(PathBuf::from).find(|p| p.exists()).expect("a node binary (set GH_PRS_NODE)")
}

fn home() -> tempfile::TempDir {
    let t = tempfile::Builder::new().prefix("msc").tempdir_in("/tmp").unwrap();
    for d in ["home", "cfg", "data", "state", "cache", "run", "claude", "codex"] {
        std::fs::create_dir_all(t.path().join(d)).unwrap();
    }
    t
}

#[test]
fn cli_tool_template_makes_an_app_whose_own_test_passes() {
    let h = home();
    let dir = h.path().join("kubectl-pods");
    let (c, out, _) = mmux(h.path(), &["apps", "new", "kubectl-pods", "--template", "cli-tool", "--role", "pods", "--dir", dir.to_str().unwrap()]);
    assert_eq!(c, 0);
    assert!(out.contains("template cli-tool, roles pods"), "{out}");
    for f in ["app.toml", ".mmuxignore", "README.md", "service.mjs", "lib.mjs", "web/index.html", "web/panel.js", "test/lib.test.mjs", "vendor/mmux-app-sdk.mjs", "vendor/mmux-app-sdk.d.mts"] {
        assert!(dir.join(f).is_file(), "{f} missing");
    }
    let toml = std::fs::read_to_string(dir.join("app.toml")).unwrap();
    let m = AppManifest::parse(&toml).unwrap_or_else(|d| panic!("{d:?}\n{toml}"));
    assert_eq!(m.roles.keys().collect::<Vec<_>>(), ["pods"]);
    let role = &m.roles["pods"];
    assert_eq!(role.serve, ["kubectl-pods.list", "kubectl-pods.summary"]);
    assert!(toml.contains(r#"prefer = ["label:kubectl-pods"]"#) && toml.contains(r#""mac -> pods""#), "{toml}");
    assert!(role.grants.is_empty(), "no grants by default: {:?}", role.grants);
    let lib = std::fs::read_to_string(dir.join("lib.mjs")).unwrap();
    assert!(lib.contains("execFile(opts.bin, args") && !lib.contains("exec(") && !lib.contains("shell:"), "execFile with argv only");

    // the generated app's own test: a fake `kubectl-pods` on PATH, never a real tool
    // the test files by name: `node --test <dir>` reads the dir as a module path on some Node versions
    let mut tests: Vec<String> = std::fs::read_dir(dir.join("test")).unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".test.mjs")).map(|n| format!("test/{n}")).collect();
    tests.sort();
    assert!(!tests.is_empty(), "the template has test/*.test.mjs");
    let o = Command::new(node_bin()).arg("--test").args(&tests).current_dir(&dir).env("HOME", h.path().join("home")).stdin(Stdio::null()).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    eprintln!("{text}");
    assert!(o.status.success(), "generated test failed:\n{text}");
    assert!(text.contains("ℹ pass 3") && text.contains("ℹ fail 0"), "{text}");
}

#[test]
fn cli_tool_default_role_and_refusals() {
    let h = home();
    let dir = h.path().join("a");
    let (c, out, _) = mmux(h.path(), &["apps", "new", "probe-x", "--template", "cli-tool", "--dir", dir.to_str().unwrap()]);
    assert_eq!(c, 0);
    assert!(out.contains("roles tool"), "default role `tool`: {out}");
    assert!(std::fs::read_to_string(dir.join("app.toml")).unwrap().contains("[roles.tool]"));

    for (args, want) in [
        (vec!["--template", "nope"], "unknown template"),
        (vec!["--template", "cli-tool", "--rust"], "TypeScript only"),
        (vec!["--template", "cli-tool", "--role", "a", "--role", "b"], "one role"),
        (vec!["--template"], "needs a value"),
    ] {
        let d = h.path().join("refused");
        // flags last: a bare `--template` at the end has no value
        let mut a = vec!["apps", "new", "x", "--dir", d.to_str().unwrap()];
        a.extend(args.iter().copied());
        let (c, _, err) = mmux(h.path(), &a);
        assert_eq!(c, 2, "{args:?}");
        assert!(err.contains(want), "{args:?}: {err}");
        assert!(!d.exists(), "{args:?} wrote {d:?}");
    }

    // without --template: the plain TypeScript scaffold, as before
    let plain = h.path().join("plain");
    let (c, _, _) = mmux(h.path(), &["apps", "new", "plain", "--dir", plain.to_str().unwrap()]);
    assert_eq!(c, 0);
    assert!(plain.join("service/main.ts").is_file() && !plain.join("lib.mjs").exists() && std::fs::read_to_string(plain.join("app.toml")).unwrap().contains("[roles.server]"));
}
