//! R-OPEN: "open this in mmux" from the remote side (design.html §11
//! "Opening from a pane").
//!
//! Three entry points, one path: `mmux open <path|url>` (this binary under the
//! name `mmux`, or `mmuxd open`) calls `pane.open` on the local daemon socket;
//! the private OSC `1337;MmuxOpen=<uri>` (works through ssh / nested muxes that
//! pass OSC through) arrives as a [`crate::pane::PaneNote::Open`]; a client
//! ⌘-click calls `pane.open` with `source = "click"`. Each is resolved on the
//! pane's host ([`resolve`]), rate-limited per pane ([`Limits`]) and emitted as
//! a `pane.open` event; attached clients open the tab and focus it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use mmux_proto::{
    error::{ErrorCode, RpcError},
    ids::PaneId,
    methods::{m, PaneOpenParams, PaneOpenResult},
    model::ResourceKind,
};

use crate::server::TokenBucket;

/// Per pane: 4 opens burst, then 1 every 2 s.
pub const RATE_PER_SEC: f64 = 0.5;
pub const BURST: u32 = 4;

/// `target` → (kind, uri). URLs stay URLs (`http`/`https` only); everything
/// else is a path on this host: `~/x` expands, relative paths join `cwd`, and
/// the result must exist. `.html`/`.htm` → `page`, other files → `file`.
pub fn resolve(target: &str, cwd: &Path, home: &Path) -> Result<(ResourceKind, String), RpcError> {
    let t = target.trim();
    if t.is_empty() {
        return Err(RpcError::new(ErrorCode::InvalidParams, "nothing to open"));
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if t.chars().any(|c| c.is_control() || c == ' ') {
            return Err(RpcError::new(ErrorCode::InvalidParams, "bad url"));
        }
        return Ok((ResourceKind::Url, t.to_owned()));
    }
    if let Some((scheme, _)) = t.split_once("://") {
        if scheme != "file" {
            return Err(RpcError::new(ErrorCode::InvalidParams, format!("can't open {scheme}:// links (http, https, file or a path)")));
        }
    }
    let path = crate::osc::file_url_path(t);
    let p = if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(&path).is_absolute() {
        PathBuf::from(&path)
    } else {
        cwd.join(&path)
    };
    let p = normalize(&p);
    let md = std::fs::metadata(&p).map_err(|e| RpcError::new(ErrorCode::NotFound, format!("{}: {e}", p.display())))?;
    let kind = if md.is_dir() {
        if p.join("index.html").is_file() {
            return Ok((ResourceKind::Page, p.join("index.html").to_string_lossy().into_owned()));
        }
        return Err(RpcError::new(ErrorCode::InvalidParams, format!("{} is a directory", p.display())));
    } else {
        match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("html" | "htm") => ResourceKind::Page,
            _ => ResourceKind::File,
        }
    };
    Ok((kind, p.to_string_lossy().into_owned()))
}

/// Lexical `.`/`..` cleanup (no symlink resolution: the path shown is the one typed).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Per-pane token buckets.
#[derive(Default)]
pub struct Limits(Mutex<HashMap<PaneId, TokenBucket>>);

impl Limits {
    pub fn take(&self, pane: PaneId) -> bool {
        let mut m = self.0.lock().unwrap();
        m.entry(pane).or_insert_with(|| TokenBucket::with_rate(RATE_PER_SEC, BURST)).take()
    }

    pub fn forget(&self, pane: PaneId) { self.0.lock().unwrap().remove(&pane); }
}

// ------------------------------------------------------------------ CLI

/// Socket of the daemon that owns this pane: `$MMUXD_SOCKET` (set in every
/// pane), then the default.
pub fn cli_socket() -> PathBuf {
    std::env::var_os("MMUXD_SOCKET").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(crate::paths::default_socket)
}

/// `mmux open <path|url>` / `mmuxd open`: exit code.
pub fn cli(args: &[String]) -> i32 {
    let usage = "usage: mmux open <path|url>   (run inside an mmux pane; opens it in an inspector tab of the attached mmux app)";
    let target = match args {
        [t] if t != "-h" && t != "--help" => t.clone(),
        _ => {
            eprintln!("{usage}");
            return 2;
        }
    };
    let Some(pane) = std::env::var("MMUX_PANE").ok().and_then(|p| p.parse::<PaneId>().ok()) else {
        eprintln!("mmux open: not inside an mmux pane ($MMUX_PANE is not set)");
        return 2;
    };
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
    let sock = cli_socket();
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux open: {e}");
            return 1;
        }
    };
    let r = rt.block_on(async {
        let mut c = crate::testclient::TestClient::connect(&sock).await.map_err(|e| format!("{}: {e}", sock.display()))?;
        c.hello().await.map_err(|e| e.to_string())?;
        c.call::<m::PaneOpen>(&PaneOpenParams { pane, target: target.clone(), cwd, source: "cli".into() }).await.map_err(|e| e.to_string())?.map_err(|e| e.message)
    });
    match r {
        Ok(PaneOpenResult { kind, uri, .. }) => {
            println!("mmux: opening {kind} {uri}");
            0
        }
        Err(e) => {
            eprintln!("mmux open: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_paths_urls_and_kinds() {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        std::fs::create_dir_all(w.join("out")).unwrap();
        std::fs::write(w.join("out/report.html"), "<h1>hi</h1>").unwrap();
        std::fs::write(w.join("notes.txt"), "x").unwrap();
        std::fs::create_dir_all(w.join("site")).unwrap();
        std::fs::write(w.join("site/index.html"), "i").unwrap();
        let home = d.path();
        let rp = |t: &str| resolve(t, &w, home);
        assert_eq!(rp("out/report.html").unwrap(), (ResourceKind::Page, w.join("out/report.html").display().to_string()));
        assert_eq!(rp("./out/../notes.txt").unwrap(), (ResourceKind::File, w.join("notes.txt").display().to_string()));
        assert_eq!(rp("~/w/notes.txt").unwrap().1, w.join("notes.txt").display().to_string());
        assert_eq!(rp(&format!("file://atlas{}", w.join("out/report.html").display())).unwrap().0, ResourceKind::Page);
        assert_eq!(rp("site").unwrap(), (ResourceKind::Page, w.join("site/index.html").display().to_string()));
        assert_eq!(rp("http://localhost:5173/app?x=1").unwrap(), (ResourceKind::Url, "http://localhost:5173/app?x=1".into()));
        assert_eq!(rp("HTTPS://example.com").unwrap().0, ResourceKind::Url);
        assert_eq!(rp("missing.html").unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(rp("").unwrap_err().code, ErrorCode::InvalidParams);
        assert_eq!(rp("javascript://alert(1)").unwrap_err().code, ErrorCode::InvalidParams);
        assert_eq!(rp("out").unwrap_err().code, ErrorCode::InvalidParams);
    }

    #[test]
    fn rate_limit_per_pane() {
        let l = Limits::default();
        let (a, b) = (PaneId::new(), PaneId::new());
        for _ in 0..BURST {
            assert!(l.take(a));
        }
        assert!(!l.take(a), "burst exhausted");
        assert!(l.take(b), "other panes unaffected");
    }
}
