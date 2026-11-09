//! Machine facts for placement (`fleet.facts`, CONTRACTS §9.5.3; bead f08).
//!
//! ```text
//!  fleet.facts ─┐                       ┌─ cache 30 s ─ os, arch, cpus, mem, mmuxd, caps, tailscale
//!  mmux.fleet.  ├─► collect() ──────────┤   (refreshed every call: disk_free_bytes, power)
//!  facts (bus) ─┘   (FactsSink:         └─ gpu: own cache 10 min, probe in the background
//!                    spawn_blocking)
//!  every source: bounded (SOURCE_TIMEOUT), failure-tolerant (unknown → empty / None / Unknown)
//!  every command: absolute path, env cleared (PATH = SCRUBBED_PATH, LC_ALL = C), no shell,
//!                 own process group, SIGKILLed on timeout
//! ```
//!
//! | fact | macOS | Linux |
//! | --- | --- | --- |
//! | cpus, mem | `sysctlbyname` `hw.ncpu`, `hw.memsize` | `/proc/cpuinfo`, `/proc/meminfo` |
//! | arch | `hw.optional.arm64` (a Rosetta mmuxd still reports `arm64`) | `std::env::consts::ARCH` |
//! | disk | `statvfs` of the state dir (nearest existing ancestor) | same |
//! | power | `/usr/bin/pmset -g batt` | `/sys/class/power_supply/*/{type,online}` |
//! | gpu | `/usr/sbin/system_profiler SPDisplaysDataType -json` | `/proc/driver/nvidia/gpus/*/information`, else `lspci` |
//! | tailscale | `tailscale ip -4`, else `status --json` `Self.DNSName` (binary from `PATH`) | same |
//!
//! Nothing here needs sudo or the network.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{topics, Facts, Power},
    relay::BusMsg,
    value::Value,
};

use crate::bus::{Bus, BusSink};

/// Upper bound for one source (one command, or one command pair for Tailscale): the default of
/// [`source_timeout`].
pub const SOURCE_TIMEOUT: Duration = Duration::from_millis(500);
/// f47: the per-source bound in force for this process (default [`SOURCE_TIMEOUT`]). // f47
static SOURCE_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(SOURCE_TIMEOUT.as_millis() as u64); // f47
/// The per-source bound in force (facts are per process, so is this). // f47
pub fn source_timeout() -> Duration { Duration::from_millis(SOURCE_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed)) } // f47
/// Set the per-source bound for this process (an in-process daemon under load gives a fake
/// `tailscale` more than 500 ms to start). // f47
pub fn set_source_timeout(d: Duration) { SOURCE_TIMEOUT_MS.store(d.as_millis().max(1) as u64, std::sync::atomic::Ordering::Relaxed) } // f47
/// How long `fleet.facts` answers from the cached struct.
pub const CACHE_TTL: Duration = Duration::from_secs(30);
/// How long a GPU probe result is reused.
pub const GPU_TTL: Duration = Duration::from_secs(600);
/// Bound of one background GPU probe (`system_profiler` takes ~1.4 s on a Mac);
/// a caller waits at most [`SOURCE_TIMEOUT`] for it.
pub const GPU_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `PATH` of every command this module runs.
pub const SCRUBBED_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The bus sink source [`serve`] registers under.
pub const SINK_SOURCE: &str = "facts";

/// `linux` | `macos` (the selector spelling), else the Rust name.
pub fn os() -> String { std::env::consts::OS.to_owned() }

/// `arm64` | `x86_64` (the selector spelling).
pub fn arch() -> String {
    match std::env::consts::ARCH {
        "aarch64" => "arm64".to_owned(),
        a => a.to_owned(),
    }
}

/// This machine's facts: the cached struct (≤ [`CACHE_TTL`] old) with disk and
/// power read now. Blocks at most ~[`SOURCE_TIMEOUT`] on a cache miss (the
/// sources run in parallel), a few ms otherwise. Never fails.
pub fn collect() -> Facts {
    static CACHE: Mutex<Option<(Instant, Facts)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, f)) = cache.as_ref() {
        if at.elapsed() < CACHE_TTL {
            let mut f = f.clone();
            std::thread::scope(|s| {
                let p = s.spawn(power);
                f.disk_free_bytes = disk_free();
                f.power = p.join().unwrap_or_default();
            });
            f.gpu = gpu();
            return f;
        }
    }
    let f = collect_fresh();
    *cache = Some((Instant::now(), f.clone()));
    f
}

