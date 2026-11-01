use mmux_model::layout::*;
use mmux_proto::ids::{HostId, PaneId};
use proptest::prelude::*;

fn pr(n: u128) -> PaneRef {
    PaneRef::new(HostId::from_u128(1 + n / 1000), PaneId::from_u128(n))
}
const A: Rect = Rect::new(0, 0, 100, 40);

fn rect_of(l: &LayoutNode, p: PaneRef) -> Rect {
    l.rects(A).into_iter().find(|x| x.0 == p).unwrap().1
}

/// a | (b / c)
fn three() -> LayoutNode {
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Down);
    l
}

#[test]
fn split_and_rects() {
    let l = three();
    let r = l.rects(A);
    assert_eq!(r.len(), 3);
    assert!(tiles_exactly(A, &r));
    assert_eq!(rect_of(&l, pr(1)), Rect::new(0, 0, 50, 40));
    assert_eq!(rect_of(&l, pr(2)), Rect::new(50, 0, 50, 20));
    assert_eq!(rect_of(&l, pr(3)), Rect::new(50, 20, 50, 20));
}

#[test]
fn split_same_axis_halves_target() {
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Right);
    assert_eq!(rect_of(&l, pr(1)).w, 50);
    assert_eq!(rect_of(&l, pr(2)).w, 25);
    assert_eq!(rect_of(&l, pr(3)).w, 25);
    // split left inserts before
    l.split_pane(pr(1), pr(4), SplitDir::Left);
    assert_eq!(l.leaves(), vec![pr(4), pr(1), pr(2), pr(3)]);
}

#[test]
fn directional_focus_basic() {
    let l = three();
    assert_eq!(l.neighbor(A, pr(1), Dir::Right, &[]), Some(pr(2))); // top preferred on tie? equal overlap -> top-most
    assert_eq!(l.neighbor(A, pr(2), Dir::Left, &[]), Some(pr(1)));
    assert_eq!(l.neighbor(A, pr(3), Dir::Left, &[]), Some(pr(1)));
    assert_eq!(l.neighbor(A, pr(2), Dir::Down, &[]), Some(pr(3)));
    assert_eq!(l.neighbor(A, pr(3), Dir::Up, &[]), Some(pr(2)));
    assert_eq!(l.neighbor(A, pr(1), Dir::Left, &[]), None);
    assert_eq!(l.neighbor(A, pr(2), Dir::Up, &[]), None);
}

#[test]
fn directional_focus_prefers_mru_then_overlap() {
    let l = three();
    // from a going right, b and c tie on overlap; MRU decides
    assert_eq!(l.neighbor(A, pr(1), Dir::Right, &[pr(3)]), Some(pr(3)));
    assert_eq!(l.neighbor(A, pr(1), Dir::Right, &[pr(2), pr(3)]), Some(pr(2)));
    // tricky: (a / b) | c  with a at 30% height: from c going left, b has larger overlap
    let mut m = LayoutNode::leaf(pr(10));
    m.split_pane(pr(10), pr(12), SplitDir::Right);
    m.split_pane(pr(10), pr(11), SplitDir::Down);
    let grid = Rect::new(0, 0, 100, 40);
    let path = vec![0];
    m.drag_boundary(grid, &path, 0, 12);
    assert_eq!(m.rects(grid).iter().find(|x| x.0 == pr(10)).unwrap().1.h, 12);
    assert_eq!(m.neighbor(grid, pr(12), Dir::Left, &[]), Some(pr(11)));
}

#[test]
fn directional_focus_non_aligned_grid() {
    // 2x2 grid where columns split at different heights:
    // left col: a(25 rows) / b ; right col: c(10 rows) / d
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(3), SplitDir::Right);
    l.split_pane(pr(1), pr(2), SplitDir::Down);
    l.split_pane(pr(3), pr(4), SplitDir::Down);
    l.drag_boundary(A, &[0], 0, 25);
    l.drag_boundary(A, &[1], 0, 10);
    // from b (rows 25..40) going right: d overlaps 15 rows, c none
    assert_eq!(l.neighbor(A, pr(2), Dir::Right, &[]), Some(pr(4)));
    // from a (rows 0..25) going right: c overlaps 10, d overlaps 15 -> d
    assert_eq!(l.neighbor(A, pr(1), Dir::Right, &[]), Some(pr(4)));
    assert_eq!(l.neighbor(A, pr(1), Dir::Right, &[pr(3)]), Some(pr(3)));
}

