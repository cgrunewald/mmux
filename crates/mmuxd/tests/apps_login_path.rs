//! GH #10: app services get the user's login-shell PATH (macOS), the capture
//! never hangs or trusts rc noise, and a program missing from that PATH shows
//! `exec: <prog> not found on PATH` instead of a crash loop.
//!
//! ```text
//!  fake $SHELL (sh script: rc noise, then runs the -c command with its PATH)
//!     └─ LoginPath::shell(fake) ─► Supervisor::set_login_path ─► exec ["fake-node", …]
//!  hanging shell ─► capture returns within timeout (+ kill), group gone
//! ```

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_fleet::{Restart, Service};
use mmux_proto::fleet::{InstanceState, InstanceStatus};
use mmuxd::apps::{
    loginpath::{self, LoginPath},
    supervisor::{InstanceSpec, Supervisor, SupervisorOpts},
};

const APP: &str = "demo";
/// Generous cap for conditions under load.
const CAP: Duration = Duration::from_secs(30);

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A login shell that prints rc noise (stdout and stderr, a fake `PATH=` line),
/// sets PATH to `path`, runs the `-c` command (its last argument), then more noise.
fn fake_shell(dir: &Path, path: &str) -> PathBuf {
    let sh = dir.join("fake-shell");
    script(&sh, &format!("echo 'Last login: today'\necho 'PATH=/evil/bin' \necho 'rc warning' >&2\nfor a; do cmd=$a; done\nPATH='{path}'\nexport PATH\neval \"$cmd\"\necho 'bye from rc'\n"));
    sh
}

fn spec(dir: &Path, role: &str, exec: Vec<String>) -> InstanceSpec {
    InstanceSpec {
        app: APP.into(),
        role: role.into(),
        version: "v1".into(),
        dir: dir.to_owned(),
        service: Service { exec, restart: Restart::Always, ..Default::default() },
        socket: dir.join(format!("{APP}.{role}.sock")),
        state_dir: dir.join("state/data"),
        ..Default::default()
    }
}

fn sup(dir: &Path) -> Arc<Supervisor> {
    let opts = SupervisorOpts { backoff_base_ms: 50, backoff_max_ms: 200, crash_limit: 3, ..SupervisorOpts::default() };
    Supervisor::with_opts(dir.join("mmuxd.sock"), Arc::new(|| "n1".to_owned()), opts)
}

