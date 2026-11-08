//! Clipboard bridge, app side (CONTRACTS §12): answer a daemon's
//! `clip.request` with the Mac pasteboard's image, only right after the user
//! pressed Ctrl+V in that pane.
//!
//! ```text
//! pane input (core.rs pane_task) ─▶ note_input: Ctrl+V (0x16 / kitty / modifyOtherKeys)?
//!                                     record now + a newly staged agent_ctrl_v file (paste::staged)
//! daemon ─clip.request{id, pane, mime, list}─▶ hosts.rs ─▶ on_clip_request
//!   gate (Gate::check):  [paste] clipboard_bridge (or `paste clipboard-bridge on`)
//!                        && Ctrl+V into that pane ≤ 3 s ago            (list / TARGETS: this far)
//!                        && image: mime png (or none) && ≤ 1 image per pane per 2 s
//!   list:  clip.reply{ok, types}          (staged → its mime, else the pasteboard's types)
//!   image: staged file (already on the pane's machine)   ─▶ clip.reply{ok, types, path}
//!          else PasteboardSource::image_png() ─▶ file.put (purpose Clip) ─▶ clip.reply{ok, types, path}
//!          first image served this session ─▶ info toast "Sent clipboard image to atlas (Ctrl+V)"
//!   no:    clip.reply{ok: false, error}
//! ```
//!
//! The pasteboard is behind [`PasteboardSource`]: Swift registers one through
//! `mmux_set_pasteboard_provider` (capi.rs); tests set a fake with [`set_provider`].
//! Never logs clipboard bytes (trace: lengths only).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mmux_model::layout::PaneRef;
use mmux_proto::files::{
    m, ClipReplyParams, ClipRequest, FilePutAbortParams, FilePutBeginParams, FilePutChunkParams, FilePutCommitParams,
    Purpose, CHUNK, MAX_FILE,
};
use sha2::{Digest, Sha256};

use crate::core::{HostHandle, Inner};

/// A Ctrl+V into the pane opens the bridge for this long (default of `[paste] ctrl_v_window_ms`).
pub const CTRL_V_WINDOW_MS: u64 = mmux_model::paste::CTRL_V_WINDOW_MS; // f48
/// At most one image per pane per this long (default of `[paste] image_every_ms`).
pub const IMAGE_EVERY_MS: u64 = mmux_model::paste::IMAGE_EVERY_MS; // f48
/// The image type the bridge serves.
pub const PNG: &str = "image/png";

/// The Mac pasteboard, as the bridge needs it.
pub trait PasteboardSource: Send + Sync {
    /// The pasteboard's image as PNG (TIFF etc. converted), `None` = no image.
    fn image_png(&self) -> Option<Vec<u8>>;
    /// The pasteboard's types as MIME types (`image/png`, `text/plain`).
    fn types(&self) -> Vec<String>;
}

static PROVIDER: Mutex<Option<Arc<dyn PasteboardSource>>> = Mutex::new(None);

/// Install (Some) or remove (None) the pasteboard (Swift's provider, a test fake).
pub fn set_provider(p: Option<Arc<dyn PasteboardSource>>) { *PROVIDER.lock().unwrap() = p; }

/// The installed pasteboard.
pub fn provider() -> Option<Arc<dyn PasteboardSource>> { PROVIDER.lock().unwrap().clone() }

// ------------------------------------------------------------ the gate

/// Is this pane input one Ctrl+V keypress? Legacy `0x16`, kitty `CSI 118;5u`
/// (`;5:1u` with event types), xterm modifyOtherKeys `CSI 27;5;118~`. Exact
/// matches only, so a paste that happens to contain 0x16 never opens the gate.
pub fn is_ctrl_v(b: &[u8]) -> bool { matches!(b, b"\x16" | b"\x1b[118;5u" | b"\x1b[118;5:1u" | b"\x1b[27;5;118~") }

/// One pane's bridge state.
#[derive(Debug, Default, Clone)]
struct PaneGate {
    /// App clock (ms) of the last Ctrl+V into the pane.
    ctrl_v_at: Option<u64>,
    /// App clock (ms) of the last image granted to the pane.
    image_at: Option<u64>,
    /// A file staged by an `agent_ctrl_v` paste for the open window (served before the pasteboard).
    staged: Option<String>,
    /// `paste::staged(pane)` at the last Ctrl+V (a staged file counts once, for the Ctrl+V that follows it).
    staged_seen: Option<String>,
}

