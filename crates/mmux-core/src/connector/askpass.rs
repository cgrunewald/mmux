//! R-SSHPASS: ssh password / keyboard-interactive auth through mmux.
//!
//! ssh has no terminal here (connector processes run in their own session),
//! so it can't prompt. We run it with `SSH_ASKPASS=<helper>` and
//! `SSH_ASKPASS_REQUIRE=force`; the helper is `mmux askpass "<ssh's prompt>"`.
//!
//! ```text
//! ssh ──exec──► mmux askpass "dev@pwbox's password: "
//!                 │ unix socket $MMUX_ASKPASS_SOCK (in a 0700 dir; both ends check the peer uid)
//!                 ▼ {"prompt": …}
//!   Askpass server (the app / CLI process that runs the connector)
//!     1. a remembered password (Keychain "mmux ssh", user@host), once per connect
//!     2. else the user: app connect sheet (secure field + "Remember password"),
//!        CLI: /dev/tty without echo
//!   ◄─ {"ok": true, "secret": …} → helper prints it, exits 0  (cancel: exit 1)
//! ```
//! ssh asking again in the same connect means the stored password was wrong:
//! it is deleted and the user is asked. A typed password marked "remember" is
//! stored only after auth succeeded ([`Askpass::auth_ok`]). The password is
//! never logged, emitted or journaled ([`Secret`] formats as `•••`).

use std::{
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::{
    secret::{DynStore, Secret},
    Ui, UiPrompt,
};

/// Socket the helper talks to.
pub const ENV_SOCK: &str = "MMUX_ASKPASS_SOCK";

#[derive(Serialize, Deserialize)]
pub struct Req {
    pub prompt: String,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Resp {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

impl std::fmt::Debug for Resp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resp {{ ok: {}, secret: {} }}", self.ok, if self.secret.is_some() { "•••" } else { "None" })
    }
}

/// `/tmp/mmux-<uid>`: short (unix socket paths and ssh ControlPath must fit
/// in 104 bytes), 0700, ours. Refuses a dir someone else owns or can read.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let d = PathBuf::from(format!("/tmp/mmux-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&d) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = std::fs::symlink_metadata(&d)?;
    if !m.is_dir() || m.uid() != uid {
        return Err(io::Error::other(format!("{} is not a directory owned by uid {uid}", d.display())));
    }
    if m.mode() & 0o077 != 0 {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(d)
}

/// The `mmux` binary that runs `mmux askpass`: `$MMUX_BIN`, the app bundle's
/// copy, this executable if it is `mmux`, `~/.local/bin/mmux`, else `mmux`.
pub fn mmux_program() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_BIN") {
        return p.into();
    }
    if let Some(b) = crate::bootstrap::bundle_resource("bin/mmux").filter(|b| b.exists()) {
        return b;
    }
    if let Ok(me) = std::env::current_exe() {
        if me.file_name().is_some_and(|n| n == "mmux") {
            return me;
        }
    }
    let home = super::config::home().join(".local/bin/mmux");
    if home.exists() {
        return home;
    }
    super::process::program("mmux")
}

/// The helper ssh runs (`SSH_ASKPASS` must be one executable path):
/// `<runtime>/askpass` = `exec <mmux> askpass "$@"`.
pub fn helper() -> io::Result<PathBuf> {
    let p = runtime_dir()?.join("askpass");
    let body = format!("#!/bin/sh\nexec {} askpass \"$@\"\n", super::template::sh_quote(&mmux_program().to_string_lossy()));
    if std::fs::read_to_string(&p).ok().as_deref() != Some(body.as_str()) {
        let tmp = p.with_extension(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&tmp, &body)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))?;
        std::fs::rename(&tmp, &p)?;
    }
    Ok(p)
}

/// A prompt that wants a secret (password, passphrase, PIN, OTP), vs. a
/// yes/no confirmation (unknown host key).
pub fn is_secret(prompt: &str) -> bool { !prompt.contains("(yes/no") }

/// A password prompt (offers "Remember password"; answered from the store).
pub fn is_password(prompt: &str) -> bool {
    let p = prompt.to_ascii_lowercase();
    p.contains("password") && !p.contains("passphrase")
}

