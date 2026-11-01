# mmux QA, round 2 (after the fix round)

All 17 round-1 journeys were re-run in the macOS VM (`scripts/vm-run.sh 'docs/ux/qa/run-journey.sh <j>'`). Three new targeted journeys were added: `j-regress`, `j-regress2`, and `j-regress3`/`j-regress4`. Nothing was run on the host.

- Round-2 evidence: `docs/img/qa/<journey>/*.png`, plus per-step replies in `docs/img/qa/<journey>.log`.
- Round-1 evidence is archived in `docs/img/qa-r1/`.
- No panics in any app log.

## Summary

| | Count |
|---|---|
| Original findings VERIFIED fixed | 26 / 31 |
| NOT FIXED (fully or partly) | 4 (M1, M6, m2, m12) |
| Not re-tested | 1 (m1) |
| DISPUTED rejections | 0 (two accepted with caveats, see B2 and B3d) |
| New findings | 1 major, 11 minor, 4 nits |

Still open, blocker or major:
1. **N1 (major, regression):** clicking a palette row does nothing. The click falls through to the pane underneath and leaves a ghost palette on screen.
2. **M1 (major, not fixed):** horizontal splits still produce 0-column panes with no refusal.

## 1. Original findings

### Blockers

1. **B1 git actions: VERIFIED.**
   - Repro: `j-inspector` steps 33-46 and `j-regress2` 58-73.
   - Stage hunk, stage all (`staged:true`), unstage all and discard (2 files → 1 file) all change state.
   - No error toasts. Discarding with nothing selected gives an info toast: "nothing to act on in this diff".
2. **B2 palette "close": VERIFIED.**
   - Query "close" ranks Close pane, then Close inspector tab, then Close tab.
   - ⏎ closes only the pane.
   - Close tab now asks "⚠ Close tab "1" and its 3 panes" with a Cancel row, and Esc keeps all 3 panes (`j-regress/02-close-tab-confirm`, `04-confirm-then-type`).
   - Rejected point (sidebar keeps the session): accepted. Clicking the session re-attaches (M11).
   - Caveat N12: `⌃S X` still closes a 3-pane tab with no confirm.
3. **B3 plugin form: VERIFIED.**
   - a. Text survives a workspace round-trip ("Draft", `j-regress2/02-after-ws-roundtrip`).
   - b. ⏎ in Title submits and clears the field (`j-extra/12-form-enter`).
   - c. `plugin.act:0` exists, is clickable and submits (`j-plugin/07-submit-click`, `08-cleared`).
   - d. Rejection accepted: after a blur, the pane owns keys.
   - New issue N5: clicking a non-text control hands the keyboard to the pane, which is effectively a blur the user never made.

### Majors

1. **M1 minimum pane size: NOT FIXED.**
   - What works: vertical `⌃S -` ×12 is refused with "no room to split this pane — close or zoom one first" (`j-regress3/03`).
   - Repro of the failure: launch, cancel the connect sheet, then `keys "<C-s>\"` ×10 (`j-regress4`).
   - Expected: a refusal toast at 12 columns.
   - Actual:
     - No toast.
     - `view.windows.0.panes` cols are `0,0,0,0,0,0,0,0,3,11,25,47,47`, with rects 0-8 px wide.
     - Headers overprint ("mbpmbpmbp", `j-regress3/02-split-until-refused`, `j-rapid/01-many-splits`).
   - The 700×450 window also leaves the nvim pane about 4 columns wide (`j-small/01-small`).
2. **M2 resize mode passthrough: VERIFIED.** `x` is consumed. `⌃S` leaves resize mode and arms the prefix (`j-regress` 32-35).
3. **M3 `drag --el handle`: VERIFIED.** It hits `handle:-0` and moves the right split.
4. **M4 driving never ends: VERIFIED.**
   - `driving` is set on click and is null 1.6 s later.
   - Esc and the `user_input` intent clear it (`j-regress` 47-49, `j-agent` 6-16).
5. **M5 `run` errors return ok:true: VERIFIED.**
   - Unknown command and unknown host now return `ok:false`.
   - The unknown ctl `connect` returns `ok:false`.
6. **M6 stale state_after: NOT FIXED (partial).** Three cases are still wrong:
   1. Clicking session "migrate invoices" reports `pane:null`, but a forge pane opened (`j-regress` 72-75).
   2. Clicking a diff hunk reports `focus:"inspector:diff"`, but `STATE focus` immediately after is `pane` (`j-inspector` 47-48).
   3. Clicking a palette row reports `palette_open:true` with a different pane (see N1).
