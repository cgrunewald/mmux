//! p06: the clipboard shim as the built `mmux` binary run through links named
//! `xclip` / `wl-paste` (CONTRACTS §12 items 1, 2), against an in-process mmuxd
//! and a test client playing the app (subscribed to `clip.request`).
//!
//! ```text
//!  <tmp>/shim/{xclip,wl-paste} -> mmux       PATH = shim : fake-bin (a recording `xclip`) | empty
//!  shim ─clip.get{pane}─▶ mmuxd ─clip.request─▶ app (this test) ─file.put + clip.reply─▶ shim stdout
//! ```
//!
//! A shim that reaches the bridge runs **in the pane** (typed into a `PANE_RUNNER` pane), as an
//! agent's `xclip` does; one run by this test with `$MMUX_PANE` set is outside it and refused (§12.6).
//!
//! Temp `HOME` / `XDG_*` for the whole process; `DISPLAY` / `WAYLAND_DISPLAY` removed.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::Duration,
};

use mmux_proto::{
    events::Topic,
    files::{m as fm, t as ft, ClipReplyParams, ClipRequest, FilePutBeginParams, FilePutChunkParams, FilePutCommitParams, Purpose},
    ids::PaneId,
    methods::{m, Empty, HostSubscribeParams, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmuxd::{
    server,
    testclient::{shq, TestClient, PANE_RUNNER},
    Config, Daemon,
};
use tokio::io::AsyncWriteExt;

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
/// f65: ceilings of condition waits (each returns as soon as its condition holds). A loaded
/// machine (load 15–40) only slows these down; 10 / 15 s failed at 10.2 s under load.
const WAIT: Duration = Duration::from_secs(45);
/// A shim run; an exec loop (forwarding to itself) never ends and hits this.
const RUN: Duration = Duration::from_secs(45);

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// Temp HOME / XDG dirs for this process (the daemon links its shim dir under XDG_DATA_HOME on Linux).
fn temp_home() {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let d = tmp("mcs").keep();
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::env::set_var("HOME", d.join("home"));
        for (k, v) in [("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state")] {
            std::env::set_var(k, d.join(v));
        }
        d
    });
}

fn png(n: usize, seed: u32) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        v.push(x as u8);
    }
    v.truncate(n);
    v
}

fn sha(b: &[u8]) -> String {
    // sha256 via the system tool (no new dev-dependency); byte equality is asserted too
    let tool = if Path::new("/usr/bin/shasum").exists() { ["shasum", "-a", "256"].as_slice() } else { ["sha256sum"].as_slice() };
    let mut c = std::process::Command::new(tool[0]).args(&tool[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), b).unwrap();
    let o = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap_or_default().to_owned()
}

struct Rig {
    dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
    app: TestClient,
    session: mmux_proto::ids::SessionId,
    /// Runs `PANE_RUNNER`.
    pane: PaneId,
    shim: PathBuf,
}

/// A shim run typed into a runner pane: its files in the rig dir.
struct InPane {
    rc: PathBuf,
    out: PathBuf,
    err: PathBuf,
}

/// f65: one exec of the `mmux` binary per test process before anything is timed: the first exec
/// of a fresh build waits on macOS's assessment of the file (3 s+ for this ~140 MB debug binary
/// at load 40), which otherwise lands inside a shim run.
fn warm_mmux() {
    static WARM: OnceLock<()> = OnceLock::new();
    WARM.get_or_init(|| {
        let st = std::process::Command::new(MMUX).arg("--version").env("MMUX_AGENTS_TTY", "0").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().expect("mmux --version");
        assert!(st.success(), "mmux --version");
    });
}

