//! R-SSHPASS + R-FISH docker e2e (matrix cases j, k). Needs scripts/e2e-up.sh;
//! run through e2e/matrix/run.sh (holds /tmp/mmux-e2e.lock).
//!
//!   fishbox  dev's login shell is fish (key auth): bootstrap → connect →
//!            `mmux open` → repo/worktree → git diff, every remote command
//!            through fish.
//!   pwbox    fish + password auth only (no keys; like omarchy). The test is
//!            the user: it answers the askpass prompt.
//!            1. fresh: one prompt covers probe, upload, install, start and
//!               the stream (ControlMaster); "remember" → stored
//!            2. new connector, master gone: answered from the store, no prompt
//!            3. a wrong stored password: deleted, the user is asked again
//!            4. cancel: needs-auth (Fatal), one prompt, no retry storm

use std::{
    collections::{BTreeMap, VecDeque},
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn, PaneOutput},
    connector::{
        secret::{FileStore, Secret, SecretStore},
        ssh::SshConnector,
        Class, Connector, PromptUi, StepState, Ui, UiPrompt,
    },
};
use mmux_proto::{
    methods::{m, GitDiffParams, PaneSpawnParams, RepoAddParams, SessionCreateParams, WorktreeCreateParams},
    model::{DiffScope, PaneKind, Size},
};

const T: Duration = Duration::from_secs(60);
const PW: &str = "mmux-e2e-pw";

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }
fn ssh_cfg() -> PathBuf { root().join("e2e/.state/ssh_config") }
fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap() }
fn tag() -> String { format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() & 0xffffff) }

