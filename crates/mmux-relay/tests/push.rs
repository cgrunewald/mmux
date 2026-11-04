//! Push (bead 12): `[push]` bundles reach exactly their node, a pushed hook
//! runs for a real signal, re-syncs are no-ops by sha, edits re-push, dropped
//! dirs are removed (only ours), and unsafe bundles are refused.
//!
//! ```text
//!   alpha mmuxd ◄── hook.list / hook.install / hook.remove ──╗
//!   beta  mmuxd (not in [push]: never touched)               ╠══ Relay("mac")
//!   beta ── bus.publish notify.done → alpha ── hook runs ──► marker file
//! ```

mod common;

use std::{
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use common::{tmpdir, wait_for, Net, Node, T};
use mmux_proto::{
    methods::{m, Empty},
    relay::{bundle_sha256, BundleKind, BusKind, BusPublishParams, HookInfo, HookInstallParams},
    Value,
};
use mmux_relay::{policy, read_bundle, Nodes, Relay, RelayConfig, RelayEvent};

/// A hook bundle named `name`, on `<name>.**`, that writes "ran <tag>" to the path given as
/// its (JSON string) data. `/bin/sh run.sh`: a freshly written executable
/// can take 9-22 s to first exec on macOS (security scan).
fn hook_bundle(root: &Path, name: &str, tag: &str) -> PathBuf {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("hook.toml"), format!("name = {name:?}\non = [\"{name}.**\"]\nrun = [\"/bin/sh\", \"run.sh\"]\n")).unwrap();
    write_run(&d, tag);
    d
}

