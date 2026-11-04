# Harness: parallel agent work with beads

Several agent workers build one project at the same time, in one checkout.
Beads (`bd`) holds the work graph: one bead per unit of work, with
dependencies. A bead is ready when every bead it depends on is closed. The
orchestrator (the main agent session) starts one worker per ready bead,
verifies each bead when it closes, commits it, and starts the next wave.

| File | What |
| --- | --- |
| `CONTRACTS.md` | The seams: ownership, conventions, package APIs, shared protocols. Workers read it first. |
| `beads/NN-name.md` | One spec per bead: `Owns:`, `Deps:`, what to build, how to prove it. `_*.md` are templates. |
| `seed` | Creates the beads from `beads/` (safe to run again; new specs are added). Writes `ids.json`. |
| `worker.md` | The prompt each worker gets (`{{BEAD_ID}}`, `{{BEAD_NAME}}` filled in). |
| `status` | Ready, in-progress, and blocked beads. |
| `check-ownership NAME` | Files changed outside the bead's `Owns:` paths. |
| `commit-bead NAME` | Commits only the bead's paths, with its close reason as the message. |
| `env.sh` | What every shell sources first (toolchain paths, no interactive prompts). |

## The loop

1. `harness/status`: list ready beads.
2. Start one worker per ready bead, in parallel, with `worker.md`.
3. When a worker reports: read the close reason, run the bead's proof
   commands yourself, run `harness/check-ownership NAME`, then
   `harness/commit-bead NAME`. Fix seams in `CONTRACTS.md` and tell running
   workers.
4. Repeat until no bead is open.

Rules that keep it reliable:

- Wave 1 is an interface bead: compiling interfaces and stubs for every seam,
  so the compiler holds the contracts, not prose.
- Wave 1 also has a walking skeleton: the thinnest end-to-end path through
  every layer, so integration gaps show up on day one.
- Every spec says how to prove it, including the hard case, and asks the
  worker to break the code once to show a test fails.
- Shared files (`go.mod`, lockfiles, schemas) belong to the orchestrator.
  Resolve dependencies before the wave that needs them.
- Settle open product decisions before wave 1. A decision that changes a
  shared concept later costs a refactor across every bead.
