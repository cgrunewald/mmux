//! Paste under real-use failure (tester sweep of CONTRACTS §10–§12): a live core, a real local mmuxd
//! ("mac") and a real remote mmuxd ("atlas", command connector `mmuxd bridge`, its HOME has a space).
//!
//! ```text
//!  stall   atlas mmuxd SIGSTOPped mid-upload ─▶ error toast within the call timeout (not 2×), nothing typed
//!  kill    atlas mmuxd SIGKILLed mid-upload  ─▶ error toast fast, nothing typed
//!  names   odd local names (spaces, unicode, quotes, `$`, newline, 300 B) ─▶ safe remote names, typed paths
//!          a POSIX shell / bash / zsh / fish reads back as the real file
//!  many    20 files at once, 0 B + 1 B + chunk-edge sizes, same file twice (dedupe) ─▶ one paste, right shas
//!  concur  two pastes into one pane at once, and into panes on two machines at once ─▶ all land, no mixing
//! ```
//!
//! Nothing real is touched: every HOME / cache / config is a temp dir; no pasteboard.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::CoreMode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

static ENV: Mutex<()> = Mutex::new(());
static ORIG_HOME: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    ORIG_HOME.get_or_init(|| std::env::var_os("HOME"));
    g
}

const T: Duration = Duration::from_secs(30);

fn manifest() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

fn sha_hex(b: &[u8]) -> String { Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect() }

fn ctl(h: &H, cmd: &str, args: Value) -> Value { h.core.ctl(json!({"cmd": cmd, "args": args})) }

fn toasts(h: &H) -> Vec<Value> { view(h)["toasts"].as_array().cloned().unwrap_or_default() }

fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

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

struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
}

impl Daemon {
    fn start(home: PathBuf) -> Daemon {
        let sock = home.join("d.sock");
        Daemon::start_at(home, sock)
    }

    /// `sock` outside `home` (a HOME with quotes can't go in the connector's quoted socket path).
    fn start_at(home: PathBuf, sock: PathBuf) -> Daemon {
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let _ = std::os::unix::fs::symlink(mmuxd_bin(), home.join(".local/bin/mmuxd"));
        let mut c = Command::new(mmuxd_bin());
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
                c.env_remove(k);
            }
        }
        let child = c
            .env("MMUX_LOG", "trace")
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .args(["serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::OpenOptions::new().create(true).append(true).open(home.join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "mmuxd in {} did not start", home.display());
            std::thread::sleep(Duration::from_millis(50));
        }
        Daemon { home, sock, child }
    }

    fn paste_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Caches/mmux/paste")
        } else {
            self.home.join(".cache/mmux/paste")
        }
    }

    fn signal(&self, sig: &str) { assert!(Command::new("kill").args([sig, &self.child.id().to_string()]).status().unwrap().success()) }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-CONT", &self.child.id().to_string()]).status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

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

struct Rig {
    h: H,
    _mac: Daemon,
    atlas: Daemon,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

fn rig(prefix: &str, extra: &str) -> Rig {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let mac = Daemon::start(root.join("mac"));
    let atlas = Daemon::start(root.join("atlas home"));
    isolate(&root.join("app"));
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let cfg = root.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.atlas]\nconnect = \"atlas\"\n\n[connectors.atlas]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n{extra}",
            bin = mmuxd_bin().display(),
            sock = atlas.sock.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1600.0, 900.0, 7.5, 18.0, 2.0);
    Rig { h, _mac: mac, atlas, root, _dir: dir }
}

fn text(h: &H, key: &str) -> String { h.core.pane_text(key, 400).unwrap_or_default().replace('\n', "") }

fn wait_connected(h: &H, host: &str) {
    let end = Instant::now() + T;
    while !h.core.with_state(|s| s.hosts.values().any(|x| x.name == host && x.state == mmux_model::store::ConnState::Connected)) {
        let hosts = h.core.with_state(|s| s.hosts.values().map(|x| format!("{}={:?}", x.name, x.state)).collect::<Vec<_>>());
        assert!(Instant::now() < end, "{host} never connected: {hosts:?} toasts {:?} state {}", toasts(h), ctl(h, "state", json!({"path": format!("hosts.{host}")})));
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn new_pane(h: &H, host: &str, sh: &Path, ready: &str) -> String {
    wait_connected(h, host);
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
    until_text(h, &key, ready);
    key
}

fn until_text(h: &H, key: &str, needle: &str) {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if text(h, key).contains(needle) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("pane {key} never showed {needle:?}; it shows:\n{}", h.core.pane_text(key, 400).unwrap_or_default());
}

fn write_exec(p: &Path, body: &str) {
    std::fs::write(p, body).unwrap();
    std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A pane that echoes what it gets (`cat`, tty echo off so each byte shows once, raw so nothing is
/// line-edited away): `READY` then whatever is typed.
fn cat_pane(root: &Path) -> PathBuf {
    let sh = root.join("cat-pane.sh");
    write_exec(&sh, "#!/bin/sh\nstty -icanon -echo\necho READY\nexec cat\n");
    sh
}

fn parts(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".part")).collect()).unwrap_or_default()
}

/// Wait for an atlas `.part` file with ≥ `min` bytes (an upload in progress).
fn upload_in_flight(dir: &Path, min: u64) {
    until("an upload in flight on atlas", T, || {
        std::fs::read_dir(dir).map(|r| r.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".part") && e.metadata().is_ok_and(|m| m.len() >= min))).unwrap_or(false)
    });
}

