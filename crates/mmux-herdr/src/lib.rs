//! herdr-app compatibility for mmux: themes, layouts and JS mods rendered to a display list.
//!
//! `Engine` owns the Boa context (`!Send`) and lives on one "herdr" thread; `EngineHandle` is the `Send` front
//! the app talks to. Core types are in [`types`] (CONTRACTS "Core types") and re-exported here.

pub mod api;
pub mod derive;
pub mod events;
pub mod formats;
pub mod home;
pub mod js;
pub mod kit;
pub mod layout;
pub mod overlay;
pub mod render;
pub mod types;

use std::rc::Rc;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

pub use home::Home;
pub use render::svg::{PathCmd, SvgPath, SvgPaths};
pub use types::*;

/// How long `EngineHandle::frame` waits for the herdr thread before giving up on this frame.
pub const FRAME_TIMEOUT: Duration = Duration::from_millis(50);

/// The herdr engine. `!Send` (owns the Boa context); lives on one thread. Bodies are minimal defaults until
/// h13 wires layout + kit + render + events + api + overlay.
pub struct Engine {
    home: Home,
    data: Arc<dyn HerdrData>,
    measure: Arc<dyn TextMeasure>,
    js: boa_engine::Context,
    loader: Rc<js::loader::MemLoader>,
    layout: Option<String>,
    theme: Option<String>,
    window: (f32, f32, f32),
    dirty: bool,
    diags: Vec<Diag>,
}

impl Engine {
    pub fn new(home: Home, data: Arc<dyn HerdrData>, measure: Arc<dyn TextMeasure>) -> Self {
        let loader = Rc::new(js::loader::MemLoader::new());
        let js = js::runtime::new_context(loader.clone())
            .expect("boa context builds with default options");
        Engine {
            home,
            data,
            measure,
            js,
            loader,
            layout: None,
            theme: None,
            window: (0.0, 0.0, 1.0),
            dirty: true,
            diags: Vec::new(),
        }
    }

    pub fn home(&self) -> &Home {
        &self.home
    }
    pub fn data(&self) -> &Arc<dyn HerdrData> {
        &self.data
    }
    pub fn measure(&self) -> &Arc<dyn TextMeasure> {
        &self.measure
    }
    /// The shared JS context (one realm for all mods).
    pub fn js(&mut self) -> &mut boa_engine::Context {
        &mut self.js
    }
    pub fn loader(&self) -> &Rc<js::loader::MemLoader> {
        &self.loader
    }
    pub fn layout_name(&self) -> Option<&str> {
        self.layout.as_deref()
    }
    pub fn theme_name(&self) -> Option<&str> {
        self.theme.as_deref()
    }

    /// `None` = herdr off (mmux's own UI). Stub: records the name.
    pub fn set_layout(&mut self, name: Option<&str>) -> Result<(), Vec<Diag>> {
        self.layout = name.map(str::to_string);
        self.dirty = true;
        Ok(())
    }

    /// Stub: records the name.
    pub fn set_theme(&mut self, name: &str) -> Result<(), Vec<Diag>> {
        self.theme = Some(name.to_string());
        self.dirty = true;
        Ok(())
    }

    /// Stub: tracks window size; no dispatch yet.
    pub fn input(&mut self, ev: Input) -> Vec<Effect> {
        if let Input::Resize { w, h, scale } = ev {
            self.window = (w, h, scale);
            self.dirty = true;
        }
        Vec::new()
    }

    /// Coalesced: re-render at the next `frame()`.
    pub fn data_changed(&mut self) {
        self.dirty = true;
    }

    /// Stub: empty frame.
    pub fn frame(&mut self, _now_ms: u64) -> Frame {
        self.dirty = false;
        Frame::default()
    }

    /// JS errors and bad files, shown as toasts by the app.
    pub fn diags(&self) -> Vec<Diag> {
        self.diags.clone()
    }
}

type Job = Box<dyn FnOnce(&mut Engine) + Send>;

/// `Send` front for an `Engine` on its own "herdr" thread. Calls are closures run in order on that thread.
/// Dropping the handle stops and joins the thread.
pub struct EngineHandle {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn spawn(
        home: Home,
        data: Arc<dyn HerdrData>,
        measure: Arc<dyn TextMeasure>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("herdr".into())
            .spawn(move || {
                let mut engine = Engine::new(home, data, measure);
                while let Ok(job) = rx.recv() {
                    job(&mut engine);
                }
            })?;
        Ok(EngineHandle {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    /// Runs `f` on the engine thread. `timeout: None` waits forever. `None` result = thread gone or timed out
    /// (a late reply is dropped).
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Engine) -> R + Send + 'static,
        timeout: Option<Duration>,
    ) -> Option<R> {
        let (rtx, rrx) = mpsc::sync_channel(1);
        self.tx
            .as_ref()?
            .send(Box::new(move |e| {
                let _ = rtx.send(f(e));
            }))
            .ok()?;
        match timeout {
            Some(t) => rrx.recv_timeout(t).ok(),
            None => rrx.recv().ok(),
        }
    }

    /// Fire and forget.
    pub fn post(&self, f: impl FnOnce(&mut Engine) + Send + 'static) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Box::new(f));
        }
    }

    pub fn set_layout(&self, name: Option<String>) -> Result<(), Vec<Diag>> {
        self.call(move |e| e.set_layout(name.as_deref()), None)
            .unwrap_or_else(|| Err(vec![stopped()]))
    }

    pub fn set_theme(&self, name: String) -> Result<(), Vec<Diag>> {
        self.call(move |e| e.set_theme(&name), None)
            .unwrap_or_else(|| Err(vec![stopped()]))
    }

    pub fn input(&self, ev: Input) -> Vec<Effect> {
        self.call(move |e| e.input(ev), None).unwrap_or_default()
    }

    pub fn data_changed(&self) {
        self.post(Engine::data_changed);
    }

    /// Sync with a [`FRAME_TIMEOUT`] wait; `None` = the engine missed this frame.
    pub fn frame(&self, now_ms: u64) -> Option<Frame> {
        self.call(move |e| e.frame(now_ms), Some(FRAME_TIMEOUT))
    }

    pub fn diags(&self) -> Vec<Diag> {
        self.call(|e| e.diags(), None)
            .unwrap_or_else(|| vec![stopped()])
    }
}

fn stopped() -> Diag {
    Diag::error("herdr", "engine thread stopped")
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
