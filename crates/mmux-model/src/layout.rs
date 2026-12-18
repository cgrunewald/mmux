//! Split-tree layout and geometry (§4 LayoutNode, §11 Layout).
//!
//! `Axis::H` = children side by side (left→right, made by `split right`);
//! `Axis::V` = children stacked (top→bottom, made by `split down`).
//! Rects are computed in terminal cells for a tab area, then mapped to points.

use std::fmt;

use mmux_proto::ids::{HostId, PaneId};
use serde::{Deserialize, Serialize};

/// Minimum pane size in cells (cols, rows). M1: big enough to stay usable (a prompt and
/// a couple of lines under the header); a split that can't fit is refused.
pub const MIN_COLS: i32 = 12;
pub const MIN_ROWS: i32 = 4; // header + ~2 terminal rows

/// Web panes: the reserved host of a layout leaf that is a fleet-app web panel (`app:<app>/<panel>`),
/// not a terminal. A web pane is an ordinary `Leaf { pane }` whose `PaneRef` is `(WEB_HOST, <fresh id>)`, so
/// split / move / swap / zoom / resize / close / focus navigation treat it like any pane and the saved
/// layout JSON keeps its shape (old layouts load unchanged; older readers see one more leaf). Which panel a
/// web pane shows lives next to the layout (`AppState::web_panes`, persisted with the workspaces). No daemon
/// ever has this host: web panes are Mac-local and are never synced to a session layout (docs/apps.md §8).
pub const WEB_HOST: HostId = HostId::from_u128(0x7EB);

/// A pane anywhere: `(host_id, pane_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PaneRef {
    pub host_id: HostId,
    pub pane_id: PaneId,
}

impl PaneRef {
    pub fn new(host_id: HostId, pane_id: PaneId) -> Self {
        PaneRef { host_id, pane_id }
    }
    /// A fresh web pane leaf (see [`WEB_HOST`]).
    pub fn new_web() -> Self {
        PaneRef { host_id: WEB_HOST, pane_id: PaneId::new() }
    }
    /// This leaf is a web pane, not a terminal.
    pub fn is_web(&self) -> bool {
        self.host_id == WEB_HOST
    }
}

impl fmt::Display for PaneRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host_id, self.pane_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    H,
    V,
}

impl Axis {
    pub fn other(self) -> Axis {
        match self {
            Axis::H => Axis::V,
            Axis::V => Axis::H,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    Left,
    Down,
    Up,
    Right,
}

impl Dir {
    pub fn axis(self) -> Axis {
        match self {
            Dir::Left | Dir::Right => Axis::H,
            Dir::Up | Dir::Down => Axis::V,
        }
    }
    /// Towards larger coordinates.
    pub fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }
    pub fn parse(s: &str) -> Option<Dir> {
        Some(match s {
            "left" | "h" => Dir::Left,
            "down" | "j" => Dir::Down,
            "up" | "k" => Dir::Up,
            "right" | "l" => Dir::Right,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Dir::Left => "left",
            Dir::Down => "down",
            Dir::Up => "up",
            Dir::Right => "right",
        }
    }
}

/// Integer cell rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn area(&self) -> i64 {
        self.w as i64 * self.h as i64
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    fn len(&self, a: Axis) -> i32 {
        match a {
            Axis::H => self.w,
            Axis::V => self.h,
        }
    }
    fn start(&self, a: Axis) -> i32 {
        match a {
            Axis::H => self.x,
            Axis::V => self.y,
        }
    }
}

/// Point rect (Swift coordinates: points from the window's top-left).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn area(&self) -> f64 {
        self.w * self.h
    }
}

/// Geometry for converting cells → points inside a region of the window.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CellGeom {
    /// Region origin and size in points.
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    pub cell_w: f64,
    pub cell_h: f64,
}

