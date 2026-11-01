# Final visual review, round 3

Inputs: the "Round 2" sections of `docs/ux/FIXES-final.md` and the 44 goldens in `app/Tests/approved/` (nightfall added). Coordinates are in points (1480x860). No GUI was run.

**Verdict: not approved.**
- Every Swift/Rust item from round 2 is fixed in the images: which-key, wrap, scroll bar, connect contrast, attention text, the unified gutter and the agent color.
- But the new machine palettes (the V8 fix) are a **major regression in beauty, theme identity and legibility**. Machine color is the app's primary visual cue (§11, §12), so I can't approve until it's reworked.

## Open items

| | |
|---|---|
| Blockers | 0 |
| Majors | **3**, all palette: R1, R2, R3 |
| Minors | 3: R4, R5, R6 |
| Nits | 1: R7 |

## Part 1: open items from round 2

| # | Status | Evidence |
|---|---|---|
| V7 / N2 connect sheet color and Verify contrast | **VERIFIED** | Graphite: Verify is a white label on #1563e3 (≥4.5:1). The sheet, the sidebar `connecting…` and the dots all use the full color. Paper's Verify is legible but ugly; see R2. |
| V8 meaning vs machine collisions | **VERIFIED as a collision fix · DISPUTED as a solution** | The collisions are gone (CIEDE2000 ≥30 from ok/warn/err/del). But the constraint set leaves "only 4 hues per theme" and produces R1–R3. See the dispute below. |
| V22 / N1 "needs input" | **VERIFIED** | The `keymap engine` row reads `needs input · feat/k…` with the attention in the waiting color, in all themes (x 58–200, y 149). |
| V31 / N4 which-key | **VERIFIED** | Groups stay whole (Focus h/j/k/l together), every column is titled, and the keycap cell is sized per entry. Leftovers are in R5. |
| N3 split-diff wrap | **VERIFIED** | Continuations hang 2 cells past the line's own indent (`self.state =` → `State::` → `Lagging;`). In a 24-cell half column, 3-line statements are unavoidable; see R6. |
| N5 scroll track | **VERIFIED** | Overlay scroller. The x 1465–1480 band is the plain surface color in all 4 diff-split themes. |
| N6 unified gutter | **VERIFIED** | `-` rows carry no number (diff-cursor, default). |
| N7 agent color | **VERIFIED** | The ghost pointer, the "claude" tag and the driving text are neutral fg, not a machine color. |
| N8 page in dark themes | **VERIFIED (as designed)** | `design.html` has no dark variant, so it keeps its own white styles (§11). Acceptable. |
| N9 `terminal` crops nvim | **REJECTED, accepted with action** | FIXES agrees the ui-test state should change only the atlas shell pane. Make that one-line ui-test change; it's still open. |
| N10 stale montages | **VERIFIED** | Regenerated. |
| N11 `·` gap | **VERIFIED** | `atlas · feat/fanout` spacing now matches the pane header. |
| N12 `...` vs `…` | **NOT FIXED** | `reconnecting to atlas...` (reconnecting, x≈420, y 14) still ends in three dots. FIXES says Swift truncation adds them; the string fits, so it shouldn't be truncated at all. Nit. |

### The V8 dispute
The round-2 fix met V8's ΔE constraint, but it did so by banning every hue within 40° of ok, warn, err and del. That removes orange, amber, yellow, green and red, leaving blue, cyan and magenta. Three spec problems follow:

1. **It contradicts §12's own text.** design.html l.667: "the focused pane (atlas) has an **amber** line above it". The `[hosts.<name>] color` example in §11 is also `#f0b36a` (amber). The machine palette is meant to be warm and varied.
2. **"A 5th host reuses slot 0"** breaks §11's "colors are taken in order from the theme's machine palette, **stable per host_id**". In practice two machines would share a color, and machine color is "the main color cue" (§11). Five or more hosts is a normal fleet.
3. **The rule I asked for was distance from meaning colors at dot size, not hue exclusion zones.** Amber at ΔE00 ≥ 30 from the warn yellow, or a green at ≥ 30 from ok/add, is entirely achievable with lightness and chroma separation, and the mock does exactly that.