fn docker_sh(host: &str, script: &str) -> String {
    let out = Command::new("docker").args(["exec", "-u", "dev", &format!("mmux-e2e-{host}"), "sh", "-c", script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wipe_daemon(host: &str) {
    docker_sh(host, "pkill -u dev -x mmuxd; pkill -u dev -f '^[^ ]*mmux daemon'; rm -rf ~/.local/bin/mmux ~/.local/bin/mmuxd ~/.local/bin/.mmuxd.link ~/.local/state/mmux; true");
}

fn opts() -> ConnectOpts { ConnectOpts { client_name: "mmux-e2e".into(), backoff: Backoff::new(Duration::from_millis(250), Duration::from_secs(2)), ..Default::default() } }

fn ssh(host: &str) -> SshConnector { SshConnector::new(host, vec!["-F".into(), ssh_cfg().display().to_string()]) }

/// The user: answers prompts from a queue (None = Cancel) and records them.
/// Also records everything else the connect showed, to check the password
/// never appears there.
#[derive(Default)]
struct User {
    answers: Mutex<VecDeque<Option<(String, bool)>>>,
    prompts: Mutex<Vec<UiPrompt>>,
    shown: Mutex<Vec<String>>,
}
impl User {
    fn with(a: &[Option<(&str, bool)>]) -> Arc<User> {
        let u = User::default();
        u.answers.lock().unwrap().extend(a.iter().map(|x| x.map(|(s, r)| (s.to_owned(), r))));
        Arc::new(u)
    }
    fn n(&self) -> usize { self.prompts.lock().unwrap().len() }
}
#[async_trait]
impl PromptUi for User {
    fn step(&self, step: &str, state: StepState) { self.shown.lock().unwrap().push(format!("step {step} {state:?}")); }
    async fn prompt(&self, p: &UiPrompt) -> Option<String> { self.prompt_secret(p).await.map(|x| x.0) }
    async fn prompt_secret(&self, p: &UiPrompt) -> Option<(String, bool)> {
        self.prompts.lock().unwrap().push(p.clone());
        self.answers.lock().unwrap().pop_front().flatten()
    }
    async fn open_url(&self, _: &str) {}
    fn notify(&self, t: &str) { self.shown.lock().unwrap().push(format!("notify {t}")); }
    fn log(&self, t: &str) { self.shown.lock().unwrap().push(format!("log {t}")); }
    async fn run_interactive(&self, _: &str, _: &BTreeMap<String, String>) -> io::Result<i32> { Ok(1) }
}

fn store_env(dir: &Path) -> FileStore {
    // ssh's SSH_ASKPASS helper runs this build's `mmux askpass`
    std::env::set_var("MMUX_BIN", env!("CARGO_BIN_EXE_mmux"));
    let p = dir.join("secrets.json");
    std::env::set_var("MMUX_TEST_SECRET_STORE", &p);
    FileStore(p)
}

/// Any ControlMaster left from an earlier run/test.
fn drop_master(host: &str) {
    let c = ssh(host);
    rt().block_on(async {
        let _ = c.prepare(&(Arc::new(User::default()) as Ui), mmux_core::connector::Need::Cached).await;
        c.close_master().await;
    });
}

async fn session_cmd(hc: &HostConn, name: &str, script: &str) -> String {
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: name.into(), worktree: None, cwd: None }).await.unwrap();
    let (_p, mut ap) = hc
        .spawn(&PaneSpawnParams { session: s.id, kind: PaneKind::Command, argv: Some(vec!["sh".into(), "-c".into(), script.into()]), cwd: None, env: None, size: Size { cols: 120, rows: 20 }, private: false })
        .await
        .unwrap();
    let mut out = String::new();
    let t0 = Instant::now();
    while !out.contains("__done") && t0.elapsed() < T {
        if let Ok(Some(PaneOutput::Data { bytes, .. })) = tokio::time::timeout(Duration::from_secs(1), ap.recv()).await {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    out
}

/// R-FISH: dev's login shell is fish; bootstrap, stream, exec, `mmux open`,
/// worktree and diff all work.
#[test]
#[ignore = "docker e2e"]
fn fish_login_shell_bootstrap_connect_open_worktree_diff() {
    let h = "fishbox";
    assert_eq!(docker_sh(h, "getent passwd dev | cut -d: -f7").trim(), "/usr/bin/fish");
    wipe_daemon(h);
    drop_master(h);
    let dir = tempfile::tempdir().unwrap();
    store_env(dir.path());
    let user = User::with(&[]);
    let c: Arc<dyn Connector> = Arc::new(ssh(h));
    rt().block_on(async {
        let hc = HostConn::connect(h, c.clone(), user.clone() as Ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", user.shown.lock().unwrap()));
        let shown = user.shown.lock().unwrap().clone();
        println!("bootstrap through fish:\n  {}", shown.iter().filter(|s| s.starts_with("step")).cloned().collect::<Vec<_>>().join("\n  "));
        assert!(shown.iter().any(|s| s.contains("Installing mmuxd") && s.ends_with("Ok")), "{shown:#?}");
        assert_eq!(user.n(), 0, "key auth: no prompt");
        // exec through fish: POSIX-only syntax survives
        let o = c.exec(&["sh", "-c", "x=1; [ \"$x\" = 1 ] && echo \"posix ${x}ok\" $((1+2))"], None).await.unwrap();
        assert_eq!(o.stdout_str().trim(), "posix 1ok 3");
        let o = c.exec(&["printf", "%s|", "it's", "a b", "$HOME", "back\\slash"], None).await.unwrap();
        assert_eq!(o.stdout_str(), "it's|a b|$HOME|back\\slash|", "quoting through fish");
        println!("exec through fish: ok (quotes, $, backslash)");
        // mmux open inside a pane
        let mut ev = hc.events();
        hc.subscribe(&["pane.*".into()]).await.unwrap();
        let tg = tag();
        docker_sh(h, &format!("mkdir -p /tmp/f-{tg} && echo '<h1>fish</h1>' > /tmp/f-{tg}/r.html"));
        let out = session_cmd(&hc, &format!("fish-{tg}"), &format!("cd /tmp/f-{tg} && mmux open r.html; echo rc=$?; echo __done")).await;
        assert!(out.contains("rc=0"), "{out}");
        let t0 = Instant::now();
        let open = loop {
            match tokio::time::timeout(Duration::from_secs(5), ev.recv()).await {
                Ok(Ok(e)) if e.topic == "pane.open" => break e,
                _ if t0.elapsed() > T => panic!("no pane.open"),
                _ => {}
            }
        };
        println!("mmux open: {} {}", open.topic, open.data);
        // repo → worktree → diff
        let repo = hc.call::<m::RepoAdd>(&RepoAddParams { path: "/home/dev/src/mmux-fixture".into() }).await.unwrap();
        let wt = hc
            .call::<m::WorktreeCreate>(&WorktreeCreateParams { repo: repo.id, branch: format!("fish-{tg}"), base: None, path: None, create_session: false })
            .await
            .unwrap()
            .worktree;
        println!("worktree: {} ({:?})", wt.path, wt.branch);
        docker_sh(h, &format!("echo 'from fish {tg}' >> {}/notes.txt", wt.path));
        let d = hc.call::<m::GitDiff>(&GitDiffParams { worktree: wt.id, scope: DiffScope::Unstaged, base: None, paths: None, context: None, cursor: None }).await.unwrap();
        let files: Vec<_> = d.files.iter().map(|f| f.path.clone()).collect();
        println!("git diff: {files:?}");
        assert_eq!(files, vec!["notes.txt".to_string()]);
        docker_sh(h, &format!("cd ~/src/mmux-fixture && git worktree remove --force {} && git branch -D fish-{tg}", wt.path));
        hc.close();
    });
    drop_master(h);
}

/// R-SSHPASS on pwbox (fish + password only).
#[test]
#[ignore = "docker e2e"]
fn pw_askpass_one_prompt_remember_wrong_stored_and_cancel() {
    let h = "pwbox";
    assert_eq!(docker_sh(h, "ls ~/.ssh/authorized_keys 2>/dev/null | wc -l").trim(), "0", "no keys on pwbox");
    let deny = Command::new("ssh").args(["-F", &ssh_cfg().display().to_string(), "-o", "BatchMode=yes", h, "true"]).output().unwrap();
    println!("plain ssh (BatchMode): {}", String::from_utf8_lossy(&deny.stderr).trim());
    assert!(!deny.status.success());
    wipe_daemon(h);
    drop_master(h);
    let dir = tempfile::tempdir().unwrap();
    let store = store_env(dir.path());
    let acct = "dev@pwbox";

    // 1. fresh: one prompt for the whole bootstrap + stream, remembered
    let user = User::with(&[Some((PW, true))]);
    let c = Arc::new(ssh(h));
    rt().block_on(async {
        let hc = HostConn::connect(h, c.clone() as Arc<dyn Connector>, user.clone() as Ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", user.shown.lock().unwrap()));
        let o = c.exec(&["sh", "-c", "echo $0 via $(basename $SHELL)"], None).await.unwrap();
        println!("1. connected; exec: {}", o.stdout_str().trim());
        hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("pw-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        hc.close();
    });
    let p = user.prompts.lock().unwrap().clone();
    let shown = user.shown.lock().unwrap().clone();
    println!("   prompts: {:?}", p.iter().map(|p| (&p.text, p.secret, p.remember)).collect::<Vec<_>>());
    println!("   steps: {}", shown.iter().filter(|s| s.starts_with("step")).cloned().collect::<Vec<_>>().join(" | "));
    assert_eq!(p.len(), 1, "one password prompt for probe, upload, install, start, stream and exec");
    assert!(p[0].text.contains("password") && p[0].secret && p[0].remember, "{:?}", p[0]);
    assert!(shown.iter().any(|s| s.contains("Installing mmuxd") && s.ends_with("Ok")), "bootstrapped");
    assert_eq!(store.get(acct).map(|s| s.expose().to_owned()).as_deref(), Some(PW), "remembered");
    assert!(shown.iter().all(|s| !s.contains(PW)), "password never shown/logged: {shown:#?}");
    assert_eq!(c.askpass_stats(), Some((1, 0, 0)));

    // 2. master gone, new connector (app restart): answered from the store
    rt().block_on(c.close_master());
    let user = User::with(&[]);
    let c = Arc::new(ssh(h));
    rt().block_on(async {
        let hc = HostConn::connect(h, c.clone() as Arc<dyn Connector>, user.clone() as Ui, opts()).await.unwrap_or_else(|f| panic!("{f}"));
        hc.close();
    });
    println!("2. reconnect with the stored password: prompts {}, stats {:?}", user.n(), c.askpass_stats());
    assert_eq!(user.n(), 0, "no prompt");
    assert_eq!(c.askpass_stats(), Some((0, 1, 0)));
    rt().block_on(c.close_master());

    // 3. wrong stored password: removed, user asked, the right one remembered
    store.set(acct, &Secret::new("wrong-pw")).unwrap();
    let user = User::with(&[Some((PW, true))]);
    let c = Arc::new(ssh(h));
    rt().block_on(async {
        let hc = HostConn::connect(h, c.clone() as Arc<dyn Connector>, user.clone() as Ui, opts()).await.unwrap_or_else(|f| panic!("{f}"));
        hc.close();
    });
    println!("3. wrong stored password: prompts {}, stats {:?} (prompts, stored, rejected)", user.n(), c.askpass_stats());
    assert_eq!(user.n(), 1);
    assert_eq!(c.askpass_stats(), Some((1, 1, 1)));
    assert_eq!(store.get(acct).map(|s| s.expose().to_owned()).as_deref(), Some(PW), "replaced by the right one");
    let logs = user.shown.lock().unwrap().clone();
    assert!(logs.iter().any(|l| l.contains("remembered password was rejected")), "{logs:#?}");
    rt().block_on(c.close_master());

    // 4. cancel: needs-auth, no storm
    store.delete(acct);
    let user = User::with(&[None]);
    let c = Arc::new(ssh(h));
    let t0 = Instant::now();
    let r = rt().block_on(HostConn::connect(h, c.clone() as Arc<dyn Connector>, user.clone() as Ui, opts()));
    let f = r.err().expect("cancelled connect fails");
    let class = c.classify(&f);
    println!("4. cancel: {f} → {class:?}, prompts {}, {:.1}s", user.n(), t0.elapsed().as_secs_f64());
    assert_eq!(class, Class::Fatal, "needs auth, not retried");
    assert_eq!(user.n(), 1, "asked once, no retry storm");
    assert!(store.get(acct).is_none());
    std::env::remove_var("MMUX_TEST_SECRET_STORE");
}
