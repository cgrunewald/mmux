//! A budget kill and a script error each leave a warn line (with run id and
//! dur_ms) but never the script text. Own test binary: it installs the
//! process-wide subscriber.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_js::{Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, Script};
use serde_json::{json, Value};

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct H;
impl Host for H {
    fn sync(&self, _: HostCall) -> Result<Value, HostError> {
        Ok(Value::Null)
    }
    fn start(&self, _: HostCall, r: Reply) {
        r.send(Ok(Value::Null));
    }
}

#[test]
fn budget_kill_and_error_warn_without_text() {
    let buf = Buf::default();
    let w = buf.clone();
    tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_ansi(false).with_writer(move || w.clone()).init();
    let e = Engine::new(EngineConfig { budget_ms: 50, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None }, Arc::new(H));
    let o = e.run_wait(Script::Inline("let SECRET_k = 1; for (;;) {}".into()), json!({}), Duration::from_secs(20)).expect("hung");
    assert!(matches!(o, Outcome::Killed { .. }), "{o:?}");
    let o = e.run_wait(Script::Inline("throw new Error('SECRET_e')".into()), json!({}), Duration::from_secs(20)).expect("hung");
    assert!(matches!(o, Outcome::Error(_)), "{o:?}");
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    let kill = text.lines().find(|l| l.contains("WARN") && l.contains("js run killed")).unwrap_or_else(|| panic!("no budget-kill warn:\n{text}"));
    assert!(kill.contains("dur_ms=") && kill.contains("budget_ms=50"), "{kill}");
    assert!(text.lines().any(|l| l.contains("WARN") && l.contains("js run failed")), "no error warn:\n{text}");
    assert!(!text.contains("SECRET_"), "script text leaked:\n{text}");
}
