//! Machine facts for placement (`fleet.facts`, CONTRACTS §9.5.3; bead f08).

use mmux_proto::fleet::Facts;

/// `linux` | `macos` (the selector spelling), else the Rust name.
pub fn os() -> String { std::env::consts::OS.to_owned() }

/// `arm64` | `x86_64` (the selector spelling).
pub fn arch() -> String {
    match std::env::consts::ARCH {
        "aarch64" => "arm64".to_owned(),
        a => a.to_owned(),
    }
}

/// This machine's facts. Real: `os`, `arch`, `cpus`, `mmuxd`, `caps`.
pub fn collect() -> Facts {
    // stub: f08 (mem_bytes, disk_free_bytes, gpu, power, tailscale)
    Facts {
        os: os(),
        arch: arch(),
        cpus: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1),
        mmuxd: crate::VERSION.to_owned(),
        caps: crate::Daemon::caps(),
        ..Default::default()
    }
}
