//! What a source folder holds.
//!
//! ```text
//!  --path <sub> / owner/repo/<sub>  ─► mmux.toml names it? its kind : detect(<sub>)
//!  root mmux.toml [[package]]       ─► 1: it · several: --all, else list + exit 2
//!  detect(dir): app.toml ─► app · plugin.toml ─► plugin · herdr layouts/ mods/ themes/ keys.json
//!               (or subfolders laid out so) ─► skin
//! ```
//! `mmux.toml` (repo root): `[[package]] path = "apps/gh-prs"  kind = "app"` (kind: app | plugin | skin).

use std::path::Path;

use anyhow::{bail, Context as _, Result};
use serde::Deserialize;

use super::spec::sub_ok;

/// The index file at a repo root.
pub const INDEX: &str = "mmux.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    App,
    Plugin,
    Skin,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Plugin => "plugin",
            Kind::Skin => "skin",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "app" => Some(Kind::App),
            "plugin" => Some(Kind::Plugin),
            "skin" => Some(Kind::Skin),
            _ => None,
        }
    }
}

/// One installable thing in a source: its folder (relative, `""` = the root) and kind.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Package {
    #[serde(default)]
    pub path: String,
    pub kind: Kind,
}

#[derive(Debug, Deserialize)]
struct Index {
    #[serde(default)]
    package: Vec<Package>,
}

/// The kind of the folder itself.
pub fn detect(dir: &Path) -> Option<Kind> {
    if dir.join(mmux_fleet::manifest::APP_TOML).is_file() {
        Some(Kind::App)
    } else if dir.join(mmux_fleet::manifest::PLUGIN_TOML).is_file() {
        Some(Kind::Plugin)
    } else if crate::herdr::is_skin(dir) {
        Some(Kind::Skin)
    } else {
        None
    }
}

/// `<root>/mmux.toml`'s packages (`None`: no index).
pub fn index(root: &Path) -> Result<Option<Vec<Package>>> {
    let p = root.join(INDEX);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    let ix: Index = toml::from_str(&text).with_context(|| format!("{INDEX}: want [[package]] path = \"…\", kind = \"app|plugin|skin\""))?;
    let mut out = Vec::new();
    for mut pk in ix.package {
        pk.path = pk.path.trim_matches('/').to_owned();
        if pk.path == "." {
            pk.path.clear();
        }
        if !pk.path.is_empty() && !sub_ok(&pk.path) {
            bail!("{INDEX}: package path {:?} must be a plain folder inside the repo", pk.path);
        }
        if !root.join(&pk.path).is_dir() {
            bail!("{INDEX}: package path {:?} is not a folder", pk.path);
        }
        out.push(pk);
    }
    if out.is_empty() {
        bail!("{INDEX} lists no [[package]]");
    }
    Ok(Some(out))
}

/// What to install from `root`.
#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    These(Vec<Package>),
    /// Several packages and no `--all` / `--path`: list them, exit 2.
    Choose(Vec<Package>),
}

pub fn pick(root: &Path, sub: Option<&str>, all: bool) -> Result<Pick> {
    let ix = index(root)?;
    if let Some(sub) = sub.map(|s| s.trim_matches('/')).filter(|s| !s.is_empty()) {
        if let Some(pk) = ix.as_ref().and_then(|v| v.iter().find(|p| p.path == sub)) {
            return Ok(Pick::These(vec![pk.clone()]));
        }
        let d = root.join(sub);
        if !d.is_dir() {
            bail!("no folder {sub:?} in it{}", ix.map(|v| format!(" (packages: {})", v.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", "))).unwrap_or_default());
        }
        return match detect(&d) {
            Some(kind) => Ok(Pick::These(vec![Package { path: sub.to_owned(), kind }])),
            None => bail!("{sub}: nothing to install (no app.toml, plugin.toml or herdr layouts/ mods/ themes/)"),
        };
    }
    match ix {
        Some(v) if v.len() == 1 || all => Ok(Pick::These(v)),
        Some(v) => Ok(Pick::Choose(v)),
        None => match detect(root) {
            Some(kind) => Ok(Pick::These(vec![Package { path: String::new(), kind }])),
            None => bail!("nothing to install: no app.toml, plugin.toml, herdr layouts/ mods/ themes/ or {INDEX} at its root"),
        },
    }
}
