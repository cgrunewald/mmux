//! p05: the clipboard bridge, daemon side (CONTRACTS §12 items 1, 3):
//! `clip.get` parks, `clip.request` goes to subscribed clients, the first
//! `clip.reply` wins, timeout / no app / refusals, clip file lifetime, and the
//! Linux-only `xclip` / `wl-paste` shim dir on pane `PATH`.
//!
//! Every `clip.get` is made the way a shim makes it: by a process of the pane
//! (`mmuxd bridge` on two FIFOs, started by the pane's [`PANE_RUNNER`] shell).
//! A caller outside the pane, `$MMUX_PANE` forged or not, is refused (§12 item 6).
//!
//! Temp `HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME` for the
//! whole process (set before any daemon or `shim_dir()` call).

mod common;

use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

use common::*;
use mmux_proto::{
    error::ErrorCode,
    files::{m as fm, t as ft, ClipGetParams, ClipGetResult, ClipReplyParams, ClipRequest, FilePutBeginParams, FilePutChunkParams, FilePutCommitParams, FilePutResult, Purpose, CLIP_TIMEOUT_MS},
    handshake::caps,
    ids::PaneId,
    RpcError,
};
use mmuxd::{
    clip::{link_shims, shim_dir, CLIP_FILE_TTL_MS, MAX_PENDING_PER_PANE, SHIM_NAMES},
    testclient::{InPane, TestClient, PANE_RUNNER},
    Daemon,
};
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;

fn temp_home() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let d = tmpdir().keep();
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::env::set_var("HOME", d.join("home"));
        std::env::set_var("XDG_CACHE_HOME", d.join("cache"));
        std::env::set_var("XDG_DATA_HOME", d.join("data"));
        std::env::set_var("XDG_CONFIG_HOME", d.join("config"));
        d
    })
}

fn sha(b: &[u8]) -> String { Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect() }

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

struct Rig {
    env: Env,
    dir: PathBuf,
    /// Subscribed to `clip.request` (the app).
    app: TestClient,
    session: mmux_proto::ids::SessionId,
    /// Runs [`PANE_RUNNER`]: its processes are the pane's.
    pane: PaneId,
}

/// Daemon with its own paste dir, one runner pane, an app client subscribed to `clip.request`.
async fn rig() -> Rig {
    temp_home();
    let env = start().await;
    let dir = env.dir.path().join("cache/mmux/paste");
    assert!(env.daemon.files.set_dir(dir.clone()));
    let mut app = env.client().await;
    let s = session(&mut app, None).await;
    let pane = runner(&mut app, s).await;
    subscribe(&mut app, &[ft::ClipRequest::NAME]).await;
    Rig { env, dir, app, session: s, pane }
}

/// A [`PANE_RUNNER`] pane, once its loop runs.
async fn runner(c: &mut TestClient, s: mmux_proto::ids::SessionId) -> PaneId {
    let p = spawn(c, s, sh(PANE_RUNNER), (200, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("RUNNER-READY")).await, "runner pane");
    p.pane.id
}

use mmux_proto::events::Topic;

type Got = (Result<ClipGetResult, RpcError>, Duration);

/// A shim in `runner`'s pane: `clip.get` on its own connection, in the background.
fn shim(sock: &Path, runner: PaneId, p: ClipGetParams) -> JoinHandle<Got> {
    let sock = sock.to_path_buf();
    tokio::spawn(async move {
        let mut w = TestClient::connect(&sock).await.unwrap();
        w.hello().await.unwrap();
        let inp = InPane::bridge(Path::new(env!("CARGO_BIN_EXE_mmuxd")), &sock.parent().unwrap().join("inpane")).unwrap();
        let _: mmux_proto::methods::Empty = w.ok::<mmux_proto::methods::m::PaneWrite>(&mmux_proto::methods::PaneWriteParams { pane: runner, bytes: inp.line.clone() }).await;
        let mut c = inp.connect(T).await.unwrap();
        c.hello().await.unwrap();
        let t0 = Instant::now();
        let r = c.call::<fm::ClipGet>(&p).await.unwrap();
        (r, t0.elapsed())
    })
}

/// `clip.get` from this test process: outside every pane.
fn outside(sock: &Path, p: ClipGetParams) -> JoinHandle<Got> {
    let sock = sock.to_path_buf();
    tokio::spawn(async move {
        let mut c = TestClient::connect(&sock).await.unwrap();
        c.hello().await.unwrap();
        let t0 = Instant::now();
        let r = c.call::<fm::ClipGet>(&p).await.unwrap();
        (r, t0.elapsed())
    })
}

fn get_png(pane: PaneId) -> ClipGetParams { ClipGetParams { pane, mime: Some("image/png".into()), list: false } }

