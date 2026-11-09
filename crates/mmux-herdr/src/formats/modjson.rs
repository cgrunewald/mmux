//! `mods/<name>/mod.json` (INVENTORY §1.3, AG:1113-1187).
//!
//! Decisions where the docs are open:
//! - Missing `place` = `none` (only where a layout or another mod puts it).
//! - Overlay `width`/`height`: a number ≤ 1 is a share of the window, > 1 is px (AG picker example `height: 0.8`).
//! - Palette: malformed entries and duplicate (command, args) pairs are skipped with a warning (AG:1136).
//! - Link rules keep the pattern text; compiling the regex is the link dispatcher's job.
//! - Overlay `at`: a name (`"top"`, `"pointer"`) or a window point `{x, y}`, the shapes `openOverlay`'s `at`
//!   takes (eva-launch's mod.json gives `{x: 0, y: 0}`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{object_value, parse_doc, Ctx, ParseResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Right,
    Left,
    Top,
    Bottom,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    Dialog,
    Popup,
    Window,
}

/// An overlay dimension: px (> 1) or a share of the window (≤ 1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dim {
    Px(f32),
    Share(f32),
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Overlay {
    pub kind: Option<OverlayKind>,
    /// `"none"` = the mod draws its own frame.
    pub frame: Option<String>,
    pub width: Option<Dim>,
    pub height: Option<Dim>,
    /// `"top"` by example (picker), or a window point.
    pub at: Option<OverlayAt>,
    pub offset: Option<f32>,
    pub extra: Map<String, Value>,
}

/// Where an overlay opens: a name (`"top"` by example; other names are kept as given) or a window point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OverlayAt {
    Named(String),
    Point { x: f32, y: f32 },
}

