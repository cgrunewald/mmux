//! Y3: Ghostty config passthrough. Parses a Ghostty config file (`key = value`
//! lines, `#` comments, repeatable keys, `config-file` includes left to the caller)
//! and merges it with mmux's own `[font]` table into [`TerminalSettings`], which
//! the app applies to its terminal renderer (font, cursor, padding, …). Keys mmux
//! doesn't interpret are passed through unchanged in `options`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Parsed Ghostty config: key → values in file order (repeatable keys keep all).
pub fn parse(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let k = k.trim().to_string();
        let mut v = v.trim().to_string();
        if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
            v = v[1..v.len() - 1].to_string();
        }
        if k.is_empty() {
            continue;
        }
        // an empty value resets a repeatable key (Ghostty semantics)
        if v.is_empty() {
            m.insert(k, vec![]);
        } else {
            m.entry(k).or_default().push(v);
        }
    }
    m
}

/// Terminal settings for the app's renderer (`ViewModel.terminal`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TerminalSettings {
    /// Font families in fallback order.
    pub font_family: Vec<String>,
    pub font_size: Option<f64>,
    /// `block` | `bar` | `underline` | `block_hollow`
    pub cursor_style: Option<String>,
    pub cursor_blink: Option<bool>,
    pub window_padding_x: Option<f64>,
    pub window_padding_y: Option<f64>,
    pub background_opacity: Option<f64>,
    pub font_thicken: Option<bool>,
    pub adjust_cell_height: Option<String>,
    /// Every Ghostty key (last value wins; repeated keys joined with `\n`), passed through.
    pub options: BTreeMap<String, String>,
    /// Where the Ghostty settings came from (`~/.config/ghostty/config`), if any.
    pub ghostty_config: Option<String>,
}

fn last<'a>(m: &'a BTreeMap<String, Vec<String>>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(|v| v.last()).map(|s| s.as_str())
}

fn boolish(s: &str) -> Option<bool> {
    match s {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Build settings: Ghostty file values first, then mmux's `[font]` table on top
/// (`family`, `size`, `thicken`), so mmux config wins.
pub fn settings(ghostty: Option<(&str, &str)>, font: &serde_json::Value) -> TerminalSettings {
    let mut t = TerminalSettings::default();
    if let Some((path, text)) = ghostty {
        let m = parse(text);
        t.ghostty_config = Some(path.to_string());
        t.font_family = m.get("font-family").cloned().unwrap_or_default();
        t.font_size = last(&m, "font-size").and_then(|s| s.parse().ok());
        t.cursor_style = last(&m, "cursor-style").map(|s| s.replace('-', "_"));
        t.cursor_blink = last(&m, "cursor-style-blink").and_then(boolish);
        if let Some(p) = last(&m, "window-padding-x") {
            t.window_padding_x = p.split(',').next().and_then(|x| x.trim().parse().ok());
        }
        if let Some(p) = last(&m, "window-padding-y") {
            t.window_padding_y = p.split(',').next().and_then(|x| x.trim().parse().ok());
        }
        t.background_opacity = last(&m, "background-opacity").and_then(|s| s.parse().ok());
        t.font_thicken = last(&m, "font-thicken").and_then(boolish);
        t.adjust_cell_height = last(&m, "adjust-cell-height").map(str::to_string);
        t.options = m.into_iter().map(|(k, v)| (k, v.join("\n"))).collect();
    }
    if let Some(f) = font.get("family") {
        match f {
            serde_json::Value::String(s) => t.font_family = vec![s.clone()],
            serde_json::Value::Array(a) => t.font_family = a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => {}
        }
    }
    if let Some(s) = font.get("size").and_then(|s| s.as_f64()) {
        t.font_size = Some(s);
    }
    if let Some(b) = font.get("thicken").and_then(|s| s.as_bool()) {
        t.font_thicken = Some(b);
    }
    t
}
