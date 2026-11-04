# mmux: agent notes

- Build: `cargo build --workspace --all-targets`. Test: `cargo test --workspace` (or `-p <crate> --test <file>`).
- Lint: `cargo clippy --workspace --all-targets -- -D warnings`.
- App: `scripts/build-app.sh` on the host; every GUI/app/ctl/screenshot run goes through `scripts/vm-run.sh '<cmd>'` (macOS VM). Never launch the app on the host.
- Design: `docs/design.html`; herdr compatibility: `docs/herdr.html`, `harness/INVENTORY.md`.
- Parallel work uses the beads harness: `source harness/env.sh` first; contracts in `harness/CONTRACTS.md`.
