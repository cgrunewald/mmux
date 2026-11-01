//! Config load + watch (§13): `$MMUX_CONFIG` or `<config_dir>/config.toml`, polled for
//! changes (mtime/size/content), hot reload through `Intent::ConfigLoaded`. The model
//! keeps the last good config on errors and turns diagnostics into toasts.

use std::sync::Arc;
use std::time::Duration;

use mmux_model::store::Intent;

use crate::core::Inner;

pub const POLL: Duration = Duration::from_millis(250);

/// Read the config file now and hand it to the store (if it changed).
pub fn load_now(i: &Arc<Inner>) {
    let text = std::fs::read_to_string(&i.config_path).ok();
    let mut cur = i.config_text.lock().unwrap();
    if *cur == text && text.is_some() {
        return;
    }
    *cur = text.clone();
    drop(cur);
    if let Some(text) = text {
        i.apply(Intent::ConfigLoaded {
            file: i.config_path.display().to_string(),
            text,
        });
        load_ghostty(i);
        i.emit_event(serde_json::json!({"type": "config_reloaded", "generation": i.st.lock().unwrap().app.active.generation}));
        // a `[hosts.*]` added while running shows up (and connects) without a relaunch
        crate::hosts::sync_live(i);
    }
}

/// Poll the config file and reload on change.
pub fn start(i: &Arc<Inner>) {
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let mut last: Option<(std::time::SystemTime, u64)> = None;
        loop {
            tokio::time::sleep(POLL).await;
            let Some(i) = w.upgrade() else { return };
            let meta = std::fs::metadata(&i.config_path)
                .ok()
                .map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()));
            if meta != last {
                last = meta;
                load_now(&i);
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
            i.apply(Intent::GhosttyConfig {
                path: None,
                text: None,
            });
            i.toast_pub(format!("ghostty_config {p}: {e}"), "warn");
        }
    }
}
