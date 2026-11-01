# Final visual review, round 2

Inputs: `docs/ux/FIXES-final.md` and the 42 goldens in `app/Tests/approved/`, re-read at full resolution.
Coordinates are in points (1480x860). Nothing was launched on the host or in the VM; everything comes from the approved images.

> Note: `docs/ux/compare/*.png` are stale (10:52, older than the 13:4x goldens), so I compared each golden to `docs/img/*.png` directly. Re-run the compare script before the next review.

**Verdict: not approved.**
- Most fixes are real and good: paper ANSI colors, split diff, the cursor, baselines, pane states, plugins, the page view and the theme coverage.
- But the round introduced **5 new major regressions**, and **V8** still isn't fixed in nightfall.

## Counts

| | |
|---|---|
| Original findings | **26 VERIFIED · 4 NOT FIXED (V7, V8, V22, V31) · 3 REJECTED, accepted (V20 with a caveat)** |
| New findings | **5 major · 4 minor · 3 nit** |
| Open blockers | 0 |
| Open majors | 6: V8 (nightfall) and N1–N5 |

---

## Part 1: original findings

| # | Finding | Status | Evidence / note |
|---|---|---|---|
| V1 | paper ANSI contrast | **VERIFIED** | theme-paper: "ok" (26,127,90) and "FAILED" (198,59,76) on #FBFBFA are both ≥4.5:1. The nvim keywords are readable. |
| V2 | diff-split alignment and numbers | **VERIFIED** (see N3) | Both sides are left-aligned, old numbers 134–140/201–202 are present, and nothing is ellipsized. The wrapping has its own bug, N3. |
| V3 | stray nvim cursor | **VERIFIED** | The hollow block now sits on `s[e]lf` at 140:9 (x≈706, y≈155). The status line is clean. |
| V4 | top-row baselines | **VERIFIED** | Pane headers, traffic lights and inspector tabs all center at y≈21. |
| V5 | state pill | **VERIFIED** | The state is plain text: `● exited · status 101`, `● reconnecting to atlas...`, `● pane lost · session ended on forge`, `● forge offline · last output`. The path stays intact. Nit: `...` should be `…` (N12). |
| V6 | exited/dead next step | **VERIFIED** | `⏎ restart · ⌃S x close` sits at the pane bottom, and exited/dead panes show no cursor. |
| V7 | host state consistency | **NOT FIXED: regressed in `connect`** | reconnecting and pane-stale are now consistent. But the sign-in sheet takes the dimmed "off" color while the sidebar shows prod-box bright. See N2. |
| V8 | meaning vs machine colors | **NOT FIXED (nightfall); marginal (paper)** | nightfall: atlas lime (195,224,111) vs the waiting ◆ (233,211,106) is ΔE76 **21**. At 6pt dots in the sidebar they read as the same yellow. paper: atlas moved to (192,63,12) vs FAILED/del (198,59,76), ΔE 32. The focus line and atlas dots now read "error red" (see theme-paper: the focus line above atlas sits next to FAILED). Graphite (atlas coral vs del pink, ΔE 33) passes. Raise the test threshold in `theme::machine_colors_never_collide_with_meaning_colors` to ΔE ≥ 35 against waiting/err/del, then re-pick nightfall atlas and paper atlas. |
| V9 | agent overlay persists | **VERIFIED** | page, plugin-form and selection have no ghost pointer or "driving" bar. agent still shows the hover pointer, as it should. |
| V10 | plugin-invalid | **VERIFIED** | Shows "lint can't show this view", a muted sentence and `Open plugin.toml · Reload`. Red is limited to the ⚠ and a `!` on the tab, in both dark and paper. |
| V11 | theme coverage | **VERIFIED** | 11 paper states and 4 dracula states added. Nightfall still has only the default layout; add `nightfall-whichkey` and `nightfall-diff-split`, since nightfall is the theme with the open V8. |
| V12 | clipped output | **VERIFIED for shells** | `terminal`: `fanout.rs:` wraps to `142`. Full-screen nvim is still cropped (`> se`, `once dra`, ruler `140`). That's a fixture artifact because nvim never redraws at the new width; tracked as N9. |
| V13 | page card | **VERIFIED** | The page runs edge to edge under a `● forge · ~/src/mmux/docs/design.html` sub-header in both themes. |
| V14 | file header jumps | **VERIFIED** | Counts stay right-aligned, the cursor is a 2px accent bar, and `Stage · Discard` sits to the left of the counts. |
| V15 | outlined Stage/Discard | **VERIFIED** | Text actions (Stage all, Stage · Discard, Refresh). |
| V16 | tiny disclosure | **VERIFIED** | ▾/▸ are legible. |
| V17 | ○ checkbox | **VERIFIED** | Square checkboxes. |
| V18 | plugin sub-header | **VERIFIED** | `● forge · todo/bench/lint` everywhere. |
| V19 | floating Refresh | **VERIFIED** | Right end of the sub-header row. |
| V20 | table Δ color | **REJECTED, accepted with a caveat** | The padding is fixed. "Cells are plain strings" is a real API limit, but §12 explicitly allows pass/fail meaning colors, so the right fix is a per-cell `tone` (`ok`/`err`/`warn`) in the X4 table schema. File it; it doesn't block. |
| V21 | priority / casing | **VERIFIED** | Segmented 1–3. Tabs are sentence case (Todo, Bench, Add todo, About, Lint). |
| V22 | attention truncated | **NOT FIXED: regressed** | The text isn't truncated anymore because it's **gone**. `keymap engine` shows only `feat/keymap` (default, theme-*, every state; x 58–130, y 149). The ◆ row has lost its explanation. FIXES says core sends `needs input · feat/keymap`, so either the fixture or the Swift row drops it. See N1. |
| V23 | fan-out dots | **REJECTED, accepted** | §12 says dots are "the machines its panes are on". The forge pane belongs to proto codec, which shows forge. Correct. |
| V24 | connect spacing / color | **VERIFIED** (spacing) | OTP spacing now matches the mock, and the sidebar `connecting…` is pink. But see N2 for the sheet itself. |
| V25 | resize outline | **VERIFIED** | The dash clears the ❯ glyph. |
| V26 | split-right icon | **VERIFIED** | ◫/⊟ SF Symbols. |
| V27 | paper signed-out dot | **VERIFIED** | Readable pink (200,116,179) with muted latency. |
| V28 | `main` jargon | **REJECTED, accepted** | The status bar now adds `⌘K commands · ⌃S keys`, which satisfies §12's "status bar shows keyboard state". Keeping `main` is fine. |
| V29 | × baseline | **VERIFIED** | |
| V30 | sub-header font | **VERIFIED** | Small new nit, N11. |
| V31 | which-key columns | **NOT FIXED: regressed** | See N4. |
| V32 | which-key header | **VERIFIED** | `after ⌃S` is semibold. |
| V33 | picker ↻ | **VERIFIED** | ⊕ globe-style glyph. |

