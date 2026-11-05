//! p02: `file.put.*` into the paste dir (CONTRACTS §10): chunks, sha check,
//! dedupe, limits, sanitized names, connection/idle aborts, cleanup.
//!
//! Every test runs with a temp `HOME` + `XDG_CACHE_HOME` (set once for the
//! process) and, except the default-dir test, its own paste dir.

mod common;

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, SystemTime},
};

use common::*;
use mmux_proto::{
    error::ErrorCode,
    files::{m as fm, FilePutAbortParams, FilePutBeginParams, FilePutBeginResult, FilePutChunkParams, FilePutCommitParams, FilePutResult, Purpose, CHUNK, MAX_FILE, MAX_UPLOADS},
    frame::Frame,
    handshake::caps,
    value::to_value,
    Envelope, Request, RpcError,
};
use mmuxd::{
    files::{cleanup, paste_dir, safe_name, Cleaned},
    testclient::TestClient,
    Daemon,
};
use sha2::{Digest, Sha256};

/// Temp HOME + XDG_CACHE_HOME for the whole test process (never the real caches).
fn temp_home() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let d = tmpdir().keep();
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::env::set_var("HOME", d.join("home"));
        std::env::set_var("XDG_CACHE_HOME", d.join("cache"));
        d
    })
}

fn sha(b: &[u8]) -> String { Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect() }

/// `n` bytes starting with the PNG signature, deterministic filler.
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

fn begin_p(name: &str, data: &[u8]) -> FilePutBeginParams {
    FilePutBeginParams { name: name.into(), size: data.len() as u64, sha256: sha(data), mime: "image/png".into(), purpose: Purpose::Paste }
}

/// A daemon with its own paste dir `<tmp>/cache/mmux/paste` (`keep_days` from `cfg`).
async fn start_own(cfg: impl FnOnce(&mut mmuxd::Config)) -> (Env, PathBuf) {
    temp_home();
    let env = start_with(cfg).await;
    let dir = env.dir.path().join("cache/mmux/paste");
    assert!(env.daemon.files.set_dir(dir.clone()));
    (env, dir)
}

async fn begin(c: &mut TestClient, p: &FilePutBeginParams) -> Result<FilePutBeginResult, RpcError> { c.call::<fm::FilePutBegin>(p).await.unwrap() }

async fn chunk(c: &mut TestClient, up: &str, offset: u64, data: &[u8]) -> Result<(), RpcError> {
    c.call::<fm::FilePutChunk>(&FilePutChunkParams { upload: up.into(), offset, data: data.to_vec() }).await.unwrap().map(|_| ())
}

async fn commit(c: &mut TestClient, up: &str) -> Result<FilePutResult, RpcError> { c.call::<fm::FilePutCommit>(&FilePutCommitParams { upload: up.into() }).await.unwrap() }