async fn rig() -> Rig {
    temp_home();
    warm_mmux(); // f65
    let dir = tmp("mcs");
    let mut cfg = Config::new(dir.path().join("d.sock"));
    cfg.state_dir = dir.path().join("state");
    cfg.shell_integration_dir = Some(dir.path().join("si"));
    cfg.plugins_dir = Some(dir.path().join("plugins"));
    let sock = cfg.socket.clone();
    let daemon = Daemon::new(cfg);
    assert!(daemon.files.set_dir(dir.path().join("paste")));
    tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
    let mut app = TestClient::connect(&sock).await.unwrap();
    app.hello().await.unwrap();
    let s = app.ok::<m::SessionCreate>(&SessionCreateParams { name: "t".into(), worktree: None, cwd: None }).await.id;
    let pane = runner(&mut app, s).await;
    let _: Empty = app.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: vec![ft::ClipRequest::NAME.into()] }).await;
    let shim = dir.path().join("shim");
    std::fs::create_dir_all(&shim).unwrap();
    for n in ["xclip", "wl-paste"] {
        std::os::unix::fs::symlink(MMUX, shim.join(n)).unwrap();
    }
    Rig { dir, sock, _daemon: daemon, app, session: s, pane, shim }
}

/// A `PANE_RUNNER` pane, once its loop runs.
async fn runner(app: &mut TestClient, s: mmux_proto::ids::SessionId) -> PaneId {
    let argv = vec!["/bin/sh".into(), "-c".into(), PANE_RUNNER.into()];
    let p = PaneSpawnParams { session: s, kind: PaneKind::Command, argv: Some(argv), cwd: None, env: None, size: Size { cols: 200, rows: 24 }, private: false };
    let r = app.ok::<m::PaneSpawn>(&p).await;
    app.credit(r.channel, app.window).await.unwrap();
    assert!(app.wait_until(WAIT, |c| c.text(r.channel).contains("RUNNER-READY")).await, "runner pane");
    r.pane.id
}

impl Rig {
    /// Run the shim as `name` inside `pane` (a child of its shell), PATH = shim dir + `later`;
    /// `forge`: `MMUX_PANE` set to another pane than the one it runs in.
    async fn in_pane(&mut self, pane: PaneId, name: &str, args: &[&str], later: &[&Path], stdin: &[u8], forge: Option<PaneId>) -> InPane {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = self.dir.path().join("runs");
        std::fs::create_dir_all(&d).unwrap();
        let f = |k: &str| d.join(format!("{k}.{n}"));
        std::fs::write(f("in"), stdin).unwrap();
        let empty = self.dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let path = std::env::join_paths(std::iter::once(self.shim.as_path()).chain(later.iter().copied()).chain([empty.as_path()])).unwrap();
        let q = |p: &Path| shq(&p.to_string_lossy());
        let script = format!(
            "unset DISPLAY WAYLAND_DISPLAY\nexport PATH={} MMUX_SHIM_DIR={}\n{}{} {} <{} >{} 2>{}\necho $? > {}.tmp && /bin/mv {}.tmp {}\n",
            shq(&path.to_string_lossy()),
            q(&self.shim),
            forge.map(|p| format!("MMUX_PANE={p} ")).unwrap_or_default(),
            q(&self.shim.join(name)),
            args.iter().map(|a| shq(a)).collect::<Vec<_>>().join(" "),
            q(&f("in")),
            q(&f("out")),
            q(&f("err")),
            q(&f("rc")),
            q(&f("rc")),
            q(&f("rc")),
        );
        let sh = d.join(format!("run.{n}.sh"));
        std::fs::write(&sh, script).unwrap();
        let w = mmux_proto::methods::PaneWriteParams { pane, bytes: format!("{}\n", sh.display()).into_bytes() };
        let _: Empty = self.app.ok::<m::PaneWrite>(&w).await;
        InPane { rc: f("rc"), out: f("out"), err: f("err") }
    }

    /// `<dir>/fake/xclip`: records its argv (one per line) and stdin.
    fn fake_xclip(&self) -> PathBuf {
        let bin = self.dir.path().join("fake");
        std::fs::create_dir_all(&bin).unwrap();
        let log = self.dir.path().join("fake.log");
        let f = bin.join("xclip");
        std::fs::write(&f, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}'\n/bin/cat > '{0}.stdin'\necho real-xclip\n", log.display())).unwrap();
        std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        bin
    }

