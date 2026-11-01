#![allow(dead_code)]
//! Test harness: a fake Swift observer that records callbacks and answers ctl UI
//! requests (writes a tiny PNG for shots, approves approvals) like the app would.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use mmux_ffi::{Core, CoreMode, Observer, PaneFrame};
use serde_json::Value;

#[derive(Default)]
pub struct Rec {
    pub states: Vec<Value>,
    pub frames: Vec<PaneFrame>,
    pub ctl: Vec<(u64, Value)>,
    pub toasts: Vec<Value>,
    pub urls: Vec<String>,
}

pub struct FakeObs {
    pub rec: Mutex<Rec>,
    pub core: OnceLock<Weak<Core>>,
    /// Answer UI requests with ok=false.
    pub refuse: Mutex<bool>,
}

impl FakeObs {
    pub fn new() -> Arc<FakeObs> {
        Arc::new(FakeObs {
            rec: Mutex::default(),
            core: OnceLock::new(),
            refuse: Mutex::new(false),
        })
    }
}

/// 1x1 PNG.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

impl Observer for FakeObs {
    fn on_state(&self, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .states
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_pane_frame(&self, _p: &str, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .frames
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_ctl_request(&self, id: u64, j: &str) {
        let v: Value = serde_json::from_str(j).unwrap();
        self.rec.lock().unwrap().ctl.push((id, v.clone()));
        let refuse = *self.refuse.lock().unwrap();
        let reply = if refuse {
            serde_json::json!({"ok": false, "error": "refused by test"})
        } else if v["kind"] == "shot" {
            let out = v["out"].as_str().unwrap();
            std::fs::write(out, PNG).unwrap();
            serde_json::json!({"ok": true, "path": out, "w": 1, "h": 1})
        } else {
            serde_json::json!({"ok": true})
        };
        // answer from the callback thread (re-entrancy)
        if let Some(c) = self.core.get().and_then(|w| w.upgrade()) {
            assert!(c.ctl_reply(id, &reply.to_string()));
        }
    }
    fn on_toast(&self, j: &str) {
        self.rec
            .lock()
            .unwrap()
            .toasts
            .push(serde_json::from_str(j).unwrap());
    }
    fn on_open_url(&self, u: &str) {
        self.rec.lock().unwrap().urls.push(u.into());
    }
}

pub fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/three-hosts.json")
}

pub struct H {
    pub core: Arc<Core>,
    pub obs: Arc<FakeObs>,
    pub dir: tempfile::TempDir,
}

impl H {
    pub fn sock(&self) -> PathBuf {
        PathBuf::from(self.core.ctl_socket_path().expect("ctl socket"))
    }
}

pub fn start(mode: CoreMode, dir: tempfile::TempDir) -> H {
    let obs = FakeObs::new();
    let core = Arc::new(
        Core::new(
            dir.path().join("cfg"),
            dir.path().join("data"),
            mode,
            obs.clone(),
        )
        .expect("core"),
    );
    let _ = obs.core.set(Arc::downgrade(&core));
    H { core, obs, dir }
}

/// Short socket path (macOS sun_path limit is 104 bytes).
pub fn sock_path(dir: &tempfile::TempDir) -> String {
    let p = dir.path().join("c.sock");
    if p.as_os_str().len() < 100 {
        return p.display().to_string();
    }
    format!(
        "/tmp/mmux-test-{}-{}.sock",
        std::process::id(),
        rand_suffix()
    )
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        % 1_000_000_007
}

pub fn fixture() -> H {
    let dir = tempfile::tempdir().unwrap();
    let s = sock_path(&dir);
    start(
        CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), true),
        dir,
    )
}

pub fn until(what: &str, t: Duration, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + t;
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

pub fn view(h: &H) -> Value {
    serde_json::from_str(&h.core.view_json()).unwrap()
}