#[test]
fn close_collapses() {
    let mut l = three();
    assert_eq!(l.remove(pr(2)), Some(true));
    // b removed; c takes the whole right column; tree is a | c
    assert_eq!(l.leaves(), vec![pr(1), pr(3)]);
    assert!(matches!(l, LayoutNode::Split { dir: Axis::H, .. }));
    assert_eq!(rect_of(&l, pr(3)), Rect::new(50, 0, 50, 40));
    assert_eq!(l.remove(pr(1)), Some(true));
    assert_eq!(l, LayoutNode::leaf(pr(3)));
    assert_eq!(l.remove(pr(3)), None); // root: tab becomes empty
}

#[test]
fn close_gives_space_proportionally() {
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Right); // 50 25 25
    l.remove(pr(3));
    let r: Vec<i32> = l.rects(A).iter().map(|x| x.1.w).collect();
    assert_eq!(r, vec![67, 33]);
}

#[test]
fn zoom_is_tab_state_balance_and_flatten() {
    let mut l = three();
    l.drag_boundary(A, &[], 0, 80);
    assert_eq!(rect_of(&l, pr(1)).w, 80);
    l.balance();
    assert_eq!(rect_of(&l, pr(1)).w, 50);
    l.flatten(Axis::H);
    let w: Vec<i32> = l.rects(A).iter().map(|x| x.1.w).collect();
    assert_eq!(w, vec![34, 33, 33]);
}

#[test]
fn swap_panes() {
    let mut l = three();
    let n = l.neighbor(A, pr(1), Dir::Right, &[]).unwrap();
    l.swap_panes(pr(1), n);
    assert_eq!(rect_of(&l, pr(1)), Rect::new(50, 0, 50, 20));
    assert_eq!(rect_of(&l, pr(2)), Rect::new(0, 0, 50, 40));
}

#[test]
fn move_within_parent_swaps_siblings() {
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Right);
    assert!(l.move_pane(pr(1), Dir::Right));
    assert_eq!(l.leaves(), vec![pr(2), pr(1), pr(3)]);
    assert!(!l.move_pane(pr(3), Dir::Right)); // edge of root
}

#[test]
fn move_escapes_to_ancestor() {
    // a | (b / c): move c right -> a | (b) | c  => a | b | c
    let mut l = three();
    assert!(l.move_pane(pr(3), Dir::Right));
    assert_eq!(l.leaves(), vec![pr(1), pr(2), pr(3)]);
    assert!(matches!(&l, LayoutNode::Split { dir: Axis::H, children, .. } if children.len() == 3));
    // move b down in a | b | c: no V ancestor -> wraps root: (a|c) / b
    let mut l = three();
    l.move_pane(pr(3), Dir::Right);
    assert!(l.move_pane(pr(2), Dir::Down));
    assert!(matches!(&l, LayoutNode::Split { dir: Axis::V, .. }));
    assert_eq!(rect_of(&l, pr(2)).y, 20);
    assert!(tiles_exactly(A, &l.rects(A)));
}

#[test]
fn move_into_sibling_container() {
    // a | (b / c): move a right -> goes into the (b / c) container
    let mut l = three();
    assert!(l.move_pane(pr(1), Dir::Right));
    assert_eq!(l.leaves().len(), 3);
    assert!(matches!(&l, LayoutNode::Split { dir: Axis::V, children, .. } if children.len() == 3));
}

#[test]
fn join_with() {
    // a | b | c ; join a with right -> (b / a) | c
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Right);
    assert!(l.join_with(A, pr(1), Dir::Right));
    let r = l.rects(A);
    assert!(tiles_exactly(A, &r));
    let ra = rect_of(&l, pr(1));
    let rb = rect_of(&l, pr(2));
    assert_eq!(ra.x, rb.x);
    assert!(ra.y > rb.y);
    // geometric fallback across parents: a | (b / c) join c with left -> (a / c) | b
    let mut l = three();
    assert!(l.join_with(A, pr(3), Dir::Left));
    assert_eq!(rect_of(&l, pr(3)).x, 0);
    assert_eq!(rect_of(&l, pr(2)).h, 40);
    // nothing to the left of a
    let mut l = three();
    assert!(!l.join_with(A, pr(1), Dir::Left));
}

