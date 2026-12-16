# GH #5 + #6: fleet label on unenrolled host fails clearly; recover from fleet_mismatch
Owns: `crates/mmux-cli/src/fleet.rs`, `crates/mmux-cli/tests/fleet_recovery.rs`, `crates/mmux-fleet/`, `crates/mmux-fleetctl/src/docs.rs`, `crates/mmux-fleetctl/src/keys.rs`, `crates/mmux-fleetctl/src/api.rs`, `crates/mmuxd/src/apps/fleetdocs.rs`, `crates/mmuxd/tests/apps_fleetdocs.rs`, `crates/mmux-proto/src/fleet.rs`
Deps:

GitHub issues #5 and #6 (`gh issue view 5 --repo cgrunewald/mmux`, `gh issue view 6 ...`). Read both in full.

#5: `mmux fleet label <host> <label>` on a host not in the roster must exit 1 with
`<host> is not enrolled: run mmux fleet enroll <host>`. `no_candidate` from `apps install` adds
`(no machine in the roster has that label; enrolled: <list>)` when that is the reason.

#6: add `mmux fleet enroll <host> --replace-key`: asks for confirmation on a tty (requires `--yes`
without a tty), and makes the machine drop its old fleet pin, the old signed docs and the app
instances they placed, then enrolls it under the current key, without needing a daemon restart (the
daemon must not keep the old pin in memory). The `fleet_mismatch` error message must say how to
recover (name the flag). Keep it safe: the replace is only ever sent by the controller holding the
current key, and is authenticated the same way enrollment is; say in your close reason exactly what
trust boundary it relies on. If a part of this needs a file outside Owns, note it with `bd note`.

Docs: write the text for the uninstall note (`~/.local/state/mmux` holds fleet pins + app state) and
the `--replace-key` docs into your close reason; the orchestrator places them in files you don't own.

Prove: new tests in `crates/mmux-cli/tests/fleet_recovery.rs` (use mmux-fakefleet like apps_cli.rs):
label on unenrolled host exits 1 with the message; no_candidate message lists enrolled machines;
lose the controller key -> fleet_mismatch with recovery hint -> `--replace-key --yes` recovers, old
placements are gone, a fresh `apps install` works. Plus `cargo nextest run -p mmux-fleet -p mmux-fleetctl -p mmuxd --retries 0`.
Break the code once and show a test fails.
