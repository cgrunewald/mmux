//! Fleet blobs on the fake fleet (docs/apps.md §16, CONTRACTS §21): put on one machine, get on
//! another (fetched over the bus, hash verified, cached), per-app scoping enforced by the holder,
//! quota and size caps, a corrupted holder copy, gc after unpin + ttl on the fake clock, and the
//! control socket the CLI and the Mac's panels use.
//!
//! ```text
//!  mac ══ Mac relay ══ atlas, omarchy, forge        shots/cam on each (grants = ["blobs"], quota 1 MB, ttl 1h)
//!                                                   other/cam on atlas (blobs)   bare/cam on atlas (no grant)
//! ```
//!
//! cargo nextest run -p mmux-fakefleet --test blobs

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use mmux_app_sdk::{App, BlobPutOpts, ErrorCode as SdkCode};
use mmux_appstate::blobs::{id_for, parse_id};
use mmux_fakefleet::{stage, wait_for, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::error::ErrorCode;
use serde_json::{json, Value};

const SERVICE: &str = env!("CARGO_BIN_EXE_fake-service");
/// The fake clock's start (wall ms).
const T0: u64 = 1_765_000_000_000;
const HOUR: u64 = 3_600_000;

const SHOTS: &str = r#"name = "shots"
version = "0.1.0"

[roles.cam]
place = { every = true, where = ["label:cam"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]
grants = ["blobs"]

[blobs]
quota_mb = 1
ttl = "1h"
"#;

const OTHER: &str = r#"name = "other"
version = "0.1.0"

[roles.cam]
place = { count = 1, where = ["node:atlas"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]
grants = ["blobs"]
"#;

const BARE: &str = r#"name = "bare"
version = "0.1.0"

[roles.cam]
place = { count = 1, where = ["node:atlas"] }
service = { exec = ["bin/fake-service"], env = { FAKE_SERVICE = "echo" } }
serve = ["echo.*"]
"#;

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R { tokio::task::spawn_blocking(f).await.unwrap() }

/// Deterministic, incompressible-looking bytes.
fn bytes(n: usize, seed: u8) -> Vec<u8> {
    let mut x: u32 = 0x9e37_79b9 ^ u32::from(seed);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 24) as u8
        })
        .collect()
}

fn sock(f: &FakeFleet, node: &str, app: &str) -> PathBuf { f.daemon(node).apps.socket_path(app, "cam") }

async fn sdk(f: &FakeFleet, node: &str, app: &str) -> App {
    let s = sock(f, node, app);
    blocking(move || App::connect(&s).expect("sdk connect")).await
}

/// A `blobs.*` control call on `node`'s daemon (what `mmux blobs` and the Mac's panels send).
async fn control(f: &FakeFleet, node: &str, method: &str, params: Value) -> Result<Value, mmux_proto::error::RpcError> {
    let mut c = f.client(node).await.expect("client");
    let p = mmux_fleetctl::link::json_to_value(&params).unwrap();
    c.call_raw(method, p).await.expect("wire").map(|v| mmux_fleetctl::link::value_to_json(&v))
}

/// The bytes of `app`'s `id` on `node` through the control socket (`blobs.read` pages).
async fn control_read(f: &FakeFleet, node: &str, app: &str, id: &str) -> Result<Vec<u8>, mmux_proto::error::RpcError> {
    let mut c = f.client(node).await.expect("client");
    let mut out = Vec::new();
    loop {
        let p = mmux_fleetctl::link::json_to_value(&json!({"app": app, "id": id, "offset": out.len()})).unwrap();
        let v = c.call_raw("blobs.read", p).await.expect("wire")?;
        let mmux_proto::value::Value::Map(m) = &v else { panic!("blobs.read: {v:?}") };
        let get = |k: &str| m.iter().find(|(x, _)| x.as_str() == Some(k)).map(|(_, v)| v.clone());
        let size = get("size").and_then(|s| s.as_u64()).unwrap();
        let Some(mmux_proto::value::Value::Binary(b)) = get("bytes") else { panic!("no bytes") };
        out.extend_from_slice(&b);
        if b.is_empty() || out.len() as u64 >= size {
            return Ok(out);
        }
    }
}

