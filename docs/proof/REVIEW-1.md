# REVIEW-1: adversarial review of §5, §6, §7 (incl. Connectors), §15 (start/install), §16

- Reviewed: 2026-11-30, ~8:40 AM MST.
- Scope: `crates/mmux-proto`, `crates/mmuxd`, `crates/mmux-core` (`conn`, `connector`, `bootstrap`), `crates/mmux-cli`, and `mmux-vt` as the daemon uses it.
- The accepted deviations in `docs/BUILD.md` "Decisions taken during build" are not reported, and neither are TERM=xterm-256color, the `pre_exec` spawn, CLOEXEC in place of a close loop, or bash running non-login.
- Other agents were editing the workspace during the review. `crates/mmux-plugin-host` had no `Cargo.toml` and `mmux-plugin-sdk` had no targets, so `cargo test` at the repo root failed with a manifest error. All tests and clippy below therefore ran on an APFS copy-on-write snapshot of the repo, taken at ~8:15 AM MST, with those two WIP crates removed. Line numbers refer to the live files at ~8:35 AM MST.

## 0. Test / lint results (run by reviewer, not taken from proof files)

| Command | Result |
|---|---|
| `cargo test --no-fail-fast -p mmux-proto -p mmuxd -p mmux-cli` | **PASS**: 0 failed. Ignored: 5 e2e tests (need the docker harness) and `ssh_bridge_to_remote_host`. |
| `cargo test -p mmux-core` | **FAIL TO COMPILE**: `tests/client.rs:269` E0063, `PaneResync` is missing `channel` and `snapshot` (see F2). |
| `cargo test -p mmux-core --lib --test reconnect --test script_connector` | PASS: 26 + 8 + 5 |
| `cargo clippy -p mmux-proto -p mmuxd -p mmux-core -p mmux-cli --all-targets` | **FAIL**: same E0063. With `tests/client.rs` moved aside, clippy is clean (0 warnings). |