/// What a request gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    /// `TARGETS` / `--list-types`: the types (staged file's mime, else the pasteboard's).
    List { staged: Option<String> },
    /// The image: the staged file's path on the pane's machine, else the pasteboard's PNG.
    Image { staged: Option<String> },
    /// `clip.reply{ok: false, error}`.
    Refuse(String),
}

/// Per-pane Ctrl+V and image timestamps (one per core).
#[derive(Debug, Default)]
pub struct Gate {
    panes: Mutex<HashMap<PaneRef, PaneGate>>,
    /// The info toast went out (first serve this session).
    toasted: AtomicBool,
}

impl Gate {
    /// A Ctrl+V reached `pane` at `now`; `staged` = `paste::staged(pane)` right now.
    pub fn ctrl_v(&self, pane: PaneRef, staged: Option<String>, now: u64) {
        let mut ps = self.panes.lock().unwrap();
        // forget panes that have been quiet for a while (both windows long closed)
        ps.retain(|_, g| g.ctrl_v_at.max(g.image_at).is_some_and(|t| now.saturating_sub(t) < 10 * CTRL_V_WINDOW_MS));
        let g = ps.entry(pane).or_default();
        g.ctrl_v_at = Some(now);
        g.staged = if staged.is_some() && staged != g.staged_seen { staged.clone() } else { None };
        g.staged_seen = staged;
    }

    /// Decide a request from `pane` at `now`. `bridge` = `[paste] clipboard_bridge` resolved;
    /// `list` = types only; `mime` = the wanted type (`None` = png). An image grant counts
    /// against the pane's rate limit right away (two concurrent requests can't both pass).
    pub fn check(&self, pane: PaneRef, list: bool, mime: Option<&str>, bridge: bool, now: u64) -> Grant {
        self.check_timed(pane, list, mime, bridge, now, CTRL_V_WINDOW_MS, IMAGE_EVERY_MS) // f48
    }

    /// [`Gate::check`] with the window and rate limit from `[paste]` (ms). // f48
    #[allow(clippy::too_many_arguments)] // f48
    pub fn check_timed(&self, pane: PaneRef, list: bool, mime: Option<&str>, bridge: bool, now: u64, window_ms: u64, image_every_ms: u64) -> Grant {
        if !bridge {
            return Grant::Refuse("clipboard bridge is off ([paste] clipboard_bridge)".into());
        }
        let mut ps = self.panes.lock().unwrap();
        let g = ps.entry(pane).or_default();
        // the window: no Ctrl+V into this pane, or one older than 3 s (the window) → refused
        if g.ctrl_v_at.is_none_or(|t| now.saturating_sub(t) > window_ms) { // f48
            return Grant::Refuse("no Ctrl+V in this pane".into());
        }
        if list {
            return Grant::List { staged: g.staged.clone() };
        }
        if mime.is_some_and(|m| m != PNG) {
            return Grant::Refuse(format!("only {PNG}"));
        }
        if g.image_at.is_some_and(|t| now.saturating_sub(t) < image_every_ms) { // f48
            return Grant::Refuse(rate_limited(image_every_ms)); // f48
        }
        g.image_at = Some(now);
        let staged = g.staged.take().filter(|p| crate::paste::mime_for_name(p) == PNG);
        Grant::Image { staged }
    }

    /// True the first time only (the "Sent clipboard image" toast).
    fn first_serve(&self) -> bool { !self.toasted.swap(true, Ordering::SeqCst) }
}

/// The rate-limit refusal: `rate limited (1 image per 2 s)` (whole seconds), else in ms. // f48
pub fn rate_limited(every_ms: u64) -> String {
    match every_ms % 1000 {
        0 => format!("rate limited (1 image per {} s)", every_ms / 1000),
        _ => format!("rate limited (1 image per {every_ms} ms)"),
    }
}

