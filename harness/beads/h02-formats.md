# formats: home dir, theme/layout/mod.json/settings/keys/programs parsing, import + add
Owns: `crates/mmux-herdr/src/home.rs`, `crates/mmux-herdr/src/formats/`, `crates/mmux-herdr/tests/formats.rs`
Deps: h01-interfaces

Parse every file format in INVENTORY §1 into typed structs with `Diag`s pointing at file + line (serde_json + a line
locator). Unknown keys are kept (`extra: Map`) and warned once, never fatal.
- Layout: full node tree (row/column/stack/block, floating blocks), size px/weight, min/max, background (color/gradient/image),
  border, radius, padding, gap, window_drag, resizable, hidden, active, content (mod+props | tab+pane frame), root look keys
  (colors tokens, terminal_padding/opacity, divider, titlebar, traffic_lights, theme, toast, preview, fonts).
- Theme (background, foreground, selection, cursor, ansi[16], colors{}), mod.json (place, title, overlay, palette, …),
  settings.json, keys.json (+ keys.macos.json merge), programs.json.
- `Home`: `MMUX_HERDR_HOME` or `~/.config/mmux/herdr`; `layouts()`, `themes()`, `mods()`; `import_from(src)` copies a herdr-app
  home (layouts/mods/themes/icons/fonts/settings/keys/programs, never `.state`), refusing to overwrite unless `force`;
  `add(src_dir)` installs a cloned layout repo per its README/RECIPE convention (layouts/ mods/ themes/ copied in).
Prove: `cargo test -p mmux-herdr --test formats`: parses every JSON in `harness/ref/app/defaults`, `harness/ref/px`, `harness/ref/ex`
with zero errors; a table of malformed inputs with exact file:line diags; import idempotent + refuses overwrite; add of the px tree.
Break the gradient parser once and show a test fails.
