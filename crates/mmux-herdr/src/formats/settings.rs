//! `settings.json` (INVENTORY §1.4, AG:933-1066). The person, not a look — but it fills the look keys a layout
//! leaves unset, so those are read into the same [`Look`] the layout uses.
//!
//! `raw` keeps the whole file as written (h09's `settings()` merges from it). Unknown keys stay in the file
//! (AG: "Unknown keys and outdated values stay") and are warned once.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::layout::Look;
use super::{object_value, parse_doc, ParseResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Sounds {
    pub enabled: Option<bool>,
    pub done: Option<String>,
    pub blocked: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Settings {
    /// theme, colors, font, font_size, font_weight(_bold), ui_font, terminal_* metrics.
    pub look: Look,
    /// 0.5..3 (clamped, warned).
    pub zoom: Option<f32>,
    pub appearance: Option<Appearance>,
    pub sounds: Option<Sounds>,
    /// `layouts.<layout>.<option>` = chosen value (kept as JSON; validated against the layout's options later).
    pub layouts: Vec<(String, Map<String, Value>)>,
    pub font_ligatures: Option<bool>,
    /// 1..21 (clamped, warned).
    pub minimum_contrast: Option<f32>,
    pub pane_scrollbars: Option<bool>,
    pub terminal_rtl: Option<bool>,
    pub core: Option<String>,
    pub wsl: Option<Value>,
    /// `worktrees.directory`.
    pub worktrees_directory: Option<String>,
    /// `auto` | `on` | `off` | `left` | `right`.
    pub option_as_alt: Option<String>,
    pub clipboard_write: Option<bool>,
    pub copy_on_select: Option<bool>,
    pub telemetry: Option<bool>,
    /// mmux: CPU time one mod entry (render, handler, timer, promise job, module load) may use, ms
    /// (50..=60000; default [`crate::js::runtime::ModLimits`]). Over it, the mod is disabled.
    pub mod_budget_ms: Option<u64>,
    /// mmux: heap growth one mod entry may cause, MiB (16..=16384). Over it, the mod is disabled.
    pub mod_memory_mb: Option<u64>,
    pub extra: Map<String, Value>,
    /// The file as written.
    pub raw: Map<String, Value>,
}

impl Settings {
    /// Chosen option values for one layout.
    pub fn layout_options(&self, layout: &str) -> Option<&Map<String, Value>> {
        self.layouts
            .iter()
            .find(|(k, _)| k == layout)
            .map(|(_, v)| v)
    }
}

pub fn parse(file: &str, text: &str) -> ParseResult<Settings> {
    parse_doc(file, text, |ctx, doc| {
        let mut o = ctx.obj("settings", doc, "settings")?;
        let mut s = Settings {
            look: Look::take_from(ctx, &mut o),
            ..Settings::default()
        };
        s.zoom = o
            .take("zoom")
            .and_then(|j| ctx.clamped("zoom", j, 0.5, 3.0));
        if let Some(j) = o.take("appearance") {
            s.appearance = match ctx.choice("appearance", j, &["light", "dark"]) {
                Some("light") => Some(Appearance::Light),
                Some("dark") => Some(Appearance::Dark),
                _ => None,
            };
        }
        if let Some(j) = o.take("sounds") {
            if let Some(mut so) = ctx.obj("sounds", j, "sounds") {
                let snd = Sounds {
                    enabled: so.take("enabled").and_then(|v| ctx.bool("enabled", v)),
                    done: so.take("done").and_then(|v| ctx.str("done", v)),
                    blocked: so.take("blocked").and_then(|v| ctx.str("blocked", v)),
                };
                so.finish(ctx);
                s.sounds = Some(snd);
            }
        }
        if let Some(j) = o.take("layouts") {
            match j.members() {
                Some(ms) => {
                    for m in ms {
                        if let Some(v) = object_value(ctx, &m.key, &m.value) {
                            s.layouts.retain(|(k, _)| *k != m.key);
                            s.layouts.push((m.key.clone(), v));
                        }
                    }
                }
                None => ctx.expect("layouts", j, "an object of {layout: {option: value}}"),
            }
        }
        let mut flag = |key: &str| o.take(key).and_then(|j| ctx.bool(key, j));
        s.font_ligatures = flag("font_ligatures");
        s.pane_scrollbars = flag("pane_scrollbars");
        s.terminal_rtl = flag("terminal_rtl");
        s.clipboard_write = flag("clipboard_write");
        s.copy_on_select = flag("copy_on_select");
        s.telemetry = flag("telemetry");
        s.mod_budget_ms = o
            .take("mod_budget_ms")
            .and_then(|j| ctx.clamped("mod_budget_ms", j, 50.0, 60_000.0))
            .map(|v| v as u64);
        s.mod_memory_mb = o
            .take("mod_memory_mb")
            .and_then(|j| ctx.clamped("mod_memory_mb", j, 16.0, 16_384.0))
            .map(|v| v as u64);
        s.minimum_contrast = o
            .take("minimum_contrast")
            .and_then(|j| ctx.clamped("minimum_contrast", j, 1.0, 21.0));
        s.core = o.take("core").and_then(|j| ctx.str("core", j));
        s.wsl = o.take("wsl").map(|j| j.to_value());
        if let Some(j) = o.take("worktrees") {
            if let Some(mut wo) = ctx.obj("worktrees", j, "worktrees") {
                s.worktrees_directory = wo.take("directory").and_then(|v| ctx.str("directory", v));
                wo.finish(ctx);
            }
        }
        if let Some(j) = o.take("option_as_alt") {
            s.option_as_alt = ctx
                .choice("option_as_alt", j, &["auto", "on", "off", "left", "right"])
                .map(str::to_string);
        }
        s.extra = o.finish(ctx);
        if let serde_json::Value::Object(m) = doc.to_value() {
            s.raw = m;
        }
        Some(s)
    })
}