/// Every source, uncached (the GPU keeps its own cache). Command sources run in parallel.
fn collect_fresh() -> Facts {
    std::thread::scope(|s| {
        let ts = s.spawn(tailscale);
        let pw = s.spawn(power);
        let gp = s.spawn(gpu);
        let (cpus, mem_bytes) = cpus_mem();
        Facts {
            os: os(),
            arch: machine_arch(),
            cpus,
            mem_bytes,
            disk_free_bytes: disk_free(),
            gpu: gp.join().unwrap_or_default(),
            power: pw.join().unwrap_or_default(),
            tailscale: ts.join().unwrap_or_default(),
            mmuxd: crate::VERSION.to_owned(),
            caps: crate::Daemon::caps(),
        }
    })
}

// ------------------------------------------------------------------ bus topic

/// Serves the request topic `mmux.fleet.facts` (the `BusLink` spelling of
/// `fleet.facts`, CONTRACTS §9.9) on this node's bus.
pub struct FactsSink;

#[async_trait]
impl BusSink for FactsSink {
    fn name(&self) -> String { SINK_SOURCE.to_owned() }
    fn on(&self) -> Vec<String> { Vec::new() }
    fn serve(&self) -> Vec<String> { vec![topics::FLEET_FACTS.to_owned()] }
    async fn signal(&self, _msg: &BusMsg) {}
    async fn request(&self, _msg: &BusMsg) -> Result<Value, RpcError> {
        let f = tokio::task::spawn_blocking(collect).await.map_err(|e| RpcError::new(ErrorCode::Internal, format!("facts: {e}")))?;
        crate::daemon::ok(&f)
    }
}

/// Register [`FactsSink`] on `bus` (source [`SINK_SOURCE`]).
pub fn serve(bus: &Bus) { bus.set_sinks(SINK_SOURCE, vec![Arc::new(FactsSink) as Arc<dyn BusSink>]); }

// ------------------------------------------------------------------ commands

/// How one bounded command ended.
#[derive(Debug, PartialEq, Eq)]
enum Run {
    /// Exit 0; stdout (lossy UTF-8).
    Out(String),
    /// Did not start, or exited non-zero.
    Failed,
    /// Killed at the deadline.
    TimedOut,
}

/// Run `bin args` (no shell, env cleared, own process group) for at most
/// `timeout`; on timeout SIGKILL the whole group. The waiting thread reaps it.
fn run(bin: &Path, args: &[&str], timeout: Duration) -> Run {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(bin);
    cmd.args(args).env_clear().env("PATH", SCRUBBED_PATH).env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    let Ok(child) = cmd.spawn() else { return Run::Failed };
    let pid = child.id() as libc::pid_t;
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("mmuxd-facts".into()).spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    if spawned.is_err() {
        return Run::Failed;
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(out)) if out.status.success() => Run::Out(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(_) => Run::Failed,
        Err(_) => {
            // the group is still ours: the waiting thread has not reaped its leader
            // SAFETY: kill(2) with a negative pid signals that process group; no memory involved.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            tracing::debug!(bin = %bin.display(), ?timeout, "facts: source timed out");
            Run::TimedOut
        }
    }
}

/// `name` in this process's `PATH` (absolute entries only), if executable.
fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// The first of `candidates` that exists.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn first_existing(candidates: &[&str]) -> Option<PathBuf> { candidates.iter().map(PathBuf::from).find(|p| p.is_file()) }

// ------------------------------------------------------------------ tailscale