/// Pane input on its way to the daemon (core.rs pane_task): a Ctrl+V opens the bridge window.
pub fn note_input(i: &Inner, pane: PaneRef, bytes: &[u8]) {
    if is_ctrl_v(bytes) {
        tracing::debug!(pane = %crate::core::pane_key(&pane), "clip: Ctrl+V");
        i.clip.ctrl_v(pane, crate::paste::staged(&pane), i.now_ms());
    }
}

// ------------------------------------------------------------ the reply

/// A `clip.request` from host `h`: reply on the same connection.
pub fn on_clip_request(i: &Arc<Inner>, h: &HostHandle, req: ClipRequest) {
    let Some(h) = i.hosts.lock().unwrap().get(&h.id).cloned() else { return };
    let pane = PaneRef::new(h.id, req.pane);
    let (bridge, window, every) = {
        let st = i.st.lock().unwrap();
        let c = &st.app.active.config.paste;
        (st.app.paste.bridge_on(c), c.ctrl_v_window_ms, c.image_every_ms) // f48
    };
    let grant = i.clip.check_timed(pane, req.list, req.mime.as_deref(), bridge, i.now_ms(), window, every); // f48
    tracing::debug!(id = req.id, pane = %crate::core::pane_key(&pane), list = req.list, ?grant, "clip.request");
    let i = i.clone();
    i.rt.clone().spawn(async move {
        let id = req.id;
        let reply = match serve(&i, &h, grant).await {
            Ok((types, path)) => {
                if path.is_some() && i.clip.first_serve() {
                    i.toast_pub(format!("Sent clipboard image to {} (Ctrl+V)", h.name), "info");
                }
                ClipReplyParams { id, ok: true, types, path, error: None }
            }
            Err(e) => ClipReplyParams { id, ok: false, types: vec![], path: None, error: Some(e) },
        };
        if let Err(e) = h.conn.call::<m::ClipReply>(&reply).await {
            tracing::debug!(id, "clip.reply: {e}");
        }
    });
}

/// The reply's `(types, path)` for a grant; `Err` = `ok: false` with this error.
async fn serve(i: &Arc<Inner>, h: &Arc<HostHandle>, grant: Grant) -> Result<(Vec<String>, Option<String>), String> {
    let board = || provider().ok_or_else(|| "no pasteboard".to_string());
    match grant {
        Grant::Refuse(e) => Err(e),
        Grant::List { staged: Some(p) } => Ok((vec![crate::paste::mime_for_name(&p)], None)),
        Grant::List { staged: None } => {
            let b = board()?;
            let types = tokio::task::spawn_blocking(move || b.types()).await.map_err(|e| e.to_string())?;
            Ok((types, None))
        }
        Grant::Image { staged: Some(p) } => Ok((vec![PNG.into()], Some(p))),
        Grant::Image { staged: None } => {
            let b = board()?;
            let png = tokio::task::spawn_blocking(move || b.image_png()).await.map_err(|e| e.to_string())?;
            let png = png.filter(|v| !v.is_empty()).ok_or_else(|| "no image".to_string())?;
            tracing::trace!(len = png.len(), "clip: pasteboard image");
            let path = upload(i, h, png).await?;
            Ok((vec![PNG.into()], Some(path)))
        }
    }
}

