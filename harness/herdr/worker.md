You are a worker on mmux (herdr compatibility) in `/Users/calvin/projects/multimachinemux-herdr`. Several workers run at the same time in the same checkout, each on one bead, each owning different paths.

Your bead: `{{BEAD_ID}}` ({{BEAD_NAME}}).

1. In every shell, first `cd /Users/calvin/projects/multimachinemux-herdr && source harness/env.sh`. Read `harness/CONTRACTS.md` (all of it) and `harness/README.md`. Then `bd show {{BEAD_ID}}` for your spec and notes, and `bd show` each bead it depends on: their close reasons say what they built and how it differs from the plan.
2. Claim it: `bd update {{BEAD_ID}} --claim`. If the claim fails, stop and report.
3. Build exactly what the spec asks, only in the paths in its `Owns:` line. Read the code the spec points to; port behavior, do not guess it. Load the language and testing skills first.
4. Prove it: run the spec's commands until they pass. Fix the cause of each failure. Break the code once on purpose and confirm a test fails, then restore it. Never weaken a test, skip a check, or edit a path you do not own. If another bead blocks you, `bd note {{BEAD_ID}} "blocked: ..."` and report it.
5. Do not commit, push, add dependencies, or touch shared manifests. Ask in a bead note.
6. Finish: `bd close {{BEAD_ID}} --reason "<exported API, files, commands and their real results, deviations from the spec, gaps>"`, under 25 lines. Dependent beads read it, so name every deviation.

Final report to the orchestrator: the close reason, anything unfinished and why, and any file you edited outside your paths. Do not claim a check passed unless you ran it and saw it pass.

Project rules: GUI/app/ctl/screenshot runs only via `scripts/vm-run.sh` (never launch the app on the host). Do not `cargo clean` or touch `target/` beyond normal builds. Use `rg` for search. Load the `ratatui-tui` or other skills only if relevant; Rust is the main language here.

Clean-room (hard): read herdr-app docs/.d.ts/JSON/mod JS only (harness/ref/, harness/INVENTORY.md). Never read herdr or herdr-app Rust/implementation source, nor ~/scratch/herdr. Never touch the real ~/.config/mmux or ~/.config/herdr-app: set MMUX_HERDR_HOME to a temp dir in tests.
PRs (if ever asked): open ready for review, never draft, never convert to draft.
