//! Bundles v2 (harness/apps/CONTRACTS.md §9.7; bead f10): the chunk store,
//! versions, rollback, GC, concurrency, crash recovery, and the control-only
//! `mmux.bundle.*` bus topics.
//!
//! ```text
//!  TestClient ─ bundle.have / put / commit / activate ─► mmuxd ─► <data_dir>/apps/<app>/current/…
//!  BundleStore (direct) ─ resume · refusals · rollback · GC · races · recovery
//!  BusMsg{from} ─► BundleSink ─► control node (roster) ? store : PermissionDenied
//! ```

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    },
};

use common::start;
use mmux_fleet::{Machine, Roster};
use mmux_proto::{
    error::ErrorCode,
    fleet::{m as fm, reason, reason_of, topics, BundleActivateParams, BundleCommitParams, BundleEntry, BundleHaveParams, BundleListParams, BundlePutParams, BundleRemoveParams, CHUNK},
    relay::{BusKind, BusMsg},
    value::{from_value, to_value},
};
use mmuxd::{
    apps::bundles::{is_control, split, tree_sha, BundleSink, BundleStore, Limits, CURRENT_LINK},
    bus::BusSink,
};

/// Deterministic pseudo-random bytes (xorshift), so chunks differ.
fn bytes(n: usize, seed: u64) -> Vec<u8> {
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

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmb").tempdir_in("/tmp").unwrap() }

/// A versioned bundle: its entries, chunks, tree.
struct B {
    files: Vec<BundleEntry>,
    chunks: BTreeMap<String, Vec<u8>>,
    tree: String,
    raw: Vec<(String, u32, Vec<u8>)>,
}

fn bundle(raw: Vec<(&str, u32, Vec<u8>)>) -> B {
    let refs: Vec<(&str, u32, &[u8])> = raw.iter().map(|(p, m, d)| (*p, *m, d.as_slice())).collect();
    let (files, chunks) = split(&refs);
    let tree = tree_sha(&files);
    B { files, chunks, tree, raw: raw.into_iter().map(|(p, m, d)| (p.to_owned(), m, d)).collect() }
}

fn version(n: u64) -> B { bundle(vec![("app.toml", 0o644, format!("name = \"demo\"\nversion = \"{n}\"\n").into_bytes()), ("bin/run", 0o755, bytes(300 * 1024, n)), ("shared.dat", 0o644, bytes(64 * 1024, 999))]) }

fn put_all(s: &BundleStore, b: &B) {
    for (sha, data) in &b.chunks {
        s.put(&BundlePutParams { sha: sha.clone(), bytes: data.clone() }).unwrap();
    }
}

fn commit(app: &str, v: &str, b: &B) -> BundleCommitParams { BundleCommitParams { app: app.into(), version: v.into(), files: b.files.clone(), tree: b.tree.clone() } }

fn activate(s: &BundleStore, app: &str, b: &B) { s.activate(&BundleActivateParams { app: app.into(), tree: b.tree.clone() }).unwrap(); }

/// Every file of `b` under `dir`, byte for byte and mode for mode.
fn assert_files(dir: &Path, b: &B) {
    for (path, mode, data) in &b.raw {
        let p = dir.join(path);
        assert_eq!(&std::fs::read(&p).unwrap(), data, "{path} differs");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, *mode, "{path} mode");
    }
}

fn chunk_count(data_dir: &Path) -> usize {
    std::fs::read_dir(data_dir.join("bundles/chunks")).map(|d| d.flatten().map(|e| std::fs::read_dir(e.path()).unwrap().count()).sum()).unwrap_or(0)
}