/// The next `clip.request` the client sees that isn't in `seen`.
async fn next_request(c: &mut TestClient, seen: &[u64]) -> ClipRequest {
    let pick = |c: &TestClient| c.events.iter().filter_map(|e| e.decode::<ft::ClipRequest>().ok()).find(|r| !seen.contains(&r.id));
    assert!(c.wait_until(T, |c| pick(c).is_some()).await, "no clip.request");
    pick(c).unwrap()
}

/// file.put (purpose Clip) of `data`.
async fn upload(c: &mut TestClient, data: &[u8]) -> FilePutResult {
    let p = FilePutBeginParams { name: "clipboard.png".into(), size: data.len() as u64, sha256: sha(data), mime: "image/png".into(), purpose: Purpose::Clip };
    let b = c.ok::<fm::FilePutBegin>(&p).await;
    if b.have.is_none() {
        for (i, ch) in data.chunks(b.chunk as usize).enumerate() {
            let _ = c.ok::<fm::FilePutChunk>(&FilePutChunkParams { upload: b.upload.clone(), offset: (i * b.chunk as usize) as u64, data: ch.to_vec() }).await;
        }
    }
    c.ok::<fm::FilePutCommit>(&FilePutCommitParams { upload: b.upload }).await
}

async fn reply(c: &mut TestClient, p: &ClipReplyParams) -> Result<(), RpcError> { c.call::<fm::ClipReply>(p).await.unwrap().map(|_| ()) }

fn ok_png(id: u64, path: &str) -> ClipReplyParams { ClipReplyParams { id, ok: true, types: vec!["image/png".into()], path: Some(path.into()), error: None } }

