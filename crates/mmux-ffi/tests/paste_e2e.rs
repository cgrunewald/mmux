//! p10: paste end to end with real binaries (harness/agents/CONTRACTS.md §10–§12; docs/paste.md).
//! `scripts/paste-demo.sh` runs these one step at a time.
//!
//! ```text
//!  Core(Live) ── local host "mac"  = real mmuxd (MMUX_SOCKET, own HOME)
//!             └─ [hosts.atlas]     = real mmuxd (command connector `mmuxd bridge`, own HOME "atlas home")
//!  atlas pane: sh → bracketed paste on → exec fake `claude --osc` (an agent on atlas; tty echo shows input)
//!
//!  step 1  4 MiB PNG + a TIFF (→ PNG by tiff_to_png, as Swift's ImageIO does) ─paste-image─▶ atlas
//!          files in atlas's paste dir, same sha · ONE bracketed paste with both quoted paths
//!          a mac pane → local copy in the app's paste dir; mac mmuxd gets no file.put (no paste dir)
//!  step 2  old daemon (fixture fake without the `files` cap) → error toast, no file.put, nothing typed
//!  step 3  clipboard bridge on a Linux mmuxd (MMUX_PASTE_LINUX=<docker container>; else skipped, reason
//!          printed): Ctrl+V then `xclip … -o | sha256sum` in the pane = the Mac image's sha; no Ctrl+V → exit 1
//!  step 4  herdr `terminal.paste_image` on the atlas terminal → focus + the paste_image app effect →
//!          what Swift then calls (mmux_paste, focused pane) → same upload, path typed
//! ```
//!
//! Negative control: `MMUX_PASTE_NEGATIVE=corrupt` (read by src/paste.rs) flips one byte of the last
//! chunk: step 1 fails with `sha256 mismatch` and nothing typed.
//! Tests share process env (HOME, MMUX_*): each takes [`ENV`] first. Nothing real is read or written:
//! every HOME / cache / config is a temp dir; the Mac pasteboard is a fake (`clip::set_provider`).

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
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

// ================================================================ images (no image crates)

