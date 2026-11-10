# mmux: agent notes

- Build: `cargo build --workspace --all-targets`. Test: `cargo test --workspace` (or `-p <crate> --test <file>`).
- Lint: `cargo clippy --workspace --all-targets -- -D warnings`.
- App: `scripts/build-app.sh` on the host; every GUI/app/ctl/screenshot run goes through `scripts/vm-run.sh '<cmd>'` (macOS VM). Never launch the app on the host.
- Design: `docs/design.html`; logging + `mmux logs`: `docs/logging.md`; lifecycle hooks: `docs/hooks.md`; extension fuzzing + misbehaving-extension suites: `docs/fuzzing.md`; relay + bus: `docs/relay.html`, `docs/relay.md`; herdr compatibility: `docs/herdr.md`, `harness/INVENTORY.md`; phone client (mmux-client, pairing QR, Ghostty recipe): `docs/mobile.md` (`scripts/build-mobile.sh`).
- Harness: relay beads in `harness/` (ids.json, CONTRACTS.md); herdr beads in `harness/herdr/` + `harness/beads/h*.md`.
- Parallel work uses the beads harness: `source harness/env.sh` first; contracts in `harness/CONTRACTS.md`.
- Customizing mmux (skins, hosts, apps, keys/JS, agents): skills in `.claude/skills/` (index: `.claude/skills/README.md`).
