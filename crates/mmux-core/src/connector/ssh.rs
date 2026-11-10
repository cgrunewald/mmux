//! Built-in ssh connector (§7): the system `/usr/bin/ssh -T` with keepalives,
//! so `~/.ssh/config`, agents, ProxyJump and ControlMaster all just work.
//!
//! stream: `ssh -T -o ServerAliveInterval=15 -o ServerAliveCountMax=3 [args] target -- '~/.local/bin/mmuxd' bridge`
//! exec:   `ssh -T [same opts] target -- <remote-quoted argv>`
//!
//! R-FISH: the remote command line goes through the user's login shell, which
//! may be fish; it is wrapped as `exec sh -c '<line>'` ([`template::posix_wrap`]).
//!
//! R-SSHPASS: password / keyboard-interactive auth. `prepare` starts an
//! askpass server ([`super::askpass`]) and, unless the user's own ssh config
//! or args already multiplex, one ControlMaster (`ssh -M -N`, ControlPersist
//! 10m, ControlPath under `/tmp/mmux-<uid>/`) so a connect asks for the
//! password once for probe, upload, exec and stream.

use std::{
    io::Read,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use bytes::Bytes;

use super::{
    askpass::{self, Askpass},
    classify, process,
    secret::{self, DynStore},
    template, Class, Connector, Failure, Output, StepState, Stream, Ui, REMOTE_MMUXD,
};

/// How long a password prompt may wait for the user.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(180);
pub const CONTROL_PERSIST: &str = "10m";
/// Connect-sheet step while ssh authenticates (password prompts appear under it).
pub const SIGN_IN_STEP: &str = "Sign in (ssh)";

/// Auth state shared by clones of one connector.
#[derive(Default)]
pub struct SshAuth {
    askpass: Mutex<Option<Arc<Askpass>>>,
    /// Resolved once per connector: (`user@target`, our Control* options or
    /// empty when the user's config/args already multiplex).
    resolved: Mutex<Option<(String, Vec<String>)>>,
    /// Remembered passwords (Keychain); None = never stored.
    pub store: Option<DynStore>,
    /// `$MMUX_SSH_ASKPASS=0`: plain ssh (no askpass, no ControlMaster).
    pub off: bool,
    /// `ssh -G`'s `hostname` (what QUIC dials), resolved once.
    hostname: Mutex<Option<String>>,
}

impl std::fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SshAuth {{ resolved: {:?}, store: {}, off: {} }}", self.resolved.lock().unwrap(), self.store.is_some(), self.off)
    }
}

#[derive(Debug, Clone)]
pub struct SshConnector {
    /// ssh binary (default `/usr/bin/ssh`, `$MMUX_SSH` overrides).
    pub ssh: String,
    pub target: String,
    /// Extra ssh options (connector `args` then host `ssh_args`).
    pub args: Vec<String>,
    pub remote_mmuxd: String,
    pub keepalive_secs: u32,
    pub auth: Arc<SshAuth>,
}

