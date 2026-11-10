//! `mmux.sh.run` (streamed output to `onOutput`, waiting is free) and `mmux.ui.sheet` /
//! `mmux.ui.toast` (docs/hooks.md) against a fake host: the SDK side only. The app's host (real
//! processes, the hook sheet) is proven in mmux-ffi tests/hooks.rs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_js::{code, Engine, EngineConfig, Host, HostCall, HostError, Outcome, Reply, Script};
use serde_json::{json, Value};

const HANG: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    runs: Mutex<Vec<u64>>,
}

impl Host for Fake {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        let r = match &call {
            HostCall::UiSheet { opts } => Ok(json!(7)).inspect(|_| self.calls.lock().unwrap().push(format!("sheet {}", opts["title"]))),
            HostCall::UiSheetOp { id, op, opts } => Ok(Value::Null).inspect(|_| self.calls.lock().unwrap().push(format!("{op} {id} {opts}"))),
            HostCall::UiToast { text, level } => Ok(Value::Null).inspect(|_| self.calls.lock().unwrap().push(format!("toast {level} {text}"))),
            c => Err(HostError::new(code::INVALID, c.name())),
        };
        r
    }

    fn start(&self, call: HostCall, reply: Reply) {
        self.runs.lock().unwrap().push(reply.run());
        match call {
            HostCall::ShRun { cmd, timeout_ms, stream } => {
                self.calls.lock().unwrap().push(format!("sh {cmd} {timeout_ms} {stream}"));
                // a process printing twice, a while apart, then exiting 3 (another thread, as the app does)
                let p = reply.progress_sender();
                std::thread::spawn(move || {
                    p.send(json!("Confirm user presence\n"));
                    std::thread::sleep(Duration::from_millis(300));
                    p.send(json!("Identity added\n"));
                    reply.send(Ok(json!({"code": 3, "stdout": "Confirm user presence\nIdentity added\n", "stderr": ""})));
                });
            }
            HostCall::UiSheetWait { id } => {
                self.calls.lock().unwrap().push(format!("wait {id}"));
                reply.send(Ok(json!("retry")));
            }
            c => reply.send(Err(HostError::new(code::INVALID, c.name()))),
        }
    }
}

#[test]
fn sh_run_streams_to_on_output_and_waiting_is_not_cpu() {
    let fake = Arc::new(Fake::default());
    // 100 ms of CPU budget; the process takes 300 ms: waiting on it is free
    let e = Engine::new(EngineConfig { budget_ms: 100, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None }, fake.clone());
    let src = r#"
        const seen = [];
        const r = await mmux.sh.run("ssh-add -K", { timeout: "90s", onOutput: (t) => seen.push(t.trim()) });
        return { code: r.code, seen, out: r.stdout.split("\n").length };
    "#;
    let o = e.run_wait(Script::Inline(src.into()), Value::Null, HANG).expect("hung");
    assert_eq!(o, Outcome::Ok(json!({"code": 3, "seen": ["Confirm user presence", "Identity added"], "out": 3})));
    assert_eq!(fake.calls.lock().unwrap()[0], "sh ssh-add -K 90000 true");
    assert!(fake.runs.lock().unwrap()[0] > 0, "the reply carries its run id");
    // without onOutput: not streamed
    let o = e.run_wait(Script::Inline("return (await mmux.sh.run('true')).code".into()), Value::Null, HANG).unwrap();
    assert_eq!(o, Outcome::Ok(json!(3)));
    assert!(fake.calls.lock().unwrap().iter().any(|c| c == "sh true 0 false"));
    // bad input is a TypeError before the host sees it
    let o = e.run_wait(Script::Inline("await mmux.sh.run('  ')".into()), Value::Null, HANG).unwrap();
    assert!(matches!(o, Outcome::Error(ref m) if m.contains("non-empty")), "{o:?}");
}

#[test]
fn ui_sheet_handle_and_toast() {
    let fake = Arc::new(Fake::default());
    let e = Engine::new(EngineConfig::default(), fake.clone());
    let src = r#"
        const s = mmux.ui.sheet({ title: "Touch your key", buttons: ["Retry", "Skip"] });
        s.output("waiting…\n");
        s.update({ message: "tap it" });
        const b = await s.wait();
        s.close();
        mmux.ui.toast("key ready", { level: "warn" });
        return [s.id, b];
    "#;
    let o = e.run_wait(Script::Inline(src.into()), Value::Null, HANG).expect("hung");
    assert_eq!(o, Outcome::Ok(json!([7, "retry"])));
    let calls = fake.calls.lock().unwrap().clone();
    assert_eq!(calls, vec!["sheet \"Touch your key\"", "output 7 {\"text\":\"waiting…\\n\"}", "update 7 {\"message\":\"tap it\"}", "wait 7", "close 7 null", "toast warn key ready"]);
}
