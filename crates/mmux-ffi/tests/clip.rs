//! p07: the clipboard bridge's app-side gate (harness/agents/CONTRACTS.md §12 item 4).
//!
//! ```text
//!  Core(Live) ── local host = real mmuxd ($MMUX_SOCKET, own HOME), one pane
//!  shim: `mmuxd bridge` started in the pane ── clip.get{pane, mime, list} ─▶ mmuxd ─clip.request─▶ app
//!                                                       ◀─clip.reply── gate + fake PasteboardSource
//!  Ctrl+V = ctl `send-keys <C-v>` → the pane's key encoding → pane input → clip::note_input
//! ```
//!
//! No Ctrl+V → refused; Ctrl+V then request → path with sha-equal bytes (+ info toast);
//! 3.5 s later → refused; two images 1 s apart → second refused; bridge off → refused,
//! TARGETS (list) gated the same way; a caller outside the pane naming it is refused by mmuxd even
//! right after Ctrl+V (§12.6). The real Mac pasteboard is never read.
//! Tests share process env (HOME, MMUX_*) and the global provider: each takes [`env_lock`] first.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use mmux_core::conn::{Client, ClientOpts, ConnError};
use mmux_ffi::clip::PasteboardSource;
use mmux_ffi::CoreMode;
use mmux_model::layout::PaneRef;
use mmux_proto::error::ErrorCode;
use mmux_proto::files::{m as fm, ClipGetParams, ClipGetResult};
use mmux_proto::handshake::Hello;
use mmux_proto::ids::ClientId;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const T: Duration = Duration::from_secs(20);

/// f48: `[paste] ctrl_v_window_ms` / `image_every_ms` for these tests (production: 3000 / 2000). Both
/// below the defaults, so each edge below passing proves the config reached the gate.
const WINDOW_MS: u64 = 1500;
const IMAGE_EVERY_MS: u64 = 1500;
fn ms(n: u64) -> Duration { Duration::from_millis(n) }

fn sha_hex(b: &[u8]) -> String { Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect() }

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

// ================================================================ fake pasteboard

/// The Mac pasteboard stand-in: one PNG, counts reads.
struct FakeBoard {
    png: Vec<u8>,
    reads: AtomicUsize,
}

impl PasteboardSource for FakeBoard {
    fn image_png(&self) -> Option<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Some(self.png.clone())
    }
    fn types(&self) -> Vec<String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        vec!["image/png".into(), "text/plain".into()]
    }
}

// ================================================================ real mmuxd

struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
    watch: reap::Watchdog, // f48: dies with the test process
}

impl Daemon {
    fn start(root: &Path) -> Daemon {
        let home = root.join("d");
        std::fs::create_dir_all(&home).unwrap();
        let sock = home.join("d.sock");
        let mut c = Command::new(bin("mmuxd"));
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
                c.env_remove(k);
            }
        }
        let log = home.join("mmuxd.log");
        c.env("HOME", &home)
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("SHELL", "/bin/sh")
            .args(["serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap());
        let (child, watch) = spawn_daemon(c, &home, &sock, &log);
        Daemon { home, sock, child, watch }
    }

    fn paste_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Caches/mmux/paste")
        } else {
            self.home.join(".cache/mmux/paste")
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) { kill_daemon(&mut self.child, &mut self.watch) }
}

// ================================================================ rig

struct Rig {
    h: H,
    d: Daemon,
    /// The pane on the local host (mmuxd).
    pane: PaneRef,
    key: String,
    board: Arc<FakeBoard>,
    /// The "shim": a second client of mmuxd that calls clip.get, made from inside the pane.
    shim: Client,
    rt: tokio::runtime::Runtime,
    root: PathBuf,
    laps: Laps,
    _dir: tempfile::TempDir,
}

