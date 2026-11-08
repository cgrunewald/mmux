# binary size: the static musl `mmux` (CLI + daemon) is 23.7 MB against the 15 MB budget — find what grew, bring it under budget without losing features; dist scripts honour CARGO_TARGET_DIR
Owns: `scripts/build-linux.sh`, `scripts/dist.sh`, `docs/proof/size.txt`
Deps: f42-real-e2e

Why: f42 measured `scripts/build-linux.sh --profile ship` → 23,713,424 bytes (budget 15 MB; docs/proof/H4.txt recorded 15.56 MB with wasm off before the apps work). scripts/fleet-e2e.sh refuses to run over budget. Also `build-linux.sh` exits 1 after a good build when CARGO_TARGET_DIR != ./target (its size listing looks in ./target), and dist.sh can't stage binaries with a custom target dir.

Goal:
1. Measure: `cargo bloat` (MIT/Apache; install into a temp CARGO_HOME or use an existing binary — never `cargo install` into ~/.cargo) or `cargo llvm-lines` on the ship musl build; per-crate and per-dependency size table before/after in docs/proof/size.txt. Compare against the last commit before the apps branch (git worktree, your own target dir) to show what grew.
2. Fix the causes, smallest-blast-radius first: dependencies pulled into the daemon that only the CLI or app needs (e.g. the Boa JS engine via mmux-herdr — feature-gate per binary role, or split code paths), duplicate dependency versions (`cargo tree -d`), heavy default features (tokio, serde, regex, redb, tungstenite, ring vs others), generic bloat in our crates. No feature removed from the shipped binary without the orchestrator's OK — if the only way under budget drops a capability, stop and report the options with sizes.
3. Fix build-linux.sh / dist.sh to honour CARGO_TARGET_DIR (lines marked `# f56` if shared), exit 0 on success.
Prove: ship musl binary ≤ 15 MB (aarch64 and x86_64 if the script builds both); `scripts/fleet-e2e.sh up && test` passes 9/9 without FLEET_E2E_OVER_BUDGET; `cargo nextest run --workspace` green; build-linux.sh exits 0 with a custom CARGO_TARGET_DIR. Break: re-enable the heaviest removed dependency → the size check fails. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f56.