#[test]
fn resize_directional_tmux_semantics() {
    let mut l = three();
    // a's right border moves right by 5
    assert!(l.resize_dir(A, pr(1), Dir::Right, 5));
    assert_eq!(rect_of(&l, pr(1)).w, 55);
    // a has no left border: "left" moves its right border left
    assert!(l.resize_dir(A, pr(1), Dir::Left, 10));
    assert_eq!(rect_of(&l, pr(1)).w, 45);
    // b: move its left border left (grow)
    assert!(l.resize_dir(A, pr(2), Dir::Left, 5));
    assert_eq!(rect_of(&l, pr(2)).w, 60);
    // b down: border between b and c moves down
    assert!(l.resize_dir(A, pr(2), Dir::Down, 4));
    assert_eq!(rect_of(&l, pr(2)).h, 24);
    // clamped at minimum size
    assert!(l.resize_dir(A, pr(2), Dir::Down, 1000));
    assert_eq!(rect_of(&l, pr(3)).h, MIN_ROWS);
    assert!(!l.resize_dir(A, pr(2), Dir::Down, 1));
    assert!(tiles_exactly(A, &l.rects(A)));
}

#[test]
fn resize_smart() {
    let mut l = LayoutNode::leaf(pr(1));
    l.split_pane(pr(1), pr(2), SplitDir::Right);
    l.split_pane(pr(2), pr(3), SplitDir::Right); // 50 25 25
    assert!(l.resize_smart(A, pr(3), 10));
    let w: Vec<i32> = l.rects(A).iter().map(|x| x.1.w).collect();
    assert_eq!(w.iter().sum::<i32>(), 100);
    assert_eq!(w[2], 35);
    assert!(l.resize_smart(A, pr(3), -20));
    assert_eq!(rect_of(&l, pr(3)).w, 15);
    assert!(l.resize_smart(A, pr(3), -1000));
    assert_eq!(rect_of(&l, pr(3)).w, MIN_COLS);
    // root leaf: nothing to resize
    let mut s = LayoutNode::leaf(pr(9));
    assert!(!s.resize_smart(A, pr(9), 5));
}

#[test]
fn layout_orientation_and_accordion() {
    let mut l = three();
    assert_eq!(l.parent_layout(pr(2)), Some((Axis::V, false)));
    l.set_parent_layout(pr(2), Some(Axis::H), None);
    // nested same-axis flattens into the root
    assert_eq!(l.parent_layout(pr(2)), Some((Axis::H, false)));
    assert_eq!(l.leaves().len(), 3);
    l.set_parent_layout(pr(2), None, Some(true));
    let r = l.rects_focus(A, Some(pr(2)));
    assert!(tiles_exactly(A, &r));
    assert_eq!(r.iter().find(|x| x.0 == pr(2)).unwrap().1.w, 100 - 2 * MIN_COLS);
}

#[test]
fn serialization_roundtrip() {
    let l = three();
    let j = serde_json::to_string(&l).unwrap();
    assert!(j.contains("\"type\":\"split\""));
    assert!(j.contains("\"dir\":\"h\""));
    let back: LayoutNode = serde_json::from_str(&j).unwrap();
    assert_eq!(back, l);
}

#[test]
fn handles_and_drag() {
    let mut l = three();
    let hs = l.handles(A);
    assert_eq!(hs.len(), 2);
    assert_eq!(hs[0].pos, 50);
    assert_eq!(hs[1].path, vec![1]);
    assert!(l.drag_boundary(A, &[1], 0, 30));
    assert_eq!(rect_of(&l, pr(2)).h, 30);
}

