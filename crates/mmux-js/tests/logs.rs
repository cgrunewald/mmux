//! f64: no snippet text, console.log arguments or error messages in logs above `trace`
//! (CONTRACTS §19.5, §2.5). Own test binary: it installs the process-wide subscriber.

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
    fn start(&self, c: HostCall, r: Reply) {
        r.send(Ok(json!({"echo": format!("{c:?}")})));
    }
}

#[test]
fn snippet_text_stays_at_trace() {
    let buf = Buf::default();
    let w = buf.clone();
    tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_ansi(false).with_writer(move || w.clone()).init();
    let e = Engine::new(EngineConfig::default(), Arc::new(H));
    let secret = "SECRET-7f3a";
    let runs = [
        format!("const s = '{secret}'; console.log('x', s); await mmux.commands.run('say {secret}'); return 1"),
        format!("throw new Error('{secret}')"),
        format!("{secret} is not valid js"),
        format!("undefinedThing_{}()", secret.replace('-', "_")),
    ];
    for r in &runs {
        let o = e.run_wait(Script::Inline(r.clone()), json!({"cwd": secret}), Duration::from_secs(20)).expect("hung");
        assert!(matches!(o, Outcome::Ok(_) | Outcome::Error(_)), "{o:?}");
    }
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("js run ended"), "debug lines are captured:\n{text}");
    let leaks: Vec<&str> = text.lines().filter(|l| (l.contains(secret) || l.contains("SECRET_7f3a")) && !l.contains("TRACE")).collect();
    assert!(leaks.is_empty(), "snippet text above trace:\n{}", leaks.join("\n"));
    assert!(text.lines().any(|l| l.contains("TRACE") && l.contains(secret)), "trace has the text (the capture works):\n{text}");
}