7. **M7 picker elements: VERIFIED.** `picker.host:atlas` and `picker.item:0` are clickable and open the resource.
8. **M8 tab overflow: VERIFIED.**
   - The strip truncates tabs and shows a "+1"/"+2" badge, and "+" stays visible.
   - Nit N14: "+" has no element id. `click 1458,21` hits `insp`.
9. **M9 PR and log never load: VERIFIED.** Both load. N6 covers the PR rendering.
10. **M10 prompts: VERIFIED.**
    - `⌃S ,` and palette "rename tab" open the "New name for tab N" prompt, and rename works ("build").
    - An empty ⏎ keeps the prompt open.
    - `⌃S wn` opens the "Branch for the new worktree" prompt and creates `feat/qa-x` (`j-regress3/05-worktree`).
11. **M11 dead sessions and blank workspaces: VERIFIED.**
    - Empty states appear: "No panes in ledger-api · 2 sessions are listed…".
    - A session click switches to ws2 and attaches a forge pane.
12. **M12 small window: VERIFIED.**
    - The sheet, palette, which-key and picker all fit at 700×450 (`j-small/*`).
    - See N10 for the remaining issues.
13. **M13 prefix in the palette: VERIFIED.**
    - `⌘K ⌃S h` shows "⌃S h → Focus left" (key_lookup) and the prefix is not armed.
    - Side effect: N3.
14. **M14 toasts never expire: VERIFIED.**
    - Duplicate `bogus-a` errors are deduped.
    - Two toasts were gone after 9 s (`j-regress` 44-45).

### Minors

| # | Verdict | Evidence |
|---|---|---|
| m1 picker item can't open | NOT RE-TESTED | design.html opened from picker; design.md not tried |
| m2 non-worktree raw error | **NOT FIXED (wording)** | No raw error, but a clean worktree shows "0 files +0 −0 **Stage all**" (button live), not the claimed "No changes" (`j-regress3/01`, `j-selection/06-drag-nvim`) |
| m3 OTP input | VERIFIED | 6 boxes, letters dropped ("48"), overflow capped at 6, ⏎ connects (`j-connect/02-06`) |
| m4 phantom ws 9 | VERIFIED | ws9 gone after leaving |
| m5 ghost panes | VERIFIED | `panes` = `[]` after closing all |
| m6 palette outside click / global keys | VERIFIED | outside click closes; `⌘K ⌃⌥2` closes and switches. But see N1 |
| m7 selection | VERIFIED | double-click selects `pane::lagging_client_gets_resync`; click clears (`j-selection/08`, `03`) |
| m8 zoom indicator | VERIFIED | header "zoomed", status "⌃S z unzoom" |
| m9 empty states | VERIFIED | panes + inspector empty states; `⌃S r` with no panes → "no panes to resize" |
| m10 pane refs | VERIFIED | `read-pane atlas` works; bad ref explains the syntax |
| m11 non-JSON drive line | VERIFIED | replies `{"ok":false,"error":"unknown command \`not\`"}` |
| m12 config toast | **NOT FIXED (partial)** | message has `\n`, so the toast shows "TOML syntax: invalid table header…" and hides the file:line and "Kept the last good config" (`j-extra/05-broken-config`) |
| m13 plugin focus | VERIFIED | `focus` = `plugin:todo`, `text_field` = `plugin.field:title` |
| m14 hints vanish | VERIFIED | "⌘K commands · ⌃S keys" persists |

## 2. New findings

### N1. Palette row click doesn't run the row, and leaves a ghost palette (MAJOR, regression)

Repro (`j-regress3` 1-10, `j-regress4`):
1. `⌘K`, type "zoom" (row 0 is "Zoom pane").
2. `click --el palette.item:0`.

Expected: zoom runs and the palette closes.

Actual:
- `hit: palette.item:0`, but the click falls through to the pane under it: focus moved from atlas to mbp.
- The zoom is not applied (`zoomed:null`).
- `palette.open` stays true and the palette stays drawn while `focus:"pane"`.
- Esc returns `passthrough`, sending Esc to the terminal, and the palette stays.
- The ghost stays over later screens (`j-regress3/02`, `03`, `04`).
- Only `⌘K` then `Esc` clears it.