#[test]
fn points_geometry() {
    let g = CellGeom { origin_x: 232.0, origin_y: 30.0, width: 805.0, height: 413.0, cell_w: 8.0, cell_h: 17.0 };
    let grid = g.grid();
    assert_eq!(grid, Rect::new(0, 0, 100, 24));
    let l = three();
    let rs = l.rects(grid);
    let pts: Vec<RectF> = rs.iter().map(|(_, r)| g.to_points(*r)).collect();
    // right/bottom-edge panes stretch to the region edge: total area equals region area
    let area: f64 = pts.iter().map(|r| r.area()).sum();
    assert!((area - 805.0 * 413.0).abs() < 1e-6, "{area}");
    assert_eq!(pts[0].x, 232.0);
    assert_eq!(g.to_cell(232.0 + 400.0, 30.0), (50, 0));
}

#[test]
fn distribute_exact() {
    assert_eq!(distribute(10, &[1.0, 1.0, 1.0], &[0, 0, 0]), vec![4, 3, 3]);
    assert_eq!(distribute(10, &[0.0, 0.0], &[0, 0]), vec![5, 5]);
    assert_eq!(distribute(10, &[0.98, 0.01, 0.01], &[2, 2, 2]), vec![6, 2, 2]);
    assert_eq!(distribute(3, &[1.0, 1.0], &[2, 2]).iter().sum::<i32>(), 3);
}

// ------------------------------------------------------------------ property tests

#[derive(Debug, Clone)]
enum Op {
    Split(usize, u8),
    Close(usize),
    Move(usize, u8),
    Join(usize, u8),
    ResizeDir(usize, u8, i32),
    Smart(usize, i32),
    Balance,
    Swap(usize, u8),
    Drag(usize, i32),
}

fn dir(d: u8) -> Dir {
    [Dir::Left, Dir::Down, Dir::Up, Dir::Right][d as usize % 4]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (any::<usize>(), 0u8..4).prop_map(|(a, b)| Op::Split(a, b)),
        1 => any::<usize>().prop_map(Op::Close),
        1 => (any::<usize>(), 0u8..4).prop_map(|(a, b)| Op::Move(a, b)),
        1 => (any::<usize>(), 0u8..4).prop_map(|(a, b)| Op::Join(a, b)),
        1 => (any::<usize>(), 0u8..4, 1i32..30).prop_map(|(a, b, c)| Op::ResizeDir(a, b, c)),
        1 => (any::<usize>(), -30i32..30).prop_map(|(a, b)| Op::Smart(a, b)),
        1 => Just(Op::Balance),
        1 => (any::<usize>(), 0u8..4).prop_map(|(a, b)| Op::Swap(a, b)),
        1 => (any::<usize>(), 0i32..200).prop_map(|(a, b)| Op::Drag(a, b)),
    ]
}