fn crc32(d: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// RGB8 pixels → PNG (filter 0, zlib stored blocks): a valid PNG any decoder reads.
fn png_encode(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    assert_eq!(rgb.len(), (w * h * 3) as usize);
    let mut raw = Vec::with_capacity(rgb.len() + h as usize);
    for row in rgb.chunks(w as usize * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |ty: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

/// Deterministic RGB noise (incompressible, so the PNG is as big as its pixels).
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    v
}

/// A baseline little-endian TIFF: RGB8, uncompressed, one strip (what a Mac screenshot copy can carry).
fn tiff_encode(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let n_tags = 10u16;
    let ifd = 8u32;
    let bps = ifd + 2 + n_tags as u32 * 12 + 4;
    let data = bps + 6;
    let mut t = b"II*\0".to_vec();
    t.extend_from_slice(&ifd.to_le_bytes());
    t.extend_from_slice(&n_tags.to_le_bytes());
    let mut tag = |id: u16, ty: u16, count: u32, val: u32| {
        t.extend_from_slice(&id.to_le_bytes());
        t.extend_from_slice(&ty.to_le_bytes());
        t.extend_from_slice(&count.to_le_bytes());
        t.extend_from_slice(&val.to_le_bytes());
    };
    tag(256, 4, 1, w); // ImageWidth
    tag(257, 4, 1, h); // ImageLength
    tag(258, 3, 3, bps); // BitsPerSample → [8,8,8]
    tag(259, 3, 1, 1); // Compression: none
    tag(262, 3, 1, 2); // Photometric: RGB
    tag(273, 4, 1, data); // StripOffsets
    tag(277, 3, 1, 3); // SamplesPerPixel
    tag(278, 4, 1, h); // RowsPerStrip
    tag(279, 4, 1, rgb.len() as u32); // StripByteCounts
    tag(284, 3, 1, 1); // PlanarConfiguration: chunky
    t.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..3 {
        t.extend_from_slice(&8u16.to_le_bytes());
    }
    t.extend_from_slice(rgb);
    t
}

/// TIFF → PNG, the test helper equivalent to Swift's `PasteBridge.toPNG` (ImageIO decode, PNG encode)
/// for baseline uncompressed RGB8 TIFFs: decode the pixels, encode a PNG of the same image.
fn tiff_to_png(t: &[u8]) -> Vec<u8> {
    assert_eq!(&t[..4], b"II*\0", "little-endian TIFF");
    let u16_at = |o: usize| u16::from_le_bytes([t[o], t[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([t[o], t[o + 1], t[o + 2], t[o + 3]]);
    let ifd = u32_at(4) as usize;
    let (mut w, mut h, mut off, mut len, mut comp, mut spp) = (0, 0, 0, 0, 1, 1);
    for i in 0..u16_at(ifd) as usize {
        let e = ifd + 2 + i * 12;
        let v = if u16_at(e + 2) == 3 { u16_at(e + 8) as u32 } else { u32_at(e + 8) };
        match u16_at(e) {
            256 => w = v,
            257 => h = v,
            259 => comp = v,
            273 => off = v as usize,
            277 => spp = v,
            279 => len = v as usize,
            _ => {}
        }
    }
    assert_eq!((comp, spp), (1, 3), "baseline RGB8, uncompressed");
    png_encode(w, h, &t[off..off + len])
}

/// PNG width × height (IHDR).
fn png_dims(p: &[u8]) -> (u32, u32) {
    assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
    (u32::from_be_bytes(p[16..20].try_into().unwrap()), u32::from_be_bytes(p[20..24].try_into().unwrap()))
}

/// macOS: ImageIO (`sips`) reads the file as a `w`×`h` image (the same decoder Swift uses).
fn imageio_reads(p: &Path, w: u32, h: u32) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let o = Command::new("/usr/bin/sips").args(["-g", "pixelWidth", "-g", "pixelHeight"]).arg(p).output().expect("sips");
    let s = String::from_utf8_lossy(&o.stdout);
    assert!(s.contains(&format!("pixelWidth: {w}")) && s.contains(&format!("pixelHeight: {h}")), "ImageIO can't read {}: {s}", p.display());
}

// ================================================================ real mmuxd

/// `$MMUXD_BIN`, or a `mmuxd` built into its own target dir (`target/paste-e2e`). Not `target/debug`:
/// `-p mmuxd` alone unifies features differently from a workspace build, so building there relinked
/// the `target/debug/mmuxd` other crates' tests exec (CARGO_BIN_EXE_mmuxd) mid-run, and waited on
/// every other build's cargo lock. Only this test builds here, so nothing relinks it under a running daemon.
fn mmuxd_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(b) = std::env::var_os("MMUXD_BIN") {
            return PathBuf::from(b);
        }
        let root = manifest().join("../..");
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target")).join("paste-e2e");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut c = Command::new(cargo);
        if let Some(Some(h)) = ORIG_HOME.get() {
            c.env("HOME", h);
        }
        let st = c.args(["build", "-q", "-p", "mmuxd", "--bin", "mmuxd", "--target-dir"]).arg(&target).current_dir(&root).status().expect("cargo build mmuxd");
        assert!(st.success(), "cargo build -p mmuxd failed");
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
    fn start(home: PathBuf) -> Daemon {
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(mmuxd_bin(), home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let mut c = Command::new(mmuxd_bin());
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k.starts_with("XDG_") || k == "TERM_PROGRAM" {
                c.env_remove(k);
            }
        }
        let child = c
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .args(["serve", "--socket"])
            .arg(&sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(home.join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        // up = its socket accepts; down = it exited (fail now, with its log). A freshly linked
        // binary can sit in dyld for seconds while macOS scans it, so no tight deadline: T bounds a hang.
        let mut d = Daemon { home, sock, child };
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&d.sock).is_err() {
            if let Ok(Some(st)) = d.child.try_wait() {
                panic!("mmuxd in {} exited before its socket came up ({st}): {}", d.home.display(), std::fs::read_to_string(d.home.join("mmuxd.log")).unwrap_or_default());
            }
            assert!(t.elapsed() < T, "mmuxd in {} still not listening after {T:?}", d.home.display());
            std::thread::sleep(Duration::from_millis(50));
        }
        d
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

/// Process env every live test starts from: temp HOME / caches / config, nothing real.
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

/// Two real daemons (mac = the local host, atlas over a command connector) and a live core.
struct Rig {
    h: H,
    mac: Daemon,
    atlas: Daemon,
    root: PathBuf,
    app_home: PathBuf,
    _dir: tempfile::TempDir,
}

/// `extra_hosts`: more config.toml text (step 3's Linux host).
fn rig(prefix: &str, paste_cfg: &str, extra_hosts: &str) -> Rig {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let mac = Daemon::start(root.join("mac"));
    let atlas = Daemon::start(root.join("atlas home"));
    let app_home = root.join("app");
    isolate(&app_home);
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let cfg = root.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "{paste_cfg}\n[hosts.atlas]\nconnect = \"atlas\"\n\n[connectors.atlas]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n{extra_hosts}",
            bin = mmuxd_bin().display(),
            sock = atlas.sock.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let h = start(CoreMode::Live { ctl_socket: None, ctl: false, connect: true }, tempfile::tempdir().unwrap());
    h.core.viewport(1, 1600.0, 900.0, 7.5, 18.0, 2.0);
    Rig { h, mac, atlas, root, app_home, _dir: dir }
}

/// Pane text with soft wraps joined.
fn text(h: &H, key: &str) -> String { h.core.pane_text(key, 400).unwrap_or_default().replace('\n', "") }

fn wait_connected(h: &H, host: &str) {
    let end = Instant::now() + T;
    while !h.core.with_state(|s| s.hosts.values().any(|x| x.name == host && x.state == mmux_model::store::ConnState::Connected)) {
        let hosts = h.core.with_state(|s| s.hosts.values().map(|x| format!("{}={:?}", x.name, x.state)).collect::<Vec<_>>());
        assert!(Instant::now() < end, "{host} never connected: {hosts:?} {} toasts {:?}", ctl(h, "state", json!({"path": format!("hosts.{host}")})), toasts(h));
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `split right --host <host> --cmd 'sh <sh>'`; the new pane's key once it shows `ready`.
/// Run by `/bin/sh`, not exec'd: macOS holds the exec of a just-written executable (the process sits
/// at `_dyld_start`) until syspolicyd has assessed it, and under load that took 30–60 s here.
fn new_pane(h: &H, host: &str, sh: &Path, ready: &str) -> String {
    wait_connected(h, host);
    let before: Vec<String> = h.core.with_state(|s| s.panes.keys().map(mmux_ffi::core::pane_key).collect());
    h.core.command(&format!("split right --host {host} --cmd 'sh {}'", sh.display()));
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

/// A temp bin/ with fake-agent.py as `claude`, and the pane program: bracketed paste on (as Claude
/// Code turns it on), then `claude --osc` at its prompt. The tty echoes what the pane receives
/// (ESC shows as `^[`), so the pane text shows the paste exactly.
fn claude_pane_sh(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(manifest().join("../mmuxd/tests/fixtures/agents/fake-agent.py"), bin.join("claude")).unwrap();
    write_exec(&bin.join("claude"), &std::fs::read_to_string(bin.join("claude")).unwrap());
    let sh = root.join("claude-pane.sh");
    write_exec(&sh, &format!("#!/bin/sh\nprintf '\\033[?2004h'\nexec /bin/sh '{}' --osc --script idle\n", bin.join("claude").display()));
    sh
}

/// Until `ctl agents` lists a claude on `host` (the pane is an agent pane, as with real Claude Code).
fn wait_claude(h: &H, host: &str) {
    until(&format!("claude agent on {host}"), T, || {
        ctl(h, "agents", json!({}))["result"]["agents"].as_array().is_some_and(|a| a.iter().any(|r| r["app"] == "claude" && r["host"] == host))
    });
}

/// `'<p>'` when the path needs quoting (p03 quote_path), else `<p>`.
fn quoted(p: &str) -> String {
    if p.chars().all(|c| c.is_ascii_alphanumeric() || "._/~+-".contains(c)) {
        p.to_string()
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

fn negative() -> bool { std::env::var("MMUX_PASTE_NEGATIVE").as_deref() == Ok("corrupt") }

// ================================================================ step 1

/// A 4 MiB PNG and a TIFF (converted to PNG first, as Swift does) pasted together into a claude pane on
/// atlas: both land in atlas's paste dir with the same sha, and the pane gets ONE bracketed paste with
/// both paths (quoted: atlas's HOME has a space). A mac pane gets a local copy; mac's mmuxd gets nothing.
#[test]
fn step1_png_and_tiff_land_on_atlas_with_the_same_sha() {
    let _env = env_lock();
    let r = rig("mmp10a", "", "");
    let h = &r.h;
    let sh = claude_pane_sh(&r.root);
    let atlas = new_pane(h, "atlas", &sh, "? for shortcuts");
    wait_claude(h, "atlas");

    // the Mac side: a 4 MiB screenshot PNG and a TIFF → PNG (Swift's TIFF path)
    let (w, ht) = (1183u32, 1183u32);
    let big = png_encode(w, ht, &noise((w * ht * 3) as usize, 1));
    assert!(big.len() >= 4 << 20, "4 MiB PNG: {} bytes", big.len());
    let shot = r.root.join("Screen Shot.png");
    std::fs::write(&shot, &big).unwrap();
    imageio_reads(&shot, w, ht);
    let tiff = tiff_encode(64, 48, &noise(64 * 48 * 3, 2));
    std::fs::write(r.root.join("scan.tiff"), &tiff).unwrap();
    imageio_reads(&r.root.join("scan.tiff"), 64, 48);
    let conv = tiff_to_png(&tiff);
    assert_eq!(png_dims(&conv), (64, 48));
    let scan = r.root.join("scan.png");
    std::fs::write(&scan, &conv).unwrap();
    imageio_reads(&scan, 64, 48);

    let before = text(h, &atlas);
    let res = ctl(h, "paste-image", json!({"files": [shot.display().to_string(), scan.display().to_string()], "pane": atlas}));
    if let Some(e) = res["error"].as_str() {
        std::thread::sleep(Duration::from_millis(500));
        let typed = text(h, &atlas) != before;
        let toast = toasts(h).iter().any(|t| t["level"] == "error" && t["text"].as_str().is_some_and(|x| x.contains("sha256 mismatch")));
        panic!("step 1: paste to atlas failed: {e} (error toast: {toast}; nothing typed: {})", !typed);
    }
    assert!(!negative(), "MMUX_PASTE_NEGATIVE=corrupt but the paste succeeded: {res}");
    let res = &res["result"];
    assert_eq!(res["host"], "atlas", "{res}");
    let paths: Vec<String> = res["paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect();
    let shas = [sha_hex(&big), sha_hex(&conv)];
    assert_eq!(res["sha256s"], json!(shas));
    assert_eq!(res["bytes"], (big.len() + conv.len()) as u64);
    let dir = r.atlas.paste_dir();
    assert_eq!(paths, vec![dir.join(format!("{}-ScreenShot.png", &shas[0][..8])).display().to_string(), dir.join(format!("{}-scan.png", &shas[1][..8])).display().to_string()]);
    for (p, s) in paths.iter().zip(&shas) {
        assert_eq!(&sha_hex(&std::fs::read(p).unwrap()), s, "same sha on atlas: {p}");
    }
    let want = format!("^[[200~{} {} ^[[201~", quoted(&paths[0]), quoted(&paths[1]));
    assert!(want.contains("'"), "atlas paths are quoted (space in its HOME): {want}");
    until_text(h, &atlas, &want);
    assert_eq!(text(h, &atlas).matches("^[[200~").count(), 1, "one bracketed paste");
    println!("step 1: atlas got {} + {} bytes, sha {} / {}", big.len(), conv.len(), &shas[0][..12], &shas[1][..12]);
    println!("step 1: atlas pane input: {want}");

    // a mac (local) pane: copied into the app's paste dir, no RPC to mac's mmuxd
    let local = mmux_ffi::hosts::local_name();
    let mp = new_pane(h, &local, &sh, "? for shortcuts");
    let res = ctl(h, "paste-image", json!({"file": scan.display().to_string(), "pane": mp}));
    assert_eq!(res["result"]["host"], local.as_str(), "{res}");
    let lp = res["result"]["paths"][0].as_str().unwrap().to_string();
    let ldir = if cfg!(target_os = "macos") { r.app_home.join("Library/Caches/mmux/paste") } else { r.app_home.join(".cache/mmux/paste") };
    assert_eq!(PathBuf::from(&lp), ldir.join(format!("{}-scan.png", &shas[1][..8])));
    assert_eq!(sha_hex(&std::fs::read(&lp).unwrap()), shas[1]);
    assert!(!r.mac.paste_dir().exists(), "mac's mmuxd never got a file.put (it has no paste dir)");
    until_text(h, &mp, &format!("^[[200~{} ^[[201~", quoted(&lp)));
    println!("step 1: mac pane → local copy {lp}; mac mmuxd paste dir absent");
    h.core.shutdown();
}

// ================================================================ step 2

/// An old daemon (no `files` cap; the fixture's fake with MMUX_FAKE_FILES=0): the error toast names the
/// fix, no file.put goes out, nothing is typed.
#[test]
fn step2_old_daemon_toast_and_nothing_typed() {
    let _env = env_lock();
    let dir = tempfile::tempdir().unwrap();
    isolate(&dir.path().join("home"));
    std::env::set_var("MMUX_CONFIG", dir.path().join("none.toml"));
    std::env::set_var("MMUX_FAKE_FILES", "0");
    let h = start(CoreMode::fixture(fixture_path().display().to_string()).with_ctl(None, false), dir);
    let mut pane = None;
    until("a focused pane", T, || {
        pane = h.core.with_state(|s| s.focused_pane());
        pane.is_some_and(|p| ctl(&h, "panes", json!({}))["result"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == mmux_ffi::core::pane_key(&p) && x["attached"] == true)))
    });
    std::env::remove_var("MMUX_FAKE_FILES");
    let pane = pane.unwrap();
    let host = h.core.with_state(|s| s.host_name(pane.host_id));
    let d = h.core.fake_daemon(&host).unwrap();
    until("prompt", T, || String::from_utf8_lossy(&d.pane_history(pane.pane_id)).contains("$ "));
    let img = h.dir.path().join("shot.png");
    std::fs::write(&img, png_encode(8, 8, &noise(192, 3))).unwrap();
    let before = d.pane_history(pane.pane_id);
    let r = ctl(&h, "paste-image", json!({"file": img.display().to_string()}));
    let want = format!("{host}: mmuxd can't receive files · update with `mmux host test {host}`");
    assert_eq!(r["error"].as_str(), Some(want.as_str()), "{r}");
    until("error toast", T, || toasts(&h).iter().any(|t| t["level"] == "error" && t["text"] == want.as_str()));
    std::thread::sleep(Duration::from_millis(300));
    let puts = d.svc.lock().unwrap().calls.iter().filter(|(m, _)| m.starts_with("file.put")).count();
    assert_eq!(puts, 0, "no file.put on an old daemon");
    assert_eq!(d.pane_history(pane.pane_id), before, "nothing typed");
    println!("step 2: toast {want:?}; 0 file.put; pane unchanged");
    h.core.shutdown();
}

// ================================================================ step 3

/// The Mac pasteboard stand-in for the bridge.
struct Board(Vec<u8>);
impl mmux_ffi::clip::PasteboardSource for Board {
    fn image_png(&self) -> Option<Vec<u8>> { Some(self.0.clone()) }
    fn types(&self) -> Vec<String> { vec!["image/png".into()] }
}

/// The clipboard bridge on a Linux mmuxd: `MMUX_PASTE_LINUX=<docker container>` with `mmux` at
/// /usr/local/bin/mmux (paste-demo.sh sets it up). Ctrl+V into the pane opens the gate; the pane's
/// `xclip -selection clipboard -t image/png -o | sha256sum` is the Mac image's sha; without Ctrl+V, exit 1; right after
/// Ctrl+V, `MMUX_PANE` forged to that pane from another pane or from `docker exec` gets nothing (§12.6).
#[test]
fn step3_clipboard_bridge_on_linux() {
    let _env = env_lock();
    let Some(ctr) = std::env::var("MMUX_PASTE_LINUX").ok().filter(|s| !s.is_empty()) else {
        println!("step 3: SKIP: the clipboard bridge is Linux-only (mmuxd links the xclip/wl-paste shim only on Linux); set MMUX_PASTE_LINUX=<docker container with /usr/local/bin/mmux> (scripts/paste-demo.sh does)");
        return;
    };
    let dock = |args: &[&str]| {
        let o = Command::new("docker").args(args).output().expect("docker");
        assert!(o.status.success(), "docker {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    // the connector's `docker` runs with the app's temp HOME: pin the engine endpoint the real HOME's context names
    if std::env::var_os("DOCKER_HOST").is_none() {
        let o = Command::new("docker").args(["context", "inspect", "-f", "{{.Endpoints.docker.Host}}"]).output().expect("docker context");
        let host = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !host.is_empty() {
            std::env::set_var("DOCKER_HOST", host);
        }
    }
    /// Stops the container daemon and removes its dir, also when the test fails.
    struct Cleanup(String, String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            // `d[.]sock`: the pattern must not match this `sh -c` itself (its argv holds the
            // pattern), or pkill kills the shell before `rm -rf` runs
            let _ = Command::new("docker").args(["exec", &self.0, "sh", "-c", &format!("pkill -f '{}/d[.]sock'; rm -rf {}", self.1, self.1)]).status();
        }
    }
    // a fresh daemon in the container, as if started over ssh (SSH_CONNECTION set: see docs/paste.md)
    let tag = format!("p10-{}", std::process::id());
    let home = format!("/tmp/{tag}");
    // "installed" as the connect probe looks for it (~/.local/bin/mmuxd → the multi-call mmux)
    dock(&["exec", &ctr, "sh", "-c", &format!("rm -rf {home} && mkdir -p {home} ~/.local/bin && ln -sf /usr/local/bin/mmux ~/.local/bin/mmuxd")]);
    let _cleanup = Cleanup(ctr.clone(), home.clone());
    dock(&["exec", "-d", "-e", &format!("HOME={home}"), "-e", "SSH_CONNECTION=10.0.0.1 5555 10.0.0.2 22", &ctr, "/usr/local/bin/mmux", "daemon", "serve", "--socket", &format!("{home}/d.sock")]);
    let extra = format!(
        "\n[hosts.linux]\nconnect = \"linux\"\n\n[connectors.linux]\nkind = \"command\"\nstream = \"exec docker exec -i {ctr} /usr/local/bin/mmux daemon bridge --socket {home}/d.sock\"\nexec = \"docker exec -i {ctr} sh -c {{cmd}}\"\n"
    );
    let png = png_encode(300, 200, &noise(300 * 200 * 3, 9));
    let want = sha_hex(&png);
    mmux_ffi::clip::set_provider(Some(Arc::new(Board(png))));
    let r = rig("mmp10c", "[paste]\nclipboard_bridge = true\n", &extra);
    let h = &r.h;
    // the pane program, in the container: per Enter, read the clipboard image like Claude Code does on Linux
    let script = format!("{home}/clip.sh");
    // a line `P<pane id>` reads with MMUX_PANE forged to that pane (another pane's process)
    let body = "#!/bin/sh\necho PATH0=${PATH%%:*}; echo SSH=${SSH_CONNECTION:-none}; echo PANE=$MMUX_PANE.; echo CLIP-READY\nwhile read l; do case $l in P*) p=${l#P}; l=forged;; *) p=$MMUX_PANE;; esac; MMUX_PANE=$p xclip -selection clipboard -t image/png -o > /tmp/clip.$$; echo RC=$?; echo SHA=$(sha256sum < /tmp/clip.$$ | cut -d' ' -f1); echo END-$l; done\n";
    let mut c = Command::new("docker").args(["exec", "-i", &ctr, "sh", "-c", &format!("cat > {script} && chmod +x {script}")]).stdin(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), body.as_bytes()).unwrap();
    drop(c.stdin.take());
    assert!(c.wait().unwrap().success());
    let p = new_pane(h, "linux", Path::new(&script), "CLIP-READY");
    let t = text(h, &p);
    println!("step 3: pane env: {}", t.split("CLIP-READY").next().unwrap_or_default().trim());
    assert!(t.contains("PATH0=") && t.contains("/mmux/shim/bin"), "shim dir first on the pane's PATH: {t}");
    // no Ctrl+V: the gate refuses, xclip (the shim) exits 1
    ctl(h, "send-keys", json!({"pane": p, "keys": "x<CR>"}));
    until_text(h, &p, "RC=1");
    // §12.6: right after a Ctrl+V into p, a process that only claims to be p's (MMUX_PANE forged)
    // gets nothing: from another pane, and from outside every pane (docker exec, like cron)
    let pane_id = t.split("PANE=").nth(1).and_then(|r| r.split('.').next()).unwrap_or_default().to_string();
    assert!(!pane_id.is_empty(), "MMUX_PANE in the pane: {t}");
    let shim_dir = t.split("PATH0=").nth(1).and_then(|r| r.split("SSH=").next()).unwrap_or_default().to_string();
    let q = new_pane(h, "linux", Path::new(&script), "CLIP-READY");
    ctl(h, "send-keys", json!({"pane": p, "keys": "<C-v>"}));
    ctl(h, "send-keys", json!({"pane": q, "keys": format!("P{pane_id}<CR>")}));
    until_text(h, &q, "END-forged");
    assert!(!text(h, &q).contains(&want), "another pane forging MMUX_PANE got the Mac image: {}", text(h, &q));
    ctl(h, "send-keys", json!({"pane": p, "keys": "<C-v>"}));
    let out = dock(&["exec", "-e", &format!("HOME={home}"), "-e", &format!("MMUX_PANE={pane_id}"), "-e", &format!("MMUXD_SOCKET={home}/d.sock"), &ctr, "sh", "-c", &format!("PATH={shim_dir}:$PATH xclip -selection clipboard -t image/png -o | sha256sum")]);
    assert!(!out.contains(&want), "a process outside every pane forging MMUX_PANE got the Mac image: {out}");
    println!("step 3: right after Ctrl+V, MMUX_PANE={pane_id} forged from another pane and from docker exec → not the image");
    // Ctrl+V, then the read: the Mac image, same sha
    ctl(h, "send-keys", json!({"pane": p, "keys": "<C-v>"}));
    ctl(h, "send-keys", json!({"pane": p, "keys": "y<CR>"}));
    until_text(h, &p, &format!("RC=0SHA={want}"));
    println!("step 3: no Ctrl+V → RC=1; Ctrl+V → RC=0 SHA={}", &want[..16]);
    h.core.shutdown();
    mmux_ffi::clip::set_provider(None);
}

// ================================================================ step 4

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

/// herdr's `terminal.paste_image` naming the atlas claude terminal: focus moves there and the app gets
/// the `paste_image` effect; Swift's answer to it (PasteBridge → `mmux_paste` for the focused pane) is the
/// same upload: atlas's paste dir, same sha, the path typed bracketed.
#[test]
fn step4_herdr_paste_image_drives_the_same_path() {
    use mmux_ffi::herdr::{self, StartOptions};
    use mmux_herdr::HerdrData;
    let _env = env_lock();
    let r = rig("mmp10d", "", "");
    let h = &r.h;
    let sh = claude_pane_sh(&r.root);
    let atlas = new_pane(h, "atlas", &sh, "? for shortcuts");
    // focus elsewhere first, so the command's {terminal} has to move it
    let local = mmux_ffi::hosts::local_name();
    let other = new_pane(h, &local, &sh, "? for shortcuts");
    h.core.command(&format!("focus pane {other}"));
    until("focus on the mac pane", T, || h.core.with_state(|s| s.focused_pane().map(|p| mmux_ffi::core::pane_key(&p))) == Some(other.clone()));

    let src = manifest().join("../mmux-herdr/tests/fixtures/px-home");
    let hh = r.root.join("herdr-home");
    copy_dir(&src, &hh);
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    herdr::start(&h.core, StartOptions { home: Some(hh.display().to_string()), layout: Some("pixel-hq".into()), ..Default::default() }, Arc::new(mmux_herdr::MonoMeasure)).expect("herdr starts");
    let run = herdr::running(&h.core).expect("running");
    run.handle.input(mmux_herdr::Input::Resize { w: 1440.0, h: 900.0, scale: 2.0 });
    let mut addr = String::new();
    until("atlas terminal in herdr's snapshot", T, || {
        let s = run.bridge.snapshot();
        match s.terminals.iter().find(|t| t["pane"].as_str() == Some(atlas.as_str())) {
            Some(t) => {
                addr = t["address"].as_str().unwrap_or_default().to_string();
                !addr.is_empty()
            }
            None => false,
        }
    });
    run.bridge.take_app_effects();
    let a2 = addr.clone();
    let diags = run
        .handle
        .call(
            move |e| {
                e.api().run("terminal.paste_image", &json!({ "terminal": a2 }));
                e.api().take_diags()
            },
            Some(Duration::from_secs(10)),
        )
        .expect("engine answers");
    assert!(diags.is_empty(), "{diags:?}");
    until("focus on the atlas terminal", T, || h.core.with_state(|s| s.focused_pane().map(|p| mmux_ffi::core::pane_key(&p))) == Some(atlas.clone()));
    assert_eq!(run.bridge.take_app_effects(), vec![mmux_herdr::Effect::App("paste_image".into())]);

    // what Swift does with the effect: the pasteboard's image → mmux_paste for the focused pane
    let img = png_encode(320, 240, &noise(320 * 240 * 3, 4));
    let f = r.root.join("pasted.png");
    std::fs::write(&f, &img).unwrap();
    let res = ctl(h, "paste-image", json!({"file": f.display().to_string()}));
    assert_eq!(res["result"]["host"], "atlas", "{res}");
    let p = res["result"]["paths"][0].as_str().unwrap().to_string();
    assert!(p.starts_with(&r.atlas.paste_dir().display().to_string()), "{p}");
    assert_eq!(sha_hex(&std::fs::read(&p).unwrap()), sha_hex(&img));
    until_text(h, &atlas, &format!("^[[200~{} ^[[201~", quoted(&p)));
    println!("step 4: herdr terminal.paste_image {addr} → paste_image → {p}");
    herdr::stop(&h.core);
    h.core.shutdown();
}

// ================================================================ text ⌘V

/// Text ⌘V (Swift `RootView` → `sink.paste` → `Core::paste`, the focused pane): bracketed when the pane
/// turned on mode 2004 (a claude pane on atlas), raw when it did not. The VM drives the real ⌘V
/// (scripts/os-e2e.sh part 4); its fixture panes can't show the brackets, this real pane does.
#[test]
fn text_paste_is_bracketed_only_when_the_pane_asks() {
    let _env = env_lock();
    let r = rig("mmp10t", "", "");
    let h = &r.h;
    let claude = new_pane(h, "atlas", &claude_pane_sh(&r.root), "? for shortcuts");
    h.core.paste(None, "echo 'a b'").expect("paste into the focused pane");
    until_text(h, &claude, "^[[200~echo 'a b'^[[201~");
    let plain = r.root.join("plain.sh");
    write_exec(&plain, "#!/bin/sh\necho PLAIN-READY\nexec cat\n");
    let p = new_pane(h, "atlas", &plain, "PLAIN-READY");
    h.core.paste(None, "echo 'c d'").expect("paste");
    until_text(h, &p, "echo 'c d'");
    assert!(!text(h, &p).contains("200~"), "no brackets without mode 2004: {}", text(h, &p));
    println!("text: claude pane ^[[200~…^[[201~, plain pane raw");
    h.core.shutdown();
}
