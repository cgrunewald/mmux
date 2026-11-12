//! What connectors show the user (§7 script protocol fd 4/5, before steps).
//! The Mac app renders these as a connect sheet; the CLI prints them and
//! reads answers from the terminal ([`TerminalUi`]); tests use scripted
//! responders.

use std::{collections::BTreeMap, io::Write, process::Stdio, sync::Mutex};

use async_trait::async_trait;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Running,
    Ok,
    Failed,
    /// Any other state string a script sends.
    Other,
}

impl StepState {
    pub fn parse(s: &str) -> Self {
        match s {
            "running" | "start" | "started" | "" => StepState::Running,
            "ok" | "done" | "success" => StepState::Ok,
            "failed" | "fail" | "error" => StepState::Failed,
            _ => StepState::Other,
        }
    }
}

/// `{"prompt": "...", "secret": bool, "id": "..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiPrompt {
    pub id: String,
    pub text: String,
    pub secret: bool,
    /// R-SSHPASS: offer "Remember password" (Keychain) with this prompt.
    pub remember: bool,
}

/// UI hooks used by connectors during prepare / stream / exec.
#[async_trait]
pub trait PromptUi: Send + Sync {
    /// Let the app run its host-specific gate before each redial after a drop.
    async fn before_reconnect(&self) {}
    /// Progress line (`{"step":..,"state":..}`, before steps, connect phases).
    fn step(&self, step: &str, state: StepState);
    /// Ask the user; `None` = cancelled.
    async fn prompt(&self, p: &UiPrompt) -> Option<String>;
    /// [`Self::prompt`] that also returns the "Remember password" choice
    /// (offered when `p.remember`). Default: never remember.
    async fn prompt_secret(&self, p: &UiPrompt) -> Option<(String, bool)> { self.prompt(p).await.map(|s| (s, false)) }
    /// Open a URL in the browser (device-code flows).
    async fn open_url(&self, url: &str);
    fn notify(&self, text: &str);
    /// Verbose diagnostics (`mmux host test`). Default: dropped.
    fn log(&self, _line: &str) {}

    /// Run an interactive `before` step in a real terminal. The app rejects such
    /// configurations. The CLI runs the step on the controlling TTY.
    /// Returns the exit status.
    async fn run_interactive(&self, cmd: &str, env: &BTreeMap<String, String>) -> std::io::Result<i32> {
        run_on_tty(cmd, env).await
    }
}

/// Run `/bin/sh -c cmd` with inherited stdio (the controlling terminal).
pub async fn run_on_tty(cmd: &str, env: &BTreeMap<String, String>) -> std::io::Result<i32> {
    let mut c = tokio::process::Command::new("/bin/sh");
    super::process::apply_login_env(&mut c);
    c.kill_on_drop(true).arg("-c").arg(cmd).envs(env).stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let st = c.status().await?;
    Ok(super::process::exit_code(&st))
}

/// No prompts possible (answers `None`); steps are dropped.
pub struct NullUi;

#[async_trait]
impl PromptUi for NullUi {
    fn step(&self, _: &str, _: StepState) {}
    async fn prompt(&self, _: &UiPrompt) -> Option<String> { None }
    async fn open_url(&self, _: &str) {}
    fn notify(&self, _: &str) {}
    async fn run_interactive(&self, cmd: &str, env: &BTreeMap<String, String>) -> std::io::Result<i32> {
        // No terminal: run it anyway with stdin closed.
        let mut c = tokio::process::Command::new("/bin/sh");
        super::process::apply_login_env(&mut c);
        let st = c
            .kill_on_drop(true)
            .arg("-c")
            .arg(cmd)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
        Ok(super::process::exit_code(&st))
    }
}

/// Whoever currently owns the terminal (e.g. `mmux attach` in raw mode with
/// a stdin pump) lends it to prompts and interactive `before` steps (F10):
/// `suspend` = stop reading stdin, leave the alternate screen, restore cooked
/// mode; `resume` = take it back (raw mode, redraw).
pub trait TtyLease: Send + Sync {
    fn suspend(&self);
    fn resume(&self);
}

static TTY_LEASE: Mutex<Option<std::sync::Arc<dyn TtyLease>>> = Mutex::new(None);
/// One terminal interaction at a time (prompts from several hosts queue).
static TTY_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Install (or clear) the process-wide terminal owner used by [`TerminalUi`].
pub fn set_tty_lease(l: Option<std::sync::Arc<dyn TtyLease>>) { *TTY_LEASE.lock().unwrap() = l; }

/// Suspends the lease holder for its lifetime.
struct Borrowed(Option<std::sync::Arc<dyn TtyLease>>);

impl Borrowed {
    fn take() -> Self {
        let l = TTY_LEASE.lock().unwrap().clone();
        if let Some(l) = &l {
            l.suspend();
        }
        Self(l)
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        if let Some(l) = &self.0 {
            l.resume();
        }
    }
}

/// CLI UI: progress to stderr, prompts on /dev/tty (no echo for secrets).
pub struct TerminalUi {
    pub verbose: bool,
    lock: Mutex<()>,
}

impl TerminalUi {
    pub fn new(verbose: bool) -> Self { Self { verbose, lock: Mutex::new(()) } }