struct Shared {
    host: String,
    account: Mutex<String>,
    ui: Mutex<Option<Ui>>,
    store: Option<DynStore>,
    /// This connect was answered from the store (a second request = it was wrong).
    answered_stored: AtomicBool,
    /// The user cancelled in this connect: ssh's further tries (it re-asks
    /// up to NumberOfPasswordPrompts) fail without asking again.
    cancelled: AtomicBool,
    /// Typed with "Remember password": stored after auth succeeded.
    pending: Mutex<Option<Secret>>,
    /// One prompt at a time.
    serial: tokio::sync::Mutex<()>,
    /// The user is being asked right now (the sign-in timeout doesn't run meanwhile).
    asking: AtomicBool,
    /// Sign-in gave up: an open prompt is withdrawn (it would hold `serial` forever).
    give_up: tokio::sync::Notify,
    stats: Stats,
}

#[derive(Default, Debug)]
pub struct Stats {
    /// Requests from ssh.
    pub requests: AtomicU32,
    /// Asked the user.
    pub prompts: AtomicU32,
    /// Answered from the store.
    pub stored: AtomicU32,
    /// Stored password rejected by the server and deleted.
    pub rejected: AtomicU32,
}

/// Per-connector askpass server. Dropping it removes the socket.
pub struct Askpass {
    sock: PathBuf,
    helper: PathBuf,
    sh: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for Askpass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "Askpass({})", self.sock.display()) }
}

impl Drop for Askpass {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.sock);
    }
}

static SEQ: AtomicU32 = AtomicU32::new(0);

impl Askpass {
    /// Bind the socket and serve (needs a tokio runtime). `host` labels the
    /// prompt; `account` (`user@host`) keys the store.
    pub fn start(host: &str, account: &str, store: Option<DynStore>) -> io::Result<Askpass> {
        let dir = runtime_dir()?;
        let helper = helper()?;
        let sock = dir.join(format!("ap-{}-{}.sock", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&sock);
        let l = tokio::net::UnixListener::bind(&sock)?;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
        let sh = Arc::new(Shared {
            host: host.into(),
            account: Mutex::new(account.into()),
            ui: Mutex::new(None),
            store,
            answered_stored: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            pending: Mutex::new(None),
            serial: tokio::sync::Mutex::new(()),
            asking: AtomicBool::new(false),
            give_up: tokio::sync::Notify::new(),
            stats: Stats::default(),
        });
        let w = Arc::downgrade(&sh);
        let task = tokio::spawn(async move {
            let me = unsafe { libc::getuid() };
            while let Ok((s, _)) = l.accept().await {
                // only our own processes
                if !s.peer_cred().is_ok_and(|c| c.uid() == me) {
                    continue;
                }
                let Some(sh) = w.upgrade() else { return };
                tokio::spawn(async move { serve(sh, s).await });
            }
        });
        Ok(Askpass { sock, helper, sh, task })
    }

    /// Environment for ssh. `DISPLAY` only matters to OpenSSH < 8.4, which
    /// ignores `SSH_ASKPASS_REQUIRE`.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut v = vec![
            ("SSH_ASKPASS", self.helper.display().to_string()),
            ("SSH_ASKPASS_REQUIRE", "force".into()),
            (ENV_SOCK, self.sock.display().to_string()),
        ];
        if std::env::var_os("DISPLAY").is_none() {
            v.push(("DISPLAY", ":0".into()));
        }
        v
    }

    pub fn sock(&self) -> &Path { &self.sock }

    pub fn set_ui(&self, ui: &Ui) { *self.sh.ui.lock().unwrap() = Some(ui.clone()); }

    pub fn set_account(&self, account: &str) { *self.sh.account.lock().unwrap() = account.into(); }

    pub fn account(&self) -> String { self.sh.account.lock().unwrap().clone() }

    /// A new connect starts: the store may answer once again.
    pub fn begin_connect(&self) {
        self.sh.answered_stored.store(false, Ordering::SeqCst);
        self.sh.cancelled.store(false, Ordering::SeqCst);
    }

    /// Auth worked: store a password the user asked to remember.
    pub fn auth_ok(&self) {
        let p = self.sh.pending.lock().unwrap().take();
        if let (Some(p), Some(st)) = (p, &self.sh.store) {
            let acct = self.account();
            if let Err(e) = st.set(&acct, &p) {
                if let Some(ui) = self.sh.ui.lock().unwrap().clone() {
                    ui.log(&format!("{}: could not remember the password: {e}", self.sh.host));
                }
            }
        }
    }

    pub fn stats(&self) -> &Stats { &self.sh.stats }

    /// A prompt is open and waiting for the user.
    pub fn asking(&self) -> bool { self.sh.asking.load(Ordering::SeqCst) }

    /// Sign-in failed or timed out: withdraw an open prompt (its ssh is gone) and
    /// answer ssh's further requests in this connect with nothing, so a later ssh
    /// (the probe) fails fast instead of waiting on a prompt nobody can see.
    pub fn give_up(&self) {
        self.sh.cancelled.store(true, Ordering::SeqCst);
        self.sh.give_up.notify_waiters();
    }
}

