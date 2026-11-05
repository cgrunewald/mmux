# render: element tree -> taffy -> DisplayList; text, svg subset, motion
Owns: `crates/mmux-herdr/src/render/`, `crates/mmux-herdr/tests/render.rs`
Deps: h06-kit

Lay out element trees with taffy (text leaves measured via `TextMeasure`, truncate/ellipsis, line height), paint to
DisplayItems (bg/gradient, border, radius, shadow, opacity, clip for overflow + rounded, scroll offsets), hover/active style
merge. SVG subset parser (CONTRACTS decision 6) → `SvgPaths` cached by path+mtime; svg tint = text color. Images: emit path + fit.
Motion engine: `.loop` (from/to/period/easing, ~30 fps, only while drawn), `.transition`, `.spring`, `.frames`, `.spin` on a
shared clock; layout-affecting props re-layout the subtree; `Frame.next_wake_ms` set while motion runs.
Perf budget: Pixel HQ office (≈500 divs) lays out + paints in < 4 ms release on M-series (bench test, `#[ignore]` in debug).
Prove: `cargo test -p mmux-herdr --test render`: golden DisplayLists for flex/absolute/truncate/scroll/clip cases, svg icons from
ref/ parse and draw, loop value at t=0/period/2, frames cycling, spin angle. Break easing once.
