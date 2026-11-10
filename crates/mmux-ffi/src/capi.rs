#![allow(clippy::missing_safety_doc)] // the safety contract is include/mmux_core.h
//! The C ABI (include/mmux_core.h). Thin: converts C types and calls [`Core`].

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Arc;

use crate::core::{Core, Observer};
use crate::types::{Button, CoreMode, ElementFrame, KeyInput, MouseInput, MouseKind};

pub const MMUX_OK: i32 = 0;
pub const MMUX_ERR_INVALID_ARG: i32 = -1;
pub const MMUX_ERR_SHUTDOWN: i32 = -2;
pub const MMUX_ERR_NOT_FOUND: i32 = -3;
pub const MMUX_ERR_INTERNAL: i32 = -4;

#[repr(C)]
pub struct MmuxBytes {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MmuxObserver {
    pub ctx: *mut c_void,
    pub on_state: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub on_pane_frame: Option<extern "C" fn(*mut c_void, *const c_char, *const c_char)>,
    pub on_ctl_request: Option<extern "C" fn(*mut c_void, u64, *const c_char)>,
    pub on_toast: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub on_open_url: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub release: Option<extern "C" fn(*mut c_void)>,
}

// The ctx is owned by the app; it promises thread-safety of its callbacks (header contract).
unsafe impl Send for MmuxObserver {}
unsafe impl Sync for MmuxObserver {}

struct CObserver(MmuxObserver);

fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

impl Observer for CObserver {
    fn on_state(&self, diff_json: &str) {
        if let Some(f) = self.0.on_state {
            let a = cs(diff_json);
            f(self.0.ctx, a.as_ptr());
        }
    }
    fn on_pane_frame(&self, pane: &str, frame_json: &str) {
        if let Some(f) = self.0.on_pane_frame {
            let (a, b) = (cs(pane), cs(frame_json));
            f(self.0.ctx, a.as_ptr(), b.as_ptr());
        }
    }
    fn on_ctl_request(&self, id: u64, req_json: &str) {
        if let Some(f) = self.0.on_ctl_request {
            let a = cs(req_json);
            f(self.0.ctx, id, a.as_ptr());
        }
    }
    fn on_toast(&self, toast_json: &str) {
        if let Some(f) = self.0.on_toast {
            let a = cs(toast_json);
            f(self.0.ctx, a.as_ptr());
        }
    }
    fn on_open_url(&self, url: &str) {
        if let Some(f) = self.0.on_open_url {
            let a = cs(url);
            f(self.0.ctx, a.as_ptr());
        }
    }
    fn on_agent_alert(&self, alert_json: &str) {
        self.on_open_url(&event_url(EVENT_AGENT_ALERT, alert_json));
    }
    fn on_dock_badge(&self, text: Option<&str>) {
        self.on_open_url(&event_url(EVENT_DOCK_BADGE, &serde_json::json!({ "text": text }).to_string()));
    }
    fn on_app_consent(&self, json: &str) {
        self.on_open_url(&event_url(EVENT_APP_CONSENT, json));
    }
    fn on_app_panel_reply(&self, json: &str) {
        self.on_open_url(&event_url(EVENT_APP_PANEL_REPLY, json));
    }
    fn on_app_notify(&self, json: &str) {
        self.on_open_url(&event_url(EVENT_APP_NOTIFY, json));
    }
}

/// Callback kinds that ride `on_open_url` (no new slot in `MmuxObserver`, so the C ABI
/// and the Swift wrapper stay as they are): `mmux-event:<kind>?<percent-encoded JSON>`.
/// The app's `onOpenURL` routes this scheme by kind and never opens it.
pub const EVENT_SCHEME: &str = "mmux-event";
/// `Effect::AgentAlert` JSON (`{id, key, pane, title, body, state, sound}`).
pub const EVENT_AGENT_ALERT: &str = "agent_alert";
/// `{"text": "3" | null}`.
pub const EVENT_DOCK_BADGE: &str = "dock_badge";
/// `paste image` (`Effect::PasteImage`): `{"pane": "<host>/<pane>" | null}`; Swift collects the
/// pasteboard and calls [`mmux_paste`].
pub const EVENT_PASTE_IMAGE: &str = "paste_image";
/// Apps consent sheet (harness/apps/CONTRACTS.md §9.4): `{"plan": <ConsentPlan JSON>}`.
pub const EVENT_APP_CONSENT: &str = "app_consent";
/// Web panel bridge reply (§12.2): `{"panel": "<app>/<panel>", "id": n, "json": <value>}`.
pub const EVENT_APP_PANEL_REPLY: &str = "app_panel_reply";
/// App notification: `{"app", "title", "body"}`.
pub const EVENT_APP_NOTIFY: &str = "app_notify";
/// f62: `copy <text>` (`Effect::Copy`): `{"text": "…"}` onto the general pasteboard.
pub const EVENT_COPY: &str = "copy";
/// f62: `about` / `quit` (`Effect::AppUi`): `{"action": "about" | "quit"}`.
pub const EVENT_APP: &str = "app";

/// `mmux-event:<kind>?<json, every byte but [A-Za-z0-9-._~] percent-encoded>`.
pub fn event_url(kind: &str, json: &str) -> String {
    let mut u = format!("{EVENT_SCHEME}:{kind}?");
    for b in json.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            u.push(b as char);
        } else {
            u.push_str(&format!("%{b:02X}"));
        }
    }
    u
}