fn write_run(d: &Path, tag: &str) {
    std::fs::write(d.join("run.sh"), format!("p=$(cat | tr -d '\"')\necho 'ran {tag}' > \"$p\"\n")).unwrap();
    std::fs::set_permissions(d.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn cfg(push: &[(&str, Vec<PathBuf>)]) -> RelayConfig {
    let mut c = policy::parse("allow = [\"beta -> alpha topic:notify.**\"]\n").unwrap();
    c.push = push.iter().map(|(n, d)| (n.to_string(), d.clone())).collect();
    c
}

async fn hooks(n: &Node) -> Vec<HookInfo> { n.client().await.ok::<m::HookList>(&Empty {}).await.hooks }

fn pushed(r: &Relay) -> Vec<(String, String, String)> {
    r.state()
        .feed
        .into_iter()
        .filter_map(|e| match e.event {
            RelayEvent::Pushed { node, name, sha256 } => Some((node, name, sha256)),
            _ => None,
        })
        .collect()
}

fn failed(r: &Relay) -> Vec<(String, String, String)> {
    r.state()
        .feed
        .into_iter()
        .filter_map(|e| match e.event {
            RelayEvent::PushFailed { node, name, error } => Some((node, name, error)),
            _ => None,
        })
        .collect()
}

async fn wait_pushed(r: &Relay, n: usize) {
    assert!(wait_for(T, || pushed(r).len() >= n).await, "want {n} Pushed, feed: {:?}", r.state().feed);
}

async fn mark(net: &Net, marker: &Path) {
    let mut c = net.node("beta").client().await;
    let p = BusPublishParams {
        topic: "notify.done".into(),
        kind: BusKind::Signal,
        to: Some("alpha".into()),
        data: Value::from(marker.to_string_lossy().into_owned()),
        ..Default::default()
    };
    c.ok::<m::BusPublish>(&p).await;
}

async fn marker_says(marker: &Path, want: &str) -> bool {
    wait_for(Duration::from_secs(30), || std::fs::read_to_string(marker).is_ok_and(|s| s.trim() == want)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_installs_runs_is_idempotent_repushes_and_removes() {
    let src = tmpdir();
    let marker = src.path().join("marker");
    let notify = hook_bundle(src.path(), "notify", "v1");
    let second = hook_bundle(src.path(), "second", "x");

    let net = Net::start(&["alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, cfg(&[("alpha", vec![notify.clone()])]), "mac");
    net.wait_attached().await;

    // 1. Attach pushes notify to alpha only; a real signal runs it.
    wait_pushed(&relay, 1).await;
    let sha1 = bundle_sha256(&read_bundle(&notify).unwrap().2);
    assert_eq!(pushed(&relay), vec![("alpha".into(), "notify".into(), sha1.clone())]);
    let a = hooks(net.node("alpha")).await;
    assert_eq!(a.iter().map(|h| (h.name.as_str(), h.sha256.as_str())).collect::<Vec<_>>(), vec![("notify", sha1.as_str())]);
    assert!(hooks(net.node("beta")).await.is_empty(), "beta is not in [push]");
    mark(&net, &marker).await;
    assert!(marker_says(&marker, "ran v1").await, "pushed hook never ran");

    // A bundle installed by hand on alpha: push must never remove it.
    let manual = hook_bundle(src.path(), "manual", "m");
    let (name, kind, files) = read_bundle(&manual).unwrap();
    let sha256 = bundle_sha256(&files);
    net.node("alpha").client().await.ok::<m::HookInstall>(&HookInstallParams { name, kind, sha256, files }).await;

    // 2. Same config again (+ a second bundle listed AFTER notify, so its
    //    Pushed proves the sync ran past notify): notify is not re-installed.
    let rec = net.node("alpha").daemon.hooks.dir().join("notify/.mmux-bundle.json");
    let mtime = std::fs::metadata(&rec).unwrap().modified().unwrap();
    relay.set_config(cfg(&[("alpha", vec![notify.clone(), second.clone()])]));
    wait_pushed(&relay, 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let p = pushed(&relay);
    assert_eq!(p.len(), 2, "re-sync re-installed an unchanged bundle: {p:?}");
    assert_eq!(p[1].1, "second");
    assert_eq!(std::fs::metadata(&rec).unwrap().modified().unwrap(), mtime);

    // 3. Edit a file: re-pushed with the new sha, and the new script runs.
    write_run(&notify, "v2");
    let sha2 = bundle_sha256(&read_bundle(&notify).unwrap().2);
    assert_ne!(sha1, sha2);
    relay.set_config(cfg(&[("alpha", vec![notify.clone(), second.clone()])]));
    wait_pushed(&relay, 3).await;
    assert_eq!(pushed(&relay)[2], ("alpha".into(), "notify".into(), sha2.clone()));
    assert!(hooks(net.node("alpha")).await.iter().any(|h| h.name == "notify" && h.sha256 == sha2));
    mark(&net, &marker).await;
    let ok = marker_says(&marker, "ran v2").await;
    let inst = std::fs::read_to_string(net.node("alpha").daemon.hooks.dir().join("notify/run.sh")).unwrap_or_default();
    assert!(ok, "re-pushed hook did not run the new script: marker {:?}, installed run.sh {inst:?}, feed {:?}", std::fs::read_to_string(&marker), relay.state().feed);

    // 4. Drop `second` from [push]: removed; notify and the hand-installed one stay.
    relay.set_config(cfg(&[("alpha", vec![notify.clone()])]));
    let gone = wait_for(T, || !net.node("alpha").daemon.hooks.dir().join("second").exists()).await;
    assert!(gone, "dropped bundle was not removed");
    let names: Vec<String> = hooks(net.node("alpha")).await.into_iter().map(|h| h.name).collect();
    assert_eq!(names, vec!["manual", "notify"]);
    assert!(hooks(net.node("beta")).await.is_empty(), "beta is not in [push]");
    assert!(failed(&relay).is_empty(), "{:?}", failed(&relay));
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsafe_bundle_is_refused_and_never_installed() {
    let src = tmpdir();
    std::fs::write(src.path().join("secret"), "s3cret").unwrap();
    let evil = hook_bundle(src.path(), "evil", "e");
    symlink("../secret", evil.join("leak")).unwrap();

    let err = read_bundle(&evil).unwrap_err();
    assert!(err.contains("leak") && err.contains("outside"), "{err}");

    let net = Net::start(&["alpha", "beta"]).await;
    let nodes: Arc<dyn Nodes> = Arc::new(net.set.clone());
    let relay = Relay::start(nodes, cfg(&[("alpha", vec![evil.clone()])]), "mac");
    net.wait_attached().await;
    assert!(wait_for(T, || !failed(&relay).is_empty()).await, "no PushFailed");
    let (node, name, error) = failed(&relay).remove(0);
    assert_eq!((node.as_str(), name), ("alpha", evil.display().to_string()));
    assert!(error.contains("outside"), "{error}");
    assert!(pushed(&relay).is_empty());
    assert!(hooks(net.node("alpha")).await.is_empty());
    relay.stop().await;
}

#[test]
fn read_bundle_files_modes_skips_and_kinds() {
    let src = tmpdir();
    let d = hook_bundle(src.path(), "h", "x");
    std::fs::create_dir_all(d.join("lib/deep")).unwrap();
    std::fs::write(d.join("lib/deep/a.txt"), "a").unwrap();
    std::fs::set_permissions(d.join("lib/deep/a.txt"), std::fs::Permissions::from_mode(0o600)).unwrap();
    for skip in [".git/config", "node_modules/x/i.js", ".env", "lib/.hidden"] {
        std::fs::create_dir_all(d.join(skip).parent().unwrap()).unwrap();
        std::fs::write(d.join(skip), "no").unwrap();
    }
    symlink("lib/deep/a.txt", d.join("alias")).unwrap(); // inside: followed

    let (name, kind, files) = read_bundle(&d).unwrap();
    assert_eq!((name.as_str(), kind), ("h", BundleKind::Hook));
    let got: Vec<(&str, u32)> = files.iter().map(|f| (f.path.as_str(), f.mode)).collect();
    assert_eq!(got, vec![("alias", 0o600), ("hook.toml", 0o644), ("lib/deep/a.txt", 0o600), ("run.sh", 0o755)]);
    assert_eq!(files[0].bytes, b"a");

    // plugin.toml → Plugin, named by the manifest (not the dir).
    let p = src.path().join("pdir");
    std::fs::create_dir_all(&p).unwrap();
    std::fs::write(p.join("plugin.toml"), "name = \"pl\"\n").unwrap();
    let (name, kind, _) = read_bundle(&p).unwrap();
    assert_eq!((name.as_str(), kind), ("pl", BundleKind::Plugin));

    // Both manifests, neither, no name, too big, symlinked dir: refused.
    std::fs::write(p.join("hook.toml"), "name = \"pl\"\n").unwrap();
    assert!(read_bundle(&p).unwrap_err().contains("both"));
    std::fs::remove_file(p.join("plugin.toml")).unwrap();
    std::fs::remove_file(p.join("hook.toml")).unwrap();
    assert!(read_bundle(&p).unwrap_err().contains("no hook.toml"));
    std::fs::write(p.join("hook.toml"), "on = []\n").unwrap();
    assert!(read_bundle(&p).unwrap_err().contains("name"));
    std::fs::write(p.join("hook.toml"), "name = \"pl\"\n").unwrap();
    std::fs::write(p.join("big"), vec![0u8; mmux_proto::relay::MAX_BUNDLE_BYTES]).unwrap();
    assert!(read_bundle(&p).unwrap_err().contains("over"));
    std::fs::remove_file(p.join("big")).unwrap();
    symlink("lib", d.join("libalias")).unwrap();
    assert!(read_bundle(&d).unwrap_err().contains("symlinked directories"));

}
