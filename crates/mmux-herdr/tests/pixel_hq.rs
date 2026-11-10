//! h16: Pixel HQ end to end, headless. A real in-process mmuxd (unix socket in a temp dir) + the app core
//! (mmux-ffi `Core`, live mode, connected to that daemon) + the herdr engine on the Pixel HQ fixture home
//! (a temp copy of tests/fixtures/px-home; never ~/.config). Agent panes run a script that reports
//! `OSC 7501 state=…;app=…` and sets `hc label agent.context=…` with the real `hc` binary, so desks, HP bars and
//! status chips come from the same daemon → bridge → JS path the app uses.
//!
//! One test owns the process env (`MMUX_SOCKET`, `MMUX_CONFIG`, `MMUX_HC`): everything runs in
//! `pixel_hq_end_to_end`, including the frame-time measurement (asserted < 8 ms p95 in release builds).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mmux_ffi::herdr::{self, Running, StartOptions};
use mmux_ffi::{Core, CoreMode, Observer};
use mmux_herdr::{HerdrData, Input, Level, Mods, MonoMeasure, Rect};
use serde_json::{json, Value};

const W: f32 = 1440.0;
const H: f32 = 900.0;
/// Cap on condition waits: only a broken pipeline reaches it (frames render slowly on a loaded machine).
const T: Duration = Duration::from_secs(60);

struct Quiet;
impl Observer for Quiet {
    fn on_state(&self, _: &str) {}
    fn on_pane_frame(&self, _: &str, _: &str) {}
    fn on_ctl_request(&self, _: u64, _: &str) {}
    fn on_toast(&self, _: &str) {}
    fn on_open_url(&self, _: &str) {}
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The real `hc` (crates/mmux-cli), built beside this test binary's profile when missing.
fn hc_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().and_then(Path::parent).unwrap().to_path_buf(); // target/<profile>
    let bin = dir.join("hc");
    if !bin.is_file() {
        let mut c = Command::new(option_env!("CARGO").unwrap_or("cargo"));
        c.current_dir(root())
            .args(["build", "-q", "-p", "mmux-cli", "--bin", "hc"]);
        if !cfg!(debug_assertions) {
            c.arg("--release");
        }
        let st = c.status().expect("cargo build hc");
        assert!(st.success(), "cargo build -p mmux-cli --bin hc");
    }
    assert!(bin.is_file(), "hc at {}", bin.display());
    bin
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

struct World {
    _rt: tokio::runtime::Runtime,
    _daemon: Arc<mmuxd::Daemon>,
    dir: tempfile::TempDir,
    core: Core,
    run: Arc<Running>,
    hc: PathBuf,
    now: u64,
}

impl World {
    fn new() -> World {
        let hc = hc_bin();
        // short path: unix socket paths are limited to ~104 bytes on macOS
        let dir = tempfile::Builder::new()
            .prefix("pxhq")
            .tempdir_in("/tmp")
            .unwrap();
        let d = dir.path();
        let sock = d.join("d.sock");
        // `wsl` is a machine hc lists (unreachable: its ssh target does not resolve); the core only connects
        // the local daemon (autoconnect of wsl fails fast and stays failed)
        let config = "[hosts.wsl]\ntarget = \"nobody@wsl.invalid\"\nconnect = \"ssh\"\n";
        std::fs::create_dir_all(d.join("cfg")).unwrap();
        std::fs::write(d.join("cfg/config.toml"), config).unwrap();
        // the whole process (daemon panes, core, the bridge's hc) uses this daemon and this config
        std::env::set_var("MMUX_SOCKET", &sock);
        std::env::set_var("MMUX_CONFIG", d.join("cfg/config.toml"));
        std::env::set_var("MMUX_BOOTSTRAP", "never");
        std::env::set_var("MMUX_HC", &hc);
        std::env::remove_var("HC_TERMINAL_ID");
        // mods read agent files under $HOME (~/.codex, ~/.claude): an empty home, never the user's
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::env::set_var("HOME", d.join("home"));
        // company-agents polls Codex vitals from ~/.codex/sessions (CODEX_VITALS_PY) and relabels the pane with
        // what it read, an empty agent.context when it finds no rollout. Whether that poll lands before the
        // HP assertions was timing (scanCodex runs every 8 s; Linux CI got there first): give the codex
        // agent the rollout a real Codex writes, agreeing with its 75% label.
        std::env::remove_var("CODEX_HOME");
        let rollout = d.join("home/.codex/sessions/2026/01/01");
        std::fs::create_dir_all(&rollout).unwrap();
        std::fs::write(
            rollout.join("rollout-pixel-hq.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"model":"gpt-5-codex"}}"#, "\n",
                r#"{"type":"token_count","payload":{"info":{"last_token_usage":{"total_tokens":75},"model_context_window":100}}}"#, "\n",
            ),
        )
        .unwrap();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut cfg = mmuxd::Config::new(sock.clone());
        cfg.state_dir = d.join("state");
        cfg.shell_integration_dir = Some(d.join("si"));
        cfg.plugins_dir = Some(d.join("plugins"));
        let daemon = rt.block_on(async {
            let daemon = mmuxd::Daemon::new(cfg);
            let l = mmuxd::server::bind(&sock).unwrap();
            tokio::spawn(mmuxd::server::serve(daemon.clone(), l));
            daemon
        });

        let core = Core::new(
            d.join("cfg"),
            d.join("data"),
            CoreMode::Live {
                ctl_socket: None,
                ctl: false,
                connect: true,
            },
            Arc::new(Quiet),
        )
        .expect("core");
        core.viewport(1, W as f64, H as f64, 7.5, 18.0, 2.0);
        until("the local daemon connected", || {
            core.state_json(Some("hosts"))
                .unwrap_or_default()
                .contains("\"connected\"")
        });

        let home = d.join("herdr-home");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/px-home"),
            &home,
        );
        let opts = StartOptions {
            home: Some(home.display().to_string()),
            layout: Some("pixel-hq".into()),
            ..Default::default()
        };
        // offline: Pixel HQ's update check would reach GitHub and toast
        std::env::set_var(mmux_herdr::js::net::OFFLINE_ENV, "1");
        herdr::start(&core, opts, Arc::new(MonoMeasure)).expect("herdr starts");
        let run = herdr::running(&core).expect("running");
        run.handle.input(Input::Resize {
            w: W,
            h: H,
            scale: 2.0,
        });
        World {
            _rt: rt,
            _daemon: daemon,
            dir,
            core,
            run,
            hc,
            now: 0,
        }
    }

