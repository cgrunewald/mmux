# mmux build log (orchestration state)

CI: `.github/workflows/ci.yml` (Linux + macOS build/test, unsigned app). Releases: [RELEASING.md](RELEASING.md).

Goal: build everything in docs/design.html; prove every feature with tests/e2e; track proof in docs/proof.js
(+ docs/proof/*.txt); adversarial spec-review agents per wave; final UX review agents.

Rules for every agent brief:
- No copyleft code (THIRD_PARTY.md). Never read ~/scratch/herdr. herdr only executed as a program in tests.
- No git commits (user rule). No PRs.
- Each agent owns disjoint dirs; writes docs/proof/<TASK>.txt; short report back.

## Waves
1. DONE mmux-vt (V1, S2) · mmux-proto (P1, P2) · e2e docker harness (R5 partial)
2. DONE (fixes pending review-1) mmuxd: pty + pane actor + fanout/resync + server/handshake + sessions + bridge (D1–D4, R1) ;
   mmux-core connection layer + connectors (C1, R6, R2, R7) ; mmux-cli attach (L1) ; bootstrap (R3) ; reconnect (R4)
   → adversarial review #1 (protocol + daemon vs §5/§6/§7)
3. LIBS DONE (mmux-git, plugins; daemon wiring pending) git/worktree/resource/nvim (G1–G4, G7, I1, I2, N1, N2) ; journal/restore (Y1, Y5–Y7) ; plugins (X1–X3, X5)
   → adversarial review #2
4. MODEL DONE (158 tests); mmux-ffi runtime IN PROGRESS — mmux-core app logic: AppState, layout geometry, commands, config, keymap, which-key, nested-mux, themes,
   palette, ctl server, element tree (Q1–Q4, K1–K5, T1, Z1–Z3, Z6, I3, G8, Y8)
5. IN PROGRESS (started early on FFI-independent parts) Swift app (A1–A9, G5, G6, I4, X4, Z4, Z5, Z7, N3) + offscreen fixtures + ctl-driven UI tests
   → adversarial review #3 (app vs §11–§14 + mocks)
6. Full e2e matrix in docker (multi-host, corp connector, netcut resume, restore after daemon restart/"reboot",
   herdr/tmux nested) ; M8 items (H1 re-exec, H3 perf; H2 QUIC, H4 WASM, Z10 --os as stretch)
7. Final UX review agents (beauty + bugs) → fix → re-shoot gallery from the real app.

## Decisions taken during build
- D16: renderer = libghostty-vt in core + Swift grid renderer (libghostty embedding lacks external IO).
- D17: copyleft removed from vendor; own shell integration.
- Proto ambiguities resolved (wave 1): hello is a Request("hello")→Welcome; param shapes as implemented in mmux-proto;
  git.diff scope=ref uses `base`; paging via cursor/next_cursor; FNV-1a hunk ids; channel ids allocated by daemon from 1,
  never reused; FETCH has req id + `more`; added resource.portfwd.open (one PORTFWD channel per TCP conn, credit-controlled);
  host.subscribe accepts `pane.*`/`*` globs.
- Linux builds: always `mise exec zig@0.16.0 -- cargo zigbuild --target aarch64-unknown-linux-musl` (bare cargo-zigbuild fails).
- mmux-model: pure app-logic crate (no I/O) split out of mmux-core to allow parallel work; mmux-core re-exports it. Spec 'all logic in Rust' unchanged.
- Wave 2 conn-layer deviations (accepted): template values are shell-quoted single words ({raw.x} for unquoted);
  reauth_on rules OR'd with optional && inside a rule; first reconnect after a live drop is plain Retry; client sends
  initial 512 KiB CREDIT (daemon channels start at 0); script connector exec reuses last prompt UI; pane.resync carries
  the snapshot in-band on the pane channel.
- TODO from conn agent: mmuxd `upgrade` subcommand; service files assume foreground `mmuxd serve`; test systemd/launchd
  registration (needs a systemd-capable test image) .
- Review #1 (docs/proof/REVIEW-1.md): 79 checks — 58 OK / 8 untested / 6 missing / 5 wrong / 3 bug; 23 findings.
  Daemon fixes (F1 chunked snapshots + close-on-writer-failure, F7, F8, F4 daemon half) → daemon agent;
  client fixes (F3 re-bootstrap, F4, F5 embedded hashes, F6 killpg, F9 quoting, F10, F11–F23) → conn agent.
- mmux-model done (158 tests). Deviations accepted: own fuzzy matcher (nucleo MPL), when-passthrough beats plain
  bindings (needed for nested mux), unbound keys in non-main modes pass to pane, workspace ≥10 → a,b,…, pane header
  row counts toward min size 2x2. Follow-ups: paper theme 4th host color contrast; theme diag column.
- mmux-git done as library (58 tests mac+linux). Wiring TODO for daemon: GitService events, Call::Git*/Repo*/Worktree*/
  Resource* mapping, has_live_panes, on_command_finished(cwd), resource_open channel alloc + FETCH handle, PORTFWD,
  repo journal persistence. Deviations: no rename detection, raw bytes diff (no filters), oversized hunk → binary.
- Plugins done as library (X1 X2 X5; X3 needs daemon wiring). Proto additions by orchestrator: pane.write, pane.decorate
  (+ pane.decorated event), pane.rerun, PluginCommandParams.context. nodejs added to e2e Dockerfile (rebuild needed).
- Workspace-load fragility: agents creating crates break `cargo` for everyone mid-edit; test in scratch workspaces
  (scratchpad/ws-*) that symlink only the needed crates.
- Daemon wave 3c DONE: journal/restore (Y1 Y5 Y6 Y7), nvim broker (N1, N2 partial), `mmuxd upgrade`, CTRL token bucket
  500/s burst 1000, ≤64 in-flight, event queue drop >8 MiB / close >32 MiB, pane input cap 1 MiB (+pane.input_dropped),
  serve under a service manager takes over the lock; elsewhere exits 0 when already running.
- Chunked snapshots (F1): >512 KiB → Snapshot{total_len, chunk_id} + `snapshot.chunk` events (≤768 KiB, in order,
  requester only, before DATA). Typed in proto by orchestrator, along with pane.set_private, session.set_restore,
  session.forget, PaneSpawnParams.private, host.events_lagged, pane.input_dropped.
- Conn review-1 fixes DONE: re-bootstrap on incompatible, upgrade verified (e2e_6), build-time embedded hashes,
  killpg, context-aware template quoting (SSM example passes sh -n + fake aws), ttl refresh, interactive reauth
  inside attach, jitter + 10 s stable reset. e2e 6/6.
- Daemon wave 3d DONE: mmux-git + plugin host wired, PORTFWD, nvim routing by worktree, F23 (unknown frame kinds skipped).
  Pane gained `worktree`, `badges`. Whole workspace builds (all targets).
- mmux-ffi DONE: hand-written C ABI + Swift package (UniFFI MPL excluded), docs/ffi-api.md, 24 Rust tests.
  Gaps → follow-up: SessionAttach/WorktreeNew/NvimOpen/Plugin/Git/OpenResource actions, mmux:// over FETCH, connector
  before-steps in a temp pane, prompt request API, sidebar host order (mmux-model sorts by id), mmux-vt force_full bug.

## Host safety (2026-11-30)
- herdr crashed on the host during the last session while app/UI tests ran there. Rule: every app/GUI/ctl test runs in a tart macOS VM. Nothing launches on the host.

- UX-1 core done (UX1-core.txt): diff fixture, sidebar groups, host order/colors/labels, dots/attention, status ↑2, palette dedupe. 168+69+16 tests.
- Wave 6 infra, wave 7 core, review #2, UX-1 swift running.
- Review #2 (REVIEW-2.md): 91 clauses — 62 OK / 8 untested / 8 missing / 7 wrong / 6 bug. F1-F6,F8-F10 + missing → review2-fix agent; F7 → wave7 core agent.
- Review-2 fixes DONE (REVIEW-2-fixes.txt): F1-F6, F8-F10, F12, F14, pr resource, client.list, exit_empty. git 60 / plugin-host 38 / mmuxd 75. Follow-ups routed: handoff redaction→infra, ctl scoping+hash test+ClientList proto→core.
- UX-1 Swift DONE render-side (UX1-swift.txt); all GUI in VM. Remaining C1-C10 (core layout/fixture) → UX core agent round 2. No images approved yet.
- Swift wave-7 render done (diff split/cursor, plugin views, terminal settings, approve groups, selection); shots docs/img/app-wave7/. VM harness → rsync + lock.
- Wave 8 daemon DONE (W8-daemon.txt): git.discard (raw typed), layout LWW broadcast test, nvim.* events, idle CPU 3.2%→~0.
- Wave 6 infra DONE: S4 R3 R5 R9 K5 H1. Matrix a-h green; case b reauth flaky (core timing). ssh throughput only ~3 MiB/s in matrix perf → investigate. herdr license in THIRD_PARTY.md to recheck.
- x86_64-apple-darwin dist rebuilt after QUIC (fresh).
- Wave 9 QUIC DONE (H2.txt). Linux mmuxd 10.05 MB. --quic carried across re-exec via MMUX_QUIC_LISTEN.
- TODO final: full scripts/dist.sh (all targets) after wave 10/11 land — aarch64-darwin + x86_64-musl slices predate QUIC.
- Wave 11 WASM DONE (H4.txt), feature off by default (+5.7 MB). Follow-up: slim wasmtime features to fit 15 MB.
- Wave 10 DONE (W10.txt): ssh bulk 103-111 MiB/s (115-120% of ssh -tt); old 3 MiB/s was pty-limited `yes` workload. Case b race fixed in conn/host.rs (refresh only while connected), 10/10 green.
- DECIDED (user, 2026-11-30): when all clients lag → resync (spec §5 unchanged).
- TODO final: full matrix rerun to refresh E2E-matrix.txt g lines.
- WASM slim: can not fit 15 MB (aarch64 15.56, x86_64 19.43 with wasm). Off by default. DECIDED (user, 2026-11-30): WASM stays off by default (opt-in `--features wasm`). [profile.dist] now in Cargo.toml.
- Wave 12 DONE: X4 A6 Z10; ui-test 27/27 in VM. VM: SIP off + screen lock disabled (Z10 only, guest-only).
- Final workspace tests: 603 passed, 0 failed, 26 ignored (docker/VM-gated). dist all targets fresh.
- Final fix round DONE: Rust 45 FIXED/1 REJECTED, Swift 40 FIXED/3 REJECTED, S→R7 fixed by orchestrator. ui-test 42/42 in VM.
- Final docker matrix (2:56-3:01 PM MST): 15/16; m_e2 nested tmux flaked once (window 1 blank), 3/3 on rerun → RCA agent running.
- e3 RCA DONE: test paste-timing + REAL mmuxd bug (program name cached per pgrp → ssh shown as bash) fixed in pane.rs poll_program + test. case e 10/10 no load, 10/10 valid under load.
- Disk hit 100%: removed stale scratch ws clone (42G) + cargo incremental caches (~34G). Recheck mmuxd review2 worktree.create timeouts in final run (agent saw them under load 60-120).
- Final verification run (5:4x PM MST): workspace 635 passed / 5 failed (mmuxd review2, only under full parallel run; alone 9/9) / 25 ignored; dist all 5 targets fresh; matrix 15/16 (g: 1,076,656 bytes unaccounted in bulk coverage). Both → RCA agent. Visual review APPROVED, QA SHIPPABLE.
- Final RCA (E2-flake-rca.txt C1-C3): C1 review2 = product latency, FSEvents stream restarted per watch path (up to 5x) → batched update_paths + spawn_blocking (2.6s→0.5s); C2 case g = test counted from first DATA, not attach seq (no bytes lost; now asserts contiguity); C3 REAL bug: lagging client got no final resync on pane exit → fixed + test. C4 verification run by orchestrator (agent died on network error).
- DONE (~6 PM MST): 83/83 tasks with proof. workspace 674/0 x3, matrix 16/16, case g 10/10, ui-test 44/44 (VM), visual APPROVED, QA SHIPPABLE.
- Release DMG: icon + styled DMG + bundled signed daemons (docs/proof/DMG.txt). Grain bug: softlight blend turned mid-greys white and washed out the colours; replaced by direct Gaussian noise.
- Remote view + single binary (R-BOOT/PORTFWD/OPEN/SINGLE): workspace 694/0, matrix 16/16 (h test updated: mmuxd is now a link, upgrade replaces mmux), DMG 51 MB with single binaries, VM install ok. Cargo profile dist→ship (host artifacts were landing in target/dist).
