//! The C ABI as Swift uses it (include/mmux_core.h) + the mmux-ctl binary + mmux://.
mod common;
use common::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use mmux_ffi::capi::*;

static STATES: AtomicU32 = AtomicU32::new(0);
static RELEASED: AtomicU32 = AtomicU32::new(0);
static LAST: Mutex<String> = Mutex::new(String::new());

extern "C" fn on_state(_: *mut c_void, j: *const c_char) {
    STATES.fetch_add(1, Ordering::SeqCst);
    *LAST.lock().unwrap() = unsafe { CStr::from_ptr(j) }.to_string_lossy().into();
}
extern "C" fn on_frame(_: *mut c_void, _: *const c_char, _: *const c_char) {}
extern "C" fn on_ctl(_: *mut c_void, _: u64, _: *const c_char) {}
extern "C" fn on_str(_: *mut c_void, _: *const c_char) {}
extern "C" fn release(_: *mut c_void) {
    RELEASED.fetch_add(1, Ordering::SeqCst);
}

fn obs() -> MmuxObserver {
    MmuxObserver {
        ctx: std::ptr::null_mut(),
        on_state: Some(on_state),
        on_pane_frame: Some(on_frame),
        on_ctl_request: Some(on_ctl),
        on_toast: Some(on_str),
        on_open_url: Some(on_str),
        release: Some(release),
    }
}

fn take(p: *mut c_char) -> String {
    assert!(!p.is_null());
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { mmux_string_free(p) };
    s
}