---

## Part 2: new findings

### Major

**N1: The session row lost "needs input" entirely.** All states; sidebar x 58–205, y 149.
- What's wrong: V22 asked that the attention text not be truncated. Now it doesn't appear at all, so the ◆ glyph has no explanation, and that row is the only cue telling the user which session wants them. §12 says rows have three parts: status glyph, name and branch, and machine dots, and the waiting state is one of the meaning colors.
- Fix: render core's `needs input · feat/keymap` detail line (attention first, in the waiting color, with the branch muted). Add a golden assertion on that row's text.

**N2: The connect sheet uses the dimmed "off" machine color.** `connect`: Verify button x 877–940, y 414–438 is (117,79,135) with dark text, **2.63:1** contrast. The header dot and Okta dot are dim purple too.
- What's wrong: the primary action for bringing the host online looks disabled. It also contradicts the sidebar, which shows prod-box `connecting…` in full pink. This is a side effect of V7's "dim off hosts everywhere". Paper is fine (8.6:1) only because paper's dim is lighter.
- Fix: while `connecting`, use the full machine color across sheet, sidebar and header (core already un-offs the host row for `connecting…`; apply the same state to `machine_color`). Make the Verify text ≥4.5:1.

**N3: The split-diff wrap hangs the continuation to the left of the line's own indent.** diff-split, paper- and dracula-diff-split.
- What's wrong: `self.state =` starts at indent 8 (x≈192pt), but its continuation `State::Lagging;` starts at x≈185, left of the statement it continues. The same happens with `self.queue.` / `clear();` and `self.dropped` / `+= 1;`. That defeats the "hanging indent" `testWrapNeverDropsCode` claims to test, and makes code look de-indented. `sub.queue.len(` / `);` and `self.vt.snapshot(` / `)).await?;` also break inside call parens even where a space was available earlier.
- Fix: continuation indent = the line's leading whitespace + 2 cells (or 4). Prefer breaks after `=`, `,`, or a space; never right after `(` when an earlier break exists.