fn check(l: &LayoutNode, area: Rect, n_expected: usize) {
    let rs = l.rects(area);
    assert_eq!(rs.len(), n_expected, "leaf count");
    assert!(tiles_exactly(area, &rs), "rects must tile the area exactly: {rs:?}");
    let (mw, mh) = l.min_size();
    if area.w >= mw && area.h >= mh {
        for (_, r) in &rs {
            assert!(r.w >= MIN_COLS && r.h >= MIN_ROWS, "min size violated: {r:?} in {area:?}\n{l:?}");
        }
    }
    // structural invariants: no single-child splits, ratios normalised, no same-axis nesting
    fn inv(n: &LayoutNode, parent: Option<Axis>) {
        if let LayoutNode::Split { dir, ratios, children, accordion } = n {
            assert!(children.len() >= 2);
            assert_eq!(ratios.len(), children.len());
            let s: f64 = ratios.iter().sum();
            assert!((s - 1.0).abs() < 1e-6, "ratios {ratios:?}");
            assert!(ratios.iter().all(|r| r.is_finite() && *r >= 0.0));
            if !accordion {
                assert_ne!(Some(*dir), parent, "same-axis nesting not flattened");
            }
            for c in children {
                inv(c, Some(*dir));
            }
        }
    }
    inv(l, None);
    // leaves unique
    let mut lv = l.leaves();
    lv.sort();
    lv.dedup();
    assert_eq!(lv.len(), n_expected);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn prop_layout_invariants(ops in proptest::collection::vec(op(), 1..40), w in 10i32..220, h in 4i32..80) {
        let area = Rect::new(0, 0, w, h);
        let mut l = LayoutNode::leaf(pr(0));
        let mut next = 1u128;
        let mut n = 1usize;
        for o in ops {
            let leaves = l.leaves();
            if leaves.is_empty() { break; }
            let pick = |i: usize| leaves[i % leaves.len()];
            match o {
                Op::Split(i, d) => {
                    // only split when it fits, like the app (rects need min size)
                    let p = pick(i);
                    let sd = [SplitDir::Right, SplitDir::Down, SplitDir::Left, SplitDir::Up][d as usize % 4];
                    let mut t = l.clone();
                    t.split_pane(p, pr(next), sd);
                    t.normalize();
                    let (mw, mh) = t.min_size();
                    if mw <= w && mh <= h { l = t; next += 1; n += 1; }
                }
                Op::Close(i) => {
                    if n > 1 { let p = pick(i); prop_assert_eq!(l.remove(p), Some(true)); n -= 1; }
                }
                Op::Move(i, d) => { let mut t = l.clone(); t.move_pane(pick(i), dir(d)); let (mw, mh) = t.min_size(); if mw <= w && mh <= h { l = t; } }
                Op::Join(i, d) => { let mut t = l.clone(); t.join_with(area, pick(i), dir(d)); let (mw, mh) = t.min_size(); if mw <= w && mh <= h { l = t; } }
                Op::ResizeDir(i, d, k) => { l.resize_dir(area, pick(i), dir(d), k); }
                Op::Smart(i, k) => { l.resize_smart(area, pick(i), k); }
                Op::Balance => l.balance(),
                Op::Swap(i, d) => { if let Some(nb) = l.neighbor(area, pick(i), dir(d), &[]) { l.swap_panes(pick(i), nb); } }
                Op::Drag(i, pos) => {
                    let hs = l.handles(area);
                    if !hs.is_empty() { let hd = &hs[i % hs.len()]; l.drag_boundary(area, &hd.path.clone(), hd.boundary, pos); }
                }
            }
            check(&l, area, n);
        }
    }

    #[test]
    fn prop_neighbor_is_adjacent_and_symmetricish(ops in proptest::collection::vec((any::<usize>(), 0u8..2), 1..12)) {
        let area = Rect::new(0, 0, 160, 60);
        let mut l = LayoutNode::leaf(pr(0));
        for (next, (i, d)) in (1u128..).zip(ops) {
            let leaves = l.leaves();
            let p = leaves[i % leaves.len()];
            l.split_pane(p, pr(next), if d == 0 { SplitDir::Right } else { SplitDir::Down });
            l.normalize();
        }
        let rs = l.rects(area);
        for (p, r) in &rs {
            for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                if let Some(nb) = l.neighbor(area, *p, d, &[]) {
                    let nr = rs.iter().find(|x| x.0 == nb).unwrap().1;
                    let touches = match d { Dir::Left => nr.right() == r.x, Dir::Right => nr.x == r.right(), Dir::Up => nr.bottom() == r.y, Dir::Down => nr.y == r.bottom() };
                    prop_assert!(touches);
                    // going back lands on a pane that touches the neighbour too (mru makes it exact)
                    let back = l.neighbor(area, nb, match d { Dir::Left => Dir::Right, Dir::Right => Dir::Left, Dir::Up => Dir::Down, Dir::Down => Dir::Up }, &[*p]);
                    prop_assert_eq!(back, Some(*p));
                } else {
                    let at_edge = match d { Dir::Left => r.x == 0, Dir::Right => r.right() == area.w, Dir::Up => r.y == 0, Dir::Down => r.bottom() == area.h };
                    prop_assert!(at_edge, "no neighbour but not at edge");
                }
            }
        }
    }

    #[test]
    fn prop_serde_roundtrip(ops in proptest::collection::vec((any::<usize>(), 0u8..2), 0..10)) {
        let mut l = LayoutNode::leaf(pr(0));
        for (k, (i, d)) in ops.into_iter().enumerate() {
            let leaves = l.leaves();
            l.split_pane(leaves[i % leaves.len()], pr(k as u128 + 1), if d == 0 { SplitDir::Right } else { SplitDir::Down });
            l.normalize();
        }
        let j = serde_json::to_string(&l).unwrap();
        let back: LayoutNode = serde_json::from_str(&j).unwrap();
        prop_assert_eq!(back.rects(A), l.rects(A));
    }
}