impl CellGeom {
    /// Cell grid that fits the region.
    pub fn grid(&self) -> Rect {
        let cols = if self.cell_w > 0.0 { (self.width / self.cell_w).floor() as i32 } else { 0 };
        let rows = if self.cell_h > 0.0 { (self.height / self.cell_h).floor() as i32 } else { 0 };
        Rect::new(0, 0, cols.max(0), rows.max(0))
    }
    /// Cell rect → point rect; rects touching the grid's right/bottom edge are stretched
    /// to the region edge so the point rects tile the region exactly.
    pub fn to_points(&self, r: Rect) -> RectF {
        let g = self.grid();
        let x = self.origin_x + r.x as f64 * self.cell_w;
        let y = self.origin_y + r.y as f64 * self.cell_h;
        let mut w = r.w as f64 * self.cell_w;
        let mut h = r.h as f64 * self.cell_h;
        if r.right() >= g.right() {
            w = self.origin_x + self.width - x;
        }
        if r.bottom() >= g.bottom() {
            h = self.origin_y + self.height - y;
        }
        RectF { x, y, w, h }
    }
    /// Point → cell coordinate (clamped to the grid).
    pub fn to_cell(&self, x: f64, y: f64) -> (i32, i32) {
        let g = self.grid();
        let cx = if self.cell_w > 0.0 { ((x - self.origin_x) / self.cell_w).round() as i32 } else { 0 };
        let cy = if self.cell_h > 0.0 { ((y - self.origin_y) / self.cell_h).round() as i32 } else { 0 };
        (cx.clamp(0, g.w), cy.clamp(0, g.h))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutNode {
    Split {
        dir: Axis,
        ratios: Vec<f64>,
        children: Vec<LayoutNode>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        accordion: bool,
    },
    Leaf {
        pane: PaneRef,
    },
}

/// Where to put a new pane relative to a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    Right,
    Down,
    Left,
    Up,
}

impl SplitDir {
    pub fn axis(self) -> Axis {
        match self {
            SplitDir::Right | SplitDir::Left => Axis::H,
            SplitDir::Down | SplitDir::Up => Axis::V,
        }
    }
    pub fn after(self) -> bool {
        matches!(self, SplitDir::Right | SplitDir::Down)
    }
}

/// Largest-remainder distribution of `total` cells by `ratios`, honouring `mins`
/// when `total >= sum(mins)`.
pub fn distribute(total: i32, ratios: &[f64], mins: &[i32]) -> Vec<i32> {
    let n = ratios.len();
    if n == 0 {
        return vec![];
    }
    let total = total.max(0);
    let rs: Vec<f64> = ratios.iter().map(|r| if r.is_finite() && *r > 0.0 { *r } else { 0.0 }).collect();
    let sum: f64 = rs.iter().sum();
    let rs: Vec<f64> = if sum <= 0.0 { vec![1.0 / n as f64; n] } else { rs.iter().map(|r| r / sum).collect() };
    let ideal: Vec<f64> = rs.iter().map(|r| r * total as f64).collect();
    let mut sizes: Vec<i32> = ideal.iter().map(|v| (v + 1e-9).floor() as i32).collect();
    let mut rem = total - sizes.iter().sum::<i32>();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let fa = ideal[a] - ideal[a].floor();
        let fb = ideal[b] - ideal[b].floor();
        fb.partial_cmp(&fa).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(&b))
    });
    let mut k = 0;
    while rem > 0 {
        sizes[order[k % n]] += 1;
        rem -= 1;
        k += 1;
    }
    while rem < 0 {
        // shouldn't happen, but stay exact
        let i = (0..n).max_by_key(|&i| sizes[i]).unwrap_or(0);
        sizes[i] -= 1;
        rem += 1;
    }
    let need: i32 = mins.iter().take(n).sum();
    if need <= total {
        while let Some(lo) = (0..n).find(|&i| sizes[i] < mins.get(i).copied().unwrap_or(0)) {
            // take one from the child with the most slack
            let donor = (0..n).filter(|&i| sizes[i] > mins.get(i).copied().unwrap_or(0)).max_by_key(|&i| sizes[i] - mins[i]);
            match donor {
                Some(d) => {
                    sizes[d] -= 1;
                    sizes[lo] += 1;
                }
                None => break,
            }
        }
    }
    sizes
}

fn normalize_ratios(r: &mut [f64]) {
    let n = r.len();
    if n == 0 {
        return;
    }
    for x in r.iter_mut() {
        if !x.is_finite() || *x <= 0.0 {
            *x = 0.0;
        }
    }
    let s: f64 = r.iter().sum();
    if s <= 0.0 {
        r.iter_mut().for_each(|x| *x = 1.0 / n as f64);
    } else {
        r.iter_mut().for_each(|x| *x /= s);
    }
}

impl LayoutNode {
    pub fn leaf(p: PaneRef) -> Self {
        LayoutNode::Leaf { pane: p }
    }

