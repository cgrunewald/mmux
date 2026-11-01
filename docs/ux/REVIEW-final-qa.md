# mmux final QA / interaction review

Date: 2026-11-30. Build: `app/build/mmux.app` (prebuilt). Everything was driven inside the macOS VM (`scripts/vm-run.sh`), offscreen, with fixture `crates/mmux-ffi/fixtures/three-hosts.json`.

## How to reproduce

- Runner: `docs/ux/qa/run-journey.sh`. It uses the `scripts/ui-test.sh` grammar plus `SHOT name`, `STATE [path]`, `TREE`, `CFG <toml>`, `SIZE WxH` and `SH <bash>` (`$CFGFILE` is the live config).
- Run a journey: `scripts/vm-run.sh 'docs/ux/qa/run-journey.sh j-palette'`.
- Journeys: `docs/ux/qa/j-{explore,palette,prefix,resize-focus,workspace,picker,connect,inspector,plugin,selection,agent,rapid,theme,small,extra}.steps`.
- Evidence:
  - Shots: `docs/img/qa/<journey>/<shot>.png`
  - Ctl replies, one JSON line per step: `docs/img/qa/<journey>.log`
  - Action log: `docs/img/qa/<journey>.ctl.log`
- "step N" is the N-th line that produces output: steps file lines minus comments, `SLEEP`, `CFG`, `SIZE` and `SH`.
- No panics or crashes appeared in any log. Stderr held only the ctl-socket banner plus the two lines from my own bad input (see m11).

Totals: **3 blocker · 14 major · 14 minor**.

---

## Blockers

### B1. Every git action in the Changes tab fails, but ctl reports success
- **Repro:** `j-inspector` steps 33–57:
  - click `insp.diff.stage:<h>`
  - click `insp.diff.stage_all`
  - `run "git discard hunk"`
  - focus the inspector, then press `s` / `u`
  - click `insp.diff.hunk:<h>` (nvim open)
  - double-click `insp.diff.file:…`
- **Expected:** the hunk or file is staged, unstaged or discarded, and the summary changes. Hunk click opens nvim at the hunk.
- **Actual:**
  - Each action only raises an error toast: `git stage: no worktree at ~/src/mmux.worktrees/feat-fanout` (likewise for unstage, discard and `nvim open`).
  - The summary stays `2 files · +14 −3`.
  - `insp.diff.unstage_all` never exists.
  - Every ctl reply is `ok:true`.
- **Evidence:** `docs/img/qa/j-inspector/10-staged-hunk.png`, `16-hunk-click.png` (5 stacked error toasts); `j-inspector.log` step 56.
- **Note:** this may be a fixture gap, but the fixture is the stated reproduction of the mocks, so the whole stage/unstage/discard/nvim journey cannot be exercised.

### B2. Palette "close" + ⏎ destroys the whole tab, with no confirmation or undo
- **Repro:** `j-palette` steps 27–32: `<D-k>`, type `close`, `<CR>`.
- **Expected:** close the focused pane, the obvious meaning, or at least confirm before closing 5 panes.
- **Actual:**
  - "Close tab" ranks above "Close pane", so ⏎ closes the tab with all 5 panes.
  - The pane area goes blank with no empty state and no hint.
  - The sidebar still lists the dead sessions.
  - The status bar loses its machine.
  - `state.panes` keeps a ghost exited entry with `pane:null`.
- **Evidence:** `j-palette/10-close-query.png` → `11-closed.png`.

### B3. Plugin form cannot be submitted, and typed input is lost
- **Repro:** `j-plugin` steps 1–22; `j-extra` steps 38–43.
- **Expected:** typed values survive inspector toggles, ⏎ or a click on "Add todo" submits, and `plugin.act:0` is clickable by ctl.
- **Actual:**
  - (a) After typing "Buy oat milk & bread <script>", `⌃S i` ×2 (hide/show inspector) wipes the field back to the placeholder.
  - (b) ⏎ in a focused field does nothing: no submit, no toast, focus drops.
  - (c) `click --el plugin.act:0` fails with "element `plugin.act:0` has no frame yet", although the button is drawn. `find` returns it with `rect:null`.
  - (d) After a blur, Tab and ⏎ pass through to the terminal pane.
