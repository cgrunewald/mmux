# mmux: agent notes

- Build: `cargo build --workspace --all-targets`. Test: `cargo test --workspace` (or `-p <crate> --test <file>`).
- Tests run under `cargo nextest run --workspace` (`.config/nextest.toml`). PR gate (`ci.yml`, 5 min): `--profile gate` = every test but the slow ones; Monitor (`monitor.yml`, after merge + every 6 h): `--profile monitor` = all, no retries. Regenerate the slow list with `scripts/gate-slow-tests.py <junit.xml>` when a new test is slow. Check for flakes the way CI sees them: `cargo nextest run --workspace --retries 0 --test-threads 16` while the machine is busy.
- Tests under load (`crates/mmux-testkit`): wait for a condition with a generous cap (`wait_until*`, `CAP`), never a fixed sleep or a short deadline; time performance budgets with `Stopwatch` (CPU time) or `scaled()` (`MMUX_TEST_TIME_SCALE`, default 1); `warm()` / `link_exec()` helper binaries before timing anything that starts them (macOS scans a new binary on first exec: seconds under load); ports a config names come from `free_port()`; tests driving real external programs go in the `real-programs` nextest group.
- Lint: `cargo clippy --workspace --all-targets -- -D warnings`.
- App: `scripts/build-app.sh` on the host; every GUI/app/ctl/screenshot run goes through `scripts/vm-run.sh '<cmd>'` (macOS VM). Never launch the app on the host.
- Design: `docs/design.html`; logging + `mmux logs`: `docs/logging.md`; lifecycle hooks: `docs/hooks.md`; extension fuzzing + misbehaving-extension suites: `docs/fuzzing.md`; relay + bus: `docs/relay.html`, `docs/relay.md`; herdr compatibility: `docs/herdr.md`, `harness/INVENTORY.md`; phone client (mmux-client, pairing QR, Ghostty recipe): `docs/mobile.md` (`scripts/build-mobile.sh`).
- Harness: relay beads in `harness/` (ids.json, CONTRACTS.md); herdr beads in `harness/herdr/` + `harness/beads/h*.md`.
- Parallel work uses the beads harness: `source harness/env.sh` first; contracts in `harness/CONTRACTS.md`.
- Customizing mmux (skins, hosts, apps, keys/JS, agents): skills in `.claude/skills/` (index: `.claude/skills/README.md`).