    pub fn split(dir: Axis, children: Vec<LayoutNode>) -> Self {
        let n = children.len().max(1);
        LayoutNode::Split { dir, ratios: vec![1.0 / n as f64; children.len()], children, accordion: false }
    }

    /// Leaves in visual (DFS) order.
    pub fn leaves(&self) -> Vec<PaneRef> {
        let mut v = Vec::new();
        self.collect(&mut v);
        v
    }
    fn collect(&self, v: &mut Vec<PaneRef>) {
        match self {
            LayoutNode::Leaf { pane } => v.push(*pane),
            LayoutNode::Split { children, .. } => children.iter().for_each(|c| c.collect(v)),
        }
    }

    pub fn contains(&self, p: PaneRef) -> bool {
        self.path_to(p).is_some()
    }

    /// The tree without its web pane leaves (terminal-only consumers: herdr layouts, session sync);
    /// None when nothing but web panes is left.
    pub fn without_web(&self) -> Option<LayoutNode> {
        let mut n = self.clone();
        for p in self.leaves().into_iter().filter(|p| p.is_web()) {
            n.remove(p)?;
        }
        Some(n)
    }

    pub fn first_leaf(&self) -> PaneRef {
        match self {
            LayoutNode::Leaf { pane } => *pane,
            LayoutNode::Split { children, .. } => children[0].first_leaf(),
        }
    }

    /// Child-index path to a leaf.
    pub fn path_to(&self, p: PaneRef) -> Option<Vec<usize>> {
        match self {
            LayoutNode::Leaf { pane } => (*pane == p).then(Vec::new),
            LayoutNode::Split { children, .. } => children.iter().enumerate().find_map(|(i, c)| {
                c.path_to(p).map(|mut v| {
                    v.insert(0, i);
                    v
                })
            }),
        }
    }

    pub fn node_at(&self, path: &[usize]) -> Option<&LayoutNode> {
        let mut n = self;
        for &i in path {
            match n {
                LayoutNode::Split { children, .. } => n = children.get(i)?,
                LayoutNode::Leaf { .. } => return None,
            }
        }
        Some(n)
    }

    pub fn node_at_mut(&mut self, path: &[usize]) -> Option<&mut LayoutNode> {
        let mut n = self;
        for &i in path {
            match n {
                LayoutNode::Split { children, .. } => n = children.get_mut(i)?,
                LayoutNode::Leaf { .. } => return None,
            }
        }
        Some(n)
    }

    /// Minimum (cols, rows) this subtree needs.
    pub fn min_size(&self) -> (i32, i32) {
        match self {
            LayoutNode::Leaf { .. } => (MIN_COLS, MIN_ROWS),
            LayoutNode::Split { dir, children, .. } => {
                let ms: Vec<(i32, i32)> = children.iter().map(|c| c.min_size()).collect();
                match dir {
                    Axis::H => (ms.iter().map(|m| m.0).sum(), ms.iter().map(|m| m.1).max().unwrap_or(0)),
                    Axis::V => (ms.iter().map(|m| m.0).max().unwrap_or(0), ms.iter().map(|m| m.1).sum()),
                }
            }
        }
    }

    fn min_along(&self, a: Axis) -> i32 {
        let (w, h) = self.min_size();
        match a {
            Axis::H => w,
            Axis::V => h,
        }
    }

    /// Child sizes (along the split axis) for a split node occupying `r`.
    fn child_sizes(&self, r: Rect, focus: Option<PaneRef>) -> Vec<i32> {
        match self {
            LayoutNode::Leaf { .. } => vec![],
            LayoutNode::Split { dir, ratios, children, accordion } => {
                let total = r.len(*dir);
                let mins: Vec<i32> = children.iter().map(|c| c.min_along(*dir)).collect();
                if *accordion && children.len() > 1 {
                    let fi = focus.and_then(|f| children.iter().position(|c| c.contains(f))).unwrap_or(0);
                    let mut s = mins.clone();
                    let used: i32 = s.iter().sum();
                    s[fi] += (total - used).max(0);
                    if total >= used {
                        return s;
                    }
                }
                distribute(total, ratios, &mins)
            }
        }
    }

