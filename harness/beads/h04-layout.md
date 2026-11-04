# layout: layout tree -> taffy -> frames; pane frames, built-in blocks
Owns: `crates/mmux-herdr/src/layout/`, `crates/mmux-herdr/tests/layout.rs`
Deps: h02-formats

Turn a parsed layout + window size into `Frames` (node path → Rect, plus per-block content rects) with taffy:
row/column flex, px vs weight sizes, min/max, padding, gap, hidden, stack (only `active` child laid out), floating blocks,
resizable dividers (drag deltas persisted to `<home>/layouts/.state/<name>.json`, our own format), titlebar none + traffic-light
inset, window_drag regions. `{tab:"active", pane:{…}}` blocks: lay out a given mmux split tree (input: `PaneTree`
from DataSnapshot) with pane header (height, position, reveal hover), border, focus, radius, gap, lone → one `Slot::Pane` rect + header
rect per pane. Built-in `mmux.*` blocks → `Slot::Native`. Emit background/border/radius paint for boxes as DisplayItems.
Prove: `cargo test -p mmux-herdr --test layout`: golden frames for pixel-hq.json and herdr main.json at 1440x900 and 900x600,
weights/px/min/max table, stack switch, divider drag persisted + restored, 1/2/4-pane trees with gap/border. Break weight math once.
