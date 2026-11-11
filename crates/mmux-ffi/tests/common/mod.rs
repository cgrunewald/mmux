#![allow(dead_code)]
//! Test harness: a fake Swift observer that records callbacks and answers ctl UI
//! requests (writes a tiny PNG for shots, approves approvals) like the app would.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use mmux_ffi::{Core, CoreMode, Observer, PaneFrame};
use serde_json::Value;

#[derive(Default)]
pub struct Rec {
    pub states: Vec<Value>,
    pub frames: Vec<PaneFrame>,
    pub ctl: Vec<(u64, Value)>,
    pub toasts: Vec<Value>,
    pub urls: Vec<String>,
    /// `on_app_panel_reply` (bridge replies and panel events, §12.2).
    pub panel_replies: Vec<Value>,
}

pub struct FakeObs {
    pub rec: Mutex<Rec>,
    pub core: OnceLock<Weak<Core>>,
    /// Answer UI requests with ok=false.
    pub refuse: Mutex<bool>,
}

impl FakeObs {
    pub fn new() -> Arc<FakeObs> {
        Arc::new(FakeObs {
            rec: Mutex::default(),
            core: OnceLock::new(),
            refuse: Mutex::new(false),
        })
    }
}

/// 1x1 PNG.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

impl Observer for FakeObs {
    fn on_state(&self, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .states
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_pane_frame(&self, _p: &str, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .frames
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_ctl_request(&self, id: u64, j: &str) {
        let v: Value = serde_json::from_str(j).unwrap();
        self.rec.lock().unwrap().ctl.push((id, v.clone()));
        let refuse = *self.refuse.lock().unwrap();
        let reply = if refuse {
            serde_json::json!({"ok": false, "error": "refused by test"})
        } else if v["kind"] == "shot" {
            let out = v["out"].as_str().unwrap();
            std::fs::write(out, PNG).unwrap();
            serde_json::json!({"ok": true, "path": out, "w": 1, "h": 1})
        } else {
            serde_json::json!({"ok": true})
        };
        // answer from the callback thread (re-entrancy)
        if let Some(c) = self.core.get().and_then(|w| w.upgrade()) {
            assert!(c.ctl_reply(id, &reply.to_string()));
        }
    }
    fn on_toast(&self, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .toasts
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_open_url(&self, u: &str) {
        self.rec.lock().unwrap().urls.push(u.into());
    }
    fn on_app_panel_reply(&self, j: &str) {
        self.rec.lock().unwrap().panel_replies.push(serde_json::from_str(j).unwrap());
    }
}

pub fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/three-hosts.json")
}

pub struct H {
    pub core: Arc<Core>,
    pub obs: Arc<FakeObs>,
    pub dir: tempfile::TempDir,
}

impl H {
    pub fn sock(&self) -> PathBuf {
        PathBuf::from(self.core.ctl_socket_path().expect("ctl socket"))
    }
}

pub fn start(mode: CoreMode, dir: tempfile::TempDir) -> H {
    let obs = FakeObs::new();
    let core = Arc::new(
        Core::new(
            dir.path().join("cfg"),
            dir.path().join("data"),
            mode,
            obs.clone(),
        )
        .expect("core"),
    );
    let _ = obs.core.set(Arc::downgrade(&core));
    H { core, obs, dir }
}

/// Short socket path (macOS sun_path limit is 104 bytes).
pub fn sock_path(dir: &tempfile::TempDir) -> String {
    let p = dir.path().join("c.sock");
    if p.as_os_str().len() < 100 {
        return p.display().to_string();
    }
    format!(
        "/tmp/mmux-test-{}-{}.sock",
        std::process::id(),
        rand_suffix()
    )
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        % 1_000_000_007
}

pub fn fixture() -> H {
    let dir = tempfile::tempdir().unwrap();
    let s = sock_path(&dir);
    start(
        CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), true),
        dir,
    )
}

