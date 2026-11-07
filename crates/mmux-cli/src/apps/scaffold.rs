//! `mmux apps new <name> [--role R]… [--ts|--rust] [--dir D]` (bead f30):
//! app.toml + one service for every role, from the templates embedded below
//! (`templates/`). Writes only into the target dir, which must be missing or empty.
//!
//! ```text
//!  <dir>/app.toml               first role: count = 1, serves <name>.*; other roles: every machine,
//!                               [talk] "<role> -> <first>" = ["topic:<name>.*"]
//!  --ts   service/main.ts       node ≥ 22.18; vendor/mmux-app-sdk.mjs (+ .d.mts) = sdk/app-ts/dist
//!         package.json
//!  --rust Cargo.toml, src/main.rs, exec bin/<name> (cargo build, copy into bin/)
//!  .mmuxignore
//! ```

use std::path::{Path, PathBuf};

use mmux_fleet::AppManifest;
use mmux_proto::fleet::exit;

use super::ctx::{Args, ERROR};

const APP_TOML: &str = include_str!("templates/app.toml");
const ROLE_FIRST: &str = include_str!("templates/role-first.toml");
const ROLE_OTHER: &str = include_str!("templates/role-other.toml");
const IGNORE: &str = include_str!("templates/mmuxignore");
const TS_MAIN: &str = include_str!("templates/ts/main.ts");
const TS_PACKAGE: &str = include_str!("templates/ts/package.json");
const RUST_CARGO: &str = include_str!("templates/rust/Cargo.toml");
const RUST_MAIN: &str = include_str!("templates/rust/main.rs");
/// The TS SDK, vendored into TS apps (self-contained: only `node:` imports).
const SDK_JS: &str = include_str!("../../../../sdk/app-ts/dist/index.js");
const SDK_DTS: &str = include_str!("../../../../sdk/app-ts/dist/index.d.ts");

/// `[a-z][a-z0-9-]{0,31}` (the manifest's app / role name rule).
fn name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 32 && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn fill(t: &str, vars: &[(&str, &str)]) -> String {
    let mut s = t.to_owned();
    for (k, v) in vars {
        s = s.replace(&format!("{{{{{k}}}}}"), v);
    }
    s
}

/// The files of a new app: `(relative path, contents, executable)`.
pub fn files(name: &str, roles: &[String], rust: bool) -> Vec<(String, String, bool)> {
    let first = roles[0].as_str();
    let role_list = roles.join(", ");
    let exec = if rust { format!("[\"bin/{name}\"]") } else { "[\"node\", \"service/main.ts\"]".to_owned() };
    let mut role_blocks = String::new();
    for (i, r) in roles.iter().enumerate() {
        let t = if i == 0 { ROLE_FIRST } else { ROLE_OTHER };
        role_blocks.push_str(&fill(t, &[("role", r), ("exec", &exec), ("name", name)]));
    }
    let mut talk = String::new();
    if roles.len() > 1 {
        talk.push_str("\n[talk]                         # who may ask whom, and what\n");
        for r in &roles[1..] {
            talk.push_str(&format!("\"{r} -> {first}\" = [\"topic:{name}.*\"]\n"));
        }
    }
    let lang = if rust { "Rust" } else { "TypeScript" };
    let vars = [("name", name), ("first", first), ("role_list", role_list.as_str()), ("lang", lang)];
    let app_toml = fill(APP_TOML, &[("roles", &role_blocks), ("talk", &talk)]);
    let mut out = vec![("app.toml".to_owned(), fill(&app_toml, &vars), false), (".mmuxignore".to_owned(), IGNORE.to_owned(), false)];
    if rust {
        out.push(("Cargo.toml".into(), fill(RUST_CARGO, &vars), false));
        out.push(("src/main.rs".into(), fill(RUST_MAIN, &vars), false));
    } else {
        out.push(("service/main.ts".into(), fill(TS_MAIN, &vars), false));
        out.push(("package.json".into(), fill(TS_PACKAGE, &vars), false));
        out.push(("vendor/mmux-app-sdk.mjs".into(), SDK_JS.to_owned(), false));
        out.push(("vendor/mmux-app-sdk.d.mts".into(), SDK_DTS.to_owned(), false));
    }
    out
}

fn write_all(dir: &Path, files: &[(String, String, bool)]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for (rel, text, exec) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(&p).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))?;
        if *exec {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

pub fn run(a: &Args) -> i32 {
    let usage = "usage: mmux apps new <name> [--role R]… [--ts|--rust] [--dir D]";
    let [_, name] = a.pos.as_slice() else {
        eprintln!("{usage}");
        return exit::USAGE;
    };
    if !name_ok(name) {
        eprintln!("mmux apps new: bad app name {name:?} (want [a-z][a-z0-9-]{{0,31}})\n{usage}");
        return exit::USAGE;
    }
    if a.ts && a.rust {
        eprintln!("mmux apps new: --ts or --rust, not both");
        return exit::USAGE;
    }
    let mut roles: Vec<String> = Vec::new();
    for r in &a.roles {
        if !name_ok(r) {
            eprintln!("mmux apps new: bad role name {r:?} (want [a-z][a-z0-9-]{{0,31}})");
            return exit::USAGE;
        }
        if !roles.contains(r) {
            roles.push(r.clone());
        }
    }
    if roles.is_empty() {
        roles.push("server".into());
    }
    let files = files(name, &roles, a.rust);
    // the scaffold must load as a valid manifest before anything is written
    if let Err(d) = AppManifest::parse(&files[0].1) {
        eprintln!("mmux apps new: internal error, the generated app.toml does not validate:");
        for d in d {
            eprintln!("  {d}");
        }
        return ERROR;
    }
    let dir: PathBuf = a.dir.clone().unwrap_or_else(|| PathBuf::from(name));
    match std::fs::read_dir(&dir) {
        Ok(mut rd) => {
            if rd.next().is_some() {
                eprintln!("mmux apps new: {} is not empty; nothing written (pick another --dir)", dir.display());
                return exit::USAGE;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("mmux apps new: {}: {e}", dir.display());
            return ERROR;
        }
    }
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| write_all(&dir, &files)) {
        eprintln!("mmux apps new: {}: {e}", dir.display());
        return ERROR;
    }
    println!("created {} ({}, roles {}):", dir.display(), if a.rust { "Rust" } else { "TypeScript" }, roles.join(", "));
    for (rel, _, _) in &files {
        println!("  {rel}");
    }
    if a.rust {
        println!("next: point Cargo.toml at mmux-app-sdk, `cargo build --release && mkdir -p bin && cp target/release/{name} bin/`, then `mmux apps dev {}`", dir.display());
    } else {
        println!("next: `mmux apps dev {}` (runs it on your machines) or `mmux apps install {}`", dir.display(), dir.display());
    }
    exit::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scaffold_validates() {
        for rust in [false, true] {
            for roles in [vec!["server".to_owned()], vec!["server".into(), "worker".into(), "probe".into()]] {
                let f = files("demo-app", &roles, rust);
                let m = AppManifest::parse(&f[0].1).unwrap_or_else(|d| panic!("{d:?}\n{}", f[0].1));
                assert_eq!(m.roles.len(), roles.len());
                assert!(!f.iter().filter(|(p, _, _)| !p.starts_with("vendor/")).any(|(_, t, _)| t.contains("{{")), "unfilled placeholder");
            }
        }
        assert!(!name_ok("Demo") && !name_ok("") && !name_ok("9x") && name_ok("a-1"));
    }
}
