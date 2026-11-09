//! f43: `fake-claude` / `fake-codex` (crates/mmux-fakefleet/src/bin), built at most once per nextest
//! run, not once per test process.
//!
//! ```text
//!  fakes() ─▶ flock <target>/.f43-fakes.lock ─▶ stamp .f43-fakes-<NEXTEST_RUN_ID> exists? ─▶ done
//!                                             └▶ dep-info fresh? (no cargo) else ONE cargo build
//!          ─▶ each fake run once with --version (first-exec cost paid here, not inside a test)
//! ```
//!
//! Under nextest every test is a process; each used to run its own `cargo build -p mmux-fakefleet`,
//! and under load those queued on one cargo lock (~30 s serialized) and relinked the fakes while
//! other tests exec'd them. Same pattern as crates/mmux-ffi/tests/common (f48/f59). The fakes stay
//! in this target dir's profile dir (a separate target dir would rebuild mmux-fakefleet's whole
//! dependency graph); when they are fresh no cargo runs at all.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::Instant,
};

const BINS: [&str; 2] = ["fake-claude", "fake-codex"];

/// `(fake-claude, fake-codex)`, built and pre-run at most once per nextest run (once per process
/// under `cargo test`). `MMUX_TEST_REBUILD=1` always asks cargo.
pub fn fakes() -> &'static (PathBuf, PathBuf) {
    static F: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    F.get_or_init(|| {
        let exe = std::env::current_exe().unwrap(); // <target>/<profile>/deps/<test>-…
        let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let target = profile_dir.parent().unwrap().to_path_buf();
        build_once(&target, &profile_dir);
        let paths = (profile_dir.join(BINS[0]), profile_dir.join(BINS[1]));
        // pre-run: the first exec of a freshly linked binary can take seconds on macOS (assessment)
        for p in [&paths.0, &paths.1] {
            let st = Command::new(p).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            assert!(st.is_ok_and(|s| s.success()), "{} --version failed", p.display());
        }
        paths
    })
}

fn build_once(target: &Path, profile_dir: &Path) {
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join(".f43-fakes.lock")).unwrap();
    // SAFETY: a valid open fd; released when `lock` drops (end of this fn).
    assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0, "flock");
    let stamp = std::env::var("NEXTEST_RUN_ID").ok().map(|r| target.join(format!(".f43-fakes-{r}")));
    if stamp.as_ref().is_some_and(|s| s.exists()) {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let t = Instant::now();
    if fresh(&root, profile_dir) {
        eprintln!("f43: fakes in {} are newer than every source they were built from: no cargo", profile_dir.display());
    } else {
        cargo_build(&root, target, profile_dir);
        eprintln!("f43: built the fakes into {} in {:.1}s", profile_dir.display(), t.elapsed().as_secs_f64());
    }
    if let Some(s) = stamp {
        for e in std::fs::read_dir(target).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".f43-fakes-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        std::fs::write(s, "").unwrap();
    }
}

/// Both fakes exist and are newer than every file their dep-info names and every manifest.
fn fresh(root: &Path, out: &Path) -> bool {
    if std::env::var_os("MMUX_TEST_REBUILD").is_some() {
        return false;
    }
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut manifests = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
    for e in std::fs::read_dir(root.join("crates")).into_iter().flatten().flatten() {
        manifests.push(e.path().join("Cargo.toml"));
    }
    BINS.iter().all(|b| {
        let (Some(built), Ok(d)) = (mtime(&out.join(b)), std::fs::read_to_string(out.join(format!("{b}.d")))) else { return false };
        let Some((_, deps)) = d.lines().next().and_then(|l| l.split_once(": ")) else { return false };
        let deps = deps.replace("\\ ", "\0");
        let srcs: Vec<PathBuf> = deps.split(' ').filter(|x| !x.is_empty()).map(|x| PathBuf::from(x.replace('\0', " "))).collect();
        !srcs.is_empty() && srcs.iter().chain(manifests.iter()).all(|p| !p.exists() || mtime(p).is_some_and(|m| m <= built))
    })
}

fn cargo_build(root: &Path, target: &Path, profile_dir: &Path) {
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.args(["build", "-q", "-p", "mmux-fakefleet", "--bin", BINS[0], "--bin", BINS[1], "--target-dir"]).arg(target).current_dir(root);
    match profile_dir.file_name().and_then(|n| n.to_str()) {
        Some("debug") | None => {}
        Some("release") => {
            c.arg("--release");
        }
        Some(p) => {
            c.args(["--profile", p]);
        }
    }
    let st = c.status().expect("cargo build of the fakes");
    assert!(st.success(), "cargo build -p mmux-fakefleet --bin fake-claude --bin fake-codex failed");
}