/// A 3 MiB bundle (≫ the 768 KiB hook.install cap) through the daemon's
/// `bundle.*` methods: every chunk ≤ CHUNK, files and modes round-trip.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_mib_bundle_round_trips_through_the_daemon() {
    let env = start().await;
    let mut c = env.client().await;
    let b = bundle(vec![("app.toml", 0o644, b"name = \"big\"\n".to_vec()), ("data/blob.bin", 0o644, bytes(3 * 1024 * 1024 + 17, 7)), ("bin/start", 0o755, b"#!/bin/sh\necho up\n".to_vec())]);
    assert!(b.chunks.len() >= 17 && b.chunks.values().all(|c| c.len() <= CHUNK));
    let shas: Vec<String> = b.chunks.keys().cloned().collect();
    let missing = c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: shas.clone() }).await.missing;
    assert_eq!(missing, shas);
    for (sha, data) in &b.chunks {
        c.ok::<fm::BundlePut>(&BundlePutParams { sha: sha.clone(), bytes: data.clone() }).await;
    }
    assert!(c.ok::<fm::BundleHave>(&BundleHaveParams { chunks: shas }).await.missing.is_empty());
    let info = c.ok::<fm::BundleCommit>(&commit("big", "1.0.0", &b)).await;
    assert_eq!((info.files, info.bytes, info.active), (3, 3 * 1024 * 1024 + 17 + 13 + 18, false));
    let info = c.ok::<fm::BundleActivate>(&BundleActivateParams { app: "big".into(), tree: b.tree.clone() }).await;
    assert!(info.active);
    let current = env.dir.path().join("apps/big").join(CURRENT_LINK);
    assert!(std::fs::symlink_metadata(&current).unwrap().file_type().is_symlink());
    assert_files(&current, &b);
    let chunk = std::fs::metadata(env.dir.path().join("bundles/chunks").join(&b.files[0].chunks[0][..2]).join(&b.files[0].chunks[0])).unwrap();
    assert_eq!(chunk.permissions().mode() & 0o777, 0o600);
    let list = c.ok::<fm::BundleList>(&BundleListParams { app: Some("big".into()) }).await.bundles;
    assert_eq!((list.len(), list[0].tree == b.tree, list[0].active, list[0].version.as_str()), (1, true, true, "1.0.0"));
}

/// Resume: half the chunks, a "disconnect" (a fresh store over the same
/// dir), `have` lists exactly the other half, finish, commit.
#[test]
fn interrupted_install_resumes_with_only_the_missing_chunks() {
    let dir = tmp();
    let b = bundle(vec![("big.bin", 0o644, bytes(2 * 1024 * 1024, 3))]);
    let all: Vec<String> = b.chunks.keys().cloned().collect();
    let (first, second) = all.split_at(all.len() / 2);
    {
        let s = BundleStore::open(dir.path());
        for sha in first {
            s.put(&BundlePutParams { sha: sha.clone(), bytes: b.chunks[sha].clone() }).unwrap();
        }
        let e = s.commit(&commit("demo", "1", &b)).unwrap_err();
        assert_eq!((e.code, reason_of(&e)), (ErrorCode::NotFound, Some(reason::BUNDLE_MISSING)));
        assert!(second.iter().all(|c| e.message.contains(c.as_str())), "the missing list is named: {}", e.message);
    }
    let s = BundleStore::open(dir.path()); // reconnect (and boot recovery)
    assert_eq!(s.have(&BundleHaveParams { chunks: all.clone() }).unwrap().missing, second);
    for sha in second {
        s.put(&BundlePutParams { sha: sha.clone(), bytes: b.chunks[sha].clone() }).unwrap();
    }
    s.commit(&commit("demo", "1", &b)).unwrap();
    activate(&s, "demo", &b);
    assert_files(&s.active_dir("demo").unwrap(), &b);
}

#[test]
fn wrong_chunk_bytes_are_refused_and_never_stored() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let good = bytes(1000, 1);
    let sha = mmuxd::apps::bundles::sha256_hex(&good);
    let mut evil = good.clone();
    evil[500] ^= 1;
    let e = s.put(&BundlePutParams { sha: sha.clone(), bytes: evil }).unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::BUNDLE_SHA)));
    assert_eq!(s.have(&BundleHaveParams { chunks: vec![sha.clone()] }).unwrap().missing, vec![sha.clone()]);
    assert!(!s.chunk_path(&sha).exists());
    // over CHUNK → too_large
    let huge = vec![0u8; CHUNK + 1];
    let e = s.put(&BundlePutParams { sha: mmuxd::apps::bundles::sha256_hex(&huge), bytes: huge }).unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::TOO_LARGE));
    // the right bytes: stored once; again = no-op
    s.put(&BundlePutParams { sha: sha.clone(), bytes: good.clone() }).unwrap();
    s.put(&BundlePutParams { sha: sha.clone(), bytes: good }).unwrap();
    assert_eq!(chunk_count(dir.path()), 1);
}

