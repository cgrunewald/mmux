//! `programs.json` (INVENTORY §1.5, AG:1068-1111):
//! `{ shells?: [..], interpreters?: [..], programs?: { key: {name?, icon?, tint?, tile?, color?, match?, run?} } }`.
//! Every program field is optional: the file is merged field by field over the built-in table
//! ([`ProgramsFile::merge_over`]). `shells`/`interpreters` add to the base lists (no duplicates).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json::J;
use super::{parse_doc, Ctx, ParseResult};
use crate::types::Rgba;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Program {
    pub name: Option<String>,
    /// Path in the home folder (`icons/claude.svg`).
    pub icon: Option<String>,
    pub tint: Option<bool>,
    pub tile: Option<Rgba>,
    pub color: Option<Rgba>,
    #[serde(rename = "match")]
    pub matches: Option<Vec<String>>,
    pub run: Option<Vec<String>>,
    pub extra: Map<String, Value>,
}

impl Program {
    /// Fields set in `top` replace ours.
    pub fn merge(&mut self, top: &Program) {
        macro_rules! take {
            ($($f:ident),*) => { $( if top.$f.is_some() { self.$f = top.$f.clone(); } )* };
        }
        take!(name, icon, tint, tile, color, matches, run);
        for (k, v) in &top.extra {
            self.extra.insert(k.clone(), v.clone());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProgramsFile {
    pub shells: Vec<String>,
    pub interpreters: Vec<String>,
    /// File order.
    pub programs: Vec<(String, Program)>,
    pub extra: Map<String, Value>,
}

impl ProgramsFile {
    pub fn get(&self, key: &str) -> Option<&Program> {
        self.programs.iter().find(|(k, _)| k == key).map(|(_, p)| p)
    }

    /// `self` over `base`: programs merged field by field (new keys appended), lists unioned.
    pub fn merge_over(&self, base: &ProgramsFile) -> ProgramsFile {
        let mut out = base.clone();
        for s in &self.shells {
            if !out.shells.contains(s) {
                out.shells.push(s.clone());
            }
        }
        for s in &self.interpreters {
            if !out.interpreters.contains(s) {
                out.interpreters.push(s.clone());
            }
        }
        for (k, p) in &self.programs {
            match out.programs.iter_mut().find(|(bk, _)| bk == k) {
                Some((_, bp)) => bp.merge(p),
                None => out.programs.push((k.clone(), p.clone())),
            }
        }
        for (k, v) in &self.extra {
            out.extra.insert(k.clone(), v.clone());
        }
        out
    }
}

pub fn parse(file: &str, text: &str) -> ParseResult<ProgramsFile> {
    parse_doc(file, text, |ctx, doc| {
        let mut o = ctx.obj("programs.json", doc, "programs.json")?;
        let mut f = ProgramsFile::default();
        if let Some(j) = o.take("shells") {
            f.shells = ctx.str_list("shells", j).unwrap_or_default();
        }
        if let Some(j) = o.take("interpreters") {
            f.interpreters = ctx.str_list("interpreters", j).unwrap_or_default();
        }
        if let Some(j) = o.take("programs") {
            match j.members() {
                Some(ms) => {
                    for m in ms {
                        if let Some(p) = program(ctx, &m.key, &m.value) {
                            f.programs.retain(|(k, _)| *k != m.key);
                            f.programs.push((m.key.clone(), p));
                        }
                    }
                }
                None => ctx.expect("programs", j, "an object of programs"),
            }
        }
        f.extra = o.finish(ctx);
        Some(f)
    })
}

fn program(ctx: &mut Ctx, key: &str, j: &J) -> Option<Program> {
    let mut o = ctx.obj(key, j, "program")?;
    let p = Program {
        name: o.take("name").and_then(|v| ctx.str("name", v)),
        icon: o.take("icon").and_then(|v| ctx.str("icon", v)),
        tint: o.take("tint").and_then(|v| ctx.bool("tint", v)),
        tile: o.take("tile").and_then(|v| ctx.rgba("tile", v)),
        color: o.take("color").and_then(|v| ctx.rgba("color", v)),
        matches: o.take("match").and_then(|v| ctx.str_list("match", v)),
        run: o.take("run").and_then(|v| ctx.str_list("run", v)),
        extra: Map::new(),
    };
    let extra = o.finish(ctx);
    Some(Program { extra, ..p })
}
