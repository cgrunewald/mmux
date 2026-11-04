//! `themes/<name>.json` (INVENTORY §1.1, AG:484-490):
//! `{ background, foreground, selection, cursor?, ansi: [16], colors?: {token: color} }`.
//! Colors are `#rgb`, `#rrggbb` or `#rrggbbaa` (the docs show `#rrggbb`; the other two are accepted).
//! Panel-token derivation is h03's (`derive.rs`); this only reads the file.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{parse_doc, ParseResult};
use crate::types::Rgba;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeFile {
    pub background: Rgba,
    pub foreground: Rgba,
    pub selection: Rgba,
    pub cursor: Option<Rgba>,
    pub ansi: [Rgba; 16],
    /// Panel-token overrides in file order (a repeated token: last wins, one entry).
    pub colors: Vec<(String, Rgba)>,
    /// Unknown top-level keys (warned once).
    pub extra: Map<String, Value>,
}

impl ThemeFile {
    pub fn color(&self, token: &str) -> Option<Rgba> {
        self.colors
            .iter()
            .find(|(k, _)| k == token)
            .map(|(_, c)| *c)
    }
}

pub fn parse(file: &str, text: &str) -> ParseResult<ThemeFile> {
    parse_doc(file, text, |ctx, doc| {
        let mut o = ctx.obj("theme", doc, "theme")?;
        let req = |ctx: &mut super::Ctx, o: &mut super::Obj, key: &str| match o.take(key) {
            Some(j) => ctx.rgba(key, j),
            None => {
                ctx.error(o.line, format!("missing required key {key:?}"));
                None
            }
        };
        let background = req(ctx, &mut o, "background");
        let foreground = req(ctx, &mut o, "foreground");
        let selection = req(ctx, &mut o, "selection");
        let cursor = o.take("cursor").and_then(|j| ctx.rgba("cursor", j));
        let ansi = match o.take("ansi") {
            None => {
                ctx.error(o.line, "missing required key \"ansi\"");
                None
            }
            Some(j) => match j.as_array() {
                Some(a) if a.len() == 16 => {
                    let cs: Vec<Option<Rgba>> = a.iter().map(|c| ctx.rgba("ansi", c)).collect();
                    cs.into_iter()
                        .collect::<Option<Vec<_>>>()
                        .map(|v| <[Rgba; 16]>::try_from(v).expect("16 items"))
                }
                Some(a) => {
                    ctx.error(
                        j.line,
                        format!("\"ansi\": expected exactly 16 colors, got {}", a.len()),
                    );
                    None
                }
                None => {
                    ctx.expect("ansi", j, "an array of 16 colors");
                    None
                }
            },
        };
        let mut colors: Vec<(String, Rgba)> = Vec::new();
        if let Some(j) = o.take("colors") {
            match j.members() {
                Some(ms) => {
                    for m in ms {
                        if let Some(c) = ctx.rgba(&m.key, &m.value) {
                            colors.retain(|(k, _)| *k != m.key);
                            colors.push((m.key.clone(), c));
                        }
                    }
                }
                None => ctx.expect("colors", j, "an object of colors"),
            }
        }
        let extra = o.finish(ctx);
        Some(ThemeFile {
            background: background?,
            foreground: foreground?,
            selection: selection?,
            cursor,
            ansi: ansi?,
            colors,
            extra,
        })
    })
}