    fn child_rects(&self, r: Rect, focus: Option<PaneRef>) -> Vec<Rect> {
        let LayoutNode::Split { dir, .. } = self else { return vec![] };
        let sizes = self.child_sizes(r, focus);
        let mut off = r.start(*dir);
        sizes
            .iter()
            .map(|&s| {
                let cr = match dir {
                    Axis::H => Rect::new(off, r.y, s, r.h),
                    Axis::V => Rect::new(r.x, off, r.w, s),
                };
                off += s;
                cr
            })
            .collect()
    }

    /// Cell rects for every leaf inside `area`.
    pub fn rects(&self, area: Rect) -> Vec<(PaneRef, Rect)> {
        self.rects_focus(area, None)
    }

    /// Like [`rects`](Self::rects) but accordion splits expand the child holding `focus`.
    pub fn rects_focus(&self, area: Rect, focus: Option<PaneRef>) -> Vec<(PaneRef, Rect)> {
        let mut out = Vec::new();
        self.rects_into(area, focus, &mut out);
        out
    }
    fn rects_into(&self, r: Rect, focus: Option<PaneRef>, out: &mut Vec<(PaneRef, Rect)>) {
        match self {
            LayoutNode::Leaf { pane } => out.push((*pane, r)),
            LayoutNode::Split { children, .. } => {
                for (c, cr) in children.iter().zip(self.child_rects(r, focus)) {
                    c.rects_into(cr, focus, out);
                }
            }
        }
    }

    /// Rect of the node at `path`.
    pub fn rect_of(&self, area: Rect, path: &[usize]) -> Option<Rect> {
        let mut n = self;
        let mut r = area;
        for &i in path {
            let rs = n.child_rects(r, None);
            r = *rs.get(i)?;
            n = n.node_at(&[i])?;
        }
        Some(r)
    }

    /// Splitter handles: (split path, boundary index, axis, cell position of the boundary, span rect).
    pub fn handles(&self, area: Rect) -> Vec<SplitHandle> {
        let mut out = Vec::new();
        self.handles_into(area, &mut vec![], &mut out);
        out
    }
    fn handles_into(&self, r: Rect, path: &mut Vec<usize>, out: &mut Vec<SplitHandle>) {
        if let LayoutNode::Split { dir, children, .. } = self {
            let rs = self.child_rects(r, None);
            for (b, cr) in rs.iter().enumerate().take(children.len().saturating_sub(1)) {
                let pos = match dir {
                    Axis::H => cr.right(),
                    Axis::V => cr.bottom(),
                };
                out.push(SplitHandle { path: path.clone(), boundary: b, axis: *dir, pos, span: r });
            }
            for (i, (c, cr)) in children.iter().zip(rs).enumerate() {
                path.push(i);
                c.handles_into(cr, path, out);
                path.pop();
            }
        }
    }

    // ------------------------------------------------------------ mutation

    /// Collapse single-child splits, flatten same-axis nesting, fix ratios.
    pub fn normalize(&mut self) {
        if let LayoutNode::Split { dir, ratios, children, accordion } = self {
            for c in children.iter_mut() {
                c.normalize();
            }
            if ratios.len() != children.len() {
                *ratios = vec![1.0; children.len()];
            }
            normalize_ratios(ratios);
            // flatten same-axis children (not accordion ones)
            let mut nc = Vec::with_capacity(children.len());
            let mut nr = Vec::with_capacity(children.len());
            for (c, r) in std::mem::take(children).into_iter().zip(ratios.iter().copied()) {
                match c {
                    LayoutNode::Split { dir: d, ratios: cr, children: cc, accordion: ca } if d == *dir && !ca && !*accordion => {
                        for (g, gr) in cc.into_iter().zip(cr) {
                            nc.push(g);
                            nr.push(r * gr);
                        }
                    }
                    c => {
                        nc.push(c);
                        nr.push(r);
                    }
                }
            }
            normalize_ratios(&mut nr);
            *children = nc;
            *ratios = nr;
            if children.len() == 1 {
                let only = children.pop().expect("one child");
                *self = only;
            }
        }
    }

    /// The pane with the most room (largest share of the tab's area; the first on a tie): where something new
    /// goes beside without squeezing it (`agents attach --split`).
    pub fn roomiest(&self) -> PaneRef {
        // a nominal 1600×900 area: only the shares matter (ratios), not the window's size
        let rs = self.rects(Rect::new(0, 0, 1600, 900));
        rs.iter().fold(None::<(PaneRef, i64)>, |best, (p, r)| match best {
            Some((_, a)) if a >= r.area() => best,
            _ => Some((*p, r.area())),
        })
        .map_or_else(|| self.first_leaf(), |(p, _)| p)
    }

