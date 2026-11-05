//! Clipboard bridge, app side (CONTRACTS §12): answer a daemon's
//! `clip.request` with the Mac pasteboard's image, only right after the user
//! pressed Ctrl+V in that pane.
//!
//! ```text
//! daemon ─clip.request{id, pane}─▶ hosts.rs ─▶ on_clip_request
//!   gate: [paste] clipboard_bridge && Ctrl+V into pane ≤ 3 s ago && ≤ 1 image / pane / 2 s
//!   yes: PasteboardSource::image_png() ─▶ file.put (purpose Clip) ─▶ clip.reply{ok, types, path}
//!   no:  clip.reply{ok: false}
//! ```
//!
//! The pasteboard is behind [`PasteboardSource`]: Swift registers one through
//! `mmux_set_pasteboard_provider` (capi.rs); tests set a fake with [`set_provider`].
//!
//! Stub until p07 fills it (`// stub: p07`): every request is refused.

use std::sync::{Arc, Mutex};

use mmux_proto::files::{m, ClipReplyParams, ClipRequest};

use crate::core::{HostHandle, Inner};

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

/// A `clip.request` from host `h`: reply on the same connection.
pub fn on_clip_request(i: &Arc<Inner>, h: &HostHandle, req: ClipRequest) {
    // stub: p07 (gate, pasteboard image, file.put purpose Clip)
    let Some(h) = i.hosts.lock().unwrap().get(&h.id).cloned() else { return };
    let reply = ClipReplyParams { id: req.id, ok: false, error: Some("no image".into()), ..Default::default() };
    i.rt.spawn(async move {
        let _ = h.conn.call::<m::ClipReply>(&reply).await;
    });
}