fn store_path(f: &FakeFleet, node: &str, id: &str) -> PathBuf { f.daemon(node).apps.blobs.store().unwrap().path_of(parse_id(id).unwrap()) }

fn reason(e: &mmux_app_sdk::AppError) -> &str { e.reason.as_deref().unwrap_or("") }

async fn install(f: &FakeFleet, toml: &str, app: &str) -> tempfile::TempDir {
    let src = tempfile::Builder::new().prefix("blb").tempdir_in("/tmp").unwrap();
    std::fs::write(src.path().join("app.toml"), toml).unwrap();
    let dir = stage(src.path(), &[("bin/fake-service", Path::new(SERVICE))]).unwrap();
    f.install(dir.path()).await.unwrap_or_else(|e| panic!("install {app}: {e}"));
    f.wait_running(app, Duration::from_secs(45)).await.unwrap_or_else(|e| panic!("{app} running: {e}"));
    dir
}

async fn fleet() -> Arc<FakeFleet> {
    let machines = vec![MachineSpec::labels("atlas", &["cam"]), MachineSpec::labels("omarchy", &["cam"]), MachineSpec::labels("forge", &["cam"])];
    Arc::new(FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("fleet start"))
}

/// put on atlas → get on omarchy (fetched, verified, cached) → where; other apps see nothing;
/// the control socket reads the same bytes; quota, size caps, grants, raw topics refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn put_here_get_there_scoped_and_capped() {
    let f = fleet().await;
    let _clock = f.fake_clock(T0);
    let _d = (install(&f, SHOTS, "shots").await, install(&f, OTHER, "other").await, install(&f, BARE, "bare").await);
    let (atlas, omarchy) = (sdk(&f, "atlas", "shots").await, sdk(&f, "omarchy", "shots").await);

    // ---- put on atlas: 600 KB, several chunks on the wire later
    let data = bytes(600 * 1024, 1);
    let d2 = data.clone();
    let a = atlas.clone();
    let put = blocking(move || a.blobs().put(&d2, BlobPutOpts::typed("image/png").name("shot-1.png")).expect("put")).await;
    assert_eq!(put.id, id_for(&data), "the id is the sha256 of the bytes");
    assert_eq!((put.size, put.type_.as_str(), put.name.as_deref(), put.origin.as_str(), put.cached), (data.len() as u64, "image/png", Some("shot-1.png"), "atlas", false));
    assert!(store_path(&f, "atlas", &put.id).is_file());
    assert!(!store_path(&f, "omarchy", &put.id).exists(), "single copy where written");

    // ---- get on omarchy: fetched from atlas, hash verified, cached (omarchy holds it now)
    let (o, id) = (omarchy.clone(), put.id.clone());
    let st = blocking(move || o.blobs().stat(&id).expect("stat before fetch")).await;
    assert_eq!((st.local, st.holder.as_deref(), st.size), (Some(false), Some("atlas"), data.len() as u64));
    let (o, id) = (omarchy.clone(), put.id.clone());
    let got = blocking(move || o.blobs().get_bytes(&id).expect("get on omarchy")).await;
    assert!(got == data, "omarchy got atlas's bytes");
    let (o, id) = (omarchy.clone(), put.id.clone());
    let st = blocking(move || o.blobs().stat(&id).unwrap()).await;
    assert_eq!((st.local, st.cached, st.type_.as_str(), st.origin.as_str()), (Some(true), true, "image/png", "atlas"), "copy on read");
    assert!(store_path(&f, "omarchy", &put.id).is_file());
    // a range (what a <video> asks for)
    let (o, id) = (omarchy.clone(), put.id.clone());
    let mut r = blocking(move || o.blobs().get_range(&id, 1000, Some(5000), None).unwrap()).await;
    let range = blocking(move || {
        let mut v = Vec::new();
        r.read_to_end(&mut v).unwrap();
        v
    })
    .await;
    assert!(range == data[1000..6000], "range read");
    // where, from forge (which holds none): atlas and omarchy
    let w = control(&f, "forge", "blobs.where", json!({"app": "shots", "id": put.id})).await.expect("where");
    let mut nodes: Vec<String> = w["holders"].as_array().unwrap().iter().map(|h| h["node"].as_str().unwrap().to_owned()).collect();
    nodes.sort();
    assert_eq!(nodes, ["atlas", "omarchy"], "{w}");
    // the control socket on the Mac (a panel's blob URL): fetched to the Mac, same bytes
    let via_mac = control_read(&f, "mac", "shots", &put.id).await.expect("blobs.read on mac");
    assert!(via_mac == data, "the Mac's copy");

    // ---- scoping: app `other` (same machine, blobs grant) cannot see shots' blob anywhere
    let other = sdk(&f, "atlas", "other").await;
    let (ot, id) = (other.clone(), put.id.clone());
    let (g, s) = blocking(move || (ot.blobs().get_bytes(&id).unwrap_err(), ot.blobs().stat(&id).unwrap_err())).await;
    assert_eq!((g.code, s.code), (SdkCode::NotFound, SdkCode::NotFound), "{g:?} {s:?}");
    let e = control_read(&f, "forge", "other", &put.id).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    assert!(!store_path(&f, "forge", &put.id).exists(), "nothing was fetched for the wrong app");
    // the same bytes put by `other`: its own ref (dedupe on disk), still invisible to `bare`
    let (ot, d2) = (other.clone(), data.clone());
    let mine = blocking(move || ot.blobs().put(&d2, BlobPutOpts::default()).unwrap()).await;
    assert_eq!(mine.id, put.id);
    assert_eq!(f.daemon("atlas").apps.blobs.store().unwrap().apps_holding(parse_id(&put.id).unwrap()).unwrap(), ["other", "shots"]);
    // an app without the grant: refused at the socket; the control socket refuses it too
    let bare = sdk(&f, "atlas", "bare").await;
    let e = blocking(move || bare.blobs().put(b"x", BlobPutOpts::default()).unwrap_err()).await;
    assert_eq!((e.code, reason(&e)), (SdkCode::PermissionDenied, "grant_missing"), "{e:?}");
    let e = control(&f, "atlas", "blobs.ls", json!({"app": "bare"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::PermissionDenied);
    // a service cannot send the daemon's topics itself
    let e = f.app_call("atlas", "shots", "cam", "bus.request", json!({"to": "omarchy", "topic": "mmux.blob.read", "data": {"id": put.id}})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams, "{e:?}");
    // bad ids never reach the disk
    let e = f.app_call("atlas", "shots", "cam", "blob.get", json!({"id": "sha256-../../etc/passwd"})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);

    // ---- quota (1 MB per machine): 600 KB used on atlas; 500 KB more is refused
    let a = atlas.clone();
    let e = blocking(move || a.blobs().put(&bytes(500 * 1024, 2), BlobPutOpts::default()).unwrap_err()).await;
    assert_eq!((e.code, reason(&e)), (SdkCode::InvalidParams, "quota"), "{e:?}");
    let a = atlas.clone();
    let l = blocking(move || a.blobs().list(None).unwrap()).await;
    assert_eq!((l.blobs.len(), l.used, l.quota), (1, data.len() as u64, 1 << 20));
    let tmp = f.daemon("atlas").apps.blobs.dir().join("tmp");
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "a refused put leaves no temp file");

    // ---- the size cap (2 GiB in production; 256 KiB here): put streams and stops, fetch refuses
    f.daemon("atlas").apps.blobs.set_max_bytes(256 * 1024);
    let a = atlas.clone();
    let e = blocking(move || a.blobs().put(&bytes(300 * 1024, 3), BlobPutOpts::default()).unwrap_err()).await;
    assert_eq!(reason(&e), "too_large", "{e:?}");
    f.daemon("atlas").apps.blobs.set_max_bytes(2 << 30);
    f.daemon("forge").apps.blobs.set_max_bytes(256 * 1024);
    let e = control_read(&f, "forge", "shots", &put.id).await.unwrap_err();
    assert_eq!(mmux_proto::fleet::reason_of(&e), Some("too_large"), "{e:?}");
    assert!(!store_path(&f, "forge", &put.id).exists());
    f.daemon("forge").apps.blobs.set_max_bytes(2 << 30);
    // and under the cap, a multi-chunk fetch to forge works
    assert!(control_read(&f, "forge", "shots", &put.id).await.unwrap() == data);

    f.shutdown().await;
}

