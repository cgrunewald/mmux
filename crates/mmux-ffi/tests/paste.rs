//! p04: the paste engine (harness/agents/CONTRACTS.md §10–§11).
//!
//! ```text
//!  live:    Core(Live) ── local host  = mmuxd A ($MMUX_SOCKET, own HOME)
//!                      └─ [hosts.beta] = mmuxd B (command connector `mmuxd bridge`, own HOME)
//!           panes run tests' pane.sh: bracketed paste on → `head -n1 | cat -v` → off → `cat -v`
//!           paste-image ─▶ B's paste dir (sha equal) · typed ESC[200~path ESC[201~, then raw paths
//!           local pane ─▶ the app HOME's paste dir, A's HOME untouched
//!  fixture: three-hosts.json, FakeDaemon (`MMUX_FAKE_FILES=0`, `MMUX_FAKE_PUT_DELAY_MS`)
//!           old daemon → error toast, no file.put, nothing typed · pane closed mid-upload → abort
//!           source changed mid-upload → commit refused, nothing typed · progress toast `toast.paste:<n>`
//! ```
//!
//! Tests share process env (HOME, MMUX_*): each takes [`ENV`] first.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::CoreMode;
use mmux_model::layout::PaneRef;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

static ENV: Mutex<()> = Mutex::new(());

/// The HOME the test process started with (only for the nested `cargo build`, which needs the toolchain config).
static ORIG_HOME: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    ORIG_HOME.get_or_init(|| std::env::var_os("HOME"));
    g
}

const T: Duration = Duration::from_secs(20);

fn manifest() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

fn sha_hex(b: &[u8]) -> String { Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect() }

/// `n` bytes that start like a PNG (deterministic noise after the signature).
fn png_bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    v
}

/// Process env every test starts from: temp HOME / caches / config, nothing real.
fn isolate(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    std::env::set_var("HOME", home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var("XDG_CACHE_HOME", home.join(".cache"));
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::remove_var("MMUX_FAKE_FILES");
    std::env::remove_var("MMUX_FAKE_PUT_DELAY_MS");
}

fn ctl(h: &H, cmd: &str, args: Value) -> Value { h.core.ctl(json!({"cmd": cmd, "args": args})) }

fn toasts(h: &H) -> Vec<Value> { view(h)["toasts"].as_array().cloned().unwrap_or_default() }

// ================================================================ fixture (FakeDaemon)

struct Fx {
    h: H,
    pane: PaneRef,
    host: String,
    d: mmux_core::conn::fake::FakeDaemon,
}

/// three-hosts fixture with the given fake-daemon env; the focused pane (a fake shell on a fake host).
fn fixture_with(env: &[(&str, &str)]) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    isolate(&dir.path().join("home"));
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    for (k, v) in env {
        std::env::set_var(k, v);
    }
    let h = start(CoreMode::fixture(fixture_path().display().to_string()).with_ctl(None, false), dir);
    let mut pane = None;
    until("a focused, attached pane", T, || {
        pane = h.core.with_state(|s| s.focused_pane());
        pane.is_some_and(|p| ctl(&h, "panes", json!({}))["result"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == mmux_ffi::core::pane_key(&p) && x["attached"] == true)))
    });
    let pane = pane.unwrap();
    let host = h.core.with_state(|s| s.host_name(pane.host_id));
    let d = h.core.fake_daemon(&host).expect("fixture host has a fake daemon");
    until("pane prompt", T, || String::from_utf8_lossy(&d.pane_history(pane.pane_id)).contains("$ "));
    for (k, _) in env {
        std::env::remove_var(k);
    }
    Fx { h, pane, host, d }
}

fn calls(d: &mmux_core::conn::fake::FakeDaemon, m: &str) -> Vec<Value> { d.svc.lock().unwrap().calls_to(m) }

fn file_calls(d: &mmux_core::conn::fake::FakeDaemon) -> usize { d.svc.lock().unwrap().calls.iter().filter(|(m, _)| m.starts_with("file.put")).count() }

fn history(f: &Fx) -> String { String::from_utf8_lossy(&f.d.pane_history(f.pane.pane_id)).into_owned() }