    /// Insert `new` next to `target`. Returns false if target isn't in the tree.
    pub fn split_pane(&mut self, target: PaneRef, new: PaneRef, sd: SplitDir) -> bool { self.split_with(target, LayoutNode::leaf(new), sd) }

    /// Insert the subtree `new` next to `target` (`agents attach --split`: an agent session's whole
    /// layout beside the pane that asked). Returns false if target isn't in the tree.
    pub fn split_with(&mut self, target: PaneRef, new: LayoutNode, sd: SplitDir) -> bool {
        let Some(path) = self.path_to(target) else { return false };
        let axis = sd.axis();
        if let Some((&idx, parent_path)) = path.split_last() {
            if let Some(LayoutNode::Split { dir, ratios, children, .. }) = self.node_at_mut(parent_path) {
                if *dir == axis {
                    let half = ratios[idx] / 2.0;
                    ratios[idx] = half;
                    let at = if sd.after() { idx + 1 } else { idx };
                    ratios.insert(at, half);
                    children.insert(at, new);
                    return true;
                }
            }
        }
        let node = self.node_at_mut(&path).expect("path valid");
        let old = std::mem::replace(node, new.clone());
        let kids = if sd.after() { vec![old, new] } else { vec![new, old] };
        *node = LayoutNode::split(axis, kids);
        true
    }

    /// Remove a leaf. Returns `None` if the tree became empty (the removed pane was the root),
    /// otherwise `Some(found)`.
    pub fn remove(&mut self, p: PaneRef) -> Option<bool> {
        let Some(path) = self.path_to(p) else { return Some(false) };
        let (&idx, parent_path) = path.split_last()?;
        if let Some(LayoutNode::Split { ratios, children, .. }) = self.node_at_mut(parent_path) {
            children.remove(idx);
            ratios.remove(idx);
            normalize_ratios(ratios);
        }
        self.normalize();
        Some(true)
    }

    /// Swap two leaves' panes.
    pub fn swap_panes(&mut self, a: PaneRef, b: PaneRef) -> bool {
        let (Some(pa), Some(pb)) = (self.path_to(a), self.path_to(b)) else { return false };
        if let Some(LayoutNode::Leaf { pane }) = self.node_at_mut(&pa) {
            *pane = b;
        }
        if let Some(LayoutNode::Leaf { pane }) = self.node_at_mut(&pb) {
            *pane = a;
        }
        true
    }

    /// Geometric neighbour of `from` in direction `dir`. Among touching candidates that
    /// overlap on the perpendicular axis, prefer the most recently used (`mru`, most recent
    /// first), then the largest overlap, then top/left-most.
    pub fn neighbor(&self, area: Rect, from: PaneRef, dir: Dir, mru: &[PaneRef]) -> Option<PaneRef> {
        let rects = self.rects(area);
        neighbor_in(&rects, from, dir, mru)
    }

