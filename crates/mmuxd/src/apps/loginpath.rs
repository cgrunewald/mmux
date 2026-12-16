//! The PATH an app service or job gets on a Mac (GitHub #10): the user's
//! login-shell PATH, captured once per daemon, so `exec = ["node", …]` finds
//! the `node` from mise / nvm / fnm / Homebrew like a terminal does.
//!
//! ```text
//!  first service / job start ─► LoginPath::login() (once; spawn_blocking from async code)
//!     $SHELL -l -i -c 'printf "\n<BEGIN>%s<END>\n" "$PATH"'
//!        clean env (HOME, USER, SHELL, locale, TMPDIR, TERM=dumb, PATH=/usr/bin:/bin:/usr/sbin:/sbin)
//!        stdin /dev/null, stderr dropped, its own session (no controlling tty)
//!        ≤ CAPTURE_TIMEOUT, else SIGKILL to its group ─► fall back
//!     stdout ─► only the text between the markers; only absolute entries kept
//!  child PATH = <mmuxd's dir> : <login entries> : <daemon PATH entries not already in it>
//! ```
//!
//! macOS only by default ([`LoginPath::from_env`]); Linux keeps the daemon's
//! PATH. `MMUX_APPS_PATH` in the daemon's env replaces the captured PATH on
//! any OS (empty = no capture: the daemon's PATH only). A shell that hangs,
//! fails, prints junk, or is missing never blocks the daemon for longer than
//! the timeout: the service gets the daemon's PATH instead.

use std::{
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

/// Longest a login shell may take to print its PATH.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
/// Daemon env var: this PATH instead of the login shell's (empty = none).
pub const OVERRIDE_ENV: &str = "MMUX_APPS_PATH";
/// Most stdout read from the shell (rc noise included).
const MAX_OUTPUT: u64 = 1 << 20;
const BEGIN: &str = "__MMUX_LOGIN_PATH_BEGIN__";
const END: &str = "__MMUX_LOGIN_PATH_END__";
/// The PATH the capturing shell itself starts with.
const BASE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// Env vars the capturing shell inherits from the daemon (nothing else).
const SHELL_ENV: &[&str] = &["HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TZ"];

/// Where the login part of a child's PATH comes from.
#[derive(Debug, Clone)]
enum Source {
    /// No login PATH: today's behavior (Linux).
    None,
    /// A fixed PATH (`MMUX_APPS_PATH`).
    Fixed(String),
    /// Run this shell once (`None` = no shell known: fall back).
    Shell(Option<PathBuf>, Duration),
}

/// The login PATH of this daemon, captured at most once.
#[derive(Debug)]
pub struct LoginPath {
    source: Source,
    cell: OnceLock<Option<String>>,
}

impl LoginPath {
    /// No login PATH: children get the daemon's PATH (today's behavior).
    pub fn disabled() -> LoginPath { LoginPath { source: Source::None, cell: OnceLock::new() } }

    /// Capture with `shell` (once, on first use), bounded by `timeout`.
    pub fn shell(shell: impl Into<PathBuf>, timeout: Duration) -> LoginPath { LoginPath { source: Source::Shell(Some(shell.into()), timeout), cell: OnceLock::new() } }

    /// Always `path` (empty = none).
    pub fn fixed(path: impl Into<String>) -> LoginPath { LoginPath { source: Source::Fixed(path.into()), cell: OnceLock::new() } }

    /// The daemon's: `MMUX_APPS_PATH` when set; else on macOS the user's
    /// login shell (`$SHELL`, or the passwd entry's); else disabled.
    pub fn from_env() -> LoginPath {
        if let Some(p) = std::env::var_os(OVERRIDE_ENV) {
            return LoginPath::fixed(p.to_string_lossy().into_owned());
        }
        if cfg!(target_os = "macos") {
            return LoginPath { source: Source::Shell(user_shell(), CAPTURE_TIMEOUT), cell: OnceLock::new() };
        }
        LoginPath::disabled()
    }

    /// The login PATH (`None`: disabled, or the capture failed). The first
    /// call may block up to the timeout; call it from a blocking thread
    /// ([`warm`]) in async code.
    pub fn login(&self) -> Option<&str> {
        self.cell
            .get_or_init(|| match &self.source {
                Source::None => None,
                Source::Fixed(p) => clean(p),
                Source::Shell(None, _) => {
                    tracing::warn!("apps: no login shell known ($SHELL unset); services get the daemon's PATH");
                    None
                }
                Source::Shell(Some(sh), timeout) => {
                    let t0 = Instant::now();
                    match capture(sh, *timeout) {
                        Ok(p) => {
                            tracing::info!(shell = %sh.display(), entries = p.split(':').count(), ms = t0.elapsed().as_millis() as u64, "apps: login-shell PATH captured");
                            Some(p)
                        }
                        Err(e) => {
                            tracing::warn!(shell = %sh.display(), err = %e, ms = t0.elapsed().as_millis() as u64, "apps: login-shell PATH capture failed; services get the daemon's PATH");
                            None
                        }
                    }
                }
            })
            .as_deref()
    }

    /// A child's PATH: `dir` (mmuxd's own dir) first, then the login PATH,
    /// then the entries of `own` (the daemon's PATH) not already in it. No
    /// login PATH: `dir:own`, exactly as before.
    pub fn child_path(&self, dir: Option<&str>, own: &str) -> String {
        match self.login() {
            Some(login) => merge(dir.into_iter().chain(login.split(':')).chain(own.split(':'))),
            None => match dir {
                Some(d) if own.is_empty() => d.to_owned(),
                Some(d) => format!("{d}:{own}"),
                None => own.to_owned(),
            },
        }
    }
}

/// The daemon's [`LoginPath`] ([`LoginPath::from_env`], built on first use).
pub fn global() -> Arc<LoginPath> {
    static G: OnceLock<Arc<LoginPath>> = OnceLock::new();
    G.get_or_init(|| Arc::new(LoginPath::from_env())).clone()
}

/// Capture `lp`'s login PATH on a blocking thread (async callers, before a spawn).
pub async fn warm_path(lp: Arc<LoginPath>) {
    if lp.cell.get().is_some() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        lp.login();
    })
    .await;
}

