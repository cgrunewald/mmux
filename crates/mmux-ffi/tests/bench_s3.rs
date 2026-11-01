//! S3 (Rust half) + H3 benches. Ignored by default; run in release, one at a time:
//!
//!   cargo build --release -p mmuxd
//!   cargo test --release -p mmux-ffi --test bench_s3 -- --ignored --nocapture --test-threads=1
//!
//! Each bench prints `METRIC <name>: <value>` lines (docs/proof/S3.txt, H3.txt).
//! A private mmuxd (target/release/mmuxd, else target/debug/mmuxd; or $MMUX_BENCH_MMUXD)
//! is started per bench on a temp socket with a temp HOME and killed afterwards.
//!
//! - s3_a1: raw C callback throughput of a byte payload (the Swift `Data` hop).
//! - s3_a2: PTY bytes → mmuxd → Core (libghostty-vt) → PaneFrame JSON → `extern "C"`
//!   on_pane_frame, via the C ABI (`mmux_core_new` live mode). Target 50 MB/s.
//! - s3_b:  key_event (passthrough) → INPUT → echo → visible in the Core's terminal:
//!   p50/p99, in-process fake daemon (fixture) and real mmuxd + PTY.
//! - h3_c:  100 idle panes: daemon CPU, attached client CPU (HostConn), and Core CPU.
//! - h3_d:  1 GiB through a real mmuxd pane to an attached HostConn client: MB/s.
//!   (h3 keystroke p99 over ssh to docker atlas = matrix case g, e2e/matrix/run.sh g.)

use std::ffi::{c_char, c_void, CStr, CString};
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mmux_core::conn::{ConnectOpts, HostConn, PaneOutput};
use mmux_core::connector::local::LocalConnector;
use mmux_core::connector::ui::ScriptedUi;
use mmux_core::connector::{DynConnector, Ui};
use mmux_ffi::capi::*;
use mmux_ffi::{Core, CoreMode, KeyInput, Observer, PaneFrame};
use mmux_proto::methods::{PaneSpawnParams, SessionCreateParams};
use mmux_proto::model::{PaneKind, Size};

fn metric(name: &str, v: impl std::fmt::Display) {
    println!("METRIC {name}: {v}");
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}

/// User+system CPU seconds of this process.
fn self_cpu() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    t(ru.ru_utime) + t(ru.ru_stime)
}

/// CPU seconds of another process (ps `time` = user+sys, centiseconds).
fn pid_cpu(pid: u32) -> f64 {
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // [[dd-]hh:]mm:ss.cc
    let mut secs = 0.0;
    for part in s.split(':') {
        secs = secs * 60.0 + part.trim().parse::<f64>().unwrap_or(0.0);
    }
    secs
}

// ------------------------------------------------------------------ daemon

struct Daemon {
    dir: tempfile::TempDir,
    child: Child,
}