fn error_toast(h: &H) -> Option<String> { toasts(h).iter().find(|t| t["level"] == "error").and_then(|t| t["text"].as_str().map(String::from)) }

// ================================================================ failure

/// atlas's mmuxd freezes (SIGSTOP: a hung host, a stalled link) mid-upload: the paste fails with an
/// error toast within one call timeout (30 s) plus a little, not after waiting a second timeout for an
/// abort that can't be answered; nothing is typed. After it thaws, no partial is left on atlas.
#[test]
fn stalled_host_mid_upload_fails_within_one_timeout() {
    let _env = env_lock();
    let r = rig("mmph-s", "");
    let h = &r.h;
    let p = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let big = r.root.join("big.bin");
    std::fs::write(&big, noise(60 << 20, 1)).unwrap();
    let before = text(h, &p);
    let core = h.core.clone();
    let (pk, bf) = (p.clone(), big.display().to_string());
    let t = std::thread::spawn(move || core.ctl(json!({"cmd": "paste-image", "args": {"file": bf, "pane": pk}})));
    upload_in_flight(&r.atlas.paste_dir(), 1 << 20);
    r.atlas.signal("-STOP");
    let t0 = Instant::now();
    until("the paste fails", Duration::from_secs(90), || t.is_finished());
    let waited = t0.elapsed();
    let res = t.join().unwrap();
    println!("stall: failed after {waited:?}: {res}; toast {:?}", error_toast(h));
    assert!(res["error"].is_string(), "{res}");
    assert!(error_toast(h).is_some(), "an error toast: {:?}", toasts(h));
    assert!(waited < Duration::from_secs(40), "error after {waited:?}: one 30 s call timeout, not two");
    r.atlas.signal("-CONT");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(text(h, &p), before, "nothing typed");
    until("no partial on atlas", Duration::from_secs(10), || parts(&r.atlas.paste_dir()).is_empty());
    h.core.shutdown();
}

/// atlas's mmuxd is killed mid-upload: error toast "paste failed · lost connection to atlas" within a
/// few seconds, nothing typed.
#[test]
fn killed_host_mid_upload_fails_fast() {
    let _env = env_lock();
    let r = rig("mmph-k", "");
    let h = &r.h;
    let p = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let big = r.root.join("big.bin");
    std::fs::write(&big, noise(60 << 20, 2)).unwrap();
    let before = text(h, &p);
    let core = h.core.clone();
    let (pk, bf) = (p.clone(), big.display().to_string());
    let t = std::thread::spawn(move || core.ctl(json!({"cmd": "paste-image", "args": {"file": bf, "pane": pk}})));
    upload_in_flight(&r.atlas.paste_dir(), 1 << 20);
    r.atlas.signal("-KILL");
    let t0 = Instant::now();
    until("the paste fails", Duration::from_secs(90), || t.is_finished());
    let waited = t0.elapsed();
    let res = t.join().unwrap();
    println!("kill: failed after {waited:?}: {res}; toast {:?}", error_toast(h));
    assert!(res["error"].is_string(), "{res}");
    assert!(error_toast(h).is_some(), "an error toast: {:?}", toasts(h));
    assert!(waited < Duration::from_secs(5), "error after {waited:?}");
    // said plainly, not the transport's words ("file.put.chunk: connection closed: write: io: Broken pipe")
    assert_eq!(error_toast(h).as_deref(), Some("paste failed · lost connection to atlas"), "{res}");
    assert_eq!(text(h, &p), before, "nothing typed");
    h.core.shutdown();
}

// ================================================================ names, paths, shells

/// POSIX single-quote `s` for the connector config.
fn shq(s: &str) -> String { format!("'{}'", s.replace('\'', r"'\''")) }

