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
//!  --template job               one scheduled job role (app.toml schedule + run, job.sh, README.md)
//!  --template cli-tool          one role wrapping a CLI (execFile, cache, typed errors), a panel  // f61
//!                               stub and a test with a fake tool on PATH (templates/cli-tool/) // f61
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
/// f61: `--template cli-tool` (reference app: apps/gh-prs): `(path, template)`.
const CLI_TOOL: &[(&str, &str)] = &[
    ("app.toml", include_str!("templates/cli-tool/app.toml")),
    (".mmuxignore", include_str!("templates/cli-tool/mmuxignore")),
    ("README.md", include_str!("templates/cli-tool/README.md")),
    ("service.mjs", include_str!("templates/cli-tool/service.mjs")),
    ("lib.mjs", include_str!("templates/cli-tool/lib.mjs")),
    ("web/index.html", include_str!("templates/cli-tool/web/index.html")),
    ("web/panel.js", include_str!("templates/cli-tool/web/panel.js")),
    ("test/lib.test.mjs", include_str!("templates/cli-tool/test/lib.test.mjs")),
];
/// `--template job`: one scheduled job role (docs/apps.md §15): `(path, template, executable)`.
const JOB: &[(&str, &str, bool)] = &[("app.toml", include_str!("templates/job/app.toml"), false), (".mmuxignore", include_str!("templates/mmuxignore"), false), ("job.sh", include_str!("templates/job/job.sh"), true), ("README.md", include_str!("templates/job/README.md"), false)];
/// f61: the `--template` names.
pub const TEMPLATES: &[&str] = &["cli-tool", "job"];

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

/// f61: the files of a `--template cli-tool` app: one role `role` wrapping a CLI.
pub fn cli_tool_files(name: &str, role: &str) -> Vec<(String, String, bool)> {
    let vars = [("name", name), ("role", role)];
    let mut out: Vec<(String, String, bool)> = CLI_TOOL.iter().map(|(p, t)| ((*p).to_owned(), fill(t, &vars), false)).collect();
    out.push(("vendor/mmux-app-sdk.mjs".into(), SDK_JS.to_owned(), false));
    out.push(("vendor/mmux-app-sdk.d.mts".into(), SDK_DTS.to_owned(), false));
    out
}

/// `--template job`: one scheduled job role `role` running `job.sh` nightly.
pub fn job_files(name: &str, role: &str) -> Vec<(String, String, bool)> {
    let vars = [("name", name), ("role", role)];
    JOB.iter().map(|(p, t, x)| ((*p).to_owned(), fill(t, &vars), *x)).collect()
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
    let usage = "usage: mmux apps new <name> [--role R]… [--ts|--rust] [--template cli-tool|job] [--dir D]"; // f61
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
    // f61: --template cli-tool (TypeScript, one role, default `tool`)
    let template = match a.template.as_deref() {
        None => None,
        Some(t) if TEMPLATES.contains(&t) => Some(t),
        Some(t) => {
            eprintln!("mmux apps new: unknown template {t:?} (templates: {})\n{usage}", TEMPLATES.join(", "));
            return exit::USAGE;
        }
    };
    if template == Some("cli-tool") && a.rust {
        eprintln!("mmux apps new: --template cli-tool is TypeScript only (drop --rust)");
        return exit::USAGE;
    }
    if let Some(t) = template.filter(|_| roles.len() > 1) {
        eprintln!("mmux apps new: --template {t} makes one role (got --role {})", roles.join(", --role "));
        return exit::USAGE;
    }
    if roles.is_empty() {
        roles.push(match template { Some("job") => "nightly", Some(_) => "tool", None => "server" }.into()); // f61: cli-tool's default role
    }
    let files = match template { Some("job") => job_files(name, &roles[0]), Some(_) => cli_tool_files(name, &roles[0]), None => files(name, &roles, a.rust) }; // f61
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
    println!("created {} ({}{}, roles {}):", dir.display(), match template { Some("job") => "shell", _ if a.rust => "Rust", _ => "TypeScript" }, template.map(|t| format!(", template {t}")).unwrap_or_default(), roles.join(", ")); // f61
    for (rel, _, _) in &files {
        println!("  {rel}");
    }
    if template == Some("job") {
        println!("next: edit job.sh and the schedule in app.toml, `mmux fleet label <machine> {name}`, then `mmux apps install {}`; `mmux apps jobs {name}` shows its runs", dir.display());
    } else if template.is_some() {
        // f61
        println!("next: set [config] bin/targets in app.toml, edit toolArgs/parse in lib.mjs, `node --test {}/test/`, then `mmux fleet label <machine> {name}` and `mmux apps dev {}`", dir.display(), dir.display());
    } else if a.rust {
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

    #[test]
    fn job_template_validates_as_a_scheduled_job() {
        let f = job_files("backup", "nightly");
        let m = AppManifest::parse(&f[0].1).unwrap_or_else(|d| panic!("{d:?}\n{}", f[0].1));
        let r = &m.roles["nightly"];
        assert!(r.is_job() && r.schedule.as_ref().unwrap().cron == "0 3 * * *", "{r:?}");
        assert!(f.iter().any(|(p, _, x)| p == "job.sh" && *x));
        assert!(!f.iter().any(|(_, t, _)| t.contains("{{")), "unfilled placeholder");
    }

    #[test]
    fn cli_tool_scaffold_validates() {
        // f61
        let f = cli_tool_files("kube-pods", "pods");
        let m = AppManifest::parse(&f[0].1).unwrap_or_else(|d| panic!("{d:?}\n{}", f[0].1));
        assert_eq!(m.roles.keys().collect::<Vec<_>>(), ["pods"]);
        assert!(!f.iter().filter(|(p, _, _)| !p.starts_with("vendor/")).any(|(_, t, _)| t.contains("{{")), "unfilled placeholder");
    }
}