/// mmuxd + a live core with `[paste] clipboard_bridge = bridge`, one pane, a fake pasteboard.
fn rig(test: &'static str, bridge: bool) -> Rig {
    let laps = Laps::new(test);
    let dir = tempfile::Builder::new().prefix("mmp07").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    bin("mmuxd");
    laps.lap("mmuxd built");
    let d = Daemon::start(&root);
    laps.lap("mmuxd up");
    let home = root.join("app");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var("XDG_CACHE_HOME", home.join(".cache"));
    std::env::set_var("CLAUDE_CONFIG_DIR", home.join(".claude"));
    std::env::set_var("CODEX_HOME", home.join(".codex"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &d.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let cfg = root.join("config.toml");
    std::fs::write(&cfg, format!("[paste]\nclipboard_bridge = {bridge}\nctrl_v_window_ms = {WINDOW_MS}\nimage_every_ms = {IMAGE_EVERY_MS}\n")).unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let board = Arc::new(FakeBoard { png: png_bytes(700_000, 7), reads: AtomicUsize::new(0) });
    mmux_ffi::clip::set_provider(Some(board.clone()));

    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1400.0, 900.0, 7.5, 18.0, 2.0);
    let local = mmux_ffi::hosts::local_name();
    until("local host connected", T, || h.core.with_state(|s| s.hosts.values().any(|x| x.name == local && x.state == mmux_model::store::ConnState::Connected)));
    laps.lap("core connected");
    let before: Vec<PaneRef> = h.core.with_state(|s| s.panes.keys().copied().collect());
    // runs each script path typed into it as a child of the pane's shell (in its session)
    let sh = root.join("pane.sh");
    std::fs::write(&sh, "#!/bin/sh\ntrap '' INT\necho READY\nwhile IFS= read -r f; do sh \"$f\" & done\n").unwrap();
    std::fs::set_permissions(&sh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    h.core.command(&format!("split right --host {local} --cmd 'sh {}'", sh.display())); // f48: run by sh, not exec'd (a just-written executable waits for macOS's assessment)
    let mut pane = None;
    until("pane on the local host", T, || {
        pane = h.core.with_state(|s| s.panes.keys().copied().find(|p| !before.contains(p) && s.host_name(p.host_id) == local));
        pane.is_some()
    });
    let pane = pane.unwrap();
    let key = mmux_ffi::core::pane_key(&pane);
    until("READY", T, || h.core.pane_text(&key, 50).unwrap_or_default().contains("READY"));
    laps.lap("pane ready");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let shim = in_pane_client(&h, &key, &root, &rt);
    laps.lap("in-pane bridge connected");
    Rig { h, d, pane, key, board, shim, rt, root, laps, _dir: dir }
}

/// A client of mmuxd made by a process of the pane: `mmuxd bridge` on two FIFOs, started by typing
/// a script's path into the pane's read loop.
fn in_pane_client(h: &H, key: &str, root: &Path, rt: &tokio::runtime::Runtime) -> Client {
    use tokio::net::unix::pipe::OpenOptions;
    let (to, from) = (root.join("to.fifo"), root.join("from.fifo"));
    for f in [&to, &from] {
        let c = std::ffi::CString::new(f.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo {}", f.display());
    }
    let script = root.join("bridge.sh");
    // `from` first: once `to` has a reader, `from` has a writer
    std::fs::write(&script, format!("exec '{}' bridge --socket \"$MMUXD_SOCKET\" 1<>'{}' 0<>'{}' 2>>'{}'\n", bin("mmuxd").display(), from.display(), to.display(), root.join("bridge.err").display())).unwrap();
    h.core.paste(Some(key), &script.display().to_string()).unwrap();
    let r = h.core.ctl(json!({"cmd": "send-keys", "args": {"pane": key, "keys": "<CR>"}}));
    assert!(r["error"].is_null(), "send-keys: {r}");
    rt.block_on(async {
        let rx = OpenOptions::new().open_receiver(&from).unwrap();
        let t = Instant::now();
        let tx = loop {
            match OpenOptions::new().open_sender(&to) {
                Ok(tx) => break tx,
                Err(e) => assert!(t.elapsed() < T, "the pane's bridge never opened its FIFO: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        Client::connect(tokio::io::join(rx, tx), Hello::new("clip-test", ClientId::new(), &[]), ClientOpts::default()).await.unwrap().0
    })
}

impl Rig {
    /// `clip.get` as the xclip / wl-paste shim sends it: Ok(result) or Err(the refusal message).
    fn get(&self, list: bool) -> Result<ClipGetResult, String> {
        let p = ClipGetParams { pane: self.pane.pane_id, mime: (!list).then(|| "image/png".into()), list };
        match self.rt.block_on(self.shim.call::<fm::ClipGet>(&p)) {
            Ok(r) => Ok(r),
            Err(ConnError::Rpc(e)) if e.code == ErrorCode::NotFound => Err(e.message),
            Err(e) => panic!("clip.get: {e}"),
        }
    }

    /// The user presses Ctrl+V in the pane (`ctl send-keys <C-v>` → encode_key → pane input).
    fn ctrl_v(&self) {
        let r = self.h.core.ctl(json!({"cmd": "send-keys", "args": {"pane": self.key, "keys": "<C-v>"}}));
        assert!(r["error"].is_null(), "send-keys: {r}");
        // the input reaches the pane task (and the gate) well before the next clip.get
        std::thread::sleep(Duration::from_millis(100));
    }

    fn toasts(&self) -> Vec<Value> { view(&self.h)["toasts"].as_array().cloned().unwrap_or_default() }
}

/// f48: the core down, mmuxd gone, then nothing naming the rig root may run.
impl Drop for Rig {
    fn drop(&mut self) {
        self.laps.lap("test body done");
        mmux_ffi::clip::set_provider(None);
        self.h.core.shutdown();
        kill_daemon(&mut self.d.child, &mut self.d.watch);
        reap::assert_none_under(&self.root);
        self.laps.lap("torn down");
    }
}

// ================================================================ tests

/// Bridge on, nothing typed: image and TARGETS are refused, the pasteboard is never read.
#[test]
fn no_ctrl_v_is_refused() {
    let _env = env_lock();
    let r = rig("no_ctrl_v_is_refused", true);
    assert_eq!(r.get(false).unwrap_err(), "no Ctrl+V in this pane");
    assert_eq!(r.get(true).unwrap_err(), "no Ctrl+V in this pane");
    // other input (not Ctrl+V) does not open the gate either
    let x = r.h.core.ctl(json!({"cmd": "send-keys", "args": {"pane": r.key, "keys": "v<C-c>"}}));
    assert!(x["error"].is_null(), "{x}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.get(false).unwrap_err(), "no Ctrl+V in this pane");
    assert_eq!(r.board.reads.load(Ordering::SeqCst), 0, "pasteboard never read");
}

/// Ctrl+V → TARGETS lists the pasteboard's types, the image lands on the pane's machine
/// (file.put purpose Clip) with the same sha, one info toast; window + 0.5 s after the Ctrl+V
/// both are refused again (production: 3.5 s after a 3 s window).
#[test]
fn ctrl_v_opens_a_three_second_window() {
    let _env = env_lock();
    let r = rig("ctrl_v_opens_a_three_second_window", true);
    r.ctrl_v();
    let l = r.get(true).expect("TARGETS after Ctrl+V");
    assert_eq!(l.types, vec!["image/png".to_string(), "text/plain".into()]);
    assert_eq!(l.path, None);
    let g = r.get(false).expect("image after Ctrl+V");
    assert_eq!(g.types, vec!["image/png".to_string()]);
    let path = PathBuf::from(g.path.expect("a path"));
    let dir = r.d.paste_dir().canonicalize().unwrap();
    assert!(path.starts_with(&dir) || path.starts_with(r.d.paste_dir()), "{} in mmuxd's paste dir {}", path.display(), dir.display());
    assert_eq!(sha_hex(&std::fs::read(&path).unwrap()), sha_hex(&r.board.png), "sha-equal bytes");
    let host = mmux_ffi::hosts::local_name();
    let want = format!("Sent clipboard image to {host} (Ctrl+V)");
    until("info toast", T, || r.toasts().iter().any(|t| t["level"] == "info" && t["text"] == want.as_str()));

    // a fresh Ctrl+V, then window + 0.5 s: the window has closed (the image limit is past too)
    r.ctrl_v();
    std::thread::sleep(ms(WINDOW_MS + 500));
    assert_eq!(r.get(true).unwrap_err(), "no Ctrl+V in this pane", "TARGETS at window + 0.5 s");
    assert_eq!(r.get(false).unwrap_err(), "no Ctrl+V in this pane", "image at window + 0.5 s");
}

/// Two images half the rate limit apart (each after its own Ctrl+V): the second is refused; the
/// limit after the first, a new one goes through again (production: 1 s / 2 s).
#[test]
fn one_image_per_pane_per_two_seconds() {
    let _env = env_lock();
    let r = rig("one_image_per_pane_per_two_seconds", true);
    r.ctrl_v();
    let t0 = Instant::now();
    assert!(r.get(false).unwrap().path.is_some());
    std::thread::sleep(ms(IMAGE_EVERY_MS / 2).saturating_sub(t0.elapsed()));
    r.ctrl_v();
    assert_eq!(r.get(false).unwrap_err(), mmux_ffi::clip::rate_limited(IMAGE_EVERY_MS));
    assert!(t0.elapsed() < ms(IMAGE_EVERY_MS), "the refused read came inside the limit: {:?}", t0.elapsed());
    // TARGETS is not an image: still answered inside the window
    assert!(r.get(true).is_ok());
    std::thread::sleep(ms(IMAGE_EVERY_MS + 100).saturating_sub(t0.elapsed()));
    r.ctrl_v();
    assert!(r.get(false).unwrap().path.is_some(), "allowed again after the limit");
}

/// §12.6: a process outside the pane (cron, a script, another pane) that names it, as a forged
/// `$MMUX_PANE` does, is refused by mmuxd right after the user's Ctrl+V there: the app is never asked,
/// the pasteboard never read, and the pane's own read in the same window still gets the image.
#[test]
fn forged_pane_outside_is_refused_right_after_ctrl_v() {
    let _env = env_lock();
    let r = rig("forged_pane_outside_is_refused_right_after_ctrl_v", true);
    let outside = r.rt.block_on(async {
        let io = tokio::net::UnixStream::connect(&r.d.sock).await.unwrap();
        Client::connect(io, Hello::new("forger", ClientId::new(), &[]), ClientOpts::default()).await.unwrap().0
    });
    r.ctrl_v();
    for list in [false, true] {
        let p = ClipGetParams { pane: r.pane.pane_id, mime: (!list).then(|| "image/png".into()), list };
        match r.rt.block_on(outside.call::<fm::ClipGet>(&p)) {
            Err(ConnError::Rpc(e)) => {
                assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
                assert!(e.message.contains("not a process of pane"), "{}", e.message);
            }
            other => panic!("a caller outside the pane must be refused: {other:?}"),
        }
    }
    assert_eq!(r.board.reads.load(Ordering::SeqCst), 0, "pasteboard never read");
    assert!(r.get(false).expect("the pane's own read, same Ctrl+V").path.is_some());
}

/// `[paste] clipboard_bridge` off (the default): refused even right after Ctrl+V, TARGETS too;
/// `paste clipboard-bridge on` turns it on, `off` again refuses.
#[test]
fn bridge_off_always_refuses() {
    let _env = env_lock();
    let r = rig("bridge_off_always_refuses", false);
    let off = "clipboard bridge is off ([paste] clipboard_bridge)";
    r.ctrl_v();
    assert_eq!(r.get(true).unwrap_err(), off);
    assert_eq!(r.get(false).unwrap_err(), off);
    assert_eq!(r.board.reads.load(Ordering::SeqCst), 0, "pasteboard never read");

    r.h.core.command("paste clipboard-bridge on");
    r.ctrl_v();
    assert!(r.get(false).unwrap().path.is_some(), "on via the palette command");

    r.h.core.command("paste clipboard-bridge off");
    std::thread::sleep(ms(IMAGE_EVERY_MS + 100));
    r.ctrl_v();
    assert_eq!(r.get(true).unwrap_err(), off);
    assert_eq!(r.get(false).unwrap_err(), off);
}
