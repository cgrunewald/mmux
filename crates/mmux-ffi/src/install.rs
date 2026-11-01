//! R-SINGLE "Install Command-Line Tool…" (app menu + `install-cli` command): copy the
//! bundled single `mmux` binary to `~/.local/bin/mmux` and point `~/.local/bin/mmuxd`
//! at it — the same layout as scripts/install.sh and remote bootstrap.

use std::path::{Path, PathBuf};

/// The binary to install: `$MMUX_CLI_SOURCE`, the app bundle's `Contents/Resources/bin/mmux`
/// (this Mac's copy, embeds the remote hashes), else a dev build's `target/dist/host/mmux`.
pub fn source() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MMUX_CLI_SOURCE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = mmux_core::bootstrap::bundle_resource("bin/mmux").filter(|p| p.is_file()) {
        return Some(p);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dist/host/mmux");
    dev.is_file().then_some(dev)
}

/// Default target dir: `~/.local/bin`.
pub fn default_dir() -> PathBuf {
    mmux_core::connector::config::home().join(".local/bin")
}

/// Copy `src` → `<dir>/mmux` (atomic rename) and link `<dir>/mmuxd` → `mmux`
/// (an existing `mmuxd` file is replaced by the link, atomically). Returns a summary.
pub fn install(src: &Path, dir: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(".mmux.new");
    std::fs::copy(src, &tmp)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, dir.join("mmux"))?;
    let link = dir.join("mmuxd");
    if std::fs::read_link(&link).ok().as_deref() != Some(Path::new("mmux")) {
        let t = dir.join(".mmuxd.link");
        let _ = std::fs::remove_file(&t);
        std::os::unix::fs::symlink("mmux", &t)?;
        std::fs::rename(&t, &link)?;
    }
    let on_path =
        std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|x| x == dir));
    Ok(format!(
        "Installed mmux in {}{}",
        dir.display(),
        if on_path {
            String::new()
        } else {
            format!(" — add {} to your PATH", dir.display())
        }
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn installs_binary_and_link_replacing_old_mmuxd() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src-mmux");
        std::fs::write(&src, b"#!/bin/sh\necho mmux 9\n").unwrap();
        let bin = d.path().join("home/.local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("mmuxd"), b"old daemon").unwrap();
        let msg = super::install(&src, &bin).unwrap();
        assert!(msg.starts_with("Installed mmux in"), "{msg}");
        assert_eq!(
            std::fs::read(bin.join("mmux")).unwrap(),
            b"#!/bin/sh\necho mmux 9\n"
        );
        assert_eq!(
            std::fs::read_link(bin.join("mmuxd")).unwrap(),
            std::path::Path::new("mmux")
        );
        let out = std::process::Command::new(bin.join("mmuxd"))
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"mmux 9\n", "link runs the binary");
        // idempotent
        super::install(&src, &bin).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&bin)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["mmux", "mmuxd"]);
    }
}
