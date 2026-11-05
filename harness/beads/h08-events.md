# events: hit testing, pointer/key/scroll/focus/drag dispatch into JS
Owns: `crates/mmux-herdr/src/events.rs`, `crates/mmux-herdr/tests/events.rs`
Deps: h07-render

Hit test the last laid-out tree (z-order, clip, absolute), dispatch `on_click{click_count,modifiers}`, mouse down/up/move,
window-wide move/up, hover enter/leave (→ hover styles + re-render), scroll wheel (incl. scroll containers), key down to the
focused handle (focus handles from h05), `on_drop{paths}`, `on_mouse_down_out`, `on_size_change`. `cx.stop_propagation()`.
`window_drag` regions: mouse-down not consumed by a handler → `Effect::StartWindowDrag`. Cursor style.
Prove: `cargo test -p mmux-herdr --test events`: click bubbling + stop_propagation, hover in/out, focus + key routing, scroll a
list, drag region vs button inside it, drop. Break stop_propagation once.
