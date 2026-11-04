//! Inputs the layout engine reads besides the parsed layout: the focused session's pane split tree
//! ([`PaneTree`], filled by h13 from mmux's model) and the saved clicks ([`LayoutState`], our own format under
//! `<home>/layouts/.state/<name>.json`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::formats::layout::{Align, Edge, Node, Size};
use crate::{Diag, Home};

// ------------------------------------------------------------------------------------------------ pane tree

/// Which way a split arranges its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    /// Side by side (mmux `Axis::H`).
    Row,
    /// Stacked top to bottom (mmux `Axis::V`).
    Column,
}

/// One node of a session's split tree. Mirrors mmux-model's `LayoutNode` (`Split{dir, ratios, children}` /
/// `Leaf{pane}`), with the pane as the id string `Slot::Pane.pane` carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaneNode {
    Leaf {
        pane: String,
    },
    Split {
        axis: SplitAxis,
        /// One per child; any positive scale (normalised here). Missing/non-positive entries count as equal shares.
        ratios: Vec<f32>,
        children: Vec<PaneNode>,
    },
}

impl PaneNode {
    pub fn leaf(pane: impl Into<String>) -> Self {
        PaneNode::Leaf { pane: pane.into() }
    }
    /// A split with equal ratios.
    pub fn split(axis: SplitAxis, children: Vec<PaneNode>) -> Self {
        let ratios = vec![1.0; children.len()];
        PaneNode::Split {
            axis,
            ratios,
            children,
        }
    }
    /// Pane ids, depth-first, left to right.
    pub fn leaves(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }
    fn collect<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            PaneNode::Leaf { pane } => out.push(pane),
            PaneNode::Split { children, .. } => children.iter().for_each(|c| c.collect(out)),
        }
    }
}

/// The focused session's panes, as a `{tab: "active"}` block lays them out (herdr: the shown tab's split tree).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaneTree {
    /// `None` = an empty tab (nothing to frame).
    pub root: Option<PaneNode>,
    /// The pane with the keyboard (gets the `focus` border; the others get the `veil`).
    pub focused: Option<String>,
    /// A zoomed pane fills the tab block alone.
    pub zoomed: Option<String>,
}

impl PaneTree {
    pub fn new(root: PaneNode, focused: Option<&str>) -> Self {
        PaneTree {
            root: Some(root),
            focused: focused.map(str::to_string),
            zoomed: None,
        }
    }
    pub fn single(pane: &str) -> Self {
        PaneTree::new(PaneNode::leaf(pane), Some(pane))
    }
    pub fn leaves(&self) -> Vec<&str> {
        self.root.as_ref().map(PaneNode::leaves).unwrap_or_default()
    }
}

// ------------------------------------------------------------------------------------------------ saved clicks

/// A floating block's saved spot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spot {
    pub edge: Edge,
    pub align: Align,
}

/// Clicks on a layout (sizes, shown/hidden, stack child, floating spots), persisted per layout at
/// `<home>/layouts/.state/<name>.json`. Our own format (herdr's is undocumented):
/// `{"version":1,"sizes":{"<key>":{"px":300}|{"weight":2}},"hidden":{"<key>":bool},"active":{"<stack>":"<child>"},
/// "floating":{"<id>":{"edge":"left","align":"start"}}}`. `<key>` = the node's `id`, else `@<path>`
/// (child indexes joined by `.`, root = `@`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LayoutState {
    #[serde(default = "state_version")]
    pub version: u32,
    #[serde(default)]
    pub sizes: BTreeMap<String, Size>,
    #[serde(default)]
    pub hidden: BTreeMap<String, bool>,
    #[serde(default)]
    pub active: BTreeMap<String, String>,
    #[serde(default)]
    pub floating: BTreeMap<String, Spot>,
}

fn state_version() -> u32 {
    LayoutState::VERSION
}

impl LayoutState {
    pub const VERSION: u32 = 1;

    pub fn path(home: &Home, name: &str) -> PathBuf {
        home.layouts_dir()
            .join(".state")
            .join(format!("{name}.json"))
    }

    /// Missing file = no clicks. A corrupt file = no clicks plus a warning (the file is left alone until the
    /// next save replaces it).
    pub fn load(home: &Home, name: &str) -> (LayoutState, Option<Diag>) {
        let path = Self::path(home, name);
        let file = format!("layouts/.state/{name}.json");
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<LayoutState>(&text) {
                Ok(mut s) => {
                    s.version = Self::VERSION;
                    (s, None)
                }
                Err(e) => (
                    LayoutState::fresh(),
                    Some(Diag::warn(
                        &file,
                        format!("saved layout clicks ignored: {e}"),
                    )),
                ),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (LayoutState::fresh(), None),
            Err(e) => (
                LayoutState::fresh(),
                Some(Diag::warn(
                    &file,
                    format!("cannot read saved layout clicks: {e}"),
                )),
            ),
        }
    }

    /// Atomic write (temp file + rename).
    pub fn save(&self, home: &Home, name: &str) -> io::Result<()> {
        let path = Self::path(home, name);
        let dir = path.parent().expect("state path has a parent");
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".{name}.json.tmp"));
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(&tmp, text + "\n")?;
        fs::rename(&tmp, &path)
    }

    pub fn fresh() -> LayoutState {
        LayoutState {
            version: Self::VERSION,
            ..LayoutState::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
            && self.hidden.is_empty()
            && self.active.is_empty()
            && self.floating.is_empty()
    }
}

/// The key a node's clicks are saved under: its `id`, else `@<path>`.
pub fn node_key(node: &Node, path: &[usize]) -> String {
    match &node.id {
        Some(id) => id.clone(),
        None => path_key(path),
    }
}

/// `@` + child indexes joined by `.` (root = `@`).
pub fn path_key(path: &[usize]) -> String {
    let parts: Vec<String> = path.iter().map(|i| i.to_string()).collect();
    format!("@{}", parts.join("."))
}

/// Node at a child-index path from `root`.
pub fn node_at<'a>(root: &'a Node, path: &[usize]) -> Option<&'a Node> {
    path.iter().try_fold(root, |n, &i| n.children.get(i))
}

/// Path of the node with this id (or `@path` key).
pub fn path_of(root: &Node, key: &str) -> Option<Vec<usize>> {
    fn go(n: &Node, key: &str, path: &mut Vec<usize>) -> bool {
        if n.id.as_deref() == Some(key) || (n.id.is_none() && path_key(path) == key) {
            return true;
        }
        for (i, c) in n.children.iter().enumerate() {
            path.push(i);
            if go(c, key, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    go(root, key, &mut path).then_some(path)
}
