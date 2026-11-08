//! f65: the harness `--version` probe on a busy machine. `agents.start` runs the adapter's
//! `launch` inside the daemon's request task; the probe of a slow binary (macOS's first-exec
//! assessment of a fresh build, seconds under load) must neither stall the daemon's runtime
//! nor be run once per concurrent start.
//!
//! ```text
//!  4 clients ── agents.start{claude} at once ──► one shared --version probe (slow once: try 1
//!                                                 killed at 10 s, try 2 answers) ──► 4 sessions
//!  1 client  ── host.info every 50 ms ──────────► each answered within 1 s throughout
//! ```
//!
//! The daemon runs on 2 tokio workers: 4 starts each blocking a worker would stall it.

mod common;

use std::{
    os::unix::fs::PermissionsExt,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use common::*;
use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::methods::{m, Empty};
use serde_json::json;

const STARTS: usize = 4;

fn procs_under(dir: &std::path::Path) -> String {
    let out = Command::new("pgrep").args(["-fl", &dir.to_string_lossy()]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_starts_share_one_slow_probe_and_the_daemon_keeps_answering() {
    let env = start().await;
    let dir = env.dir.path().to_owned();
    // fake `claude`: every --version is logged; the first one hangs (killed by the probe), the rest
    // answer; a launch (any other argv) waits on its tty and ends with it
    let fake = dir.join("fake-claude");
    let (calls, slow) = (dir.join("version-calls"), dir.join("slow-done"));
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\n[ -n \"$WARM\" ] && exit 0\nif [ \"$1\" = --version ]; then\n  echo v >> '{c}'\n  [ -e '{s}' ] || {{ : > '{s}'; exec sleep 30; }}\n  echo '2.1.0 (Claude Code)'\n  exit 0\nfi\nexec cat\n",
            c = calls.display(),
            s = slow.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Command::new(&fake).env("WARM", "1").status().unwrap().success(), "warm the fake (first-exec assessment)");
    std::env::set_var("MMUX_CLAUDE_BIN", &fake);
    std::env::set_var("MMUX_HANDOFF_EXE", env!("CARGO_BIN_EXE_mmuxd"));
    std::env::set_var("CLAUDE_CONFIG_DIR", dir.join("home/.claude"));

    // the pinger: host.info every 50 ms until the starts are done; the slowest answer
    let done = Arc::new(AtomicBool::new(false));
    let mut pc = env.client().await;
    let pinger = tokio::spawn({
        let done = done.clone();
        async move {
            // the gap between two answers (a stalled runtime delays the call, the sleep or both)
            let (mut worst, mut n, mut last) = (Duration::ZERO, 0u32, Instant::now());
            while !done.load(Ordering::SeqCst) {
                let _ = pc.ok::<m::HostInfo>(&Empty {}).await;
                worst = worst.max(last.elapsed());
                last = Instant::now();
                n += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            (worst, n)
        }
    });

    let t0 = Instant::now();
    let mut starts = Vec::new();
    for _ in 0..STARTS {
        let mut c = env.client().await;
        starts.push(tokio::spawn(async move { c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude"}))).await.unwrap().map(|v| mp_to_json(&v)) }));
    }
    let mut ids = Vec::new();
    for s in starts {
        let r = s.await.unwrap().unwrap_or_else(|e| panic!("agents.start: {e:?}"));
        ids.push(r["id"].as_str().unwrap().to_owned());
    }
    let took = t0.elapsed();
    done.store(true, Ordering::SeqCst);
    let (worst, pings) = pinger.await.unwrap();
    let probes = std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
    println!("{STARTS} starts in {} ms; {probes} --version execs; {pings} host.info, longest gap {} ms", took.as_millis(), worst.as_millis());
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), STARTS, "{STARTS} sessions");
    assert!(took >= Duration::from_secs(10), "the first try waited its 10 s: {took:?}");
    assert_eq!(probes, 2, "one shared probe (a killed try + the answer), not one per start");
    assert!(pings >= 20, "the pinger ran throughout ({pings})");
    assert!(worst < Duration::from_secs(1), "{worst:?} between two host.info answers while the probe ran");

    // a later start uses the cached success: no exec
    let mut c = env.client().await;
    c.call_raw("agents.start", json_to_mp(&json!({"harness": "claude"}))).await.unwrap().expect("cached");
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 2, "cached");

    env.daemon.shutdown().await;
    let end = Instant::now() + T;
    while !procs_under(&dir).is_empty() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(procs_under(&dir).is_empty(), "left running: {}", procs_under(&dir));
}