/// This node's Tailscale IPv4 (`tailscale ip -4`), else its MagicDNS name
/// (`status --json` `Self.DNSName`, trailing dot dropped). `None` without the
/// binary on `PATH`, when logged out, or when it does not answer in time.
fn tailscale() -> Option<String> {
    let bin = which("tailscale")?;
    let deadline = Instant::now() + source_timeout(); // f47
    match run(&bin, &["ip", "-4"], source_timeout()) { // f47
        Run::Out(s) => {
            if let Some(ip) = parse_tailscale_ip(&s) {
                return Some(ip);
            }
        }
        Run::TimedOut => return None,
        Run::Failed => {}
    }
    let left = deadline.checked_duration_since(Instant::now())?;
    match run(&bin, &["status", "--json"], left) {
        Run::Out(s) => parse_tailscale_dns(&s),
        _ => None,
    }
}

fn parse_tailscale_ip(s: &str) -> Option<String> { s.lines().map(str::trim).find_map(|l| l.parse::<std::net::Ipv4Addr>().ok()).map(|ip| ip.to_string()) }

fn parse_tailscale_dns(s: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let name = v.get("Self")?.get("DNSName")?.as_str()?.trim().trim_end_matches('.');
    (!name.is_empty()).then(|| name.to_owned())
}

// ------------------------------------------------------------------ cpu, memory, arch

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut buf = [0u8; 8];
    let mut len = buf.len();
    // SAFETY: buf is 8 writable bytes and len says so; the kernel writes at most len bytes.
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    match (r, len) {
        (0, 4) => Some(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64),
        (0, 8) => Some(u64::from_ne_bytes(buf)),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn cpus_mem() -> (u32, u64) {
    let cpus = sysctl_u64("hw.ncpu").map(|n| n as u32).filter(|&n| n > 0).unwrap_or_else(parallelism);
    (cpus, sysctl_u64("hw.memsize").unwrap_or(0))
}

#[cfg(not(target_os = "macos"))]
fn cpus_mem() -> (u32, u64) {
    let cpus = std::fs::read_to_string("/proc/cpuinfo").ok().map(|s| parse_cpuinfo(&s)).filter(|&n| n > 0).unwrap_or_else(parallelism);
    let mem = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| parse_meminfo(&s)).unwrap_or(0);
    (cpus, mem)
}

fn parallelism() -> u32 { std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1) }

/// The machine's arch: on macOS `hw.optional.arm64 = 1` means Apple silicon
/// even under Rosetta.
fn machine_arch() -> String {
    #[cfg(target_os = "macos")]
    if sysctl_u64("hw.optional.arm64") == Some(1) {
        return "arm64".to_owned();
    }
    arch()
}

/// `processor : N` lines.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_cpuinfo(s: &str) -> u32 { s.lines().filter(|l| l.split(':').next().is_some_and(|k| k.trim() == "processor")).count() as u32 }

/// `MemTotal: N kB` → bytes.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_meminfo(s: &str) -> Option<u64> {
    let rest = s.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let mut it = rest.split_whitespace();
    let n: u64 = it.next()?.parse().ok()?;
    Some(match it.next() {
        Some("kB") | None => n.saturating_mul(1024),
        Some(_) => n,
    })
}

// ------------------------------------------------------------------ disk

/// Free bytes for an unprivileged user on the state dir's filesystem.
fn disk_free() -> u64 {
    let mut dir = crate::paths::state_dir();
    while !dir.exists() {
        if !dir.pop() {
            dir = PathBuf::from("/");
            break;
        }
    }
    statvfs_free(&dir).unwrap_or(0)
}

#[allow(clippy::unnecessary_cast)] // field widths differ per platform
fn statvfs_free(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed statvfs is a valid out-parameter; c is NUL-terminated.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

// ------------------------------------------------------------------ power

#[cfg(target_os = "macos")]
fn power() -> Power {
    match run(Path::new("/usr/bin/pmset"), &["-g", "batt"], source_timeout()) { // f47
        Run::Out(s) => parse_pmset(&s),
        _ => Power::Unknown,
    }
}

#[cfg(not(target_os = "macos"))]
fn power() -> Power { linux_power(Path::new("/sys/class/power_supply")) }

/// `Now drawing from 'AC Power'` / `'Battery Power'`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_pmset(s: &str) -> Power {
    let first = s.lines().next().unwrap_or("");
    if first.contains("'AC Power'") {
        Power::Ac
    } else if first.contains("'Battery Power'") {
        Power::Battery
    } else {
        Power::Unknown
    }
}

