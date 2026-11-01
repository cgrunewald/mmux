# Final visual review, round 4

Inputs: the "Round 3" sections of `docs/ux/FIXES-final.md`, `docs/ffi-api.md` §7.3, and the 44 goldens re-shot at 16:09. No GUI was run on the host.

**Verdict: APPROVED.** 0 blockers, 0 majors. There are 3 minor items and 1 nit, which can be done as follow-ups.

## R1–R6 from round 3

| # | Status | Evidence |
|---|---|---|
| R1 neon magenta and cyan in every theme | **VERIFIED** | Each theme now has its own palette: mbp blue, atlas amber/copper, forge green, prod-box rose. atlas's focus line is a quiet warm 2px line, as in the mock and §12 l.667. Dracula reads as Dracula (orange #da892b, pink #e448a5) and nightfall is softer. |
| R2 paper near-black slots | **VERIFIED** | Paper is now mbp navy #055987, atlas burnt orange #9b4004, forge teal #0594a3 and prod-box rose #d95ba7. All are distinct from the grey ● running glyph at sidebar zoom, and none is darker than L 36. |
| R3 only 4 slots | **VERIFIED** | 6 slots, enforced by `theme::six_hosts_get_six_colors`. |
| R4 uneven lightness | **VERIFIED** | Dark-theme slots sit within L* 56–66. The four sidebar host dots now carry equal weight in graphite, dracula and nightfall. |
| R5 which-key | **VERIFIED** | One band with 8 titled columns. Labels in each column share an x position. The overlay shrank to about 0.24 of the window height. |
| R6 split wrap at 380pt | **VERIFIED** | Below 40 cells per half the view falls back to unified, with a faint line `Split view needs a wider inspector · showing unified`. Good copy, and it doesn't shout. |
| N9 `terminal` crop | **VERIFIED** | The state zooms atlas, and the header shows `zoomed` plus `⌃S z unzoom` in the status bar. No cropped nvim. |
| R7 `...` | **Rejection accepted** | It's the SF Pro U+2026 glyph at 11.5 medium, not three periods. |

### The ΔE ≥ 20 relaxation
Accepted. The search table shows that ≥ 25 is infeasible without muddy slots. Keeping ≥ 25 between amber and warn covers the one pairing that matters (atlas against the "needs input" ◆). In the images, waiting and atlas are clearly different in all 4 themes:
- yellow vs copper in graphite
- lime-yellow vs khaki in nightfall
- ochre vs burnt orange in paper

## Palette judgment

| Theme | Beauty and character | Dots (6pt) | Focus line and headers |
|---|---|---|---|
| graphite | Calm, warm-cool balance. atlas copper #b87750 is a touch dusty next to the mock's brighter amber (minor P1). | All 4 are separable. | Good. |
| dracula | The best of the four: its own orange, pink and cyan. | Good. | Good. |
| nightfall | Coherent, but atlas khaki #aa7e46 reads slightly brown on the teal-black surface (minor P1). | Good. | The line is subtle but visible. |
| paper | Editorial and grown-up. | navy mbp vs teal forge is the closest pair, still separable at 6pt (minor P2). | The burnt-orange line is clear. |

## Remaining (non-blocking)

1. **P1, minor:** atlas slot 1 in graphite and nightfall could gain about 6–8 L* and some chroma, moving it toward the mock's #f0b36a family, while keeping ≥ 25 from warn. It's mainly taste; the warmer amber is the product's signature cue.
2. **P2, minor:** paper's slot 0 navy and slot 2 teal are both blue-green family dots. If a palette pass happens, push slot 2 greener (toward hue ~170°) or lighten slot 0.
3. **P3, minor:** `docs/ux/compare/` montages: re-run `MONTAGE_ONLY=1 scripts/ux-compare.sh` after this final approve so the docs match the goldens.
4. **P4, nit:** the which-key "Git" column holds one entry, `New worktree…`. Merge it into Tabs or Panes when the keymap grows.

## Overall
All 33 original findings and the round 2 and 3 regressions are resolved or accepted. The app now matches the mocks in layout and density, holds §12's rules (machine is the only accent, no chrome in panes, the status bar shows keyboard state), and reads well in all four themes.
