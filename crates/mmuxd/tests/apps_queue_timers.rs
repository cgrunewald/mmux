//! f47 test timers: the queue lease expiry scan is a daemon.toml knob (`[apps] queue_expire_ms`),
//! so in-process test daemons (mmux-fakefleet's `fast_timers()`) reclaim expired leases quickly.
//! Production keeps the old constants byte for byte.
//!
//! ```text
//!  [apps] queue_expire_ms   = 1000  (EXPIRE_EVERY_MS)   expired lease → ready, attempt + 1
//!  [apps] stream_accept_ms  = 10000 (ACCEPT_WAIT)       one-shot stream socket
//!  [apps] stream_eof_grace_ms = 5000 (EOF_GRACE)        stream writer after one side's EOF
//! ```
//!
//! cargo nextest run -p mmuxd --test apps_queue_timers

use std::time::Duration;

use mmuxd::config::{AppsSection, DaemonConfig};

#[test]
fn queue_expiry_default_is_the_production_constant() {
    assert_eq!(AppsSection::default().queue_expire_ms, 1_000);
    assert_eq!(mmux_appstate::queue::EXPIRE_EVERY_MS, 1_000);
    // the rest of `[apps]` is unchanged too
    let d = AppsSection::default();
    assert!(d.enabled);
    assert_eq!((d.stream_accept_ms, d.stream_eof_grace_ms), (10_000, 5_000));
    assert_eq!(mmuxd::apps::streams::ACCEPT_WAIT, Duration::from_secs(10));
}

#[test]
fn an_empty_or_old_daemon_toml_keeps_the_defaults_and_the_knobs_parse() {
    // a daemon.toml written before the knobs existed
    let old = DaemonConfig::parse("[apps]\nenabled = true\n").unwrap();
    assert_eq!(old.apps, AppsSection::default());
    assert_eq!(DaemonConfig::parse("").unwrap().apps, AppsSection::default());
    let fast = DaemonConfig::parse("[apps]\nqueue_expire_ms = 50\nstream_accept_ms = 1500\nstream_eof_grace_ms = 200\n").unwrap();
    assert_eq!((fast.apps.queue_expire_ms, fast.apps.stream_accept_ms, fast.apps.stream_eof_grace_ms), (50, 1_500, 200));
    assert!(fast.apps.enabled);
}