/// begin + every chunk in order + commit.
async fn put(c: &mut TestClient, name: &str, data: &[u8]) -> FilePutResult {
    let b = begin(c, &begin_p(name, data)).await.unwrap();
    assert!(b.have.is_none());
    for (i, ch) in data.chunks(b.chunk as usize).enumerate() {
        chunk(c, &b.upload, (i * b.chunk as usize) as u64, ch).await.unwrap();
    }
    commit(c, &b.upload).await.unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn parts(dir: &Path) -> Vec<String> { names(dir).into_iter().filter(|n| n.ends_with(".part")).collect() }

fn mode(p: &Path) -> u32 { std::fs::metadata(p).unwrap().permissions().mode() & 0o777 }

fn age(p: &Path, days: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(days * 86_400)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn caps_include_files() {
    temp_home();
    assert!(Daemon::caps().iter().any(|c| c == caps::FILES));
    let env = start().await;
    let mut c = TestClient::connect(&env.sock).await.unwrap();
    assert!(c.hello().await.unwrap().caps.iter().any(|c| c == caps::FILES));
}

#[tokio::test(flavor = "multi_thread")]
async fn png_in_four_chunks_lands_in_the_cache_dir() {
    let root = temp_home();
    let env = start().await; // default dir: $XDG_CACHE_HOME / ~/Library/Caches under the temp HOME
    let want_dir = if cfg!(target_os = "macos") { root.join("home/Library/Caches/mmux/paste") } else { root.join("cache/mmux/paste") };
    assert_eq!(paste_dir(), want_dir);
    let mut c = env.client().await;
    let data = png(1024 * 1024, 1);
    let b = begin(&mut c, &begin_p("shot.png", &data)).await.unwrap();
    assert_eq!(b.chunk, CHUNK);
    let chunks: Vec<&[u8]> = data.chunks(CHUNK as usize).collect();
    assert_eq!(chunks.len(), 4);
    for (i, ch) in chunks.iter().enumerate() {
        chunk(&mut c, &b.upload, (i * CHUNK as usize) as u64, ch).await.unwrap();
    }
    let r = commit(&mut c, &b.upload).await.unwrap();
    let path = PathBuf::from(&r.path);
    assert_eq!(path.parent().unwrap(), want_dir);
    assert_eq!(path.file_name().unwrap().to_str().unwrap(), format!("{}-shot.png", &sha(&data)[..8]));
    assert_eq!((r.size, r.sha256.as_str()), (data.len() as u64, sha(&data).as_str()));
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&data));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&want_dir), 0o700);
    assert!(parts(&want_dir).is_empty());
    assert_eq!(env.daemon.files.open_uploads(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn same_sha_again_is_have_and_sends_no_bytes() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(300_000, 2);
    let first = put(&mut c, "a.png", &data).await;
    let before = names(&dir);
    // another connection, another name: same bytes → `have`
    let mut c2 = env.client().await;
    let b = begin(&mut c2, &begin_p("other-name.png", &data)).await.unwrap();
    assert_eq!(b.have.as_deref(), Some(first.path.as_str()));
    assert_eq!(names(&dir), before, "no .part for a have upload");
    // a chunk is refused: nothing to send
    assert_eq!(chunk(&mut c2, &b.upload, 0, &data[..10]).await.unwrap_err().code, ErrorCode::InvalidParams);
    let r = commit(&mut c2, &b.upload).await.unwrap();
    assert_eq!(r.path, first.path);
    assert_eq!(names(&dir), before);
    // a same-sha8 file with other bytes is not a match
    let other = png(300_000, 3);
    let b = begin(&mut c2, &begin_p("x.png", &other)).await.unwrap();
    assert!(b.have.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_sha_is_invalid_params_and_leaves_nothing() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(600_000, 4);
    let mut p = begin_p("bad.png", &data);
    p.sha256 = sha(b"something else");
    let b = begin(&mut c, &p).await.unwrap();
    for (i, ch) in data.chunks(CHUNK as usize).enumerate() {
        chunk(&mut c, &b.upload, (i * CHUNK as usize) as u64, ch).await.unwrap();
    }
    let e = commit(&mut c, &b.upload).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(e.message.contains("sha256 mismatch"), "{e}");
    assert!(names(&dir).is_empty(), "left: {:?}", names(&dir));
    // the upload is gone
    assert_eq!(commit(&mut c, &b.upload).await.unwrap_err().code, ErrorCode::InvalidParams);
    // short upload: size mismatch, nothing left either
    let b = begin(&mut c, &begin_p("short.png", &data)).await.unwrap();
    chunk(&mut c, &b.upload, 0, &data[..1000]).await.unwrap();
    let e = commit(&mut c, &b.upload).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(names(&dir).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn out_of_order_offset_is_invalid_params() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(4 * CHUNK as usize, 5);
    let b = begin(&mut c, &begin_p("o.png", &data)).await.unwrap();
    let ch = |i: usize| &data[i * CHUNK as usize..(i + 1) * CHUNK as usize];
    // ahead with no earlier chunk ever coming: refused after the reorder wait
    let e = chunk(&mut c, &b.upload, u64::from(CHUNK), ch(1)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(e.message.contains("out of order"), "{e}");
    chunk(&mut c, &b.upload, 0, ch(0)).await.unwrap();
    // a repeat (behind) and a far jump: refused at once
    assert_eq!(chunk(&mut c, &b.upload, 0, ch(0)).await.unwrap_err().code, ErrorCode::InvalidParams);
    assert_eq!(chunk(&mut c, &b.upload, 100 * u64::from(CHUNK), ch(1)).await.unwrap_err().code, ErrorCode::InvalidParams);
    // past the declared size
    let small = png(1000, 6);
    let b2 = begin(&mut c, &begin_p("s.png", &small)).await.unwrap();
    assert_eq!(chunk(&mut c, &b2.upload, 0, &data[..2000]).await.unwrap_err().code, ErrorCode::InvalidParams);
    // still finishes in order
    for i in 1..4 {
        chunk(&mut c, &b.upload, (i * CHUNK as usize) as u64, ch(i)).await.unwrap();
    }
    let r = commit(&mut c, &b.upload).await.unwrap();
    assert_eq!(sha(&std::fs::read(&r.path).unwrap()), sha(&data));
    assert!(Path::new(&r.path).starts_with(&dir));
}

/// The client keeps 4 chunks in flight; requests run as concurrent tasks, so
/// the daemon must accept them even when a later one is handled first.
#[tokio::test(flavor = "multi_thread")]
async fn four_chunks_in_flight_are_accepted() {
    let (env, _dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    for round in 0..5u32 {
        let data = png(4 * CHUNK as usize - 17, 100 + round);
        let b = begin(&mut c, &begin_p("f.png", &data)).await.unwrap();
        for (i, ch) in data.chunks(CHUNK as usize).enumerate() {
            let p = FilePutChunkParams { upload: b.upload.clone(), offset: (i * CHUNK as usize) as u64, data: ch.to_vec() };
            let req = Request { id: 90_000 + i as u64, method: "file.put.chunk".into(), params: to_value(&p).unwrap() };
            c.send(Frame::ctrl(&Envelope::Request(req)).unwrap()).await.unwrap();
        }
        let mut got = 0;
        while got < 4 {
            let f = tokio::time::timeout(T, c.recv()).await.unwrap().unwrap();
            if let Ok(Envelope::Response(r)) = f.envelope() {
                assert!(r.result.is_ok(), "chunk {}: {:?}", r.id, r.result);
                got += 1;
            }
        }
        let r = commit(&mut c, &b.upload).await.unwrap();
        assert_eq!(sha(&std::fs::read(&r.path).unwrap()), sha(&data));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn over_64_mib_is_refused_at_begin() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let mut p = begin_p("big.png", b"x");
    p.size = MAX_FILE + 1;
    let e = begin(&mut c, &p).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(parts(&dir).is_empty());
    // exactly the max is fine to begin
    p.size = MAX_FILE;
    let b = begin(&mut c, &p).await.unwrap();
    c.ok::<fm::FilePutAbort>(&FilePutAbortParams { upload: b.upload }).await;
    assert!(parts(&dir).is_empty());
    // a malformed sha
    p.sha256 = "../../x".into();
    assert_eq!(begin(&mut c, &p).await.unwrap_err().code, ErrorCode::InvalidParams);
}

#[tokio::test(flavor = "multi_thread")]
async fn traversal_names_stay_in_the_dir() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(5000, 7);
    let r = put(&mut c, "../../etc/passwd", &data).await;
    assert_eq!(PathBuf::from(&r.path), dir.join(format!("{}-etcpasswd.png", &sha(&data)[..8])));
    assert!(std::fs::metadata(&r.path).is_ok());
    assert_eq!(safe_name("/abs/../..", "image/png"), "abs.png");
    assert_eq!(safe_name("..", "image/png"), "paste.png");
    assert_eq!(safe_name("", "application/x-unknown"), "paste");
    assert_eq!(safe_name("photo.jpeg", "image/png"), "photo.png");
    assert_eq!(safe_name("notes.md", "application/x-unknown"), "notes.md");
    assert_eq!(safe_name("a b\n$(rm -rf).png", "image/png"), "abrm-rf.png");
    let long = safe_name(&"x".repeat(500), "image/png");
    assert!(long.len() <= 64 && long.ends_with(".png"), "{long}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ninth_concurrent_upload_is_busy() {
    let (env, _dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let mut ups = Vec::new();
    for i in 0..MAX_UPLOADS {
        ups.push(begin(&mut c, &begin_p("n.png", &png(100, 200 + i as u32))).await.unwrap().upload);
    }
    let e = begin(&mut c, &begin_p("n.png", &png(100, 999))).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);
    // per connection: another one may still upload
    let mut c2 = env.client().await;
    begin(&mut c2, &begin_p("n.png", &png(100, 998))).await.unwrap();
    // an abort frees a slot; another connection can't abort ours
    c2.ok::<fm::FilePutAbort>(&FilePutAbortParams { upload: ups[0].clone() }).await;
    assert_eq!(begin(&mut c, &begin_p("n.png", &png(100, 997))).await.unwrap_err().code, ErrorCode::Busy);
    c.ok::<fm::FilePutAbort>(&FilePutAbortParams { upload: ups[0].clone() }).await;
    begin(&mut c, &begin_p("n.png", &png(100, 997))).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_drop_deletes_the_part() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(600_000, 8);
    let b = begin(&mut c, &begin_p("d.png", &data)).await.unwrap();
    chunk(&mut c, &b.upload, 0, &data[..CHUNK as usize]).await.unwrap();
    assert_eq!(parts(&dir).len(), 1);
    drop(c);
    let t0 = std::time::Instant::now();
    while (!parts(&dir).is_empty() || env.daemon.files.open_uploads() > 0) && t0.elapsed() < T {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(parts(&dir).is_empty(), "left: {:?}", names(&dir));
    assert_eq!(env.daemon.files.open_uploads(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_upload_is_aborted() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let data = png(600_000, 9);
    let b = begin(&mut c, &begin_p("i.png", &data)).await.unwrap();
    chunk(&mut c, &b.upload, 0, &data[..1000]).await.unwrap();
    assert_eq!(env.daemon.files.sweep_idle(mmuxd::now_ms() + 30_000), 0);
    assert_eq!(env.daemon.files.sweep_idle(mmuxd::now_ms() + 61_000), 1);
    assert!(parts(&dir).is_empty());
    assert_eq!(chunk(&mut c, &b.upload, 1000, &data[1000..2000]).await.unwrap_err().code, ErrorCode::InvalidParams);
}

#[test]
fn cleanup_expires_then_trims_oldest_first() {
    temp_home();
    let tmp = tmpdir();
    let dir = tmp.path().join("paste");
    std::fs::create_dir_all(&dir).unwrap();
    let w = |name: &str, len: usize, days: u64| {
        let p = dir.join(name);
        std::fs::write(&p, vec![0u8; len]).unwrap();
        age(&p, days);
    };
    w("old", 10, 8);
    w("a-3d", 100, 3);
    w("b-2d", 100, 2);
    w("c-1d", 100, 1);
    w(".u1.part", 10, 1); // stale partial
    std::fs::write(dir.join(".u2.part"), b"x").unwrap(); // fresh partial (live upload)
    // a symlink to a file outside: neither followed nor deleted
    let outside = tmp.path().join("outside");
    std::fs::write(&outside, vec![0u8; 1000]).unwrap();
    age(&outside, 30);
    std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();

    let c = cleanup(&dir, SystemTime::now(), 7, 250);
    assert_eq!(c, Cleaned { expired: vec!["old".into()], trimmed: vec!["a-3d".into()], partials: vec![".u1.part".into()] });
    assert_eq!(names(&dir), vec![".u2.part", "b-2d", "c-1d", "link"]);
    assert!(outside.exists());
    // under the cap and young: nothing more
    assert_eq!(cleanup(&dir, SystemTime::now(), 7, 250), Cleaned::default());
    // keep_days = 0: no age limit, cap still applies
    assert_eq!(cleanup(&dir, SystemTime::now() + Duration::from_secs(100 * 86_400), 0, 100).trimmed, vec!["b-2d".to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_runs_on_first_use_with_keep_days() {
    for (keep, gone) in [(7, true), (10, false)] {
        let (env, dir) = start_own(|c| c.daemon.paste.keep_days = keep).await;
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("deadbeef-old.png");
        std::fs::write(&old, b"x").unwrap();
        age(&old, 8);
        let mut c = env.client().await;
        put(&mut c, "new.png", &png(100, 300)).await;
        assert_eq!(!old.exists(), gone, "keep_days {keep}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn symlinked_paste_dir_is_refused() {
    let (env, dir) = start_own(|_| {}).await;
    let target = env.dir.path().join("elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &dir).unwrap();
    let mut c = env.client().await;
    let e = begin(&mut c, &begin_p("x.png", b"abc")).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(names(&target).is_empty());
}

// ---------------------------------------------------------------- tester sweep (paste track, hard cases)

/// The paste dir (or all of `~/.cache`) is deleted while the daemon runs: the next paste recreates it
/// (0700) instead of failing with `No such file or directory` until the daemon restarts.
#[tokio::test(flavor = "multi_thread")]
async fn paste_dir_deleted_while_running_is_recreated() {
    let (env, dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    put(&mut c, "first.png", &png(1000, 400)).await;
    std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap()).unwrap(); // rm -rf ~/.cache
    let r = put(&mut c, "second.png", &png(1000, 401)).await;
    assert!(Path::new(&r.path).is_file(), "{r:?}");
    assert_eq!(mode(&dir), 0o700);
    // and replaced by a symlink while running: refused, nothing written through it
    std::fs::remove_dir_all(&dir).unwrap();
    let target = env.dir.path().join("elsewhere2");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, &dir).unwrap();
    let e = begin(&mut c, &begin_p("third.png", &png(100, 402))).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal, "{e:?}");
    assert!(names(&target).is_empty(), "{:?}", names(&target));
}

/// 0 bytes, 1 byte, exactly one chunk, one chunk + 1: each lands whole with its sha.
#[tokio::test(flavor = "multi_thread")]
async fn sizes_at_the_edges_land_whole() {
    let (env, _dir) = start_own(|_| {}).await;
    let mut c = env.client().await;
    let ch = CHUNK as usize;
    for (i, n) in [0usize, 1, ch - 1, ch, ch + 1, 2 * ch].into_iter().enumerate() {
        let data = png(n, 500 + i as u32);
        let r = put(&mut c, &format!("e{n}.png"), &data).await;
        let got = std::fs::read(&r.path).unwrap();
        assert_eq!((got.len(), sha(&got)), (n, sha(&data)), "{n} bytes");
        assert_eq!(r.size, n as u64);
    }
}