/// Old daemon (no `files` cap): an error toast that names the fix, no file.put, nothing typed.
#[test]
fn old_daemon_refuses_with_a_toast_and_types_nothing() {
    let _env = env_lock();
    let f = fixture_with(&[("MMUX_FAKE_FILES", "0")]);
    let img = f.h.dir.path().join("shot.png");
    std::fs::write(&img, png_bytes(4096, 1)).unwrap();
    let before = history(&f);
    let r = ctl(&f.h, "paste-image", json!({"file": img.display().to_string()}));
    let err = r["error"].as_str().unwrap_or_default().to_string();
    let want = format!("{}: mmuxd can't receive files · update with `mmux host test {}`", f.host, f.host);
    assert_eq!(err, want, "ctl reply: {r}");
    until("error toast", T, || toasts(&f.h).iter().any(|t| t["level"] == "error" && t["text"] == want.as_str()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(file_calls(&f.d), 0, "no file.put on an old daemon");
    assert_eq!(history(&f), before, "nothing typed");
    f.h.core.shutdown();
}

/// Upload through the fake: progress toast `toast.paste:<n>` with a percentage, chunks in
/// order, the file in the fake's paste dir with the same sha, the path typed; the same file
/// again → `have` (no chunks).
#[test]
fn fake_upload_shows_progress_and_dedupes() {
    let _env = env_lock();
    let f = fixture_with(&[("MMUX_FAKE_PUT_DELAY_MS", "150")]);
    let bytes = png_bytes(3 << 20, 2);
    let img = f.h.dir.path().join("Screen Shot.png");
    std::fs::write(&img, &bytes).unwrap();
    assert_eq!(ctl(&f.h, "paste-image", json!({"file": img.display().to_string(), "wait": false}))["result"]["started"], true);
    until("progress toast with a percentage", T, || {
        toasts(&f.h).iter().any(|t| t["key"].as_str().is_some_and(|k| k.starts_with("paste:")) && t["text"].as_str().is_some_and(|x| x.starts_with(&format!("Uploading 1 image to {} · ", f.host)) && x.ends_with('%')))
    });
    let found = ctl(&f.h, "find", json!({"query": "id:toast.paste:*"}));
    assert!(found["result"].as_array().is_some_and(|a| !a.is_empty()), "element toast.paste:<n>: {found}");
    until("commit", T, || !calls(&f.d, "file.put.commit").is_empty());
    let chunks = calls(&f.d, "file.put.chunk");
    let mut off = 0u64;
    for c in &chunks {
        assert_eq!(c["offset"].as_u64(), Some(off), "chunks in order");
        off += c["len"].as_u64().unwrap();
    }
    assert_eq!((chunks.len(), off), (12, 3 << 20), "3 MiB in 256 KiB chunks");
    let sha = sha_hex(&bytes);
    let path = f.d.paste_dir().join(format!("{}-ScreenShot.png", &sha[..8]));
    until("path typed", T, || history(&f).contains(&path.display().to_string()));
    assert_eq!(sha_hex(&std::fs::read(&path).unwrap()), sha);
    until("done toast", T, || toasts(&f.h).iter().any(|t| t["text"] == format!("Uploaded 1 image to {}", f.host)));

    // same file again: begin → have → commit, no bytes
    let r = ctl(&f.h, "paste-image", json!({"file": img.display().to_string(), "no_input": true}));
    assert_eq!(r["result"]["paths"], json!([path.display().to_string()]), "{r}");
    assert_eq!(r["result"]["sha256s"], json!([sha]));
    assert_eq!(r["result"]["bytes"], 3 << 20);
    assert_eq!(calls(&f.d, "file.put.chunk").len(), 12, "have → no chunks");
    assert_eq!(calls(&f.d, "file.put.commit").len(), 2);
    f.h.core.shutdown();
}

/// Pane closed mid-upload: `file.put.abort` goes out, no commit, nothing typed.
#[test]
fn pane_closed_mid_upload_aborts_and_types_nothing() {
    let _env = env_lock();
    let f = fixture_with(&[("MMUX_FAKE_PUT_DELAY_MS", "200")]);
    let img = f.h.dir.path().join("big.png");
    std::fs::write(&img, png_bytes(3 << 20, 3)).unwrap();
    let key = mmux_ffi::core::pane_key(&f.pane);
    let r = ctl(&f.h, "paste-image", json!({"file": img.display().to_string(), "pane": key, "wait": false}));
    assert_eq!(r["result"]["started"], true, "{r}");
    until("first chunk", T, || !calls(&f.d, "file.put.chunk").is_empty());
    f.h.core.command("pane close");
    until("abort", T, || !calls(&f.d, "file.put.abort").is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert!(calls(&f.d, "file.put.commit").is_empty(), "no commit after the pane closed");
    assert!(calls(&f.d, "file.put.chunk").len() < 12, "upload stopped early");
    until("the fake dropped the upload", T, || f.d.open_uploads() == 0);
    assert!(!history(&f).contains("big.png") && !history(&f).contains("mmux-fake-paste"), "nothing typed");
    until("cancel toast", T, || toasts(&f.h).iter().any(|t| t["level"] == "error" && t["text"] == "paste cancelled · the pane closed"));
    f.h.core.shutdown();
}

/// The source changes during the upload: commit refuses it (sha256 mismatch), the paste
/// fails with an error toast and nothing is typed (the path only goes in after commit).
#[test]
fn failed_commit_types_nothing() {
    let _env = env_lock();
    let f = fixture_with(&[("MMUX_FAKE_PUT_DELAY_MS", "150")]);
    let img = f.h.dir.path().join("moving.png");
    std::fs::write(&img, png_bytes(2 << 20, 4)).unwrap();
    let before = history(&f);
    let h2 = f.h.core.clone();
    let p = img.display().to_string();
    let t = std::thread::spawn(move || h2.ctl(json!({"cmd": "paste-image", "args": {"file": p}})));
    until("first chunk", T, || !calls(&f.d, "file.put.chunk").is_empty());
    std::fs::write(&img, png_bytes(2 << 20, 5)).unwrap(); // same size, other bytes
    let r = t.join().unwrap();
    let err = r["error"].as_str().unwrap_or_default();
    assert!(err.contains("sha256 mismatch"), "{r}");
    until("error toast", T, || toasts(&f.h).iter().any(|t| t["level"] == "error" && t["text"].as_str().is_some_and(|x| x.contains("sha256 mismatch"))));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(history(&f), before, "nothing typed on failure");
    f.h.core.shutdown();
}

// ================================================================ live (real mmuxd)

/// `target/debug/mmuxd` (built once).
fn mmuxd_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = manifest().join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut c = Command::new(cargo);
        if let Some(Some(h)) = ORIG_HOME.get() {
            c.env("HOME", h);
        }
        let st = c.args(["build", "-q", "-p", "mmuxd", "--bin", "mmuxd"]).current_dir(&root).status().expect("cargo build mmuxd");
        assert!(st.success(), "cargo build -p mmuxd failed");
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        target.join("debug/mmuxd").canonicalize().unwrap()
    })
    .clone()
}

