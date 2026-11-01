//! Diff display rows (G8): aligned side-by-side rows from a hunk's unified lines.
//!
//! Context lines appear on both sides. A run of deletions followed by a run of
//! additions is paired row by row (del i ↔ add i); the longer run's tail is
//! one-sided (the other side is `None` = a blank filler cell), so both columns stay
//! aligned line for line.

use mmux_proto::model::{DiffLine, LineKind};
use serde::{Deserialize, Serialize};

/// One side of a split row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideCell {
    /// Line number on this side.
    pub no: Option<u32>,
    /// `ctx` | `add` | `del`
    pub kind: String,
    pub text: String,
}

/// One aligned row: `left` = old side, `right` = new side. `None` = filler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitRow {
    pub left: Option<SideCell>,
    pub right: Option<SideCell>,
}

fn cell(l: &DiffLine, kind: &str, no: Option<u32>) -> SideCell {
    SideCell { no, kind: kind.into(), text: l.text.trim_end_matches('\n').to_string() }
}

/// Side-by-side rows for one hunk.
pub fn split_rows(lines: &[DiffLine]) -> Vec<SplitRow> {
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            LineKind::Ctx => {
                let l = &lines[i];
                out.push(SplitRow { left: Some(cell(l, "ctx", l.old_no)), right: Some(cell(l, "ctx", l.new_no)) });
                i += 1;
            }
            _ => {
                let d0 = i;
                while i < lines.len() && lines[i].kind == LineKind::Del {
                    i += 1;
                }
                let a0 = i;
                while i < lines.len() && lines[i].kind == LineKind::Add {
                    i += 1;
                }
                let (dels, adds) = (&lines[d0..a0], &lines[a0..i]);
                for k in 0..dels.len().max(adds.len()) {
                    out.push(SplitRow {
                        left: dels.get(k).map(|l| cell(l, "del", l.old_no)),
                        right: adds.get(k).map(|l| cell(l, "add", l.new_no)),
                    });
                }
            }
        }
    }
    out
}

/// First line to open in the editor for a hunk: the first added line, else the
/// line after the first deletion, else `new_start`.
pub fn hunk_open_line(h: &mmux_proto::model::Hunk) -> u32 {
    let mut last_new = None;
    for l in &h.lines {
        match l.kind {
            LineKind::Add => return l.new_no.unwrap_or(h.new_start),
            LineKind::Del => return last_new.map(|n: u32| n + 1).unwrap_or(h.new_start).max(1),
            LineKind::Ctx => last_new = l.new_no,
        }
    }
    h.new_start.max(1)
}