impl Drop for CObserver {
    fn drop(&mut self) {
        if let Some(f) = self.0.release {
            f(self.0.ctx);
        }
    }
}

/// Opaque handle.
pub struct MmuxCore {
    pub(crate) core: Core,
}

unsafe fn s<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        CStr::from_ptr(p).to_str().ok()
    }
}

fn out_string(v: String) -> *mut c_char {
    cs(&v).into_raw()
}

unsafe fn set_err(err_out: *mut *mut c_char, msg: &str) {
    if !err_out.is_null() {
        *err_out = out_string(msg.to_string());
    }
}

fn guard<T>(dflt: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(dflt)
}

unsafe fn core<'a>(p: *mut MmuxCore) -> Option<&'a Core> {
    p.as_ref().map(|c| &c.core)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_string_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_bytes_free(b: MmuxBytes) {
    if !b.ptr.is_null() {
        drop(Vec::from_raw_parts(b.ptr, b.len, b.cap));
    }
}

static VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), " (ffi 1)\0").as_bytes();

#[no_mangle]
pub extern "C" fn mmux_core_version() -> *const c_char {
    VERSION.as_ptr() as *const c_char
}

// ---------------------------------------------------------------- logging (docs/logging.md)

/// Install the app's logger: `<logs_dir>/app.jsonl` (NULL = the default `~/.local/state/mmux/logs`),
/// the panic hook, `$MMUX_LOG` (default `info`). stderr only when `$MMUX_LOG` is set. Call once,
/// before `mmux_core_new`; later calls return `MMUX_ERR_INVALID_ARG` and change nothing.
#[no_mangle]
pub unsafe extern "C" fn mmux_log_init(logs_dir: *const c_char) -> i32 {
    let dir = s(logs_dir).filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    guard(MMUX_ERR_INTERNAL, || {
        let mut o = mmux_log::Options::new(mmux_log::Component::App);
        o.dir = dir;
        if std::env::var_os("MMUX_LOG").is_none() {
            o.stderr = mmux_log::Stderr::Off;
        }
        if mmux_log::init(o) {
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "app core logging started");
            MMUX_OK
        } else {
            MMUX_ERR_INVALID_ARG
        }
    })
}

/// One record from Swift: `level` 0 trace … 4 error, `category` (e.g. "launch", "connect").
#[no_mangle]
pub unsafe extern "C" fn mmux_log(level: i32, category: *const c_char, msg: *const c_char) {
    let Some(lv) = mmux_log::parse_level(&level.clamp(0, 4).to_string()) else { return };
    let (cat, m) = (s(category).unwrap_or(""), s(msg).unwrap_or(""));
    guard((), || mmux_log::foreign(lv, cat, m));
}

