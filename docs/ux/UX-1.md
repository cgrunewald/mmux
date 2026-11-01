# UX pass 1 — app (docs/img/app/*.png) vs mocks (docs/img/*.png). User verdict: "ux needs a ton of work".
Target = docs/mocks.html pixel-for-pixel feel at 1480x860 pt. Owner: [S]=Swift app, [C]=core/ffi/fixture.

## Density & type (biggest offender — app looks like a zoomed-in terminal, mock looks refined)
1. [S] Terminal font too large + line height too loose: app ≈17pt/25pt rows; mock = SF Mono 12.5pt, line-height 1.45 (~18pt). Same for sidebar/inspector text (mock 13/11pt).
2. [S] No inner padding: terminal text starts flush at pane edge (x=0). Mock: 14pt left/right padding, 6pt top under header.
3. [S] Long lines soft-wrap into ugly orphan fragments ("µs]" on its own line) — the grid must be the pane's real cols; resize pane → core.viewport so the PTY gets the right size (no wrapping of a 100-col render into 80).
4. [S] Prompt ❯ and cursor: cursor block is a thick outlined box offset from baseline; mock uses a thin filled block cell, dim when unfocused.

## Chrome that shouldn't exist / is missing
5. [S] Stray workspace tab strip ("1" + underline) above the panes eats a row. Mock has none (workspaces live in the sidebar; show a strip only if >1 tab, minimal).
6. [S] Pane dividers: mock has 1px hairline (--line) between panes; app has none → panes bleed into each other (nvim text runs into forge header).
7. [S] Focus indicator: mock = 2px top line in the MACHINE color of the focused pane (atlas=orange) + unfocused panes dimmed to 62%. App: green line, no dimming (forge pane full brightness).
8. [S] Pane header: mock 26pt high, 11.5pt, host dot + host + path (dim) + right-aligned branch / program ("nvim · fanout.rs"). App: oversized, nvim header missing program, no bottom hairline.
9. [S] nvim statusline: "NORMAL" rendered as a bright white inverse block; it should render the program's real colors (and in the fixture use the mock's dim statusline). Check inverse/SGR 7 + faint handling in the renderer.

## Inspector
10. [C] Inspector is EMPTY: the "Changes" tab must show the diff view (file header, hunk headers, +/- rows with tinted backgrounds, line numbers, "2 files · +14 −3 · Stage all"). Fixture needs the diff data; core must produce the diff view model; [S] must render it like the mock.
11. [S] Inspector tab strip: mock 11.5pt, machine-color dots, active tab = text color + 1px underline in machine color; spacing tighter.

## Sidebar
12. [C] Grouping wrong: all 6 sessions sit under "mmux"; "ledger-api" and "dotfiles" show empty. Mock: mmux {pty fan-out, keymap engine, proto codec}, ledger-api {migrate invoices, main}, dotfiles {shell ~/.config}.
13. [C] Host colors wrong + order wrong: mock mbp=blue (local), atlas=orange 18 ms, forge=green 41 ms, prod-box=pink "corp · signed out". App: reversed order, atlas green, mbp pink, no "local"/"corp · signed out" labels.
14. [S/C] Session row status dots: mock shows per-pane machine dots (pty fan-out: orange+blue); keymap engine shows "needs …" attention text. App shows unrelated tri-dots.
15. [S] Sidebar density: rows 36pt in mock vs ~57pt in app; group headers 12.5pt; host list at bottom tighter.

## Status bar
16. [S/C] Mock right side: "● atlas · feat/fanout ↑2" in machine color dot; left: mode name. App lacks ↑2 and color.

## Overlays
17. [S] Palette: mock is narrower (~560pt), denser rows (30pt), section labels small/dim, keybinding chips right-aligned in a subtle pill; app rows 45pt, huge padding, duplicated "Commands" section twice, chevrons on every row add noise; remove chevrons; dedupe sections [C if ranking].
18. [S] Connect sheet: OTP should be 6 separate digit boxes (mock), not a text field; sheet narrower, steps with spinner for in-progress; Verify button in prod-box machine color (pink), not system blue. Underlying panes behind sheet should dim.
19. [S] All overlays: soft shadow + 1px border (--line-2), radius 10; backdrop dims panes ~20%.

## Process
20. [S] Every fix verified by re-shooting via ctl and visually comparing side-by-side with docs/img/<state>.png (make a compare script that outputs app|mock montage PNGs into docs/ux/compare/). Don't approve images that don't look like the mock.