/// A mains/USB supply online → `Ac`; else a battery present → `Battery`; a
/// readable class with no battery at all (servers, VMs) → `Ac`; no class
/// (containers without sysfs) → `Unknown`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn linux_power(root: &Path) -> Power {
    let Ok(rd) = std::fs::read_dir(root) else { return Power::Unknown };
    let read = |p: PathBuf| std::fs::read_to_string(p).map(|s| s.trim().to_owned()).unwrap_or_default();
    let (mut online, mut battery) = (false, false);
    for e in rd.flatten() {
        let ty = read(e.path().join("type"));
        match ty.as_str() {
            "Battery" => battery = true,
            "Mains" | "USB" | "USB_C" | "USB_PD" => online |= read(e.path().join("online")) == "1",
            _ => {}
        }
    }
    if online || !battery {
        Power::Ac
    } else {
        Power::Battery
    }
}

// ------------------------------------------------------------------ gpu

struct GpuCache {
    names: Vec<String>,
    at: Option<Instant>,
    probing: bool,
}

/// GPU names from the 10-minute cache; on a miss start one background probe
/// (bounded by [`GPU_PROBE_TIMEOUT`]) and wait at most [`SOURCE_TIMEOUT`] for it.
/// Returns the previous names (or none) when the probe is not done by then.
fn gpu() -> Vec<String> {
    static GPU: OnceLock<(Mutex<GpuCache>, Condvar)> = OnceLock::new();
    let (lock, cv) = GPU.get_or_init(|| (Mutex::new(GpuCache { names: Vec::new(), at: None, probing: false }), Condvar::new()));
    let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
    if c.at.is_some_and(|at| at.elapsed() < GPU_TTL) {
        return c.names.clone();
    }
    if !c.probing {
        c.probing = true;
        let spawned = std::thread::Builder::new().name("mmuxd-facts-gpu".into()).spawn(move || {
            let names = gpu_probe();
            let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
            *c = GpuCache { names, at: Some(Instant::now()), probing: false };
            cv.notify_all();
        });
        if spawned.is_err() {
            c.probing = false;
            return c.names.clone();
        }
    }
    let (c, _) = cv.wait_timeout_while(c, source_timeout(), |c| c.probing).unwrap_or_else(|e| e.into_inner()); // f47
    c.names.clone()
}

#[cfg(target_os = "macos")]
fn gpu_probe() -> Vec<String> {
    match run(Path::new("/usr/sbin/system_profiler"), &["SPDisplaysDataType", "-json"], GPU_PROBE_TIMEOUT) {
        Run::Out(s) => parse_displays_json(&s),
        _ => Vec::new(),
    }
}

#[cfg(not(target_os = "macos"))]
fn gpu_probe() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/driver/nvidia/gpus")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("information")).ok())
        .filter_map(|s| parse_nvidia_information(&s))
        .collect();
    if names.is_empty() {
        if let Some(lspci) = first_existing(&["/usr/bin/lspci", "/usr/sbin/lspci", "/sbin/lspci", "/bin/lspci"]) {
            if let Run::Out(s) = run(&lspci, &[], GPU_PROBE_TIMEOUT.min(source_timeout())) { // f47
                names = parse_lspci(&s);
            }
        }
    }
    names.sort();
    names
}

/// `SPDisplaysDataType[].sppci_model` (else `_name`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_displays_json(s: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else { return Vec::new() };
    let Some(arr) = v.get("SPDisplaysDataType").and_then(|a| a.as_array()) else { return Vec::new() };
    arr.iter().filter_map(|e| e.get("sppci_model").or_else(|| e.get("_name")).and_then(|n| n.as_str())).map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect()
}

/// `Model:  NVIDIA …` from `/proc/driver/nvidia/gpus/*/information`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_nvidia_information(s: &str) -> Option<String> {
    let m = s.lines().find_map(|l| l.strip_prefix("Model:"))?.trim();
    (!m.is_empty()).then(|| m.to_owned())
}

