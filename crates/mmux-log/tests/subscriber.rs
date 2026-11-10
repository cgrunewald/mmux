//! The installed subscriber end to end: JSON records in `<dir>/<component>.jsonl` with
//! span fields flattened, redaction, runtime level change, Swift records and the panic hook.
//! One test per process (nextest), each with its own temp dir: the real home is never written.

use std::path::Path;

use mmux_log::{Component, Options, Stderr};
use serde_json::Value;

fn records(dir: &Path, c: Component) -> Vec<Value> {
    std::fs::read_to_string(c.file(dir)).unwrap_or_default().lines().map(|l| serde_json::from_str(l).expect("every line is JSON")).collect()
}

fn init(dir: &Path, c: Component, filter: &str) {
    std::env::remove_var("MMUX_LOG");
    let mut o = Options::new(c);
    o.dir = Some(dir.to_owned());
    o.default_filter = filter.into();
    o.stderr = Stderr::Off;
    o.version = "9.9.9".into();
    assert!(mmux_log::init(o));
}

#[test]
fn records_carry_fixed_and_span_fields_redacted() {
    let d = tempfile::tempdir().unwrap();
    init(d.path(), Component::Mmuxd, "info");
    mmux_log::set_node("forge");
    {
        let s = tracing::info_span!("hook", session = "s1", pane = 7u64, hook = "on-start");
        let _g = s.enter();
        let inner = tracing::info_span!("req", req = "r-42", host = "atlas");
        let _g2 = inner.enter();
        tracing::warn!(app = "echo", token = "abcd1234", level = "shadow", "connect failed: Authorization: Bearer xyz.abc.def");
    }
    tracing::debug!("filtered out at info");
    let v = records(d.path(), Component::Mmuxd);
    assert_eq!(v.len(), 1, "{v:?}");
    let r = &v[0];
    assert_eq!(r["level"], "warn");
    assert_eq!(r["component"], "mmuxd");
    assert_eq!(r["target"], "subscriber");
    assert_eq!(r["node"], "forge");
    assert_eq!(r["version"], "9.9.9");
    assert_eq!(r["pid"], std::process::id());
    assert_eq!((r["session"].as_str(), r["pane"].as_u64(), r["hook"].as_str(), r["req"].as_str(), r["host"].as_str(), r["app"].as_str()), (Some("s1"), Some(7), Some("on-start"), Some("r-42"), Some("atlas"), Some("echo")));
    assert_eq!(r["token"], "***", "secret-named field");
    assert_eq!(r["msg"], "connect failed: Authorization: ***");
    assert_eq!(r["field.level"], "shadow", "a clashing field keeps its value under field.<name>");
    assert_eq!(r["spans"], "hook:req");
    let ts = r["ts"].as_str().unwrap();
    assert_eq!(ts.len(), "2026-12-09T16:44:01.123Z".len());
    assert!(ts.ends_with('Z') && ts.as_bytes()[19] == b'.', "{ts}");
    let mode = std::fs::metadata(Component::Mmuxd.file(d.path())).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap();
    assert_eq!(mode, 0o600);
}

#[test]
fn registered_secrets_never_reach_the_file() {
    let d = tempfile::tempdir().unwrap();
    init(d.path(), Component::App, "info");
    mmux_log::redact::add_secret("pa55-word-handed-to-app");
    tracing::info!(detail = "env had pa55-word-handed-to-app", "got pa55-word-handed-to-app back");
    let raw = std::fs::read_to_string(Component::App.file(d.path())).unwrap();
    assert!(!raw.contains("pa55-word"), "{raw}");
    assert!(raw.contains("got *** back"), "{raw}");
}

#[test]
fn level_changes_at_runtime() {
    let d = tempfile::tempdir().unwrap();
    init(d.path(), Component::Mmuxd, "info");
    assert_eq!(mmux_log::filter(), "info");
    tracing::debug!("before: hidden");
    let prev = mmux_log::set_filter("debug").unwrap();
    assert_eq!(prev, "info");
    tracing::debug!("after: shown");
    assert!(mmux_log::set_filter("not a [ filter").is_err());
    assert_eq!(mmux_log::filter(), "debug", "a bad filter leaves the current one");
    mmux_log::set_filter("warn,subscriber=trace").unwrap();
    tracing::trace!("per-target trace: shown");
    let msgs: Vec<String> = records(d.path(), Component::Mmuxd).iter().map(|r| r["msg"].as_str().unwrap().to_owned()).collect();
    assert!(!msgs.iter().any(|m| m.contains("hidden")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m == "after: shown"), "{msgs:?}");
    assert!(msgs.iter().any(|m| m == "per-target trace: shown"), "{msgs:?}");
}

#[test]
fn swift_records_land_in_the_app_file() {
    let d = tempfile::tempdir().unwrap();
    init(d.path(), Component::App, "info");
    mmux_log::foreign(mmux_log::parse_level("error").unwrap(), "connect", "sheet failed: password=hunter22");
    mmux_log::foreign(mmux_log::parse_level("debug").unwrap(), "ui", "too chatty");
    let v = records(d.path(), Component::App);
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!((v[0]["target"].as_str(), v[0]["category"].as_str(), v[0]["level"].as_str()), (Some("swift"), Some("connect"), Some("error")));
    assert_eq!(v[0]["msg"], "sheet failed: password=***");
}

#[test]
fn panics_are_logged_with_a_backtrace() {
    let d = tempfile::tempdir().unwrap();
    init(d.path(), Component::Mmuxd, "info");
    let r = std::thread::Builder::new().name("worker-7".into()).spawn(|| panic!("boom at step {}", 3)).unwrap().join();
    assert!(r.is_err());
    let v = records(d.path(), Component::Mmuxd);
    let p = v.iter().find(|r| r["target"] == "panic").expect("panic record");
    assert_eq!(p["level"], "error");
    assert_eq!(p["msg"], "panic: boom at step 3");
    assert_eq!(p["thread"], "worker-7");
    assert!(p["location"].as_str().unwrap().contains("subscriber.rs"), "{p}");
    assert!(p["backtrace"].as_str().is_some_and(|b| !b.is_empty()), "{p}");
}

#[test]
fn stderr_is_human_and_redacted() {
    if std::env::var_os("MMUX_LOG_TEST_CHILD").is_some() {
        let d = tempfile::tempdir().unwrap();
        let mut o = Options::new(Component::Relay);
        o.dir = Some(d.path().to_owned());
        assert!(mmux_log::init(o));
        tracing::warn!(hub = "wss://h/bus", "dial failed: Authorization: Bearer abc.def.ghi password=hunter22");
        return;
    }
    // the test binary again, as a child, so its stderr can be read
    let o = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "stderr_is_human_and_redacted", "--nocapture"]).env("MMUX_LOG_TEST_CHILD", "1").env_remove("MMUX_LOG").output().unwrap();
    assert!(o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("WARN") && err.contains("dial failed: Authorization: ***"), "{err}");
    assert!(!err.contains("hunter22") && !err.contains("abc.def"), "{err}");
    assert!(!err.contains('\x1b'), "no ANSI off a terminal: {err:?}");
}