/// Change the app's log filter (EnvFilter syntax). Returns the previous filter (free it), or NULL
/// with `*err_out` set. `filter` NULL or "" = read only (returns the current one).
#[no_mangle]
pub unsafe extern "C" fn mmux_log_set_filter(filter: *const c_char, err_out: *mut *mut c_char) -> *mut c_char {
    let f = s(filter).unwrap_or("").to_owned();
    if f.trim().is_empty() {
        return cs(&mmux_log::filter()).into_raw();
    }
    match guard(Err("panic".to_owned()), || mmux_log::set_filter(&f)) {
        Ok(prev) => cs(&prev).into_raw(),
        Err(e) => {
            set_err(err_out, &e);
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_new(
    config_dir: *const c_char,
    data_dir: *const c_char,
    mode_json: *const c_char,
    observer: MmuxObserver,
    error_out: *mut *mut c_char,
) -> *mut MmuxCore {
    let obs: Arc<dyn Observer> = Arc::new(CObserver(observer));
    let (Some(cfg), Some(data)) = (s(config_dir), s(data_dir)) else {
        set_err(error_out, "config_dir and data_dir are required");
        return ptr::null_mut();
    };
    let mode = match s(mode_json) {
        None | Some("") => CoreMode::live(),
        Some(j) => match serde_json::from_str::<CoreMode>(j) {
            Ok(m) => m,
            Err(e) => {
                set_err(error_out, &format!("bad mode_json: {e}"));
                return ptr::null_mut();
            }
        },
    };
    match catch_unwind(AssertUnwindSafe(|| {
        Core::new(cfg.into(), data.into(), mode, obs)
    })) {
        Ok(Ok(core)) => {
            *CURRENT.lock().unwrap() = Arc::downgrade(&core.inner); // paste: mmux_paste targets the latest core
            Box::into_raw(Box::new(MmuxCore { core }))
        }
        Ok(Err(e)) => {
            set_err(error_out, &e);
            ptr::null_mut()
        }
        Err(_) => {
            set_err(error_out, "panic in mmux_core_new");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_shutdown(p: *mut MmuxCore) {
    if let Some(c) = core(p) {
        guard((), || c.shutdown());
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_free(p: *mut MmuxCore) {
    if p.is_null() {
        return;
    }
    let b = Box::from_raw(p);
    guard((), || b.core.shutdown());
    drop(b); // drops the observer → release(ctx)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_dispatch(
    p: *mut MmuxCore,
    intent_json: *const c_char,
    error_out: *mut *mut c_char,
) -> i32 {
    let Some(c) = core(p) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Some(j) = s(intent_json) else {
        return MMUX_ERR_INVALID_ARG;
    };
    match guard(Err(MMUX_ERR_INTERNAL.to_string()), || c.dispatch_json(j)) {
        Ok(()) => MMUX_OK,
        Err(e) => {
            set_err(error_out, &e);
            if c.is_shutdown() {
                MMUX_ERR_SHUTDOWN
            } else {
                MMUX_ERR_INVALID_ARG
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_command(p: *mut MmuxCore, text: *const c_char) -> i32 {
    let Some(c) = core(p) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Some(t) = s(text) else {
        return MMUX_ERR_INVALID_ARG;
    };
    if c.is_shutdown() {
        return MMUX_ERR_SHUTDOWN;
    }
    guard((), || c.command(t));
    MMUX_OK
}

#[repr(C)]
pub struct MmuxKeyEvent {
    pub keycode: u16,
    pub chars: *const c_char,
    pub text: *const c_char,
    pub mods: u8,
    pub is_repeat: bool,
    pub is_release: bool,
    pub synthetic: bool,
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_key_event(p: *mut MmuxCore, ev: *const MmuxKeyEvent) -> i32 {
    let (Some(c), Some(ev)) = (core(p), ev.as_ref()) else {
        return MMUX_ERR_INVALID_ARG;
    };
    if c.is_shutdown() {
        return MMUX_ERR_SHUTDOWN;
    }
    let k = KeyInput {
        keycode: ev.keycode,
        chars: s(ev.chars).unwrap_or("").to_string(),
        text: s(ev.text).map(str::to_string),
        mods: ev.mods,
        is_repeat: ev.is_repeat,
        is_release: ev.is_release,
        synthetic: ev.synthetic,
    };
    guard(MMUX_ERR_INTERNAL, || c.key_event(&k) as i32)
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_paste(
    p: *mut MmuxCore,
    pane: *const c_char,
    text: *const c_char,
) -> i32 {
    let Some(c) = core(p) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Some(t) = s(text) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let pane = s(pane);
    guard(MMUX_ERR_INTERNAL, || match c.paste(pane, t) {
        Ok(()) => MMUX_OK,
        Err(_) => MMUX_ERR_NOT_FOUND,
    })
}

#[repr(C)]
pub struct MmuxMouseEvent {
    pub window: u64,
    pub x: f64,
    pub y: f64,
    pub kind: i32,
    pub button: i32,
    pub mods: u8,
    pub click_count: u8,
    pub dx: f64,
    pub dy: f64,
    pub precise: bool,
    pub synthetic: bool,
    pub element: *const c_char,
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_mouse_event(p: *mut MmuxCore, ev: *const MmuxMouseEvent) -> i32 {
    let (Some(c), Some(ev)) = (core(p), ev.as_ref()) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Some(kind) = MouseKind::from_raw(ev.kind) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let m = MouseInput {
        window: ev.window,
        x: ev.x,
        y: ev.y,
        kind,
        button: Button::from_raw(ev.button),
        mods: ev.mods,
        click_count: ev.click_count.max(1),
        dx: ev.dx,
        dy: ev.dy,
        precise: ev.precise,
        synthetic: ev.synthetic,
        element: s(ev.element).map(str::to_string),
    };
    guard(MMUX_ERR_INTERNAL, || {
        c.mouse_event(&m);
        MMUX_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_viewport(
    p: *mut MmuxCore,
    window: u64,
    w: f64,
    h: f64,
    cell_w: f64,
    cell_h: f64,
    scale: f64,
) {
    if let Some(c) = core(p) {
        guard((), || c.viewport(window, w, h, cell_w, cell_h, scale));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_frames(
    p: *mut MmuxCore,
    window: u64,
    frames_json: *const c_char,
) -> i32 {
    let Some(c) = core(p) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Some(j) = s(frames_json) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let Ok(v) = serde_json::from_str::<Vec<ElementFrame>>(j) else {
        return MMUX_ERR_INVALID_ARG;
    };
    guard(MMUX_ERR_INTERNAL, || {
        c.frames(window, v);
        MMUX_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_request_full_frame(p: *mut MmuxCore, pane: *const c_char) {
    if let Some(c) = core(p) {
        let pane = s(pane);
        guard((), || c.request_full_frame(pane));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_view_json(p: *mut MmuxCore) -> *mut c_char {
    match core(p) {
        Some(c) => out_string(guard(String::new(), || c.view_json())),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_state_json(
    p: *mut MmuxCore,
    path: *const c_char,
) -> *mut c_char {
    match core(p) {
        Some(c) => {
            let path = s(path);
            out_string(guard(String::new(), || {
                c.state_json(path)
                    .unwrap_or_else(|e| serde_json::json!({ "error": e }).to_string())
            }))
        }
        None => ptr::null_mut(),
    }
}

/// Text of a pane's mouse selection (core-owned, PaneFrame.selection); NULL when none.
#[no_mangle]
pub unsafe extern "C" fn mmux_core_selection_text(
    p: *mut MmuxCore,
    pane: *const c_char,
) -> *mut c_char {
    match (core(p), s(pane)) {
        (Some(c), Some(pane)) => match guard(None, || c.selection_text(pane)) {
            Some(t) => out_string(t),
            None => ptr::null_mut(),
        },
        _ => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_tree_json(p: *mut MmuxCore, window: u64) -> *mut c_char {
    match core(p) {
        Some(c) => out_string(guard(String::new(), || c.tree_json(window))),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_ctl_socket_path(p: *mut MmuxCore) -> *mut c_char {
    match core(p) {
        Some(c) => out_string(c.ctl_socket_path().unwrap_or_default()),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_scheme_fetch(
    p: *mut MmuxCore,
    url: *const c_char,
    body_out: *mut MmuxBytes,
    mime_out: *mut *mut c_char,
) -> i32 {
    let (Some(c), Some(u)) = (core(p), s(url)) else {
        return MMUX_ERR_INVALID_ARG;
    };
    let r = guard(None, || Some(c.scheme_fetch(u)));
    let Some(r) = r else { return MMUX_ERR_INTERNAL };
    if !body_out.is_null() {
        let mut v = std::mem::ManuallyDrop::new(r.body);
        *body_out = MmuxBytes {
            ptr: v.as_mut_ptr(),
            len: v.len(),
            cap: v.capacity(),
        };
    }
    if !mime_out.is_null() {
        *mime_out = out_string(r.mime);
    }
    r.status
}

#[no_mangle]
pub unsafe extern "C" fn mmux_core_ctl_reply(
    p: *mut MmuxCore,
    id: u64,
    result_json: *const c_char,
) -> i32 {
    let (Some(c), Some(j)) = (core(p), s(result_json)) else {
        return MMUX_ERR_INVALID_ARG;
    };
    guard(MMUX_ERR_INTERNAL, || {
        if c.ctl_reply(id, j) {
            MMUX_OK
        } else {
            MMUX_ERR_NOT_FOUND
        }
    })
}

// ---------------------------------------------------------------- paste (CONTRACTS §11, §12)
//
// Not in include/mmux_core.h / the MmuxCore Swift wrapper yet: the app binds these two with
// `@_silgen_name` (CoreBridge.swift). Both act on the latest core `mmux_core_new` returned.

static CURRENT: std::sync::Mutex<std::sync::Weak<crate::core::Inner>> = std::sync::Mutex::new(std::sync::Weak::new());

/// Paste files into a pane, on its machine: `json` = `{"pane": "<ref>"|null, "files":
/// [{"path", "name", "mime"}], "input": true}` ([`crate::paste::PasteReq`]). Returns at once;
/// progress and errors are toasts. `MMUX_ERR_INVALID_ARG` on bad JSON, `MMUX_ERR_SHUTDOWN` with no core.
#[no_mangle]
pub unsafe extern "C" fn mmux_paste(json: *const c_char) -> i32 {
    let Some(req) = s(json).and_then(|j| serde_json::from_str::<crate::paste::PasteReq>(j).ok()) else {
        return MMUX_ERR_INVALID_ARG;
    };
    guard(MMUX_ERR_INTERNAL, || {
        let Some(i) = CURRENT.lock().unwrap().upgrade() else { return MMUX_ERR_SHUTDOWN };
        let i2 = i.clone();
        i.rt.spawn(async move {
            if let Err(e) = crate::paste::paste_files(&i2, req).await {
                let id = i2.next_req.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                i2.apply(mmux_model::store::Intent::PasteProgress { id, text: String::new(), pct: None, done: true, error: Some(e) });
            }
        });
        MMUX_OK
    })
}

/// Pasteboard provider (Swift): `query` = `"types"` → MIME types joined by `\n`, `"image/png"` →
/// PNG bytes. Returns a `malloc`ed buffer (core `free`s it) and its length in `*out_len`, or
/// NULL for nothing. Called off the main thread.
pub type MmuxPasteboardFn = extern "C" fn(query: *const c_char, out_len: *mut usize) -> *mut u8;

struct CPasteboard(MmuxPasteboardFn);

impl CPasteboard {
    fn ask(&self, query: &str) -> Option<Vec<u8>> {
        let q = cs(query);
        let mut len = 0usize;
        let p = (self.0)(q.as_ptr(), &mut len);
        if p.is_null() {
            return None;
        }
        // SAFETY: the provider returns a malloc'ed buffer of `len` bytes that we own
        let v = unsafe { std::slice::from_raw_parts(p, len).to_vec() };
        unsafe { libc::free(p as *mut c_void) };
        Some(v)
    }
}

impl crate::clip::PasteboardSource for CPasteboard {
    fn image_png(&self) -> Option<Vec<u8>> { self.ask("image/png").filter(|v| !v.is_empty()) }
    fn types(&self) -> Vec<String> {
        self.ask("types").map(|v| String::from_utf8_lossy(&v).lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
    }
}

/// Register (or clear with NULL) the pasteboard provider for the clipboard bridge.
#[no_mangle]
pub extern "C" fn mmux_set_pasteboard_provider(cb: Option<MmuxPasteboardFn>) {
    crate::clip::set_provider(cb.map(|f| Arc::new(CPasteboard(f)) as Arc<dyn crate::clip::PasteboardSource>));
}