pub fn until(what: &str, t: Duration, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + t;
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

pub fn view(h: &H) -> Value {
    serde_json::from_str(&h.core.view_json()).unwrap()
}

// ================================================================ f48: live tests (real daemons)
//
// ```text
//  bin("mmuxd" | "mmux") ─▶ ONE `cargo build -p mmuxd -p mmux-cli --target-dir <target>/ffi-bins` per
//                           nextest run (flock + a stamp named by $NEXTEST_RUN_ID), not one per test
//                           process: under nextest every test is a process, and 20+ concurrent no-op
//                           builds queued on one cargo lock (and relinked target/debug/mmuxd, which other
//                           crates' tests exec) cost 40+ s per test in a full run.
//  spawn_daemon(cmd)    ─▶ child + reap::Watchdog (dies with the test process) + 60 s socket wait
//  Live::drop           ─▶ SIGCONT + SIGKILL each daemon, stop watchdogs, assert nothing names the root
// ```

#[allow(clippy::duplicate_mod)] // relay.rs also loads support/reap.rs as its own `mod reap`
#[path = "../support/reap.rs"]
pub mod reap;

static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
static ORIG_HOME: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

/// Tests that set process env (HOME, MMUX_*) take this first. Also records the HOME the
/// process started with (the nested `cargo build` needs the real toolchain config).
pub fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    ORIG_HOME.get_or_init(|| std::env::var_os("HOME"));
    g
}

/// Where the live tests' `mmuxd` / `mmux` are built: their own target dir, so a `-p` build never
/// relinks the `target/debug` binaries other crates' tests exec, nor waits on the workspace's lock.
fn bins_dir() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target")).join("ffi-bins")
}

/// `$MMUXD_BIN` / `$MMUX_BIN`, else `name` (`mmuxd` or `mmux`) from [`bins_dir`], built at most once
/// per nextest run (once per process under `cargo test`).
pub fn bin(name: &str) -> PathBuf {
    exit_with_this_process(); // f43
    let var = match name {
        "mmuxd" => "MMUXD_BIN",
        "mmux" => "MMUX_BIN",
        _ => panic!("bin {name}"),
    };
    if let Some(b) = std::env::var_os(var) {
        return PathBuf::from(b);
    }
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    let dir = BUILT.get_or_init(build_bins);
    let b = dir.join(name).canonicalize().unwrap();
    // a fresh build's first exec waits on macOS's scan (seconds under load): paid here, not in a timed wait
    mmux_testkit::warm(&b);
    b
}

fn build_bins() -> PathBuf {
    let target = bins_dir();
    std::fs::create_dir_all(&target).unwrap();
    let out = target.join("debug");
    let run = std::env::var("NEXTEST_RUN_ID").ok();
    let stamp = run.as_ref().map(|r| target.join(format!(".built-{r}")));
    // one builder per run: the rest wait on the lock, then see the stamp
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join(".lock")).unwrap();
    // SAFETY: a valid open fd; the lock is released when `lock` drops (end of this fn).
    assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0, "flock");
    if stamp.as_ref().is_some_and(|s| s.exists()) {
        return out;
    }
    let t = Instant::now();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if fresh(&root, &out) {
        eprintln!("f48: mmuxd + mmux in {} are newer than every source they were built from: no cargo", out.display());
    } else {
        cargo_build(&root, &target);
        eprintln!("f48: built mmuxd + mmux into {} in {:.1}s", out.display(), t.elapsed().as_secs_f64());
    }
    if let Some(s) = stamp {
        // stamps of earlier runs go (one small file per run otherwise)
        for e in std::fs::read_dir(&target).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".built-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        std::fs::write(s, "").unwrap();
    }
    out
}

