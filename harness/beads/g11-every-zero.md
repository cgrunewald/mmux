# GH #12: an `every` role with no matching machine fails the whole app install
Owns: `crates/mmux-fleet/src/placement.rs`, `crates/mmux-fleet/tests/placement.rs`, `crates/mmux-fleetctl/src/install.rs`, `crates/mmux-fleetctl/src/status.rs`, `crates/mmux-fleetctl/tests/`, `crates/mmux-cli/tests/fleet_recovery.rs`
Deps:

GitHub issue #12 (`gh issue view 12 --repo cgrunewald/mmux`). `mmux apps install` fails with
`invalid: role worker: no_candidate (every: no machine matches where [label:factory-worker])` when a
`place = { every = true, where = [...] }` role matches zero machines. For `every`, zero is a normal state
(an empty worker pool).

Build:
- `placement::solve`: an `every` role with zero matching machines places no instance and is not an error. The
  app's other roles install normally. `count = N` keeps `no_candidate` / `count_unmet` exactly as today.
  Mind `!role:` / `role:` affinity between roles: a role whose `where` needs an `every` role that has zero holders
  must behave sensibly (decide, document in the doc comment, test it).
- The existing test `every_with_zero_matches_is_no_candidate_and_app_not_half_placed`
  (`crates/mmux-fleet/tests/placement.rs:252`) asserts the old behavior on purpose: rewrite it to the new rule
  (the issue changes that rule); keep the "never half-install" guarantee for `count` roles tested.
- `mmux apps status` (fleetctl `status.rs`) shows a zero-instance every role, e.g.
  `worker: 0 machines match label:factory-worker`, instead of omitting it. Read how status renders roles today.
- Install's own report (`install.rs`) must not treat zero instances as failure or wait for them.
- A machine that later gains the label: check what the controller already does when the roster or labels change
  (`crates/mmux-fleetctl/src/docs.rs` re-solve near :720). If an every role is only placed at install, note that
  in your close reason: GH #13 (bead g12, after you) owns making placement follow label changes; do not edit docs.rs.

Prove: placement unit tests (zero-match every + a count role installs; count still errors), and an end-to-end test
on the fake fleet (`crates/mmux-fleetctl/tests/` or `crates/mmux-cli/tests/fleet_recovery.rs`): install an app with an
every role on a label nobody has → install ok, status shows the 0-machines line. Break it once on purpose.
`cargo +1.95.0 nextest run -p mmux-fleet -p mmux-fleetctl -p mmux-cli --retries 0` and clippy with
`cargo +1.95.0 clippy --workspace --all-targets -- -D warnings`. Use toolchain 1.95.0 (CI's).