    /// An agent pane script: reports `state`/`app` over OSC 7501, labels its context fill with the real `hc`,
    /// then turns every line typed into it into a new OSC 7501 state.
    fn agent_script(&self, app: &str, ctx: u32, quota: Option<u32>, state: &str) -> String {
        let p = self
            .dir
            .path()
            .join(format!("agent-{app}-{ctx}.sh"));
        let quota = quota
            .map(|q| format!(" agent.quota={q}"))
            .unwrap_or_default();
        let script = format!(
            "#!/bin/sh\nexec 2>>{log}\nset -x\nstty -echo\nprintf '\\033]7501;state={state};app={app}\\007'\n\
             {hc} label agent.context={ctx}{quota} agent.model=Opus >/dev/null || echo 'hc label failed'\n\
             echo '{app} at work'\nwhile read s; do printf '\\033]7501;state=%s;app={app}\\007' \"$s\"; done\n",
            hc = self.hc.display(),
            log = self.dir.path().join("agents.log").display()
        );
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        p.display().to_string()
    }

    fn snap(&self) -> mmux_herdr::DataSnapshot {
        self.run.bridge.snapshot()
    }

    fn focused_session(&self) -> Option<String> {
        self.snap()
            .spaces
            .iter()
            .find(|s| s["active"] == true)
            .and_then(|s| s["name"].as_str().map(str::to_string))
    }

    fn pane_count(&self) -> usize {
        self.core.with_state(|a| a.panes.len())
    }

    fn cmd(&self, t: &str) {
        self.core.command(t);
    }

