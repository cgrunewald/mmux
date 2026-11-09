//! fu-ui (Diptych P3): a failed run's toast is plain words; engine names stay in the log (`Outcome::failure`).

use mmux_js::Outcome;

#[test]
fn engine_limits_read_as_plain_words() {
    let loopy = Outcome::Error("RuntimeLimitError: reached the maximum number of iteration loops on this execution".into());
    assert_eq!(loopy.toast().as_deref(), Some("Script stopped: a loop ran too many times"));
    assert!(loopy.failure().unwrap().contains("RuntimeLimitError"), "the detail is kept for the log");
    let deep = Outcome::Error("RuntimeLimitError: exceeded maximum number of recursive calls".into());
    assert_eq!(deep.toast().as_deref(), Some("Script stopped: it called itself too many times"));
    assert_eq!(Outcome::Killed { budget_ms: 2000 }.toast().as_deref(), Some("Script stopped: it ran longer than 2 s"));
    assert_eq!(Outcome::Killed { budget_ms: 300 }.toast().as_deref(), Some("Script stopped: it ran longer than 300 ms"));
    assert_eq!(Outcome::Killed { budget_ms: 1500 }.toast().as_deref(), Some("Script stopped: it ran longer than 1.5 s"));
}

#[test]
fn thrown_errors_keep_their_message_without_the_class() {
    assert_eq!(Outcome::Error("Error: no such branch".into()).toast().as_deref(), Some("Script error: no such branch"));
    assert_eq!(Outcome::Error("SyntaxError: unexpected token '}' at line 1, col 9".into()).toast().as_deref(), Some("Script has a mistake: unexpected token '}' at line 1, col 9"));
    assert_eq!(Outcome::Error("ReferenceError: foo is not defined".into()).toast().as_deref(), Some("Script error: foo is not defined"));
    assert_eq!(Outcome::Error("js-file: `x.js` is not a file".into()).toast().as_deref(), Some("Script file: `x.js` is not a file"));
    assert_eq!(Outcome::Cancelled.toast().as_deref(), Some("Script cancelled"));
    assert_eq!(Outcome::Ok(serde_json::Value::Null).toast(), None);
    for o in [Outcome::Error("TypeError: x is not a function".into()), Outcome::Error("RuntimeLimitError: whatever".into())] {
        let t = o.toast().unwrap();
        assert!(!t.contains("Error"), "engine class name in the toast: {t}");
    }
}