impl OverlayAt {
    pub fn name(&self) -> Option<&str> {
        match self {
            OverlayAt::Named(s) => Some(s),
            OverlayAt::Point { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteEntry {
    pub title: String,
    pub command: String,
    pub args: Option<Map<String, Value>>,
    /// Defaults to "Mod" when shown.
    pub group: Option<String>,
    pub words: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    File,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRule {
    pub kind: LinkKind,
    /// Rust-regex search pattern (not compiled here).
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModJson {
    pub place: Place,
    pub size: Option<f32>,
    pub title: Option<String>,
    pub focusable: bool,
    pub palette: Vec<PaletteEntry>,
    pub overlay: Option<Overlay>,
    pub link_handlers: Vec<LinkRule>,
    pub extra: Map<String, Value>,
}

pub fn parse(file: &str, text: &str) -> ParseResult<ModJson> {
    parse_doc(file, text, |ctx, doc| {
        let mut o = ctx.obj("mod.json", doc, "mod.json")?;
        o.meta();
        let mut m = ModJson::default();
        if let Some(j) = o.take("place") {
            m.place = match ctx.choice("place", j, &["right", "left", "top", "bottom", "none"]) {
                Some("right") => Place::Right,
                Some("left") => Place::Left,
                Some("top") => Place::Top,
                Some("bottom") => Place::Bottom,
                _ => Place::None,
            };
        }
        m.size = o.take("size").and_then(|j| ctx.px("size", j));
        m.title = o.take("title").and_then(|j| ctx.str("title", j));
        m.focusable = o
            .take("focusable")
            .and_then(|j| ctx.bool("focusable", j))
            .unwrap_or(false);
        if let Some(j) = o.take("palette") {
            m.palette = palette(ctx, j);
        }
        m.overlay = o.take("overlay").and_then(|j| overlay(ctx, j));
        if let Some(j) = o.take("link_handlers") {
            m.link_handlers = link_rules(ctx, j);
        }
        m.extra = o.finish(ctx);
        Some(m)
    })
}

fn dim(ctx: &mut Ctx, key: &str, j: &super::json::J) -> Option<Dim> {
    let n = ctx.num(key, j)?;
    if n <= 0.0 {
        ctx.error(j.line, format!("{key:?}: must be > 0, got {n}"));
        None
    } else if n <= 1.0 {
        Some(Dim::Share(n))
    } else {
        Some(Dim::Px(n))
    }
}

fn overlay(ctx: &mut Ctx, j: &super::json::J) -> Option<Overlay> {
    let mut o = ctx.obj("overlay", j, "overlay")?;
    let mut ov = Overlay::default();
    if let Some(k) = o.take("kind") {
        ov.kind = match ctx.choice("kind", k, &["dialog", "popup", "window"]) {
            Some("dialog") => Some(OverlayKind::Dialog),
            Some("popup") => Some(OverlayKind::Popup),
            Some("window") => Some(OverlayKind::Window),
            _ => None,
        };
    }
    ov.frame = o.take("frame").and_then(|k| ctx.str("frame", k));
    ov.width = o.take("width").and_then(|k| dim(ctx, "width", k));
    ov.height = o.take("height").and_then(|k| dim(ctx, "height", k));
    ov.at = o.take("at").and_then(|k| overlay_at(ctx, k));
    ov.offset = o.take("offset").and_then(|k| ctx.num("offset", k));
    ov.extra = o.finish(ctx);
    Some(ov)
}

fn overlay_at(ctx: &mut Ctx, j: &super::json::J) -> Option<OverlayAt> {
    if let Some(s) = j.as_str() {
        return Some(OverlayAt::Named(s.to_string()));
    }
    let num = |k: &str| {
        j.members()?
            .iter()
            .rev()
            .find(|m| m.key == k)
            .and_then(|m| m.value.as_f64())
    };
    match (j.members(), num("x"), num("y")) {
        (Some(_), Some(x), Some(y)) => Some(OverlayAt::Point {
            x: x as f32,
            y: y as f32,
        }),
        _ => {
            ctx.expect("at", j, "a string or {\"x\": number, \"y\": number}");
            None
        }
    }
}

fn palette(ctx: &mut Ctx, j: &super::json::J) -> Vec<PaletteEntry> {
    let Some(items) = j.as_array() else {
        ctx.expect("palette", j, "an array of entries");
        return Vec::new();
    };
    let mut out: Vec<PaletteEntry> = Vec::new();
    for item in items {
        // Malformed entries are skipped (AG:1136): read into a scratch context and downgrade to a warning.
        let mut scratch = Ctx::new(&ctx.file);
        let entry = (|| {
            let mut o = scratch.obj("palette entry", item, "palette entry")?;
            let title = o
                .take("title")
                .and_then(|v| scratch.nonempty_str("title", v));
            let command = o
                .take("command")
                .and_then(|v| scratch.nonempty_str("command", v));
            let args = o
                .take("args")
                .and_then(|v| object_value(&mut scratch, "args", v));
            let group = o.take("group").and_then(|v| scratch.str("group", v));
            let words = o.take("words").and_then(|v| scratch.str("words", v));
            o.finish(&mut scratch);
            Some(PaletteEntry {
                title: title?,
                command: command?,
                args,
                group,
                words,
            })
        })();
        for d in scratch.diags.iter().filter(|d| !d.is_error()) {
            ctx.diags.push(d.clone());
        }
        match entry {
            Some(e) if !scratch.has_errors() => {
                if out
                    .iter()
                    .any(|p| p.command == e.command && p.args == e.args)
                {
                    ctx.warn(
                        item.line,
                        format!("palette: duplicate command {:?} skipped", e.command),
                    );
                } else {
                    out.push(e);
                }
            }
            _ => {
                let why = scratch
                    .diags
                    .iter()
                    .find(|d| d.is_error())
                    .map_or("needs \"title\" and \"command\"".to_string(), |d| {
                        d.msg.clone()
                    });
                ctx.warn(
                    item.line,
                    format!("palette: malformed entry skipped ({why})"),
                );
            }
        }
    }
    out
}

fn link_rules(ctx: &mut Ctx, j: &super::json::J) -> Vec<LinkRule> {
    let Some(items) = j.as_array() else {
        ctx.expect("link_handlers", j, "an array of {kind, pattern}");
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(mut o) = ctx.obj("link_handlers", item, "link rule") else {
            continue;
        };
        let kind = o
            .take("kind")
            .and_then(|v| ctx.choice("kind", v, &["file", "url"]));
        let pattern = o
            .take("pattern")
            .and_then(|v| ctx.nonempty_str("pattern", v));
        if !o.has("kind") || !o.has("pattern") {
            ctx.error(item.line, "link rule needs \"kind\" and \"pattern\"");
        }
        o.finish(ctx);
        if let (Some(kind), Some(pattern)) = (kind, pattern) {
            let kind = if kind == "file" {
                LinkKind::File
            } else {
                LinkKind::Url
            };
            out.push(LinkRule { kind, pattern });
        }
    }
    out
}