impl Daemon {
    fn start() -> Daemon {
        let bin = std::env::var_os("MMUX_BENCH_MMUXD")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let r = root().join("target/release/mmuxd");
                if r.exists() {
                    r
                } else {
                    root().join("target/debug/mmuxd")
                }
            });
        assert!(
            bin.exists(),
            "build mmuxd first: cargo build --release -p mmuxd"
        );
        println!("mmuxd: {}", bin.display());
        let dir = tempfile::Builder::new()
            .prefix("mxb")
            .tempdir_in("/tmp")
            .unwrap();
        let sock = dir.path().join("d.sock");
        let mut cmd = Command::new(&bin);
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR")
                || k == "TMUX"
                || k == "TMUX_PANE"
                || k.starts_with("ZELLIJ")
                || k == "TERM_PROGRAM"
            {
                cmd.env_remove(k);
            }
        }
        let child = cmd
            .args(["serve", "--socket"])
            .arg(&sock)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "mmuxd did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Daemon { dir, child }
    }
    fn sock(&self) -> PathBuf {
        self.dir.path().join("d.sock")
    }
    fn pid(&self) -> u32 {
        self.child.id()
    }
    fn connector(&self) -> DynConnector {
        Arc::new(LocalConnector {
            socket: Some(self.sock()),
            mmuxd: None,
        })
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn connect(d: &Daemon) -> HostConn {
    let ui: Ui = Arc::new(ScriptedUi::default());
    HostConn::connect(
        "bench",
        d.connector(),
        ui,
        ConnectOpts {
            client_name: "mmux-bench".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn sh(s: &str) -> Option<Vec<String>> {
    Some(vec!["/bin/sh".into(), "-c".into(), s.into()])
}

/// Live-mode config dir: a `[hosts.<this mac>]` entry for the local host (per-host
/// settings lookup), connect = local (the daemon from $MMUX_SOCKET).
fn live_cfg(dir: &Path) -> PathBuf {
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        format!(
            "[hosts.{:?}]\nconnect = \"local\"\n",
            mmux_ffi::hosts::local_name()
        ),
    )
    .unwrap();
    cfg
}

// ------------------------------------------------------------------ a1

extern "C" fn on_bytes(ctx: *mut c_void, p: *const u8, n: usize) {
    let c = unsafe { &*(ctx as *const AtomicU64) };
    // copy the payload out like Swift's Data(bytes:count:) does
    let s = unsafe { std::slice::from_raw_parts(p, n) };
    let v = black_box(s.to_vec());
    c.fetch_add(v.len() as u64, Ordering::Relaxed);
}

/// Raw callback: Rust → `extern "C" fn(ctx, ptr, len)` with 16 KiB / 64 KiB payloads, and
/// the JSON-string shape the frame callback uses (CString alloc per call).
#[test]
#[ignore = "bench"]
fn s3_a1_raw_c_callback_throughput() {
    let total: usize = 2 << 30;
    for chunk in [16 * 1024usize, 64 * 1024] {
        let buf = vec![b'x'; chunk];
        let cnt = AtomicU64::new(0);
        let t = Instant::now();
        for _ in 0..total / chunk {
            let cb: extern "C" fn(*mut c_void, *const u8, usize) = black_box(on_bytes);
            cb(
                black_box(&cnt as *const _ as *mut c_void),
                black_box(buf.as_ptr()),
                black_box(buf.len()),
            );
        }
        let el = t.elapsed().as_secs_f64();
        assert_eq!(cnt.load(Ordering::Relaxed) as usize, total / chunk * chunk);
        metric(
            &format!("s3.a1.raw_callback_{}k_MB_s", chunk / 1024),
            format!("{:.0}", total as f64 / 1e6 / el),
        );
    }
    // CString per call (what CObserver does with frame JSON)
    let s = "y".repeat(16 * 1024);
    let cnt = AtomicU64::new(0);
    let t = Instant::now();
    let n = 64 * 1024;
    for _ in 0..n {
        let c = CString::new(s.as_str()).unwrap();
        on_bytes(
            &cnt as *const _ as *mut c_void,
            c.as_ptr() as *const u8,
            s.len(),
        );
    }
    let el = t.elapsed().as_secs_f64();
    metric(
        "s3.a1.cstring_callback_16k_MB_s",
        format!("{:.0}", (n * s.len()) as f64 / 1e6 / el),
    );
}

// ------------------------------------------------------------------ a2

struct FrameSink {
    frames: AtomicU64,
    json_bytes: AtomicU64,
    done: AtomicBool,
    marker: &'static [u8],
}

static SINK: FrameSink = FrameSink {
    frames: AtomicU64::new(0),
    json_bytes: AtomicU64::new(0),
    done: AtomicBool::new(false),
    marker: b"BENCHEND",
};

extern "C" fn a2_state(_: *mut c_void, _: *const c_char) {}
extern "C" fn a2_frame(_: *mut c_void, _p: *const c_char, j: *const c_char) {
    let b = unsafe { CStr::from_ptr(j) }.to_bytes();
    SINK.frames.fetch_add(1, Ordering::Relaxed);
    SINK.json_bytes.fetch_add(b.len() as u64, Ordering::Relaxed);
    if b.windows(SINK.marker.len()).any(|w| w == SINK.marker) {
        SINK.done.store(true, Ordering::SeqCst);
    }
}
extern "C" fn a2_ctl(_: *mut c_void, _: u64, _: *const c_char) {}
extern "C" fn a2_str(_: *mut c_void, _: *const c_char) {}

fn take(p: *mut c_char) -> String {
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { mmux_string_free(p) };
    s
}

unsafe fn state(c: *mut MmuxCore, path: &str) -> serde_json::Value {
    let p = CString::new(path).unwrap();
    let r = mmux_core_state_json(c, p.as_ptr());
    if r.is_null() {
        return serde_json::Value::Null;
    }
    serde_json::from_str(&take(r)).unwrap_or_default()
}

/// PTY output → mmuxd → HostConn → libghostty-vt → PaneFrame JSON → C callback.
/// Bytes counted are the PTY bytes the pane produced (file + \r per line from onlcr).
#[test]
#[ignore = "bench"]
fn s3_a2_pty_bytes_through_core_c_abi() {
    let d = Daemon::start();
    let mib = env_u64("BENCH_A2_MIB", 256);
    let f = d.dir.path().join("payload.txt");
    // printable payload, 120-col lines (plain text, the common `cat log` case)
    let st = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            "head -c {} /dev/urandom | base64 -b 119 > {}",
            mib * 1024 * 1024 * 3 / 4,
            f.display()
        ))
        .status()
        .unwrap();
    assert!(st.success());
    let size = std::fs::metadata(&f).unwrap().len();
    let lines = std::fs::read(&f)
        .unwrap()
        .iter()
        .filter(|b| **b == b'\n')
        .count() as u64;
    let pty_bytes = size + lines; // onlcr: \n → \r\n

    let cfg = tempfile::tempdir().unwrap();
    std::env::set_var("MMUX_SOCKET", d.sock());
    let cfgd = CString::new(live_cfg(cfg.path()).display().to_string()).unwrap();
    let data = CString::new(cfg.path().join("data").display().to_string()).unwrap();
    let mode = CString::new(r#"{"mode":"live","ctl":false}"#).unwrap();
    let obs = MmuxObserver {
        ctx: std::ptr::null_mut(),
        on_state: Some(a2_state),
        on_pane_frame: Some(a2_frame),
        on_ctl_request: Some(a2_ctl),
        on_toast: Some(a2_str),
        on_open_url: Some(a2_str),
        release: None,
    };
    unsafe {
        let mut err: *mut c_char = std::ptr::null_mut();
        let c = mmux_core_new(cfgd.as_ptr(), data.as_ptr(), mode.as_ptr(), obs, &mut err);
        assert!(!c.is_null(), "{}", take(err));
        mmux_core_viewport(c, 1, 1400.0, 900.0, 7.5, 18.0, 2.0);
        let t = Instant::now();
        while state(c, "hosts")
            .as_object()
            .is_none_or(|h| !h.values().any(|v| v["state"] == "connected"))
        {
            assert!(
                t.elapsed() < Duration::from_secs(15),
                "local host never connected: {}",
                state(c, "hosts")
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let cpu0 = self_cpu();
        let dcpu0 = pid_cpu(d.pid());
        let cmd = CString::new(format!(
            "pane new --cmd 'sleep 0.5; cat {}; echo BENCH\"\"END; sleep 30'",
            f.display()
        ))
        .unwrap();
        assert_eq!(mmux_core_command(c, cmd.as_ptr()), MMUX_OK);
        let t0 = Instant::now();
        while !SINK.done.load(Ordering::SeqCst) {
            assert!(
                t0.elapsed() < Duration::from_secs(600),
                "no end marker; frames={}",
                SINK.frames.load(Ordering::Relaxed)
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let el = t0.elapsed().as_secs_f64() - 0.5;
        let cpu = self_cpu() - cpu0;
        let dcpu = pid_cpu(d.pid()) - dcpu0;
        metric("s3.a2.pty_bytes", pty_bytes);
        metric("s3.a2.elapsed_s", format!("{el:.2}"));
        metric(
            "s3.a2.throughput_MB_s",
            format!("{:.1}", pty_bytes as f64 / 1e6 / el),
        );
        metric("s3.a2.frames", SINK.frames.load(Ordering::Relaxed));
        metric(
            "s3.a2.frames_per_s",
            format!("{:.0}", SINK.frames.load(Ordering::Relaxed) as f64 / el),
        );
        metric(
            "s3.a2.frame_json_MB",
            format!(
                "{:.1}",
                SINK.json_bytes.load(Ordering::Relaxed) as f64 / 1e6
            ),
        );
        metric("s3.a2.core_process_cpu_s", format!("{cpu:.2}"));
        metric("s3.a2.mmuxd_cpu_s", format!("{dcpu:.2}"));
        mmux_core_shutdown(c);
        mmux_core_free(c);
    }
    std::env::remove_var("MMUX_SOCKET");
}

// ------------------------------------------------------------------ b

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

// letters + their kVK_ANSI_* keycodes
const KEYS: &[(char, u16)] = &[
    ('a', 0),
    ('s', 1),
    ('d', 2),
    ('f', 3),
    ('h', 4),
    ('g', 5),
    ('z', 6),
    ('x', 7),
    ('c', 8),
    ('v', 9),
    ('b', 11),
    ('q', 12),
    ('w', 13),
    ('e', 14),
    ('r', 15),
    ('y', 16),
    ('t', 17),
];

fn key(ch: char, code: u16) -> KeyInput {
    KeyInput {
        keycode: code,
        chars: ch.to_string(),
        text: Some(ch.to_string()),
        mods: 0,
        is_repeat: false,
        is_release: false,
        synthetic: false,
    }
}

fn last_line(t: &str) -> String {
    t.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .last()
        .unwrap_or("")
        .to_string()
}

/// `n` keystrokes into the focused pane through Core::key_event; latency until the echo
/// is in the pane's terminal (what the next frame shows).
fn key_probe(c: &Core, pane: &str, n: usize, gap: Duration) -> Vec<f64> {
    let mut lat = Vec::new();
    let mut line = String::new();
    for i in 0..n {
        if line.len() >= 40 {
            // new line: Enter (key 36, \r)
            c.key_event(&KeyInput {
                keycode: 36,
                chars: "\r".into(),
                text: Some("\r".into()),
                mods: 0,
                is_repeat: false,
                is_release: false,
                synthetic: false,
            });
            line.clear();
            std::thread::sleep(Duration::from_millis(50));
        }
        let (ch, code) = KEYS[(i * 7 + i / KEYS.len()) % KEYS.len()];
        line.push(ch);
        let t = Instant::now();
        c.key_event(&key(ch, code));
        loop {
            let txt = c.pane_text(pane, 0).unwrap_or_default();
            if last_line(&txt).ends_with(&line) {
                break;
            }
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "no echo for {line:?}: {:?}",
                last_line(&txt)
            );
            std::thread::yield_now();
        }
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(gap);
    }
    lat
}

fn wait_focused(c: &Core) -> String {
    let t = Instant::now();
    loop {
        if let Ok(s) = c.state_json(Some("focused_pane")) {
            if let Some(p) = serde_json::from_str::<serde_json::Value>(&s)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
            {
                if c.pane_text(&p, 0).is_some() {
                    return p;
                }
            }
        }
        assert!(t.elapsed() < Duration::from_secs(15), "no focused pane");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "bench"]
fn s3_b_key_event_round_trip() {
    let n = env_u64("BENCH_B_N", 300) as usize;
    // in-process fake daemon (fixture): pure core + protocol cost
    if env_u64("BENCH_B_FIXTURE", 1) == 1 {
        let dir = tempfile::tempdir().unwrap();
        let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/three-hosts.json");
        let c = Core::new(
            dir.path().join("cfg"),
            dir.path().join("data"),
            CoreMode::Fixture {
                path: fx.display().to_string(),
                ctl_socket: None,
                ctl: false,
            },
            Arc::new(Quiet),
        )
        .unwrap();
        c.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
        // a fresh fake-shell pane on the local fixture host
        c.command("pane new");
        std::thread::sleep(Duration::from_millis(300));
        let pane = wait_focused(&c);
        std::thread::sleep(Duration::from_millis(200));
        let mut lat = key_probe(&c, &pane, n, Duration::from_millis(15));
        metric("s3.b.fixture.n", lat.len());
        metric("s3.b.fixture.p50_ms", format!("{:.3}", pct(&mut lat, 0.5)));
        metric("s3.b.fixture.p99_ms", format!("{:.3}", pct(&mut lat, 0.99)));
        metric("s3.b.fixture.max_ms", format!("{:.3}", pct(&mut lat, 1.0)));
        c.shutdown();
    }
    // real mmuxd + PTY: `stty -echo -icanon; cat` echoes every byte
    if env_u64("BENCH_B_MMUXD", 1) == 1 {
        let d = Daemon::start();
        std::env::set_var("MMUX_SOCKET", d.sock());
        let dir = tempfile::tempdir().unwrap();
        let c = Core::new(
            live_cfg(dir.path()),
            dir.path().join("data"),
            CoreMode::Live {
                ctl_socket: None,
                ctl: false,
                connect: true,
            },
            Arc::new(Quiet),
        )
        .unwrap();
        c.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
        let t = Instant::now();
        while !c
            .state_json(Some("hosts"))
            .unwrap_or_default()
            .contains("connected")
        {
            assert!(t.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(20));
        }
        c.command("pane new --cmd 'stty -echo -icanon; exec cat'");
        let pane = wait_focused(&c);
        std::thread::sleep(Duration::from_millis(500));
        let mut lat = key_probe(&c, &pane, n, Duration::from_millis(15));
        metric("s3.b.mmuxd.n", lat.len());
        metric("s3.b.mmuxd.p50_ms", format!("{:.3}", pct(&mut lat, 0.5)));
        metric("s3.b.mmuxd.p99_ms", format!("{:.3}", pct(&mut lat, 0.99)));
        metric("s3.b.mmuxd.max_ms", format!("{:.3}", pct(&mut lat, 1.0)));
        c.shutdown();
        std::env::remove_var("MMUX_SOCKET");
    }
}

// ------------------------------------------------------------------ c

/// 100 idle shell panes: CPU of the daemon, of a HostConn client attached to all of
/// them, and of a Core (emulators + frame pump) showing all of them.
#[test]
#[ignore = "bench"]
fn h3_c_100_idle_panes_cpu() {
    let secs = env_u64("BENCH_C_SECS", 10);
    let d = Daemon::start();
    let rt = rt();
    let (hc, panes) = rt.block_on(async {
        let hc = connect(&d).await;
        let s = hc
            .call::<mmux_proto::methods::m::SessionCreate>(&SessionCreateParams {
                name: "idle".into(),
                worktree: None,
                cwd: None,
            })
            .await
            .unwrap();
        let mut panes = Vec::new();
        for _ in 0..100 {
            let p = PaneSpawnParams {
                session: s.id,
                kind: PaneKind::Shell,
                argv: None,
                cwd: None,
                env: None,
                size: Size { cols: 80, rows: 24 },
                private: false,
            };
            panes.push(hc.spawn(&p).await.unwrap());
        }
        // drain prompts in the background like a client would
        let mut drains = Vec::new();
        for (_p, mut ap) in panes.drain(..) {
            drains.push(tokio::spawn(
                async move { while ap.recv().await.is_some() {} },
            ));
        }
        (hc, drains)
    });
    std::thread::sleep(Duration::from_secs(3)); // settle (shell startup)
    let (d0, c0, t0) = (pid_cpu(d.pid()), self_cpu(), Instant::now());
    std::thread::sleep(Duration::from_secs(secs));
    let el = t0.elapsed().as_secs_f64();
    let (dd, cc) = (pid_cpu(d.pid()) - d0, self_cpu() - c0);
    metric("h3.c.panes", 100);
    metric("h3.c.window_s", format!("{el:.1}"));
    metric("h3.c.mmuxd_cpu_pct", format!("{:.2}", dd / el * 100.0));
    metric(
        "h3.c.hostconn_client_cpu_pct",
        format!("{:.2}", cc / el * 100.0),
    );
    for p in panes {
        p.abort();
    }
    hc.close();
    drop(rt);

    // Core with 100 panes (tabs of one pane each, all attached + emulated)
    if env_u64("BENCH_C_CORE", 1) == 0 {
        return;
    }
    std::env::set_var("MMUX_SOCKET", d.sock());
    let dir = tempfile::tempdir().unwrap();
    let c = Core::new(
        live_cfg(dir.path()),
        dir.path().join("data"),
        CoreMode::Live {
            ctl_socket: None,
            ctl: false,
            connect: true,
        },
        Arc::new(Quiet),
    )
    .unwrap();
    c.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
    let t = Instant::now();
    while !c
        .state_json(Some("hosts"))
        .unwrap_or_default()
        .contains("connected")
    {
        assert!(t.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(20));
    }
    for _ in 0..100 {
        c.command("tab new");
        std::thread::sleep(Duration::from_millis(30));
    }
    let t = Instant::now();
    loop {
        let n = c.with_state(|s| s.panes.len());
        if n >= 100 {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "only {n} panes");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(3));
    let (d0, c0, t0) = (pid_cpu(d.pid()), self_cpu(), Instant::now());
    std::thread::sleep(Duration::from_secs(secs));
    let el = t0.elapsed().as_secs_f64();
    let (dd, cc) = (pid_cpu(d.pid()) - d0, self_cpu() - c0);
    metric("h3.c.core_panes", c.with_state(|s| s.panes.len()));
    metric("h3.c.core.mmuxd_cpu_pct", format!("{:.2}", dd / el * 100.0));
    metric(
        "h3.c.core_process_cpu_pct",
        format!("{:.2}", cc / el * 100.0),
    );
    c.shutdown();
    std::env::remove_var("MMUX_SOCKET");
}

// ------------------------------------------------------------------ d

/// `yes <100 chars> | head -c 1G` in a real mmuxd pane → attached HostConn client.
#[test]
#[ignore = "bench"]
fn h3_d_cat_1gib_throughput() {
    let mib = env_u64("BENCH_D_MIB", 1024);
    let total = mib * 1024 * 1024;
    let line = 101u64; // 100 chars + \n
    let expect = total + total / line; // onlcr
    let d = Daemon::start();
    let rt = rt();
    rt.block_on(async {
        let hc = connect(&d).await;
        let s = hc
            .call::<mmux_proto::methods::m::SessionCreate>(&SessionCreateParams {
                name: "cat".into(),
                worktree: None,
                cwd: None,
            })
            .await
            .unwrap();
        let script = format!("sleep 0.3; yes $(printf '%0100d' 0) | head -c {total}; sleep 5");
        let p = PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: sh(&script),
            cwd: None,
            env: None,
            size: Size {
                cols: 200,
                rows: 50,
            },
            private: false,
        };
        let (d0, c0) = (pid_cpu(d.pid()), self_cpu());
        let (_pane, mut ap) = hc.spawn(&p).await.unwrap();
        let mut got = 0u64;
        let mut resets = 0;
        let mut t0 = None;
        let mut last = Instant::now();
        while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(4), ap.recv()).await {
            match o {
                PaneOutput::Data { bytes, .. } => {
                    t0.get_or_insert_with(Instant::now);
                    got += bytes.len() as u64;
                    last = Instant::now();
                    if got >= expect {
                        break;
                    }
                }
                PaneOutput::Reset(_) => resets += 1,
                PaneOutput::Closed(_) => break,
                _ => {}
            }
        }
        let el = (last - t0.unwrap()).as_secs_f64();
        metric("h3.d.bytes_expected", expect);
        metric("h3.d.bytes_received", got);
        metric("h3.d.resets", resets);
        metric("h3.d.elapsed_s", format!("{el:.2}"));
        metric(
            "h3.d.throughput_MB_s",
            format!("{:.1}", got as f64 / 1e6 / el),
        );
        metric("h3.d.mmuxd_cpu_s", format!("{:.2}", pid_cpu(d.pid()) - d0));
        metric("h3.d.client_cpu_s", format!("{:.2}", self_cpu() - c0));
        metric("h3.d.bytes_skipped_by_resync", expect.saturating_sub(got));
        hc.close();
    });
}

// ------------------------------------------------------------------ e

/// Keystroke echo p50/p99 over ssh to docker atlas (idle and while a 200 MiB flood runs
/// on another pane of the same connection) + ssh throughput. Needs scripts/e2e-up.sh.
#[test]
#[ignore = "bench (docker)"]
fn h3_e_ssh_atlas_keystroke_and_throughput() {
    let st = root().join("e2e/.state");
    assert!(
        st.join("ssh_config").exists(),
        "docker harness not up: scripts/e2e-up.sh"
    );
    let cfg = format!(
        "[hosts.atlas]\nssh_args = [\"-F\", \"{}\", \"-o\", \"ConnectTimeout=3\"]\n",
        st.join("ssh_config").display()
    );
    let reg = mmux_core::connector::Registry::new(
        mmux_core::connector::config::Config::parse(&cfg).unwrap(),
    );
    let n = env_u64("BENCH_E_N", 200) as usize;
    let mib = env_u64("BENCH_E_MIB", 200);
    rt().block_on(async {
        let host = reg.host("atlas");
        let ui: Ui = Arc::new(ScriptedUi::default());
        // bootstrap installs target/dist's mmuxd (hash embedded at build time: rebuild after dist.sh)
        let hc = HostConn::connect(
            "atlas",
            reg.connector_for(&host).unwrap(),
            ui,
            ConnectOpts {
                client_name: "mmux-bench".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let s = hc
            .call::<mmux_proto::methods::m::SessionCreate>(&SessionCreateParams {
                name: "bench".into(),
                worktree: None,
                cwd: None,
            })
            .await
            .unwrap();
        let p = |argv, cols, rows| PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv,
            cwd: None,
            env: None,
            size: Size { cols, rows },
            private: false,
        };
        let (_e, mut echo) = hc
            .spawn(&p(sh("stty raw -echo; exec cat"), 80, 24))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        async fn probe(echo: &mut mmux_core::conn::AttachedPane, n: usize) -> Vec<f64> {
            let mut lat = Vec::new();
            for i in 0..n {
                let c = b'a' + (i % 26) as u8;
                let t = Instant::now();
                echo.input(&[c]).await.unwrap();
                loop {
                    match tokio::time::timeout(Duration::from_secs(10), echo.recv()).await {
                        Ok(Some(PaneOutput::Data { bytes, .. })) if bytes.contains(&c) => break,
                        Ok(Some(_)) => {}
                        _ => panic!("echo timeout"),
                    }
                }
                lat.push(t.elapsed().as_secs_f64() * 1000.0);
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            lat
        }
        let mut idle = probe(&mut echo, n).await;
        let total = mib * 1024 * 1024;
        let expect = total + total / 101;
        let script = format!("sleep 0.3; yes $(printf '%0100d' 0) | head -c {total}; sleep 5");
        let (_f, mut flood) = hc.spawn(&p(sh(&script), 200, 50)).await.unwrap();
        let reader = tokio::spawn(async move {
            let (mut got, mut t0, mut last) = (0u64, None, Instant::now());
            while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(6), flood.recv()).await
            {
                if let PaneOutput::Data { bytes, .. } = o {
                    t0.get_or_insert_with(Instant::now);
                    got += bytes.len() as u64;
                    last = Instant::now();
                    if got >= expect {
                        break;
                    }
                }
            }
            (got, t0.map(|t| (last - t).as_secs_f64()).unwrap_or(0.0))
        });
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut loaded = probe(&mut echo, n / 2).await;
        let (got, el) = reader.await.unwrap();
        metric("h3.e.echo_idle_n", idle.len());
        metric(
            "h3.e.echo_idle_p50_ms",
            format!("{:.2}", pct(&mut idle, 0.5)),
        );
        metric(
            "h3.e.echo_idle_p99_ms",
            format!("{:.2}", pct(&mut idle, 0.99)),
        );
        metric("h3.e.echo_loaded_n", loaded.len());
        metric(
            "h3.e.echo_loaded_p50_ms",
            format!("{:.2}", pct(&mut loaded, 0.5)),
        );
        metric(
            "h3.e.echo_loaded_p99_ms",
            format!("{:.2}", pct(&mut loaded, 0.99)),
        );
        metric("h3.e.ssh_bytes_received", got);
        metric(
            "h3.e.ssh_throughput_MB_s",
            format!("{:.1}", got as f64 / 1e6 / el),
        );
        metric("h3.e.ssh_bytes_lost_to_resync", expect.saturating_sub(got));
        let _ = hc
            .call::<mmux_proto::methods::m::SessionKill>(&mmux_proto::methods::SessionRef {
                session: s.id,
            })
            .await;
        hc.close();
    });
}

#[allow(dead_code)]
fn _unused(_: PaneFrame) {}