async fn wait_for(sup: &Supervisor, role: &str, what: &str, f: impl Fn(&InstanceStatus) -> bool) -> InstanceStatus {
    let t0 = Instant::now();
    loop {
        let st = sup.status().into_iter().find(|s| s.role == role);
        if let Some(s) = st.as_ref().filter(|s| f(s)) {
            return s.clone();
        }
        assert!(t0.elapsed() < CAP, "{what}: last status {st:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_file(p: &Path) -> String {
    let t0 = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(p) {
            if s.ends_with('\n') {
                return s;
            }
        }
        assert!(t0.elapsed() < CAP, "{} never written", p.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A fake `node` only on the login shell's PATH: the service starts and sees
/// that PATH first; the rc noise (`/evil/bin`) is nowhere in it.
#[tokio::test]
async fn service_finds_a_program_on_the_login_shell_path() {
    let tmp = tempfile::Builder::new().prefix("mmlp").tempdir_in("/tmp").unwrap();
    let bin = tmp.path().join("mise/installs/node/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let out = tmp.path().join("node.out");
    // a name no real PATH has, so only the login PATH can find it
    script(&bin.join("mmux-fake-node-gh10"), &format!("echo \"$PATH\" > '{}.tmp'\nmv '{0}.tmp' '{0}'\nexec sleep 30\n", out.display()));
    assert!(loginpath::find_on_path("mmux-fake-node-gh10", &std::env::var("PATH").unwrap_or_default()).is_none(), "the daemon's PATH must not already have it");
    let login = format!("{}:/usr/bin:/bin", bin.display());
    let sup = sup(tmp.path());
    sup.set_login_path(Arc::new(LoginPath::shell(fake_shell(tmp.path(), &login), Duration::from_secs(10))));
    sup.ensure(spec(tmp.path(), "web", vec!["mmux-fake-node-gh10".into(), "x.mjs".into()])).await.unwrap();
    let st = wait_for(&sup, "web", "running", |s| s.state == InstanceState::Running && s.pid.is_some()).await;
    assert_eq!(st.reason, None);
    let path = wait_file(&out).await;
    let entries: Vec<&str> = path.trim_end().split(':').collect();
    let mmuxd_dir = std::env::current_exe().unwrap().parent().unwrap().to_string_lossy().into_owned();
    assert_eq!(entries[0], mmuxd_dir, "mmuxd's dir first: {path}");
    assert_eq!(entries[1], bin.to_string_lossy(), "then the login PATH: {path}");
    assert!(!path.contains("/evil"), "rc noise leaked into PATH: {path}");
    let unique: std::collections::BTreeSet<&str> = entries.iter().copied().collect();
    assert_eq!(unique.len(), entries.len(), "no repeated entries: {path}");
    sup.shutdown_all().await;
}

/// A login shell that never answers (and leaves a child holding its stdout):
/// the capture gives up within its timeout and kills the group; the service
/// still starts with the daemon's PATH.
#[tokio::test]
async fn hanging_shell_falls_back_within_the_timeout() {
    let tmp = tempfile::Builder::new().prefix("mmlp").tempdir_in("/tmp").unwrap();
    let pidf = tmp.path().join("bg.pid");
    let sh = tmp.path().join("hang-shell");
    script(&sh, &format!("sleep 600 &\necho $! > '{}'\necho 'loading nvm…'\nexec sleep 600\n", pidf.display()));
    let timeout = Duration::from_millis(500);
    let t0 = Instant::now();
    let r = loginpath::capture(&sh, timeout);
    let took = t0.elapsed();
    assert!(r.is_err(), "a hanging shell gives no PATH: {r:?}");
    assert!(took < Duration::from_secs(5), "capture took {took:?} (timeout {timeout:?})");
    let bg: i32 = wait_file(&pidf).await.trim().parse().unwrap();
    let t1 = Instant::now();
    while unsafe { libc::kill(bg, 0) } == 0 {
        assert!(t1.elapsed() < CAP, "the shell's background child {bg} survived the capture");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // the supervisor path: falls back to the daemon's PATH and runs
    let sup = sup(tmp.path());
    sup.set_login_path(Arc::new(LoginPath::shell(&sh, timeout)));
    let t0 = Instant::now();
    sup.ensure(spec(tmp.path(), "svc", vec!["sh".into(), "-c".into(), "exec sleep 30".into()])).await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(5), "ensure blocked {:?} on the hanging shell", t0.elapsed());
    wait_for(&sup, "svc", "running on the daemon's PATH", |s| s.state == InstanceState::Running).await;
    sup.shutdown_all().await;
}

/// Junk around the PATH (and a shell that fails or prints nothing usable):
/// only the marked PATH is used, absolute entries only; else no login PATH.
#[test]
fn junk_and_rc_noise_are_ignored() {
    let tmp = tempfile::Builder::new().prefix("mmlp").tempdir_in("/tmp").unwrap();
    let sh = fake_shell(tmp.path(), "/opt/mise/bin:relative/bin::/usr/bin");
    assert_eq!(loginpath::capture(&sh, Duration::from_secs(10)).as_deref(), Ok("/opt/mise/bin:/usr/bin"));
    let lp = LoginPath::shell(&sh, Duration::from_secs(10));
    assert_eq!(lp.child_path(Some("/mmux"), "/usr/bin:/bin"), "/mmux:/opt/mise/bin:/usr/bin:/bin");

    let junk = tmp.path().join("junk-shell");
    script(&junk, "echo 'PATH=/evil/bin'\necho '/evil/bin:/usr/bin'\nexit 0\n");
    assert!(loginpath::capture(&junk, Duration::from_secs(10)).is_err());
    let lp = LoginPath::shell(&junk, Duration::from_secs(10));
    assert_eq!(lp.child_path(Some("/mmux"), "/usr/bin:/bin"), "/mmux:/usr/bin:/bin", "no usable login PATH: today's PATH");

    let fails = tmp.path().join("fail-shell");
    script(&fails, "echo 'zsh: command not found: nvm'\nexit 1\n");
    assert!(loginpath::capture(&fails, Duration::from_secs(10)).is_err());
    assert!(loginpath::capture(&tmp.path().join("no-such-shell"), Duration::from_secs(10)).is_err());
}

/// A program on no PATH: `failed` with `exec: <prog> not found on PATH`, no
/// restarts (not a crash loop).
#[tokio::test]
async fn missing_program_says_not_found() {
    let tmp = tempfile::Builder::new().prefix("mmlp").tempdir_in("/tmp").unwrap();
    let sup = sup(tmp.path());
    sup.set_login_path(Arc::new(LoginPath::fixed("/usr/bin:/bin")));
    sup.ensure(spec(tmp.path(), "web", vec!["mmux-no-such-node-gh10".into(), "x.mjs".into()])).await.unwrap();
    let st = wait_for(&sup, "web", "failed", |s| s.state == InstanceState::Failed).await;
    assert_eq!(st.reason.as_deref(), Some("exec: mmux-no-such-node-gh10 not found on PATH"));
    // stays failed: no backoff, no crash loop
    tokio::time::sleep(Duration::from_millis(500)).await;
    let st = sup.status().into_iter().find(|s| s.role == "web").unwrap();
    assert_eq!((st.state, st.restarts, st.reason.as_deref()), (InstanceState::Failed, 0, Some("exec: mmux-no-such-node-gh10 not found on PATH")));
    assert_eq!(sup.runs(APP, "web").len(), 1);
    let logs = sup.logs(APP, "web", 0, 0).unwrap();
    assert!(logs.lines.iter().any(|l| l.text == "exec: mmux-no-such-node-gh10 not found on PATH"), "{:?}", logs.lines);
    sup.shutdown_all().await;
}

/// Linux keeps today's behavior: no login shell is run by default.
#[cfg(not(target_os = "macos"))]
#[test]
fn not_macos_has_no_login_path_by_default() {
    if std::env::var_os(loginpath::OVERRIDE_ENV).is_none() {
        assert_eq!(LoginPath::from_env().login(), None);
    }
}