    fn fake_log(&self) -> Option<(String, String)> {
        let l = self.dir.path().join("fake.log");
        Some((std::fs::read_to_string(&l).ok()?, std::fs::read_to_string(l.with_extension("log.stdin")).ok()?))
    }

    /// The shim as `name` (via the link in the shim dir), PATH = shim dir + `later`.
    fn cmd(&self, name: &str, args: &[&str], later: &[&Path], pane: bool) -> tokio::process::Command {
        let empty = self.dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let path = std::env::join_paths(std::iter::once(self.shim.as_path()).chain(later.iter().copied()).chain([empty.as_path()])).unwrap();
        let mut c = tokio::process::Command::new(self.shim.join(name));
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        c.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").env_remove("MMUX_PANE");
        c.env("PATH", path).env("MMUX_SHIM_DIR", &self.shim).env("MMUXD_SOCKET", &self.sock);
        if pane {
            c.env("MMUX_PANE", self.pane.to_string());
        }
        c
    }

    /// The next `clip.request` not in `seen`.
    async fn request(&mut self, seen: &[u64]) -> ClipRequest {
        let pick = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<ft::ClipRequest>().ok()).find(|r| !seen.contains(&r.id));
        assert!(self.app.wait_until(WAIT, |c| pick(c).is_some()).await, "no clip.request");
        pick(&self.app).unwrap()
    }

    /// file.put (purpose Clip) of `data` → its path.
    async fn upload(&mut self, data: &[u8]) -> String {
        let c = &mut self.app;
        let p = FilePutBeginParams { name: "clipboard.png".into(), size: data.len() as u64, sha256: sha(data), mime: "image/png".into(), purpose: Purpose::Clip };
        let b = c.ok::<fm::FilePutBegin>(&p).await;
        if b.have.is_none() {
            for (i, ch) in data.chunks(b.chunk as usize).enumerate() {
                let _ = c.ok::<fm::FilePutChunk>(&FilePutChunkParams { upload: b.upload.clone(), offset: (i * b.chunk as usize) as u64, data: ch.to_vec() }).await;
            }
        }
        c.ok::<fm::FilePutCommit>(&FilePutCommitParams { upload: b.upload }).await.path
    }

    async fn reply(&mut self, p: ClipReplyParams) { self.app.call::<fm::ClipReply>(&p).await.unwrap().unwrap(); }
}

