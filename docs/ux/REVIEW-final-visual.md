# Final visual review: mmux.app goldens

Scope: all 27 images in `app/Tests/approved/*.png` (2960x1720 @2x), the 12 app-vs-mock montages in `docs/ux/compare/`, and `docs/mocks.html`/`docs/img/*.png`, checked against design.html §11 and §12.
Coordinates are in **points** (1480x860 window space; multiply by 2 for the PNG). I did not launch the app; everything below comes from the approved images.

**Verdict: not approved.** The core layout now matches the mock closely; default, palette, picker, prefix, resize, focus and connect are near pixel parity. The problems are in the paper theme, the states that have no mock (split diff, pane liveness, plugins, page), and a few defects that repeat across every image.

Severity counts: **blocker 2 · major 11 · minor 14 · nit 6** (33 total)

---

## Blockers

1. **theme-paper: terminal ANSI colors not remapped for the light theme.** Region: atlas pane, x 240–670, y 170–330 ("ok", "FAILED"), and the mbp nvim pane x 660–960, y 40–200 (`if`, `return`, `fn`, `mut`).
   - What's wrong: the colors are the dark-theme pastels. Measured contrast on the paper background (#FBFBFA): green "ok" is **1.46:1** (mock: 3.63:1), red "FAILED" is **1.95:1** (mock: 4.91:1), nvim keyword lavender (218,198,253) is **1.5:1** (mock: 2.5:1). The keywords nearly vanish.
   - What it should be: paper's own 16-color palette, which §11 says is part of every theme and which core passes to the emulator. Match the mock's #22956C / #C63B4C. Target ≥3:1 for colored terminal text and ≥4.5:1 for the red.
   - Severity: **blocker**. This is the only light theme, and terminal output is the product.

2. **diff-split: the old (left) column is right-aligned and has no line numbers.** Region: inspector x 970–1180, y 95–330.
   - What's wrong: old-side code is right-justified against the gutter (`fn push(&mut self, f…`, `return;`, `}` end at x≈1165), so indentation is unreadable. The old side has no line-number column, while the new side has one. Every line is cut with "…" at about 25 characters, so split view shows less code than unified.
   - What it should be: left-aligned code with a monospace indent on both sides, and old line numbers in a left gutter, mirroring the new side. Below a minimum width (the 380pt inspector is below it), fall back to unified or allow horizontal scroll rather than ellipsizing code. Per §11 core already computes the "aligned side-by-side" rows; the Swift renderer is the culprit.
   - Severity: **blocker**. The feature is unusable as shipped.

## Major

3. **Every state: a stray hollow cursor block sits on nvim's status line.** Region: mbp pane, x≈1003, y≈269 (`140:9▯`). It appears in default, every theme, focus, palette and every other state.
   - What's wrong: the unfocused cursor is drawn after the ruler text instead of at buffer line 140, col 9. The mock shows no cursor there (compare/default.png).
   - What it should be: put the cursor where the fixture's nvim cursor really is (row of line 140, col 9), or hide it the way the mock does. In `terminal`, the bar-cursor config also draws it over the "9".
   - Severity: major. It sits on the hero screenshot of every golden and reads as a rendering bug.

4. **Top row baselines don't line up.** Region: y 0–30 across the window.
   - What's wrong: pane header text sits at y≈14 (atlas, mbp), while the traffic lights and inspector tabs are centered at y≈21–22. The mock aligns all three at y≈21–22 (compare/default.png, left vs right).
   - What it should be: a 26pt pane header with its text centered on the same line as the traffic lights and inspector tab labels. The 2px focus line stays above it.
   - Severity: major. It's the first misalignment the eye catches.

