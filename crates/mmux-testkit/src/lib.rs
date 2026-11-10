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

use std::path::Path;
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

    #[test]
    fn link_exec_runs_the_original() {
        let d = std::env::temp_dir().join(format!("mmux-testkit-{}", std::process::id()));
        link_exec("/bin/echo", d.join("bin/echo"));
        let o = Command::new(d.join("bin/echo")).arg("hi").output().unwrap();
        assert_eq!(o.stdout, b"hi\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
