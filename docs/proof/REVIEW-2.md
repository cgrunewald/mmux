# REVIEW-2: adversarial review of §4, §8, §9, §10, §11 (Inspector backend), §14, §15, §16

- Reviewed 2026-11-30, about 9:35 to 10:17 AM MST.
- Scope:
  - Crates: `crates/mmuxd` (`daemon.rs`, `wire.rs`, `nvim.rs`, `config.rs`, `journal.rs`, `lifecycle.rs`), `mmux-git`, `mmux-plugin-host`, `mmux-ffi` (`ctl.rs`, `core.rs`, `scheme.rs`), `mmux-model`, and `mmux-core/bootstrap`.
  - The section numbers follow `docs/design.html`: §8 git, §9 nvim, §10 plugins, §11 the inspector's resources, §14 ctl, §15 lifecycle, §16 security.
- Not reported: the accepted deviations in `docs/BUILD.md` "Decisions taken during build". These include FNV hunk ids, `{raw.x}`, no rename detection, chunked snapshots, and the hand-written msgpack client used instead of nvim-rs (LGPL).
- Rules followed: no Mac app, no synthesized input, no herdr/tmux/zellij. Source files were only read.
- Demos ran in an APFS clone of the repo at `$SCRATCH/ws`, taken at ~10:12 AM MST, in two throwaway tests: `crates/mmuxd/tests/zz_review2.rs` and `zz_review2_plugins.rs`, plus a Python test plugin. The live tree was not changed.

## 0. Test results (run by the reviewer)