#[test]
fn tree_mismatch_is_bundle_sha_and_nothing_is_materialized() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let b = version(1);
    put_all(&s, &b);
    // a tree for other modes: same chunks, different manifest
    let mut other = b.files.clone();
    other[1].mode = 0o777;
    let e = s.commit(&BundleCommitParams { tree: tree_sha(&other), ..commit("demo", "1", &b) }).unwrap_err();
    assert_eq!((e.code, reason_of(&e)), (ErrorCode::InvalidParams, Some(reason::BUNDLE_SHA)));
    // a size that disagrees with the chunks (tree recomputed to match): bundle_sha, no dir left
    let mut lie = b.files.clone();
    lie[0].size += 1;
    let e = s.commit(&BundleCommitParams { files: lie.clone(), tree: tree_sha(&lie), ..commit("demo", "1", &b) }).unwrap_err();
    assert_eq!(reason_of(&e), Some(reason::BUNDLE_SHA));
    assert!(s.list(&BundleListParams::default()).unwrap().bundles.is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("apps/demo/bundles")).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn unsafe_paths_and_oversized_bundles_are_refused() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let data = b"x".to_vec();
    let one = bundle(vec![("ok", 0o644, data.clone())]);
    put_all(&s, &one);
    let deep = format!("{}f", "d/".repeat(16)); // 17 segments
    let long = "p".repeat(300);
    for bad in ["../x", "a/../../x", "/abs", "/etc/passwd", long.as_str(), deep.as_str(), "a//b", "./a", ".mmux-bundle.json", ""] {
        let mut files = one.files.clone();
        files[0].path = bad.into();
        let e = s.commit(&BundleCommitParams { files: files.clone(), tree: tree_sha(&files), ..commit("demo", "1", &one) }).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams, "{bad:?}: {e:?}");
    }
    // depth 16 and 256 bytes are fine
    let ok16 = format!("{}f", "d/".repeat(15));
    let ok256 = format!("{}{}", "abcdefghijklmn/".repeat(15), "x".repeat(31)); // 256 B, depth 16
    assert_eq!(ok256.len(), 256);
    let b = bundle(vec![(ok16.as_str(), 0o644, data.clone()), (ok256.as_str(), 0o644, data.clone())]);
    s.commit(&commit("demo", "1", &b)).unwrap();
    // duplicate paths
    let dup = vec![one.files[0].clone(), one.files[0].clone()];
    assert_eq!(s.commit(&BundleCommitParams { files: dup.clone(), tree: tree_sha(&dup), ..commit("demo", "2", &one) }).unwrap_err().code, ErrorCode::InvalidParams);
    // caps → too_large
    let small = BundleStore::open_with(dir.path(), Limits { max_total: 10, max_files: 2, ..Limits::default() });
    let three = bundle(vec![("a", 0o644, data.clone()), ("b", 0o644, data.clone()), ("c", 0o644, data.clone())]);
    assert_eq!(reason_of(&small.commit(&commit("demo", "3", &three)).unwrap_err()), Some(reason::TOO_LARGE));
    let big = bundle(vec![("a", 0o644, bytes(11, 1))]);
    put_all(&small, &big);
    assert_eq!(reason_of(&small.commit(&commit("demo", "4", &big)).unwrap_err()), Some(reason::TOO_LARGE));
}

