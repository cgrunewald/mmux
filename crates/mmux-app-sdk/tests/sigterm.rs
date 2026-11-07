//! `run()` and SIGTERM (its own test binary: the signal flag is process-wide).
//! SIGTERM → serve patterns dropped (no new requests), running handlers get
//! up to 5 s, then `run` returns.

mod common;

use std::{
    ffi::c_int,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use common::{Fake, Reply};
use mmux_app_sdk::{install_term_handler, term_requested, App};
use serde_json::{json, Value};

extern "C" {
    fn raise(sig: c_int) -> c_int;
}

#[test]
fn sigterm_stops_run_gracefully_within_five_seconds() {
    let fake = Fake::start(|_| Reply::Default);
    let app = App::connect(fake.path()).unwrap();
    app.serve("job.*", |m| {
        let ms = m.data.as_u64().unwrap_or(0);
        thread::sleep(Duration::from_millis(ms));
        Ok(json!({"slept": ms}))
    })
    .unwrap();
    install_term_handler();
    let (tx, rx) = mpsc::channel();
    {
        let app = app.clone();
        thread::spawn(move || tx.send((app.run(), Instant::now())).unwrap());
    }
    // one short job and one that outlives the grace period
    fake.push_request("short", "job.a", json!(800));
    fake.push_request("long", "job.b", json!(20_000));
    thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    // SAFETY: raising a signal the handler above catches.
    assert_eq!(unsafe { raise(15) }, 0);
    assert!(term_requested());
    let (r, ended) = rx.recv_timeout(Duration::from_secs(10)).expect("run returned");
    r.unwrap();
    let took = ended - t0;
    assert!(took < Duration::from_millis(5600), "graceful stop within 5 s ({took:?})");
    assert!(took >= Duration::from_secs(4), "waited for the long handler up to the grace ({took:?})");
    // patterns were dropped first; the short job still answered
    let calls = fake.calls();
    let unserve = calls.iter().position(|c| c.method == "bus.serve" && c.params["patterns"] == json!([])).expect("serve dropped");
    let short = calls.iter().position(|c| c.method == "bus.respond" && c.params["id"] == "short").expect("short job answered");
    assert!(unserve < short, "unregistered before the drain finished");
    assert_eq!(calls[short].params["ok"], json!({"slept": 800}));
    assert!(app.is_stopped());
    assert_eq!(app.call("log", Value::Null).unwrap_err().code, mmux_app_sdk::ErrorCode::RelayDown);
}
