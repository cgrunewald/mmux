//! Palette ranking (§13 "Palette and prefix together", K4): fuzzy matching over
//! commands, panes and worktrees; every command shows its binding; typing a key
//! sequence shows what it does; recent and frequent commands come first.
//!
//! The matcher is our own small subsequence scorer (nucleo is MPL-2.0, which
//! THIRD_PARTY.md rules out).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::layout::PaneRef;

/// Subsequence fuzzy score. `None` = no match. Higher is better.
/// Bonuses: prefix match, word-start matches, consecutive runs; penalty for gaps.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.chars().collect();
    let tl: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    if tl.len() != t.len() {
        // non-1:1 lowercase mapping; fall back to plain compare
        return text.to_lowercase().contains(&query.to_lowercase()).then_some(1);
    }
    let mut score: i64 = 0;
    let mut qi = 0;
    let mut last: Option<usize> = None;
    let mut first = None;
    for (i, &c) in tl.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            let word_start = i == 0 || !t[i - 1].is_alphanumeric() || (t[i].is_uppercase() && t[i - 1].is_lowercase());
            score += 10;
            if word_start {
                score += 8;
            }
            if let Some(l) = last {
                if l + 1 == i {
                    score += 6;
                } else {
                    score -= (i - l - 1).min(10) as i64;
                }
            }
            if first.is_none() {
                first = Some(i);
            }
            last = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    if first == Some(0) {
        score += 12;
    }
    // exact substring bonus
    let ql: String = q.iter().collect();
    if tl.iter().collect::<String>().contains(&ql) {
        score += 15;
    }
    score -= (t.len() as i64) / 8;
    Some(score)
}

/// Usage history for recents/frequency ranking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    /// command string → (count, last-use sequence number)
    pub entries: BTreeMap<String, (u32, u64)>,
    pub seq: u64,
}