/// 3 versions, activate the oldest = rollback: files match byte for byte.
#[test]
fn three_versions_and_rollback_to_the_oldest() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let vs: Vec<B> = (1..=3).map(version).collect();
    for (i, b) in vs.iter().enumerate() {
        put_all(&s, b);
        s.commit(&commit("demo", &format!("{}", i + 1), b)).unwrap();
        activate(&s, "demo", b);
    }
    assert_eq!(s.active("demo").as_deref(), Some(vs[2].tree.as_str()));
    assert_files(&dir.path().join("apps/demo").join(CURRENT_LINK), &vs[2]);
    activate(&s, "demo", &vs[0]);
    assert_eq!(s.active("demo").as_deref(), Some(vs[0].tree.as_str()));
    assert_files(&dir.path().join("apps/demo").join(CURRENT_LINK), &vs[0]);
    let list = s.list(&BundleListParams { app: Some("demo".into()) }).unwrap().bundles;
    assert_eq!(list.iter().map(|i| (i.version.as_str(), i.active)).collect::<Vec<_>>(), [("1", true), ("2", false), ("3", false)]);
    // the active version cannot be removed; an inactive one can
    let e = s.remove(&BundleRemoveParams { app: "demo".into(), tree: Some(vs[0].tree.clone()) }).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    s.remove(&BundleRemoveParams { app: "demo".into(), tree: Some(vs[1].tree.clone()) }).unwrap();
    assert_eq!(s.list(&BundleListParams::default()).unwrap().bundles.len(), 2);
    // v2's own chunk is gone; the shared one stays
    assert!(!s.chunk_path(&vs[1].files.iter().find(|f| f.path == "bin/run").unwrap().chunks[0]).exists());
    assert!(s.chunk_path(&vs[1].files.iter().find(|f| f.path == "shared.dat").unwrap().chunks[0]).exists());
    assert!(s.activate(&BundleActivateParams { app: "demo".into(), tree: vs[1].tree.clone() }).is_err());
}

/// 5 versions with the oldest active → the 3 newest + the active are kept;
/// chunks only the dropped version used are deleted.
#[test]
fn five_versions_keep_three_plus_active_and_sweep_their_chunks() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let vs: Vec<B> = (1..=5).map(version).collect();
    for (i, b) in vs.iter().enumerate() {
        put_all(&s, b);
        s.commit(&commit("demo", &format!("{}", i + 1), b)).unwrap();
        if i == 0 {
            activate(&s, "demo", b);
        }
    }
    let kept: Vec<String> = s.list(&BundleListParams { app: Some("demo".into()) }).unwrap().bundles.into_iter().map(|i| i.version).collect();
    assert_eq!(kept, ["1", "3", "4", "5"]);
    assert!(!dir.path().join("apps/demo/bundles").join(&vs[1].tree[..8]).exists());
    let only_v2: Vec<&String> = vs[1].chunks.keys().filter(|c| [0, 2, 3, 4].iter().all(|&i| !vs[i].chunks.contains_key(*c))).collect();
    assert!(!only_v2.is_empty());
    for c in &only_v2 {
        assert!(!s.chunk_path(c).exists(), "unreferenced chunk {c} kept");
    }
    for i in [0, 2, 3, 4] {
        assert!(vs[i].chunks.keys().all(|c| s.chunk_path(c).exists()), "a kept version lost a chunk");
    }
    let expect: BTreeSet<&String> = [0, 2, 3, 4].iter().flat_map(|&i| vs[i].chunks.keys()).collect();
    assert_eq!(chunk_count(dir.path()), expect.len());
    // rollback to the active-but-old v1 still works; a fresh orphan upload survives GC (grace)
    let orphan = bytes(5000, 42);
    let osha = mmuxd::apps::bundles::sha256_hex(&orphan);
    s.put(&BundlePutParams { sha: osha.clone(), bytes: orphan }).unwrap();
    let v6 = version(6);
    put_all(&s, &v6);
    s.commit(&commit("demo", "6", &v6)).unwrap();
    assert!(s.chunk_path(&osha).exists(), "an in-flight upload's chunk was swept");
    // with no grace, the orphan goes at the next sweep (boot recovery)
    let strict = BundleStore::open_with(dir.path(), Limits { orphan_grace: std::time::Duration::ZERO, ..Limits::default() });
    strict.recover();
    assert!(!strict.chunk_path(&osha).exists());
}

