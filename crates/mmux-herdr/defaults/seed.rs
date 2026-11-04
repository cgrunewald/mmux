// mmux herdr defaults: the files seeded into a new herdr home, embedded in the binary.
//
// `include!` this file (as the body of a module) from any crate that seeds a home; the `include_bytes!` paths
// below are relative to this file. `mmux herdr` (crates/mmux-cli/src/herdr.rs) does. Keep FILES in sync with
// the folder: crates/mmux-cli/tests/herdr.rs fails when a file here is not listed (or a listed one is gone).
//
// Rule: seeding never overwrites. A file is written only when it is missing AND was never seeded before
// (`.state/seeded` lists every path ever offered), so a default the person deleted stays deleted, and a new
// default added in a later mmux version still arrives.

/// Home-relative path → bytes. `licenses/herdr-app/*` carries the Apache-2.0 LICENSE + NOTICE with the files.
pub const FILES: &[(&str, &[u8])] = &[
    ("licenses/herdr-app/LICENSE", include_bytes!("LICENSE")),
    ("licenses/herdr-app/NOTICE", include_bytes!("NOTICE")),
    ("icons/agent.svg", include_bytes!("icons/agent.svg")),
    ("icons/program.svg", include_bytes!("icons/program.svg")),
    ("icons/shell.svg", include_bytes!("icons/shell.svg")),
    ("keys.json", include_bytes!("keys.json")),
    ("keys.macos.json", include_bytes!("keys.macos.json")),
    ("layouts/mmux.json", include_bytes!("layouts/mmux.json")),
    ("mods/changes/changes.svg", include_bytes!("mods/changes/changes.svg")),
    ("mods/changes/main.js", include_bytes!("mods/changes/main.js")),
    ("mods/changes/mod.json", include_bytes!("mods/changes/mod.json")),
    ("mods/confirm/main.js", include_bytes!("mods/confirm/main.js")),
    ("mods/confirm/mod.json", include_bytes!("mods/confirm/mod.json")),
    ("mods/files/chevron-down.svg", include_bytes!("mods/files/chevron-down.svg")),
    ("mods/files/chevron-right.svg", include_bytes!("mods/files/chevron-right.svg")),
    ("mods/files/file.svg", include_bytes!("mods/files/file.svg")),
    ("mods/files/folder.svg", include_bytes!("mods/files/folder.svg")),
    ("mods/files/main.js", include_bytes!("mods/files/main.js")),
    ("mods/files/mod.json", include_bytes!("mods/files/mod.json")),
    ("mods/machine-add/main.js", include_bytes!("mods/machine-add/main.js")),
    ("mods/machine-add/mod.json", include_bytes!("mods/machine-add/mod.json")),
    ("mods/menu/main.js", include_bytes!("mods/menu/main.js")),
    ("mods/menu/mod.json", include_bytes!("mods/menu/mod.json")),
    ("mods/new-menu/main.js", include_bytes!("mods/new-menu/main.js")),
    ("mods/new-menu/mod.json", include_bytes!("mods/new-menu/mod.json")),
    ("mods/picker/main.js", include_bytes!("mods/picker/main.js")),
    ("mods/picker/mod.json", include_bytes!("mods/picker/mod.json")),
    ("mods/prompt/main.js", include_bytes!("mods/prompt/main.js")),
    ("mods/prompt/mod.json", include_bytes!("mods/prompt/mod.json")),
    ("mods/toast/main.js", include_bytes!("mods/toast/main.js")),
    ("mods/toast/mod.json", include_bytes!("mods/toast/mod.json")),
    ("mods/worktree/main.js", include_bytes!("mods/worktree/main.js")),
    ("mods/worktree/mod.json", include_bytes!("mods/worktree/mod.json")),
    ("programs.json", include_bytes!("programs.json")),
];

/// Home-relative path of the record of every path ever seeded (one per line).
pub const SEED_STATE: &str = ".state/seeded";

/// What [`seed`] did (home-relative paths).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedReport {
    /// Defaults written now.
    pub written: Vec<String>,
    /// Defaults offered for the first time but left alone: the person already has that file.
    pub kept: Vec<String>,
}

/// Seeds `root` with [`FILES`]; see the rule at the top of this file. Writes are atomic (temp + rename).
pub fn seed(root: &std::path::Path) -> std::io::Result<SeedReport> {
    use std::io::Write as _;
    let state = root.join(SEED_STATE);
    let done: std::collections::HashSet<String> = match std::fs::read_to_string(&state) {
        Ok(t) => t.lines().map(str::to_owned).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e),
    };
    let mut report = SeedReport::default();
    let mut offered = Vec::new();
    for (rel, bytes) in FILES {
        if done.contains(*rel) {
            continue;
        }
        let path = root.join(rel);
        if std::fs::symlink_metadata(&path).is_ok() {
            report.kept.push(rel.to_string());
        } else {
            let dir = path.parent().expect("FILES paths have a parent");
            std::fs::create_dir_all(dir)?;
            let tmp = dir.join(format!(".{}.seed-tmp", path.file_name().unwrap().to_string_lossy()));
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, &path)?;
            report.written.push(rel.to_string());
        }
        offered.push(*rel);
    }
    if !offered.is_empty() {
        std::fs::create_dir_all(state.parent().expect("state has a parent"))?;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&state)?;
        for rel in offered {
            writeln!(f, "{rel}")?;
        }
    }
    Ok(report)
}
