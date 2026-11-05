# theme: derive the 23 panel tokens; herdr theme <-> mmux Theme
Owns: `crates/mmux-herdr/src/derive.rs`, `crates/mmux-herdr/tests/theme.rs`, `crates/mmux-model/src/theme_herdr.rs`
Deps: h02-formats

Our own derivation (the herdr rule is undocumented; do not try to recover it): from background/foreground/selection/cursor/ansi
compute every token named in INVENTORY §1.1/§7.6 (`chrome, canvas, surface, raised, border, hover, selected, accent, dim, muted,
working, blocked, done, idle, input, popover, solid, …`) by OKLab mixing toward fg/bg with fixed ratios, light/dark aware.
Explicit `colors{}` and layout `colors` override (cascade: layout > theme colors > derived). Contrast floor: text tokens ≥ 4.5:1 on canvas.
- `mmux-model/src/theme_herdr.rs`: `theme_from_herdr(&HerdrTheme) -> Theme` and back, so herdr themes are usable in plain mmux
  (`theme import herdr <file>`); add the module line to mmux-model `lib.rs` (one-line exception, report it).
- Built-in presets `graphite, ink, moss, paper` as our own palettes.
Prove: `cargo test -p mmux-herdr --test theme` (every theme in ref/ derives, contrast floor holds, overrides win, round-trip to
mmux Theme keeps ansi/bg/fg exact). Break the light/dark switch and show a test fails.