#[test]
fn c_abi_lifecycle_and_calls() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CString::new(dir.path().join("cfg").display().to_string()).unwrap();
    let data = CString::new(dir.path().join("data").display().to_string()).unwrap();
    unsafe {
        assert!(CStr::from_ptr(mmux_core_version())
            .to_str()
            .unwrap()
            .contains("ffi 1"));
        // bad mode → NULL + error, observer released
        let mut err: *mut c_char = std::ptr::null_mut();
        let bad = CString::new("{\"mode\":\"nope\"}").unwrap();
        let c = mmux_core_new(cfg.as_ptr(), data.as_ptr(), bad.as_ptr(), obs(), &mut err);
        assert!(c.is_null());
        assert!(take(err).contains("bad mode_json"));
        assert_eq!(RELEASED.load(Ordering::SeqCst), 1);

        let mode = CString::new(format!(
            "{{\"mode\":\"fixture\",\"path\":\"{}\",\"ctl\":false}}",
            fixture_path().display()
        ))
        .unwrap();
        let c = mmux_core_new(cfg.as_ptr(), data.as_ptr(), mode.as_ptr(), obs(), &mut err);
        assert!(!c.is_null());
        assert!(
            STATES.load(Ordering::SeqCst) >= 1,
            "first on_state before new returns"
        );
        assert!(LAST.lock().unwrap().contains("\"seq\""));

        mmux_core_viewport(c, 1, 1400.0, 820.0, 7.5, 18.0, 2.0);
        let intent = CString::new("{\"intent\":\"command\",\"text\":\"workspace 2\"}").unwrap();
        assert_eq!(mmux_core_dispatch(c, intent.as_ptr(), &mut err), MMUX_OK);
        let bad = CString::new("{\"intent\":\"nope\"}").unwrap();
        assert_eq!(
            mmux_core_dispatch(c, bad.as_ptr(), &mut err),
            MMUX_ERR_INVALID_ARG
        );
        assert!(take(err).contains("bad intent"));
        let cmd = CString::new("workspace 1").unwrap();
        assert_eq!(mmux_core_command(c, cmd.as_ptr()), MMUX_OK);

        // ⌃S → pending
        let chars = CString::new("s").unwrap();
        let k = MmuxKeyEvent {
            keycode: 1,
            chars: chars.as_ptr(),
            text: std::ptr::null(),
            mods: 1,
            is_repeat: false,
            is_release: false,
            synthetic: false,
        };
        assert_eq!(mmux_core_key_event(c, &k), 2);
        let esc = CString::new("\u{1b}").unwrap();
        let k = MmuxKeyEvent {
            keycode: 53,
            chars: esc.as_ptr(),
            text: std::ptr::null(),
            mods: 0,
            is_repeat: false,
            is_release: false,
            synthetic: false,
        };
        assert_eq!(mmux_core_key_event(c, &k), 0);

        let m = MmuxMouseEvent {
            window: 1,
            x: 600.0,
            y: 200.0,
            kind: 0,
            button: 1,
            mods: 0,
            click_count: 1,
            dx: 0.0,
            dy: 0.0,
            precise: false,
            synthetic: false,
            element: std::ptr::null(),
        };
        assert_eq!(mmux_core_mouse_event(c, &m), MMUX_OK);
        let m = MmuxMouseEvent { kind: 99, ..m };
        assert_eq!(mmux_core_mouse_event(c, &m), MMUX_ERR_INVALID_ARG);

        let frames =
            CString::new("[{\"id\":\"insp.tab:doc\",\"rect\":{\"x\":1,\"y\":2,\"w\":3,\"h\":4}}]")
                .unwrap();
        assert_eq!(mmux_core_frames(c, 1, frames.as_ptr()), MMUX_OK);
        let tree = take(mmux_core_tree_json(c, 1));
        assert!(tree.contains("\"x\":1.0") || tree.contains("\"x\":1"));
        let v = take(mmux_core_view_json(c));
        assert!(v.contains("\"windows\""));
        let p = CString::new("current_workspace").unwrap();
        assert_eq!(take(mmux_core_state_json(c, p.as_ptr())), "\"1\"");
        assert_eq!(take(mmux_core_ctl_socket_path(c)), "");
        mmux_core_request_full_frame(c, std::ptr::null());
        let text = CString::new("echo pasted\r").unwrap();
        assert_eq!(mmux_core_paste(c, std::ptr::null(), text.as_ptr()), MMUX_OK);

        // mmux:// scheme: fixture page → 200; other connected-host paths → 404 until FETCH; unknown host → 502
        let u = CString::new("mmux://forge/~/src/mmux/docs/design.html").unwrap();
        let mut body = MmuxBytes {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut mime: *mut c_char = std::ptr::null_mut();
        assert_eq!(
            mmux_core_scheme_fetch(c, u.as_ptr(), &mut body, &mut mime),
            200
        );
        assert_eq!(take(mime), "text/html");
        mmux_bytes_free(body);
        let sel = CString::new("forge/1").unwrap();
        assert!(mmux_core_selection_text(c, sel.as_ptr()).is_null());
        for (url, want) in [
            ("mmux://forge/~/src/mmux/docs/other.html", 404),
            ("mmux://nowhere/x", 502),
            ("http://x", 400),
        ] {
            let u = CString::new(url).unwrap();
            let mut body = MmuxBytes {
                ptr: std::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut mime: *mut c_char = std::ptr::null_mut();
            assert_eq!(
                mmux_core_scheme_fetch(c, u.as_ptr(), &mut body, &mut mime),
                want,
                "{url}"
            );
            assert_eq!(take(mime), "text/plain");
            assert!(body.len > 0);
            mmux_bytes_free(body);
        }
        let r = CString::new("{\"ok\":true}").unwrap();
        assert_eq!(mmux_core_ctl_reply(c, 4242, r.as_ptr()), MMUX_ERR_NOT_FOUND);

        mmux_core_shutdown(c);
        assert_eq!(mmux_core_command(c, cmd.as_ptr()), MMUX_ERR_SHUTDOWN);
        mmux_core_free(c);
        assert_eq!(
            RELEASED.load(Ordering::SeqCst),
            2,
            "release exactly once per core"
        );
    }
}

#[test]
fn mmux_ctl_binary_talks_to_the_app() {
    let h = fixture();
    let bin = env!("CARGO_BIN_EXE_mmux-ctl");
    let run = |args: &[&str]| {
        let o = std::process::Command::new(bin)
            .arg("--socket")
            .arg(h.sock())
            .arg("--agent")
            .arg("claude")
            .args(args)
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).to_string(),
            String::from_utf8_lossy(&o.stderr).to_string(),
        )
    };
    let (code, out, _) = run(&["state", "--path", "current_workspace"]);
    assert_eq!((code, out.trim()), (0, "\"1\""));
    let (code, out, _) = run(&["run", "workspace", "2"]);
    assert_eq!(code, 0);
    // m11: piped → one compact JSON line per reply
    assert!(out.contains("\"workspace\":\"2\""), "{out}");
    assert_eq!(out.trim_end().lines().count(), 1);
    let (code, out, _) = run(&["find", "role:workspace"]);
    assert_eq!(code, 0);
    assert!(out.contains("sidebar.ws:2"));
    let (code, _, _) = run(&["wait", "--for", "workspace == '2'", "--timeout", "2s"]);
    assert_eq!(code, 0);
    let (code, _, err) = run(&["wait", "--for", "workspace == '7'", "--timeout", "200ms"]);
    assert_eq!(code, 1);
    assert!(err.contains("timeout"));
    let (code, out, _) = run(&["keys", "<C-s>i"]);
    assert_eq!(code, 0);
    assert!(out.contains("state_after"));
    let (code, out, err) = run(&["bogus"]);
    assert_eq!(code, 1);
    assert!(err.contains("unknown command"));
    // m11: the failure is a JSON line on stdout too (the driver merges the streams)
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("unknown command"));
    // M5: a failing `run` is ok:false
    let (code, out, _) = run(&["run", "split right --host nosuchhost"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("\"ok\":false"));
    // call: raw JSON from stdin
    let mut ch = std::process::Command::new(bin)
        .arg("--socket")
        .arg(h.sock())
        .arg("call")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    ch.stdin
        .take()
        .unwrap()
        .write_all(br#"{"cmd":"say","args":{"text":"hi"}}"#)
        .unwrap();
    let o = ch.wait_with_output().unwrap();
    assert!(o.status.success());
    assert_eq!(view(&h)["status"]["say"], "hi");
}