#[test]
fn chunk_dir_cap_trims_unreferenced_chunks_oldest_first() {
    let dir = tmp();
    let s = BundleStore::open_with(dir.path(), Limits { max_chunk_bytes: 25_000, ..Limits::default() });
    let b = bundle(vec![("a", 0o644, bytes(10_000, 1))]);
    put_all(&s, &b);
    s.commit(&commit("demo", "1", &b)).unwrap();
    let orphans: Vec<(String, Vec<u8>)> = (0..3u64).map(|i| bytes(10_000, 100 + i)).map(|d| (mmuxd::apps::bundles::sha256_hex(&d), d)).collect();
    for (sha, d) in &orphans {
        s.put(&BundlePutParams { sha: sha.clone(), bytes: d.clone() }).unwrap();
        // distinct mtimes
        let f = std::fs::File::options().write(true).open(s.chunk_path(sha)).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(100 - orphans.iter().position(|(x, _)| x == sha).unwrap() as u64)).unwrap();
    }
    s.recover();
    // 40 000 bytes > 25 000: the two oldest orphans go, the referenced chunk and the newest orphan stay
    assert!(b.chunks.keys().all(|c| s.chunk_path(c).exists()));
    assert_eq!(orphans.iter().map(|(sha, _)| s.chunk_path(sha).exists()).collect::<Vec<_>>(), [false, false, true]);
}

