//! Test-only helpers that keep the suites steady on a loaded machine (a dev-dependency, never linked into
//! a shipped binary). The rules they encode (CLAUDE.md "Tests under load"):
//!
//! 1. Wait for a condition, not for a fixed time: [`wait_until`] / [`wait_until_async`] poll until the
//!    condition holds, with an overall cap ([`CAP`]) that only matters when the code under test is broken.
//! 2. A performance-ish budget ("ends within N ms") is measured in CPU time where it can be
//!    ([`process_cpu_time`]), and every wall-clock budget goes through [`scaled`]: one knob,
//!    `MMUX_TEST_TIME_SCALE` (default 1), for slow or shared CI machines.
//! 3. The first exec of a new binary can be slow on macOS (the code-signing / malware scan of a file it has
//!    not seen: 0.2 s idle, 10-20 s while builds link). Helper binaries are run once, without a deadline, before
//!    a test times anything that starts them ([`warm`]), and staged by symlink rather than by copy
//!    ([`link_exec`]) so the scan is not paid again per test.
//! 4. A test never builds a binary inside its own timeout when the workspace build already has it: a binary of
//!    another package comes from [`workspace_bin`] (fresh per [`cargo_bin_fresh`]); cargo only when it is stale.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Overall cap for condition waits: long enough that a loaded machine never reaches it, short enough that a
/// real failure still ends the test (nextest's slow-timeout is the backstop behind it).
pub const CAP: Duration = Duration::from_secs(60);

/// `MMUX_TEST_TIME_SCALE` (a positive number, default 1): the factor for every wall-clock budget in the tests.
pub fn time_scale() -> f64 {
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("MMUX_TEST_TIME_SCALE").ok().and_then(|s| s.trim().parse::<f64>().ok()).filter(|x| x.is_finite() && *x > 0.0).unwrap_or(1.0)
    })
}

/// `d` times [`time_scale`].
pub fn scaled(d: Duration) -> Duration { d.mul_f64(time_scale()) }

