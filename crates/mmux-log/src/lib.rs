//! mmux logging (docs/logging.md): the one subscriber every mmux process installs,
//! and the reader behind `mmux logs`.
//!
//! ```text
//!  tracing events ─► reload::Layer<EnvFilter>  ($MMUX_LOG, else the component default;
//!                     │                          set_filter() changes it at runtime)
//!                     ├─► stderr: human, ANSI only on a tty          (mmuxd, relay; cli/app: when asked)
//!                     └─► <logs_dir>/<component>.jsonl: JSON lines   (rotated: 10 MB × 5 by default)
//!  panic hook ───────► an `error` record with the backtrace, written synchronously, then the old hook
//!  foreign() ────────► records from Swift (target `swift`, field `category`)
//! ```
//!
//! `<logs_dir>` = `$MMUX_LOG_DIR`, else `$XDG_STATE_HOME/mmux/logs`, else
//! `~/.local/state/mmux/logs` (beside the daemon's `mmuxd.log`).

pub mod bundle;
mod layer;
pub mod read;
pub mod redact;
pub mod rotate;
pub mod time;

use std::{
    io::IsTerminal,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, RwLock},
};

use tracing_subscriber::{layer::SubscriberExt, reload, EnvFilter, Registry};

pub use layer::RECORD_KEYS;

/// The processes that log (one file each).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {
    /// The per-machine daemon (`mmuxd serve`).
    Mmuxd,
    /// The Mac app (its Rust core and Swift).
    App,
    /// The `mmux` CLI (every short-lived command).
    Cli,
    /// `mmux relay run` / `mmux hub run`.
    Relay,
}

impl Component {
    pub const ALL: [Component; 4] = [Component::Mmuxd, Component::App, Component::Cli, Component::Relay];

    pub fn name(self) -> &'static str {
        match self {
            Component::Mmuxd => "mmuxd",
            Component::App => "app",
            Component::Cli => "cli",
            Component::Relay => "relay",
        }
    }

    pub fn parse(s: &str) -> Option<Component> { Component::ALL.into_iter().find(|c| c.name() == s) }

    /// `<dir>/<name>.jsonl`.
    pub fn file(self, dir: &std::path::Path) -> PathBuf { dir.join(format!("{}.jsonl", self.name())) }
}

/// Where stderr output goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stderr {
    Off,
    /// Human-readable lines (ANSI colours only when stderr is a terminal).
    Human,
}

/// [`init`]'s settings.
#[derive(Clone, Debug)]
pub struct Options {
    pub component: Component,
    /// The filter when `$MMUX_LOG` is unset (EnvFilter syntax).
    pub default_filter: String,
    pub stderr: Stderr,
    /// Write `<dir>/<component>.jsonl`.
    pub file: bool,
    /// Default [`logs_dir`].
    pub dir: Option<PathBuf>,
    pub max_bytes: u64,
    pub keep: usize,
    /// Install the panic hook ([`install_panic_hook`]).
    pub panic_hook: bool,
    /// Shown in every record (`version`).
    pub version: String,
}

impl Options {
    /// Defaults for `component`: filter `info`, stderr human, file on, 10 MB × 5, panic hook on.
    pub fn new(component: Component) -> Options {
        let env_u64 = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0);
        Options {
            component,
            default_filter: "info".into(),
            stderr: Stderr::Human,
            file: std::env::var("MMUX_LOG_FILE").map_or(true, |v| v != "0" && v != "off"),
            dir: None,
            max_bytes: env_u64("MMUX_LOG_MAX_BYTES").unwrap_or(rotate::DEFAULT_MAX_BYTES),
            keep: env_u64("MMUX_LOG_FILES").map_or(rotate::DEFAULT_KEEP, |v| v as usize),
            panic_hook: true,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// `~/.local/state/mmux` (or `$XDG_STATE_HOME/mmux`), as mmuxd's `paths::state_dir`.
pub fn state_dir() -> PathBuf {
    let abs = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = || abs("HOME").unwrap_or_else(|| PathBuf::from("/"));
    abs("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state")).join("mmux")
}

/// `$MMUX_LOG_DIR`, else `<state_dir>/logs`.
pub fn logs_dir() -> PathBuf {
    std::env::var_os("MMUX_LOG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| state_dir().join("logs"))
}

// ------------------------------------------------------------------ process-wide state

type Handle = reload::Handle<EnvFilter, Registry>;

struct Installed {
    handle: Handle,
    sink: Option<Arc<layer::Sink>>,
}

fn installed() -> &'static Mutex<Option<Installed>> {
    static I: OnceLock<Mutex<Option<Installed>>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(None))
}

/// The filter now in force (also kept when no subscriber is installed, e.g. in-process tests).
fn filter_text() -> &'static RwLock<String> {
    static F: OnceLock<RwLock<String>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(String::new()))
}

fn node_name() -> &'static RwLock<String> {
    static N: OnceLock<RwLock<String>> = OnceLock::new();
    N.get_or_init(|| RwLock::new(hostname()))
}

/// This machine's host name (short, as `hostname -s`).
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return String::new();
    }
    let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let h = String::from_utf8_lossy(&buf[..n]).into_owned();
    h.split('.').next().unwrap_or_default().to_owned()
}

/// The `node` of every record (default: the host name; mmuxd sets its fleet node name).
pub fn node() -> String { node_name().read().map(|n| n.clone()).unwrap_or_default() }