/// A second remote, "odd", whose HOME has a space, quotes, `$`, a backtick, a backslash and unicode.
/// Files with hostile local names are pasted after `shasum -a 256 ` in interactive bash, zsh and fish
/// panes there (each turns on bracketed paste itself), then Enter: each shell must read the typed path
/// back as the real file (its sha shows; no "No such file").
#[test]
fn odd_home_and_names_read_back_in_bash_zsh_fish() {
    let _env = env_lock();
    let pre = tempfile::Builder::new().prefix("mmph-q").tempdir_in("/tmp").unwrap();
    let odd_home = pre.path().join("we'ird $HOME `x` \\n \\'q ü");
    let odd = Daemon::start_at(odd_home.clone(), pre.path().join("odd.sock"));
    let extra = format!(
        "\n[hosts.odd]\nconnect = \"odd\"\n\n[connectors.odd]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = {exec:?}\n",
        bin = mmuxd_bin().display(),
        sock = odd.sock.display(),
        exec = format!("HOME={} sh -c {{cmd}}", shq(&odd_home.display().to_string())),
    );
    let r = rig("mmph-q", &extra);
    let h = &r.h;
    let names = [
        "Screen Shot 2026-12-05 at 9.41.03 AM.png",
        "スクリーンショット.png",
        "it's \"quoted\" $(rm -rf ~) `x`.png",
        "line\nbreak.png",
        "-rf --no-preserve-root.png",
        "..",
        ".bashrc",
        &format!("{}.png", "long".repeat(60)),
    ];
    let mut files = vec![];
    for (i, n) in names.iter().enumerate() {
        // a dropped file with that name (ctl paste-image takes the name from the path)
        let d = r.root.join(format!("drop{i}"));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(if *n == ".." { "...." } else { n });
        let data = noise(1000 + i, 40 + i as u64);
        std::fs::write(&p, &data).unwrap();
        files.push((p, n.to_string(), sha_hex(&data)));
    }
    let shells: [(&str, &str); 3] = [
        ("bash", "exec /opt/homebrew/bin/bash --norc --noprofile -i"),
        ("zsh", "exec /bin/zsh -f -i"),
        ("fish", "exec /opt/homebrew/bin/fish --no-config -i"),
    ];
    for (sh_name, exec) in shells {
        if !Path::new(exec.split_whitespace().nth(1).unwrap()).exists() {
            println!("names: SKIP {sh_name} (not installed)");
            continue;
        }
        let sh = r.root.join(format!("{sh_name}.sh"));
        write_exec(&sh, &format!("#!/bin/sh\nexport PS1='$ ' TERM=xterm-256color\necho READY\n{exec}\n"));
        let p = new_pane(h, "odd", &sh, "READY");
        std::thread::sleep(Duration::from_millis(500));
        for (f, name, sha) in &files {
            h.core.paste(Some(&p), "shasum -a 256 ").unwrap();
            let res = ctl(h, "paste-image", json!({"file": f.display().to_string(), "pane": p}));
            let rp = res["result"]["paths"][0].as_str().unwrap_or_else(|| panic!("{sh_name} {name:?}: {res}")).to_string();
            assert!(rp.starts_with(&odd_home.display().to_string()), "{rp}");
            let base = Path::new(&rp).file_name().unwrap().to_string_lossy().into_owned();
            assert!(base.len() <= 64 + 9 && base.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)), "{name:?} → {base:?}");
            assert!(!base[9..].starts_with(['.', '-']), "{base}");
            std::thread::sleep(Duration::from_millis(200));
            ctl(h, "send-keys", json!({"pane": p, "keys": "<CR>"}));
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let t = text(h, &p);
                if t.contains(sha.as_str()) {
                    break;
                }
                assert!(Instant::now() < end && !t.contains("No such file"), "{sh_name}: {name:?} → {rp:?} not read back:\n{}", h.core.pane_text(&p, 400).unwrap_or_default());
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        println!("names: {sh_name} read back all {} paths under {:?}", files.len(), odd_home);
        ctl(h, "send-keys", json!({"pane": p, "keys": "exit<CR>"}));
    }
    h.core.shutdown();
    drop(odd);
}

// ================================================================ sizes, counts, dedupe, concurrency

/// 20 files in one paste (0 B, 1 B, chunk − 1, chunk, chunk + 1, 4 MiB, …, and the same file twice):
/// every one lands with its sha, ONE typed line lists all 20 in order; pasted again → same paths, no bytes.
/// Exactly MAX_FILE goes up; MAX_FILE + 1 and 100 MiB are refused before any byte, with a toast.
#[test]
fn twenty_files_edges_dedupe_and_limits() {
    let _env = env_lock();
    let r = rig("mmph-n", "");
    let h = &r.h;
    let p = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let ch = 256 * 1024usize;
    let sizes = [0usize, 1, ch - 1, ch, ch + 1, 4 << 20, 2 * ch, 3 * ch + 7, 17, 100, 1000, 5000, 70_000, 300_000, 600_000, 1 << 20, 9, 10, 11];
    let mut files = vec![];
    for (i, n) in sizes.iter().enumerate() {
        let f = r.root.join(format!("f{i:02}.png"));
        std::fs::write(&f, noise(*n, 100 + i as u64)).unwrap();
        files.push(f);
    }
    files.push(files[5].clone()); // the 4 MiB one again, in the same paste
    let args: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    let t0 = Instant::now();
    let res = ctl(h, "paste-image", json!({"files": args, "pane": p}));
    let paths: Vec<String> = res["result"]["paths"].as_array().unwrap_or_else(|| panic!("{res}")).iter().map(|x| x.as_str().unwrap().to_string()).collect();
    println!("many: 20 files ({} bytes) in {:?}", res["result"]["bytes"], t0.elapsed());
    assert_eq!(paths.len(), 20);
    for (f, rp) in files.iter().zip(&paths) {
        assert_eq!(sha_hex(&std::fs::read(rp).unwrap()), sha_hex(&std::fs::read(f).unwrap()), "{rp}");
    }
    assert_eq!(paths[5], paths[19], "same file twice → same path");
    let line = paths.iter().map(|x| format!("'{}'", x)).collect::<Vec<_>>().join(" ");
    until_text(h, &p, &line);
    // again: same paths (dedupe by sha), nothing new in the dir
    let n_before = std::fs::read_dir(r.atlas.paste_dir()).unwrap().count();
    let again = ctl(h, "paste-image", json!({"files": args, "pane": p, "no_input": true}));
    assert_eq!(again["result"]["paths"], json!(paths));
    assert_eq!(std::fs::read_dir(r.atlas.paste_dir()).unwrap().count(), n_before);
    assert!(parts(&r.atlas.paste_dir()).is_empty());

    // limits
    let max = r.root.join("max.png");
    std::fs::write(&max, noise(64 << 20, 7)).unwrap();
    let ok = ctl(h, "paste-image", json!({"file": max.display().to_string(), "pane": p, "no_input": true}));
    assert_eq!(ok["result"]["bytes"], 64u64 << 20, "{ok}");
    for (name, n) in [("over.png", (64usize << 20) + 1), ("huge.mov", 100 << 20)] {
        let f = r.root.join(name);
        std::fs::write(&f, vec![1u8; n]).unwrap();
        let before = text(h, &p);
        let e = ctl(h, "paste-image", json!({"file": f.display().to_string(), "pane": p}));
        let msg = e["error"].as_str().unwrap_or_else(|| panic!("{name}: {e}")).to_string();
        assert!(msg.contains("too large") && msg.contains("64 MiB"), "{msg}");
        until("toast", T, || toasts(h).iter().any(|t| t["level"] == "error" && t["text"] == msg.as_str()));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(text(h, &p), before, "nothing typed");
    }
    assert!(parts(&r.atlas.paste_dir()).is_empty());
    h.core.shutdown();
}

