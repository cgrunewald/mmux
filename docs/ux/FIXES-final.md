
## Swift (app/, scripts/ui-test.sh)

Result: `ui-test: 42/42 passed` (VM, after review + APPROVE). Proof: `cd app && swift test` → 54 tests, 0 failures (new: `Tests/MmuxUITests/FinalFixTests.swift`, 13 tests);
VM: `scripts/vm-run.sh 'scripts/ui-test.sh'` (+16 themed states) and journeys `j-small j-plugin j-inspector`. Final build: `REBUILD_CORE=1 scripts/build-app.sh` (frozen core).
Coordination requests to Rust: docs/ffi-api.md §7 (S→R1…R6, all done by core), §7.2 (S→R7, open).

### Visual review (V#)

| # | Outcome | Proof / reason |
|---|---|---|
| V1 paper ANSI | FIXED (core palette, §7.1 #3) | Swift draws core's frame colours unchanged; verified in paper-* goldens |
| V2 diff-split | FIXED | code left-aligned from a gutter on both sides, never ellipsized: word-aware wrap with hanging indent, per-hunk common indent dropped in half-width columns (`testWrapNeverDropsCode`, `testSplitDiffRowsGrowWithWrappedLines`; diff-split / paper- / dracula-diff-split goldens). Old-side numbers render now that core sends `old_no` (S→R1 done) |
| V3 stray cursor | FIXED (core, S→R2) | nvim fixture ends with `ESC[7;15H`; Swift draws core's cursor (nvim golden) |
| V4 baselines | FIXED | header text centred at y 21 = traffic lights / inspector tabs (`PaneView.headerMid`; default golden) |
| V5 state pill | FIXED | plain dot + text in the meaning colour at the header's right; branch dropped first, path never truncated for it (`testHeaderDropsBranchBeforePath`; pane-exited/dead/stale/reconnecting) |
| V6 exited/dead next step | FIXED (Swift side) | no cursor on exited/dead (`Options.hideCursor`), core `actions` drawn as one dim `⏎ restart · ⌃S x close` line at the pane bottom (`testExitedPaneHasActionsAndNoCursor`); core sends `actions` + restart (S→R4 done) |
| V7 host state | FIXED (core, one source) | core dims `machine_color` / dots / status for off hosts (§7.1 #1); Swift's own header-dot dim removed so there is one source (pane-reconnecting/dead goldens) |
| V8 meaning vs machine colours | FIXED (core palettes) | Swift `Theme.machine` copies refreshed to core's V8 palettes (§7.1 #2) |
| V9 overlay persists | FIXED (goldens; lifetime = core AgentIdle §7.1 #13.2) | page / plugin-form / selection now end with `user_input` (human took over) so goldens show the state |
| V10 plugin-invalid | FIXED | "lint can't show this view" + muted sentence + `Open plugin.toml · Reload`, red only on ⚠ and a `!` on the tab (`testInvalidPluginViewIsFriendly`); ids need core handlers (S→R6) |
| V11 theme coverage | FIXED | ui-test `paper-{palette,picker,whichkey,connect,diff-cursor,diff-split,plugin-form,plugin-invalid,pane-dead,reconnecting,page}` + `dracula-{palette,diff-split,plugin-form,pane-dead}` |
| V12 clipped output | FIXED (core, S→R3 + padding) | shell panes wrap; Ghostty window-padding now in core `term_rect`: Swift `padOverride` removed, ui-test `terminal` state sets padding via the `ghostty_config` intent |
| V13 page card | FIXED | page fills the content area edge to edge; `● forge · ~/…/design.html` sub-header row outside the web view (page, paper-page) |
| V14 file header jumps | FIXED | counts stay right-aligned, no tint; cursor = 2px accent bar; actions left of counts (`testDiffActionsAreTextAndCountsStayRight`) |
| V15 outlined Stage/Discard | FIXED | muted text actions `Stage · Discard` (also Stage all, Refresh) |
| V16 tiny disclosure | FIXED | 13pt ▸/▾ in muted |
| V17 ○ checkbox | FIXED | ○/✓ row icons drawn as a square checkbox (`testCheckboxIconsAndSegments`) |
| V18 plugin sub-header | FIXED | `● forge · todo` (machine first) for every plugin view |
| V19 floating Refresh | FIXED | toolbar actions are text at the right end of the sub-header row |
| V20 table Δ | FIXED (padding) / REJECTED (colour) | right cells flush with the rule; colouring: plugin cells are plain strings (ffi-api X4 `cells:[String]`), Swift can't know if −12% is good |
| V21 priority / casing | FIXED | 1–3 segmented control (`plugin.field:pri=N`), plugin tab labels sentence case |
| V22 attention truncated | FIXED | waiting rows drop the branch before truncating "needs input" |
| V23 fan-out dots | REJECTED (Swift) | dot colours/count come from core session rows; nothing Swift-side to change (Rust section) |
| V24 connect spacing | FIXED | spacing + y clamp (Swift); connecting label no longer `off` (core §7.1 #1) |
| V25 resize outline | FIXED | outline inset 6pt → 8pt clear of the first glyph column |
| V26 split-right icon | FIXED | ⫿/⊟ drawn as SF Symbols `rectangle.split.2x1/1x2` |
| V27 paper signed-out dot | FIXED | Swift dim 0.7 + muted latency on light; paper machine colours from core V8 |
| V28 `main` jargon | REJECTED | ffi-api: `mode_label` "always set ('main')"; the mock shows it; §12 status bar shows keyboard state |
| V29 × baseline | FIXED | same font/size as the label, centred on it |
| V30 sub-header font | FIXED | machine in SF Pro, ` · branch/path` in SF Mono |
| V31 which-key columns | FIXED | fixed keycap cell per column; groups > 4 continue in an untitled column (`testWhichKeyColumnsBalance`) |
| V32 which-key header | FIXED | `after ⌃S` 12.5 semibold fg |
| V33 picker ↻ | FIXED | url rows drawn with SF Symbol `network` |

### QA review

| # | Outcome | Proof / reason |
|---|---|---|
| B3 plugin form | FIXED (a, b, c) / REJECTED (d) | (a) values kept per plugin view across hide/show, cleared on submit; (b) ⏎ in a field submits, Tab/⇧Tab cycle text fields; (c) submit reported as `plugin.act:<n>`, mouse hint `plugin.form.submit` stops core running it twice (`testPluginFormPersistsAcrossHideShowAndSubmitsOnEnter`; j-plugin 03→05 keeps text, 07 submits). (d) after blur the pane owns the keyboard (§13 keys go to the focused area) — correct |
| M8 tab overflow | FIXED | tabs shrink (titles truncate), then a window around the active tab + `+N` before "+" (`testInspectorTabsFitOrOverflowBeforePlus`; j-small) |
| M12 small window | FIXED (Swift side) | palette caps height + scrolls selection into view, picker clamps rows/x, which-key wraps columns onto rows and grows columns when short, sidebar workspace list clipped above hosts, 0-width text no longer overprints, pane draw no longer traps on an off-view pane (Int(NaN)) (`testPopoversFitSmallWindow`; j-small). Pane/sidebar/inspector widths below 1100pt = core geometry (Rust M12); popovers re-checked against it (j-small) |
| m1 / m2 raw red errors | FIXED | error bodies: small red ⚠ + muted message (wording = Rust section) |
| m3 OTP letters | FIXED | OTP boxes accept digits only; box count from core `ConnectView.digits` |
| m6 outside click | FIXED | click outside palette/picker sends palette_close / picker_close |
| m8 zoom indicator | FIXED | header shows `zoomed` when core's `zoomed` is set |
| M11 / m9 empty states | FIXED (Swift side) | `WindowView.empty` drawn centred in the pane area (`panes.empty`), `InspectorView.empty` under the tabs (`insp.empty`) (`testEmptyStatesDraw`) |
| R→S1 Unstage all id | FIXED | Swift reports the header action frame under `sub.action_id`, and a frame report redraws a changed inspector body first so ids are never stale (`testUnstageAllFrameIsReported`). j-inspector still answers `no element`: core's element tree (`element.rs:128`) only lists `stage_all_id`. That is open on the Rust side as ffi-api §7.2 S→R7 |
| m7, m13, others | REJECTED (Swift) | core-owned selection / focus / ctl; fixed in the Rust section |

## Rust (mmux-model, mmux-core, mmux-ffi incl. fixture/ctl)

Proof: `cargo test -p mmux-model -p mmux-ffi -p mmux-core` → all pass (new: `crates/mmux-model/tests/final_fix.rs`, `crates/mmux-ffi/tests/final_fix.rs`; theme/keymap/store/ux1/fixture/wave7/capi tests updated). Proof file: `docs/proof/FIX-final-rust.txt`.
VM: `scripts/vm-run.sh 'docs/ux/qa/run-journey.sh …'` (journeys listed in the proof file). Coordination: docs/ffi-api.md §7.1 (replies to S→R1…R6 + new fields).
Test names below are `model::<test>` (crates/mmux-model/tests/final_fix.rs) and `ffi::<test>` (crates/mmux-ffi/tests/final_fix.rs) unless a file is given.

### QA review

| # | Outcome | Proof / reason |
|---|---|---|
| B1 git actions fail in fixture | FIXED | fixture seeds each fake host's repos, worktrees, unstaged/staged diffs and file/log/PR bodies (`fixture::seed_services`); fixture line counts kept on live reloads. Stage hunk / stage all / unstage all / discard / hunk→nvim all go through `git.*`/`nvim.open` with no error toast (`ffi::b1_fixture_git_actions_work_on_the_changes_tab`); errors would now be `ok:false` (M5) |
| B2 "close" closes the tab | FIXED | destructive palette rows (Close tab, Kill pane, Discard) rank below their siblings and the first ⏎ turns the palette into a confirm (`⚠ Close tab “1” and its 3 panes` / Cancel); empty workspace shows an empty state; late `exited` no longer leaves a `pane:null` ghost (`model::b2_close_ranks_close_pane_first_and_close_tab_asks`, `model::b2_cancel_and_esc_keep_everything`, `model::m5_late_exit_does_not_resurrect_a_closed_pane`). Sidebar keeping the session = correct: sessions outlive panes (§4), and clicking it re-attaches (M11) |
| M1 no minimum pane size | FIXED | `MIN_COLS 12 / MIN_ROWS 4`; a split that would push any pane below it is refused with a toast; balance keeps the minimum (`model::m1_split_refused_when_panes_would_go_below_minimum`) |
| M2 resize mode passes keys through | FIXED | modes without `fallthrough` swallow unbound keys (design.html §13 "Modes other than main don't fall through"); `fallthrough = true` still reaches main (`keymap::modes_resize_repeat_and_exit`, `keymap::mode_fallthrough_true_still_reaches_main`, `model::m2_resize_mode_swallows_unbound_keys`) |
| M3 `drag --el handle:-0` grabs the other handle | FIXED | `--el` presses a sampled point that hit-tests to the element (`element::press_point`), centre only if fully covered (`model::m3_press_point_avoids_a_covering_sibling`) |
| M4 driving never ends | FIXED | pointer commands clear the ghost pointer + "is driving" 1.2 s after the command (`AgentIdle`, agent not stopped); hover/move/scroll never say "opening …"; `say` expires (6 s / `ttl_ms`) (`model::m4_agent_idle_clears_…`, `ffi::m4_driving_clears_after_the_command_and_say_expires`) |
| M5 `ctl run` errors are ok:true | FIXED | `run` answers `ok:false` + the error when the command raised an error toast (sync or ≤150 ms async) (`ffi::m5_run_errors_are_ok_false`; `capi::mmux_ctl_binary_talks_to_the_app` checks the CLI exit 1) |
| M6 state_after / hit wrong | FIXED | `state_after` waits for pending pane spawns; `type` hit = text field id / `pane:<host>/<id>` computed before dispatch (`ffi::m6_state_after_reports_the_new_pane_and_tab`, `ffi::m6_type_hit_names_the_receiver`) |
| M7 picker has no elements | FIXED | `picker.input`, `picker.host:<name>`, `picker.item:<i>` in the tree (`ffi::m7_picker_elements_are_in_the_tree`) |
| M8 tab overflow | → Swift (FIXED there) | drawing only |
| M9 PR / log never load | FIXED | `Restore` opens every restored inspector tab; host (re)connect reloads open resources; `pr` non-URL resources go through `resource.open{kind:pr}`; fixture has PR + log bodies (`ffi::m9_pr_and_log_tabs_load_and_m1_picker_file_opens`) |
| M10 prompt commands do nothing | FIXED | Rename tab / session, worktree branch, commit message open the palette in prompt mode (`mode:"prompt"`, placeholder); ⏎ runs `<command> <text>` (`model::m10_worktree_new_asks_…`, `model::m10_session_rename_and_commit_prompt_too`, `store::tabs`, `wave7::worktree_new_uses_repo_root_…`) |
| M11 sessions dead ends / blank workspaces | FIXED | clicking a session with no pane switches to its workspace and attaches it; empty workspace → `WindowView.empty` (title, sessions, keys) (`ffi::m11_clicking_a_session_without_a_pane_opens_it`, `model::m11_empty_workspace_lists_its_sessions_…`) |
| M12 small window | FIXED (core geometry) | below 1100pt the sidebar shrinks to 24% (≥150) and the inspector to 42% of the rest; mock size unchanged (`model::m12_small_window_gives_the_panes_room_…`); popover clamping = Swift |
| M13 prefix in palette | FIXED | the prefix appends `⌃S ` to the query (key lookup shows "⌃S h → Focus left"), never arms the prefix, no which-key under the palette (`ffi::m13_prefix_in_the_palette_looks_the_key_up`) |
| M14 toasts never expire / stale config error | FIXED | core expires toasts (info 4 s, warn 6 s, error 8 s), identical toasts replace each other, the config-error toast clears on the next valid config (`model::m14_identical_toasts_replace_each_other`, `store::config_reload_keeps_last_good`) |
| Approvals untestable offscreen | FIXED | fixture-mode ctl `approve --group <g>` pre-approves a `[ctl] require_approval` group; refused elsewhere (`ffi::approve_pre_approves_a_group_in_fixture_mode`) |
| m1 picker item can't open | FIXED | fixture has design.md (and fanout.rs) bodies (`ffi::m9_…_and_m1_picker_file_opens`) |
| m2 raw error for non-worktree pane | FIXED | every fixture pane's cwd is a (clean) worktree; empty diff summary reads "No changes" (`ffi::m2_changes_for_a_pane_outside_a_worktree_is_quiet`) |
| m3 OTP letters / no progress | FIXED (core) | `ConnectView.digits = 6`, non-6-digit answers stay in the sheet with `error`; fixture steps take 450 ms each; "Attach 2 panes" step renamed "Restore sessions" (prod-box has none in the fixture) (`model::m3_otp_must_be_exactly_n_digits`, `ffi::m3_prod_box_otp_is_six_digits`) |
| m4 phantom workspace | FIXED | leaving an unnamed, unconfigured workspace with no tabs/sessions removes it (`model::m11_…_m4_phantom_is_dropped`) |
| m5 closed panes in `state.panes` | FIXED | `PaneExited` only marks known panes (`model::m5_late_exit_does_not_resurrect_a_closed_pane`) |
| m6 palette ignores outside click / global keys | FIXED (core) | core closes palette/picker on an outside click; any non-palette global chord closes it first, ⌘K toggles (`ffi::m6_global_key_and_outside_click_close_the_palette`) |
| m7 selection gaps | FIXED | double-click selects a word, triple a line; a press clears other panes' selections (`panes::PaneTerm::word_at`; journey j-selection) |
| m8 no zoom indicator | FIXED (core) | `StatusView.zoomed` + `unzoom` hint (`model::m8_zoom_shows_in_the_status_bar_…`) |
| m9 empty states | FIXED | empty inspector → `InspectorView.empty` and focus back to the pane; the follow tab leaves with the last pane; `mode resize` refused with no pane; ⌃S inside a mode leaves it and arms the prefix (`model::m9_follow_tab_goes_…`, `ux1::resize_mode_is_refused_with_no_panes`, `keymap::prefix_in_a_mode_leaves_it_and_arms_the_prefix`) |
| m10 pane refs need the ULID | FIXED | bare host (one / one visible pane), `focused`, fixture key; error lists the forms (`ffi::m10_bare_host_and_fixture_keys_resolve_panes`) |
| m11 non-JSON reply line | FIXED | piped `mmux-ctl` prints one compact JSON line per reply; failures `{"ok":false,"error":…}` + exit 1 (`capi::mmux_ctl_binary_talks_to_the_app`) |
| m12 config toast unreadable | FIXED | `<message> — config.toml:2 (+N more). Kept the last good config.` (`store::config_reload_keeps_last_good`) |
| m13 plugin field focus | FIXED | `focus == "plugin:<id>"` while a plugin field has the keyboard (`model::m13_plugin_text_field_is_plugin_focus`) |
| m14 hints vanish after prefix timeout | FIXED | idle main mode always has hints (`⌘K commands`, `⌃S keys`) (`model::m8_…_m14_idle_main_has_hints`) |

### Visual review (V#)

| # | Outcome | Proof / reason |
|---|---|---|
| V1 paper ANSI | FIXED | each theme's 16 colors are loaded into libghostty-vt's palette (theme change → full frames); fixture output uses SGR indices, not dark truecolor; paper's 16 are ≥ 4.5:1 on #fbfbfa (`theme::paper_ansi_meets_wcag_aa`, `ffi::v1_terminal_colors_follow_the_theme_palette`) |
| V2 diff-split old numbers | FIXED (S→R1) | fixture `old_no` computed; layout = Swift |
| V3 stray cursor | FIXED (S→R2) | nvim screen ends with CUP to 140:9 (`ffi::v3_nvim_cursor_sits_on_the_buffer_not_the_statusline`) |
| V5 state pill | FIXED (core part) | state stays in the header as text (Swift); exited screens dim to 0.6 (`fixture::fixture_switch_pane_states`) |
| V6 exited/dead next step | FIXED | `PaneView.actions` `⏎ restart · ⌃S x close` with ids; ⏎ restarts in the same slot, other keys swallowed; click ids run (`model::v6_enter_restarts_an_exited_pane_in_place_…`, `ffi::v6_restart_from_the_action_id`) |
| V7 host state disagrees | FIXED | one source: off hosts' machine color is dimmed in core for header dot, focus line, session dots, status bar; host row keeps `off` (`model::v7_off_host_color_is_dimmed_everywhere_but_the_host_row`) |
| V8 meaning vs machine colors | FIXED | machine palettes moved off ok/err/warn/add/del hues in all 4 themes (`theme::machine_colors_never_collide_with_meaning_colors`) |
| V9 overlay persists | FIXED (lifetime) | M4 (linger 1.2 s); goldens re-shot by Swift |
| V12 clipped output | FIXED (S→R3) + geometry | shell panes wrap; `term_rect`/cols honour Ghostty `window-padding-x/y` (`model::v12_ghostty_padding_changes_the_pty_size`) |
| V18 plugin sub-header / V21 casing | FIXED (data) | fixture tab title "Add todo" |
| V22 attention truncated | FIXED | session detail is `needs input · feat/keymap` (attention first) (`ux1::session_rows_show_pane_machine_dots_and_attention`) |
| V23 fan-out dots | REJECTED | design.html §12 (l.609/698): dots are "the machines *its* panes are on"; the forge pane in tab 1 belongs to session "proto codec" (fixture), so pty fan-out correctly shows atlas + mbp |
| V24 connecting colour | FIXED (core) | `connecting…` host row is not `off` (mock `connect` shows the machine pink) |
| V27 pale paper prod dot | FIXED (data) | paper slot 4 is now #b8409a (was #ff8fb1) |
| V33 picker ↻ | FIXED (core glyph) | url rows use `⊕` (Swift draws an SF Symbol) |
| V10, V31 | FIXED (core part) | S→R6 `plugin.reload` / `plugin.open_manifest` click ids; which-key grouping is Swift's layout |
| V4, V11, V13–V17, V19, V20, V25, V26, V28–V30, V32 | → Swift | drawing only (see Swift section) |

## Orchestrator
- S→R7 FIXED: element tree now carries every diff action the Swift side draws — Unstage all (when staged), Stage all,
  per-file Stage/Discard, per-hunk Stage/Discard/Unstage (crates/mmux-model/src/element.rs). Proof: VM
  `docs/ux/qa/run-journey.sh j-inspector` → fails=0 (step 12 `insp.diff.unstage_all` now found); ui-test 42/42;
  mmux-model + mmux-ffi tests green (ffi 58 passed).

## Round 2 — Swift (app/, scripts/ui-test.sh)

Proof: `cd app && swift test` → 63 tests, 0 failures (new: `Tests/MmuxUITests/R2Tests.swift`, 9 tests). VM: `ui-test: 44/44 passed`; journey fails at the end of this section.

### QA review 2

| # | Outcome | Proof / reason |
|---|---|---|
| N1 palette row click falls through | FIXED | Root cause: the overlay model was set while the view was hidden, so AppKit dropped `needsDisplay`. The palette then had no element rects until a shot, the hit fell back to smallest-rect-anywhere (a pane), and the click went to the pane. Now an overlay model change clears its rects, frame reports and hit tests redraw a dirty or empty overlay first, and an open popover owns every point inside it (`testPaletteRowHitWithoutARender`, `testPaletteRowOwnsItsClick`) |
| N5 choice control gives keys to the pane | FIXED | Clicking a segment, checkbox or select focuses it (`text_field_focus` = its id). Digits, ←/→ and space change it; Tab/⇧Tab cycle all fields; other keys are swallowed. Focus ring drawn |
| N6 PR raw markdown | FIXED | `text/markdown` bodies render as blocks: headings, bullets, code, rules and inline styles (`testMarkdownBodyRenders`) |
| N7 empty required submit is silent | FIXED | Submit refuses, marks the field `required` in err colour with a red outline, and puts the cursor there; the mark clears once the field has text |
| N10 small-window host row overprint | FIXED (Swift part) | The host detail yields to the name: truncated, then dropped. Pane MIN_COLS = core (M1) |
| N11 / m2 live Stage all on a clean tree | FIXED | Empty `stage_all_id` or no files → core's summary ("No changes"), no Stage/Unstage all action (`testCleanDiffHasNoStageAll`) |
| N14 "+" has no id | REJECTED (Swift) | Swift already reports `insp.add`; ctl resolves ids through core's element tree (Rust) |
| N2, N3, N8, N9, N12, N13, N15, N16, M1, M6, N4 focus | REJECTED (Swift) | core / keymap / ctl / fixture-owned per fix-final-r2.md ownership (Rust section) |

### Visual review 2

| # | Outcome | Proof / reason |
|---|---|---|
| N1 / V22 "needs input" gone | FIXED (Swift part) | Swift ignored core's `SessionRow.attention`. It is now drawn once, first, in the status colour, then ` · branch` muted; the copy inside `detail` is dropped (`testWaitingRowShowsAttention`) |
| N2 Verify 2.63:1 | FIXED | Label drawn in core's `ConnectView.on_color`; fallback is whichever of dark ink or white contrasts more (≥ 4.5:1, `testVerifyLabelContrast`). Undimmed host colour from core |
| N3 split-diff wrap indent | FIXED | Continuation = line indent + 2 cells (≥ 12 cells of room kept). Breaks after a space or comma, then before `.` or after `::`, then after `(`/`;`; never inside the indent, never mid-identifier when a boundary exists (`testWrapHangsPastTheLineIndent`) |
| N4 / V31 which-key | FIXED | One titled column per group; groups of ≤ 6 are never split (Focus h/j/k/l together); long groups split only when the window is too short; keycap cell per entry (min 18pt) (`testWhichKeyKeepsGroupsWhole`, `testWhichKeyColumnsBalance`) |
| N5 legacy scroll track | FIXED | `ThemedScroller`: overlay style, no slot, a rounded knob in the theme's faint colour; overlay style re-applied on layout |
| N6 unified gutter old/new mix | FIXED | Unified view: `-` rows carry no number; old numbers only in split view |
| N7 agent in mbp blue | FIXED | Ghost pointer, ripple and "driving" text use `theme.agent` (neutral fg), never a machine colour |
| N8 white page in dark themes | FIXED | WKWebView appearance follows the theme, and pages with a `prefers-color-scheme` variant get `color-scheme: light dark`; pages without one keep their own styles (§11) |
| N11 sub-header `·` gap | FIXED | Separator set in SF Pro like the pane header; only the path/branch is mono |
| V11 nightfall coverage | FIXED | ui-test adds `nightfall-whichkey`, `nightfall-diff-split` |
| N10 stale compare montages | FIXED | `MONTAGE_ONLY=1 scripts/ux-compare.sh` (host-safe) re-run after the final approve |
| V8 | FIXED (Swift part) | `Theme.swift` copies refreshed to core's round-2 palettes (ffi-api §7.2) |
| N9, N12 | REJECTED (Swift) | nvim fixture / core status text (Rust section) |

### Round 2 Swift: final VM run (frozen core after RUST R2 DONE, `REBUILD_CORE=1`)

- After reviewing the 7 changed or new shots (whichkey ×3 themes, diff-split ×4 themes) and `default`, then APPROVE: `ui-test: 44/44 passed`.
- N1 in the VM: `j-regress3` step 7 clicks `palette.item:0` → palette closed, focus stays on atlas, pane `zoomed`.
- Journeys, all rc=0. Every `ok:false` is a deliberate negative probe or a journey-state artifact:
  - j-agent 10, j-regress 3, j-extra 3, j-selection 1, j-theme 1, j-plugin 1: probes (bogus commands, hosts, keys, groups or elements; unapproved offscreen groups).
  - j-connect 2: prod-box is already connected at step 31, so there is no sheet to cancel; plus a probe.
  - j-inspector 1: with Rust N4, `s`/`u` now act on the diff, so the hard-coded hunk id changed.
  - j-regress2 5: `⌃S ]` is unbound (Rust note).
  - j-explore, j-palette, j-picker, j-prefix, j-rapid, j-regress3, j-regress4, j-resize-focus, j-small, j-workspace: 0.
- Montages regenerated: `MONTAGE_ONLY=1 scripts/ux-compare.sh` (12 states).

## Round 2 — Rust (mmux-model, mmux-core, mmux-ffi incl. fixture/ctl)

Proof: `cargo test -p mmux-model -p mmux-ffi -p mmux-core` → 364 passed, 0 failed (new: `r2_*` in `crates/mmux-model/tests/final_fix.rs` and `crates/mmux-ffi/tests/final_fix.rs`; `theme::machine_colors_never_collide_with_meaning_colors` rewritten with CIEDE2000). VM (app rebuilt `REBUILD_CORE=1`): `scripts/vm-run.sh 'docs/ux/qa/run-journey.sh j-regress j-regress2 j-regress3 j-regress4 j-inspector j-palette j-connect j-extra j-small j-theme j-rapid j-workspace'`, all rc=0. Swift handoff: docs/ffi-api.md §7.2.

### QA review 2

| # | Outcome | Proof / reason |
|---|---|---|
| M1 horizontal splits reach 0 cols | FIXED | root cause: a burst of splits was checked before any pane landed (spawns are async), so every split saw the old layout. Splits issued while a spawn for the workspace is in flight now queue (`AppState.deferred`) and run as each pane lands; `split_fits` also checks the real terminal cols/rows of both halves. j-regress4: 10× `⌃S \` → cols `[26,25,47,47]` + "no room to split" toast. `model::r2_m1_burst_of_horizontal_splits_…`, `model::r2_m1_vertical_splits_also_stop_…` |
| M6 stale state_after | FIXED | (1) session click / nvim open are tracked as async layout work (`Inner::busy`), `state_after` waits for it (≤ 2 s); (2) hunk click keeps the inspector focus (N4), so `state_after` and `STATE focus` agree; (3) palette row click (N1). `ffi::r2_n4_…`, `ffi::r2_m6_session_click_…`, `ffi::r2_n1_…` |
| N1 palette row click falls through | FIXED | `mouse_event`: a Left Down inside `palette*`/`picker*` runs the row (`palette.item:n`, `picker.item:n`, `picker.host:h`) and never reaches the pane (`ffi::r2_n1_palette_row_click_runs_the_row_and_never_reaches_the_pane`; j-regress4: palette closes, `palette.open` false, Esc no longer stuck) |
| N2 burst splits → one tab per split | FIXED | same queue as M1: the first spawn makes the tab, the rest split it (`model::r2_n2_burst_in_an_empty_workspace_makes_one_tab`) |
| N3 ⌃S typed into a prompt | FIXED | in prompt/confirm mode the prefix closes the dialog and arms the prefix (M13 key lookup stays for the command list) (`ffi::r2_n3_prefix_inside_a_prompt_is_a_chord_not_text`) |
| N4 hunk click steals the keys | FIXED / REJECTED (part) | single click still sends `nvim.open` (spec'd, design task N3: "Hunk click … → nvim.open") — REJECTED that it should not open; but the inspector keeps the keyboard (s/u/d act on the diff), double-click moves focus to nvim (`ffi::r2_n4_hunk_single_click_keeps_the_diff_keys`; j-inspector 14/15: `s`, `u` consumed with `focus:"inspector:diff"`) |
| N8 `approve --group bogus` ok | FIXED | unknown group → `ok:false` listing the groups (`ffi::r2_n8_…`; j-extra reply) |
| N9 signed-out host click | FIXED | `sidebar.host:<h>` on a signed-out/offline/failed host reopens its connect sheet (fixture) or reruns its connector (live) (`ffi::r2_n9_signed_out_host_click_reopens_its_connect_sheet`) |
| N10 small window panes < MIN_COLS | FIXED (core) | core reports 18/15/15 cols at 700×450 (`ffi::r2_small_window_keeps_fixture_panes_usable`); the "4 col" nvim is the static fixture screen (see visual N9); host-row overprint = Swift |
| N11 / m2 live Stage all on a clean diff | FIXED (core) | `summary:"No changes"`, `stage_all_id:""`, no element (`ffi::r2_m2_clean_worktree_says_no_changes_without_stage_all`); Swift must show the summary instead of building "0 files … Stage all" (§7.2) |
| N12 `⌃S X` no confirm | FIXED | a tab with > 1 pane asks (palette confirm) like the palette path (`model::r2_n12_prefix_close_tab_with_several_panes_asks_first`; j-regress/05-prefix-X.png) |
| N13 new pane headers empty | FIXED | fake daemon panes get a cwd (asked, else session's, else `~`) like a real shell (`ffi::r2_n13_new_panes_have_a_cwd_…`) |
| N16 reload gives no feedback | FIXED | `reload-config` toasts `Reloaded config.toml` / `config.toml unchanged` (`ffi::r2_n13_…_and_n16_reload_answers`) |
| m12 multi-line config toast | FIXED | first line of the TOML error + `— config.toml:L. Kept the last good config.` (`model::r2_m12_multiline_config_error_toast_…`) |
| m1 design.md from picker | FIXED (r1) | `ffi::m9_pr_and_log_tabs_load_and_m1_picker_file_opens` |
| N5, N6 (PR markdown), N7, N14, N15 | → Swift | drawing / Swift frames (brief ownership) |
| j-regress2 plugin steps 16–27 | journey note | `⌃S ]` is not bound to "inspector next" (no default binding, not in design.html), so the steps after it run on the Changes tab; the form itself works (steps 1–9) |

### Visual review 2

| # | Outcome | Proof / reason |
|---|---|---|
| V8 nightfall/paper collisions | FIXED | new machine palettes (4 per theme, picked by search): LCh hue ≥ 40° from ok / warn / err / delfg and from each other, CIEDE2000 ≥ 30 vs those, ≥ 3:1 on `term` (non-text). graphite `#2dbcfb #c011ac #0f7e87 #1563e3`, dracula `#92dbfe #d614cd #028884 #0f74f7`, nightfall `#4fb9fe #fc18bc #117e84 #4854f9`, paper `#189cc7 #d943ed #022c59 #293701` (`theme::machine_colors_never_collide_with_meaning_colors`, `theme::de2000_matches_reference_pairs`). Note: those constraints leave room for only 4 hues per theme — a 5th host reuses slot 0 |
| N1 "needs input" gone | FIXED (core contract) | core sends `attention:"needs input"`, `detail:"needs input · feat/keymap"` (`fixture::…` row assertions); Swift renders it (j-connect/01-sheet.png shows `needs input · needs…`) |
| N2 connect sheet dimmed | FIXED | `ConnectView.color` = full host color, new `on_color` ≥ 4.5:1 for the Verify label, `connecting` never `off` (`model::r2_n2_connect_sheet_uses_the_full_machine_color_…`; j-connect/01-sheet.png) |
| N6 unified gutter mixes numbers | → Swift | core keeps `old_no` for split view; unified should draw `new_no` only (§7.2) |
| N7 agent pointer in mbp blue | → Swift | `DrivingView` carries no color; Swift picks it |
| N9 `terminal` state crops nvim | REJECTED (fixture) | the nvim fixture is a recorded screen at its original size; a narrower PTY crops it exactly as `nowrap` nvim does until it redraws. The `terminal` ui-test state (Swift's `scripts/ui-test.sh`) should change only the atlas shell pane, as the reviewer suggests |
| N12 `...` vs `…` | FIXED (core already) | core sends `reconnecting to atlas…` (`fixture::fixture_switch_pane_states`); three dots come from Swift truncation |
| N3, N4, N5, N8, N10, N11 | → Swift | drawing only |

RUST R2 DONE

## Round 3 — Rust (machine palettes): BLOCKED, rule infeasible as written

The R3 rule (≥ 6 slots, CIEDE2000 ≥ 25 from ok / warn / err / delfg / addfg / running glyph (`muted` grey), ≥ 20 between slots, L 55–80 dark / 35–55 paper, C ≥ 35, ≥ 3:1 on term / insp / side, atlas amber) has no solution in any of the 4 themes. Search (scratchpad `pal/opt*.py`, hue step 3°, L/C grid, 20 restarts of coordinate ascent):

| theme | best min ΔE00 to meaning colours with 6 slots ≥ 20 apart | blocker |
|---|---|---|
| graphite | 23.6 (even with L widened to 50–82) | ok mint `#9fe0c4`, err pink `#f3a0a8`, warn |
| dracula | 26.4 but only with L 50–59 olive/mud slots (`#9a9115`, `#3a8727`), no Dracula hues | — |
| nightfall | 25.0 likewise only at L 50–53 (mud) | — |
| paper | 20.2 | `muted` grey `#646a78` sits inside paper's L 35–55 band; warn `#a86f00` blocks amber; ok blocks teal |

At ΔE00 ≥ 20, with each theme's own hues and the L/C bounds, graphite, dracula and nightfall are solvable (e.g. graphite `#0098bd #c08442 #299773 #d9b1ff #d25ca1 #929d30`); paper still needs its warn moved off amber. Round-2 palettes stay in place until the orchestrator picks one:
1. ΔE00 ≥ 20 to meaning colours (≥ 25 to warn for the atlas slot), keep everything else; or
2. keep ≥ 25 but exclude the running glyph (a grey shape, not a hue) and allow adjusting ok/err tokens; or
3. keep ≥ 25 and accept L down to 50 (darker, muddier slots — against "no mud").
Also to confirm: the local Mac takes slot 0 in sidebar order (`assign_host_colors_ordered`), so atlas is slot 1 in the fixture; "atlas = slot 0" means either reordering slots (remote hosts first) or making slot 1 amber.
- QA N14 FIXED (orchestrator): insp.add in core element tree (element.rs); element + ffi tests green.

## Round 3 — Swift (app/, scripts/ui-test.sh)

Proof: `cd app && swift test` → 67 tests, 0 failures (new in `R2Tests.swift`: caret editing, palette frames on open, missing shot dir, which-key one band, split fallback). VM: see the end of this section.

| # | Outcome | Proof / reason |
|---|---|---|
| QA N19 caret editing | FIXED | Plugin text fields keep a caret. ←/→, Home/End, ⌫, ⌥⌫, ⌦, ⌘A (select all; typing or ⌫ replaces it), ⌘←/⌘→, ⌘⌫, ⌘C/⌘V. ⌘-edits are handled in `keyDown` too, because ctl-synthesized keys skip `performKeyEquivalent`. Submit sends the field's current value (`testFormFieldCaretEditing`: `abcd ⌫⌫ ← X ⌦` → `aX`, `⌘A Z` → `Z`, Tab, `⌘A ⌫ ok` → notes `ok`, never "Draft") |
| QA N17 "has no frame yet" | FIXED | When a popover opens, `apply` lays out and reports frames synchronously; the async report remains as a backstop (`testPaletteFramesReportedOnOpen` fails without the change). "palette is not open" wording = core |
| QA N15 shot to a missing dir | FIXED | `no such directory /nonexistent/dir and it can't be created (…)`; a file in the way and write errors are named too (`testShotToMissingDirSaysSo`) |
| QA N14 "+" id | core tree (reported to orchestrator) | Swift reports `insp.add`; core's element tree lacked it. Rust added it (`element.rs:126`) |
| V N9 `terminal` crops nvim | FIXED | The Ghostty config is global, so the state now zooms the focused atlas shell (`⌃S z`) and the golden shows only that pane re-wrapped. The nvim fixture screen can't redraw at a new width |
| V R5 which-key band / ragged labels | FIXED | All 8 groups in one band at the default window (column gap 28 → 20pt); one keycap cell per column, so labels share an x (`testWhichKeyKeepsGroupsWhole`: 6 rows, one band) |
| V R6 split wraps at 380pt | FIXED | Split view needs ≥ 40 code cells per half. Narrower, it shows unified with a faint `Split view needs a wider inspector · showing unified` line; wider inspectors split as before (`testSplitFallsBackWhenNarrow`) |
| V R7 `...` vs `…` | REJECTED (no defect) | Core sends U+2026 (`store.rs:1180` `reconnecting to {hn}…`); Swift draws it untruncated (`PaneView` state text has no maxWidth). In SF Pro 11.5 medium the single ellipsis glyph looks like three periods |
| V R4 / R1–R3 palettes | FIXED (Swift part) | `Theme.swift` machine copies and paper `warn` (`#7f6b00`) synced to ffi-api §7.3 |
| QA N19 via ctl `keys "<D-a>…"` | Rust (ctl routing) | In the VM, `j-r3form` gives ← X ⌦ → `aX` ✓, but ctl `keys` sends a whole chord list to core whenever any chord has ⌃/⌘ (`crates/mmux-ffi/src/ctl.rs:431`), so ⌘A never reaches the field (`aXZ`; also `j-regress2` 21 "Draft"). A real ⌘A goes through `performKeyEquivalent` → `editFormCommand`. ctl should send ⌘A/⌘C/⌘V/⌘←/⌘→/⌘⌫ chords to Swift while `text_field` is set. Reported to orchestrator |

### Round 3 Swift: final VM run (after the Rust round-3 marker, `REBUILD_CORE=1`)

- All 44 ui-test shots reviewed: contact sheets of every state, plus full-size checks of whichkey, the diff-split fallback hint and terminal. Then APPROVE: `ui-test: 44/44 passed`.
- All 21 QA journeys rc=0. Fails:
  - Probes (bad commands, hosts, keys, groups or elements; unapproved offscreen groups): j-agent 10, j-regress 3, j-extra 3, j-selection 1, j-theme 1, j-plugin 1.
  - j-connect 2: prod-box is already connected, so there's no sheet to cancel.
  - j-inspector 1: the hunk id changes after `s`.
  - j-r3probe 3: the palette closed after its row ran; the mbp diff is clean (no hunks).
  - j-regress2 1: the ctl ⌘A routing above.
  - 0: j-r3form, j-explore, j-palette, j-picker, j-prefix, j-rapid, j-regress3, j-regress4, j-resize-focus, j-small, j-workspace.

## Round 3 — Rust (resolved, orchestrator option A)

Proof: `cargo test -p mmux-model -p mmux-ffi -p mmux-core` → 369 passed, 0 failed. VM: `scripts/vm-run.sh 'docs/ux/qa/run-journey.sh j-theme j-regress j-connect'` rc=0 (remaining fails = intended probes); j-theme/01-paper.png checked: amber atlas, ochre "needs input", teal forge, rose prod-box.

| # | Outcome | Proof / reason |
|---|---|---|
| R1 same neon magenta/cyan everywhere | FIXED | per-theme palettes, slot order 0 blue · 1 amber (atlas) · 2 green (forge) · 3 rose (prod-box) · 4 violet · 5 teal; C* ≤ 58 graphite/nightfall, ≤ 72 dracula |
| R2 paper near-black slots | FIXED | paper L* 36–57, C* ≥ 30; paper `warn` `#a86f00` → ochre `#7f6b00` (5.1:1 as text) so atlas can be amber. Exception: paper's ok/addfg greens leave no mid-tone green ≥ 20 away, so forge's slot is teal `#0594a3` |
| R3 only 4 slots | FIXED | 6 slots per theme; `theme::six_hosts_get_six_colors` |
| R4 uneven lightness | FIXED | L* within 56–66 (graphite/nightfall/dracula) |
| Rule test | — | `theme::machine_colors_never_collide_with_meaning_colors`: ΔE2000 ≥ 20 from ok/warn/err/addfg/delfg, amber ≥ 25 from warn, ≥ 20 between slots, C* ≥ 30, L*/C* bounds, slot hue bands, ≥ 3:1 on term/insp/side; `theme::paper_warn_is_readable_ochre` |
| QA-3 N13 session pane in `~` | FIXED | a session's pane starts in its worktree cwd and shows its branch (daemon session cwd, else the app's); fixture sessions carry their worktree cwd (`ffi::r3_n13_session_click_pane_starts_in_the_session_worktree_on_its_branch`) |
| QA-3 N18 `~/../~.worktrees/…` | FIXED | header paths are home-relative and lexically normalized (`store::tilde`/`normalize_path`); fake daemon puts worktrees beside the repo (`~/src/mmux.worktrees/<branch>`) and, like git, refuses a home dir that is no repo (`model::r3_n18_paths_display_…`, `ffi::r3_n18_new_worktree_path_is_home_relative_without_dotdot`) |
| QA-3 N14 `insp.add` | kept | orchestrator's element.rs addition left in place |

Palettes (docs/ffi-api.md §7.3): graphite `#14abeb #b87750 #73a440 #cd5ea9 #9c95f9 #12968c` · dracula `#26aaf1 #da892b #7ba22f #e448a5 #a396e8 #01aea1` · nightfall `#1a8bdd #aa7e46 #74972f #dd5885 #b091e9 #009690` · paper `#055987 #9b4004 #0594a3 #d95ba7 #6c4776 #897cdb` (warn `#7f6b00`).

RUST R3 DONE
- QA N19 (ctl part) FIXED (orchestrator): ctl `keys` routes ⌘ text-editing chords (⌘A/C/V/X/Z, ⌘⌫, ⌘←→) to a focused
  native field; ⌃ chords and other ⌘ chords stay bindings (ctl.rs field_key + unit test). VM j-r3form fails=0.
- Plugin segmented control FIXED (orchestrator): segment rule moved into core (PluginField::segments, D11) and each value
  is an element `<field id>=<n>` (role segment, state selected). VM j-regress2 fails=0 (was 1). ui-test 44/44.


## Superseded (2026-12-01, first-run tutorial dry run)

- **m9** (empty inspector, above): the inspector now shows only while its workspace has tabs; with none it takes
  no room. `⌃S i` / `›` collapses it to a 28 pt rail (`‹` + count). design.html §2 and §11 updated.
- **N14** (`insp.add`): "+" now does what the plan always said, open the resource picker (it had an element id but
  no click handler). Collapse/expand are `insp.collapse` / `insp.expand`.
- New: `session new` opens the session (attach, like M11's row click); `ui.focus_follows_mouse` defaults on and is
  implemented; an unnamed workspace reads "Workspace 1" instead of "1 1".

### Workspace › Session › Pane (2026-12-01, first-run dry run)

- Tabs and sessions listed the same thing twice (tab bar `1 2 3 4` + sidebar rows). The tab bar is gone; a tab
  is the view of one session and the sidebar is the one switcher. `new_tab` keys (⌃S c, ⌘T) run `session new`.
- New sessions are named `shell`, `shell 2`, … Workspaces rename (`workspace rename`, double-click the heading);
  sessions rename by double-clicking the row. After a relaunch the session rows come back (daemon `session.list`).