Throwaway demos were written only in the scratch snapshot, under `crates/mmuxd/tests/zz_review.rs` and `crates/mmux-core/examples/{orphan,snapbig}.rs`:
- `snapbig`: a truecolor full screen gives a 200x60 snapshot of 460,907 B and a 400x120 snapshot of **1,842,768 B**, even with scrollback capped to 0. `SNAPSHOT_MAX` is 921,600 and a frame is at most 1,048,576.
- `zz_review::big_snapshot_wedges_connection`: in a 400x120 truecolor pane, `pane.attach` from a 2nd client gives **no response after 5 s**, and a following `host.info` gets **no response after 3 s** either. The connection stays wedged. The test passed, so the wedge is reproduced.
- `orphan`: `spawn_stream(sh("cd /tmp && sleep 7771; true"))` was dropped, and `sleep 7771` **survives** (pid printed by `pgrep`).
- `orphan` (template part): the spec's verbatim SSM `exec` template, `command='{cmd}'`, expands to a line that `/bin/sh` rejects with `unexpected EOF while looking for matching '`.

## (a) Requirement checklist

Status legend:
- **OK**: code and a test that proves it.
- **UNTESTED**: code exists, but no test proves it.
- **MISSING**: no code.
- **WRONG**: the code contradicts the spec.
- **BUG**: an implementation defect.

| # | Requirement | Spec | Status | Evidence |
|---|---|---|---|---|
| 1 | posix_openpt→grantpt→unlockpt→open slave→TIOCSWINSZ before fork | §5 | OK | `mmuxd/src/pty.rs` `open_pty`; `tests/pty.rs::resize_reaches_stty_size` |
| 2 | child: setsid→TIOCSCTTY→stdio→chdir→exec | §5 | OK | `pty.rs` `spawn_once` pre_exec; `pty.rs::ctrl_c_sends_sigint_to_foreground`, `env_cwd_and_no_leaked_fds` |
| 3 | no leaked fds in child (CLOEXEC accepted) | §5 | OK | `tests/pty.rs::env_cwd_and_no_leaked_fds` |
| 4 | env TERM + `MMUX_*` set for panes | §5 | UNTESTED | `daemon.rs` `pane_spawn` sets `MMUX_PANE`/`MMUX_SESSION`. No test asserts them through the daemon: grep finds no `MMUX_PANE` in `mmuxd/tests`. |
| 5 | parent closes slave, O_NONBLOCK master, AsyncFd | §5 | OK | `pty.rs` `spawn_once`; `pty.rs::eio_or_eof_after_child_exits` |
| 6 | read ≤64 KiB → vt.feed → seq += n → fan-out | §5 | OK | `pane.rs` `READ_CHUNK`, `on_output`; `server.rs::spawn_output_input_exit` (gaps==0, next_seq==len) |
| 7 | input written queued and non-blocking | §5 | BUG | `pane.rs:386` queue is unbounded (F8) |
| 8 | resize → vt.resize + TIOCSWINSZ → SIGWINCH | §5 | OK | `pane.rs` `PaneCmd::Resize`; `server.rs::size_policy_latest_active_client` |
| 9 | EIO/EOF → waitpid → `pane.exited{status}` | §5 | OK | `pane.rs` `check_exit`/`finish`; `server.rs::spawn_output_input_exit` (exit 4) |
| 10 | daemon scrollback capped, default 5k lines | §5 | UNTESTED | `pane.rs` `SCROLLBACK_LINES=5000`; no test checks the cap |
| 11 | attach = reset + snapshot + live bytes, atomic with output | §5 | OK | attach handled inside the pane actor; `server.rs::attach_detach_and_two_clients` |
| 12 | snapshot can always be delivered | §5/§6 | **BUG** | `pane.rs:572`: a screen-only snapshot can be over 1 MiB and wedges the connection (F1, demonstrated) |
| 13 | bounded per-subscriber queue, default 1 MiB | §5 | OK | `outq.rs` `QUEUE_CAP`; `server.rs::lagging_client_is_resynced` |
| 14 | overflow → lagging, drop queue, `pane.resync{seq}` + snapshot after drain | §5 | OK | `outq.rs` `push_data`/`take_batch`/`apply_resync` (in-band, accepted); `lagging_client_is_resynced` |
| 15 | PTY reader never waits on a client | §5 | OK | `push_data` never blocks; `lagging_client_is_resynced` ("a must not be blocked by b"). The CTRL path is unbounded, see F7. |
| 16 | DATA carries seq; resume from seq; outside the 256 KiB ring → snapshot | §5 | OK | `ring.rs`, `pane.rs:393`; `server.rs::resume_seq_within_and_outside_ring`, `ring::tests::ring_window` |
| 17 | clean-room shell integration via ZDOTDIR/--rcfile, OSC 7/133 | §5 | OK | `shellint.rs`; `tests/shell.rs` zsh/bash/fish (3 passed) |
| 18 | events `pane.cwd`, `pane.command_started`, `pane.command_finished{exit}` | §5 | OK | `pane.rs` `on_output`; `tests/shell.rs` |
| 19 | frame = len:u32be kind:u8 channel:u32be payload | §6 | OK | `proto/src/frame.rs`; `frames.rs::golden_hello_request_frame`, `prop_frames_roundtrip_split_reads` |
| 20 | kinds 1–5; CTRL only on ch 0, others never on ch 0 | §6 | OK | `Frame::validate`; `frames.rs::malformed_frames_rejected` |
| 21 | DATA = seq:u64be + bytes; CREDIT = u32be; CLOSE = msgpack reason | §6 | OK | `frames.rs::prop_data_accessor`, `credit_accessor`, `close_and_fetch_payloads_roundtrip` |
| 22 | max frame 1 MiB, oversize rejected from the header alone | §6 | OK | `FrameCodec::decode`; `oversize_frame_rejected_on_decode_from_header_alone`, `max_size_frame_accepted` |
| 23 | partial frames / byte-at-a-time decoding | §6 | OK | `prop_frames_roundtrip_byte_at_a_time` |
| 24 | junk / unknown kinds never panic | §6 | OK | `prop_decoder_never_panics`. An unknown kind drops the whole connection (F23). |
| 25 | Envelope Request/Response(ok\|err{code,message,data?})/Event shapes | §6 | OK | `envelope.rs`; `envelope.rs::every_method_roundtrips`, `error_response_roundtrip_and_codes` |
| 26 | events only for subscribed topics (`pane.*`/`*` globs accepted) | §6 | OK | `server.rs` etask `subs.matches`; `envelope.rs::subscribe_topic_patterns`, `server.rs::pane_events_title_bell_program_kill`. The client-side test `client.rs::events_follow_subscription` does not compile (F2). |
| 27 | hello{proto,client_name,client_id,caps} → welcome{proto,daemon_version,host_id,os,arch,caps} | §6 | OK | `handshake.rs`; `server.rs::handshake_welcome_and_host_info` |
| 28 | major mismatch → `err.incompatible` and close | §6 | OK | `server.rs::handshake_major_mismatch_is_rejected_and_closed` |
| 29 | after incompatible, the app re-bootstraps the daemon | §6 | **WRONG** | `classify.rs:90` makes it Fatal (ssh/command). For script connectors it retries forever. `host.rs` never bootstraps on reconnect (F3). |
| 30 | first request must be hello | §6 | OK | `server.rs::first_request_must_be_hello` |
| 31 | pane.spawn/attach{resume_seq}/detach/resize/focus/kill{signal}/snapshot | §6 | OK | `daemon.rs` `dispatch`; `server.rs` tests |
| 32 | session.list/create/rename/kill, layout.get/put | §6 | OK | `server.rs::session_lifecycle_and_layout` |
| 33 | session.respawn | §6 | MISSING | falls through to `UnknownMethod` (`daemon.rs` dispatch `other =>`) |
| 34 | repo/worktree/git/nvim/plugin methods + their events | §6 | MISSING (other milestones) | `server.rs::unknown_and_out_of_scope_methods` expects UnknownMethod |
| 35 | credit window default 512 KiB, CREDIT top-ups | §6 | OK* | `client.rs` `DEFAULT_WINDOW`, `PaneChannel::recv`. The proving tests `bulk_output_needs_credit_topups` and `credit_grants_and_out_of_order_data` do not compile (F2). `reconnect.rs` covers this only indirectly. |
| 36 | running out of credit = full queue → lagging | §6 | WRONG (minor) | `outq.rs` lags only once 1 MiB is queued, not when credit runs out (F13) |
| 37 | CTRL has no credit limit but is rate-limited | §6 | **MISSING** | `outq.rs:126` `push_ctrl` is unbounded; `server.rs:214` spawns one task per request (F7) |
| 38 | big results paged ≤256 KiB | §6 | N/A | git is not implemented in mmuxd. Snapshots travel on CTRL at up to 900 KiB, which is not paged. |
| 39 | channel ids from 1, never reused (accepted) | §6 | OK | `channel.rs`; `frames.rs::channel_allocator_skips_ctrl_and_never_reuses` |
| 40 | ssh = `/usr/bin/ssh -T -o ServerAliveInterval=15 host -- ~/.local/bin/mmuxd bridge` | §7 | OK | `ssh.rs` `argv`; `ssh::tests::argv_shape`, `exec_through_fake_ssh` |
| 41 | local host: unix socket directly, no bridge | §7 | OK | `local.rs`; `local::tests::connects_to_socket` |
| 42 | bridge socket lookup: XDG → `~/.local/state/mmux` (macOS: AppSupport) | §7 | UNTESTED (fallbacks) | `paths.rs` `runtime_dir`. Tests set `XDG_RUNTIME_DIR` only (`tests/bridge.rs`). |
| 43 | bridge starts the daemon on demand (`serve --daemonize`) and waits | §7 | OK | `bridge.rs` `connect_or_start`; `bridge.rs::bridge_starts_daemon_and_splices`, `serve_daemonize_and_single_instance` |
| 44 | bridge copies bytes until EOF, with no logic | §7 | OK | `bridge.rs` `run`; `bridge_starts_daemon_and_splices` |
| 45 | probe `uname -sm; ~/.local/bin/mmuxd --version` | §7 | OK | `bootstrap/mod.rs` `PROBE_SCRIPT`; `probe_script_runs_locally`, `probe_parsing` |
| 46 | missing or older → pick the target binary, upload to `mmuxd.new` via `cat >`, sha256 check, mv | §7 | UNTESTED | `bootstrap::install`. Only `e2e_1` (ignored, docker) exercises it; the sha-mismatch branch has no test at all. |
| 47 | `mmuxd upgrade` after install | §7/§15 | **MISSING** | `bootstrap/mod.rs:332` calls a nonexistent subcommand with `\|\| true` (F4). This is a BUILD TODO, not an accepted deviation. |
| 48 | ships x86_64/aarch64-linux-musl + universal-apple-darwin | §7 | OK | `triples_for`; `bootstrap::tests::triples` |
| 49 | reconnect backoff 0.25 s → 10 s | §7 | OK | `backoff.rs`; `backoff::tests::spec_sequence`. There is no jitter or healthy-reset (F12). |
| 50 | re-handshake, re-subscribe, `pane.attach{resume_seq}` per pane | §7 | OK | `host.rs` `install_client`; `reconnect.rs::resume_after_drops_loses_nothing`, `resubscribes_after_reconnect`, `snapshot_when_resume_seq_is_gone` |
| 51 | resume_seq off-by-one / overlap trimming | §7 | OK | `host.rs:117` `PaneSlot::accept`, `ring.since(seq)` inclusive; `resume_after_drops_loses_nothing` (no lost or duplicated bytes) |
| 52 | "reconnecting" state with stale contents | §7 | OK | `PaneOutput::Reconnecting`; reconnect tests |
| 53 | Connector trait prepare/exec/open_stream/classify | §7 | OK | `connector/mod.rs` |
| 54 | kinds local / ssh / command / script | §7 | OK | `registry.rs`; per-kind tests |
| 55 | config `[hosts.X]` / `[connectors.X]`, including the spec example | §7 | OK | `config::tests::parses_spec_example` |
| 56 | `before` steps in order, first failure stops; interactive steps | §7 | OK / UNTESTED (interactive) | `command::tests::before_failure_stops`. No test covers `interactive = true`. |
| 57 | stream/exec/upload templates; upload defaults to exec + `cat > dst` | §7 | OK | `command::tests::exec_upload_stream_via_local_wrapper` |
| 58 | template vars target/user/remote_mmuxd/cmd/src/dst/host.\*/env.\* | §7 | OK | `template::tests::host_env_and_braces`, `expands_spec_examples` |
| 59 | spec example templates actually work | §7 | **BUG** | The SSM `command='{cmd}'` example is a shell syntax error. `{raw.cmd}` breaks too, because `PROBE_SCRIPT` contains `'` (F14, demonstrated). |
| 60 | commands run via `/bin/sh -c` with the login environment | §7 | UNTESTED | `process.rs` `capture_login_env` is never called anywhere; the CLI inherits its env |
| 61 | `reauth_on` (OR of rules, accepted) | §7 | OK | `classify::tests::spec_rules_are_or`, `and_rules` |
| 62 | `session_ttl`: re-run `before` proactively | §7 | **WRONG** | `prepare.rs:58` checks the ttl only lazily, at the next prepare (F9) |
| 63 | script: `<path> stream\|exec\|prepare`, host JSON on fd 3 | §7 | OK | `script.rs` `spawn`; `script_connector.rs::exec_gets_host_json_prompt_answer_and_cmd` |
| 64 | script fd 4 step/prompt/open_url/notify, answers on fd 5 | §7 | OK | `script_connector.rs::prepare_reports_steps_urls_notes`, `stream_after_prompt` |
| 65 | script exit codes 0 / 75 retry / 77 reauth / else fatal; stderr shown | §7 | OK | `script_connector.rs::exit_codes_classify`, `classify::tests::script_exit_codes` |
| 66 | connect flow prepare → probe/bootstrap → stream → handshake → attach | §7 | OK | `host.rs` `connect`/`establish`; `reconnect.rs::initial_connect_classification` |
| 67 | on drop: Retry / Reauth (re-prepare) / Fatal (host failed + reason) | §7 | OK | `reconnect.rs::reauth_reruns_prepare`, `fatal_gives_up` |
| 68 | interactive `before` steps run in a temporary local PTY pane | §7 | WRONG (CLI) | `ui.rs:60` inherits the TTY and clashes with raw-mode attach (F10). The app side is N/A. |
| 69 | several hosts share one prepare; cached for session_ttl | §7 | OK | `prepare::tests::shared_and_ttl`, `reconnect.rs::shared_prepare_across_hosts` |
| 70 | `mmux host test <name>` runs prepare/exec/stream verbosely | §7 | OK | `mmux-cli/src/hosttest.rs`; `cli.rs::host_test_local_ok_and_failures_exit_codes` |
| 71 | install to `~/.local/bin`, register launchd agent / systemd `--user` unit, no root | §15 | UNTESTED | `bootstrap::register_service`, `systemd_unit`, `launchd_script`. Acknowledged as a BUILD TODO. The unit's `Restart=on-failure` clashes with the bridge-started daemon (F4). |
| 72 | Linux: check `loginctl show-user`, offer enable-linger | §15 | UNTESTED | `register_service` (hint only) |
| 73 | no service manager → bridge starts the daemon on demand | §15 | OK | `bridge_starts_daemon_and_splices` |
| 74 | keeps running with no clients; exit-empty configurable, default off | §15 | OK (default) / MISSING (config) | no `exit_empty` anywhere in `mmuxd/src` |
| 75 | socket dir 0700, socket 0600 (no umask race) | §16 | OK | `main.rs` `umask(0o077)` before bind; `server.rs::socket_and_dir_permissions` |
| 76 | peer uid == daemon uid (SO_PEERCRED/getpeereid) | §16 | OK | `server.rs` `serve`; `peer_uid_enforced_on_socket`, `peer_uid_check_unit` |
| 77 | no network listener in v1 | §16 | OK | only `UnixListener` in `mmuxd/src` (grep) |
| 78 | binaries checked against hashes **embedded in the signed app** before the mv | §16 | **WRONG** | `bootstrap/mod.rs:267` hashes whatever file sits in `$MMUX_DIST` at runtime (F5) |
| 79 | no secrets in the state file; `*_TOKEN`/`*_KEY` env overrides not saved | §16 | MISSING (latent) | There is no secret filter anywhere. WIP `journal.rs:59` `Rec::Pane(Pane)` would persist `env_overrides` (F20). |