/// Two pastes into one pane at once, and one into a pane on another machine at the same time: all
/// land; each paste's paths arrive as one unbroken typed line (no interleaving).
#[test]
fn concurrent_pastes_same_pane_and_two_machines() {
    let _env = env_lock();
    let r = rig("mmph-c", "");
    let h = &r.h;
    let a = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let local = mmux_ffi::hosts::local_name();
    let m = new_pane(h, &local, &cat_pane(&r.root), "READY");
    let mk = |i: u64, n: usize| {
        let f = r.root.join(format!("c{i}.png"));
        std::fs::write(&f, noise(n, 300 + i)).unwrap();
        f.display().to_string()
    };
    let jobs = [(a.clone(), vec![mk(1, 20 << 20), mk(2, 1000)]), (a.clone(), vec![mk(3, 18 << 20), mk(4, 2000)]), (m.clone(), vec![mk(5, 30 << 20)])];
    let ts: Vec<_> = jobs
        .iter()
        .map(|(pane, fs)| {
            let core = h.core.clone();
            let (pane, fs) = (pane.clone(), fs.clone());
            std::thread::spawn(move || core.ctl(json!({"cmd": "paste-image", "args": {"files": fs, "pane": pane}})))
        })
        .collect();
    let res: Vec<Value> = ts.into_iter().map(|t| t.join().unwrap()).collect();
    for (r_, (pane, fs)) in res.iter().zip(&jobs) {
        let paths: Vec<String> = r_["result"]["paths"].as_array().unwrap_or_else(|| panic!("{r_}")).iter().map(|x| x.as_str().unwrap().to_string()).collect();
        for (f, p) in fs.iter().zip(&paths) {
            assert_eq!(sha_hex(&std::fs::read(p).unwrap()), sha_hex(&std::fs::read(f).unwrap()));
        }
        let quoted = |p: &String| if p.contains(' ') { format!("'{p}'") } else { p.clone() };
        until_text(h, pane, &paths.iter().map(quoted).collect::<Vec<_>>().join(" "));
    }
    assert!(parts(&r.atlas.paste_dir()).is_empty());
    h.core.shutdown();
}

// ================================================================ real Linux remotes over ssh

