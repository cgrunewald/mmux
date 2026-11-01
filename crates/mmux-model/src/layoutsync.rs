//! Y4: session-scoped layout sync through the daemon's `layout.get/put` blob.
//!
//! A tab is *session-scoped* when every pane in it lives on one host and belongs to
//! one daemon session. Its split tree is stored in that session's layout blob so
//! another app (or this one after a reinstall) attaching the session gets the same
//! arrangement. Conflicts are last-write-wins on `(updated_ms, writer)`.
//!
//! Blob = JSON [`SessionLayout`]. Pane leaves store daemon pane ids only (host ids
//! are app-local), so [`SessionLayout::to_node`] rebinds them to a host.

use std::cmp::Ordering;

use mmux_proto::ids::{HostId, PaneId};
use serde::{Deserialize, Serialize};

use crate::layout::{Axis, LayoutNode, PaneRef};

pub const BLOB_VERSION: u32 = 1;

/// Host-independent layout tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SyncNode {
    Split { dir: Axis, ratios: Vec<f64>, children: Vec<SyncNode>, #[serde(default)] accordion: bool },
    Leaf { pane: PaneId },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionLayout {
    pub v: u32,
    /// Wall-clock ms of the write (LWW key).
    pub updated_ms: u64,
    /// Writer id (app instance), the LWW tiebreak.
    pub writer: String,
    /// Tab name.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub focused: Option<PaneId>,
    pub root: SyncNode,
}

impl SyncNode {
    pub fn from_node(n: &LayoutNode) -> SyncNode {
        match n {
            LayoutNode::Leaf { pane } => SyncNode::Leaf { pane: pane.pane_id },
            LayoutNode::Split { dir, ratios, children, accordion } => {
                SyncNode::Split { dir: *dir, ratios: ratios.clone(), children: children.iter().map(SyncNode::from_node).collect(), accordion: *accordion }
            }
        }
    }

    /// Rebind to `host`, dropping panes not in `alive` (None = keep all). Returns None
    /// when nothing is left.
    pub fn to_node(&self, host: HostId, alive: Option<&[PaneId]>) -> Option<LayoutNode> {
        match self {
            SyncNode::Leaf { pane } => {
                if alive.is_some_and(|a| !a.contains(pane)) {
                    return None;
                }
                Some(LayoutNode::Leaf { pane: PaneRef::new(host, *pane) })
            }
            SyncNode::Split { dir, ratios, children, accordion } => {
                let mut kept = Vec::new();
                let mut r = Vec::new();
                for (i, c) in children.iter().enumerate() {
                    if let Some(n) = c.to_node(host, alive) {
                        kept.push(n);
                        r.push(ratios.get(i).copied().unwrap_or(1.0));
                    }
                }
                match kept.len() {
                    0 => None,
                    1 => kept.pop(),
                    _ => {
                        let sum: f64 = r.iter().sum();
                        let ratios = if sum > 0.0 { r.iter().map(|x| x / sum).collect() } else { vec![1.0 / kept.len() as f64; kept.len()] };
                        Some(LayoutNode::Split { dir: *dir, ratios, children: kept, accordion: *accordion })
                    }
                }
            }
        }
    }

    pub fn panes(&self) -> Vec<PaneId> {
        match self {
            SyncNode::Leaf { pane } => vec![*pane],
            SyncNode::Split { children, .. } => children.iter().flat_map(|c| c.panes()).collect(),
        }
    }
}

impl SessionLayout {
    pub fn new(node: &LayoutNode, name: &str, focused: Option<PaneId>, updated_ms: u64, writer: &str) -> Self {
        SessionLayout { v: BLOB_VERSION, updated_ms, writer: writer.into(), name: name.into(), focused, root: SyncNode::from_node(node) }
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// None for an empty / foreign / newer-version blob.
    pub fn decode(b: &[u8]) -> Option<SessionLayout> {
        let l: SessionLayout = serde_json::from_slice(b).ok()?;
        (l.v <= BLOB_VERSION).then_some(l)
    }

    /// Same arrangement (ignores timestamps/writer).
    pub fn same_shape(&self, o: &SessionLayout) -> bool {
        self.root == o.root && self.name == o.name
    }
}

/// LWW order: later `updated_ms` wins; ties → greater writer id.
pub fn lww_cmp(a: &SessionLayout, b: &SessionLayout) -> Ordering {
    a.updated_ms.cmp(&b.updated_ms).then_with(|| a.writer.cmp(&b.writer))
}

/// Which layout to keep: `true` = adopt `remote`.
pub fn adopt_remote(local: Option<&SessionLayout>, remote: Option<&SessionLayout>) -> bool {
    match (local, remote) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(l), Some(r)) => lww_cmp(r, l) == Ordering::Greater && !r.same_shape(l),
    }
}
