//! `js-file <path>`: config-dir-relative paths only (§19.5). No absolute paths, no `..`, and the
//! resolved file (symlinks followed) must still be inside the config dir.

use std::path::{Component, Path, PathBuf};

/// The file `js-file <rel>` names under `config_dir`, or why it is refused.
pub fn resolve_js_file(config_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let shown = || rel.chars().take(120).collect::<String>();
    if rel.is_empty() {
        return Err("js-file: empty path".into());
    }
    let p = Path::new(rel);
    for c in p.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err(format!("js-file: `{}` leaves the config dir (`..` is not allowed)", shown())),
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("js-file: `{}` is absolute; give a path relative to the config dir ({})", shown(), config_dir.display()))
            }
        }
    }
    let root = config_dir.canonicalize().map_err(|e| format!("js-file: config dir {}: {e}", config_dir.display()))?;
    let full = root.join(p);
    let real = full.canonicalize().map_err(|e| format!("js-file: `{}`: {e}", shown()))?;
    if !real.starts_with(&root) {
        return Err(format!("js-file: `{}` leaves the config dir (symlink)", shown()));
    }
    if !real.is_file() {
        return Err(format!("js-file: `{}` is not a file", shown()));
    }
    Ok(real)
}