/// `MMUX_PASTE_SSH=<ssh_config>` and `MMUX_PASTE_SSH_HOSTS=pz-arm,pz-x86` (aarch64, x86_64 behind a
/// ProxyJump; `mmux` installed as ~/.local/bin/mmuxd; each has `/opt/pz/<shell>.sh`). Real ssh connector,
/// the host's own login shell in the pane: `sha256sum ` + paste + Enter prints the Mac file's sha.
#[test]
fn linux_ssh_remotes_paste_into_login_shells() {
    let _env = env_lock();
    let (Some(cfg), Some(hosts)) = (std::env::var("MMUX_PASTE_SSH").ok(), std::env::var("MMUX_PASTE_SSH_HOSTS").ok()) else {
        println!("ssh: SKIP (set MMUX_PASTE_SSH and MMUX_PASTE_SSH_HOSTS)");
        return;
    };
    let hosts: Vec<String> = hosts.split(',').map(String::from).collect();
    let extra: String = hosts.iter().map(|h| format!("\n[hosts.{h}]\nssh_args = [\"-F\", \"{cfg}\"]\n")).collect();
    let r = rig("mmph-l", &extra);
    let h = &r.h;
    let img = r.root.join("Screen Shot 2026-12-05 at 9.41.03 AM.png");
    let data = noise(5 << 20, 77);
    std::fs::write(&img, &data).unwrap();
    let want = sha_hex(&data);
    for host in &hosts {
        let shell = std::env::var(format!("MMUX_PASTE_SSH_SHELL_{}", host.replace('-', "_"))).unwrap_or_else(|_| "login".into());
        let p = new_pane(h, host, Path::new(&format!("/opt/pz/{shell}.sh")), "READY");
        std::thread::sleep(Duration::from_millis(800));
        h.core.paste(Some(&p), "sha256sum ").unwrap();
        let t0 = Instant::now();
        let res = ctl(h, "paste-image", json!({"file": img.display().to_string(), "pane": p}));
        let rp = res["result"]["paths"][0].as_str().unwrap_or_else(|| panic!("{host}: {res}")).to_string();
        let took = t0.elapsed();
        std::thread::sleep(Duration::from_millis(300));
        ctl(h, "send-keys", json!({"pane": p, "keys": "<CR>"}));
        let end = Instant::now() + T;
        while !text(h, &p).contains(&want) {
            assert!(Instant::now() < end, "{host}: sha not shown:\n{}", h.core.pane_text(&p, 400).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("ssh: {host} ({shell}): 5 MiB → {rp} in {took:?}; sha256sum in the pane matches");
    }
    h.core.shutdown();
}

fn docker(args: &[&str]) -> (bool, String) {
    let o = Command::new("docker").args(args).output().expect("docker");
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

/// Paste `f` into `pane` expecting a failure: Err + an error toast with `want` (any of), nothing typed.
fn paste_fails(h: &H, pane: &str, f: &Path, want: &[&str], within: Duration) -> String {
    let before = text(h, pane);
    let t0 = Instant::now();
    let res = ctl(h, "paste-image", json!({"file": f.display().to_string(), "pane": pane}));
    let took = t0.elapsed();
    let e = res["error"].as_str().unwrap_or_else(|| panic!("expected a failure: {res}")).to_string();
    assert!(want.iter().any(|w| e.contains(w)), "{e}");
    assert!(took < within, "failed after {took:?}: {e}");
    until("error toast", T, || toasts(h).iter().any(|t| t["level"] == "error" && t["text"] == e.as_str()));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(text(h, pane), before, "nothing typed");
    e
}

/// Remote failures on real Linux hosts over ssh (`MMUX_PASTE_SSH`, docker containers):
/// 1. `MMUX_PASTE_FULL=<host>:<container>`: ~/.cache is a 3 MiB tmpfs → a 5 MiB paste fails "No space
///    left", no partial left; then the paste dir owned by root → refused; restored → works.
/// 2. `MMUX_PASTE_CUT=<host>:<container>`: iptables DROP on tcp/22 mid-upload (e2e-netcut.sh drop) →
///    error toast within ~one call timeout, nothing typed; after the link is back the partial is gone.
#[test]
fn linux_ssh_failures_disk_full_foreign_dir_netcut() {
    let _env = env_lock();
    let Some(cfg) = std::env::var("MMUX_PASTE_SSH").ok() else {
        println!("linux-fail: SKIP (set MMUX_PASTE_SSH)");
        return;
    };
    let split = |v: &str| v.split_once(':').map(|(a, b)| (a.to_string(), b.to_string()));
    let full = std::env::var("MMUX_PASTE_FULL").ok().and_then(|v| split(&v));
    let cut = std::env::var("MMUX_PASTE_CUT").ok().and_then(|v| split(&v));
    let mut extra = String::new();
    for (host, _) in full.iter().chain(cut.iter()) {
        extra += &format!("\n[hosts.{host}]\nssh_args = [\"-F\", \"{cfg}\", \"-o\", \"ServerAliveInterval=2\", \"-o\", \"ServerAliveCountMax=2\"]\n");
    }
    let r = rig("mmph-f", &extra);
    let h = &r.h;
    if let Some((host, ctr)) = &full {
        let p = new_pane(h, host, Path::new("/opt/pz/login.sh"), "READY");
        let dir = "/home/dev/.cache/mmux/paste";
        let big = r.root.join("big.png");
        std::fs::write(&big, noise(5 << 20, 91)).unwrap();
        let e = paste_fails(h, &p, &big, &["No space left", "os error 28"], Duration::from_secs(20));
        println!("linux-fail: disk full → {e:?}");
        let (_, ls) = docker(&["exec", ctr, "sh", "-c", &format!("ls -la {dir}; df -k /home/dev/.cache")]);
        assert!(!ls.contains(".part"), "partial left: {ls}");
        // the paste dir owned by root (a "read-only" dir for dev)
        let small = r.root.join("small.png");
        std::fs::write(&small, noise(1000, 92)).unwrap();
        docker(&["exec", ctr, "sh", "-c", &format!("chown root:root {dir} && chmod 755 {dir}")]);
        let e = paste_fails(h, &p, &small, &["paste dir", "Permission denied", "not permitted", "private"], Duration::from_secs(20));
        println!("linux-fail: paste dir owned by root → {e:?}");
        docker(&["exec", ctr, "sh", "-c", &format!("chown dev:dev {dir}")]);
        let ok = ctl(h, "paste-image", json!({"file": small.display().to_string(), "pane": p, "no_input": true}));
        assert!(ok["result"]["paths"][0].is_string(), "after the fix: {ok}");
        let (_, st) = docker(&["exec", ctr, "stat", "-c", "%a %U", dir]);
        assert_eq!(st.trim(), "700 dev", "dir made private again");
        println!("linux-fail: dir back to dev → works, mode {}", st.trim());
    }
    if let Some((host, ctr)) = &cut {
        let p = new_pane(h, host, Path::new("/opt/pz/login.sh"), "READY");
        // no stale partials from earlier runs: the waits below count them
        docker(&["exec", ctr, "sh", "-c", "rm -f /home/*/.cache/mmux/paste/.*.part"]);
        let big = r.root.join("cut.png");
        std::fs::write(&big, noise(60 << 20, 93)).unwrap();
        let before = text(h, &p);
        let core = h.core.clone();
        let (pk, bf) = (p.clone(), big.display().to_string());
        let t = std::thread::spawn(move || core.ctl(json!({"cmd": "paste-image", "args": {"file": bf, "pane": pk}})));
        // wait until bytes are flowing, then cut
        until("bytes on the wire", T, || {
            let (_, o) = docker(&["exec", ctr, "sh", "-c", "ls -la /home/*/.cache/mmux/paste/ 2>/dev/null | grep -c part || true"]);
            o.trim() != "0"
        });
        let (ok, o) = docker(&["exec", ctr, "sh", "-c", "iptables -I INPUT -p tcp --dport 22 -j DROP && iptables -I OUTPUT -p tcp --sport 22 -j DROP"]);
        assert!(ok, "netcut: {o}");
        let t0 = Instant::now();
        until("the paste fails", Duration::from_secs(120), || t.is_finished());
        let took = t0.elapsed();
        let res = t.join().unwrap();
        let restore = docker(&["exec", ctr, "sh", "-c", "while iptables -D INPUT -p tcp --dport 22 -j DROP 2>/dev/null; do :; done; while iptables -D OUTPUT -p tcp --sport 22 -j DROP 2>/dev/null; do :; done"]);
        println!("linux-fail: netcut mid-upload → {took:?}: {res}");
        assert!(restore.0);
        let e = res["error"].as_str().unwrap_or_else(|| panic!("{res}")).to_string();
        assert!(took < Duration::from_secs(40), "error after {took:?}");
        assert!(toasts(h).iter().any(|t| t["level"] == "error" && t["text"] == e.as_str()), "{:?}", toasts(h));
        assert_eq!(text(h, &p), before, "nothing typed");
        until("partial gone on the host", Duration::from_secs(90), || {
            let (_, o) = docker(&["exec", ctr, "sh", "-c", "ls -a /home/*/.cache/mmux/paste/ 2>/dev/null | grep -c part || true"]);
            o.trim() == "0"
        });
        println!("linux-fail: partial gone after {:?}", t0.elapsed());
    }
    h.core.shutdown();
}

/// `MMUX_PASTE_OLD=<host>`: a Linux host running mmuxd built from e027aea (before the paste track, no
/// `files` cap), over ssh: refused with the "update" toast, no upload, nothing typed; text ⌘V still works.
#[test]
fn linux_old_daemon_refuses_cleanly() {
    let _env = env_lock();
    let (Some(cfg), Some(host)) = (std::env::var("MMUX_PASTE_SSH").ok(), std::env::var("MMUX_PASTE_OLD").ok()) else {
        println!("old: SKIP (set MMUX_PASTE_SSH and MMUX_PASTE_OLD)");
        return;
    };
    let r = rig("mmph-o", &format!("\n[hosts.{host}]\nssh_args = [\"-F\", \"{cfg}\"]\n"));
    let h = &r.h;
    let p = new_pane(h, &host, Path::new("/opt/pz/login.sh"), "READY");
    std::thread::sleep(Duration::from_millis(500));
    let f = r.root.join("shot.png");
    std::fs::write(&f, noise(3000, 5)).unwrap();
    let want = format!("{host}: mmuxd can't receive files · update with `mmux host test {host}`");
    let e = paste_fails(h, &p, &f, &[&want], Duration::from_secs(15));
    assert_eq!(e, want);
    h.core.paste(Some(&p), "echo text-still-pastes").unwrap();
    until_text(h, &p, "echo text-still-pastes");
    println!("old: {host} → {e:?}; text paste still works");
    h.core.shutdown();
}

// ================================================================ clipboard bridge on real Linux

struct Board(Vec<u8>);
impl mmux_ffi::clip::PasteboardSource for Board {
    fn image_png(&self) -> Option<Vec<u8>> { Some(self.0.clone()) }
    fn types(&self) -> Vec<String> { vec!["image/png".into()] }
}

/// Run `cmd` in a clip pane (it prints `RC=<rc> SHA=<sha of stdout>`), return that line.
fn clip_run(h: &H, p: &str, n: &mut u32, cmd: &str, ctrl_v: bool) -> String {
    *n += 1;
    if ctrl_v {
        ctl(h, "send-keys", json!({"pane": p, "keys": "<C-v>"}));
    }
    h.core.paste(Some(p), &format!("{n} {cmd}")).unwrap();
    ctl(h, "send-keys", json!({"pane": p, "keys": "<CR>"}));
    let tag = format!("OUT{n} ");
    let end = Instant::now() + T;
    loop {
        let t = h.core.pane_text(p, 400).unwrap_or_default();
        if let Some(l) = t.lines().find(|l| l.starts_with(&tag)) {
            return l[tag.len()..].to_string();
        }
        assert!(Instant::now() < end, "no {tag}:\n{t}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// `MMUX_PASTE_CLIP=<host>:<container>` (xclip, wl-paste and Xvfb installed) and optionally
/// `MMUX_PASTE_CLIP_BARE=<host>` (no real xclip). Over ssh, real shim, real Linux mmuxd:
/// 1. a Linux desktop clipboard (Xvfb + xclip owner, DISPLAY in the pane) with the bridge OFF (default):
///    `xclip -selection clipboard -t image/png -o` gets the Linux image (the shim must not swallow it)
/// 2. bridge on, no Ctrl+V: never the Mac image
/// 3. bridge on, Ctrl+V: the Mac image (xclip and wl-paste), TARGETS / --list-types list image/png
/// 4. a second read within 2 s after one Ctrl+V: not the Mac image (rate limit)
/// 5. another pane polling xclip while Ctrl+V goes to the first: never the Mac image
/// 6. bare host: Ctrl+V → Mac image; no Ctrl+V → exit 1, nothing on stdout
///
/// No PNG bytes in the remote mmuxd log.
#[test]
fn linux_clipboard_bridge_real_xclip_and_gating() {
    let _env = env_lock();
    let (Some(cfg), Some((host, ctr))) = (std::env::var("MMUX_PASTE_SSH").ok(), std::env::var("MMUX_PASTE_CLIP").ok().and_then(|v| v.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())))) else {
        println!("clip: SKIP (set MMUX_PASTE_SSH and MMUX_PASTE_CLIP)");
        return;
    };
    let bare = std::env::var("MMUX_PASTE_CLIP_BARE").ok();
    let mac = noise(4000, 61);
    let mac_sha = sha_hex(&mac)[..16].to_string();
    mmux_ffi::clip::set_provider(Some(std::sync::Arc::new(Board(mac.clone()))));
    // the Linux desktop clipboard: Xvfb :77 and an xclip owner holding a different image
    let linux = noise(3000, 62);
    let linux_sha = sha_hex(&linux)[..16].to_string();
    let tmp = r"/tmp/pz-linux.png";
    let mut c = Command::new("docker").args(["exec", "-i", &ctr, "sh", "-c", &format!("cat > {tmp}")]).stdin(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), &linux).unwrap();
    drop(c.stdin.take());
    c.wait().unwrap();
    docker(&["exec", "-u", "dev", "-d", &ctr, "sh", "-c", "pkill Xvfb; Xvfb :77 >/dev/null 2>&1"]);
    std::thread::sleep(Duration::from_millis(800));
    let (ok, o) = docker(&["exec", "-u", "dev", &ctr, "sh", "-c", &format!("DISPLAY=:77 xclip -selection clipboard -t image/png -i {tmp} && DISPLAY=:77 /usr/bin/xclip -selection clipboard -t image/png -o | sha256sum")]);
    assert!(ok && o.contains(&linux_sha), "Linux clipboard set up: {o}");
    let script = "#!/bin/sh\nexport DISPLAY=:77\necho CLIP-READY\nwhile read n cmd; do sh -c \"$cmd\" > /tmp/clip.out.$$ 2>/dev/null; rc=$?; echo \"OUT$n RC=$rc SHA=$(sha256sum < /tmp/clip.out.$$ | cut -c1-16) PNG=$(grep -c image/png /tmp/clip.out.$$)\"; done\n";
    let mut c = Command::new("docker").args(["exec", "-i", &ctr, "sh", "-c", "cat > /opt/pz/clip.sh && chmod 755 /opt/pz/clip.sh"]).stdin(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(c.stdin.take());
    c.wait().unwrap();
    let mut extra = format!("\n[hosts.{host}]\nssh_args = [\"-F\", \"{cfg}\"]\n");
    if let Some(b) = &bare {
        extra += &format!("\n[hosts.{b}]\nssh_args = [\"-F\", \"{cfg}\"]\n");
    }
    let r = rig("mmph-x", &extra);
    let h = &r.h;
    let p = new_pane(h, &host, Path::new("/opt/pz/clip.sh"), "CLIP-READY");
    let mut n = 0;
    let png = "xclip -selection clipboard -t image/png -o";
    // 0. the pane really has a Linux clipboard (the real xclip, not the shim)
    let o = clip_run(h, &p, &mut n, &format!("/usr/bin/{png}"), false);
    assert!(o.contains(&format!("RC=0 SHA={linux_sha}")), "real xclip in the pane: {o}");
    // 1. bridge off (the default)
    let o = clip_run(h, &p, &mut n, png, true);
    println!("clip: 1 bridge off, Ctrl+V: {o}");
    assert!(!o.contains(&mac_sha), "bridge off must never give the Mac image: {o}");
    assert!(o.contains(&format!("RC=0 SHA={linux_sha}")), "bridge off: the pane's own (Linux) clipboard: {o}");
    // 2. bridge on, no Ctrl+V
    h.core.command("paste clipboard-bridge on");
    std::thread::sleep(Duration::from_millis(300));
    std::thread::sleep(Duration::from_millis(3200)); // the Ctrl+V of step 1 is out of its window
    let o = clip_run(h, &p, &mut n, png, false);
    println!("clip: 2 bridge on, no Ctrl+V: {o}");
    assert!(!o.contains(&mac_sha), "{o}");
    // 3. Ctrl+V: the Mac image, both tools, and the type lists
    let o = clip_run(h, &p, &mut n, png, true);
    println!("clip: 3 bridge on, Ctrl+V, xclip: {o}");
    assert!(o.contains(&format!("RC=0 SHA={mac_sha}")), "{o}");
    std::thread::sleep(Duration::from_millis(2100));
    let o = clip_run(h, &p, &mut n, "wl-paste --type image/png", true);
    println!("clip: 3 bridge on, Ctrl+V, wl-paste: {o}");
    assert!(o.contains(&format!("RC=0 SHA={mac_sha}")), "{o}");
    let o = clip_run(h, &p, &mut n, "xclip -selection clipboard -t TARGETS -o", true);
    assert!(o.contains("RC=0") && o.contains("PNG=1"), "TARGETS: {o}");
    let o = clip_run(h, &p, &mut n, "wl-paste --list-types", true);
    assert!(o.contains("RC=0") && o.contains("PNG=1"), "list-types: {o}");
    // 4. rate limit: a second image read right after one, same Ctrl+V window
    std::thread::sleep(Duration::from_millis(2100));
    let o1 = clip_run(h, &p, &mut n, png, true);
    let o2 = clip_run(h, &p, &mut n, png, false);
    println!("clip: 4 rate limit: {o1} / {o2}");
    assert!(o1.contains(&mac_sha) && !o2.contains(&mac_sha), "{o1} / {o2}");
    // 5. another pane polls; Ctrl+V goes to the first
    std::thread::sleep(Duration::from_millis(2100));
    let q = new_pane(h, &host, Path::new("/opt/pz/clip.sh"), "CLIP-READY");
    let mut m = 100;
    for _ in 0..3 {
        ctl(h, "send-keys", json!({"pane": p, "keys": "<C-v>"}));
        let o = clip_run(h, &q, &mut m, png, false);
        assert!(!o.contains(&mac_sha), "a pane without Ctrl+V got the Mac image: {o}");
    }
    println!("clip: 5 other pane never got it");
    // 6. a host without any real xclip
    if let Some(b) = &bare {
        docker(&["exec", b, "sh", "-c", &format!("mkdir -p /opt/pz; printf '{}' > /opt/pz/clip.sh; chmod 755 /opt/pz/clip.sh", script.replace('\\', "\\\\").replace('\'', "'\\''").replace('\n', "\\n").replace('%', "%%"))]);
        let bp = new_pane(h, b, Path::new("/opt/pz/clip.sh"), "CLIP-READY");
        std::thread::sleep(Duration::from_millis(2100));
        let o = clip_run(h, &bp, &mut n, png, true);
        assert!(o.contains(&format!("RC=0 SHA={mac_sha}")), "bare + Ctrl+V: {o}");
        std::thread::sleep(Duration::from_millis(3200));
        let o = clip_run(h, &bp, &mut n, png, false);
        assert!(o.contains("RC=1") && o.contains(&sha_hex(b"")[..16]), "bare, no Ctrl+V: exit 1, nothing out: {o}");
        println!("clip: 6 bare host {b}: Ctrl+V → Mac image; none → RC=1");
    }
    // logs: no PNG bytes
    let (_, log) = docker(&["exec", &ctr, "sh", "-c", "cat /home/*/.local/state/mmux/mmuxd.log"]);
    assert!(!log.contains("PNG") && !log.contains('\u{fffd}'), "remote log has image bytes");
    h.core.shutdown();
    mmux_ffi::clip::set_provider(None);
}

/// atlas's mmuxd runs at MMUX_LOG=trace: after a paste (bytes + dedupe) and a clipboard-bridge
/// serve, its log has lengths, never the file's bytes or its name.
#[test]
fn no_file_bytes_in_trace_logs() {
    let _env = env_lock();
    let r = rig("mmph-g", "");
    let h = &r.h;
    let p = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let mark = "SECRET-CLIP-BYTES-7f3a";
    let mut data = noise(600_000, 9);
    for i in 0..50 {
        data.splice(i * 10_000..i * 10_000 + mark.len(), mark.bytes());
    }
    let f = r.root.join("private-name-q9.png");
    std::fs::write(&f, &data).unwrap();
    for _ in 0..2 {
        let res = ctl(h, "paste-image", json!({"file": f.display().to_string(), "pane": p}));
        assert!(res["result"]["paths"][0].is_string(), "{res}");
    }
    std::thread::sleep(Duration::from_millis(300));
    let log = std::fs::read(r.atlas.home.join("mmuxd.log")).unwrap();
    let log = String::from_utf8_lossy(&log);
    assert!(log.contains("file.put"), "trace log has the file.put lines:\n{log}");
    assert!(!log.contains(mark), "file bytes in the daemon log");
    assert!(!log.contains("private-name-q9") && !log.contains("privatename"), "file name in the daemon log");
    h.core.shutdown();
}

/// The pane's program exits while a 60 MiB upload runs: error toast ("the pane closed"), nothing
/// typed anywhere, the partial on atlas deleted (abort reaches the daemon).
#[test]
fn pane_exits_mid_upload() {
    let _env = env_lock();
    let r = rig("mmph-e", "");
    let h = &r.h;
    let sh = r.root.join("short.sh");
    write_exec(&sh, "#!/bin/sh\necho READY\nwhile [ ! -e \"$0.go\" ]; do sleep 0.05; done\nexit 0\n");
    let p = new_pane(h, "atlas", &sh, "READY");
    let big = r.root.join("big.bin");
    std::fs::write(&big, noise(60 << 20, 3)).unwrap();
    let core = h.core.clone();
    let (pk, bf) = (p.clone(), big.display().to_string());
    let t = std::thread::spawn(move || core.ctl(json!({"cmd": "paste-image", "args": {"file": bf, "pane": pk}})));
    upload_in_flight(&r.atlas.paste_dir(), 1 << 20);
    std::fs::write(r.root.join("short.sh.go"), "").unwrap();
    let res = t.join().unwrap();
    println!("exit: {res}; toast {:?}", error_toast(h));
    let e = res["error"].as_str().unwrap_or_else(|| panic!("{res}"));
    assert!(e.contains("pane closed"), "{e}");
    until("no partial on atlas", Duration::from_secs(10), || parts(&r.atlas.paste_dir()).is_empty());
    h.core.shutdown();
}

/// Two path pastes in a row stay two words: each typed path ends with one space (Terminal.app / iTerm2
/// do the same for a dropped file), inside the bracketed paste when the pane asked for one. A text ⌘V
/// right after is typed exactly as is (no space added to text).
#[test]
fn consecutive_path_pastes_are_separated() {
    let _env = env_lock();
    let r = rig("mmph-sp", "");
    let h = &r.h;
    let p = new_pane(h, "atlas", &cat_pane(&r.root), "READY");
    let mut paths = vec![];
    for i in 0..2 {
        let f = r.root.join(format!("s{i}.png"));
        std::fs::write(&f, noise(100, 700 + i)).unwrap();
        let res = ctl(h, "paste-image", json!({"file": f.display().to_string(), "pane": p}));
        paths.push(format!("'{}'", res["result"]["paths"][0].as_str().unwrap_or_else(|| panic!("{res}"))));
    }
    h.core.paste(Some(&p), "cmdv-text").unwrap();
    until_text(h, &p, &format!("READY{} {} cmdv-text", paths[0], paths[1]));
    assert!(!text(h, &p).contains("cmdv-text "), "text paste unchanged: {}", text(h, &p));
    h.core.shutdown();
}