### Counts

| Status | Count |
|---|---|
| OK | 58 (including #35 OK\*, whose test is broken) |
| UNTESTED | 8 |
| MISSING | 6 (2 of them out-of-milestone or latent: #34, #79) |
| WRONG | 5 |
| BUG | 3 |
| N/A | 1 |

The checklist has 79 rows. Rows #56 and #74 carry two statuses and are counted once under each.

## (b) Findings, ranked by severity

### F1 — HIGH, BUG (demonstrated): an oversize snapshot wedges the whole connection

**Where:**
- `mmuxd/src/pane.rs:572` `snapshot()`
- `mmuxd/src/server.rs:133` writer

**Why it's wrong:** The cap loop `[1000, 200, 0]` trims only scrollback. The visible screen by itself can exceed `MAX_FRAME_LEN`: a 400x120 truecolor screen is 1.84 MB. `Frame::ctrl` does not validate, so the oversize frame is queued anyway. When `writer.feed()` fails with `Oversize`, the writer task simply `return`s:
- The socket is not shut down.
- The reader loop keeps accepting requests.
- Every later response, and the DATA for every pane on that connection, piles up in `ConnOut` forever.

The client sees no EOF, so `HostConn` never reconnects. The same thing happens through the `pane.resync` frame (`resync_frame`) and through `pane.snapshot`.

**Failure scenario:**
1. A user on a 5K display runs btop/lazygit with truecolor in a 400x120 pane.
2. A second client (or a reconnect) calls `pane.attach`, which hangs.
3. All other panes on that connection freeze. The app shows "connected" with dead panes.
4. A lagging client is resynced and freezes the same way.

Demonstrated by `zz_review::big_snapshot_wedges_connection`: attach gets no response within 5 s, and `host.info` afterwards gets none within 3 s.

**Fix:**
1. In the writer, on an encode error, log it and tear down the connection (`out.close()` and shut down the socket) so that the client reconnects.
2. Make snapshots fit:
   - stream the snapshot in chunks (for example a `snapshot` sequence of CTRL frames, or in-band on the pane channel before DATA), or
   - compress it (zstd), and as a last resort degrade to a snapshot without SGR.
3. Assert `wire_len() <= MAX_FRAME_LEN` in `respond()`/`resync_frame`.
4. Add a 400x120 truecolor test.

### F2 — HIGH, test suite broken: `mmux-core` client tests do not compile

**Where:** `mmux-core/tests/client.rs:269`: `PaneResync { pane, seq: 100 }`. The struct has since gained `channel` and `snapshot`.

**Impact:**
- `cargo test -p mmux-core` and `cargo clippy --all-targets` fail.
- 7 tests silently stop proving anything:
  - `handshake_and_incompatible`
  - `concurrent_requests_correlate`
  - `events_follow_subscription`
  - `pane_io_seq_and_close`
  - `bulk_output_needs_credit_topups`
  - `credit_grants_and_out_of_order_data`
  - `resync_is_routed_in_order`
- Any proof file that cites these tests is stale.

**Fix:** add `channel: None, snapshot: None` there (or derive `Default` and use `..Default::default()`), then re-run.

### F3 — HIGH, WRONG §6: an incompatible daemon is never re-bootstrapped

**Where:**
- `mmux-core/src/connector/classify.rs:90`: `classify_ssh` returns Fatal for incompatible.
- `classify_script`: `exit: None` → Retry.
- `conn/host.rs` `reconnect_once` → `establish(need, false)`, which never bootstraps. The `bootstrapped` flag is sticky.

**Why it's wrong:** The spec says "Major version mismatch → … the app re-bootstraps the daemon."

**Scenario:**
1. The app ships proto 2. The remote daemon (proto 1) is still running (see F4).
2. For ssh/command connectors, the host goes Failed permanently, and the "Reconnect" button repeats the same failure.
3. For script connectors, it retries every 10 s forever: a reconnect storm.

**Fix:**
1. Map `ConnError::Incompatible` to a dedicated class (or an internal path) that runs `bootstrap::ensure` with `Policy::Always` plus a daemon restart.
2. Retry the handshake once, then report Fatal.

### F4 — HIGH, MISSING: no `mmuxd upgrade`; installed upgrades never take effect, and the systemd unit fights the bridge daemon

**Where:**
- `bootstrap/mod.rs:332`: `~/.local/bin/mmuxd upgrade >/dev/null 2>&1 || true`. `mmuxd/src/main.rs` has no `upgrade` subcommand.
- `bootstrap/mod.rs:338`: unit with `Restart=on-failure`.

**Scenario:**
1. Bootstrap replaces the binary. The old daemon keeps running the old code, and the error is swallowed.
2. The next probe reads the *new binary's* `--version`, decides `UpToDate`, and the restart never happens.
3. On a first install with systemd: if the bridge has already started a daemon, `systemctl --user enable --now` starts a second `mmuxd serve`.
   - It loses the flock (`main.rs` prints "another mmuxd holds", exit 1).
   - systemd restarts it until StartLimitBurst and marks the unit failed.
   - `enable --now` still returned success, so no hint is shown.

**Fix:**
1. Implement `upgrade`: read the pid file, SIGTERM, wait for the socket to vanish, and warn if panes are live, as §15 v1 says.
2. Restart via `systemctl --user restart` / `launchctl kickstart -k` when a unit is registered.
3. Have the bridge prefer starting the unit when one exists.
4. Make a lock loss exit 0, so `Restart=on-failure` does not loop.

### F5 — MED-HIGH, WRONG §16: bootstrap hashes are not embedded

**Where:** `bootstrap/mod.rs:267`. `our_sha = sha256(read($MMUX_DIST/<triple>/mmuxd))`.

**Why it's wrong:** The remote check proves only that the transfer was intact. It does not prove the binary is the one the app shipped. A swapped or tampered file in `target/dist`, or a hostile `MMUX_DIST`, is installed and "verified".

**Fix:**
- `scripts/dist.sh` writes `dist/SHA256SUMS`, which is embedded with `include_str!` (or set by the app bundle at build time).
- Verify the local file against the embedded hash first, and the remote copy against the same embedded hash.
- Refuse to install on a mismatch.
- Add unit tests for the local-mismatch and remote-mismatch branches.

### F6 — MED, BUG (demonstrated): connector processes leak on every reconnect

**Where:** `connector/process.rs:78`: `kill_on_drop(true)` kills only the direct child.

**Why it's a bug:** `prepare_cmd` calls `setsid()`, so the child's pid is also its pgid. But `sh -c "cd x && corp-ssh … bridge"` keeps `sh` as the parent. SIGKILL to `sh` orphans `corp-ssh`, which keeps the remote bridge and a daemon connection open. The demo's `sleep 7771` survived the drop.

**Scenario:** on a flaky VPN overnight, every Retry leaves another ssh/ssm session running. Wrappers that rate-limit sessions start failing, and the remote daemon accumulates dead connections.

**Fix:** give `ProcHandle` a `Drop` (and `finish`) that sends SIGTERM to `-pid`, waits briefly, then SIGKILLs `-pid`. Do the same for `run()` on timeout.

### F7 — MED, MISSING §6 "CTRL … rate-limited": the CTRL queue and request concurrency are unbounded

**Where:**
- `mmuxd/src/outq.rs:126`: `push_ctrl` appends unconditionally.
- `server.rs` etask forwards every bus event.
- `server.rs:214`: `tokio::spawn` per request.

**Scenario 1:** A client subscribed to `*` sits behind a stalled ssh link, which can stay up for about 45 s before ServerAlive fails. Meanwhile a TUI rewrites its title on every frame, so each PTY read emits a `pane.title` event and the CTRL deque grows without bound. Many such panes multiply that.

**Scenario 2:** A buggy client pipelines 100k requests, which spawns 100k tasks.

**Fix:**
- Cap the CTRL queue bytes.
- Coalesce latest-wins events (title, cwd, program, per pane).
- On overflow, drop events and send a `host.events_lagged` marker.
- Add a per-connection token bucket and a semaphore of in-flight dispatches, returning `busy` when exceeded.

### F8 — MED, BUG: unbounded pane input queue

**Where:** `mmuxd/src/pane.rs:386` (`pending.extend_from_slice`) plus the unbounded `PaneCmd` mpsc.

**Scenario:** the foreground program is stopped (^Z'd job holding the TTY, or a hung process), and the user pastes a 200 MB log or `mmux send` loops. The daemon's RSS grows until OOM, and one pane can take down every session on the host.

**Fix:** cap `pending` (for example 1 MiB) and stop reading INPUT for that channel while full (pause the conn reader or drop with a CLOSE/err), or credit-control INPUT the same way as DATA.

### F9 — MED, WRONG: `session_ttl` is not proactive

**Where:** `connector/prepare.rs:58`.

**Why it's wrong:** The TTL is checked only when `prepare` is next called. The spec says to re-run `before` *proactively* after `session_ttl`.

**Scenario:** a 10 h Kerberos ticket expires mid-day. Nothing happens until the next network drop, and the user then gets surprise MFA prompts during a reconnect instead of a planned refresh.

**Fix:** a timer in `HostConn` (or in `PrepareCache`) that runs `prepare(Need::Fresh)` at `done_at + ttl − margin` for live hosts.

### F10 — MED, BUG: interactive reauth during `mmux attach` cannot take input

**Where:** `connector/ui.rs:60` `run_on_tty` inherits stdin, while `mmux-cli/src/attach.rs` has the terminal in raw mode and a thread blocked in `stdin.read`.

**Scenario:**
1. A `reauth_on` match fires mid-attach and runs `kinit` / `corp-vpn up` (`interactive = true`).
2. Keystrokes race between the attach reader thread and the tool.
3. Echo and line editing are off because the terminal is still raw.
4. The MFA step hangs or fails.

The spec asks for a temporary local PTY pane.

**Fix:** pause the stdin pump and restore cooked mode around `run_interactive` (a `TerminalUi` hook), or run the step in a fresh PTY bridged to the terminal.

### F11 — MED, BUG: a dropped `AttachedPane` or `PaneChannel` leaks on both sides

**Where:**
- `conn/host.rs`: `AttachedPane` has no `Drop`.
- `conn/client.rs`: `PaneChannel::drop` only retires the channel locally and sends no CLOSE.

**Scenario:** the app closes a tab without calling `detach()`.
- The slot stays in `sh.panes` and is re-attached on every reconnect.
- The daemon keeps the subscriber: up to 1 MiB queued, then permanently lagging.
- The departed view's size still takes part in the size policy (`daemon.rs` `apply_size`).

**Fix:** `Drop` for `AttachedPane` removes the slot. `PaneChannel::drop` sends a CLOSE frame with `try_send`, which the daemon already handles as a detach.

### F12 — LOW-MED, BUG: reconnect storms

**Where:** `conn/host.rs:354`: each drop gets a fresh `Backoff`.

**Why it's a bug:** A connection that handshakes and then dies immediately (daemon crash on attach, the F1 wedge plus a call timeout, a wrapper killing idle sessions) reconnects every 250 ms forever. With no jitter, N hosts behind one VPN reconnect in lockstep.

**Fix:**
- Reset backoff only after the connection has been healthy for ≥10 s.
- Add ±20 % jitter.
- Cap the rate of consecutive immediate drops.

### F13 — LOW, WRONG: running out of credit is not treated as lagging

**Where:** `outq.rs` `push_data`. It lags only when queued bytes exceed `QUEUE_CAP`. The spec equates credit exhaustion with a full queue.

**Impact:** small. The daemon can hold up to 1 MiB per silent channel instead of resyncing earlier.

**Fix:** either document the deviation in BUILD.md, or mark the channel lagging when `credit == 0` and the queued bytes exceed one window.

### F14 — MED, BUG (demonstrated): the spec's SSM connector example cannot work

**Where:**
- `connector/template.rs` `expand` (accepted single-word quoting).
- `bootstrap/mod.rs` `PROBE_SCRIPT` contains `cut -d' '`.

**Why it's a bug:**
- Verbatim `command='{cmd}'` produces `command=''sh -c '\''…` and fails with `/bin/sh: unexpected EOF`.
- The `{raw.cmd}` escape hatch also breaks inside `'…'`, because the probe/upload command lines contain single quotes.

The parser accepts the config silently (`parses_spec_example` passes), so the failure appears only at connect time, as a confusing Fatal or Retry.

**Fix:**
- Lint templates at config load. Reject a quoted `{var}` that appears inside single quotes, and point to the right form.
- Provide a `{cmd_b64}` (or similar) variable for wrappers that need a nested-quote-safe form.
- Update the spec example.
- Add a test that runs the SSM template through `sh` with the real `PROBE_SCRIPT`.

### F15 — LOW, BUG: exited panes' channels are never removed from `ConnCtx.channels`

**Where:** `pane.rs` `finish` → `close_sub` only queues the CLOSE frame. `server.rs` `ConnCtx.channels` keeps the `Arc<PaneHandle>`.

**Impact:**
- Long-lived app connections accumulate handles of killed panes.
- `channels_for()` returns dead channels.
- `pane.detach` on an exited pane answers OK and echoes a second CLOSE.

**Fix:** when the outq writes a CLOSE, or when the actor finishes, notify the connection to remove the entry.

### F16 — LOW, BUG: `conn_gone` skips re-applying size

**Where:** `daemon.rs:459`. It removes this connection's views without calling `apply_size`, so a pane resized by a client that only sent `pane.resize`, and never attached, keeps the departed size.

**Fix:** call `apply_size` for each touched pane.

### F17 — LOW, BUG: `call_raw` close race

**Where:** `conn/client.rs:345`. The code checks `is_closed()` before inserting into `pending`. If the connection closes in between, `close()` has already cleared `pending`, and the caller waits the full 30 s timeout.

**Fix:** insert first, then check closed (and remove if so).

### F18 — LOW, BUG: blocking reaper per removed pane

**Where:** `pane.rs` shutdown path, `spawn_blocking(wait_blocking)`. A child that ignores SIGHUP holds a blocking-pool thread forever (the pool is capped at 512).

**Fix:** escalate to SIGTERM and then SIGKILL after a grace period, or reap with periodic `WNOHANG` from the async side.

### F19 — LOW, MISSING: `exit-empty` is not configurable

The default (off) behaviour is correct, but there is no setting. `mmuxd/src/config.rs` (WIP) has only `[restore]`.

### F20 — LOW (latent), §16: no secret filtering for env overrides

**Where:**
- `daemon.rs` `pane_spawn` stores `env_overrides` verbatim.
- WIP `journal.rs:59` `Rec::Pane(Pane)` serializes the whole `Pane`.

**Impact:** once the journal is wired in, `GITHUB_TOKEN=…` passed to `pane.spawn` lands in `journal.log`.

**Fix:** filter `*_TOKEN`, `*_KEY` (and probably `*_SECRET`, `*PASSWORD*`) at journal serialization, and add a test.

### F21 — LOW, BUG: DATA scheduling fairness

**Where:** `outq.rs:286` iterates a `HashMap` in a fixed order, and the first channel can spend the full 256 KiB budget every round. Starvation is bounded by credit (512 KiB), but a high-output pane delays interactive echo in other panes on the same connection.

**Fix:** keep a round-robin cursor or a per-channel quantum.

### F22 — LOW, BUG: concurrent `pane.attach` on the same pane yields two channels

**Where:** `daemon.rs:428`. Requests are dispatched concurrently (`server.rs:214`), and the detach-old-then-attach step is not atomic, so two in-flight attaches both survive.

**Fix:** serialize per (conn, pane), or re-check after allocation.

### F23 — INFO: an unknown frame kind drops the whole connection

**Where:** `frame.rs` `FrameKind::try_from` → `UnknownKind` → `server.rs` breaks the read loop.

**Impact:** forward-compatible additions (kind 8…) from a newer peer at the same proto major will disconnect.

**Fix:** decode unknown kinds as opaque frames and ignore them on unknown channels. Alternatively, state in the spec that new kinds require a proto bump.

## Notes on proof files

- Proofs that cite `mmux-core/tests/client.rs` (C1, R-series) are not reproducible right now, because the file does not compile (F2).
- No proof covers a remote install end to end: e2e tests are `#[ignore]` and need docker. Treat "bootstrap verified" claims as unproven by the default suite.