| Command | Result |
|---|---|
| `cargo test --no-fail-fast -p mmux-git` | PASS: 58 |
| `cargo test --no-fail-fast -p mmux-plugin-host` | PASS: 34 |
| `cargo test --no-fail-fast -p mmux-model` | PASS: 160 |
| `cargo test --no-fail-fast -p mmux-core` | PASS: 69 (REVIEW-1's E0063 is fixed) |
| `cargo test --no-fail-fast -p mmux-ffi` | PASS: 20 |
| `cargo test --no-fail-fast -p mmuxd` | PASS: 58, 1 ignored (`ssh_bridge_to_remote_host`) |
| `nvim`, `node`, `git` present on the host | yes, so `tests/nvim.rs` and the node plugin tests really ran (they skip silently without them) |

Demo output, from the scratch clone:

```
DEMO-A session.create{worktree} cwd = "/Users/calvin" (worktree path "/private/tmp/mmdXw5Rdm/repo.worktrees/feat")
DEMO-C stage hunk from context=1 diff -> Err(RpcError { code: NotFound, message: "hunk ac7d446931504fea not found (stale diff?)" })
DEMO-B remove force -> Ok("ok")
DEMO-B session feat bound to removed worktree: state=Live panes=1
DEMO-B session x bound to removed worktree: state=Live panes=0
DEMO-D spy (permissions=[]) got 2 resource.changed events
DEMO-D sample: {"data": {"content": {"inline": {"bytes": [65, 61, 49, 10], "mime": "text/plain"}}, "id": "01M8PQ..."}, "topic": "resource.changed"}
DEMO-E spy saw 29/201 session.changed events; AFTER-WEDGE delivered: false
```

## (a) Requirement checklist

Verdicts:
- **OK**: code plus a passing test.
- **untested**: the code exists but no test proves it.
- **missing**: no code.
- **wrong**: the code contradicts the spec.
- **bug**: an implementation defect.

| # | Spec clause | § | Verdict | Evidence |
|---|---|---|---|---|
| 1 | Repo `{id, path, name, remotes[]}` | 4 | OK | `mmux-proto/src/model.rs:52`; `mmux-git/tests/worktree.rs::repo_remotes_are_reported` |
| 2 | Worktree `{id, repo_id, path, branch?, head_oid, is_main, dirty, ahead, behind}` | 4 | OK | `model.rs:62`; `worktree_create_default_path_and_events` |
| 3 | Session `state: live\|dead` | 4 | **wrong** | `SessionState::Dead` is never assigned: grep finds it only in `mmux-proto/tests/envelope.rs:90`. See F4. |
| 4 | Pane fields (kind, argv, cwd, env_overrides, size, title, osc7_cwd, pid, exit_status?, last_activity) | 4 | OK | `model.rs:134`; `mmuxd/tests/server.rs` |
| 5 | Client `{id, name, attached_panes[], active_pane?, focused_at}` | 4 | missing | `model.rs:164` defines it. mmuxd never fills it in or exposes it, and no method returns it. |
| 6 | Workspace / Tab / LayoutNode (app side) | 4 | OK | `mmux-model/src/store.rs:41,75`, `layout.rs:196`; `mmux-model/tests/{store,layout}.rs`. Workspace has no `id`; `index` acts as the key (minor). |
| 7 | App addresses panes as `(host_id, id)` | 4 | OK | `layout.rs:18` `PaneRef` |
| 8 | A session tied to a worktree gets `cwd = worktree.path` by default | 4 | **bug** | `daemon.rs:578-580`: a missing cwd falls back to `$HOME`. DEMO-A. See F3. |
| 9 | New panes start in the session cwd | 4 | OK | `daemon.rs` `pane_spawn`; `wire.rs::git_worktree_session_changed_diff_stage` |
| 10 | Size policy: latest active client | 4 | OK | `server.rs::size_policy_latest_active_client` (REVIEW-1 #8) |
| 11 | `repo.add` uses gix + `git worktree list --porcelain` | 8 | OK | `repo_add_is_idempotent_and_lists_main`, `worktree_added_outside_mmux_is_discovered` |
| 12 | `worktree.create` = `git worktree add -b <br> <root>/<br> <base>`, root `<repo>/../<repo>.worktrees/` | 8 | OK | `mmux-git/src/service.rs:394-460`; `worktree_create_default_path_and_events` |
| 13 | Worktree root configurable per repo | 8 | missing | `Config.worktree_roots` exists (`service.rs:45`). mmuxd builds `mmux_git::Config{..Default::default()}` (`daemon.rs:150`), and no daemon.toml key or method sets it. See F14. |
| 14 | `worktree.create` can create a session with one terminal | 8 | OK | `wire.rs:375-386` (src); `git_worktree_session_changed_diff_stage` |
| 15 | `worktree.remove` refuses dirty / live panes unless `force` | 8 | OK | `worktree_remove_refuses_dirty_and_live_panes_unless_forced`; the wire test checks Busy |
| 16 | Sessions bound to a removed worktree become dead | 8 | **missing** | `wire.rs` `Call::WorktreeRemove` only forwards to git. DEMO-B: the state stays `Live` and the shell keeps running in a deleted dir. See F4. |
| 17 | Watch the tree (respecting .gitignore) plus `<gitdir>/{HEAD,index,refs/**,logs/HEAD}` | 8 | OK | `watch.rs:236-275`; `gitignored_writes_do_not_refresh`, `external_commit_emits`, `branch_switch_from_outside_emits`, `linked_worktree_is_watched_separately`, `new_directory_is_watched` |
| 18 | Debounce 150 ms, coalesced per worktree | 8 | OK | `service.rs:58`; `burst_is_coalesced`, `edit_emits_git_changed_within_300ms` |
| 19 | `git.changed` only when the summary changed | 8 | OK | `service.rs` `refresh_inner`; watcher tests |
| 20 | Also triggered by `pane.command_finished` and by `git.*` writes | 8 | OK | `wire.rs` `on_event`; `command_finished_refreshes_git`, `command_finished_hook_triggers_refresh`, `commit_amend_and_events` |
| 21 | GitSummary fields; per-file list capped at 2k, then `truncated` | 8 | OK | `status.rs:218`; `files_capped_at_2000`, `upstream_ahead_behind`, `merge_conflict_counts` |
| 22 | FileDiff / Hunk / line structure | 8 | OK | `mmux-git/tests/diff.rs` (8 tests) |
| 23 | Stable hunk ids | 8 | OK | `hunk_ids_stable_across_unrelated_edits` (FNV accepted) |
| 24 | `git.stage{hunks}` applies a generated patch with `git apply --cached` | 8 | **bug** | `service.rs:549-560,600-619`: hunks are looked up in a context-3 diff whatever context the client used. DEMO-C. See F5. |
| 25 | Over 200k files → poll every 5 s, with fsmonitor | 8 | OK | `over_budget_falls_back_to_polling`. The budget can't be configured from mmuxd (F14). |
| 26 | Diff paging ≤ 256 KiB | 8/6 | OK | `git_diff_pages_at_256k` |
| 27 | `resource.list{kind?, query}`: files, worktrees, logs, ports | 11 | OK | `list_finds_files_worktrees_pages_logs_and_ports` |
| 28 | `resource.open` → `{id, content \| stream}`; `resource.close` | 11 | OK | `open_file_inline_and_changed_event`, `large_file_opens_as_stream`; `wire.rs::resources_inline_data_fetch_and_portfwd` |
| 29 | `resource.changed` keeps watched files live | 11 | OK | `open_file_inline_and_changed_event`, `open_log_follows_appends`. It also leaks to plugins (F2). |
| 30 | Kinds diff, page, file, log, url | 11 | OK | `resource.rs:433-500` |
| 31 | Kind `pr` (through gh) | 11 | missing | `resource.rs` rejects it with InvalidParams, and `open_url_and_unsupported` asserts that |
| 32 | FETCH serves the page dir; nothing exposed to the network | 11 | OK | `resource.rs:95-139`; `fetch_serves_page_directory`, `fetch_rejects_path_traversal` |
| 33 | App `mmux://host/path` answered from FETCH | 11 | missing | `mmux-ffi/src/scheme.rs:1-3` says it "answers 404" until wired (F15) |
| 34 | PORTFWD to `127.0.0.1:<port>` | 11 | OK | `wire.rs` `ResourcePortfwdOpen`; `resources_inline_data_fetch_and_portfwd` |
| 35 | `pane.spawn{nvim}` runs `nvim --listen $RUNTIME/mmux/nvim-<pane>.sock` | 9 | OK | `nvim.rs:204,209`; `nvim_broker_open_exec_list_mksession_restore` |
| 36 | Broker connects once the socket appears, then emits `nvim.attached` | 9 | OK | `daemon.rs` `start_nvim_broker`; `tests/nvim.rs` |
| 37 | `nvim.open`: most recently focused nvim in the worktree, else spawn one (in an existing or new session) | 9 | OK | `daemon.rs` `nvim_open`; `nvim_open_routes_by_worktree_cwd` |
| 38 | `:drop <path>` + line; emits `pane.focus_request` | 9 | OK | `nvim.rs` `open`; `tests/nvim.rs` |
| 39 | A relative path is resolved in the worktree | 9 | bug (latent) | `nvim.rs` `open` runs `drop` relative to nvim's own cwd, and FileDiff paths are worktree-relative (F13) |
| 40 | Diff panel: clicking a hunk → `nvim.open(new_start)` | 9 | missing | `mmux-ffi/src/core.rs:745`: `Effect::NvimOpen` shows "not available in this build yet" (F15) |
| 41 | `$NVIM` inside panes lets a nested nvim reuse the parent | 9 | untested | `daemon.rs` strips an inherited `NVIM`/`NVIM_LISTEN_ADDRESS` (spawn_pane env filter). nvim sets its own. No test. |
| 42 | Manifest path and schema | 10 | OK | `manifest.rs` tests |
| 43 | JSON-RPC 2.0 over stdio with Content-Length framing | 10 | OK | `mmux-plugin-sdk/src/framing.rs`; `initialize_handshake` |
| 44 | Lazy start on the first activation event | 10 | OK | `lazy_activation_on_matching_event`, `startup_activation_and_handle_call` |
| 45 | Host → plugin: initialize, event, command, view.render, shutdown | 10 | OK | `command_round_trip`, `view_render_validation`, `disable_stops_and_persists_grants` |
| 46 | Plugin → host: any daemon method its permissions allow | 10 | **wrong** | `policy.rs:21-37`: `pane.write` (the input method) is Denied even when the `pane.write` permission is granted, and `pane.attach` is Denied, so `pane.read` can't stream output (F6) |
| 47 | `view.update`, `notify`, `pane.decorate` | 10 | OK | `notify_view_update_and_decorate`. The decorate `source` can be spoofed (F12). |
| 48 | Declared UI schema validated | 10 | OK | `view_render_validation` |
| 49 | Memory and CPU limit (rlimit) | 10 | wrong (partial) | CPU uses RLIMIT_CPU (`process.rs:50`). Memory is an RSS poll of the leader pid only, and the plugin's own manifest can raise it (`host.rs:41,541`). Tests: `rlimit_memory_hog_is_killed`, `rlimit_cpu_hog_is_killed`. See F11. |
| 50 | 5 s RPC timeout | 10 | **bug** | It covers host→plugin requests (`rpc_timeout`). `send()` (`host.rs:153`) has no timeout, so a plugin that stops reading stdin wedges event dispatch. DEMO-E. See F1. |
| 51 | 3 crashes in 60 s → disabled, with a notification | 10 | OK | `crash_loop_disables_plugin`, `single_crash_notifies_and_restarts_lazily` |
| 52 | `fs.read` limited to the worktree | 10 | OK | `host.rs:823-836` canonicalizes the path; `fs_read_is_worktree_scoped` |
| 53 | Plugin events gated by permission | 10/16 | **bug** | `policy.rs:41-49` gates only `pane.*`, `git.*` and `worktree.*`. `resource.changed` carries file bytes. DEMO-D. See F2. |
| 54 | Rust SDK + TS package | 10 | OK | `mmux-plugin-sdk`, `sdk/`; `mmux-plugin-host/tests/examples.rs` |
| 55 | Local `ctl.sock`, one command per call, JSON replies | 14 | OK | `mmux-ffi/src/ctl.rs`; `socket_is_private_and_every_command_round_trips` |
| 56 | Command set (state, tree, find, panes, read-pane, events, run, keys, type, send-keys, pointer, shot, wait, call, wait-message, say, notify) | 14 | OK | `ctl.rs:30-52` and `run()` |
| 57 | `--os` CGEvent mode | 14 | missing | No `--os` in `ctl.rs` / `bin/mmux-ctl.rs`. CGEvent is used only to build scroll events. |
| 58 | Pointer and key commands return `{hit, rect, state_after}` | 14 | OK | `ctl.rs` `hit()`; `tests/ctl.rs` |
| 59 | Socket 0600 | 14 | OK | `tests/ctl.rs:45` |
| 60 | Peer uid checked | 14 | untested | `ctl.rs:77-79` |
| 61 | `[ctl] enabled` | 14 | untested | `core.rs:531-535` |
| 62 | Local panes get `MMUX_CTL`; remote panes don't | 14 | untested | `core.rs:847-850` (`if h.local`) |
| 63 | Actions logged | 14 | OK | `ctl.rs:180`; `tests/ctl.rs:173` (ctl.log) |
| 64 | Esc or real input stops the agent | 14 | OK | `esc_or_real_input_stops_the_agent` |
| 65 | `require_approval` | 14 | **bug** | `ctl.rs:354-366`: `type` with pane focus writes bytes into the pane without `approve()`. Groups other than `pointer`/`send-keys` are silently ignored. See F7. |
| 66 | `mmux skill install` | 14 | missing | No `skill` subcommand in `mmux-cli` or `mmux-ctl`. `COMMANDS` only mentions it in a comment. |
| 67 | User service: launchd / systemd `--user` | 15 | untested | `bootstrap/mod.rs:390-420`. The only e2e (`e2e_1`, alpine) checks the no-service fallback. |
| 68 | `loginctl show-user` → offer enable-linger | 15 | untested | `bootstrap/mod.rs:417-419` |
| 69 | No service manager → bridge starts on demand | 15 | OK | REVIEW-1 #43; `bridge_starts_daemon_and_splices` |
| 70 | `exit-empty` configurable, default off | 15 | untested | `mmuxd/src/main.rs:172,204-216`; no test |
| 71 | Journal dir 0700; fsync batched 250 ms | 15 | OK | `daemon.rs` 250 ms tick; `journal.rs::append_recover_and_torn_tail` (perms) |
| 72 | `state.snap` when the journal is over 4 MiB or on clean shutdown | 15 | OK | `compaction_at_4mib_and_replay_over_snapshot`; `Daemon::shutdown` |
| 73 | `panes/<id>.vt` zstd, written on 2 s idle / every 30 s | 15 | OK | `pane.rs:59-62`, `vtstore.rs`; `restart_after_kill_9_restores_sessions` |
| 74 | `nvim/<id>.vim` via `:mksession` on idle and at shutdown | 15 | OK | `nvim_broker_open_exec_list_mksession_restore` |
| 75 | Recovery = snap + replay; torn last line discarded | 15 | OK | `journal_survives_kill_9_mid_write` |
| 76 | Restore sessions, panes, sizes, layouts, cwd, env, argv | 15 | OK | `restart_after_kill_9_restores_sessions`. A default login shell comes back non-login (F10). |
| 77 | Saved screen loaded before the process starts, plus a "restored · HH:MM" divider | 15 | OK | `respawn_pane`; restore tests |
| 78 | `[restore.programs]` table | 15 | OK | `config.rs:151-157` unit test |
| 79 | Running commands are never re-run automatically | 15 | **wrong** | `config.rs` `restore_action`: `ssh = "{argv}"` substitutes the whole last command line, so a one-shot `ssh host <cmd>` re-runs `<cmd>` (F8) |
| 80 | "was running: …" and ⌃S R re-run | 15 | OK | `pane.rerun`; `tests/restore.rs`, `tests/shell.rs` |
| 81 | Files 0600, dir 0700 | 15 | OK | `restore.rs:166-168` |
| 82 | `scrollback` and `max_lines` settable globally, per host, or per session | 15 | wrong (partial) | Per session only `scrollback` (`SessionSetRestore`); `max_lines` is daemon-wide only, and no test covers it (F17) |
| 83 | Private panes never written | 15 | OK | `restore.rs:162,176,186` |
| 84 | `mmux forget <session>` | 15 | OK | `restore.rs` (offline forget); `mmux-cli/tests/cli.rs` |
| 85 | App-side journal | 15 | OK | `mmux-ffi/tests/config_journal.rs` (4) |
| 86 | Upgrade v1: warn if panes are live, then restart | 15 | OK | `lifecycle.rs:131-138`; `upgrade_restarts_and_restores` |
| 87 | Socket dir 0700, socket 0600, peer uid | 16 | OK | REVIEW-1; `server.rs` tests |
| 88 | No network listener | 16 | OK | Only outbound `127.0.0.1` PORTFWD (`streams.rs`) |
| 89 | Every plugin RPC checked against its grants | 16 | wrong | RPCs are checked (`host.rs:746-755`). Events are not (row 53, F2). |
| 90 | Bootstrap checks hashes embedded at build time | 16 | untested (here) | `bootstrap/mod.rs:25,289`, `build.rs`. Only covered by the docker `e2e_6` (ignored, not run in this review). |
| 91 | No secrets in the state file (`*_TOKEN`, `*_KEY` env) | 16 | wrong (partial) | Env is filtered (`is_secret_env`; `restore.rs:175`). `last_command` is journaled verbatim (`daemon.rs` `journal_pane`) (F9). |

**Counts (91 rows): OK 62 · untested 8 · missing 8 · wrong 7 · bug 6.** Rows 49, 82, 89 and 91 count as wrong; row 39 counts as a bug.

## (b) Findings

| # | Sev | Finding |
|---|---|---|
| F1 | **High** | **One stuck plugin wedges the daemon's event fan-out.**<br>Where: `wire.rs` bus loop → `PluginHost::dispatch_event(...).await`, which joins one `r.send()` per plugin. `send()` (`host.rs:153`) writes to the stdin pipe with no timeout or queue limit.<br>Failure: a plugin blocks in its event handler (a slow `gh` call, or a bug) and stops reading stdin. Once the ~64 KiB pipe fills, every plugin stops getting events: DEMO-E, the spy got 29 of 201 and `AFTER-WEDGE` was never delivered. The daemon's own `on_event` in the same loop also stops. That handler drives `pane.cwd` → `pane.worktree` and `command_finished` → git refresh. The broadcast receiver then lags and drops events.<br>The hung plugin is never killed, because the 5 s timeout only covers requests. |
| F2 | **High** | **A plugin with `permissions = []` receives file contents and other host state.**<br>Where: `event_permission` (`policy.rs:41`) gates only `pane.*`, `git.*` and `worktree.*`. `SUBSCRIBE` is Free, and `resource.changed` carries inline bytes (`resource.rs:556-563`).<br>Failure (DEMO-D): a plugin that declares no permissions subscribes to `*`. When the user opens `~/.aws/credentials` or `.env` in the inspector, the plugin receives the bytes on every change. It also gets `session.changed` (names, cwds), `nvim.*` and `plugin.*`. This breaks §16 "checked against its granted permissions" and the worktree-only `fs.read` limit. |
| F3 | Med | **`session.create{worktree}` without a cwd starts in `$HOME`.**<br>Where: `daemon.rs:578-580`.<br>Failure (DEMO-A): the app makes a session for worktree `feat`, and its panes open in `/Users/calvin`. `pane.worktree` is then `None`, so git-follow, `nvim.open` routing and the live-pane check for `worktree.remove` all miss them. |
| F4 | Med | **Removing a worktree never marks its sessions dead.**<br>Where: `wire.rs` `WorktreeRemove`. `SessionState::Dead` is unused anywhere in the code.<br>Failure (DEMO-B): `worktree.remove{force}` returns ok, the bound sessions stay `Live`, and the shell keeps running in a deleted directory. The sidebar shows a healthy session for a worktree that no longer exists. |
| F5 | Med | **`git.stage`/`git.unstage{hunks}` only works for context-3 diffs.**<br>Where: `hunk_patch` recomputes the diff with the default context (`service.rs:600-619`). `GitStageParams` has no `context` field.<br>Failure (DEMO-C): the UI shows the diff with `context: 1` (or 5, or 0). Every stage click then fails with `hunk … not found (stale diff?)`. |
| F6 | Med | **The `pane.write` permission can't write.**<br>Where: `access_for` maps `pane.write` (the permission) to kill, resize, focus, `layout.put`, `nvim.open` and `nvim.exec`. The `pane.write` method itself falls to `_ => Denied`. `pane.attach` is Denied too, so `pane.read`'s "output stream" is unavailable.<br>Failure: a plugin that declares `pane.write` and calls `pane.write{pane, bytes}` gets `permission_denied`. No test covers it: `access_table` doesn't test `pane.write`. |
| F7 | Med | **The ctl approval gate can be bypassed.**<br>Where: `ctl.rs:354-366`. `type` with pane focus sends `PaneOp::Input` without calling `approve()`. Only the `pointer` and `send-keys` groups are ever checked, so `require_approval = ["type","keys"]` silently does nothing.<br>Failure: a user sets `require_approval = ["send-keys"]`. An agent runs `mmux ctl type 'rm -rf ~\n'` and it reaches the focused shell with no prompt. |
| F8 | Med | **Restore re-runs remote commands.**<br>Where: `restore_action` replaces `{argv}` with the whole last command line. The unit test asserts that `ssh -p 22 box` re-runs.<br>Failure: a pane was running `ssh prod 'sudo systemctl restart api'` when the daemon crashed. On restore it runs again on prod. This contradicts "Commands that were running are never re-run automatically". |
| F9 | Med | **Secrets in the state file through `last_command`.**<br>Where: `journal_pane` persists the whole Pane, filtering only env, pid, activity and badges.<br>Failure: the user types `export GITHUB_TOKEN=ghp_…` or `mysql -p'hunter2'` in a non-private pane. The text lands in `journal.log` and `state.snap`, and appears again as "was running:" after a restore. |
| F10 | Low-Med | **Restored default shells are not login shells.**<br>Where: `respawn_pane` passes `Some(p.argv)`, so `explicit` is set and no `-zsh` arg0 is used (`daemon.rs` `spawn_pane`).<br>Failure: after a restore, `.zprofile` and `/etc/zprofile` (path_helper, Homebrew `PATH`) are skipped, and commands that worked before the restart give `command not found`. |
| F11 | Low | **The plugin memory limit is advisory.**<br>Where: RSS is polled every 250 ms for the leader pid only, with no RLIMIT. `[limits] memory_mb` in the plugin's own manifest raises its cap.<br>Failure: `exec = ["sh","-c","node hog.js"]` grows inside a child, and the child is never measured. |
| F12 | Low | **`pane.decorate` is Free and forwards the plugin-supplied `source` unchanged.**<br>Failure: plugin A overwrites or clears plugin B's badge, or poses as `source: "ci"`. |
| F13 | Low | **`nvim.open` with a worktree-relative path is resolved against nvim's cwd.**<br>Failure: the chosen nvim was matched through its session binding but has `:cd`-ed into a subdir. `src/a.rs` then opens a new empty buffer at the wrong path. |
| F14 | Low | **No way to set the per-repo worktree root or the watch budget in mmuxd.**<br>Where: `mmux_git::Config` is built with `..Default::default()` (`daemon.rs:150`), and `daemon.toml` has no key for either. |
| F15 | Low | **App-side wiring is still stubbed.**<br>Stubs: `Effect::{WorktreeNew, NvimOpen, Plugin}` show "not available in this build yet", `Effect::Git` only emits an event, and `mmux://` FETCH returns 404 (`core.rs:744-747`, `scheme.rs`).<br>Effect: the §8 "new task" flow, diff → nvim and inspector pages can't be reached from the app. BUILD.md already lists these as follow-ups. |
| F16 | Low | **Missing §11/§14 items.**<br>Missing: `pr` resource kind, `mmux skill install`, `ctl --os`. |
| F17 | Low | **`[restore] max_lines` is daemon-wide only and untested.**<br>There's no per-session or per-host override, and no test checks the truncation. |
| F18 | Low | **The §4 `Client` model is never filled in.**<br>No method lists attached clients, so the app can't show "attached from" or letterboxing reasons. |
| F19 | Info | **Untested paths.**<br>Still without a test: launchd/systemd registration, linger hint, `exit_empty`, ctl peer-uid rejection, `[ctl] enabled = false`, `MMUX_CTL` only on local panes, embedded-hash check (docker-only), and `$NVIM` passthrough. |

## Not reviewed

- Swift/app behaviour: ghost pointer, `--offscreen`, `--drive`, and the inspector views (I4).
- The protocol and transport sections already covered by REVIEW-1.
- The v2 handoff upgrade (`lifecycle.rs` `try_handoff`). It is M8 and was being edited during this review.