#[tokio::test(flavor = "multi_thread")]
async fn caps_include_clip() {
    temp_home();
    assert!(Daemon::caps().iter().any(|c| c == caps::CLIP));
    let env = start().await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    assert!(c.hello().await.unwrap().caps.iter().any(|c| c == caps::CLIP));
    assert_eq!(env.daemon.clip.timeout_ms(), CLIP_TIMEOUT_MS);
    assert_eq!(CLIP_TIMEOUT_MS, 5_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn reply_with_uploaded_png_reaches_the_shim() {
    let mut r = rig().await;
    let img = png(300 * 1024, 7);
    let sh = shim(&r.env.sock, r.pane, get_png(r.pane));
    let req = next_request(&mut r.app, &[]).await;
    assert_eq!((req.pane, req.mime.as_deref(), req.list), (r.pane, Some("image/png"), false));
    let up = upload(&mut r.app, &img).await;
    reply(&mut r.app, &ok_png(req.id, &up.path)).await.unwrap();
    let (got, _) = sh.await.unwrap();
    let got = got.unwrap();
    assert_eq!(got.types, vec!["image/png".to_string()]);
    let path = PathBuf::from(got.path.unwrap());
    assert_eq!(path.parent().unwrap(), r.dir.join("clip"), "clip files live in <paste dir>/clip");
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&img));
    assert_eq!(r.env.daemon.clip.pending(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replies_first_wins() {
    let mut r = rig().await;
    let mut app2 = r.env.client().await;
    subscribe(&mut app2, &["clip.*"]).await;
    let (a, b) = (png(40_000, 1), png(50_000, 2));
    let up_a = upload(&mut r.app, &a).await;
    let up_b = upload(&mut app2, &b).await;

    let sh = shim(&r.env.sock, r.pane, get_png(r.pane));
    let req = next_request(&mut r.app, &[]).await;
    assert!(app2.wait_until(T, |c| c.has_event("clip.request", |_| true)).await, "every subscribed client gets the request");
    reply(&mut r.app, &ok_png(req.id, &up_a.path)).await.unwrap();
    reply(&mut app2, &ok_png(req.id, &up_b.path)).await.unwrap(); // late: accepted, ignored
    let (got, _) = sh.await.unwrap();
    let path = got.unwrap().path.unwrap();
    // Read after both replies: the late one must not have touched the shim's file.
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&a), "first reply wins");
    let clips: Vec<_> = std::fs::read_dir(r.dir.join("clip")).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(clips, vec![PathBuf::from(&path)], "the late reply leaves no file");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_reply_times_out() {
    let r = rig().await;
    r.env.daemon.clip.set_timeout_ms(300);
    let (got, took) = shim(&r.env.sock, r.pane, get_png(r.pane)).await.unwrap();
    assert_eq!(got.unwrap_err().code, ErrorCode::Timeout);
    assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(3), "{took:?}");
    assert_eq!(r.env.daemon.clip.pending(), 0, "the waiter is gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_subscribed_client_is_not_found() {
    temp_home();
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let pane = runner(&mut c, s).await;
    subscribe(&mut c, &["pane.*"]).await; // subscribed, but not to clip.request
    let (got, took) = shim(&env.sock, pane, get_png(pane)).await.unwrap();
    let e = got.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (ErrorCode::NotFound, "no app attached"));
    assert!(took < Duration::from_secs(1), "answers at once, no wait: {took:?}");

    // The app comes, then goes: NotFound again.
    let mut app = env.client().await;
    subscribe(&mut app, &["clip.request"]).await;
    env.daemon.clip.set_timeout_ms(200);
    assert_eq!(shim(&env.sock, pane, get_png(pane)).await.unwrap().0.unwrap_err().code, ErrorCode::Timeout);
    drop(app);
    let mut gone = false;
    for _ in 0..50 {
        if shim(&env.sock, pane, get_png(pane)).await.unwrap().0.unwrap_err().message == "no app attached" {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "a closed app connection doesn't count");
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_listed_and_unknown_pane() {
    let mut r = rig().await;
    // ok:false → NotFound with the app's reason.
    let sh = shim(&r.env.sock, r.pane, get_png(r.pane));
    let req = next_request(&mut r.app, &[]).await;
    reply(&mut r.app, &ClipReplyParams { id: req.id, ok: false, error: Some("no image".into()), ..Default::default() }).await.unwrap();
    let e = sh.await.unwrap().0.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (ErrorCode::NotFound, "no image"));

    // list → types only.
    let sh = shim(&r.env.sock, r.pane, ClipGetParams { pane: r.pane, mime: None, list: true });
    let req2 = next_request(&mut r.app, &[req.id]).await;
    assert!(req2.list);
    reply(&mut r.app, &ClipReplyParams { id: req2.id, ok: true, types: vec!["image/png".into(), "TARGETS".into()], ..Default::default() }).await.unwrap();
    let got = sh.await.unwrap().0.unwrap();
    assert_eq!((got.types.len(), got.path), (2, None));

    // Unknown pane.
    let e = shim(&r.env.sock, r.pane, get_png(PaneId::new())).await.unwrap().0.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_paths_and_unsubscribed_replies_are_refused() {
    let mut r = rig().await;
    let img = png(10_000, 3);
    let up = upload(&mut r.app, &img).await;
    let sh = shim(&r.env.sock, r.pane, get_png(r.pane));
    let req = next_request(&mut r.app, &[]).await;

    // Not subscribed → PermissionDenied.
    let mut other = r.env.client().await;
    assert_eq!(reply(&mut other, &ok_png(req.id, &up.path)).await.unwrap_err().code, ErrorCode::PermissionDenied);
    // Outside the paste dir, relative, a symlink inside it → InvalidParams, waiter kept.
    let outside = r.env.dir.path().join("secret.png");
    std::fs::write(&outside, b"secret").unwrap();
    let link = r.dir.join("aaaaaaaa-link.png");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    for bad in [outside.to_str().unwrap(), "clipboard.png", link.to_str().unwrap(), "/etc/hosts"] {
        assert_eq!(reply(&mut r.app, &ok_png(req.id, bad)).await.unwrap_err().code, ErrorCode::InvalidParams, "{bad}");
    }
    assert_eq!(r.env.daemon.clip.pending(), 1);
    reply(&mut r.app, &ok_png(req.id, &up.path)).await.unwrap();
    let got = sh.await.unwrap().0.unwrap();
    assert_eq!(sha(&std::fs::read(got.path.unwrap()).unwrap()), sha(&img));
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_reads_per_pane_are_capped() {
    let mut r = rig().await;
    r.env.daemon.clip.set_timeout_ms(3_000);
    let mut seen = Vec::new();
    let mut held = Vec::new();
    for _ in 0..MAX_PENDING_PER_PANE {
        held.push(shim(&r.env.sock, r.pane, get_png(r.pane)));
        seen.push(next_request(&mut r.app, &seen).await.id);
    }
    let e = shim(&r.env.sock, r.pane, get_png(r.pane)).await.unwrap().0.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);
    for id in seen {
        reply(&mut r.app, &ClipReplyParams { id, ok: false, ..Default::default() }).await.unwrap();
    }
    for h in held {
        assert_eq!(h.await.unwrap().0.unwrap_err().code, ErrorCode::NotFound);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn clip_files_are_deleted_after_the_ttl() {
    assert_eq!(CLIP_FILE_TTL_MS, 60_000);
    let mut r = rig().await;
    r.env.daemon.clip.set_file_ttl_ms(300);
    let img = png(20_000, 4);
    let up = upload(&mut r.app, &img).await;
    let sh = shim(&r.env.sock, r.pane, get_png(r.pane));
    let req = next_request(&mut r.app, &[]).await;
    reply(&mut r.app, &ok_png(req.id, &up.path)).await.unwrap();
    let path = PathBuf::from(sh.await.unwrap().0.unwrap().path.unwrap());
    assert!(path.exists());
    let t0 = Instant::now();
    while path.exists() && t0.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!path.exists(), "clip file still there after the TTL");
    assert!(Path::new(&up.path).exists(), "the upload itself stays (paste dir retention)");
}

/// §12 item 6: `$MMUX_PANE` is only a claim. A caller outside the pane (this test process: another
/// session, no terminal) or a process of another pane naming it is refused at once, before the app
/// is asked (so not even right after a Ctrl+V); the pane's own process is served.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_process_of_the_pane_is_served() {
    let mut r = rig().await;
    let other = runner(&mut r.app, r.session).await;
    for (who, h) in [("outside", outside(&r.env.sock, get_png(r.pane))), ("another pane", shim(&r.env.sock, other, get_png(r.pane)))] {
        let (got, took) = h.await.unwrap();
        let e = got.expect_err(who);
        assert_eq!(e.code, ErrorCode::PermissionDenied, "{who}: {e:?}");
        assert!(e.message.contains(&format!("not a process of pane {}", r.pane)), "{who}: {}", e.message);
        assert!(took < Duration::from_secs(1), "{who}: refused at once: {took:?}");
    }
    assert!(!r.app.wait_until(Duration::from_millis(300), |c| c.has_event(ft::ClipRequest::NAME, |_| true)).await, "a refused caller never reaches the app");
    assert_eq!(r.env.daemon.clip.pending(), 0);

    // the pane's own process (and the other pane, for itself)
    let img = png(20_000, 9);
    let up = upload(&mut r.app, &img).await;
    let mut seen = vec![];
    for pane in [r.pane, other] {
        let sh = shim(&r.env.sock, pane, get_png(pane));
        let req = next_request(&mut r.app, &seen).await;
        seen.push(req.id);
        assert_eq!(req.pane, pane);
        reply(&mut r.app, &ok_png(req.id, &up.path)).await.unwrap();
        let got = sh.await.unwrap().0.unwrap();
        assert_eq!(sha(&std::fs::read(got.path.unwrap()).unwrap()), sha(&img));
    }
}

#[test]
fn link_shims_links_and_replaces_stale_links() {
    let d = tmpdir();
    let dir = d.path().join("shim/bin");
    let (old, new) = (d.path().join("mmux-old"), d.path().join("mmux-new"));
    link_shims(&dir, &old).unwrap();
    link_shims(&dir, &new).unwrap();
    for n in SHIM_NAMES {
        assert_eq!(std::fs::read_link(dir.join(n)).unwrap(), new, "{n}");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), SHIM_NAMES.len(), "no temp files left");
}

/// Linux: the shim dir exists, links → this executable, and pane PATH starts with it.
/// Elsewhere: no shim dir, nothing linked, PATH untouched. DISPLAY is never invented.
#[tokio::test(flavor = "multi_thread")]
async fn shim_dir_and_pane_path() {
    let root = temp_home();
    let want = root.join("data/mmux/shim/bin");
    let env = start().await;
    let mut c = env.client().await;
    let s = session(&mut c, None).await;
    let p = spawn(&mut c, s, sh("printf 'P=%s|S=%s|D=%s|W=%s|END\\n' \"$PATH\" \"$MMUX_SHIM_DIR\" \"${DISPLAY-unset}\" \"${WAYLAND_DISPLAY-unset}\"; sleep 30"), (400, 24)).await;
    assert!(c.wait_until(T, |c| c.text(p.channel).contains("|END")).await, "{}", c.text(p.channel));
    let out = c.text(p.channel);
    let field = |k: &str| out.split(&format!("{k}=")).nth(1).and_then(|r| r.split('|').next()).unwrap_or_default().trim().to_owned();
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| "unset".into());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".into());
    assert_eq!((field("D"), field("W")), (display, wayland), "pane DISPLAY / WAYLAND_DISPLAY are the daemon's own");
    if cfg!(target_os = "linux") {
        assert_eq!(shim_dir(), Some(want.clone()));
        let exe = std::env::current_exe().unwrap();
        for n in SHIM_NAMES {
            assert_eq!(std::fs::read_link(want.join(n)).unwrap(), exe, "{n}");
        }
        assert!(field("P").starts_with(&format!("{}:", want.display())), "PATH: {}", field("P"));
        assert_eq!(field("S"), want.display().to_string());
    } else {
        assert_eq!(shim_dir(), None);
        assert!(!root.join("data/mmux/shim").exists(), "no shim dir off Linux");
        assert!(!field("P").contains("shim/bin"), "PATH: {}", field("P"));
        assert_eq!(field("S"), "");
    }
}