- **Evidence:** `j-plugin/03-typed-more.png` vs `05-tab.png`; `j-extra/12-form-enter.png`; `j-plugin.log` step 22.

---

## Major

### M1. No minimum pane size
- **Repro:** `j-resize-focus` steps 2–9: `<C-s>r`, then `L`×20, then `H`×40. Also `j-rapid` step 1: 12 × `⌃S \`/`⌃S -`.
- **Expected:** panes stop at a minimum number of columns and rows.
- **Actual:**
  - Panes shrink to a sliver: the journal shows ratios `0.018/0.982`.
  - With many splits, panes overlap and header text overprints ("atlasatlas atlas").
  - `=` (balance) does not recover the layout.
- **Evidence:** `j-resize-focus/03-resize-right-max.png`, `04-resize-left-max.png`; `j-rapid/01-many-splits.png`, `02-resize-storm.png`.

### M2. Resize mode passes unbound keys through to the pane
- **Repro:** `j-resize-focus` step 13: in resize mode, press `x`.
- **Expected:** §13 says non-main modes don't fall through, so the key should be swallowed or ignored.
- **Actual:** `{"key":"x","result":"passthrough"}`, so `x` is typed into the shell while the mode stays `resize`.
- **Evidence:** `j-resize-focus.log` step 13.

### M3. `drag --el handle:-0` grabs the other split handle
- **Repro:** `j-resize-focus` step 44.
- **Expected:** the vertical handle moves to x=500.
- **Actual:**
  - The reply reports `hit: handle:1-0`.
  - The element's centre (644.5, 417) lies where the two handles cross, so the horizontal handle moves a few points and the vertical one stays put.
  - `click/drag --el` should press inside the element, not at a point another element owns.
- **Evidence:** `j-resize-focus/14-drag-handle.png`; log step 44.

### M4. The "driving" indicator never ends
- **Repro:** any ctl pointer action, for example `j-agent` steps 1–16 or `j-workspace` step 23.
- **Expected:** the ghost pointer and the "claude is driving · …" line show while the action happens, then clear.
- **Actual:**
  - `driving:true` and the status line stay up for the rest of the session, minutes later and across workspaces.
  - A plain `move`/hover already claims "opening design.html from forge".
  - Text from `say` also never clears.
  - Only a `user_input` intent clears it. `keys <Esc>` from ctl does not (by design, synthetic), so a scripted agent cannot release control.
- **Evidence:** `j-workspace/09-split-empty-ws.png`, `10-close-in-ws3.png`; `j-agent/08-badhost.png`.

### M5. Errors from `ctl run` come back as `ok:true`
- **Repro:** `j-agent` steps 23 and 26: `run "bogus-command --x"`, `run "split right --host nosuchhost"`. Also every git error in B1.
- **Expected:** `ok:false` with the error, so agents can react.
- **Actual:** `ok:true`. The error only shows as a toast, and `theme dracula` behaves the same way.
- **Evidence:** `j-agent.log` steps 23–28.

### M6. `state_after` and `hit` don't match what happened
- **Repro:**
  - `j-prefix` step 37: `⌃S c` replies `tab:"1"` and the old pane, but the UI shows new tab 2.
  - `j-workspace` step 27: `⌃S \` replies `pane:null`, but a pane was created.
  - `j-connect` steps 1, 5 and 7: `type` into the OTP field replies `hit:"pane"`.
  - `j-plugin` step 8: `type` into the form field also replies `hit:"pane"`.
- **Expected:** §14 says the reply should confirm the action landed.
- **Actual:** the replies lag one dispatch behind or name the wrong target.
- **Evidence:** `j-prefix/15-new-tab.png` vs `j-prefix.log` step 37.

### M7. Picker exposes no elements to ctl
- **Repro:** `j-picker` steps 3 and 8.
- **Expected:** `picker.host:<name>` and `picker.item:<i>` exist in the tree, as ffi-api.md says.
- **Actual:** `TREE` while the picker is open contains no `picker.*` ids. `click --el picker.host:atlas` fails with "no element".

### M8. Inspector tab strip overflows the window and covers "+"
- **Repro:** `j-picker` step 12 (open design.md), then step 24 (`click 1458 21`).
- **Expected:** tabs scroll or shrink, and "+" stays reachable.
- **Actual:** the 5th tab is drawn past the right edge, and the click meant for "+" hits `insp.tab:file`.
- **Evidence:** `j-picker/06-opened.png`, `10-plus.png`.

### M9. PR and log tabs never load
- **Repro:** `j-inspector` steps 4–9.
- **Expected:** PR #14 and the log tail render, or show a visible loading state or error.
- **Actual:** `content.type == "loading"` forever, and the body is blank with no spinner.
- **Evidence:** `j-inspector/03-pr.png`, `04-log.png`.

### M10. Prompt commands do nothing
- **Repro:**
  - `⌃S ,` (`j-prefix` step 45)
  - palette "Rename tab" (`j-extra` step 18)
  - `⌃S w n` (`j-rapid` step 19)
  - palette "New worktree" (`j-extra` step 25)
- **Expected:** a rename or worktree prompt sheet.
- **Actual:** nothing: no prompt, no toast, and Esc afterwards passes through to the pane.
- **Evidence:** `j-prefix/18-rename-tab.png`, `j-rapid/07-worktree-fast.png`.

### M11. Sidebar sessions are dead ends, and empty workspaces are blank
- **Repro:** `j-workspace` steps 1–4 and 23.
- **Expected:** clicking "migrate invoices" focuses or attaches it. Workspaces 2 and 3, whose sessions are listed, show their panes, or at least an empty state with a hint.
- **Actual:**
  - The click does nothing: the workspace stays 3 and there is no pane.
  - Workspaces 2 and 3 render a plain grey rectangle.
- **Evidence:** `j-workspace/01-ws2.png`, `02-ws3.png`, `08-click-session.png`.

### M12. Popovers and chrome don't fit the window
- **Repro:** `j-connect` step 15 (`⌘K` with an empty query); `j-small` (`SIZE 700x450`).
- **Expected:** popovers cap their height and scroll, and chrome reflows at small sizes.
- **Actual:**
  - The palette list runs off the bottom of the window ("Previous agent" is cut in half).
  - At 700×450:
    - which-key loses whole columns on the right
    - the picker is cut off
    - the sidebar host list overprints the workspace list
    - the pane header path overprints itself
    - panes are 13 columns wide while the sidebar and inspector keep their full width
- **Evidence:** `j-connect/08-cmdk-under-sheet.png`, `j-picker/11-picker-then-palette.png`, `j-small/01-small.png` … `04-small-picker.png`.

### M13. Prefix inside the palette misbehaves
- **Repro:** `j-palette` steps 50–53: palette open, `<C-s>h`, then `<Esc>`.
- **Expected:** §13 says typing ⌃S h in the palette shows what it does.
- **Actual:**
  - `h` becomes the query, and the top hit is "Split right", not "Focus left".
  - The which-key popover opens underneath the palette.
  - The prefix stays armed after the palette closes (`state_after.pending_prefix: "⌃S"`).
- **Evidence:** `j-palette/16-prefix-in-palette.png`; log step 53.

### M14. Error toasts never expire, stack up, and go stale
- **Repro:**
  - `j-inspector` (5 git errors stack up)
  - `j-extra` steps 12–15 (break the config, then fix it)
- **Expected:** toasts auto-dismiss, and the config error clears once the config is valid again.
- **Actual:**
  - Toasts persist for the whole session.
  - "config has 1 error(s)…" stays visible after a valid config reloads (theme = nightfall, `config_diagnostics: []`).
- **Evidence:** `j-inspector/19-all-closed.png`; `j-extra/07…14`.

---

## Minor

### m1. Picker offers an item that can't open
- **Repro:** `j-picker` steps 4–12.
- **Actual:** opening design.md shows the raw red text `NotFound: ~/src/ledger-api/docs/design.md`.
- **Evidence:** `j-picker/06-opened.png`.

### m2. Changes tab shows a raw error when following a non-worktree pane
- **Repro:** focus the mbp or forge pane (`j-resize-focus` step 41, `j-selection` step 13).
- **Actual:** the Changes tab shows red `no worktree at ~/src/mmux` instead of a quiet "no changes".

### m3. OTP sheet accepts bad input and hides progress
- **Repro:** `j-connect` steps 1–12.
- **Actual:**
  - The OTP boxes accept letters ("48abc9").
  - Extra digits are dropped silently.
  - Verify completes at once: steps 4–5 never visibly progress, and prod-box's "2 panes" never appear.
- **Evidence:** `j-connect/04-letters.png`, `06-after-enter.png`.

### m4. `⌃⌥9` creates a phantom workspace
- **Repro:** `j-workspace` step 9.
- **Actual:** an empty workspace "9" is created and stays in the sidebar.
- **Evidence:** `04-ws9-nonexistent.png`.

### m5. Closed panes stay in `state.panes`
- **Repro:** `j-palette` step 32, `j-rapid` step 12.
- **Actual:** they remain as `exited:true, pane:null` entries (6 left after closing everything).

### m6. Palette ignores outside clicks and global keys
- **Repro:** `j-palette` step 69; `j-connect` step 17.
- **Actual:**
  - Clicking outside the palette doesn't dismiss it.
  - `⌃⌥2` switches workspace behind the open palette.

### m7. Selection gaps
- **Repro:** `j-selection` steps 13–17.
- **Actual:**
  - Double-click doesn't select a word.
  - Selections stay in non-focused panes, so two panes can hold highlights at once.
- **Evidence:** `j-selection/08-double-click.png`.

### m8. No zoom indicator
- **Repro:** `j-palette` step 16.
- **Actual:** zoom state isn't shown in the status bar or the pane header.
- **Evidence:** `06-zoomed.png`.

### m9. Empty states missing
- **Repro:**
  - Close every inspector tab (`j-inspector` steps 60–66).
  - Close every pane (`j-rapid` steps 10–15).
- **Actual:**
  - The inspector is a blank column, and `focus` stays `inspector:diff`.
  - The Changes tab keeps showing the diff of a closed pane.
  - Resize mode can be entered with no panes, and `⌃S` is `ignored` inside it.

### m10. Pane refs need the full ULID
- **Repro:** `j-selection` step 3, `j-agent` step 40.
- **Actual:** `read-pane atlas` and `send-keys atlas …` fail ("no pane `atlas`"). The host-name shorthand isn't accepted, and the error doesn't show the accepted form.

### m11. Non-JSON drive line breaks the reply stream
- **Repro:** `j-agent` step 36 (`not json at all {`).
- **Actual:** the reply is a plain-text `error: unknown command…` on stdout, which breaks the one-JSON-reply-per-line contract.

### m12. Config error toast is unreadable
- **Repro:** `j-extra` step 13.
- **Actual:** the toast embeds the full temp path and is truncated before the actual message.
- **Evidence:** `05-broken-config.png`.

### m13. `focus` doesn't report plugin text fields
- **Repro:** `j-plugin` step 4.
- **Actual:** `focus` stays `pane` while a plugin text field has keyboard focus (`text_field` is set), so `when focus == 'plugin:<id>'` can't match.

### m14. Status-bar hints vanish after the prefix times out
- **Repro:** `j-prefix` shot `03-after-timeout`, compared with `01-prefix-instant`.
- **Actual:** after the timeout the status bar shows only "main" with no hints.
- **Expected:** the UX rule says the status bar always shows the keyboard state and hints.

---

## Not covered
- **Live window resize:** only launch size (`--size`) could be driven. No ctl command resizes the window.
- **Real Esc or mouse taking control back:** only simulated with the `user_input` intent.
- **Approval prompts:** offscreen mode auto-refuses ("no one to approve pointer", `j-extra` step 5). Note that `require_approval` makes every pointer command fail outright in offscreen CI.

## What worked
- Directional focus (⌃⌥hjkl, ⌘⌥h, ⌃S ; last pane).
- Split, zoom and balance via the palette.
- Prefix and which-key timing.
- Inspector tab cycling with wrap.
- Unified ↔ split diff.
- Choose-host split ("Split right on forge").
- Connect-sheet Esc.
- Config hot-reload, with the last good config kept on error.
- Paper theme.
- Ctl input validation (bad key names, bad `wait` expressions).
- Ghost pointer and ripple rendering.