/// Poll `f` every 20 ms until it is true or `cap` passes; the result is whether it became true.
pub fn wait_until(cap: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + cap;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// [`wait_until`] for async tests (sleeps on the tokio timer, so the runtime keeps running).
pub async fn wait_until_async(cap: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + cap;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// CPU time (user + system) this process has used so far. Under nextest every test is its own process, so a
/// difference of two readings is what the test's own threads burned, whatever else the machine is doing.
pub fn process_cpu_time() -> Duration {
    // SAFETY: getrusage writes into the zeroed struct we pass and nothing else.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    assert_eq!(rc, 0, "getrusage: {}", std::io::Error::last_os_error());
    let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, (t.tv_usec as u32) * 1000);
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

/// Times work for a performance-ish budget ("stopped within N ms"): [`Stopwatch::elapsed`] is the smaller of
/// wall clock and this process's CPU time since [`Stopwatch::start`]. A loaded machine stretches wall clock but
/// not the work done; under `cargo test`'s shared process other tests' CPU inflates the CPU reading but not the
/// wall clock. Work that really overruns exceeds both.
#[derive(Clone, Copy, Debug)]
pub struct Stopwatch {
    wall: Instant,
    cpu: Duration,
}

impl Stopwatch {
    pub fn start() -> Stopwatch { Stopwatch { wall: Instant::now(), cpu: process_cpu_time() } }
    pub fn elapsed(&self) -> Duration { self.wall.elapsed().min(process_cpu_time().saturating_sub(self.cpu)) }
}

/// A 127.0.0.1 port free for both TCP and UDP right now, for a config that names a port (a relay bridge, a
/// `[quic] listen`, a server started as a separate program). Prefer binding `:0` and passing the bound socket
/// on; use this only where the code under test binds from config.
///
/// Below every OS's ephemeral range (Linux 32768+, macOS 49152+): a port from `bind(:0)` is itself ephemeral,
/// so between its release and the real bind any parallel `connect` could take it as a source port. Concurrent
/// test processes start at different offsets (by pid) and each walks forward, so two tests rarely try the
/// same port, and a taken one is skipped.
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = (std::process::id() % 6_000) as u16 * 2;
    for _ in 0..12_000 {
        let port = 20_000 + (start + NEXT.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() && std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in 20000..32000");
}

/// Run `bin` once to completion (a junk argument, stdio closed) so the OS's first-exec scan of that file is
/// paid here, with no deadline that matters, and not inside a timed handshake. Once per path per process;
/// the outcome is ignored (the test that runs the binary reports errors).
///
/// It must run, not just start: macOS holds a new binary's process before `main` while it is assessed, after
/// `spawn` has returned (measured: spawn + kill returns in 30 ms and the next exec still waits 13 s). Every
/// helper this is used on exits at once on an unknown argument with stdin at EOF; [`CAP`] bounds one that
/// does not.
pub fn warm(bin: impl AsRef<Path>) {
    static DONE: OnceLock<Mutex<Vec<std::path::PathBuf>>> = OnceLock::new();
    let bin = bin.as_ref();
    let path = bin.canonicalize().unwrap_or_else(|_| bin.to_path_buf());
    {
        let mut done = DONE.get_or_init(Default::default).lock().unwrap();
        if done.contains(&path) {
            return;
        }
        done.push(path.clone());
    }
    let Ok(mut c) = Command::new(&path).arg("--mmux-test-warm").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return };
    let end = Instant::now() + CAP;
    while Instant::now() < end {
        if !matches!(c.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = c.kill();
    let _ = c.wait();
}

/// The workspace root (this crate is `<root>/crates/mmux-testkit`).
pub fn workspace_root() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    r.canonicalize().unwrap_or(r)
}

/// `<target>/<profile>` of the running test binary (`<target>/<profile>/deps/<test>-<hash>`): where cargo also
/// put the workspace's binaries (`mmuxd`, `mmux`, `fake-claude`, …) for this build.
pub fn profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    exe.parent().and_then(Path::parent).expect("<target>/<profile>/deps/<test>").to_path_buf()
}

/// `<profile>/<name>` when [`cargo_bin_fresh`]: the binary the workspace build of this run (`cargo nextest run
/// --workspace`, `cargo test --workspace`, `cargo build`) already linked. A test that needs a binary of another
/// package uses it instead of running cargo itself: a `cargo build -p <pkg>` unifies features differently from
/// the workspace build, so it rebuilds ~100 dependencies (minutes on a 3-core CI runner, inside one test's
/// timeout). `None`: not built or older than its sources (e.g. `nextest run -p <other crate>` after an edit);
/// the caller builds it.
pub fn workspace_bin(name: &str) -> Option<PathBuf> {
    let b = profile_dir().join(name);
    cargo_bin_fresh(&b).then_some(b)
}

/// `bin` (a cargo-built binary in `<target>/<profile>`) exists and is at least as new as every source it can
/// have been built from, and as every manifest and the lockfile. `MMUX_TEST_REBUILD=1`: never fresh.
///
/// The sources: `<bin>.d`, cargo's dep-info for the binary (every workspace and registry file it was built
/// from), when there is one. Only `cargo build` writes that file: `cargo test` (and so nextest) links and
/// uplifts the binaries integration tests need but leaves no `<bin>.d` beside them. Without it: the workspace
/// files the rustc dep-info in `<profile>/deps` names that lie in the binary's package or a local package it
/// depends on (normal and build dependencies, from `cargo metadata --no-deps`), outside `tests/`, `benches/`
/// and `examples/` (a superset of what it was built from: an edit to its own test files or to a dev-only
/// crate leaves it fresh, any edit it can depend on makes it stale). Build-script output (in the target dir)
/// and the registry (immutable) are not looked at.
pub fn cargo_bin_fresh(bin: &Path) -> bool {
    if std::env::var_os("MMUX_TEST_REBUILD").is_some() {
        return false;
    }
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(built) = mtime(bin) else { return false };
    let root = workspace_root();
    let mut paths = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
    paths.extend(std::fs::read_dir(root.join("crates")).into_iter().flatten().flatten().map(|e| e.path().join("Cargo.toml")));
    let mut dep_info = PathBuf::from(bin);
    dep_info.as_mut_os_string().push(".d");
    if let Ok(d) = std::fs::read_to_string(&dep_info) {
        let srcs = dep_info_sources(&d);
        if srcs.is_empty() {
            return false;
        }
        paths.extend(srcs.into_iter().map(|p| root.join(p)));
    } else {
        let (Some(profile), Some(name)) = (bin.parent(), bin.file_name().and_then(|n| n.to_str())) else { return false };
        let Some(dirs) = local_closure(&root, name) else { return false };
        let target = profile.parent().unwrap_or(profile).canonicalize().unwrap_or_else(|_| profile.to_path_buf());
        let input = |p: &Path| {
            !p.starts_with(&target)
                && dirs.iter().any(|d| p.starts_with(d) && !["tests", "benches", "examples"].iter().any(|x| p.starts_with(d.join(x))))
        };
        let mut any = false;
        for e in std::fs::read_dir(profile.join("deps")).into_iter().flatten().flatten() {
            if e.path().extension().is_none_or(|x| x != "d") {
                continue;
            }
            let Ok(d) = std::fs::read_to_string(e.path()) else { continue };
            for p in dep_info_sources(&d).into_iter().map(|p| root.join(p)).filter(|p| input(p)) {
                any = true;
                paths.push(p);
            }
        }
        if !any {
            return false;
        }
    }
    paths.sort();
    paths.dedup();
    paths.iter().all(|p| !p.exists() || mtime(p).is_some_and(|m| m <= built))
}

/// The directories of the workspace package with a `bin` target `bin` and of every local (path) package it
/// depends on through normal or build dependencies, transitively. `cargo metadata --no-deps --offline`: no
/// resolve, no registry, no build lock. `None` when cargo fails or no package has that binary.
fn local_closure(root: &Path, bin: &str) -> Option<Vec<PathBuf>> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let m: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let pkgs = m["packages"].as_array()?;
    let dir_of = |p: &serde_json::Value| p["manifest_path"].as_str().and_then(|m| Path::new(m).parent()).map(Path::to_path_buf);
    let start = pkgs.iter().find(|p| {
        p["targets"].as_array().is_some_and(|ts| ts.iter().any(|t| t["name"] == bin && t["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "bin"))))
    })?;
    let mut dirs = vec![dir_of(start)?];
    let mut todo = vec![start];
    while let Some(p) = todo.pop() {
        for d in p["dependencies"].as_array().into_iter().flatten() {
            let (Some(path), false) = (d["path"].as_str(), d["kind"] == "dev") else { continue };
            let path = PathBuf::from(path);
            if dirs.contains(&path) {
                continue;
            }
            match pkgs.iter().find(|q| dir_of(q).as_deref() == Some(path.as_path())) {
                Some(q) => todo.push(q),
                // outside the workspace members (third_party/boa/boa_engine): its parent, which holds the
                // sibling crates it depends on in turn; not walked further
                None => dirs.extend(path.parent().map(Path::to_path_buf)),
            }
            dirs.push(path);
        }
    }
    Some(dirs)
}

/// The prerequisites of a make-style dep-info file's first rule (`out: a b\ c …`), as written (absolute, or
/// relative to the workspace root).
fn dep_info_sources(d: &str) -> Vec<PathBuf> {
    let Some((_, deps)) = d.lines().next().and_then(|l| l.split_once(": ")) else { return Vec::new() };
    deps.replace("\\ ", "\0").split(' ').filter(|x| !x.is_empty()).map(|x| PathBuf::from(x.replace('\0', " "))).collect()
}

/// Stage `bin` at `to` as a symlink (parents created): the staged path runs the already-scanned file instead
/// of a fresh copy the OS scans again. Warms `bin` too.
pub fn link_exec(bin: impl AsRef<Path>, to: impl AsRef<Path>) {
    let (bin, to) = (bin.as_ref(), to.as_ref());
    let abs = bin.canonicalize().unwrap_or_else(|e| panic!("{}: {e}", bin.display()));
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    let _ = std::fs::remove_file(to);
    std::os::unix::fs::symlink(&abs, to).unwrap_or_else(|e| panic!("symlink {} -> {}: {e}", to.display(), abs.display()));
    warm(&abs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_defaults_to_one() {
        if std::env::var_os("MMUX_TEST_TIME_SCALE").is_none() {
            assert_eq!(scaled(Duration::from_secs(2)), Duration::from_secs(2));
        }
    }

    #[test]
    fn cpu_time_counts_work_not_sleep() {
        let t0 = process_cpu_time();
        std::thread::sleep(Duration::from_millis(200));
        let slept = process_cpu_time() - t0;
        assert!(slept < Duration::from_millis(150), "sleeping used {slept:?} of CPU");
        let t1 = process_cpu_time();
        let end = Instant::now() + Duration::from_millis(100);
        let mut x = 0u64;
        while Instant::now() < end {
            x = x.wrapping_add(1);
        }
        std::hint::black_box(x);
        assert!(process_cpu_time() - t1 > Duration::ZERO);
    }

    #[test]
    fn wait_until_returns_early_and_caps() {
        let t = Instant::now();
        assert!(wait_until(CAP, || t.elapsed() > Duration::from_millis(50)));
        assert!(t.elapsed() < Duration::from_secs(30));
        assert!(!wait_until(Duration::from_millis(50), || false));
    }

    fn touch(p: &Path, t: std::time::SystemTime) {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        if !p.exists() {
            std::fs::write(p, "").unwrap();
        }
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    /// The CI gate's case: `cargo nextest run --workspace` uplifts a binary with no `<bin>.d` beside it. It is
    /// fresh when it is newer than the files of its package and local dependencies the rustc dep-info in
    /// `deps/` names; stale once one of those is newer; an edit to its tests or to a dev-only crate (testkit)
    /// doesn't count.
    #[test]
    fn a_binary_without_its_dep_info_is_judged_by_its_packages_sources_in_deps() {
        let d = std::env::temp_dir().join(format!("mmux-testkit-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (profile, root) = (d.join("debug"), workspace_root());
        let mtime = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
        let src = "crates/mmux-fakefleet/src/lib.rs"; // fake-claude's package
        let dev_only = "crates/mmux-testkit/src/lib.rs";
        let its_test = "crates/mmux-fakefleet/tests/agent_fleet.rs";
        let mut newest = mtime(&root.join(src));
        for m in [root.join("Cargo.toml"), root.join("Cargo.lock")]
            .into_iter()
            .chain(std::fs::read_dir(root.join("crates")).unwrap().flatten().map(|e| e.path().join("Cargo.toml")))
        {
            if let Ok(t) = std::fs::metadata(&m).and_then(|m| m.modified()) {
                newest = newest.max(t);
            }
        }
        let after = newest + Duration::from_secs(60);
        let bin = profile.join("fake-claude");
        assert!(!cargo_bin_fresh(&bin), "missing binary");
        touch(&bin, after);
        assert!(!cargo_bin_fresh(&bin), "no dep-info at all: can't tell, not fresh");
        let far = profile.join("build/x/out/gen.rs"); // build-script output: newer, but in the target dir
        touch(&far, after + Duration::from_secs(60));
        std::fs::create_dir_all(profile.join("deps")).unwrap();
        std::fs::write(profile.join("deps/fake_claude-0123.d"), format!("{0}/deps/fake_claude-0123: {src} /nonexistent/registry/x.rs {1}\n", profile.display(), far.display())).unwrap();
        std::fs::write(profile.join("deps/other-4567.d"), format!("{0}/deps/other-4567: {dev_only} {its_test}\n", profile.display())).unwrap();
        // a dev-only crate's or the package's test file newer than the binary doesn't make it stale
        let bin_t = after.max(mtime(&root.join(dev_only))).max(mtime(&root.join(its_test))) - Duration::from_secs(1);
        let bin_t = bin_t.max(after);
        touch(&bin, bin_t);
        assert!(cargo_bin_fresh(&bin), "newer than its package's sources in deps/*.d");
        touch(&bin, mtime(&root.join(src)) - Duration::from_secs(60));
        assert!(!cargo_bin_fresh(&bin), "older than {src}");
        // cargo build's own `<bin>.d` wins when present
        let other = d.join("src/other.rs");
        touch(&other, after + Duration::from_secs(120));
        std::fs::write(profile.join("fake-claude.d"), format!("{}: {}\n", bin.display(), other.display())).unwrap();
        touch(&bin, after + Duration::from_secs(60));
        assert!(!cargo_bin_fresh(&bin), "older than a source its .d names");
        touch(&bin, after + Duration::from_secs(180));
        assert!(cargo_bin_fresh(&bin));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_closure_follows_normal_deps_not_dev_deps() {
        let root = workspace_root();
        let dirs = local_closure(&root, "mmuxd").expect("cargo metadata");
        assert!(dirs.contains(&root.join("crates/mmuxd")));
        assert!(dirs.contains(&root.join("crates/mmux-proto")), "{dirs:?}");
        assert!(!dirs.contains(&root.join("crates/mmux-testkit")), "dev-dependency: {dirs:?}");
        assert!(local_closure(&root, "no-such-binary").is_none());
    }

    #[test]
    fn link_exec_runs_the_original() {
        let d = std::env::temp_dir().join(format!("mmux-testkit-{}", std::process::id()));
        link_exec("/bin/echo", d.join("bin/echo"));
        let o = Command::new(d.join("bin/echo")).arg("hi").output().unwrap();
        assert_eq!(o.stdout, b"hi\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
