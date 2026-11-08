//! f08 facts (harness/apps/CONTRACTS.md §9.5.3): `fleet.facts` and the bus
//! topic `mmux.fleet.facts` on an in-process daemon, with `PATH` controlled.
//!
//! ```text
//!  test (parent) ── re-exec self, one test, fresh PATH/HOME/XDG ──► child
//!  child: in-process mmuxd ── fleet.facts ──► facts::collect (cache, sources, timeouts)
//! ```
//!
//! Facts are cached per process and `PATH` is process-wide, so every scenario
//! runs in a child process of this test binary with its own environment.

mod common;

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use common::start;
use mmux_proto::{
    fleet::{m as fm, topics, Facts},
    handshake::caps,
    methods::{m, Empty},
    relay::{BusKind, BusPublishParams, RelayAttachParams},
    value::from_value,
};

const CHILD: &str = "MMUX_FACTS_CHILD";

/// In the parent: run test `name` in a child with `PATH = path` (None = keep)
/// and a temp HOME/XDG_*; assert it passed. In the child: `true` (run the body).
fn in_child(name: &str, path: Option<&Path>) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let t = tmp.path();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([name, "--exact", "--nocapture", "--test-threads=1"]).env(CHILD, "1");
    for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run"), ("CLAUDE_CONFIG_DIR", "claude"), ("CODEX_HOME", "codex")] {
        let d = t.join(sub);
        std::fs::create_dir_all(&d).unwrap();
        cmd.env(k, d);
    }
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    let out = cmd.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "child {name} failed:\n{text}");
    assert!(text.contains("1 passed"), "child {name} ran no test:\n{text}");
    false
}

/// A temp dir holding an executable `tailscale` with `body` (or nothing).
fn bin_dir(body: Option<&str>) -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    if let Some(b) = body {
        use std::os::unix::fs::PermissionsExt;
        let p = d.path().join("tailscale");
        std::fs::write(&p, format!("#!/bin/sh\n{b}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    d
}

/// `fleet.facts` on a fresh in-process daemon, and how long it took.
async fn facts() -> (Facts, Duration) {
    let env = start().await;
    let mut c = env.client().await;
    let t = Instant::now();
    let f = c.ok::<fm::FleetFacts>(&Empty {}).await;
    (f, t.elapsed())
}

fn arch_spelling() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        a => a,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn facts_describe_this_machine_and_serve_the_bus_topic() {
    if !in_child("facts_describe_this_machine_and_serve_the_bus_topic", None) {
        return;
    }
    let (f, took) = facts().await;
    assert_eq!(f.os, std::env::consts::OS);
    assert_eq!(f.arch, arch_spelling());
    assert!(f.cpus >= 1 && f.mem_bytes > 0 && f.disk_free_bytes > 0, "{f:?}");
    assert!(f.caps.iter().any(|c| c == caps::APPS), "caps {:?}", f.caps);
    assert_eq!(f.mmuxd, mmuxd::VERSION);
    assert!(took < Duration::from_secs(2), "first fleet.facts took {took:?}");
    // counts and booleans only (no names, no addresses)
    eprintln!(
        "FACTS os={} arch={} cpus={} mem_gib={} disk_free_gib>0={} gpus={} power={:?} tailscale={} caps={} first_call_ms={}",
        f.os,
        f.arch,
        f.cpus,
        f.mem_bytes >> 30,
        f.disk_free_bytes >> 30 > 0,
        f.gpu.len(),
        f.power,
        f.tailscale.is_some(),
        f.caps.len(),
        took.as_millis()
    );

    // cached: the second call is fast and the static part is the same
    let env = start().await;
    let mut c = env.client().await;
    let t = Instant::now();
    let g = c.ok::<fm::FleetFacts>(&Empty {}).await;
    assert!(t.elapsed() < Duration::from_secs(1), "cached call took {:?}", t.elapsed());
    assert_eq!((&g.os, &g.arch, g.cpus, g.mem_bytes, &g.tailscale), (&f.os, &f.arch, f.cpus, f.mem_bytes, &f.tailscale));

    // the bus topic answers the same facts (a request to this node, named by a relay attach)
    mmuxd::apps::facts::serve(&env.daemon.bus);
    let mut r = env.client().await;
    let _ = r.ok::<m::RelayAttach>(&RelayAttachParams { relay: "mac".into(), node: "alpha".into(), ..Default::default() }).await;
    let p = BusPublishParams { topic: topics::FLEET_FACTS.into(), kind: BusKind::Request, to: Some("alpha".into()), timeout_ms: 5_000, ..Default::default() };
    let r = c.ok::<m::BusPublish>(&p).await;
    let b: Facts = from_value(&r.reply.expect("a reply")).unwrap();
    assert_eq!((&b.os, b.cpus, b.mem_bytes), (&f.os, f.cpus, f.mem_bytes));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_tools_on_path_still_answers() {
    let dir = bin_dir(None);
    if !in_child("no_tools_on_path_still_answers", Some(dir.path())) {
        return;
    }
    let (f, took) = facts().await;
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert_eq!(f.tailscale, None);
    assert!(f.cpus >= 1 && f.mem_bytes > 0 && f.disk_free_bytes > 0, "{f:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fake_tailscale_ip_is_reported() {
    let dir = bin_dir(Some("echo 100.64.0.7"));
    if !in_child("fake_tailscale_ip_is_reported", Some(dir.path())) {
        return;
    }
    // f47: a shell script's start-up alone can pass 500 ms under heavy load; this test is about
    // the IP being read, the cut-off is `sleeping_tailscale_is_cut_off`'s (at the default bound)
    mmuxd::apps::facts::set_source_timeout(Duration::from_secs(5));
    let (f, _) = facts().await;
    assert_eq!(f.tailscale.as_deref(), Some("100.64.0.7"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sleeping_tailscale_is_cut_off() {
    let dir = bin_dir(Some("/bin/sleep 5\necho 100.64.0.9"));
    if !in_child("sleeping_tailscale_is_cut_off", Some(dir.path())) {
        return;
    }
    let (f, took) = facts().await;
    assert!(took < Duration::from_secs(1), "took {took:?}");
    assert_eq!(f.tailscale, None);
}

/// f47: the per-source bound defaults to the production 500 ms.
#[test]
fn source_timeout_default_is_the_production_constant() {
    assert_eq!(mmuxd::apps::facts::SOURCE_TIMEOUT, Duration::from_millis(500));
    assert_eq!(mmuxd::apps::facts::source_timeout(), Duration::from_millis(500));
}