/// Both binaries exist and are newer than every file their dep-info (`<bin>.d`, cargo's own list of
/// the workspace sources each was built from) names, and than every manifest and the lockfile.
/// A no-op `cargo build` of the two costs 7–15 s on a loaded machine; this costs a few ms.
/// `MMUX_TEST_REBUILD=1` always asks cargo.
fn fresh(root: &Path, out: &Path) -> bool {
    if std::env::var_os("MMUX_TEST_REBUILD").is_some() {
        return false;
    }
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut manifests = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
    for e in std::fs::read_dir(root.join("crates")).into_iter().flatten().flatten() {
        manifests.push(e.path().join("Cargo.toml"));
    }
    ["mmuxd", "mmux"].iter().all(|b| {
        let (Some(built), Ok(d)) = (mtime(&out.join(b)), std::fs::read_to_string(out.join(format!("{b}.d")))) else { return false };
        let Some((_, deps)) = d.lines().next().and_then(|l| l.split_once(": ")) else { return false };
        let deps = deps.replace("\\ ", "\0");
        let srcs: Vec<PathBuf> = deps.split(' ').filter(|x| !x.is_empty()).map(|x| PathBuf::from(x.replace('\0', " "))).collect();
        // a dep-info path that doesn't exist (an optional build-script input such as
        // target/dist/SHA256SUMS) can't be newer
        !srcs.is_empty() && srcs.iter().chain(manifests.iter()).all(|p| !p.exists() || mtime(p).is_some_and(|m| m <= built))
    })
}

fn cargo_build(root: &Path, target: &Path) {
    let mut c = std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    if let Some(h) = ORIG_HOME.get_or_init(|| std::env::var_os("HOME")) {
        c.env("HOME", h);
    }
    let st = c
        .args(["build", "-q", "-p", "mmuxd", "--bin", "mmuxd", "-p", "mmux-cli", "--bin", "mmux", "--target-dir"])
        .arg(target)
        .current_dir(root)
        .status()
        .expect("cargo build mmuxd + mmux");
    assert!(st.success(), "cargo build -p mmuxd -p mmux-cli failed");
}

/// f43: every `mmuxd serve` this test process starts, directly or through `mmux` / a bridge
/// autostart / `--daemonize` (they inherit the environment), shuts down once this process is gone
/// (`TEST_EXIT_WITH_PID`, mmuxd cli.rs): the watchdog misses a SIGKILLed test's autostarted daemons.
/// The name has no `MMUX` prefix, so the helpers that scrub `MMUX*` keep it.
pub fn exit_with_this_process() {
    static SET: OnceLock<()> = OnceLock::new();
    SET.get_or_init(|| std::env::set_var("TEST_EXIT_WITH_PID", std::process::id().to_string()));
}

/// Spawn a daemon (`cmd` fully set up: env, args, stdio), watch it (killed with the test process,
/// whatever kills it), and wait ≤ 60 s for `sock` (panics with ps state + `log` on failure).
pub fn spawn_daemon(mut cmd: std::process::Command, home: &Path, sock: &Path, log: &Path) -> (std::process::Child, reap::Watchdog) {
    let mut child = cmd.env("TEST_EXIT_WITH_PID", std::process::id().to_string()).spawn().unwrap(); // f43
    let watch = reap::Watchdog::start(child.id(), home);
    reap::wait_socket(sock, &mut child, &home.display().to_string(), log);
    (child, watch)
}

/// Stop a daemon for good: SIGCONT (a test may have stopped it), SIGKILL, reap, stop its watchdog.
pub fn kill_daemon(child: &mut std::process::Child, watch: &mut reap::Watchdog) {
    if let Ok(Some(_)) = child.try_wait() {
        // already reaped (killed before): its pid may be someone else's now
        watch.stop();
        return;
    }
    let _ = std::process::Command::new("kill").args(["-CONT", &child.id().to_string()]).status();
    let _ = child.kill();
    let _ = child.wait();
    watch.stop();
}

/// Elapsed-time laps on stderr (`f48 <test>: <what> at 1.2s`): where a live test's time goes.
pub struct Laps(Instant, &'static str);

impl Laps {
    pub fn new(test: &'static str) -> Laps { Laps(Instant::now(), test) }
    pub fn lap(&self, what: &str) { eprintln!("f48 {}: {what} at {:.2}s", self.1, self.0.elapsed().as_secs_f64()) }
}