/// Set the `node` of later records.
pub fn set_node(name: &str) {
    if name.is_empty() {
        return;
    }
    if let Ok(mut n) = node_name().write() {
        *n = name.to_owned();
    }
}

/// stderr through [`redact::text`]: the fmt layer writes one formatted event per `write`.
struct RedactedStderr;

impl std::io::Write for RedactedStderr {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = redact::text(&String::from_utf8_lossy(buf));
        std::io::stderr().lock().write_all(text.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { std::io::stderr().flush() }
}

/// Install the process subscriber. `false` when one was already installed
/// (a second `init`, or a test's own subscriber): nothing changes then.
pub fn init(o: Options) -> bool {
    let spec = std::env::var("MMUX_LOG").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| o.default_filter.clone());
    let filter = EnvFilter::try_new(&spec).unwrap_or_else(|e| {
        eprintln!("mmux: MMUX_LOG={spec:?}: {e}; using {:?}", o.default_filter);
        EnvFilter::new(&o.default_filter)
    });
    let (filter_layer, handle) = reload::Layer::new(filter);
    let stderr_layer = (o.stderr == Stderr::Human).then(|| tracing_subscriber::fmt::layer().with_writer(|| RedactedStderr).with_ansi(std::io::stderr().is_terminal()));
    let sink = o.file.then(|| {
        let dir = o.dir.clone().unwrap_or_else(logs_dir);
        Arc::new(layer::Sink { rot: Mutex::new(rotate::Rotator::new(o.component.file(&dir), o.max_bytes, o.keep)), component: o.component.name(), version: o.version.clone(), pid: std::process::id() })
    });
    let file_layer = sink.clone().map(|sink| layer::JsonLayer { sink });
    let sub = Registry::default().with(filter_layer).with(stderr_layer).with(file_layer);
    if tracing::subscriber::set_global_default(sub).is_err() {
        return false;
    }
    *filter_text().write().unwrap_or_else(|e| e.into_inner()) = spec;
    let has_sink = sink.clone();
    *installed().lock().unwrap_or_else(|e| e.into_inner()) = Some(Installed { handle, sink });
    if o.panic_hook && has_sink.is_some() {
        install_panic_hook();
    }
    true
}

/// The filter now in force (EnvFilter syntax); `""` before [`init`] or [`set_filter`].
pub fn filter() -> String { filter_text().read().map(|f| f.clone()).unwrap_or_default() }

/// Change the level filter at runtime (EnvFilter syntax: `debug`,
/// `info,mmuxd::apps=trace`). Returns the previous filter. Without an
/// installed subscriber only the recorded value changes.
pub fn set_filter(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("empty filter (want e.g. `debug` or `info,mmuxd::apps=trace`)".into());
    }
    let f = EnvFilter::try_new(spec).map_err(|e| format!("filter {spec:?}: {e}"))?;
    if let Some(i) = installed().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        i.handle.reload(f).map_err(|e| format!("reload: {e}"))?;
    }
    let mut cur = filter_text().write().unwrap_or_else(|e| e.into_inner());
    let prev = std::mem::replace(&mut *cur, spec.to_owned());
    drop(cur);
    tracing::info!(target: "mmux_log", filter = %spec, previous = %prev, "log filter changed");
    Ok(prev)
}

/// The file being written, if any.
pub fn file_path() -> Option<PathBuf> { installed().lock().ok()?.as_ref()?.sink.as_ref().and_then(|s| s.rot.lock().ok().map(|r| r.path().to_owned())) }

/// Levels of [`foreign`].
pub fn parse_level(s: &str) -> Option<tracing::Level> {
    Some(match s.trim().to_ascii_lowercase().as_str() {
        "trace" | "0" => tracing::Level::TRACE,
        "debug" | "1" => tracing::Level::DEBUG,
        "info" | "2" | "notice" => tracing::Level::INFO,
        "warn" | "warning" | "3" => tracing::Level::WARN,
        "error" | "fault" | "4" => tracing::Level::ERROR,
        _ => return None,
    })
}

/// A record from outside Rust (Swift): target `swift`, field `category`.
pub fn foreign(level: tracing::Level, category: &str, msg: &str) {
    use tracing::Level as L;
    match level {
        L::TRACE => tracing::trace!(target: "swift", category, "{msg}"),
        L::DEBUG => tracing::debug!(target: "swift", category, "{msg}"),
        L::INFO => tracing::info!(target: "swift", category, "{msg}"),
        L::WARN => tracing::warn!(target: "swift", category, "{msg}"),
        L::ERROR => tracing::error!(target: "swift", category, "{msg}"),
    }
}

/// Log panics (message, location, thread, backtrace) to the file synchronously
/// — whatever the filter — then run the previous hook (stderr as before).
pub fn install_panic_hook() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "(non-string panic payload)".into());
            let loc = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
            let sink = installed().try_lock().ok().and_then(|g| g.as_ref().and_then(|i| i.sink.clone()));
            if let Some(sink) = sink {
                let mut rec = sink.record("error", "panic", &format!("panic: {msg}"));
                rec.insert("location".into(), loc.into());
                rec.insert("thread".into(), std::thread::current().name().unwrap_or("<unnamed>").into());
                rec.insert("backtrace".into(), std::backtrace::Backtrace::force_capture().to_string().into());
                sink.write(&rec);
            }
            prev(info);
        }));
    });
}
