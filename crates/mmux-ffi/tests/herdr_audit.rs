//! mod-audit in the app core: `herdr::start` installs the review gate. A fixture core + a temp copy of the Pixel
//! HQ home (never ~/.config). First start grandfathers what is installed (one notice); a home whose store says
//! the migration already happened and nothing was approved gets every third-party call denied before it
//! reaches `run_exec`, while mmux's own seeded mods keep working.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use mmux_ffi::herdr::{self, Running, StartOptions};
use mmux_herdr::audit::Kind;
use mmux_herdr::MonoMeasure;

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

fn start(h: &H, home: &Path) -> Arc<Running> {
    std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
    let opts = StartOptions {
        home: Some(home.display().to_string()),
        layout: Some("pixel-hq".into()),
        ..Default::default()
    };
    herdr::start(&h.core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
    let r = herdr::running(&h.core).expect("running");
    r.handle.input(mmux_herdr::Input::Resize {
        w: 1440.0,
        h: 900.0,
        scale: 2.0,
    });
    r
}

fn gate_log(r: &Running) -> Vec<(Option<String>, Kind, bool)> {
    r.handle
        .call(
            |e| {
                e.mod_gate()
                    .map(|g| g.borrow().log.clone())
                    .unwrap_or_default()
            },
            None,
        )
        .unwrap()
}

fn run_frames(r: &Running, n: u64) {
    for t in 1..n {
        let _ = r.frame_json(t * 16);
    }
}

fn home_copy(h: &H) -> std::path::PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mmux-herdr/tests/fixtures/px-home");
    let dst = h.dir.path().join("herdr-home");
    copy_dir(&src, &dst);
    dst
}

#[test]
fn first_start_grandfathers_pixel_hq_and_its_calls_run() {
    let h = fixture();
    let home = home_copy(&h);
    let r = start(&h, &home);
    until("capability calls", Duration::from_secs(20), || {
        run_frames(&r, 30);
        !gate_log(&r).is_empty()
    });
    until(
        "an exec from a Pixel HQ mod",
        Duration::from_secs(20),
        || {
            run_frames(&r, 30);
            gate_log(&r).iter().any(|(m, k, _)| {
                *k == Kind::Exec && m.as_deref().is_some_and(|m| m.starts_with("company-"))
            })
        },
    );
    let log = gate_log(&r);
    assert!(log.iter().all(|(_, _, ok)| *ok), "{log:#?}");
    // its exec calls went through the gate and were allowed (then reached run_exec)
    let execs: Vec<_> = log
        .iter()
        .filter(|(m, k, _)| {
            *k == Kind::Exec && m.as_deref().is_some_and(|m| m.starts_with("company-"))
        })
        .collect();
    eprintln!("allowed Pixel HQ execs: {}", execs.len());
    assert!(!execs.is_empty());
    let st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".state/approvals.json")).unwrap())
            .unwrap();
    assert_eq!(st["bundles"]["pixel-hq"]["status"], "grandfathered");
    // the one-time notice reaches the toasts
    until("the grandfathering notice", Duration::from_secs(10), || {
        run_frames(&r, 5);
        h.core.with_state(|a| {
            a.toasts
                .iter()
                .any(|t| t.text.starts_with("Mod review is on. 1 installed skin can run commands — still allowed: pixel-hq.") && t.level == "info")
        })
    });
}

#[test]
fn unapproved_bundle_calls_never_reach_run_exec() {
    let h = fixture();
    let home = home_copy(&h);
    // the migration happened earlier and nothing was approved since
    std::fs::create_dir_all(home.join(".state")).unwrap();
    std::fs::write(
        home.join(".state/approvals.json"),
        r#"{"version": 1, "migrated": true, "first_party": {}, "bundles": {}}"#,
    )
    .unwrap();
    let r = start(&h, &home);
    until("denied calls", Duration::from_secs(20), || {
        run_frames(&r, 30);
        gate_log(&r).iter().any(|(_, _, ok)| !ok)
    });
    let log = gate_log(&r);
    let denied: Vec<_> = log.iter().filter(|(_, _, ok)| !ok).collect();
    // every call a company-* (Pixel HQ) mod made was denied; seeded first-party mods are allowed
    assert!(log
        .iter()
        .filter(|(m, _, _)| m.as_deref().is_some_and(|m| m.starts_with("company-")))
        .all(|(_, _, ok)| !ok));
    assert!(!denied.is_empty());
    until("a blocked notice", Duration::from_secs(10), || {
        run_frames(&r, 5);
        h.core.with_state(|a| {
            a.toasts
                .iter()
                .any(|t| t.text.contains("blocked") && t.text.contains("mmux herdr audit"))
        })
    });
}

/// The UI test fixture homes carry `{"quiet": true}`: grandfathered the same, no toast, nothing blocked.
#[test]
fn a_quiet_home_is_grandfathered_without_a_toast() {
    let h = fixture();
    let home = home_copy(&h);
    std::fs::create_dir_all(home.join(".state")).unwrap();
    std::fs::write(
        home.join(".state/approvals.json"),
        r#"{"version": 1, "quiet": true}"#,
    )
    .unwrap();
    let r = start(&h, &home);
    until("capability calls", Duration::from_secs(20), || {
        run_frames(&r, 30);
        gate_log(&r).iter().any(|(_, k, _)| *k == Kind::Exec)
    });
    run_frames(&r, 30);
    assert!(gate_log(&r).iter().all(|(_, _, ok)| *ok));
    let toasts: Vec<String> = h
        .core
        .with_state(|a| a.toasts.iter().map(|t| t.text.clone()).collect());
    assert!(
        !toasts
            .iter()
            .any(|t| t.contains("Mod review") || t.contains("blocked")),
        "{toasts:#?}"
    );
}
