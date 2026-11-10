//! Bug-report bundles (`mmux logs bundle`, the daemon's `logs.bundle`): a
//! `.tar.gz` of the log files plus text the caller collected (version, net
//! status, hosts, redacted config, OS info). Built with the system `tar`
//! (present wherever mmux runs: releases ship as `.tar.gz`).
//!
//! ```text
//!  <tmp>/mmux-bundle-<node>-<stamp>/            0700, removed afterwards
//!     logs/<every *.jsonl*, mmuxd.log*>          copied (they rotate under us)
//!     <extras: version.txt, net-status.json, …>
//!  tar -czf <out> -C <tmp> mmux-bundle-<node>-<stamp>
//! ```

use std::{
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

/// Log files under `dir` worth bundling: rotated sets of `*.jsonl` and `mmuxd.log`.
pub fn log_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(".jsonl") || n.starts_with("mmuxd.log")))
        .collect();
    v.sort();
    v
}

/// `uname -a` (+ `sw_vers` on macOS).
pub fn os_info() -> String {
    let run = |c: &str, a: &[&str]| Command::new(c).args(a).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut s = run("uname", &["-a"]);
    if cfg!(target_os = "macos") {
        s.push_str(&run("sw_vers", &[]));
    }
    s
}

fn write_private(p: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)?;
    f.write_all(bytes)
}

/// Build `out` (`.tar.gz`, `0600`) from the log files in each `(dir, subdir)` and `extras`
/// (`(file name, contents)`). Returns its size.
pub fn build(out: &Path, name: &str, log_dirs: &[(&Path, &str)], extras: &[(String, Vec<u8>)]) -> io::Result<u64> {
    let stamp = crate::time::rfc3339_ms(crate::time::now_ms()).replace([':', '.'], "");
    let tmp = std::env::temp_dir().join(format!("mmux-bundle-{}-{stamp}", std::process::id()));
    crate::rotate::ensure_dir(&tmp)?;
    let r = (|| {
        let top_name = format!("{}-{stamp}", if name.is_empty() { "mmux-bundle" } else { name });
        let top = tmp.join(&top_name);
        crate::rotate::ensure_dir(&top)?;
        for (dir, sub) in log_dirs {
            let dst = top.join(sub);
            crate::rotate::ensure_dir(&dst)?;
            for f in log_files(dir) {
                if let Some(n) = f.file_name() {
                    // a file mid-rotation may vanish: skip it
                    let _ = std::fs::copy(&f, dst.join(n));
                }
            }
        }
        for (n, bytes) in extras {
            let n = Path::new(n).file_name().map(|s| s.to_owned()).unwrap_or_else(|| "extra.txt".into());
            write_private(&top.join(n), bytes)?;
        }
        if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let o = Command::new("tar").arg("-czf").arg(out).arg("-C").arg(&tmp).arg(&top_name).output()?;
        if !o.status.success() {
            return Err(io::Error::other(format!("tar: {}", String::from_utf8_lossy(&o.stderr).trim())));
        }
        std::fs::set_permissions(out, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(std::fs::metadata(out)?.len())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_has_logs_and_extras() {
        let d = tempfile::tempdir().unwrap();
        let logs = d.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("mmuxd.jsonl"), "{}\n").unwrap();
        std::fs::write(logs.join("mmuxd.jsonl.1"), "{}\n").unwrap();
        std::fs::write(logs.join("notes.txt"), "no").unwrap();
        let out = d.path().join("b.tar.gz");
        let n = build(&out, "mmux-bundle-forge", &[(&logs, "logs")], &[("version.txt".into(), b"mmux 0.2.0\n".to_vec())]).unwrap();
        assert!(n > 0);
        let list = Command::new("tar").arg("-tzf").arg(&out).output().unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        assert!(list.contains("logs/mmuxd.jsonl") && list.contains("logs/mmuxd.jsonl.1") && list.contains("version.txt"), "{list}");
        assert!(!list.contains("notes.txt"), "{list}");
        assert!(list.lines().all(|l| l.starts_with("mmux-bundle-forge-")), "{list}");
    }
}