/// `file.put` (purpose Clip) of `png` to the pane's machine → its path there.
async fn upload(_i: &Arc<Inner>, h: &Arc<HostHandle>, png: Vec<u8>) -> Result<String, String> {
    if png.len() as u64 > MAX_FILE {
        return Err(format!("image is too large (max {} MiB)", MAX_FILE >> 20));
    }
    let sha: String = Sha256::digest(&png).iter().map(|x| format!("{x:02x}")).collect();
    let conn = &h.conn;
    let begin = FilePutBeginParams { name: "clipboard.png".into(), size: png.len() as u64, sha256: sha.clone(), mime: PNG.into(), purpose: Purpose::Clip };
    let b = conn.call::<m::FilePutBegin>(&begin).await.map_err(|e| format!("{}: file.put.begin: {e}", h.name))?;
    let upload = b.upload;
    // in the background: the reply must not wait a second timeout on a stalled host (see paste.rs)
    let abort = |e: String| {
        let (conn, upload) = (conn.clone(), upload.clone());
        tokio::spawn(async move {
            let _ = conn.call::<m::FilePutAbort>(&FilePutAbortParams { upload }).await;
        });
        std::future::ready(e)
    };
    if b.have.is_none() {
        let chunk = match b.chunk {
            0 => CHUNK,
            c => c.min(CHUNK),
        } as usize;
        let mut offset = 0usize;
        for data in png.chunks(chunk) {
            tracing::trace!(offset, len = data.len(), "clip: chunk");
            let p = FilePutChunkParams { upload: upload.clone(), offset: offset as u64, data: data.to_vec() };
            if let Err(e) = conn.call::<m::FilePutChunk>(&p).await {
                return Err(abort(format!("{}: file.put.chunk: {e}", h.name)).await);
            }
            offset += data.len();
        }
    }
    match conn.call::<m::FilePutCommit>(&FilePutCommitParams { upload: upload.clone() }).await {
        Ok(r) if r.sha256 == sha => Ok(r.path),
        Ok(_) => Err(format!("{}: sha256 mismatch after upload", h.name)),
        Err(e) => Err(abort(format!("{}: file.put.commit: {e}", h.name)).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmux_proto::ids::{HostId, PaneId};

    fn pane(n: u128) -> PaneRef { PaneRef::new(HostId(ulid::Ulid::from(1u128)), PaneId(ulid::Ulid::from(n))) }

    #[test]
    fn ctrl_v_encodings() {
        for b in [&b"\x16"[..], b"\x1b[118;5u", b"\x1b[118;5:1u", b"\x1b[27;5;118~"] {
            assert!(is_ctrl_v(b), "{b:?}");
        }
        for b in [&b"v"[..], b"\x16\x16", b"a\x16", b"\x1b[200~\x16\x1b[201~", b"\x1b[118;6u"] {
            assert!(!is_ctrl_v(b), "{b:?}");
        }
    }

    #[test]
    fn staged_file_counts_once() {
        let g = Gate::default();
        let p = pane(2);
        g.ctrl_v(p, Some("/c/a.png".into()), 0);
        assert_eq!(g.check(p, false, None, true, 10), Grant::Image { staged: Some("/c/a.png".into()) });
        // a later, user-typed Ctrl+V with the same file still staged → the pasteboard
        g.ctrl_v(p, Some("/c/a.png".into()), 5000);
        assert_eq!(g.check(p, false, None, true, 5010), Grant::Image { staged: None });
        // other panes never see it
        assert!(matches!(g.check(pane(3), true, None, true, 5010), Grant::Refuse(_)));
    }

    /// f48: production defaults unchanged; the configured timers move both edges.
    #[test]
    fn gate_defaults_and_configured_timers() {
        assert_eq!((CTRL_V_WINDOW_MS, IMAGE_EVERY_MS), (3000, 2000));
        assert_eq!(rate_limited(IMAGE_EVERY_MS), "rate limited (1 image per 2 s)");
        assert_eq!(rate_limited(600), "rate limited (1 image per 600 ms)");
        let g = Gate::default();
        let p = pane(4);
        g.ctrl_v(p, None, 1000);
        assert_eq!(g.check(p, false, None, true, 4000), Grant::Image { staged: None }, "3 s after: still open (default)");
        assert_eq!(g.check(p, true, None, true, 4001), Grant::Refuse("no Ctrl+V in this pane".into()), "past 3 s: closed");
        g.ctrl_v(p, None, 5000);
        assert_eq!(g.check(p, false, None, true, 5500), Grant::Refuse("rate limited (1 image per 2 s)".into()), "1.5 s after the last image");
        // short timers: 400 ms window, 300 ms rate limit
        let g = Gate::default();
        g.ctrl_v(p, None, 0);
        assert_eq!(g.check_timed(p, false, None, true, 400, 400, 300), Grant::Image { staged: None });
        assert_eq!(g.check_timed(p, true, None, true, 401, 400, 300), Grant::Refuse("no Ctrl+V in this pane".into()));
        g.ctrl_v(p, None, 500);
        assert_eq!(g.check_timed(p, false, None, true, 650, 400, 300), Grant::Refuse(rate_limited(300)));
        assert_eq!(g.check_timed(p, false, None, true, 700, 400, 300), Grant::Image { staged: None });
    }
}