impl SshConnector {
    pub fn new(target: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            ssh: std::env::var("MMUX_SSH").unwrap_or_else(|_| "/usr/bin/ssh".into()),
            target: target.into(),
            args,
            remote_mmuxd: REMOTE_MMUXD.into(),
            keepalive_secs: 15,
            auth: Arc::new(SshAuth { store: secret::default_store(), off: std::env::var("MMUX_SSH_ASKPASS").is_ok_and(|v| v == "0"), ..Default::default() }),
        }
    }

    /// Full argv for a remote command line.
    pub fn argv(&self, remote_cmdline: &str) -> Vec<String> {
        // ssh keeps the FIRST value of an option, so defaults only go in
        // when the user's args don't set them.
        let has = |k: &str| self.args.iter().any(|a| a.to_ascii_lowercase().contains(&k.to_ascii_lowercase()));
        let mut v = vec![self.ssh.clone(), "-T".into()];
        if !has("ServerAliveInterval") {
            v.extend(["-o".into(), format!("ServerAliveInterval={}", self.keepalive_secs)]);
        }
        if !has("ServerAliveCountMax") {
            v.extend(["-o".into(), "ServerAliveCountMax=3".into()]);
        }
        if let Some((_, mux)) = &*self.auth.resolved.lock().unwrap() {
            v.extend(mux.iter().cloned());
        }
        v.extend(self.args.iter().cloned());
        v.push(self.target.clone());
        v.push("--".into());
        v.push(remote_cmdline.into());
        v
    }

    fn command(&self, remote_cmdline: &str) -> tokio::process::Command {
        // R-FISH: the remote login shell may not be POSIX; sh parses our line
        let argv = self.argv(&template::posix_wrap(remote_cmdline));
        let mut c = tokio::process::Command::new(process::program(&argv[0]));
        c.args(&argv[1..]);
        process::prepare_cmd(&mut c);
        self.auth_env(&mut c);
        c
    }

    fn auth_env(&self, c: &mut tokio::process::Command) {
        if let Some(ap) = &*self.auth.askpass.lock().unwrap() {
            for (k, v) in ap.env() {
                c.env(k, v);
            }
        }
    }

    /// The user's args or ssh config already set up multiplexing.
    fn user_mux(&self, g: &str) -> bool {
        let args = self.args.join(" ").to_ascii_lowercase();
        if args.contains("controlmaster") || args.contains("controlpath") || self.args.iter().any(|a| a == "-S" || a == "-M") {
            return true;
        }
        g.lines().any(|l| match l.split_once(' ') {
            Some(("controlpath", v)) => v.trim() != "none",
            Some(("controlmaster", v)) => v.trim() != "false",
            _ => false,
        })
    }

    /// `ssh -G`: user name + whether to add our ControlMaster. Once per connector.
    async fn resolve(&self) -> (String, Vec<String>) {
        if let Some(r) = self.auth.resolved.lock().unwrap().clone() {
            return r;
        }
        let mut c = tokio::process::Command::new(process::program(&self.ssh));
        c.args(&self.args).arg("-G").arg(&self.target);
        process::prepare_cmd(&mut c);
        let g = match process::run(c, None, "prepare").await {
            Ok(o) => o.stdout_str(),
            Err(e) => {
                tracing::debug!(host = %self.target, err = %e, "ssh -G failed; using defaults");
                String::new()
            }
        };
        let user = g.lines().find_map(|l| l.strip_prefix("user ")).map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned).unwrap_or_else(|| std::env::var("USER").unwrap_or_default());
        let host = self.target.rsplit_once('@').map(|(_, h)| h).unwrap_or(&self.target);
        let mux = match (self.user_mux(&g), askpass::runtime_dir()) {
            (false, Ok(rt)) => vec![
                "-o".into(),
                format!("ControlPath={}/cm-%C", rt.display()),
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                format!("ControlPersist={CONTROL_PERSIST}"),
            ],
            _ => Vec::new(),
        };
        tracing::debug!(host = %self.target, control_master = !mux.is_empty(), "ssh: resolved");
        let r = (format!("{user}@{host}"), mux);
        *self.auth.resolved.lock().unwrap() = Some(r.clone());
        r
    }

    /// The host name ssh actually connects to (`ssh -G`: `HostName` from
    /// ~/.ssh/config, else the target's host part). QUIC dials it.
    pub async fn hostname(&self) -> String {
        if let Some(h) = self.auth.hostname.lock().unwrap().clone() {
            return h;
        }
        let mut c = tokio::process::Command::new(process::program(&self.ssh));
        c.args(&self.args).arg("-G").arg(&self.target);
        process::prepare_cmd(&mut c);
        let g = process::run(c, None, "prepare").await.map(|o| o.stdout_str()).unwrap_or_default();
        let fallback = self.target.rsplit_once('@').map(|(_, h)| h).unwrap_or(&self.target).to_owned();
        let h = g.lines().find_map(|l| l.strip_prefix("hostname ")).map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned).unwrap_or(fallback);
        *self.auth.hostname.lock().unwrap() = Some(h.clone());
        h
    }

    /// The askpass server for this connector (started on first use).
    fn askpass(&self, account: &str) -> Option<Arc<Askpass>> {
        let mut g = self.auth.askpass.lock().unwrap();
        if g.is_none() {
            match Askpass::start(&self.target, account, self.auth.store.clone()) {
                Ok(a) => *g = Some(Arc::new(a)),
                Err(e) => tracing::warn!(host = %self.target, err = %e, "ssh askpass unavailable; password auth won't work"),
            }
        }
        g.clone()
    }

    /// `ssh <opts> <extra…> target` (no remote command): for -O and the master.
    fn bare(&self, extra: &[&str]) -> Vec<String> {
        let mut a: Vec<String> = self.argv("true");
        a.truncate(a.len() - 2); // `-- true`
        let target = a.pop().unwrap_or_default();
        a.extend(extra.iter().map(|s| s.to_string()));
        a.push(target);
        a
    }

    async fn ctl_op(&self, op: &str) -> bool {
        let a = self.bare(&["-O", op]);
        let mut c = tokio::process::Command::new(process::program(&a[0]));
        c.args(&a[1..]);
        process::prepare_cmd(&mut c);
        process::run(c, None, "prepare").await.is_ok_and(|o| o.success())
    }

    /// Our ControlMaster is up (`ssh -O check`).
    async fn master_alive(&self) -> bool { self.ctl_op("check").await }

    /// Start the ControlMaster (`ssh -M -N`, its own session, outlives this
    /// connect for ControlPersist) and wait until it is authenticated; the
    /// password prompt (if any) happens here, once.
    async fn ensure_master(&self, ui: &Ui, ap: &Askpass) -> Result<(), Failure> {
        if self.master_alive().await {
            return Ok(());
        }
        // the sheet's prompt (if ssh asks) sits under this step
        let step = SIGN_IN_STEP;
        ui.step(step, StepState::Running);
        let t0 = Instant::now();
        tracing::debug!(host = %self.target, "ssh: starting ControlMaster");
        let r = self.start_master(ap).await;
        match &r {
            Ok(()) => tracing::info!(host = %self.target, dur_ms = t0.elapsed().as_millis() as u64, "ssh: signed in (ControlMaster up)"),
            Err(f) => tracing::warn!(host = %self.target, err = %f, dur_ms = t0.elapsed().as_millis() as u64, "ssh: sign-in failed"),
        }
        if r.is_err() {
            // its ssh is gone: no prompt may stay open (or answer a later ssh) in this connect
            ap.give_up();
        }
        ui.step(step, if r.is_ok() { StepState::Ok } else { StepState::Failed });
        r
    }

    async fn start_master(&self, ap: &Askpass) -> Result<(), Failure> {
        let a = self.bare(&["-N", "-n"]);
        let mut c = std::process::Command::new(process::program(&a[0]));
        c.args(&a[1..]);
        if let Some(env) = process::login_env() {
            c.envs(env);
        }
        for (k, v) in ap.env() {
            c.env(k, v);
        }
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        // SAFETY: setsid is async-signal-safe; the master must not die with our process group.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = super::process::spawn_std(&mut c).map_err(|e| Failure::io("auth", &e))?; // f58: one fork at a time
        let mut err = child.stderr.take().unwrap();
        let tail = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        // AUTH_TIMEOUT is for a hung ssh, not a person typing: time with a prompt open doesn't count
        let mut waited = Duration::ZERO;
        let mut last = Instant::now();
        let mut n = 0u32;
        loop {
            let now = Instant::now();
            if !ap.asking() {
                waited += now - last;
            }
            last = now;
            if let Ok(Some(st)) = child.try_wait() {
                // ControlPersist: ssh forks the master into the background and exits 0
                if st.success() && self.master_alive().await {
                    ap.auth_ok();
                    return Ok(());
                }
                let stderr = tail.join().unwrap_or_default();
                return Err(Failure::exit("auth", process::exit_code(&st), stderr));
            }
            // fallback (no ControlPersist fork): poll the socket now and then
            n += 1;
            if n % 20 == 0 && self.master_alive().await {
                ap.auth_ok();
                return Ok(());
            }
            if waited > AUTH_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new("auth", "ssh authentication timed out"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Stop our ControlMaster (tests; forget a session).
    pub async fn close_master(&self) { let _ = self.ctl_op("exit").await; }

    /// Askpass counters (tests / `host test`).
    pub fn askpass_stats(&self) -> Option<(u32, u32, u32)> {
        use std::sync::atomic::Ordering::SeqCst;
        self.auth.askpass.lock().unwrap().as_ref().map(|a| {
            let s = a.stats();
            (s.prompts.load(SeqCst), s.stored.load(SeqCst), s.rejected.load(SeqCst))
        })
    }
}

#[async_trait]
impl Connector for SshConnector {
    fn kind(&self) -> &'static str { "ssh" }

    async fn prepare(&self, ui: &Ui, _need: super::Need) -> Result<(), Failure> {
        if self.auth.off {
            return Ok(());
        }
        let (account, mux) = self.resolve().await;
        let Some(ap) = self.askpass(&account) else { return Ok(()) };
        ap.set_ui(ui);
        ap.begin_connect();
        if !mux.is_empty() {
            // auth refused / cancelled ends the connect here; anything else
            // (unreachable, DNS) is left to the probe, which reports it as usual
            if let Err(f) = self.ensure_master(ui, &ap).await {
                if classify::classify_ssh(&f) == Class::Fatal {
                    return Err(f);
                }
                tracing::debug!(host = %self.target, err = %f, "ssh: ControlMaster failed (not fatal); leaving it to the probe");
            }
        }
        Ok(())
    }

    fn connected(&self) {
        if let Some(ap) = &*self.auth.askpass.lock().unwrap() {
            ap.auth_ok();
        }
    }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        process::run(self.command(&template::remote_join(argv)), stdin, "exec").await
    }

    async fn open_stream(&self, _ui: &super::Ui) -> Result<Stream, Failure> {
        let line = template::remote_join(&[self.remote_mmuxd.as_str(), "bridge"]);
        process::spawn_stream(self.command(&line), format!("ssh {}", self.target), "stream")
    }

    fn classify(&self, f: &Failure) -> Class { classify::classify_ssh(f) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_shape() {
        let s = SshConnector { ssh: "/usr/bin/ssh".into(), ..SshConnector::new("atlas", vec!["-F".into(), "/x/ssh_config".into()]) };
        assert_eq!(
            s.argv(&template::remote_join(&[REMOTE_MMUXD, "bridge"])),
            [
                "/usr/bin/ssh",
                "-T",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-F",
                "/x/ssh_config",
                "atlas",
                "--",
                "~/.local/bin/mmuxd bridge"
            ]
        );
        assert_eq!(template::posix_wrap("~/.local/bin/mmuxd bridge"), "exec sh -c '~/.local/bin/mmuxd bridge'");
        let s = SshConnector { ssh: "ssh".into(), ..SshConnector::new("atlas", vec!["-o".into(), "ServerAliveInterval=1".into()]) };
        assert_eq!(s.argv("x"), ["ssh", "-T", "-o", "ServerAliveCountMax=3", "-o", "ServerAliveInterval=1", "atlas", "--", "x"]);
    }

    /// R-FISH: whatever the login shell (sh, bash, zsh, fish), the wrapped
    /// line reaches sh unchanged: quotes, backslashes, `$`, `~`, newlines.
    #[test]
    fn posix_wrap_survives_every_login_shell() {
        let line = template::remote_join(&["sh", "-c", "printf '%s|' \"$0\" \"$1\" \"$2\"; echo; [ -d ~ ] && echo home", "it's \\n a\\b", "x\ny $HOME `q` \"d\"\\"]);
        let want = std::process::Command::new("/bin/sh").arg("-c").arg(&line).output().unwrap().stdout;
        assert!(String::from_utf8_lossy(&want).ends_with("home\n"), "{}", String::from_utf8_lossy(&want));
        let wrapped = template::posix_wrap(&line);
        let mut tried = 0;
        for shell in ["/bin/sh", "/bin/bash", "/bin/zsh", "/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"] {
            if !std::path::Path::new(shell).exists() {
                continue;
            }
            tried += 1;
            let got = std::process::Command::new(shell).arg("-c").arg(&wrapped).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&got.stdout), String::from_utf8_lossy(&want), "{shell}: {}", String::from_utf8_lossy(&got.stderr));
        }
        assert!(tried >= 2);
    }

    /// A fake `ssh` that runs the remote command line locally proves the
    /// quoting: what the remote shell sees is exactly our argv.
    #[tokio::test]
    async fn exec_through_fake_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("ssh");
        // last arg is the remote command line; run it with sh like sshd would
        std::fs::write(&fake, "#!/bin/sh\nfor a; do last=$a; done\nexec /bin/sh -c \"$last\"\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let s = SshConnector { ssh: fake.to_string_lossy().into(), ..SshConnector::new("h", vec![]) };
        let out = s.exec(&["sh", "-c", "printf '%s|' \"$0\" \"$1\"", "it's", "a b"], None).await.unwrap();
        assert_eq!(out.stdout_str(), "it's|a b|");
        let out = s.exec(&["cat"], Some(Bytes::from_static(b"stdin ok"))).await.unwrap();
        assert_eq!(out.stdout_str(), "stdin ok");
        let out = s.exec(&["sh", "-c", "echo oops >&2; exit 7"], None).await.unwrap();
        assert_eq!((out.status, out.stderr.as_str()), (7, "oops\n"));
        // upload via default `cat > dst`
        let dst = dir.path().join("up load.bin");
        s.upload(Bytes::from_static(b"\x00\x01binary"), dst.to_str().unwrap()).await.unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"\x00\x01binary");
    }
}
