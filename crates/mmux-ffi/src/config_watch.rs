//! Config load + watch (§13): `$MMUX_CONFIG` or `<config_dir>/config.toml`, polled for
//! changes (mtime/size/content), hot reload through `Intent::ConfigLoaded`. The model
//! keeps the last good config on errors and turns diagnostics into toasts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mmux_model::store::Intent;

use crate::core::Inner;

pub const POLL: Duration = Duration::from_millis(250);

/// `~/x` → `$HOME/x`; a relative path → under the config's folder.
fn expand(p: &str, cfg_dir: &Path) -> PathBuf {
    if p == "~" {
        return PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    }
    match p.strip_prefix("~/") {
        Some(r) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(r),
        None => cfg_dir.join(p),
    }
}

fn path_like(n: &str) -> bool {
    n.contains('/') || n.starts_with('~') || n.starts_with('.') || n.ends_with(".toml") || n.ends_with(".json")
}

/// The herdr home the app uses (`$MMUX_HERDR_HOME`, else `<config dir>/herdr`, as `startHerdr` does).
fn herdr_home(cfg_dir: &Path) -> PathBuf {
    std::env::var_os(mmux_herdr::home::HOME_ENV)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg_dir.join("herdr"))
}

/// Where a theme reference may live, in order. `ghostty:<g>`: a path, else `<config>/themes/<g>`,
/// `$XDG_CONFIG_HOME/ghostty/themes/<g>` (default `~/.config`), Ghostty.app's themes. A name: a path, else
/// `<config>/themes/<n>.toml|.json`, then the herdr home's `themes/<n>.json`.
fn candidates(r: &str, cfg_dir: &Path) -> Vec<PathBuf> {
    if let Some(g) = r.strip_prefix("ghostty:") {
        if path_like(g) {
            return vec![expand(g, cfg_dir)];
        }
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| expand("~/.config", cfg_dir));
        return vec![
            cfg_dir.join("themes").join(g),
            xdg.join("ghostty/themes").join(g),
            PathBuf::from("/Applications/Ghostty.app/Contents/Resources/ghostty/themes").join(g),
        ];
    }
    if path_like(r) {
        return vec![expand(r, cfg_dir)];
    }
    vec![
        cfg_dir.join("themes").join(format!("{r}.toml")),
        cfg_dir.join("themes").join(format!("{r}.json")),
        herdr_home(cfg_dir).join("themes").join(format!("{r}.json")),
    ]
}

/// A herdr engine preset (`ink`, `moss`, …) as herdr theme JSON, so its name works in `[theme] name` too.
fn herdr_preset_json(name: &str) -> Option<String> {
    let t = mmux_herdr::derive::preset(name)?;
    let hex = |c: &mmux_herdr::Rgba| serde_json::Value::String(c.to_hex());
    let mut o = serde_json::Map::new();
    o.insert("background".into(), hex(&t.background));
    o.insert("foreground".into(), hex(&t.foreground));
    o.insert("selection".into(), hex(&t.selection));
    if let Some(c) = &t.cursor {
        o.insert("cursor".into(), hex(c));
    }
    o.insert("ansi".into(), t.ansi.iter().map(hex).collect());
    if !t.colors.is_empty() {
        o.insert("colors".into(), t.colors.iter().map(|(k, c)| (k.clone(), hex(c))).collect());
    }
    Some(serde_json::Value::Object(o).to_string())
}

/// The theme files the config `text` names (`[theme] name` / `auto` / `ghostty`), read now: store key → text
/// (what `resolve_theme`'s `load` returns), plus every path looked at (watched for changes). A name not found
/// is left out, so the store reports it as a config error.
pub fn theme_sources(config_path: &Path, text: &str) -> (BTreeMap<String, String>, Vec<PathBuf>) {
    let mut sources = BTreeMap::new();
    let mut watched = Vec::new();
    let (Some(cfg), _) = mmux_model::config::parse_config(&config_path.display().to_string(), text) else {
        return (sources, watched);
    };
    let cfg_dir = config_path.parent().unwrap_or(Path::new(".")).to_path_buf();
    for r in mmux_model::theme::theme_refs(&cfg.theme) {
        let paths = candidates(&r, &cfg_dir);
        let found = paths.iter().find_map(|p| std::fs::read_to_string(p).ok());
        watched.extend(paths);
        let found = found.or_else(|| (!r.starts_with("ghostty:")).then(|| herdr_preset_json(&r)).flatten());
        if let Some(t) = found {
            sources.insert(r, t);
        }
    }
    (sources, watched)
}

