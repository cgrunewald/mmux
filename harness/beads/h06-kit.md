# kit: gpui-kit / gpui-base modules -> retained element tree + Style
Owns: `crates/mmux-herdr/src/kit/`, `crates/mmux-herdr/tests/kit.rs`
Deps: h05-runtime

Register `gpui-kit` and `gpui-base` native modules: `div, h_flex, v_flex, image, svg, text input`, `View` base class, and every
builder/context method in INVENTORY §4 with a P0/P1 count (≈200), each a chained method on a JS element object that mutates the Rust
`Element`/`Style`. `hover(s=>…)`/`active(…)` style closures, `.id()`, event handler registration, motion recording, `tooltip`,
`truncate`, `overflow_*`/scrollbars, `absolute`+insets, text styles, `font_family`. Unknown method → no-op + one Diag per name
(so mods never crash on a P2 method). Generate the zero-arg style table from `harness/ref/methods.tsv` (only names in use).
Prove: `cargo test -p mmux-herdr --test kit`: each P0 method in a table test maps to the expected Style field; builds every
Pixel HQ + defaults mod's first render tree with zero unknown-method diags (fake HerdrData, MonoMeasure). Break `h_flex` once.