    fn line(&self, s: &str) {
        let _g = self.lock.lock().unwrap();
        let mut e = std::io::stderr().lock();
        // \r\n: may be called while the terminal is in raw mode (attach).
        let _ = write!(e, "{s}\r\n");
    }
}

/// "Okta code" → "Okta code: "; ssh's "pw@h's password:" keeps its own colon.
fn tty_label(text: &str) -> String {
    let t = text.trim_end();
    if t.ends_with(':') || t.ends_with('?') { format!("{t} ") } else { format!("{t}: ") }
}

#[async_trait]
impl PromptUi for TerminalUi {
    fn step(&self, step: &str, state: StepState) {
        let mark = match state {
            StepState::Running => "…",
            StepState::Ok => "ok",
            StepState::Failed => "FAILED",
            StepState::Other => "·",
        };
        if self.verbose || state == StepState::Failed {
            self.line(&format!("  {mark:>6}  {step}"));
        }
    }

    async fn prompt(&self, p: &UiPrompt) -> Option<String> {
        let _turn = TTY_TURN.lock().await;
        let _tty = Borrowed::take();
        let p = p.clone();
        tokio::task::spawn_blocking(move || read_tty(&tty_label(&p.text), p.secret).ok()).await.ok().flatten()
    }

    /// R-SSHPASS: no echo on /dev/tty; then "Remember password? [y/N]".
    async fn prompt_secret(&self, p: &UiPrompt) -> Option<(String, bool)> {
        let _turn = TTY_TURN.lock().await;
        let _tty = Borrowed::take();
        let p = p.clone();
        tokio::task::spawn_blocking(move || {
            let t = read_tty(&tty_label(&p.text), p.secret).ok()?;
            let keep = p.remember && read_tty("Remember password in the Keychain? [y/N] ", false).is_ok_and(|a| a.trim().eq_ignore_ascii_case("y"));
            Some((t, keep))
        })
        .await
        .ok()
        .flatten()
    }

    async fn run_interactive(&self, cmd: &str, env: &BTreeMap<String, String>) -> std::io::Result<i32> {
        let _turn = TTY_TURN.lock().await;
        let _tty = Borrowed::take();
        run_on_tty(cmd, env).await
    }

    async fn open_url(&self, url: &str) {
        self.line(&format!("  open   {url}"));
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = tokio::process::Command::new(opener)
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }

    fn notify(&self, text: &str) { self.line(&format!("  note   {text}")); }

    fn log(&self, line: &str) {
        if self.verbose {
            self.line(&format!("         {line}"));
        }
    }
}

/// Prompt on /dev/tty; `secret` disables echo.
pub fn read_tty(prompt: &str, secret: bool) -> std::io::Result<String> {
    use std::io::BufRead;
    use std::os::fd::AsFd;
    let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    write!(tty, "{prompt}")?;
    tty.flush()?;
    let saved = nix::sys::termios::tcgetattr(tty.as_fd()).ok();
    if secret {
        if let Some(t) = &saved {
            let mut t = t.clone();
            t.local_flags.remove(nix::sys::termios::LocalFlags::ECHO);
            let _ = nix::sys::termios::tcsetattr(tty.as_fd(), nix::sys::termios::SetArg::TCSANOW, &t);
        }
    }
    let mut line = String::new();
    let res = std::io::BufReader::new(tty.try_clone()?).read_line(&mut line);
    if secret {
        if let Some(t) = &saved {
            let _ = nix::sys::termios::tcsetattr(tty.as_fd(), nix::sys::termios::SetArg::TCSANOW, t);
        }
        let _ = writeln!(tty);
    }
    res?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Test/automation UI: answers prompts from a map (by id, then by text),
/// records everything it was shown.
#[derive(Default)]
pub struct ScriptedUi {
    pub answers: BTreeMap<String, String>,
    pub log: Mutex<Vec<String>>,
}

impl ScriptedUi {
    pub fn new<I: IntoIterator<Item = (String, String)>>(answers: I) -> Self {
        Self { answers: answers.into_iter().collect(), log: Mutex::new(Vec::new()) }
    }
    pub fn events(&self) -> Vec<String> { self.log.lock().unwrap().clone() }
    fn push(&self, s: String) { self.log.lock().unwrap().push(s); }
}

#[async_trait]
impl PromptUi for ScriptedUi {
    async fn before_reconnect(&self) { self.push("before_reconnect".into()); }
    fn step(&self, step: &str, state: StepState) { self.push(format!("step {step} {state:?}")); }
    async fn prompt(&self, p: &UiPrompt) -> Option<String> {
        self.push(format!("prompt {} secret={} {}", p.id, p.secret, p.text));
        self.answers.get(&p.id).or_else(|| self.answers.get(&p.text)).cloned()
    }
    async fn open_url(&self, url: &str) { self.push(format!("open_url {url}")); }
    fn notify(&self, text: &str) { self.push(format!("notify {text}")); }
    fn log(&self, line: &str) { self.push(format!("log {line}")); }
    async fn run_interactive(&self, cmd: &str, env: &BTreeMap<String, String>) -> std::io::Result<i32> {
        self.push(format!("interactive {cmd}"));
        NullUi.run_interactive(cmd, env).await
    }
}