fn current_theme_files(i: &Inner) -> Vec<PathBuf> {
    let text = i.config_text.lock().unwrap().clone();
    text.map(|t| theme_sources(&i.config_path, &t).1).unwrap_or_default()
}

/// Read the config file (and the theme files it names) now and hand them to the store (if they changed).
pub fn load_now(i: &Arc<Inner>) {
    let text = match std::fs::read_to_string(&i.config_path) {
        Ok(t) => Some(t),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %i.config_path.display(), err = %e, "config: unreadable");
            }
            None
        }
    };
    let sources = text
        .as_deref()
        .map(|t| theme_sources(&i.config_path, t).0)
        .unwrap_or_default();
    let same_sources = i.st.lock().unwrap().app.theme_sources == sources;
    let mut cur = i.config_text.lock().unwrap();
    if *cur == text && text.is_some() && same_sources {
        return;
    }
    *cur = text.clone();
    drop(cur);
    if let Some(text) = text {
        // set directly (not `Intent::ThemeSources`): that re-resolves the *old* config against the new files
        i.st.lock().unwrap().app.theme_sources = sources;
        i.apply(Intent::ConfigLoaded {
            file: i.config_path.display().to_string(),
            text,
        });
        load_ghostty(i);
        let generation = i.st.lock().unwrap().app.active.generation;
        tracing::info!(path = %i.config_path.display(), generation, "config loaded");
        i.emit_event(serde_json::json!({"type": "config_reloaded", "generation": generation}));
        // a `[hosts.*]` added while running shows up (and connects) without a relaunch
        crate::hosts::sync_live(i);
    }
}

/// Poll the config file and reload on change.
pub fn start(i: &Arc<Inner>) {
    let w = Arc::downgrade(i);
    i.spawn(async move {
        type Meta = Option<(std::time::SystemTime, u64)>;
        let meta_of = |p: &Path| -> Meta {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()))
        };
        let mut last: Meta = None;
        // the theme files the config names (watched too: editing one reloads)
        let mut files: Vec<PathBuf> = Vec::new();
        let mut last_files: Vec<Meta> = Vec::new();
        loop {
            tokio::time::sleep(POLL).await;
            let Some(i) = w.upgrade() else { return };
            let meta = meta_of(&i.config_path);
            let file_meta: Vec<Meta> = files.iter().map(|p| meta_of(p)).collect();
            if meta != last || file_meta != last_files {
                last = meta;
                // GH #14: the stamps are the ones taken *before* reading. Stamping after load_now missed an edit
                // made between the read and the stamp (a test saw the new theme, wrote the file again at once,
                // and that write was stamped as already seen). So: stamp the files watched so far and the ones
                // the config on disk names now, then load. A later edit differs from its stamp.
                let named = std::fs::read_to_string(&i.config_path).map(|t| theme_sources(&i.config_path, &t).1).unwrap_or_default();
                let mut before: BTreeMap<PathBuf, Meta> = files.iter().cloned().zip(file_meta).collect();
                for p in named {
                    let m = meta_of(&p);
                    before.entry(p).or_insert(m);
                }
                load_now(&i);
                files = current_theme_files(&i);
                last_files = files.iter().map(|p| before.get(p).cloned().unwrap_or_else(|| meta_of(p))).collect();
            }
        }
    });
}

/// Y3: `ghostty_config = "~/.config/ghostty/config"` → `Intent::GhosttyConfig`.
pub fn load_ghostty(i: &Arc<Inner>) {
    let p =
        i.st.lock()
            .unwrap()
            .app
            .active
            .config
            .ghostty_config
            .clone();
    let Some(p) = p else {
        i.apply(Intent::GhosttyConfig {
            path: None,
            text: None,
        });
        return;
    };
    let full = match p.strip_prefix("~/") {
        Some(r) => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(r),
        None => std::path::PathBuf::from(&p),
    };
    match std::fs::read_to_string(&full) {
        Ok(t) => i.apply(Intent::GhosttyConfig {
            path: Some(p),
            text: Some(t),
        }),
        Err(e) => {
            tracing::warn!(path = %full.display(), err = %e, "ghostty_config unreadable");
            i.apply(Intent::GhosttyConfig {
                path: None,
                text: None,
            });
            i.toast_pub(format!("ghostty_config {p}: {e}"), "warn");
        }
    }
}