Recommended rule:
- ≥ 6 slots per theme.
- CIEDE2000 ≥ 25 from each meaning color, and ≥ 20 between machine slots.
- L between 55 and 80 on dark themes (35–55 on paper).
- C ≥ 35.
- ≥ 3:1 contrast against the sidebar and the status bar.
- Theme-specific hues (Dracula's own orange/pink/purple/cyan, Nightfall's palette) rather than one search output reused across all four themes.

## Part 2: new findings

### Major

**R1: Every theme now has the same neon-magenta / cyan identity, and it's loud.**
- Images: default/theme-graphite, theme-dracula, theme-nightfall, theme-paper. Focus line x 157–455, y 0–2. Sidebar dots x≈213, y 66.
- What's wrong:
  - atlas is #c011ac / #d614cd / #fc18bc / #d943ed (C 84–96 magenta) and mbp is cyan in all four themes. The four themes no longer have their own machine palettes, and Dracula and Nightfall lose their character.
  - A 2px saturated magenta line across the hero pane is the loudest element on screen. That's against §12 "Minimal and quiet" and the mock's amber.
  - Graphite's mbp #2dbcfb, forge #0f7e87 and prod-box #1563e3 all sit at LCh hue 208–291. That's three blues and cyans, told apart only by lightness at 6pt (x≈13, y 770–840).
- Fix: per-theme palettes under the rule above. Atlas returns to a warm amber/orange the way the mock and §12 describe it.

**R2: Paper uses near-black "colors".**
- forge is #022c59 (L18, navy-black) and prod-box is #293701 (L21, olive-black).
- Effects:
  - As 6pt dots they read as black (theme-paper sidebar x≈287, y 170/260; pane header x≈690, y 495; tabs `design.html`/`log`).
  - They're indistinguishable from the ● *running* status glyph, which is also a dark grey dot (x≈57, y 90). That's an outright §12 conflict between machine dot and status glyph.
  - paper-connect's primary button becomes a muddy olive-black slab with an olive OTP focus ring.
- Fix: paper slots at L 35–55 with real chroma, e.g. a teal and a burnt orange. No slot darker than L 30.

**R3: Only 4 slots, so a 5th host repeats a color.** See dispute point 2. This is a correctness bug against §11, not a matter of taste: two hosts with one color makes "which machine is this pane on" ambiguous everywhere. It needs ≥ 6 slots, or a deterministic fallback that varies lightness. Add a test with 6 hosts.

### Minor

**R4: Low-lightness slots fade on dark surfaces.** Graphite forge #0f7e87 (3.4:1) and prod-box #1563e3 (3.1:1), Nightfall forge #117e84 against the #0f1a1c sidebar.
- They pass 3:1 exactly but look muddy beside the bright mbp cyan (7.7:1). The set feels uneven: one bright, three dim.
- Aim for the four or six slots to sit within about 10 L of each other.

**R5: The which-key "Other" group sits alone in a second band** (whichkey, x 230–560, y 660–815). That leaves about 70% of the overlay's lower half empty, and the overlay now covers 0.42 of the window height.
- Within "Other" and "Tabs", the label x shifts with keycap width: `space` → `Command palette` at +22pt, `⇧X` → `Close tab` at +3pt. The labels are ragged.
- Fix: put Other in the first band as an 8th column (it fits at 1480pt), and use one keycap cell width per column.

**R6: At the 380pt inspector, split view wraps nearly every changed line into 2–3 rows** (diff-split, x 970–1480). The wrap is correct now, but the view is mostly wrap fragments.
- Suggest: auto-fall back to unified when the half-column is under about 40 cells, with a status hint `split needs a wider inspector`, or start the split at that width.

### Nit

**R7:** `reconnecting to atlas...` uses three dots instead of `…` (carried over from N12).

---

### Still good
- Pane states, plugins, page, picker and palette look intentional in all four themes.
- Status-bar hints and dimming are good.
- The meaning colors (ok, FAILED, add/del, waiting) are now clean and readable in every theme.
