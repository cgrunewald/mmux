//! Shell integration (§5): the repo's clean-room `shell-integration/` tree is
//! embedded in the binary and installed to `~/.local/share/mmux/shell-integration`
//! on start; panes running zsh, bash or fish get it injected:
//!
//! - zsh:  `ZDOTDIR=<dir>/zsh`, `MMUX_ORIG_ZDOTDIR=<user's ZDOTDIR>` (only if it was set)
//! - bash: `bash --rcfile <dir>/bash/mmux.bash` (interactive, non-login)
//! - fish: `fish --init-command "source <dir>/fish/vendor_conf.d/mmux.fish"`
//!
//! All shells also get `MMUX_SHELL_INTEGRATION_DIR=<dir>`. Injection only
//! happens when the shell is started without extra args (other than login
//! flags) and `MMUX_SHELL_INTEGRATION` isn't `0`.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use include_dir::{include_dir, Dir};

static EMBEDDED: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/../../shell-integration");

/// Write the embedded tree under `dest` (files rewritten only when changed).
pub fn install(dest: &Path) -> io::Result<()> {
    fn walk(d: &Dir<'_>, dest: &Path) -> io::Result<()> {
        for f in d.files() {
            let p = dest.join(f.path());
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if std::fs::read(&p).ok().as_deref() != Some(f.contents()) {
                std::fs::write(&p, f.contents())?;
            }
        }
        for sub in d.dirs() {
            walk(sub, dest)?;
        }
        Ok(())
    }
    std::fs::create_dir_all(dest)?;
    walk(&EMBEDDED, dest)
}

/// Default install location.
pub fn default_dir() -> PathBuf { crate::paths::data_dir().join("shell-integration") }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

pub fn detect(program: &str) -> Option<Shell> {
    let base = program.rsplit('/').next().unwrap_or(program).trim_start_matches('-');
    match base {
        "zsh" => Some(Shell::Zsh),
        "bash" => Some(Shell::Bash),
        "fish" => Some(Shell::Fish),
        _ => None,
    }
}

fn get<'a>(env: &'a [(OsString, OsString)], k: &str) -> Option<&'a OsString> {
    env.iter().rev().find(|(ek, _)| ek == k).map(|(_, v)| v)
}

fn set(env: &mut Vec<(OsString, OsString)>, k: &str, v: impl Into<OsString>) {
    env.retain(|(ek, _)| ek != k);
    env.push((k.into(), v.into()));
}

fn unset(env: &mut Vec<(OsString, OsString)>, k: &str) { env.retain(|(ek, _)| ek != k); }

/// Rewrite `argv`/`env` to load the integration from `dir`. Returns the shell
/// that was set up, if any.
pub fn inject(dir: &Path, argv: &mut Vec<String>, env: &mut Vec<(OsString, OsString)>) -> Option<Shell> {
    if get(env, "MMUX_SHELL_INTEGRATION").is_some_and(|v| v == "0") {
        return None;
    }
    let shell = detect(argv.first()?)?;
    let only_login_flags = argv[1..].iter().all(|a| matches!(a.as_str(), "-l" | "--login" | "-i" | "--interactive"));
    if !only_login_flags {
        return None;
    }
    set(env, "MMUX_SHELL_INTEGRATION_DIR", dir.as_os_str());
    match shell {
        Shell::Zsh => {
            match get(env, "ZDOTDIR").cloned() {
                Some(orig) => set(env, "MMUX_ORIG_ZDOTDIR", orig),
                None => unset(env, "MMUX_ORIG_ZDOTDIR"),
            }
            set(env, "ZDOTDIR", dir.join("zsh").as_os_str());
        }
        Shell::Bash => {
            // --rcfile only applies to interactive non-login bash.
            argv.truncate(1);
            argv.push("--rcfile".into());
            argv.push(dir.join("bash/mmux.bash").to_string_lossy().into_owned());
            argv.push("-i".into());
        }
        Shell::Fish => {
            let script = dir.join("fish/vendor_conf.d/mmux.fish");
            argv.push("--init-command".into());
            argv.push(format!("source '{}'", script.to_string_lossy().replace('\'', "\\'")));
        }
    }
    Some(shell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_tree_has_all_shells() {
        for p in ["zsh/.zshenv", "zsh/mmux.zsh", "bash/mmux.bash", "fish/vendor_conf.d/mmux.fish"] {
            assert!(EMBEDDED.get_file(p).is_some(), "{p} missing");
        }
        let t = tempfile_dir();
        install(&t).unwrap();
        assert!(t.join("zsh/.zshenv").is_file());
        assert!(t.join("bash/mmux.bash").is_file());
        std::fs::remove_dir_all(&t).ok();
    }

    fn tempfile_dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("mmuxd-si-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn inject_rules() {
        let d = Path::new("/si");
        let mut argv = vec!["/bin/zsh".to_string()];
        let mut env = vec![("ZDOTDIR".into(), "/home/u/.zsh".into())];
        assert_eq!(inject(d, &mut argv, &mut env), Some(Shell::Zsh));
        assert_eq!(get(&env, "ZDOTDIR").unwrap(), "/si/zsh");
        assert_eq!(get(&env, "MMUX_ORIG_ZDOTDIR").unwrap(), "/home/u/.zsh");
        assert_eq!(get(&env, "MMUX_SHELL_INTEGRATION_DIR").unwrap(), "/si");

        let mut argv = vec!["bash".to_string()];
        let mut env = vec![];
        inject(d, &mut argv, &mut env);
        assert_eq!(argv, ["bash", "--rcfile", "/si/bash/mmux.bash", "-i"]);

        let mut argv = vec!["fish".to_string(), "-l".to_string()];
        inject(d, &mut argv, &mut env);
        assert_eq!(argv[2], "--init-command");

        let mut argv = vec!["bash".to_string(), "-c".to_string(), "x".to_string()];
        assert_eq!(inject(d, &mut argv, &mut vec![]), None);
        let mut argv = vec!["vim".to_string()];
        assert_eq!(inject(d, &mut argv, &mut vec![]), None);
        let mut argv = vec!["zsh".to_string()];
        assert_eq!(inject(d, &mut argv, &mut vec![("MMUX_SHELL_INTEGRATION".into(), "0".into())]), None);
    }
}
