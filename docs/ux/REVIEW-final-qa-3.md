# mmux QA, round 3 (after fix round 2, frozen core)

## Scope

1. All 19 journeys re-ran in the macOS VM. Every run returned rc=0 and no app log contains a panic.
2. Two new probes were added and run in the VM: `j-r3probe` and `j-r3form`.
3. Evidence locations:
   - Round 3: `docs/img/qa/<journey>/` and `docs/img/qa/<journey>.log`.
   - Round 2 (archived): `docs/img/qa-r2/`.
   - Round 1 (archived): `docs/img/qa-r1/`.

## Journey changes, and why

1. **`⌃S X` now asks to confirm.** `j-regress` and `j-regress3` send `STATE palette.confirm` and then ⏎ after it. This is the N12 fix.
2. **`⌃S ]` has no binding.** In `j-regress2` the inspector-tab round trip now clicks `insp.tab:diff` and then `insp.tab:plugin-todo.add`. The old `⌃S ]` line stays in place as an unbound probe.
3. **`s`/`u` now act on the diff.** In `j-inspector`, step 49's `s` stages hunk `0f21e90c…`, so the hard-coded click on that hunk at step 55 now fails. That failure is expected. A `find role:hunk` step was added to list the live hunk ids.
4. **`j-regress4` gained:**
   - a vertical burst with pane sizes;
   - a burst from an empty workspace;
   - a prompt-then-prefix check;
   - a `find insp.add` check;
   - a which-key shot.

## Remaining `ok:false` replies

All of these are deliberate probes, except the four listed in N17–N19:
- `bogus*` commands and hosts.
- `<C-q-z>` key spec.
- `nonexistent:el` element.
- `theme` and `connect` commands.
- An unknown fixture switch.
- Unapproved offscreen groups.
- `approve bogus`, which is now correctly `ok:false`.
- `sheet.connect.cancel` after the host is already connected.
- `plugin.field:pri=3`, which was never a valid id.

## 1. Items that were open after round 2