/// A holder whose copy is corrupt: the reader detects it, uses another holder, and the bad copy
/// is evicted; with no good copy anywhere the get fails `verify_failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_holder_is_detected() {
    let f = fleet().await;
    let _d = install(&f, SHOTS, "shots").await;
    let atlas = sdk(&f, "atlas", "shots").await;
    let data = bytes(400 * 1024, 7);
    let (a, d2) = (atlas.clone(), data.clone());
    let id = blocking(move || a.blobs().put(&d2, BlobPutOpts::typed("image/png")).unwrap().id).await;
    // omarchy fetches a good copy; then atlas's copy rots
    assert!(control_read(&f, "omarchy", "shots", &id).await.unwrap() == data);
    let mut bad = data.clone();
    bad[1234] ^= 0xff;
    std::fs::write(store_path(&f, "atlas", &id), &bad).unwrap();
    // forge asks atlas first (the hint), finds the hash wrong, gets omarchy's copy
    let forge = sdk(&f, "forge", "shots").await;
    let (fo, i) = (forge.clone(), id.clone());
    let got = blocking(move || {
        let mut r = fo.blobs().get_range(&i, 0, None, Some("atlas")).expect("get with a bad holder");
        let mut v = Vec::new();
        r.read_to_end(&mut v).unwrap();
        v
    })
    .await;
    assert!(got == data, "forge's copy is the good one");
    // atlas was told, re-hashed and dropped its copy
    let st = f.daemon("atlas").apps.blobs.store().unwrap();
    let hex = parse_id(&id).unwrap().to_owned();
    assert!(wait_for(T, || st.stat("shots", &id).unwrap().is_none() && !st.path_of(&hex).exists()).await, "atlas evicted its bad copy");

    // a blob only atlas holds, corrupt there: verify_failed, nothing cached
    let d3 = bytes(100 * 1024, 9);
    let (a, d4) = (atlas.clone(), d3.clone());
    let id2 = blocking(move || a.blobs().put(&d4, BlobPutOpts::default()).unwrap().id).await;
    std::fs::write(store_path(&f, "atlas", &id2), b"not the bytes").unwrap();
    let (fo, i) = (forge.clone(), id2.clone());
    let e = blocking(move || fo.blobs().get_bytes(&i).unwrap_err()).await;
    assert_eq!(reason(&e), "verify_failed", "{e:?}");
    assert!(!store_path(&f, "forge", &id2).exists());
    f.shutdown().await;
}