    /// aerospace-style `move <dir>`.
    pub fn move_pane(&mut self, p: PaneRef, d: Dir) -> bool {
        let Some(path) = self.path_to(p) else { return false };
        let Some((&idx, parent_path)) = path.split_last() else { return false };
        let axis = d.axis();
        let parent_path = parent_path.to_vec();
        // 1. same-axis parent with a sibling in that direction
        if let Some(LayoutNode::Split { dir, ratios, children, .. }) = self.node_at_mut(&parent_path) {
            if *dir == axis {
                let j = if d.forward() { idx + 1 } else { idx.wrapping_sub(1) };
                if j < children.len() {
                    if matches!(children[j], LayoutNode::Leaf { .. }) {
                        children.swap(idx, j);
                        ratios.swap(idx, j);
                        return true;
                    }
                    // move into the sibling container
                    let leaf = children.remove(idx);
                    let r = ratios.remove(idx);
                    let j = if d.forward() { j - 1 } else { j };
                    ratios[j] += r;
                    if let LayoutNode::Split { dir: sd, ratios: sr, children: sc, .. } = &mut children[j] {
                        let n = sc.len() as f64;
                        sr.iter_mut().for_each(|x| *x *= n / (n + 1.0));
                        let at = if *sd == axis && !d.forward() { sc.len() } else if *sd == axis { 0 } else { sc.len() };
                        sc.insert(at, leaf);
                        sr.insert(at, 1.0 / (n + 1.0));
                    }
                    self.normalize();
                    return true;
                }
            }
        }
        // 2. escape to the nearest ancestor with this axis
        let mut anc: Option<(Vec<usize>, usize)> = None;
        for depth in (0..parent_path.len()).rev() {
            if let Some(LayoutNode::Split { dir, .. }) = self.node_at(&path[..depth]) {
                if *dir == axis {
                    anc = Some((path[..depth].to_vec(), path[depth]));
                    break;
                }
            }
        }
        let parent_is_same_axis = matches!(self.node_at(&parent_path), Some(LayoutNode::Split { dir, .. }) if *dir == axis);
        match anc {
            Some((apath, k)) => {
                // remove leaf from its parent
                self.remove_at(&path);
                // ancestor path is unchanged by removing a deeper leaf unless the parent collapsed
                // into the ancestor's child slot, which keeps index k valid.
                if let Some(LayoutNode::Split { ratios, children, .. }) = self.node_at_mut(&apath) {
                    let n = children.len() as f64;
                    ratios.iter_mut().for_each(|x| *x *= n / (n + 1.0));
                    let at = if d.forward() { k + 1 } else { k };
                    children.insert(at, LayoutNode::leaf(p));
                    ratios.insert(at, 1.0 / (n + 1.0));
                }
                self.normalize();
                true
            }
            None => {
                if parent_is_same_axis && parent_path.is_empty() {
                    return false; // already at the edge of the root
                }
                self.remove_at(&path);
                let rest = std::mem::replace(self, LayoutNode::leaf(p));
                let kids = if d.forward() { vec![rest, LayoutNode::leaf(p)] } else { vec![LayoutNode::leaf(p), rest] };
                *self = LayoutNode::split(axis, kids);
                self.normalize();
                true
            }
        }
    }

    /// Remove the node at `path` without normalising (parent keeps ≥1 child or is left empty).
    fn remove_at(&mut self, path: &[usize]) {
        let Some((&idx, pp)) = path.split_last() else { return };
        if let Some(LayoutNode::Split { ratios, children, .. }) = self.node_at_mut(pp) {
            children.remove(idx);
            ratios.remove(idx);
            normalize_ratios(ratios);
            if children.len() == 1 {
                let only = children.pop().expect("one");
                ratios.clear();
                *self.node_at_mut(pp).expect("pp") = only;
            }
        }
    }

    /// aerospace-style `join-with <dir>`: put the pane and the nearest node in `dir`
    /// under a new container with the perpendicular orientation.
    pub fn join_with(&mut self, area: Rect, p: PaneRef, d: Dir) -> bool {
        let Some(path) = self.path_to(p) else { return false };
        let Some((&idx, parent_path)) = path.split_last() else { return false };
        let axis = d.axis();
        if let Some(LayoutNode::Split { dir, ratios, children, .. }) = self.node_at_mut(parent_path) {
            if *dir == axis {
                let j = if d.forward() { idx + 1 } else { idx.wrapping_sub(1) };
                if j < children.len() {
                    let leaf = children.remove(idx);
                    let r = ratios.remove(idx);
                    let j = if d.forward() { j - 1 } else { j };
                    ratios[j] += r;
                    let target = std::mem::replace(&mut children[j], LayoutNode::leaf(p));
                    children[j] = LayoutNode::split(axis.other(), vec![target, leaf]);
                    self.normalize();
                    return true;
                }
            }
        }
        let rects = self.rects(area);
        let Some(n) = neighbor_in(&rects, p, d, &[]) else { return false };
        self.remove(p);
        let Some(np) = self.path_to(n) else { return false };
        let node = self.node_at_mut(&np).expect("np");
        *node = LayoutNode::split(axis.other(), vec![LayoutNode::leaf(n), LayoutNode::leaf(p)]);
        self.normalize();
        true
    }