| # | Verdict | Repro / evidence |
|---|---|---|
| **N1** palette row click (major) | **VERIFIED** | Typed "zoom" then clicked `palette.item:0`: zoom runs, palette closes, focus stays on atlas (`j-regress3` 5-8, `01-click-palette-row`). Clicking straight after ⌘K also works (`j-r3probe` 2-3, 8-10). One flake remains, see N17 |
| **M1** min size, both directions (major) | **VERIFIED** | 10× `⌃S \` gives cols `[26,25,47,47]` plus the "no room to split this pane" toast. 12× `⌃S -` gives rows `42/19/9/10` plus the toast. Nothing goes below 12 cols or 4 rows (`j-regress4` 1-16). Small window keeps panes ≥ 15 cols (`j-small/01`) |
| **M6** stale state_after | **VERIFIED** | Session click reports `pane:"forge/…"` (`j-regress` 75). Hunk click state_after and `STATE focus` both say `inspector:diff` (`j-inspector` 47-48). Palette click state_after matches (`palette_open:false`) |
| N2 burst splits make tabs | VERIFIED | Empty workspace + 8× `⌃S \` gives 1 tab with 3 panes (51/24/23) plus a refusal toast (`j-regress4` 22-24, `04-burst-from-empty`) |
| N3 ⌃S typed into a prompt | VERIFIED | Rename prompt open, then `⌃S wn` switches to the worktree prompt; `feat/r3` is created and the tab name is untouched (`j-regress4` 26-32) |
| N4 hunk click steals keys | VERIFIED (rejection accepted) | Single click still opens nvim, which is spec'd, but focus stays on `inspector:diff`. `s` and `u` are `consumed` and stage the hunk (`j-inspector` 47-51) |
| N5 choice control → terminal | VERIFIED | Click on Priority gives focus `plugin:todo`; `abc` is swallowed; Tab moves to `plugin.field:list` (`j-extra` 57-61) |
| N6 PR raw markdown | VERIFIED | Headings, bullets and code render (`j-inspector/03-pr`) |
| N7 silent empty submit | VERIFIED | Title gets a red outline and "required" (`j-plugin/09-submit-empty`) |
| N8 `approve bogus` | VERIFIED | `ok:false` and the valid groups are listed |
| N9 signed-out host click | VERIFIED | Connect sheet reopens and focus goes to `sheet` (`j-r3probe` 42-43, `06-prodbox-click`) |
| N10 small-window chrome | VERIFIED | Host row truncates to "prod-box corp · s…" |
| N11 / m2 Stage all on a clean diff | VERIFIED | Summary reads "No changes" and there is no Stage all (`j-r3probe/03-hunk-s`) |
| N12 `⌃S X` without confirm | VERIFIED | Shows "Close tab "1" and its 6 panes" (`j-regress/05a-prefix-X-confirm`) |
| N13 empty pane headers | **PARTIAL** | Split panes now show `~`. Two cases are still wrong. A session-click pane shows `cwd:"~"` and `branch:null` instead of the session's worktree on chore/invoices-v2. New issue N18 is related |
| N14 "+" has no id | **DISPUTED** | Swift says it reports `insp.add`, but `find insp.add` returns `[]` and `find insp` lists no add button. Agents still can't target it. The fix is split across the Swift and Rust ownership boundary and never landed |
| N15 shot to a missing dir | NOT FIXED (nit) | Still says "volume is read only" |
| N16 reload feedback | VERIFIED | Toast reads "config.toml unchanged" |
| m12 config toast | VERIFIED | "TOML syntax: invalid table header — config.toml:8. Kept the last good config." |
| m1 picker design.md | Accepted on the r1 test | Not re-driven |

Round-1 items that were already verified (B1-B3, M2-M5, M7-M14, m3-m11, m13, m14) were re-run with no regressions.

## 2. New findings

### N17. A palette row click sometimes fails with "has no frame yet" (minor)

1. Repro: `j-regress4` 5-6. Run a burst of splits, take a shot, press ⌘K, then 0.4 s later `click --el palette.item:0`.
   - Result: `ok:false`, "element `palette.item:0` has no frame yet".
   - The same sequence in `j-r3probe` worked. It is intermittent, and it hits agents, not people.
2. Related: `j-palette` 66 clicks a row while the palette is closed and gets the same "no frame yet" message. It should say "palette is not open".

### N18. A new worktree pane's path is garbled (minor)

1. Repro: in an empty tab (cwd `~`), `⌃S wn` then `feat/qa-x` then ⏎.
2. The pane header reads `~/../~.worktrees/feat/qa-x` (`j-regress` 88-90).
3. The worktree root is derived from `~` instead of the repo.

### N19. Plugin text fields have no caret editing (minor)

1. Repro (`j-r3form`): click Title, type `abcd`, press `<BS><BS>` (gives `ab`, which is correct), then `<Left>X<Del>`, then ⌘A, then type `Z`.
2. Result: `abXZ`. ←, Delete and ⌘A are all ignored, so a typo in the middle can't be fixed.
3. After Tab or ⇧Tab into a field, `<D-a><BS>` returns `ignored` and "Draft" stays (`j-regress2` 21, `04-cleared`). The next ⏎ then submits the stale text.

### N20. A picker shot timed out once (nit, flaky)

1. `j-picker` 17: `SHOT 07-no-results` returned "app did not answer (timeout)". The next step answered.
2. It did not reproduce in two attempts (`j-r3probe` 15-16).
3. The no-results picker also has no "No matches" empty state, only a blank list.

## 3. Rejections

1. **N4 single click opens nvim:** accepted. It is spec'd, and the keyboard now stays on the diff.
2. **N14 is REJECTED by Swift, yet the core element tree has no `insp.add`:** disputed. Someone has to own it.
3. **N9 nvim fixture crop:** accepted. It is a fixture artifact.

## Verdict

**Shippable**, with no blockers and no majors open.

- Every round-2 blocker and major is verified fixed, including the two majors: N1 palette row click and M1 minimum pane size in both directions.
- What remains is minor polish: N13, N14, N17-N19.
- Highest value next: N19 (caret editing in plugin fields), then N18 (worktree path).