/// gc: an unpinned cached copy goes after the app's ttl (fake clock); a pinned blob stays; after
/// unpin the ttl counts from the unpin; the file goes with its last ref.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_after_unpin_and_ttl() {
    let f = fleet().await;
    let clock = f.fake_clock(T0);
    let _d = install(&f, SHOTS, "shots").await;
    let atlas = sdk(&f, "atlas", "shots").await;
    let data = bytes(50 * 1024, 4);
    let (a, d2) = (atlas.clone(), data.clone());
    let id = blocking(move || {
        let id = a.blobs().put(&d2, BlobPutOpts::default()).unwrap().id;
        a.blobs().pin(&id, "keep").unwrap();
        id
    })
    .await;
    assert!(control_read(&f, "omarchy", "shots", &id).await.unwrap() == data);
    let gc = |node: &'static str| {
        let f = f.clone();
        async move { control(&f, node, "blobs.gc", json!({})).await.expect("gc") }
    };
    // 59 minutes: nothing goes anywhere
    clock.advance(59 * 60_000);
    assert_eq!(gc("omarchy").await["refs"], 0);
    // past the 1 h ttl: omarchy's unpinned cached copy goes (file too); atlas's pinned one stays
    clock.advance(2 * 60_000);
    let r = gc("omarchy").await;
    assert_eq!((r["refs"].as_u64(), r["files"].as_u64(), r["bytes"].as_u64()), (Some(1), Some(1), Some(data.len() as u64)), "{r}");
    assert!(!store_path(&f, "omarchy", &id).exists());
    assert_eq!(gc("atlas").await["refs"], 0);
    assert!(store_path(&f, "atlas", &id).is_file());
    // unpin: the ttl counts from now
    let (a, i) = (atlas.clone(), id.clone());
    let u = blocking(move || a.blobs().unpin(&i, None).unwrap()).await;
    assert!(u.labels.is_empty());
    clock.advance(HOUR - 1);
    assert_eq!(gc("atlas").await["refs"], 0);
    clock.advance(1);
    assert_eq!(gc("atlas").await["files"], 1);
    assert!(!store_path(&f, "atlas", &id).exists());
    let (a, i) = (atlas.clone(), id.clone());
    let e = blocking(move || a.blobs().get_bytes(&i).unwrap_err()).await;
    assert_eq!(e.code, SdkCode::NotFound, "gone fleet-wide: {e:?}");
    f.shutdown().await;
}