    /// Move boundary `b` (between children b and b+1) of the split at `split_path` by
    /// `delta` cells (negative = towards the start). Clamped to min sizes. Returns moved amount.
    pub fn move_boundary(&mut self, area: Rect, split_path: &[usize], b: usize, delta: i32) -> i32 {
        let Some(r) = self.rect_of(area, split_path) else { return 0 };
        let Some(node) = self.node_at_mut(split_path) else { return 0 };
        let sizes = node.child_sizes(r, None);
        let LayoutNode::Split { dir, ratios, children, .. } = node else { return 0 };
        if b + 1 >= children.len() {
            return 0;
        }
        let mins: Vec<i32> = children.iter().map(|c| c.min_along(*dir)).collect();
        let mut s = sizes;
        let d = if delta < 0 { delta.max(-(s[b] - mins[b]).max(0)) } else { delta.min((s[b + 1] - mins[b + 1]).max(0)) };
        if d == 0 {
            return 0;
        }
        s[b] += d;
        s[b + 1] -= d;
        let total: i32 = s.iter().sum();
        if total > 0 {
            *ratios = s.iter().map(|&x| x as f64 / total as f64).collect();
        }
        d
    }

    /// Directional resize (tmux `resize-pane -L n` semantics): move the pane's border in `d`
    /// by `n` cells; if there's no border on that side, move the opposite border.
    pub fn resize_dir(&mut self, area: Rect, p: PaneRef, d: Dir, n: i32) -> bool {
        let Some(path) = self.path_to(p) else { return false };
        let axis = d.axis();
        let delta = if d.forward() { n } else { -n };
        // pass 1: a border on the `d` side
        for depth in (0..path.len()).rev() {
            let (pp, idx) = (&path[..depth], path[depth]);
            if let Some(LayoutNode::Split { dir, children, .. }) = self.node_at(pp) {
                if *dir != axis {
                    continue;
                }
                if !d.forward() && idx > 0 {
                    return self.move_boundary(area, pp, idx - 1, delta) != 0;
                }
                if d.forward() && idx + 1 < children.len() {
                    return self.move_boundary(area, pp, idx, delta) != 0;
                }
            }
        }
        // pass 2: opposite border
        for depth in (0..path.len()).rev() {
            let (pp, idx) = (&path[..depth], path[depth]);
            if let Some(LayoutNode::Split { dir, children, .. }) = self.node_at(pp) {
                if *dir != axis {
                    continue;
                }
                if !d.forward() && idx + 1 < children.len() {
                    return self.move_boundary(area, pp, idx, delta) != 0;
                }
                if d.forward() && idx > 0 {
                    return self.move_boundary(area, pp, idx - 1, delta) != 0;
                }
            }
        }
        false
    }

    /// aerospace `resize smart ±n`: grow/shrink the pane's slot in its parent by `n` cells,
    /// taking from / giving to siblings (most slack first). Returns true if anything changed.
    pub fn resize_smart(&mut self, area: Rect, p: PaneRef, n: i32) -> bool {
        let Some(path) = self.path_to(p) else { return false };
        let Some((&idx, pp)) = path.split_last() else { return false };
        let Some(r) = self.rect_of(area, pp) else { return false };
        let node = self.node_at_mut(pp).expect("pp");
        let mut s = node.child_sizes(r, None);
        let LayoutNode::Split { dir, ratios, children, .. } = node else { return false };
        let mins: Vec<i32> = children.iter().map(|c| c.min_along(*dir)).collect();
        let mut changed = false;
        if n > 0 {
            for _ in 0..n {
                let donor = (0..s.len()).filter(|&i| i != idx && s[i] > mins[i]).max_by_key(|&i| (s[i] - mins[i], std::cmp::Reverse(i)));
                let Some(dn) = donor else { break };
                s[dn] -= 1;
                s[idx] += 1;
                changed = true;
            }
        } else {
            for _ in 0..(-n) {
                if s[idx] <= mins[idx] {
                    break;
                }
                let recv = (0..s.len()).filter(|&i| i != idx).min_by_key(|&i| (s[i], i));
                let Some(rc) = recv else { break };
                s[rc] += 1;
                s[idx] -= 1;
                changed = true;
            }
        }
        if changed {
            let total: i32 = s.iter().sum();
            *ratios = s.iter().map(|&x| x as f64 / total.max(1) as f64).collect();
        }
        changed
    }

    /// Equal ratios in every split.
    pub fn balance(&mut self) {
        if let LayoutNode::Split { ratios, children, .. } = self {
            let n = children.len();
            *ratios = vec![1.0 / n as f64; n];
            children.iter_mut().for_each(|c| c.balance());
        }
    }

    /// aerospace `flatten-workspace-tree`: one split of all panes.
    pub fn flatten(&mut self, axis: Axis) {
        let leaves = self.leaves();
        if leaves.len() <= 1 {
            return;
        }
        *self = LayoutNode::split(axis, leaves.into_iter().map(LayoutNode::leaf).collect());
    }