struct Out {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl InPane {
    async fn finish(self) -> Out {
        let t0 = std::time::Instant::now();
        let code = loop {
            if let Ok(s) = std::fs::read_to_string(&self.rc) {
                break s.trim().parse().unwrap();
            }
            if t0.elapsed() >= RUN {
                let d = self.rc.parent().unwrap();
                let files: Vec<String> = std::fs::read_dir(d).unwrap().flatten().map(|e| format!("{}: {:?}", e.file_name().to_string_lossy(), std::fs::read_to_string(e.path()).unwrap_or_default().chars().take(300).collect::<String>())).collect();
                panic!("shim in the pane hung (exec loop?): {files:#?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        Out { code, stdout: std::fs::read(&self.out).unwrap(), stderr: std::fs::read_to_string(&self.err).unwrap() }
    }
}

async fn finish(child: tokio::process::Child) -> Out {
    let o = tokio::time::timeout(RUN, child.wait_with_output()).await.expect("shim hung (exec loop?)").unwrap();
    Out { code: o.status.code().unwrap_or(-1), stdout: o.stdout, stderr: String::from_utf8_lossy(&o.stderr).into_owned() }
}

async fn run(mut c: tokio::process::Command, stdin: &[u8]) -> Out {
    let mut child = c.spawn().unwrap();
    let mut i = child.stdin.take().unwrap();
    let _ = i.write_all(stdin).await;
    drop(i);
    finish(child).await
}

#[tokio::test(flavor = "multi_thread")]
async fn image_png_reaches_stdout_sha_equal() {
    let mut r = rig().await;
    let img = png(700 * 1024, 3);
    let mut seen = vec![];
    for (name, args) in [("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"][..]), ("wl-paste", &["--type", "image/png"][..])] {
        let run = r.in_pane(r.pane, name, args, &[], b"", None).await;
        let req = r.request(&seen).await;
        seen.push(req.id);
        assert_eq!((req.pane, req.mime.as_deref(), req.list), (r.pane, Some("image/png"), false), "{name}");
        let path = r.upload(&img).await;
        r.reply(ClipReplyParams { id: req.id, ok: true, types: vec!["image/png".into()], path: Some(path), error: None }).await;
        let o = run.finish().await;
        assert_eq!(o.code, 0, "{name}: {}", o.stderr);
        assert_eq!(sha(&o.stdout), sha(&img), "{name}: sha");
        assert!(o.stdout == img, "{name}: bytes");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn targets_list_image_png() {
    let mut r = rig().await;
    let mut seen = vec![];
    for (name, args) in [("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"][..]), ("wl-paste", &["--list-types"][..])] {
        let run = r.in_pane(r.pane, name, args, &[], b"", None).await;
        let req = r.request(&seen).await;
        seen.push(req.id);
        assert!(req.list && req.mime.is_none(), "{name}");
        r.reply(ClipReplyParams { id: req.id, ok: true, types: vec!["TARGETS".into(), "image/png".into()], path: None, error: None }).await;
        let o = run.finish().await;
        assert_eq!(o.code, 0, "{name}: {}", o.stderr);
        let out = String::from_utf8(o.stdout).unwrap();
        assert!(out.lines().any(|l| l == "image/png"), "{name}: {out:?}");
        assert!(out.ends_with('\n'), "one type per line");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_reply_exits_1_with_empty_stdout() {
    let mut r = rig().await;
    let run = r.in_pane(r.pane, "xclip", &["-selection", "clipboard", "-t", "image/png", "-o"], &[], b"", None).await;
    let req = r.request(&[]).await;
    r.reply(ClipReplyParams { id: req.id, ok: false, error: Some("no image".into()), ..Default::default() }).await;
    let o = run.finish().await;
    assert_eq!(o.code, 1);
    assert!(o.stdout.is_empty());
    assert!(o.stderr.contains("not available"), "{}", o.stderr);
}

/// Copy-in (and other untouched calls) go to the next real xclip, args unchanged, never the shim again.
#[tokio::test(flavor = "multi_thread")]
async fn copy_in_is_forwarded_to_the_real_xclip() {
    let r = rig().await;
    let fake = r.fake_xclip();
    let args = ["-selection", "clipboard", "-i", "-t", "text/plain"];
    // the shim dir also appears again later under another spelling: still skipped
    let again = r.shim.join(".");
    let o = run(r.cmd("xclip", &args, &[&again, &fake], true), b"hello").await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "real-xclip\n");
    let (argv, stdin) = r.fake_log().expect("real xclip ran");
    assert_eq!(argv, args.iter().map(|a| format!("{a}\n")).collect::<String>(), "identical args");
    assert_eq!(stdin, "hello");
}

/// A handled request outside a pane, or when no app can answer, is the real tool's too.
#[tokio::test(flavor = "multi_thread")]
async fn no_pane_or_no_daemon_forwards() {
    let r = rig().await;
    let fake = r.fake_xclip();
    let args = ["-selection", "clipboard", "-t", "image/png", "-o"];
    let o = run(r.cmd("xclip", &args, &[&fake], false), b"").await;
    assert_eq!((o.code, String::from_utf8_lossy(&o.stdout).into_owned()), (0, "real-xclip\n".into()), "{}", o.stderr);
    let mut c = r.cmd("xclip", &args, &[&fake], true);
    c.env("MMUXD_SOCKET", r.dir.path().join("nope.sock"));
    let o = run(c, b"").await;
    assert_eq!((o.code, String::from_utf8_lossy(&o.stdout).into_owned()), (0, "real-xclip\n".into()), "{}", o.stderr);
    assert_eq!(r.fake_log().unwrap().0, args.iter().map(|a| format!("{a}\n")).collect::<String>());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_real_tool_exits_1() {
    let r = rig().await;
    for (name, args) in [("xclip", &["-selection", "clipboard", "-i"][..]), ("wl-paste", &["--primary"][..])] {
        let o = run(r.cmd(name, args, &[], true), b"x").await;
        assert_eq!(o.code, 1, "{name}");
        assert!(o.stdout.is_empty());
        assert!(o.stderr.contains("no clipboard"), "{name}: {}", o.stderr);
    }
}

/// The bridge says no (off by default, no Ctrl+V, rate limited): a Linux desktop's own clipboard must
/// still work, so the shim runs the real xclip / wl-paste, args unchanged, instead of exiting 1.
#[tokio::test(flavor = "multi_thread")]
async fn denied_reply_with_a_real_tool_forwards_to_it() {
    let mut r = rig().await;
    let fake = r.fake_xclip();
    let args = ["-selection", "clipboard", "-t", "image/png", "-o"];
    let run = r.in_pane(r.pane, "xclip", &args, &[&fake], b"", None).await;
    let req = r.request(&[]).await;
    r.reply(ClipReplyParams { id: req.id, ok: false, error: Some("clipboard bridge is off ([paste] clipboard_bridge)".into()), ..Default::default() }).await;
    let o = run.finish().await;
    assert_eq!((o.code, String::from_utf8_lossy(&o.stdout).into_owned()), (0, "real-xclip\n".into()), "{}", o.stderr);
    assert_eq!(r.fake_log().unwrap().0, args.iter().map(|a| format!("{a}\n")).collect::<String>());
}

/// §12.6: `$MMUX_PANE` is only a claim. A process outside the pane (here: this test's child, as cron or
/// a script would be) or in another pane that sets it to the pane is refused by the daemon before the app
/// is asked (the app here would say yes to anything), and the shim runs the real xclip as for any "no".
/// The same request from inside the pane is served.
#[tokio::test(flavor = "multi_thread")]
async fn forged_mmux_pane_is_refused_and_falls_through() {
    let mut r = rig().await;
    let fake = r.fake_xclip();
    let args = ["-selection", "clipboard", "-t", "image/png", "-o"];
    let o = run(r.cmd("xclip", &args, &[&fake], true), b"").await;
    assert_eq!((o.code, String::from_utf8_lossy(&o.stdout).into_owned()), (0, "real-xclip\n".into()), "outside: {}", o.stderr);
    let other = runner(&mut r.app, r.session).await;
    let o = r.in_pane(other, "xclip", &args, &[&fake], b"", Some(r.pane)).await.finish().await;
    assert_eq!((o.code, String::from_utf8_lossy(&o.stdout).into_owned()), (0, "real-xclip\n".into()), "another pane: {}", o.stderr);
    assert!(!r.app.wait_until(Duration::from_millis(300), |c| c.has_event(ft::ClipRequest::NAME, |_| true)).await, "a forged MMUX_PANE never reaches the app");

    let img = png(64 * 1024, 5);
    let run = r.in_pane(r.pane, "xclip", &args, &[&fake], b"", None).await;
    let req = r.request(&[]).await;
    assert_eq!(req.pane, r.pane);
    let path = r.upload(&img).await;
    r.reply(ClipReplyParams { id: req.id, ok: true, types: vec!["image/png".into()], path: Some(path), error: None }).await;
    let o = run.finish().await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(o.stdout == img, "inside the pane: the image");
}