async fn serve(sh: Arc<Shared>, s: tokio::net::UnixStream) {
    let (r, mut w) = s.into_split();
    let mut line = String::new();
    if BufReader::new(r).read_line(&mut line).await.is_err() {
        return;
    }
    let resp = match serde_json::from_str::<Req>(&line) {
        Ok(req) => match answer(&sh, req.prompt.trim()).await {
            Some(s) => Resp { ok: true, secret: Some(s.expose().to_owned()) },
            None => Resp::default(),
        },
        Err(_) => Resp::default(),
    };
    let mut out = serde_json::to_vec(&resp).unwrap_or_default();
    out.push(b'\n');
    let _ = w.write_all(&out).await;
    let _ = w.shutdown().await;
}

async fn answer(sh: &Shared, prompt: &str) -> Option<Secret> {
    let _one = sh.serial.lock().await;
    sh.stats.requests.fetch_add(1, Ordering::SeqCst);
    let password = is_password(prompt);
    let acct = sh.account.lock().unwrap().clone();
    let ui = sh.ui.lock().unwrap().clone();
    if let (true, Some(st)) = (password, &sh.store) {
        if sh.answered_stored.swap(false, Ordering::SeqCst) {
            // asked again after we answered from the store: it was wrong
            st.delete(&acct);
            sh.stats.rejected.fetch_add(1, Ordering::SeqCst);
            if let Some(ui) = &ui {
                ui.log(&format!("{}: the remembered password was rejected; removed it", sh.host));
            }
        } else if let Some(s) = st.get(&acct) {
            sh.answered_stored.store(true, Ordering::SeqCst);
            sh.stats.stored.fetch_add(1, Ordering::SeqCst);
            return Some(s);
        }
    }
    let ui = ui?;
    // registered before the check: a give_up between the two is not missed
    let given_up = sh.give_up.notified();
    tokio::pin!(given_up);
    if sh.cancelled.load(Ordering::SeqCst) {
        return None;
    }
    sh.stats.prompts.fetch_add(1, Ordering::SeqCst);
    let p = UiPrompt { id: "askpass".into(), text: prompt.trim_end().to_owned(), secret: is_secret(prompt), remember: password && sh.store.is_some() };
    sh.asking.store(true, Ordering::SeqCst);
    let r = tokio::select! {
        r = ui.prompt_secret(&p) => r,
        _ = &mut given_up => None,
    };
    sh.asking.store(false, Ordering::SeqCst);
    let Some((text, remember)) = r else {
        sh.cancelled.store(true, Ordering::SeqCst);
        return None;
    };
    let s = Secret::new(text);
    if remember && password {
        *sh.pending.lock().unwrap() = Some(s.clone());
    } else if password {
        *sh.pending.lock().unwrap() = None;
    }
    Some(s)
}