Likely cause: the m6 outside-click change treats a row click as an outside click.

### N2. Burst splits in an empty workspace create one tab per split (minor)

Repro: `⌃S X` to empty ws1, then one `keys` call with `<C-s>\` ×8 (`j-regress` 19-26, `06-split-until-refused`).

Expected: one tab with 8 panes, or a refusal.

Actual: 8 tabs ("1"…"8"), each with one mbp pane with an empty header.

The same keys sent one per command split correctly (`j-regress3` 18-21). This affects agents and fast typists.

### N3. ⌃S is inserted as literal text inside a palette prompt (minor)

Repro: `⌃S ,`, ⏎ on the empty prompt (it stays open), `⌃S wn`, type "feat/qa-x", ⏎.

Actual: the tab is renamed "⌃S wnfeat/qa-x" (`j-regress` 63-66, `17-worktree-created`).

The M13 key-lookup behaviour should not apply in prompt mode. Either the prefix should work there, or it should be ignored.

### N4. Hunk click opens an editor pane and steals focus; state_after says the inspector (minor)

Repro: click `insp.diff.hunk:<id>`.

Actual:
- A new atlas pane opens at `fanout.rs line 210` and takes focus.
- state_after says `inspector:diff`.
- Typing `s` then `u`, meant to stage or unstage, goes to that pane ("$ su", `j-inspector/16`, `17`).

A single click on a hunk should select it and keep the inspector's keys. Opening the file should be double-click.

### N5. Clicking a plugin choice control gives the keyboard to the terminal (minor)

Repro: plugin-form, click `plugin.field:pri`, type "abc".

Actual: the result is `passthrough` and "bc" appears in the forge shell (`j-extra/15-tab-in-field`). This is a silent misfire.

### N6. PR tab renders raw markdown (minor)

The PR tab shows "# #14 pty…", "## Summary" and "- One reader…" as plain text (`j-inspector/03-pr`). design.html renders correctly.

### N7. Required Title empty → submit is silent (minor)

Repro: clear Title, click Add todo.

Actual: no inline error and no toast (`j-plugin/09-submit-empty`). The user can't tell whether anything happened.

### N8. `approve --group bogus` returns ok (minor)

The reply is `{"approved":["bogus"]}`. An unknown group should be `ok:false` so typos don't pass silently.

### N9. Signed-out host can't be reconnected from the sidebar (minor)

Repro: Esc the prod-box sheet, `approve pointer`, `click sidebar.host:prod-box`.

Actual: `connect` stays null, nothing happens, and the host keeps showing "signed out" (`j-extra/03b`). Expected: the connect sheet reopens.

### N10. Small window chrome (minor)

At 700×450:
- The sidebar host row "prod-box" overprints "signed out" ("prod≡boxsigned out").
- Panes fall below MIN_COLS (the nvim pane is about 4 columns).

Evidence: `j-small/01-small`, `03`.

### N11. Changes "Stage all" is live on an empty diff (minor)

This is part of m2. "0 files +0 −0 Stage all" shows a clickable button with nothing to stage.

### N12. `⌃S X` has no confirm (minor, consistency)

The palette path confirms "Close tab and its 3 panes", but the prefix key kills all 3 panes immediately (`j-regress/05-prefix-X`).

### Nits

1. **N13:** A session click opens a forge pane whose header has no cwd or branch. New mbp panes from splits have empty headers.
2. **N14:** The inspector "+" (new tab) has no element id, so it can't be targeted by ctl.
3. **N15:** `shot --out /nonexistent/dir/x.png` reports "volume is read only" instead of "no such directory".
4. **N16:** `⌃S R` reload gives no feedback toast.

## 3. Rejected items

1. **B3(d):** accepted. After a real blur, the pane owning keys is correct. N5 is the real problem: a blur happens on click without the user intending it.
2. **B2 sidebar session kept:** accepted. A click re-attaches.
3. **V20, V23, V28:** not in QA scope. Not re-checked.

## Verdict

Large improvement. All 3 blockers and 12 of 14 majors are verified fixed, and there are no crashes.

Not shippable as-is because of two items:
1. **N1**, a palette-row click regression that also leaves a stuck overlay eating Esc.
2. **M1**, horizontal splits still reach 0 columns.

Fix those two and M6's stale state_after, and the rest is polish.