/// [`warm_path`] of the daemon's [`global`].
pub async fn warm() { warm_path(global()).await }

/// Entries in order, empty and repeated ones dropped.
fn merge<'a>(entries: impl Iterator<Item = &'a str>) -> String {
    let mut out: Vec<&str> = Vec::new();
    for e in entries {
        if !e.is_empty() && !out.contains(&e) {
            out.push(e);
        }
    }
    out.join(":")
}

/// Only absolute entries, no control chars; `None` when nothing is left.
fn clean(p: &str) -> Option<String> {
    let p = merge(p.split(':').filter(|e| e.starts_with('/') && !e.chars().any(char::is_control)));
    (!p.is_empty()).then_some(p)
}

/// The PATH between the last markers of a shell's stdout (rc noise around it
/// is ignored), cleaned; `None` when there is no well-formed one.
pub fn parse(out: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(out);
    let start = s.rfind(BEGIN)? + BEGIN.len();
    let len = s[start..].find(END)?;
    let p = &s[start..start + len];
    if p.contains(['\n', '\r', '\0']) {
        return None;
    }
    clean(p)
}

/// The command the login shell runs (POSIX sh, bash, zsh and fish all take it).
pub fn command() -> String { format!("printf '\\n{BEGIN}%s{END}\\n' \"$PATH\"") }

/// Run `shell -l -i -c <command>` in a clean env and its own session, and
/// parse its PATH. Never blocks longer than `timeout` (+ a kill): a shell
/// that outlives it is SIGKILLed with its whole group.
pub fn capture(shell: &Path, timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-i", "-c", &command()])
        .env_clear()
        .envs(SHELL_ENV.iter().filter_map(|k| std::env::var_os(k).map(|v| (*k, v))))
        .env("TERM", "dumb")
        .env("PATH", BASE_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(home) = std::env::var_os("HOME") {
        cmd.current_dir(home);
    }
    // SAFETY: setsid is async-signal-safe. A new session: no controlling tty
    // (an interactive shell cannot stop on SIGTTIN/SIGTTOU) and its own group.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", shell.display()))?;
    let pid = child.id() as i32;
    let mut stdout = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::Builder::new().name("mmux-loginpath".into()).spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = stdout.as_mut() {
            let _ = o.take(MAX_OUTPUT).read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    if reader.is_err() {
        unsafe { libc::killpg(pid, libc::SIGKILL) };
        let _ = child.wait();
        return Err("no reader thread".into());
    }
    let out = rx.recv_timeout(timeout);
    // whatever the rc started (still holding the pipe or not) dies with it
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    let status = child.wait().ok();
    let out = out.map_err(|_| format!("no PATH within {} ms (killed)", timeout.as_millis()))?;
    parse(&out).ok_or_else(|| format!("no PATH in its output ({} bytes, {})", out.len(), status.map_or("status unknown".to_owned(), |s| s.to_string())))
}

/// `$SHELL`, else the passwd entry's shell.
fn user_shell() -> Option<PathBuf> {
    if let Some(s) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(s));
    }
    // SAFETY: getpwuid's result is read at once, on this thread.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        let s = std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

/// `prog` (no `/`) on `path`: the first executable regular file.
pub fn find_on_path(prog: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(prog)).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_only_the_marked_path() {
        let out = format!("Welcome!\nPATH=/evil\n{BEGIN}/a/bin:rel:/usr/bin:/a/bin{END}\nbye\n");
        assert_eq!(parse(out.as_bytes()).as_deref(), Some("/a/bin:/usr/bin"));
        assert_eq!(parse(b"just noise"), None);
        assert_eq!(parse(format!("{BEGIN}rel:also{END}").as_bytes()), None);
        assert_eq!(parse(format!("{BEGIN}/a\n/b{END}").as_bytes()), None);
    }

    #[test]
    fn child_path_merges_login_first() {
        let lp = LoginPath::fixed("/login/bin:/usr/bin");
        assert_eq!(lp.child_path(Some("/mmux"), "/usr/bin:/bin:/login/bin"), "/mmux:/login/bin:/usr/bin:/bin");
        let off = LoginPath::disabled();
        assert_eq!(off.child_path(Some("/mmux"), "/usr/bin:/bin"), "/mmux:/usr/bin:/bin");
        assert_eq!(off.child_path(Some("/mmux"), ""), "/mmux");
        assert_eq!(LoginPath::fixed("").child_path(None, "/usr/bin"), "/usr/bin");
    }
}