    /// Set orientation / accordion of the pane's parent split. Returns false at root leaf.
    pub fn set_parent_layout(&mut self, p: PaneRef, axis: Option<Axis>, accordion: Option<bool>) -> bool {
        let Some(path) = self.path_to(p) else { return false };
        let Some((_, pp)) = path.split_last() else { return false };
        if let Some(LayoutNode::Split { dir, accordion: acc, .. }) = self.node_at_mut(pp) {
            if let Some(a) = axis {
                *dir = a;
            }
            if let Some(b) = accordion {
                *acc = b;
            }
        }
        self.normalize();
        true
    }

    /// Parent split's (axis, accordion) of a pane.
    pub fn parent_layout(&self, p: PaneRef) -> Option<(Axis, bool)> {
        let path = self.path_to(p)?;
        let (_, pp) = path.split_last()?;
        match self.node_at(pp)? {
            LayoutNode::Split { dir, accordion, .. } => Some((*dir, *accordion)),
            _ => None,
        }
    }

    /// Replace one pane ref by another (respawn with a new id, etc).
    pub fn replace(&mut self, old: PaneRef, new: PaneRef) -> bool {
        match self.path_to(old) {
            Some(path) => {
                if let Some(LayoutNode::Leaf { pane }) = self.node_at_mut(&path) {
                    *pane = new;
                }
                true
            }
            None => false,
        }
    }

    /// Drag a split handle: put boundary `b` of split `path` at absolute cell position `pos`.
    pub fn drag_boundary(&mut self, area: Rect, path: &[usize], b: usize, pos: i32) -> bool {
        let Some(r) = self.rect_of(area, path) else { return false };
        let Some(node) = self.node_at(path) else { return false };
        let LayoutNode::Split { dir, .. } = node else { return false };
        let sizes = node.child_sizes(r, None);
        if b + 1 >= sizes.len() {
            return false;
        }
        let cur = r.start(*dir) + sizes[..=b].iter().sum::<i32>();
        let d = pos - cur;
        self.move_boundary(area, path, b, d) != 0
    }
}

/// Neighbour search over precomputed rects.
pub fn neighbor_in(rects: &[(PaneRef, Rect)], from: PaneRef, dir: Dir, mru: &[PaneRef]) -> Option<PaneRef> {
    let f = rects.iter().find(|(p, _)| *p == from)?.1;
    let cands: Vec<(PaneRef, Rect, i32)> = rects
        .iter()
        .filter(|(p, _)| *p != from)
        .filter_map(|(p, r)| {
            let touches = match dir {
                Dir::Left => r.right() == f.x,
                Dir::Right => r.x == f.right(),
                Dir::Up => r.bottom() == f.y,
                Dir::Down => r.y == f.bottom(),
            };
            let overlap = match dir.axis() {
                Axis::H => r.bottom().min(f.bottom()) - r.y.max(f.y),
                Axis::V => r.right().min(f.right()) - r.x.max(f.x),
            };
            (touches && overlap > 0).then_some((*p, *r, overlap))
        })
        .collect();
    if cands.is_empty() {
        return None;
    }
    for m in mru {
        if let Some(c) = cands.iter().find(|c| c.0 == *m) {
            return Some(c.0);
        }
    }
    cands
        .iter()
        .max_by(|a, b| a.2.cmp(&b.2).then((b.1.y, b.1.x).cmp(&(a.1.y, a.1.x))))
        .map(|c| c.0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitHandle {
    pub path: Vec<usize>,
    pub boundary: usize,
    pub axis: Axis,
    pub pos: i32,
    pub span: Rect,
}

/// Check rects tile `area` exactly with no overlap (used by tests and debug asserts).
pub fn tiles_exactly(area: Rect, rects: &[(PaneRef, Rect)]) -> bool {
    let sum: i64 = rects.iter().map(|(_, r)| r.area()).sum();
    if sum != area.area() {
        return false;
    }
    for (i, (_, a)) in rects.iter().enumerate() {
        if a.w < 0 || a.h < 0 || a.x < area.x || a.y < area.y || a.right() > area.right() || a.bottom() > area.bottom() {
            return false;
        }
        for (_, b) in &rects[i + 1..] {
            if a.area() > 0 && b.area() > 0 && a.intersects(b) {
                return false;
            }
        }
    }
    true
}