5. **Pane liveness states use a bordered pill inside the pane header.** Images: pane-dead (x 763–960, y 482), pane-stale (x 800–960), pane-exited (x 490–606, y 14), reconnecting (x 466–606, y 14).
   - What's wrong: §12 says no chrome inside panes and that a header is one line of quiet text. These are rounded, outlined, tinted capsules. They also push out content: the branch (`feat/fanout`, `bench`) disappears, and in reconnecting the cwd is cut to `feat-fano…`.
   - What it should be: replace the branch slot with the state as quiet text in its meaning color (e.g. `● exited · 101`). Keep cwd unless space really runs out, and dim the pane body (pane-dead does this; exited and reconnecting don't).
   - Severity: major.

6. **pane-exited and pane-dead give no next step.**
   - What's wrong: the pane is a dead end. Nothing says how to restart or close it. Worse, pane-exited still shows a live solid cursor at the prompt (x≈242, y≈478), so the pane looks interactive.
   - What it should be: one dim line at the bottom of the pane (or in the status-bar hints, per §12 "status bar shows keyboard state") such as `⏎ restart · ⌃S x close`. No live cursor on an exited or dead pane.
   - Severity: major.

7. **reconnecting / pane-stale: host state disagrees across surfaces.**
   - What's wrong:
     - reconnecting: the sidebar host row dims atlas ("reconnecting…"), but the pane header dot, the session-row dot (pty fan-out) and the status-bar `● atlas · feat/fanout` stay at full color.
     - pane-stale: the sidebar shows "forge offline", but the forge pane-header dot is still bright green.
   - What it should be: §12 says that wherever a machine appears it uses the same color, so a host's state must also read the same everywhere. Dim the dot everywhere, or none.
   - Severity: major.

8. **Meaning colors collide with machine colors.** theme-nightfall: the waiting ◆ (sidebar "keymap engine", x≈29, y≈94) is the same yellow as atlas. mbp is salmon-red, the same family as diff-remove and "FAILED". In graphite the waiting yellow and atlas amber are within a few degrees of hue.
   - What it should be: §12 says the machine is the only accent, apart from the meaning colors. That only works if a machine palette never shares a hue with add/remove/pass/fail/waiting. Constrain each theme's machine palette (or shift waiting) so they stay distinguishable. Add a palette test in core.
   - Severity: major.

9. **The agent ghost pointer and "claude is driving" bar persist after the action.** Images: page (pointer over the `design.html` tab label, x≈1105, y≈20; status bar still says "opening design.html from forge" after it has opened), plugin-form (pointer and "claude" tag over the Title field), selection (the "claude" tag covers "ok" at x≈500, y≈212).
   - What's wrong: once the action completes, the overlay hides the content the state exists to show. `page` and `selection` aren't really testing page or human selection.
   - What it should be: the pointer fades after the action (§12 says motion only follows an action) and the status bar reverts. Re-shoot `page`, `plugin-form` and `selection` with a human-input path (`@intent` / non-agent drag) so the goldens show the real state.
   - Severity: major.

10. **plugin-invalid shows a raw developer error.** Region: inspector x 980–1440, y 96.
    - What's wrong: ``⚠ unknown view kind `chart` (tree|list|table|markdown|form)`` in red at body size, with backticks and a regex-style alternation, and nothing else.
    - What it should be: a quiet two-line state: "lint can't show this view" (text color), then "Unknown view kind "chart". Supported: tree, list, table, markdown, form." (muted), followed by text actions like `Open plugin.toml · Reload`. Put red only on a small glyph, and add an error mark on the `lint` tab.
    - Severity: major.

11. **Paper and the other non-default themes are only tested on the default layout.**
    - What's wrong: palette, picker, which-key, connect sheet, diff cursor/split, plugin views, page and the pane-state pills have no theme-paper/dracula/nightfall goldens. Given #1, there are almost certainly more paper failures (tinted hunks, outlined pills, the white page card).
    - What it should be: §12 requires all four themes. Add `paper` variants at least for palette, picker, whichkey, connect, diff-cursor, diff-split, plugin-form, plugin-invalid, pane-dead and reconnecting.
    - Severity: major.

12. **terminal: output is clipped instead of reflowed.** Region: atlas pane x 240–606, y 405 (`…fanout.rs:1`, which cuts the line number "142" to "1") and forge pane x 690–960, y 535–600 (`38.6 µs`, `(p = 0.0`).
    - What's wrong: with font_size 13.5 and padding 20, the grid gets fewer columns, but the content is cropped at the pane edge rather than reflowed. UX-1 #3 required real cols.
    - What it should be: send the new cols to the PTY via `core.viewport` so the fixture's output wraps the way a real terminal does. Never crop glyphs mid-token.
    - Severity: major.

13. **page: the HTML page is framed as a white rounded card inside the dark inspector.** Region: x 1073–1467, y 52–818.
    - What's wrong: §12 says text instead of cards, no boxes, and only popovers float. The 12pt inset, rounded corners and pure-white slab glare against graphite. The host/path strip inside the card duplicates the inspector sub-header used by every other tab ("atlas · feat/fanout").
    - What it should be: the page fills the inspector content area edge to edge. Use the same `● forge · ~/src/mmux/docs/design.html` sub-header row as the Changes and plugin tabs, outside the web view.
    - Severity: major.

## Minor

14. **diff-split: the selected file header changes layout.** `+11 −3` jumps left from the right edge to sit beside the path, and the row gains a tinted background (x 970–1480, y 90). The unselected header (`pane.rs  +3`) keeps the counts right-aligned. Keep counts right-aligned and show Stage/Discard in the same slot the hunk header uses in diff-cursor.
15. **diff-cursor / diff-split: Stage and Discard are outlined buttons with red text** (x 1240–1465, y 115). They're boxes in a list, against §12's text-instead-of-cards. Use text actions (`Stage · Discard`) in muted text, with Discard turning red only on hover or focus.
16. **plugin-tree: the disclosure triangles are about 4pt and nearly invisible** (x≈1121, y 130/203). Expanded and collapsed read the same. Use an 8–9pt ▸/▾ in the muted color.
17. **plugin-tree: the todo checkbox glyph `○` is the sidebar's "idle" status glyph** (x≈1105, y 154/178). It overloads a §12 glyph that has a defined meaning. Use a square checkbox or ☐.
18. **The plugin sub-header format is inconsistent:** `todo · forge` and `bench · forge` (view · machine), `Add todo` and `About todo` (no machine at all), while built-ins use `atlas · feat/fanout` (machine first). §12 says every inspector tab says which machine it came from. Use `● forge · todo` everywhere.
19. **The plugin `Refresh` button floats alone** on its own row under the sub-header (plugin-tree and plugin-table, x 1077–1122, y 99). It looks templated. Move it to the right end of the sub-header row as a text action, as `Stage all` sits in Changes.
20. **plugin-table: Δ values are uncolored**, while the same −12.4% is green in the forge pane (§12 allows pass/fail meaning colors). The row rules also run about 8pt past the right-aligned Δ text, while the left side is flush. Make the padding symmetric and color the signs the way the terminal does.
21. **plugin-form: Priority is a free-text field showing "2"** (x 1077–1465, y 222). Use a stepper or a segmented 1–3 control. The tab label is lowercase `add todo` while the header says `Add todo`; pick sentence case (§12) for both.
22. **Sidebar: the attention text is truncated.** `feat/keymap · needs i…` (x 58–205, y 149) hides the one piece of information the ◆ row exists for. Drop the branch or wrap it before truncating "needs input". The mock truncates too, so fix the mock as well.
23. **Sidebar: the pty fan-out row shows only atlas and mbp dots**, but the tab also holds a forge pane (x 198–215, y 66). §12 says machine dots show the machines its panes are on. Either the fixture or the mock is wrong; reconcile them.
24. **connect: the OTP row is cramped compared with the mock.** It sits 8pt closer to its label and the Cancel/Verify row sits about 10pt higher (x 510–960, y 270–330). The sidebar prod-box `connecting…` is dim grey; the mock shows it in the machine pink (compare/connect.png).
25. **resize: the dashed amber outline runs through the first glyph column.** The ❯ prompt glyph touches the dash at x≈145. Inset the outline 4pt inside the pane's 14pt text padding.
26. **Palette: the "Split right" icon is a thin hollow bar** (x≈484, y≈226), which reads as a missing-glyph box. It's also inconsistent with "Split down" ⊟. Use the mirrored ◫ / SF Symbol `rectangle.split.2x1`.
27. **theme-paper: the prod-box "signed out" dot is very pale pink** (x≈13, y≈793), and the latency text is under 3:1. Dim with opacity no lower than about 0.5 on light surfaces.

## Nits

28. The status-bar mode name `main` is jargon for the idle mode. Consider showing nothing, or the hint list only (the mock has the same issue).
29. The tab close `×` sits about 1pt below the label baseline (`Changes ×`, x≈1045, y 22).
30. The inspector sub-header `atlas · feat/fanout` uses SF Pro, while branches everywhere else (sidebar, pane header, status bar) use SF Mono.
31. which-key: the Panes and Git columns hold 2 and 1 entries while Other holds 6. The wide `space`, `⇧R` and `⌃S` keycaps break the text alignment in Other (x 1240–1310). Use fixed-width keycap cells and rebalance the columns.
32. which-key header `after ⌃S` is the same muted size as the group labels; it needs a step of hierarchy.
33. Picker: the `↻` icon for a dev-server URL reads as "refresh". Use 🌐 or `network`.

---

### What's good (don't regress)
- Dimming is exact. Unfocused pane text measures (135,137,148) in the app against (134,137,147) in the mock.
- theme-graphite matches the default (identical bytes), and dracula and nightfall track their mocks closely.
- The palette, picker, prefix and resize status bars and the connect sheet are near pixel parity with the mocks.
- The focus line, sidebar density, host list and status bar right side all match the mock.
