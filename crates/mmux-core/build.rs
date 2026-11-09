//! Embed the shipped mmuxd hashes (§16, review F5): read the manifest that
//! `scripts/dist.sh` writes (`<dist>/SHA256SUMS`, `shasum -a 256` format:
//! `<hex>  <triple>/mmux`, the single binary of R-SINGLE) and compile it into `EMBEDDED_HASHES`. Bootstrap
//! only installs a binary whose sha256 is in this table; hashes computed at
//! runtime from `$MMUX_DIST` are never trusted.
//!
//! Manifest lookup: `$MMUX_DIST_MANIFEST`, `$MMUX_DIST/SHA256SUMS`, else
//! `<workspace>/target/dist/SHA256SUMS`. A missing manifest gives an empty
//! table (bootstrap then refuses to install).

use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=MMUX_DIST_MANIFEST");
    println!("cargo:rerun-if-env-changed=MMUX_DIST");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let path = env::var_os("MMUX_DIST_MANIFEST")
        .map(PathBuf::from)
        .or_else(|| env::var_os("MMUX_DIST").map(|d| PathBuf::from(d).join("SHA256SUMS")))
        .unwrap_or_else(|| manifest_dir.join("../../target/dist/SHA256SUMS"));
    // Watch the dir, so a first dist.sh run (file created) rebuilds us. A rerun-if-changed path that does not
    // exist makes cargo rerun this script (and relink every dependent binary) on every build, so the default
    // staging dir is created empty when missing and only existing paths are watched.
    if let Some(dir) = path.parent() {
        if !dir.exists() && env::var_os("MMUX_DIST_MANIFEST").is_none() && env::var_os("MMUX_DIST").is_none() {
            let _ = fs::create_dir_all(dir);
        }
        if dir.exists() {
            println!("cargo:rerun-if-changed={}", dir.display());
        }
    }
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let mut out = String::from("/// (triple, sha256) of every `mmux` staged by scripts/dist.sh at build time.\npub const EMBEDDED_HASHES: &[(&str, &str)] = &[\n");
    let mut n = 0;
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(hex), Some(file)) = (it.next(), it.next()) else { continue };
        let file = file.trim_start_matches('*');
        let Some(triple) = file.strip_suffix("/mmux") else { continue };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) || triple.contains(['"', '\\']) {
            continue;
        }
        writeln!(out, "    ({triple:?}, {:?}),", hex.to_ascii_lowercase()).unwrap();
        n += 1;
    }
    out.push_str("];\n");
    writeln!(out, "/// Manifest the table was read from.\npub const EMBEDDED_MANIFEST: &str = {:?};", path.display().to_string()).unwrap();
    if n == 0 {
        println!("cargo:warning=mmux-core: no mmuxd hashes embedded ({} missing/empty); bootstrap will refuse to install. Run scripts/dist.sh first.", path.display());
    }
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("embedded_hashes.rs"), out).unwrap();
}
