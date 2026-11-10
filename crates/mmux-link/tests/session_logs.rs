//! Link sessions leave a debugging trail: an auth refusal warns on both ends,
//! the dialer logs `link up` (info) with its session and a dropped transport
//! as `link lost` (warn). Fails if any of those events is removed.

use std::{
    fmt::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use mmux_link::{
    mem::MemDriver,
    session::{AuthAttempt, Authenticator, SessionOpts, Signer},
    DialTarget, HelloSpec, LinkState, SessionClient, SessionServer,
};

const URL: &str = "mem://hub/bus";
const NODE: &str = "logbox-1";
const FABRIC: &str = "logfab";

/// One line per event: `LEVEL message k=v …` plus the fields of every span created.
struct Capture(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
        if f.name() == "message" {
            let _ = write!(self.0, "{v:?} ");
        } else {
            let _ = write!(self.0, "{}={v:?} ", f.name());
        }
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> { Some(tracing::level_filters::LevelFilter::TRACE) }
    fn new_span(&self, a: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut s = self.0.lock().unwrap();
        let _ = write!(s, "\nSPAN {} ", a.metadata().name());
        a.record(&mut Fields(&mut s));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, e: &tracing::Event<'_>) {
        let mut s = self.0.lock().unwrap();
        let _ = write!(s, "\n{} ", e.metadata().level());
        e.record(&mut Fields(&mut s));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

struct Sig(&'static str);
impl Signer for Sig {
    fn node(&self) -> String { NODE.into() }
    fn sign(&self, t: &[u8]) -> String { format!("{}:{}", self.0, t.len()) }
}

struct Auth;
impl Authenticator for Auth {
    fn verify(&self, a: &AuthAttempt) -> Result<(), String> {
        if a.sig == format!("good:{}", a.transcript.len()) {
            Ok(())
        } else {
            Err("bad signature".into())
        }
    }
}

fn opts() -> SessionOpts {
    SessionOpts { backoff_min: Duration::from_millis(5), backoff_max: Duration::from_millis(50), heartbeat: Duration::from_secs(2), resume_window: Duration::from_secs(30), handshake: Duration::from_secs(5) }
}

async fn wait_log(log: &Arc<Mutex<String>>, what: &str, pred: impl Fn(&str) -> bool) {
    for _ in 0..750 {
        if log.lock().unwrap().lines().any(&pred) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no log line for {what}:\n{}", log.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_auth_refusal_up_and_lost_are_logged() {
    let log = Arc::new(Mutex::new(String::new()));
    tracing::subscriber::set_global_default(Capture(log.clone())).expect("only this test installs a subscriber");
    let hello = HelloSpec { node: NODE.into(), fabric: FABRIC.into(), token: Some("tok-never-logged".into()) };

    // 1. wrong key: the hub warns (auth), the dialer warns once and retries
    let mem = MemDriver::new();
    let server = Arc::new(SessionServer::with_opts(Arc::new(mem.listen(URL)), Arc::new(Auth), opts()));
    let s2 = server.clone();
    let acc = tokio::spawn(async move { s2.accept().await });
    let (_streams, handle) = SessionClient::start_with(Arc::new(mem.clone()), DialTarget::new(URL, "hub"), hello.clone(), Arc::new(Sig("bad")), opts());
    wait_log(&log, "hub auth refusal", |l| l.starts_with("WARN") && l.contains("link handshake refused: auth") && l.contains("code=\"auth\"")).await;
    wait_log(&log, "dialer connect failure", |l| l.starts_with("WARN") && l.contains("link connect failed") && l.contains("code=\"auth\"")).await;
    assert!(log.lock().unwrap().contains(&format!("SPAN link peer=hub node={NODE} fabric={FABRIC}")), "dialer span carries peer/node/fabric:\n{}", log.lock().unwrap());
    handle.close();
    acc.abort();

    // 2. right key: link up (info), then a cut transport: link lost (warn)
    let mem = MemDriver::new();
    let server = Arc::new(SessionServer::with_opts(Arc::new(mem.listen(URL)), Arc::new(Auth), opts()));
    let s2 = server.clone();
    tokio::spawn(async move {
        let mut held = Vec::new(); // a dropped hub stream ends the session (bye)
        while let Ok(a) = s2.accept().await {
            held.push(a);
        }
    });
    let (_streams, handle) = SessionClient::start_with(Arc::new(mem.clone()), DialTarget::new(URL, "hub"), hello, Arc::new(Sig("good")), opts());
    let mut st = handle.state();
    tokio::time::timeout(Duration::from_secs(15), st.wait_for(|s| matches!(s, LinkState::Up { .. }))).await.unwrap().unwrap();
    wait_log(&log, "link up", |l| l.starts_with("INFO") && l.contains("link up") && l.contains("session=")).await;
    mem.cut("test cut");
    wait_log(&log, "link lost", |l| l.starts_with("WARN") && l.contains("link lost; reconnecting") && l.contains("err=")).await;
    handle.close();
    // the first dialer (closed above) logs one too: wait for both
    for _ in 0..750 {
        if log.lock().unwrap().lines().filter(|l| l.starts_with("INFO") && l.contains("link closed")).count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(log.lock().unwrap().lines().filter(|l| l.starts_with("INFO") && l.contains("link closed")).count(), 2, "{}", log.lock().unwrap());

    let all = log.lock().unwrap().clone();
    assert!(!all.contains("tok-never-logged"), "token in logs:\n{all}");
}
