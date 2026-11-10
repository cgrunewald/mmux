//! Log coverage: the events a debugging session relies on exist (each test fails if its
//! event is removed). A process-global capture subscriber records level, message and
//! fields (+ enclosing span fields); tests filter by a value unique to them.

use std::{
    collections::BTreeMap,
    fmt::Debug,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use mmux_core::{
    conn::{ConnectOpts, HostConn},
    connector::{local::LocalConnector, ui::NullUi, Ui},
    hookproc::{self, CancellationToken, Exit, ShellCmd},
};
use tracing::{
    field::{Field, Visit},
    span, Event, Instrument, Level, Subscriber,
};
use tracing_subscriber::{layer::Context, prelude::*, registry::LookupSpan, Layer};

#[derive(Clone, Debug)]
struct Captured {
    level: Level,
    message: String,
    fields: BTreeMap<String, String>,
}

static EVENTS: Mutex<Vec<Captured>> = Mutex::new(Vec::new());
static INIT: OnceLock<()> = OnceLock::new();

#[derive(Default)]
struct Fields(BTreeMap<String, String>);
impl Visit for Fields {
    fn record_debug(&mut self, f: &Field, v: &dyn Debug) {
        self.0.insert(f.name().to_string(), format!("{v:?}"));
    }
    fn record_str(&mut self, f: &Field, v: &str) {
        self.0.insert(f.name().to_string(), v.to_string());
    }
}

struct SpanFields(BTreeMap<String, String>);

struct Cap;
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Cap {
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        let mut f = Fields::default();
        attrs.record(&mut f);
        if let Some(s) = ctx.span(id) {
            s.extensions_mut().insert(SpanFields(f.0));
        }
    }
    fn on_event(&self, ev: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        if let Some(scope) = ctx.event_scope(ev) {
            for s in scope.from_root() {
                if let Some(sf) = s.extensions().get::<SpanFields>() {
                    fields.extend(sf.0.clone());
                }
            }
        }
        let mut own = Fields::default();
        ev.record(&mut own);
        let message = own.0.remove("message").unwrap_or_default();
        fields.extend(own.0);
        EVENTS.lock().unwrap().push(Captured { level: *ev.metadata().level(), message, fields });
    }
}

fn install() {
    INIT.get_or_init(|| {
        let _ = tracing_subscriber::registry().with(Cap).try_init();
    });
}

fn find(pred: impl Fn(&Captured) -> bool) -> Option<Captured> {
    EVENTS.lock().unwrap().iter().find(|e| pred(e)).cloned()
}

fn dump() -> String {
    format!("{:#?}", EVENTS.lock().unwrap())
}

/// A host whose daemon socket does not exist: the connect fails, and the log says which host
/// failed and why (warn per attempt, error when it gives up).
#[tokio::test]
async fn host_connect_failure_is_logged_with_host_and_err() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let host = "logs-test-unreachable";
    let c = LocalConnector { socket: Some(dir.path().join("nope.sock")), mmuxd: None };
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { bootstrap: None, initial_attempts: 1, reconnect: false, ..Default::default() };
    let r = HostConn::connect(host, Arc::new(c), ui, opts).await;
    assert!(r.is_err(), "connect to a missing socket must fail");

    let attempt = find(|e| e.level == Level::WARN && e.message == "host connect attempt failed" && e.fields.get("host").map(String::as_str) == Some(host));
    let attempt = attempt.unwrap_or_else(|| panic!("no warn `host connect attempt failed` for {host}\n{}", dump()));
    assert!(attempt.fields.get("err").is_some_and(|e| e.contains("nope.sock")), "err names the failure: {attempt:?}");
    assert!(attempt.fields.contains_key("class"), "{attempt:?}");

    let failed = find(|e| e.level == Level::ERROR && e.message == "host connect failed" && e.fields.get("host").map(String::as_str) == Some(host));
    let failed = failed.unwrap_or_else(|| panic!("no error `host connect failed` for {host}\n{}", dump()));
    assert!(failed.fields.contains_key("err"), "{failed:?}");
    // the host_conn span carries the connector kind to every event inside it
    assert_eq!(failed.fields.get("connector").map(String::as_str), Some("local"), "{failed:?}");
}

/// A hook command over its timeout: hookproc logs a warn with how long it ran; the hook's
/// name comes from the caller's span.
#[tokio::test]
async fn hook_timeout_is_logged_with_hook_and_dur_ms() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let c = ShellCmd { shell: "/bin/sh".into(), cmd: "sleep 30".into(), cwd: dir.path().into(), env: vec![], timeout: Some(Duration::from_millis(200)) };
    let span = tracing::info_span!("hook_run", hook = "logs-test-slow-hook");
    let d = hookproc::run(c, CancellationToken::new(), |_| {}, |_, _| {}).instrument(span).await.unwrap();
    assert_eq!(d.exit, Exit::Timeout);

    let e = find(|e| e.level == Level::WARN && e.message == "hookproc: timeout" && e.fields.get("hook").map(String::as_str) == Some("logs-test-slow-hook"));
    let e = e.unwrap_or_else(|| panic!("no warn `hookproc: timeout` in the hook's span\n{}", dump()));
    let ms: u64 = e.fields.get("dur_ms").and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("dur_ms missing: {e:?}"));
    assert!(ms >= 200, "dur_ms = {ms}");
    // never the command text
    assert!(!format!("{e:?}").contains("sleep 30"), "{e:?}");
}