/// Display adapters that are not GPUs to place work on: BMC and emulated
/// framebuffers (servers and VMs would otherwise all match `gpu`).
const NOT_A_GPU: &[&str] = &["ASPEED", "Matrox", "QEMU", "Bochs", "VMware SVGA", "VirtualBox", "Cirrus", "Virtio", "Device 1234:1111", "Hyper-V"];

/// `lspci` lines of class VGA / 3D / Display controller → the device text.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_lspci(s: &str) -> Vec<String> {
    const CLASSES: &[&str] = &["VGA compatible controller: ", "3D controller: ", "Display controller: "];
    s.lines()
        .filter_map(|l| CLASSES.iter().find_map(|c| l.split_once(c).map(|(_, dev)| dev.trim())))
        .filter(|dev| !dev.is_empty() && !NOT_A_GPU.iter().any(|x| dev.contains(x)))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        assert_eq!(parse_cpuinfo("processor\t: 0\nmodel name\t: x\n\nprocessor\t: 1\n"), 2);
        assert_eq!(parse_meminfo("MemTotal:       16303428 kB\nMemFree: 1 kB\n"), Some(16303428 * 1024));
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
        assert_eq!(parse_pmset("Now drawing from 'AC Power'\n -InternalBattery-0"), Power::Ac);
        assert_eq!(parse_pmset("Now drawing from 'Battery Power'\n"), Power::Battery);
        assert_eq!(parse_pmset(""), Power::Unknown);
        assert_eq!(parse_tailscale_ip("\n100.64.0.7\n"), Some("100.64.0.7".into()));
        assert_eq!(parse_tailscale_ip("not an ip"), None);
        assert_eq!(parse_tailscale_dns(r#"{"Self":{"DNSName":"box.tail1.ts.net."}}"#), Some("box.tail1.ts.net".into()));
        assert_eq!(parse_tailscale_dns(r#"{"Self":{"DNSName":""}}"#), None);
        assert_eq!(parse_displays_json(r#"{"SPDisplaysDataType":[{"_name":"kHW","sppci_model":"Apple M2"}]}"#), vec!["Apple M2"]);
        assert_eq!(parse_nvidia_information("Model: \t\t NVIDIA A100-SXM4-40GB\nIRQ: 1\n"), Some("NVIDIA A100-SXM4-40GB".into()));
        let lspci = "00:01.0 VGA compatible controller: ASPEED Technology, Inc. ASPEED Graphics Family (rev 41)\n\
                     01:00.0 3D controller: NVIDIA Corporation GA100 [A100 SXM4 40GB] (rev a1)\n\
                     00:02.0 Ethernet controller: Intel Corporation I210\n";
        assert_eq!(parse_lspci(lspci), vec!["NVIDIA Corporation GA100 [A100 SXM4 40GB] (rev a1)"]);
    }

    #[test]
    fn linux_power_classes() {
        let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
        let d = tmp.path().to_path_buf();
        let sup = |name: &str, ty: &str, online: Option<&str>| {
            let p = d.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("type"), ty).unwrap();
            if let Some(o) = online {
                std::fs::write(p.join("online"), o).unwrap();
            }
        };
        assert_eq!(linux_power(&d.join("missing")), Power::Unknown);
        assert_eq!(linux_power(&d), Power::Ac, "no supplies: mains-powered box");
        sup("BAT0", "Battery", None);
        sup("AC", "Mains", Some("0\n"));
        assert_eq!(linux_power(&d), Power::Battery);
        std::fs::write(d.join("AC/online"), "1\n").unwrap();
        assert_eq!(linux_power(&d), Power::Ac);
    }

    #[test]
    fn run_kills_at_the_deadline() {
        let t = Instant::now();
        assert_eq!(run(Path::new("/bin/sleep"), &["5"], Duration::from_millis(100)), Run::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(run(Path::new("/nonexistent/bin"), &[], SOURCE_TIMEOUT), Run::Failed);
        assert_eq!(run(Path::new("/bin/sh"), &["-c", "exit 3"], SOURCE_TIMEOUT), Run::Failed);
    }
}