/// The example app `apps/shot-feed` end to end: each cam puts a PNG (generated: no screen in
/// tests), pins it `feed`, and the Mac's daemon (a panel's `_blob/<id>` URL) fetches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shot_feed_example() {
    const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/shot-feed");
    let f = fleet().await;
    let dir = stage(Path::new(DIR), &[]).unwrap();
    let toml = dir.path().join("app.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    // a shot a second; never the real screen
    let text = text.replacen(r#"restart = "always" }"#, r#"restart = "always", env = { SHOT_FEED_FAKE = "1" } }"#, 1).replacen("every_s = { type = \"int\", default = 30", "every_s = { type = \"int\", default = 1", 1);
    assert!(text.contains("SHOT_FEED_FAKE") && text.contains("default = 1,"), "the test's edits apply to app.toml");
    std::fs::write(&toml, text).unwrap();
    f.install(dir.path()).await.expect("install shot-feed");
    f.wait_running("shot-feed", Duration::from_secs(45)).await.expect("running");
    let shot = |node: &'static str| {
        let f = f.clone();
        async move {
            let mut id = None;
            let ok = wait_for(T, || {
                id = newest_shot(&f, node);
                id.is_some()
            })
            .await;
            assert!(ok, "no shot on {node} within {T:?}");
            id.unwrap()
        }
    };
    for node in ["atlas", "omarchy"] {
        let id = shot(node).await;
        let png = control_read(&f, "mac", "shot-feed", &id).await.expect("the Mac fetches the shot");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a PNG from {node}");
        assert_eq!(mmux_appstate::blobs::id_for(&png), id, "hash verified");
        let l = control(&f, node, "blobs.ls", json!({"app": "shot-feed", "label": "feed"})).await.unwrap();
        assert!(l["blobs"].as_array().unwrap().iter().any(|b| b["id"] == id.as_str()), "pinned `feed` on {node}: {l}");
    }
    f.shutdown().await;
}

/// The newest `shot sha256-…` line the cam printed on `node` (the supervisor's ring, read sync).
fn newest_shot(f: &FakeFleet, node: &str) -> Option<String> {
    let lines = tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f.out_lines(node, "shot-feed", "cam")));
    lines.iter().rev().find_map(|l| l.split_whitespace().nth(1).filter(|w| l.starts_with("shot ") && parse_id(w).is_some()).map(str::to_owned))
}
