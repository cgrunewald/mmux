//! Paste, app side (CONTRACTS §11): files from ⌘V / drop / `ctl paste-image`
//! land on the pane's machine and their paths are typed into the pane.
//!
//! ```text
//! mmux_paste(json) / ctl paste-image ─▶ paste_files(inner, PasteReq)
//!   target = pane's host ─ local? copy into the local paste dir
//!                        └ remote: caps has "files"? no → error toast (`mmux host test <host>`)
//!                                  yes → sha256 → file.put.begin (have → skip) → chunks (≤ 4 in flight) → commit
//!   ─▶ Intent::PasteProgress (toasts) ─▶ paste::decide ─▶ Inner::paste(pane, paste_text(paths)) | "\x16"
//! ```
//!
//! Stub until p04 fills it (`// stub: p04`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::Inner;

/// One file to paste (a temp file Swift wrote, or a file the user dropped).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteFile {
    /// Local path to read.
    pub path: String,
    /// Name to keep on the far side (`Screenshot.png`); empty = from `path`.
    pub name: String,
    /// `image/png`; empty = from the extension.
    pub mime: String,
}

/// `mmux_paste` JSON / `ctl paste-image` args.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteReq {
    /// Pane ref (`atlas/01J…`, `atlas:name`); `None` = the focused pane.
    pub pane: Option<String>,
    pub files: Vec<PasteFile>,
    /// Type the paths into the pane (false: upload only, `--no-input`).
    pub input: bool,
}

impl Default for PasteReq {
    fn default() -> Self { Self { pane: None, files: vec![], input: true } }
}

/// What a paste did (`ctl paste-image` result).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteResult {
    pub host: String,
    /// Paths on the pane's machine, in request order.
    pub paths: Vec<String>,
    pub sha256s: Vec<String>,
    /// Total bytes of the files.
    pub bytes: u64,
}

/// Upload `req.files` to the pane's machine and (when `req.input`) type their paths.
pub async fn paste_files(i: &Arc<Inner>, req: PasteReq) -> Result<PasteResult, String> {
    let _ = (i, req);
    Err("paste: not implemented".into()) // stub: p04
}