**N4: The which-key layout regressed.** whichkey and paper-whichkey, x 230–1475, y 560–850.
- What's wrong:
  - "Focus" splits h/j/k into column 1 and orphans `l Focus right` alone in an untitled column 2. The four arrows of one mental group are now separated.
  - Tabs overflows `Previous workspace` and `⇧X Close tab` into another untitled column.
  - In "Other", the fixed keycap cell is sized for `space`, so `.`, `a` and `b` sit about 40pt from their labels while `⇧R`/`⌃S` in the next column are tight.
  - The overlay is now 5 rows of nine ragged columns plus a second band, which is harder to scan than round 1.
- Fix: don't split a group with ≤6 entries. Keep the original 8 titled columns, letting the tallest (Other, 7) set the height. Size the keycap cell per row (min 18pt), not per column.

**N5: The scroll bar is a legacy, always-visible light track in the dark themes.** diff-split, dracula-diff-split: x 1466–1480, y 46–735 is #E7E7E7 / #C2C2C2.
- What's wrong: it's a bright white bar down the edge of a graphite or dracula inspector, the brightest element on screen. Nothing like it exists in the mock.
- Fix: an overlay-style scroller (`NSScroller.Style.overlay`, or `scrollerStyle = .overlay` / `autohidesScrollers`) with a theme-colored knob, hidden until scroll.

### Minor

**N6: The unified diff gutter mixes old and new line numbers.** default, all theme-*, diff-cursor, paper-diff-cursor; x 1440–1475, y 150–400.
- What's wrong: removed lines now show their old number in the same single column, giving `135, 135`, `138, 138` and `209, 202, 210`. That reads as duplicated or out-of-order lines. The mock leaves removed rows blank in unified view; old numbers belong to split view (where they're correct now).
- Fix: blank the number for `-` rows in unified, or use two narrow gutters (old | new), as GitHub does.

**N7: The agent ghost pointer and "claude" tag reuse mbp's blue** (agent, x≈1100, y≈30; status-bar text). The mock does the same, but §12 says the machine is the only accent. An agent in mbp's color reads as "mbp is doing this". Use the neutral text color, or a reserved non-machine agent tint.

**N8: The page tab keeps a white page body in graphite** (page, x 970–1480, y 76–825). §11 says pages render with their own styles, so this is allowed, but a 380pt white slab beside dark panes glares. Inject `color-scheme: dark light` so pages that support dark mode can use it.

**N9: The `terminal` state crops the nvim pane** (`> se`, `once dra`, ruler `140` with `:9` lost; x 680–960, y 40–310). The nvim fixture screen should be regenerated at the pane's real cols, or the state should only change the atlas shell pane. Otherwise the golden shows a defect a real nvim wouldn't have.

### Nits

**N10:** The compare montages in `docs/ux/compare/` are stale. Regenerate them after every approve.

**N11:** The inspector sub-header `atlas  ·  feat/fanout` has a visibly wider gap on both sides of the `·` than the pane header `nvim · fanout.rs`. That comes from mixing SF Pro and SF Mono spaces; use one thin-space separator.

**N12:** `reconnecting to atlas...` uses three periods, while the sidebar uses `reconnecting…`. Use the ellipsis character everywhere.

---

### Still good
- Dimming math, focus line, sidebar density and status-bar hints all hold.
- The paper palette, picker, connect, plugin and page views look intentional.
- Plugin views now feel native: text actions, squares and segmented controls.