/// A real `mmuxd serve` on a temp socket with its own HOME (its paste dir lives there).
struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
}

impl Daemon {
    fn start(root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmuxd_bin(), home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let child = clean(Command::new(mmuxd_bin()), &home)
            .args(["serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(home.join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "mmuxd {name} did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Daemon { home, sock, child }
    }

    /// This daemon's paste dir (CONTRACTS §10.1 under its HOME).
    fn paste_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Caches/mmux/paste")
        } else {
            self.home.join(".cache/mmux/paste")
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn clean(mut c: Command, home: &Path) -> Command {
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
            c.env_remove(k);
        }
    }
    c.env("HOME", home).env("SHELL", "/bin/sh");
    c
}

/// The panes' program: bracketed paste on until the first line (shown by `cat -v`), then off.
const PANE_SH: &str = "#!/bin/sh\nstty -echo\nprintf '\\033[?2004h'; echo READY-ON\nhead -n 1 | cat -v\nprintf '\\033[?2004l'; echo READY-OFF\nexec cat -v\n";

/// Pane text with soft wraps joined.
fn text(h: &H, key: &str) -> String { h.core.pane_text(key, 200).unwrap_or_default().replace('\n', "") }

/// `split right --host <host>` and the new pane's key once its program is ready.
fn new_pane(h: &H, host: &str, sh: &Path) -> String {
    let up = |h: &H| h.core.with_state(|s| s.hosts.values().any(|x| x.name == host && x.state == mmux_model::store::ConnState::Connected));
    let end = Instant::now() + T;
    while !up(h) {
        let hosts = h.core.with_state(|s| s.hosts.values().map(|x| format!("{}={:?}", x.name, x.state)).collect::<Vec<_>>());
        assert!(Instant::now() < end, "{host} never connected: {hosts:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let before: Vec<String> = h.core.with_state(|s| s.panes.keys().map(mmux_ffi::core::pane_key).collect());
    h.core.command(&format!("split right --host {host} --cmd {}", sh.display()));
    let mut key = String::new();
    until(&format!("pane on {host}"), T, || {
        let now: Vec<String> = h.core.with_state(|s| s.panes.keys().filter(|p| s.host_name(p.host_id) == host).map(mmux_ffi::core::pane_key).collect());
        match now.into_iter().find(|k| !before.contains(k)) {
            Some(k) => {
                key = k;
                true
            }
            None => false,
        }
    });
    until("READY-ON", T, || text(h, &key).contains("READY-ON"));
    key
}

/// Wait until pane `key` shows `needle` (wraps joined); the pane text on timeout.
fn until_text(h: &H, key: &str, needle: &str) {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if text(h, key).contains(needle) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("pane {key} never showed {needle:?}; it shows:\n{}", h.core.pane_text(key, 200).unwrap_or_default());
}

fn enter(h: &H, key: &str) {
    let r = ctl(h, "send-keys", json!({"pane": key, "keys": "<CR>"}));
    assert!(r["error"].is_null(), "send-keys: {r}");
}

/// A 3 MiB PNG lands on beta (mmuxd B) with the same sha under B's HOME; the pane gets
/// `ESC[200~<path>ESC[201~` with bracketed paste on, the raw paths when off (two files →
/// two paths); a local pane gets a local copy (no RPC: mmuxd A's HOME has no paste dir)
/// and its path, quoted (the app HOME has a space).
#[test]
fn live_paste_to_remote_and_local_panes() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mmp04").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let a = Daemon::start(&root, "a");
    let b = Daemon::start(&root, "b");
    let local = mmux_ffi::hosts::local_name();
    let app_home = root.join("app home");
    isolate(&app_home);
    std::env::set_var("MMUX_SOCKET", &a.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let pane_sh = root.join("pane.sh");
    std::fs::write(&pane_sh, PANE_SH).unwrap();
    std::fs::set_permissions(&pane_sh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let cfg_dir = root.join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.beta]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n",
            bin = mmuxd_bin().display(),
            sock = b.sock.display(),
            home = b.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);

    // remote: 3 MiB PNG to beta, bracketed
    let beta = new_pane(&h, "beta", &pane_sh);
    let big = png_bytes(3 << 20, 7);
    let img = root.join("shot.png");
    std::fs::write(&img, &big).unwrap();
    let r = ctl(&h, "paste-image", json!({"file": img.display().to_string(), "pane": beta}));
    let res = &r["result"];
    assert_eq!(res["host"], "beta", "{r}");
    let path = res["paths"][0].as_str().unwrap().to_string();
    let sha = sha_hex(&big);
    assert_eq!(res["sha256s"], json!([sha]));
    assert_eq!(res["bytes"], 3 << 20);
    assert!(Path::new(&path).starts_with(b.paste_dir().canonicalize().unwrap()) || Path::new(&path).starts_with(b.paste_dir()), "{path} under B's HOME");
    assert_eq!(sha_hex(&std::fs::read(&path).unwrap()), sha, "same sha on beta");
    enter(&h, &beta);
    until_text(&h, &beta, &format!("^[[200~{path} ^[[201~"));

    // bracketed off: two files → two raw paths
    until_text(&h, &beta, "READY-OFF");
    let (x, y) = (root.join("x.png"), root.join("y.png"));
    std::fs::write(&x, png_bytes(1000, 8)).unwrap();
    std::fs::write(&y, png_bytes(2000, 9)).unwrap();
    let r = ctl(&h, "paste-image", json!({"files": [x.display().to_string(), y.display().to_string()], "pane": beta}));
    let ps: Vec<String> = r["result"]["paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect();
    assert_eq!(ps.len(), 2, "{r}");
    enter(&h, &beta);
    let after_off = |h: &H| text(h, &beta).split("READY-OFF").nth(1).unwrap_or_default().to_string();
    until("two raw paths", T, || after_off(&h).contains(&format!("{} {}", ps[0], ps[1])));
    assert!(!after_off(&h).contains("200~"), "no brackets with mode 2004 off");

    // local pane: copied into the app's paste dir, no RPC, quoted path (space in HOME)
    let lp = new_pane(&h, &local, &pane_sh);
    let small = png_bytes(5000, 10);
    let simg = root.join("local.png");
    std::fs::write(&simg, &small).unwrap();
    let r = ctl(&h, "paste-image", json!({"file": simg.display().to_string(), "pane": lp}));
    assert_eq!(r["result"]["host"], local.as_str(), "{r}");
    let lpath = r["result"]["paths"][0].as_str().unwrap().to_string();
    let local_dir = if cfg!(target_os = "macos") { app_home.join("Library/Caches/mmux/paste") } else { app_home.join(".cache/mmux/paste") };
    let lsha = sha_hex(&small);
    assert_eq!(PathBuf::from(&lpath), local_dir.join(format!("{}-local.png", &lsha[..8])));
    assert_eq!(sha_hex(&std::fs::read(&lpath).unwrap()), lsha);
    assert!(!a.paste_dir().exists(), "local paste never reached mmuxd A");
    enter(&h, &lp);
    until_text(&h, &lp, &format!("^[[200~'{lpath}' ^[[201~"));
    h.core.shutdown();
}