/// Two commits of one tree at once → one materialization; one chunk put
/// concurrently → one file, no tmp left.
#[test]
fn concurrent_same_tree_commits_materialize_once() {
    let dir = tmp();
    let s = BundleStore::open(dir.path());
    let b = version(1);
    put_all(&s, &b);
    let n = 8;
    let barrier = Arc::new(Barrier::new(n));
    let ok = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|sc| {
        for _ in 0..n {
            let (s, barrier, ok, p) = (s.clone(), barrier.clone(), ok.clone(), commit("demo", "1", &b));
            sc.spawn(move || {
                barrier.wait();
                let info = s.commit(&p).unwrap();
                assert_eq!(info.tree, p.tree);
                ok.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    assert_eq!((ok.load(Ordering::SeqCst), s.materializations()), (n, 1));
    let entries: Vec<String> = std::fs::read_dir(dir.path().join("apps/demo/bundles")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(entries, [b.tree[..8].to_owned()], "no staging dirs left");
    activate(&s, "demo", &b);
    assert_files(&s.active_dir("demo").unwrap(), &b);

    let data = bytes(CHUNK, 77);
    let sha = mmuxd::apps::bundles::sha256_hex(&data);
    let barrier = Arc::new(Barrier::new(n));
    std::thread::scope(|sc| {
        for _ in 0..n {
            let (s, barrier, p) = (s.clone(), barrier.clone(), BundlePutParams { sha: sha.clone(), bytes: data.clone() });
            sc.spawn(move || {
                barrier.wait();
                s.put(&p).unwrap();
            });
        }
    });
    let dir_of = s.chunk_path(&sha).parent().unwrap().to_owned();
    let names: Vec<String> = std::fs::read_dir(dir_of).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(&sha)).collect();
    assert_eq!(names, [sha.as_str()], "one file, no tmp left");
    assert_eq!(std::fs::read(s.chunk_path(&sha)).unwrap(), data);
}

/// A crash mid-commit leaves only a `.staging-*` dir (never a partial
/// `<tree8>`); recovery removes it and the commit then succeeds.
#[test]
fn crash_mid_commit_leaves_no_partial_version() {
    let dir = tmp();
    let b = version(1);
    {
        let s = BundleStore::open(dir.path());
        put_all(&s, &b);
    }
    // what a crash leaves: a half-written staging dir, a tmp chunk, a tmp link
    let versions = dir.path().join("apps/demo/bundles");
    std::fs::create_dir_all(versions.join(format!(".staging-{}-01jcrash", &b.tree[..8])).join("bin")).unwrap();
    std::fs::write(versions.join(format!(".staging-{}-01jcrash/bin/run", &b.tree[..8])), b"half").unwrap();
    let first = b.chunks.keys().next().unwrap();
    let tmp_chunk = dir.path().join("bundles/chunks").join(&first[..2]).join(format!("{first}.tmp-01jcrash"));
    std::fs::write(&tmp_chunk, b"partial").unwrap();
    std::os::unix::fs::symlink("bundles/zzz", dir.path().join("apps/demo/current.tmp-01jcrash")).unwrap();

    let s = BundleStore::open(dir.path()); // boot
    assert!(s.list(&BundleListParams::default()).unwrap().bundles.is_empty(), "a staging dir is not a version");
    let left: Vec<_> = std::fs::read_dir(&versions).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "stale staging left: {left:?}");
    assert!(!tmp_chunk.exists() && !dir.path().join("apps/demo/current.tmp-01jcrash").exists());
    assert!(s.active("demo").is_none());
    s.commit(&commit("demo", "1", &b)).unwrap();
    activate(&s, "demo", &b);
    assert_files(&s.active_dir("demo").unwrap(), &b);
}

fn roster() -> Roster {
    let mut machines = BTreeMap::new();
    machines.insert("studio".to_owned(), Machine { control: true, ..Default::default() });
    machines.insert("forge".to_owned(), Machine::default());
    Roster { fleet: "k".into(), machines }
}

fn msg(topic: &str, from: &str, data: mmux_proto::Value) -> BusMsg { BusMsg { id: ulid::Ulid::new().to_string(), topic: topic.into(), kind: BusKind::Request, from: from.into(), to: Some("pixel".into()), data, ..Default::default() } }

/// `mmux.bundle.*` over the bus: only the roster's control node; any other
/// node, and any app message (even from the control node), is denied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bus_topics_are_control_node_only() {
    let dir = tmp();
    let store = BundleStore::open(dir.path());
    let r = roster();
    let activated = Arc::new(AtomicUsize::new(0));
    let a2 = activated.clone();
    let sink = BundleSink::new(store.clone(), Arc::new(move |n: &str| is_control(Some(&r), n)), Some(Arc::new(move || {
        a2.fetch_add(1, Ordering::SeqCst);
    })));
    assert!(sink.serve().contains(&topics::BUNDLE_PUT.to_owned()));
    let b = bundle(vec![("run.sh", 0o755, b"#!/bin/sh\n".to_vec())]);
    let (sha, data) = b.chunks.iter().next().unwrap();
    let put = to_value(&BundlePutParams { sha: sha.clone(), bytes: data.clone() }).unwrap();

    for (from, app) in [("forge", ""), ("nobody", ""), ("mac", ""), ("studio", "evil-app")] {
        let mut m = msg(topics::BUNDLE_PUT, from, put.clone());
        m.app = app.into();
        let e = sink.request(&m).await.unwrap_err();
        assert_eq!((e.code, reason_of(&e)), (ErrorCode::PermissionDenied, Some(reason::DENIED)), "{from}/{app}");
    }
    assert!(!store.chunk_path(sha).exists(), "a denied put wrote nothing");

    sink.request(&msg(topics::BUNDLE_PUT, "studio", put)).await.unwrap();
    assert!(store.chunk_path(sha).exists());
    let have: mmux_proto::fleet::BundleHaveResult = from_value(&sink.request(&msg(topics::BUNDLE_HAVE, "studio", to_value(&BundleHaveParams { chunks: vec![sha.clone()] }).unwrap())).await.unwrap()).unwrap();
    assert!(have.missing.is_empty());
    sink.request(&msg(topics::BUNDLE_COMMIT, "studio", to_value(&commit("demo", "1", &b)).unwrap())).await.unwrap();
    sink.request(&msg(topics::BUNDLE_ACTIVATE, "studio", to_value(&BundleActivateParams { app: "demo".into(), tree: b.tree.clone() }).unwrap())).await.unwrap();
    assert_eq!(activated.load(Ordering::SeqCst), 1, "activate notifies reconcile");
    assert_eq!(store.active("demo").as_deref(), Some(b.tree.as_str()));
    // a bad chunk over the bus is refused the same way
    let bad = to_value(&BundlePutParams { sha: sha.clone(), bytes: b"nope".to_vec() }).unwrap();
    assert_eq!(reason_of(&sink.request(&msg(topics::BUNDLE_PUT, "studio", bad)).await.unwrap_err()), Some(reason::BUNDLE_SHA));
    // no roster (not enrolled): only `mac`
    assert!(is_control(None, "mac") && !is_control(None, "studio"));
}
