//! Builds libghostty-vt (static) from the vendored, pinned Ghostty source with
//! zig, then links it. Bindings are pre-generated in `src/ffi.rs`
//! (see `scripts/gen-vt-bindings.sh`), so no libclang is needed here.
//!
//! Env knobs:
//! - `MMUX_GHOSTTY_VT_PREBUILT=<prefix>`: link `<prefix>/lib/libghostty-vt.a`, skip zig.
//! - `ZIG=<path>`: zig binary to use. Otherwise `mise exec zig@0.16.0 -- zig`,
//!   falling back to `zig` on PATH.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const ZIG_VERSION: &str = "0.16.0";

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ghostty = manifest.join("../../vendor/ghostty").canonicalize().expect(
        "vendor/ghostty not found; the pinned Ghostty source must be vendored at <repo>/vendor/ghostty",
    );
    for p in ["src", "include", "build.zig", "build.zig.zon", "MMUX_PINNED_REV"] {
        println!("cargo:rerun-if-changed={}", ghostty.join(p).display());
    }
    println!("cargo:rerun-if-env-changed=MMUX_GHOSTTY_VT_PREBUILT");
    println!("cargo:rerun-if-env-changed=ZIG");

    let target = env::var("TARGET").unwrap();

    let prefix = match env::var_os("MMUX_GHOSTTY_VT_PREBUILT") {
        Some(p) => PathBuf::from(p),
        None => {
            let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("ghostty-vt");
            build_with_zig(&ghostty, &target, &out);
            out
        }
    };

    let libdir = prefix.join("lib");
    let lib = libdir.join("libghostty-vt.a");
    assert!(lib.exists(), "libghostty-vt.a not found at {}", lib.display());
    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:include={}", prefix.join("include").display());
    if target.contains("linux") {
        // zig-built static archives may reference libm/libc symbols
        println!("cargo:rustc-link-lib=m");
    }
}

fn zig_target(rust_target: &str) -> String {
    let arch = rust_target.split('-').next().unwrap();
    let os = if rust_target.ends_with("apple-darwin") {
        "macos".to_string()
    } else if rust_target.ends_with("linux-musl") {
        "linux-musl".to_string()
    } else if rust_target.ends_with("linux-gnu") {
        "linux-gnu".to_string()
    } else {
        panic!("mmux-vt: unsupported target {rust_target}; set MMUX_GHOSTTY_VT_PREBUILT");
    };
    format!("{arch}-{os}")
}

fn zig_command() -> Command {
    if let Some(z) = env::var_os("ZIG") {
        return Command::new(z);
    }
    let mise_ok = Command::new("mise")
        .args(["exec", &format!("zig@{ZIG_VERSION}"), "--", "zig", "version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if mise_ok {
        let mut c = Command::new("mise");
        c.args(["exec", &format!("zig@{ZIG_VERSION}"), "--", "zig"]);
        c
    } else {
        Command::new("zig")
    }
}

/// Explicit `-Dversion-string` for Ghostty's build: without it, its build.zig runs `git describe
/// --exact-match --tags` from vendor/ghostty, which resolves to *this* repo, and panics ("tagged releases
/// must be in vX.Y.Z format matching build.zig") whenever the mmux commit being built carries a tag
/// such as v0.2.0. Ghostty's own version from build.zig.zon + the pinned rev keeps it fixed per pin.
fn ghostty_version(ghostty: &Path) -> String {
    let zon = std::fs::read_to_string(ghostty.join("build.zig.zon")).expect("vendor/ghostty/build.zig.zon");
    let ver = zon
        .lines()
        .find_map(|l| l.trim().strip_prefix(".version = \"")?.strip_suffix("\","))
        .expect("no .version in vendor/ghostty/build.zig.zon");
    let rev = std::fs::read_to_string(ghostty.join("MMUX_PINNED_REV")).unwrap_or_default();
    let rev: String = rev.trim().chars().take(7).collect();
    if rev.is_empty() { ver.to_string() } else { format!("{ver}+{rev}") }
}

fn build_with_zig(ghostty: &Path, rust_target: &str, prefix: &Path) {
    let zt = zig_target(rust_target);
    let mut cmd = zig_command();
    cmd.current_dir(ghostty).args([
        "build",
        "-Demit-lib-vt",
        "-Doptimize=ReleaseFast",
        &format!("-Dtarget={zt}"),
        &format!("-Dversion-string={}", ghostty_version(ghostty)),
        "-Demit-xcframework=false",
        "--prefix",
    ]);
    cmd.arg(prefix);
    // Cargo sets these for cc; they confuse zig's own toolchain detection.
    for v in ["CC", "CXX", "CFLAGS", "CXXFLAGS", "AR"] {
        cmd.env_remove(v);
    }
    eprintln!("mmux-vt: running {cmd:?}");
    let status = cmd.status().unwrap_or_else(|e| {
        panic!("mmux-vt: failed to run zig ({e}); install zig {ZIG_VERSION} (mise) or set ZIG / MMUX_GHOSTTY_VT_PREBUILT")
    });
    assert!(status.success(), "mmux-vt: zig build failed for {zt}");
}