impl History {
    pub fn record(&mut self, key: &str) {
        self.seq += 1;
        let e = self.entries.entry(key.to_string()).or_insert((0, 0));
        e.0 += 1;
        e.1 = self.seq;
    }
    /// Bonus combining frequency and recency.
    pub fn bonus(&self, key: &str) -> i64 {
        match self.entries.get(key) {
            None => 0,
            Some((count, last)) => {
                let freq = (*count).min(20) as i64 * 4;
                let age = self.seq.saturating_sub(*last) as i64;
                let rec = (40 - age * 4).max(0);
                freq + rec
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaletteAction {
    /// Run command strings (one chain).
    Run { commands: Vec<String> },
    FocusPane { pane: PaneRef },
    /// Open a session in that worktree.
    Worktree { host: String, path: String },
    /// Ask for a machine, then run `command --host <name>` (`Split right on…`).
    ChooseHost { command: String },
}

impl Default for PaletteAction {
    fn default() -> Self {
        PaletteAction::Run { commands: vec![] }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    KeyLookup,
    #[default]
    Command,
    Pane,
    Worktree,
    /// GH #29: a session's sidebar row (`session open <name>`).
    Session,
    /// GH #29: an app panel's sidebar row, its own or nested under its session's (`session open web/<pane>`).
    Web,
}

/// Candidate before ranking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub kind: ItemKind,
    pub title: String,
    pub subtitle: String,
    /// Binding display (`⌃S h`, `⌃S r then h`).
    pub binding: Option<String>,
    /// Host name for machine colouring.
    pub host: Option<String>,
    pub action: PaletteAction,
    /// History key (command string), if any.
    pub history_key: Option<String>,
    /// Row icon (`⫿` split right, `⊟` split down, …); empty = none (panes draw a machine dot).
    #[serde(default)]
    pub icon: String,
    /// Extra text matched but not shown (the raw command, `split right`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search: String,
    /// GH #29: session / panel rows: the workspace chip (index and colour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_color: Option<crate::theme::Color>,
    /// GH #29: session rows: the agents badge (`◆1 ●2`), as the sidebar row has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<crate::agents::AgentBadge>,
    /// GH #29: session / panel rows: the key of the sidebar row the item belongs to (a nested panel: its
    /// session's), for the switcher's order and first selection. Not shown.
    #[serde(skip)]
    pub row: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaletteItem {
    #[serde(flatten)]
    pub c: Candidate,
    pub score: i64,
}

/// Rank candidates for a query. Empty query: recents/frequency first, then input order.
pub fn rank(query: &str, cands: Vec<Candidate>, hist: &History, limit: usize) -> Vec<PaletteItem> {
    let mut v: Vec<(usize, PaletteItem)> = cands
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let hb = c.history_key.as_deref().map(|k| hist.bonus(k)).unwrap_or(0);
            if c.kind == ItemKind::KeyLookup {
                return Some((i, PaletteItem { c, score: i64::MAX / 2 }));
            }
            let s = if query.trim().is_empty() {
                Some(0)
            } else {
                [(&c.title, 0), (&c.subtitle, 5), (&c.search, 8)]
                    .into_iter()
                    .filter(|(t, _)| strong_match(query, t))
                    .filter_map(|(t, pen)| fuzzy_score(query, t).map(|s| s - pen))
                    .max()
            }?;
            Some((i, PaletteItem { c, score: s + hb }))
        })
        .collect();
    v.sort_by(|a, b| b.1.score.cmp(&a.1.score).then(a.0.cmp(&b.0)));
    v.into_iter().take(limit).map(|x| x.1).collect()
}

/// Palette-quality match: the query (spaces ignored) is a substring of `text`, or
/// its letters hit word starts in order (`sr` → **S**plit **r**ight). Plain scattered
/// subsequences (`spl` in "Focus **p**ane at**l**as") don't count (UX-1 C7).
pub fn strong_match(query: &str, text: &str) -> bool {
    let q: String = query.chars().filter(|c| !c.is_whitespace()).flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return true;
    }
    let tl = text.to_lowercase();
    if tl.contains(&q) || tl.contains(&query.trim().to_lowercase()) {
        return true;
    }
    let t: Vec<char> = text.chars().collect();
    let starts: Vec<char> = (0..t.len())
        .filter(|&i| t[i].is_alphanumeric() && (i == 0 || !t[i - 1].is_alphanumeric() || (t[i].is_uppercase() && t[i - 1].is_lowercase())))
        .flat_map(|i| t[i].to_lowercase())
        .collect();
    let mut it = starts.iter();
    q.chars().all(|c| it.any(|s| *s == c))
}

/// Group ranked items by kind (each section once, sections ordered by their best
/// item; rank order kept inside a section). Key lookups always lead.
pub fn group_by_kind(items: Vec<PaletteItem>) -> Vec<PaletteItem> {
    let mut order: Vec<ItemKind> = Vec::new();
    for it in &items {
        if !order.contains(&it.c.kind) {
            order.push(it.c.kind);
        }
    }
    if let Some(i) = order.iter().position(|k| *k == ItemKind::KeyLookup) {
        let k = order.remove(i);
        order.insert(0, k);
    }
    let mut out = Vec::with_capacity(items.len());
    for k in order {
        out.extend(items.iter().filter(|it| it.c.kind == k).cloned());
    }
    out
}

impl ItemKind {
    /// Section label in the palette.
    pub fn section(self) -> &'static str {
        match self {
            ItemKind::KeyLookup => "Key",
            ItemKind::Command => "Commands",
            ItemKind::Pane => "Panes",
            ItemKind::Worktree => "Worktrees",
            ItemKind::Session => "Sessions",
            ItemKind::Web => "Panels",
        }
    }
}

/// Char indices of `text` matched by `query` (same greedy subsequence the scorer uses).
pub fn match_positions(query: &str, text: &str) -> Vec<usize> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(|c| c.to_lowercase()).collect();
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    let lower = text.to_lowercase();
    // prefer a contiguous substring match
    let ql: String = q.iter().collect();
    if let Some(b) = lower.find(&ql) {
        if lower.len() == text.len() {
            let start = lower[..b].chars().count();
            return (start..start + q.len()).collect();
        }
    }
    let mut qi = 0;
    for (i, c) in text.chars().enumerate() {
        if qi < q.len() && c.to_lowercase().next() == Some(q[qi]) {
            out.push(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        out.clear();
    }
    out
}