    /// Next frame (16 ms later), drawn synchronously on the engine thread, as the display-list JSON. Element
    /// rects (`rect`) then describe exactly this frame.
    fn frame(&mut self) -> Value {
        self.now += 16;
        let now = self.now;
        let f = self
            .run
            .handle
            .call(move |e| e.frame(now), None)
            .expect("engine running");
        serde_json::to_value(&f).unwrap()
    }

    /// Next frame through the app's path (`mmux_herdr_frame`: 50 ms budget, svg table, effects, diags); a
    /// missed one (debug builds can miss the budget) comes with the next call.
    fn frame_json(&mut self) -> Value {
        for _ in 0..400 {
            self.now += 16;
            if let Some(j) = self.run.frame_json(self.now) {
                return serde_json::from_str(&j).unwrap();
            }
        }
        panic!("no frame");
    }

    /// App-path frames until one satisfies `pred`.
    fn frame_json_until(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + T;
        loop {
            let f = self.frame_json();
            if pred(&f) {
                return f;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
        }
    }

    /// Frames until `pred` holds (data from the daemon arrives asynchronously).
    fn frame_until(&mut self, what: &str, mut pred: impl FnMut(&mut World, &Value) -> bool) -> Value {
        let end = Instant::now() + T;
        loop {
            let f = self.frame();
            if pred(self, &f) {
                return f;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn rect(&self, m: &str, id: &str) -> Option<Rect> {
        let (m, id) = (m.to_string(), id.to_string());
        self.run
            .handle
            .call(move |e| e.element_rect(&m, &id), None)
            .flatten()
    }

    fn overlays(&self) -> Vec<(String, String)> {
        self.run
            .handle
            .call(
                |e| {
                    e.overlays()
                        .list()
                        .iter()
                        .map(|o| (o.mod_name.clone(), format!("{:?}", o.kind).to_lowercase()))
                        .filter(|(_, k)| k != "toast") // notes (e.g. "codex shipped") come and go
                        .collect()
                },
                None,
            )
            .unwrap_or_default()
    }

    fn errors(&self) -> Vec<String> {
        self.run
            .handle
            .diags()
            .into_iter()
            .filter(|d| d.level == Level::Error)
            .map(|d| d.to_string())
            .collect()
    }

    fn mouse(&self, r: Rect, button: u8) {
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let m = Mods::default();
        self.run.handle.input(Input::MouseMove { x, y, mods: m });
        self.run.handle.input(Input::MouseDown {
            x,
            y,
            button,
            clicks: 1,
            mods: m,
        });
        self.run.handle.input(Input::MouseUp {
            x,
            y,
            button,
            mods: m,
        });
    }

    fn key(&self, key: &str, mods: Mods) {
        self.run.handle.input(Input::Key {
            key: key.into(),
            chars: None,
            mods,
            held: false,
        });
    }

    /// `hc <args…>` against the test daemon; stdout.
    fn hc(&self, args: &[&str]) -> String {
        let o = Command::new(&self.hc).args(args).output().unwrap();
        assert!(
            o.status.success(),
            "hc {args:?}: {}{}",
            String::from_utf8_lossy(&o.stderr),
            String::from_utf8_lossy(&o.stdout)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        herdr::stop(&self.core);
        self.core.shutdown();
    }
}

fn texts(f: &Value) -> Vec<String> {
    f["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["t"] == "text")
        .filter_map(|i| i["text"].as_str().map(str::to_string))
        .collect()
}

fn has_text(f: &Value, s: &str) -> bool {
    texts(f).iter().any(|t| t.contains(s))
}

fn rect_of(v: &Value) -> Rect {
    Rect {
        x: v["x"].as_f64().unwrap() as f32,
        y: v["y"].as_f64().unwrap() as f32,
        w: v["w"].as_f64().unwrap() as f32,
        h: v["h"].as_f64().unwrap() as f32,
    }
}

/// The bars of a desk's vitals block (`farm-vitals-<address>`), top to bottom: (fill / track width, fill color).
fn bars(f: &Value, vitals: Rect) -> Vec<(f32, Value)> {
    let inside = |r: &Rect| {
        r.x >= vitals.x - 0.5
            && r.y >= vitals.y - 0.5
            && r.x + r.w <= vitals.x + vitals.w + 0.5
            && r.y + r.h <= vitals.y + vitals.h + 0.5
            && r.h <= 3.5
    };
    let mut rows: Vec<(f32, Vec<(Rect, Value)>)> = Vec::new();
    for i in f["items"].as_array().unwrap() {
        if i["t"] != "rect" || !i["fill"]["solid"].is_array() {
            continue;
        }
        let r = rect_of(&i["rect"]);
        if !inside(&r) {
            continue;
        }
        match rows.iter_mut().find(|(y, _)| (*y - r.y).abs() < 0.5) {
            Some((_, v)) => v.push((r, i["fill"]["solid"].clone())),
            None => rows.push((r.y, vec![(r, i["fill"]["solid"].clone())])),
        }
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    rows.into_iter()
        .map(|(_, mut v)| {
            v.sort_by(|a, b| b.0.w.partial_cmp(&a.0.w).unwrap());
            let track = v[0].0.w;
            match v.get(1) {
                Some((fill, c)) => (fill.w / track, c.clone()),
                None => (0.0, Value::Null),
            }
        })
        .collect()
}

#[test]
fn pixel_hq_end_to_end() {
    let mut w = World::new();
    let p0 = w.pane_count();

    // ---- two spaces (sessions), three agents: alpha = claude 42% + codex 75%, beta = claude blocked 90%
    w.cmd("session new alpha");
    until("alpha's shell", || w.focused_session().as_deref() == Some("alpha"));
    let claude = w.agent_script("claude", 42, Some(65), "working");
    w.cmd(&format!("split right --cmd {claude}"));
    until("claude pane", || w.pane_count() >= p0 + 2);
    let codex = w.agent_script("codex", 75, None, "working");
    w.cmd(&format!("split down --cmd {codex}"));
    until("codex pane", || w.pane_count() >= p0 + 3);
    w.cmd("session new beta");
    until("beta's shell", || w.focused_session().as_deref() == Some("beta"));
    let blocked = w.agent_script("claude", 90, None, "blocked");
    w.cmd(&format!("split right --cmd {blocked}"));
    until("beta agent pane", || w.pane_count() >= p0 + 5);

    // the bridge sees the daemon's reports: three agents, their labels, their status
    let ok = |s: &mmux_herdr::DataSnapshot| {
        s.agents.len() == 3
            && s.terminals
                .iter()
                .filter(|t| t["labels"]["agent.context"].is_string())
                .count()
                == 3
    };
    let end = Instant::now() + T;
    while !ok(&w.snap()) {
        assert!(
            Instant::now() < end,
            "three agents with labels: {:#?}",
            w.snap().terminals
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = w.snap();
    let ctx_of = |addr: &str| -> String {
        s.terminals
            .iter()
            .find(|t| t["address"] == addr)
            .and_then(|t| t["labels"]["agent.context"].as_str().map(str::to_string))
            .unwrap_or_default()
    };
    let agent = |space: &str, ctx: &str| -> String {
        s.agents
            .iter()
            .find(|a| a["space_name"] == space && ctx_of(a["address"].as_str().unwrap()) == ctx)
            .and_then(|a| a["address"].as_str().map(str::to_string))
            .unwrap_or_else(|| panic!("agent {space}/{ctx}: {:#?}", s.agents))
    };
    let (a42, a75, b90) = (agent("alpha", "42"), agent("alpha", "75"), agent("beta", "90"));
    for (addr, st, prog) in [
        (&a42, "working", "claude"),
        (&a75, "working", "codex"),
        (&b90, "blocked", "claude"),
    ] {
        let a = s.agents.iter().find(|a| a["address"] == addr.as_str()).unwrap();
        assert_eq!(a["status"], st, "{addr}");
        assert_eq!(a["program"]["key"], prog, "{addr}: OSC 7501 app → programs.json");
    }

    // ---- beta is active: one desk (blocked), a red HP bar at 90%, the needs-you count
    let f = w.frame_until("beta's desk", |w, _| {
        w.rect("company-agents", &format!("pet-{b90}")).is_some()
    });
    assert!(w.rect("company-agents", &format!("pet-{a42}")).is_none(), "alpha's desks are on alpha's floor");
    let palette: serde_json::Map<String, Value> = w
        .run
        .handle
        .call(|e| serde_json::to_value(e.palette()).unwrap(), None)
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    let f = {
        let mut f = f;
        let mut v = None;
        for _ in 0..20 {
            v = w.rect("company-agents", &format!("farm-vitals-{b90}"));
            if v.is_some() {
                break;
            }
            f = w.frame();
        }
        let v = v.expect("beta desk has vitals bars");
        let b = bars(&f, v);
        assert_eq!(b.len(), 1, "HP only (no quota label): {b:?}");
        assert!((b[0].0 - 0.90).abs() < 0.03, "HP fill 90%: {b:?}");
        assert_eq!(b[0].1, palette["ansi1"], "HP ≥ 80% is red (ansi1)");
        f
    };
    assert!(has_text(&f, "NEEDS YOU") || has_text(&f, "need"), "blocked agent shows up as needing you: {:?}", texts(&f));

    // ---- company-spaces lists machines from `hc machine ls --json` (the wsl line), and both spaces
    let end = Instant::now() + T;
    let f = loop {
        let f = w.frame();
        if has_text(&f, "WSL L") && has_text(&f, "unreachable") { break f; }
        assert!(Instant::now() < end, "WSL line: {:?}", texts(&f));
        std::thread::sleep(Duration::from_millis(30));
    };
    assert!(has_text(&f, "alpha") && has_text(&f, "beta"), "{:?}", texts(&f));
    let ls: Value = serde_json::from_str(&w.hc(&["machine", "ls", "--json", "--no-probe"])).unwrap();
    assert!(ls["machines"].as_array().unwrap().iter().any(|m| m["name"] == "wsl"));

    // ---- click alpha's floor: mmux focuses alpha; two desks with HP (and SP) bars
    let alpha_id = w.snap().spaces.iter().find(|s| s["name"] == "alpha").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = w
        .rect("company-spaces", &format!("space-{alpha_id}"))
        .expect("alpha's floor row");
    w.mouse(row, 0);
    until("alpha focused", || w.focused_session().as_deref() == Some("alpha"));
    let f = w.frame_until("alpha's two desks with vitals", |w, _| {
        w.rect("company-agents", &format!("farm-vitals-{a42}")).is_some()
            && w.rect("company-agents", &format!("farm-vitals-{a75}")).is_some()
    });
    let f = {
        let _ = f;
        w.frame()
    };
    let b42 = bars(&f, w.rect("company-agents", &format!("farm-vitals-{a42}")).unwrap());
    assert_eq!(b42.len(), 2, "HP + SP: {b42:?}");
    assert!((b42[0].0 - 0.42).abs() < 0.03, "HP 42%: {b42:?}");
    assert_eq!(b42[0].1, palette["ansi2"], "HP < 60% is green");
    assert!((b42[1].0 - 0.65).abs() < 0.03, "SP 65% left: {b42:?}");
    let b75 = bars(&f, w.rect("company-agents", &format!("farm-vitals-{a75}")).unwrap());
    assert!((b75[0].0 - 0.75).abs() < 0.03, "HP 75%: {b75:?}");
    assert_eq!(b75[0].1, palette["ansi3"], "HP 60–80% is yellow");
    assert!(has_text(&f, "2 TYPING"), "status bar counts typing agents: {:?}", texts(&f));

    // ---- HP follows the label: hc label from outside (the way a statusline hook does it)
    w.hc(&["label", &a42, "agent.context=85"]);
    w.frame_until("HP bar at 85% and red", |w, f| {
        w.rect("company-agents", &format!("farm-vitals-{a42}"))
            .map(|v| bars(f, v))
            .is_some_and(|b| !b.is_empty() && (b[0].0 - 0.85).abs() < 0.03 && b[0].1 == palette["ansi1"])
    });

    // ---- status changes re-render: the codex agent reports `done` (OSC 7501 from inside its pane)
    w.hc(&["send", &a75, "done"]);
    let f = w.frame_until("1 typing after codex shipped", |_, f| has_text(f, "1 TYPING"));
    assert!(!has_text(&f, "2 TYPING"));
    assert_eq!(
        w.snap().agents.iter().find(|a| a["address"] == a75.as_str()).unwrap()["status"],
        "done"
    );

    // ---- overlays: the agents dialog (right-click a pet) and the MusicBox (ctrl-shift-m, a mod's bind_keys)
    let pet = w.rect("company-agents", &format!("pet-{a42}")).unwrap();
    w.mouse(pet, 1);
    w.frame();
    let ov = w.overlays();
    assert!(
        ov.iter().any(|(m, k)| m == "company-agents" && k == "dialog"),
        "agents dialog open: {ov:?}"
    );
    w.key("escape", Mods::default());
    w.frame();
    assert!(w.overlays().is_empty(), "Esc closed it: {:?}", w.overlays());
    let cs = Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    w.key("m", cs);
    w.frame();
    let ov = w.overlays();
    assert!(ov.iter().any(|(m, _)| m == "company-music"), "MusicBox open: {ov:?}");
    w.key("escape", Mods::default());
    w.frame();
    assert!(
        !w.overlays().iter().any(|(m, _)| m == "company-music"),
        "Esc closes the MusicBox: {:?}",
        w.overlays()
    );

    // ---- 2,000 frames: motion, pointer moves, label + status changes on the way; no JS errors
    let mut slots = 0;
    let mut times = Vec::with_capacity(2000);
    for i in 0..2000u32 {
        if i % 250 == 100 {
            let pct = 20 + (i / 25) % 70;
            w.hc(&["label", &b90, &format!("agent.context={pct}")]);
        }
        if i % 500 == 300 {
            w.hc(&["send", &a75, if i % 1000 == 300 { "working" } else { "idle" }]);
        }
        if i % 41 == 0 {
            w.run.handle.input(Input::MouseMove {
                x: 40.0 + (i % 220) as f32,
                y: 120.0 + (i % 700) as f32,
                mods: Mods::default(),
            });
        }
        let t = Instant::now();
        let f = w.frame_json();
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        slots += f["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["t"] == "slot" && i["slot"]["kind"] == "pane")
            .count();
    }
    assert!(slots >= 2000 * 3, "alpha's three panes in every frame ({slots})");
    let errs = w.errors();
    assert!(errs.is_empty(), "JS errors: {errs:#?}");

    // ---- frame time over the real data path (frame_json = engine frame + JSON), after warm-up
    times.drain(..100);
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    println!(
        "pixel hq e2e frames: n {} p50 {:.3} ms p95 {:.3} ms max {:.3} ms",
        times.len(),
        p(0.5),
        p(0.95),
        p(1.0)
    );
    if !cfg!(debug_assertions) {
        assert!(p(0.95) < 8.0, "p95 {:.3} ms", p(0.95));
    }

    // ---- h16 gap b: keys.json chords herdr takes while a terminal has the keyboard (frame `keys`)
    let chords = w.run.handle.call(herdr::terminal_chords, None).unwrap();
    assert!(chords.iter().any(|c| c == "ctrl-shift-m"), "the MusicBox chord: {chords:?}");
    assert!(
        chords.iter().all(|c| c.contains('-') || c.starts_with('f')),
        "plain keys stay with the terminal: {chords:?}"
    );
    w.run.resend_svgs();
    let keys = w.frame_json_until("frame keys", |f| f["keys"].is_array());
    assert!(keys["keys"].as_array().unwrap().iter().any(|k| k == "ctrl-shift-m"));

    // ---- h16 gap d: pane rename → a daemon label every client sees; session close removes the space
    w.run.bridge.run("pane rename", json!({"pane": a42, "name": "fanout lead"})).unwrap();
    until("herdr.name label", || w.hc(&["get", &a42]).contains("fanout lead"));
    until("snapshot pane name", || {
        w.snap().terminals.iter().any(|t| t["address"] == a42.as_str() && t["name"] == "fanout lead")
    });
    let beta_id = w.snap().spaces.iter().find(|s| s["name"] == "beta").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    w.run.bridge.run("session close", json!({"id": beta_id})).unwrap();
    until("beta closed", || !w.snap().spaces.iter().any(|s| s["name"] == "beta"));
    assert!(w.snap().spaces.iter().any(|s| s["name"] == "alpha"), "alpha stays");
}