/// `mmux askpass <prompt…>`: ask the process behind `$MMUX_ASKPASS_SOCK`,
/// print the answer for ssh. Exit 1 = cancelled / unavailable.
pub fn client_main(args: &[String]) -> i32 {
    let prompt = args.join(" ");
    let Some(sock) = std::env::var_os(ENV_SOCK) else {
        eprintln!("mmux askpass: {ENV_SOCK} is not set (ssh runs this for mmux connections)");
        return 1;
    };
    match ask(Path::new(&sock), &prompt) {
        Ok(Some(s)) => {
            let mut o = io::stdout().lock();
            let _ = writeln!(o, "{}", s.expose());
            let _ = o.flush();
            0
        }
        Ok(None) => 1,
        Err(e) => {
            eprintln!("mmux askpass: {e}");
            1
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(fd: i32) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    (unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0).then_some(uid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(fd: i32) -> Option<u32> {
    let mut c = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut c as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0).then_some(c.uid)
}

/// One request (the helper side).
pub fn ask(sock: &Path, prompt: &str) -> io::Result<Option<Secret>> {
    let mut s = std::os::unix::net::UnixStream::connect(sock)?;
    // the server must be us too
    if peer_uid(std::os::fd::AsRawFd::as_raw_fd(&s)) != Some(unsafe { libc::getuid() }) {
        return Err(io::Error::other("askpass socket is not owned by this user"));
    }
    let mut req = serde_json::to_vec(&Req { prompt: prompt.into() })?;
    req.push(b'\n');
    s.write_all(&req)?;
    let mut buf = String::new();
    s.read_to_string(&mut buf)?;
    let r: Resp = serde_json::from_str(buf.trim()).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(if r.ok { r.secret.map(Secret::new) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::{secret::{MemStore, SecretStore}, ui::ScriptedUi, PromptUi, StepState};
    use async_trait::async_trait;
    use std::collections::{BTreeMap, VecDeque};

    /// Answers prompts from a queue (None = cancel), records them.
    #[derive(Default)]
    struct Answers {
        q: Mutex<VecDeque<Option<(String, bool)>>>,
        seen: Mutex<Vec<UiPrompt>>,
    }
    #[async_trait]
    impl PromptUi for Answers {
        fn step(&self, _: &str, _: StepState) {}
        async fn prompt(&self, p: &UiPrompt) -> Option<String> { self.prompt_secret(p).await.map(|x| x.0) }
        async fn prompt_secret(&self, p: &UiPrompt) -> Option<(String, bool)> {
            self.seen.lock().unwrap().push(p.clone());
            self.q.lock().unwrap().pop_front().flatten()
        }
        async fn open_url(&self, _: &str) {}
        fn notify(&self, _: &str) {}
        async fn run_interactive(&self, _: &str, _: &BTreeMap<String, String>) -> io::Result<i32> { Ok(1) }
    }

    fn ask_blocking(sock: PathBuf, p: &str) -> Option<String> {
        let p = p.to_owned();
        std::thread::spawn(move || ask(&sock, &p).unwrap().map(|s| s.expose().to_owned())).join().unwrap()
    }

    #[test]
    fn prompt_kinds() {
        assert!(is_password("dev@pwbox's password: "));
        assert!(is_password("(calvin@omarchy) Password: "));
        assert!(!is_password("Enter passphrase for key '/x/id': "));
        assert!(is_secret("Verification code: "));
        assert!(!is_secret("Are you sure you want to continue connecting (yes/no/[fingerprint])? "));
    }

    /// Protocol: the user answers once with "remember"; stored only after
    /// auth_ok; the next connect is answered from the store with no prompt;
    /// a second request (stored one rejected) deletes it and asks again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn protocol_store_and_rejection() {
        let store = Arc::new(MemStore::default());
        let ap = Askpass::start("pwbox", "dev@pwbox", Some(store.clone())).unwrap();
        let ui = Arc::new(Answers::default());
        ap.set_ui(&(ui.clone() as Ui));
        let sock = ap.sock().to_owned();
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(sock.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

        // 1. typed + remember: not stored until auth_ok
        ui.q.lock().unwrap().push_back(Some(("s3cret".into(), true)));
        ap.begin_connect();
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap().as_deref(), Some("s3cret"));
        let seen = ui.seen.lock().unwrap().clone();
        assert_eq!((seen[0].text.as_str(), seen[0].secret, seen[0].remember), ("dev@pwbox's password:", true, true));
        assert!(store.get("dev@pwbox").is_none(), "not before auth succeeded");
        ap.auth_ok();
        assert_eq!(store.get("dev@pwbox").map(|s| s.expose().to_owned()).as_deref(), Some("s3cret"));

        // 2. next connect: from the store, no prompt
        ap.begin_connect();
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap().as_deref(), Some("s3cret"));
        assert_eq!(ui.seen.lock().unwrap().len(), 1);
        assert_eq!(ap.stats().stored.load(Ordering::SeqCst), 1);

        // 3. ssh asks again in the same connect: stored one was wrong → deleted, user asked
        store.set("dev@pwbox", &Secret::new("old")).unwrap();
        ap.begin_connect();
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap().as_deref(), Some("old"));
        ui.q.lock().unwrap().push_back(Some(("new".into(), false)));
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap().as_deref(), Some("new"));
        assert!(store.get("dev@pwbox").is_none(), "rejected password removed");
        assert_eq!(ap.stats().rejected.load(Ordering::SeqCst), 1);
        ap.auth_ok();
        assert!(store.get("dev@pwbox").is_none(), "not remembered when unchecked");

        // 4. cancel → helper gets nothing (ssh: auth fails, no storm)
        ui.q.lock().unwrap().push_back(None);
        ap.begin_connect();
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap(), None);
        let n = ui.seen.lock().unwrap().len();
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "dev@pwbox's password: ")).await.unwrap(), None, "ssh re-asks: no new prompt");
        assert_eq!(ui.seen.lock().unwrap().len(), n);
        ap.begin_connect();

        // 5. host key confirmation: plain text, no remember, never stored
        ui.q.lock().unwrap().push_back(Some(("yes".into(), true)));
        let s2 = sock.clone();
        assert_eq!(tokio::task::spawn_blocking(move || ask_blocking(s2, "Are you sure you want to continue connecting (yes/no/[fingerprint])? ")).await.unwrap().as_deref(), Some("yes"));
        let last = ui.seen.lock().unwrap().last().cloned().unwrap();
        assert!(!last.secret && !last.remember);
        drop(ap);
        assert!(!sock.exists(), "socket removed");
    }

    /// Never answers (a person who hasn't typed yet).
    struct Waits;
    #[async_trait]
    impl PromptUi for Waits {
        fn step(&self, _: &str, _: StepState) {}
        async fn prompt(&self, _: &UiPrompt) -> Option<String> { std::future::pending().await }
        async fn prompt_secret(&self, _: &UiPrompt) -> Option<(String, bool)> { std::future::pending().await }
        async fn open_url(&self, _: &str) {}
        fn notify(&self, _: &str) {}
        async fn run_interactive(&self, _: &str, _: &BTreeMap<String, String>) -> io::Result<i32> { Ok(1) }
    }

    /// First-run dry run: sign-in timed out while the sheet waited, and the open
    /// prompt kept the serial lock, so the probe's password request hung unseen.
    /// `asking` is visible while the prompt is open; `give_up` withdraws it and
    /// later requests in the connect get nothing at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn give_up_withdraws_an_open_prompt() {
        let ap = Askpass::start("omarchy", "calvin@omarchy", None).unwrap();
        ap.set_ui(&(Arc::new(Waits) as Ui));
        ap.begin_connect();
        assert!(!ap.asking());
        let s2 = ap.sock().to_owned();
        let master = tokio::task::spawn_blocking(move || ask_blocking(s2, "calvin@omarchy's password: "));
        for _ in 0..200 {
            if ap.asking() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ap.asking(), "the prompt is open");
        ap.give_up();
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(5), master).await.unwrap().unwrap(), None);
        assert!(!ap.asking());
        // the probe's ssh asks next: answered (with nothing) at once, no hidden wait
        let s2 = ap.sock().to_owned();
        let probe = tokio::task::spawn_blocking(move || ask_blocking(s2, "calvin@omarchy's password: "));
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(5), probe).await.unwrap().unwrap(), None);
        // the next connect asks again
        ap.begin_connect();
        assert!(!ap.sh.cancelled.load(Ordering::SeqCst));
    }

    /// The `mmux askpass` client prints the answer for ssh; exit 1 on cancel.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_main_exit_codes() {
        let ap = Askpass::start("h", "u@h", None).unwrap();
        let ui = Arc::new(ScriptedUi::default());
        ap.set_ui(&(ui.clone() as Ui));
        // ScriptedUi with nothing scripted cancels
        std::env::set_var(ENV_SOCK, ap.sock());
        let rc = tokio::task::spawn_blocking(|| client_main(&["Password:".into()])).await.unwrap();
        assert_eq!(rc, 1);
        std::env::remove_var(ENV_SOCK);
        assert_eq!(client_main(&["Password:".into()]), 1, "no socket");
        assert_eq!(format!("{:?}", Resp { ok: true, secret: Some("pw".into()) }), "Resp { ok: true, secret: ••• }");
    }
}
