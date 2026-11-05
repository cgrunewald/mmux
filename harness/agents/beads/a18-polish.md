# polish: no empty app names in pane chips; re-approve the 4 stale goldens after looking
Owns: `crates/mmux-ffi/src/herdr.rs`, `crates/mmux-ffi/tests/herdr_agents.rs`, `app/Tests/approved/prefix.png`, `app/Tests/approved/whichkey.png`, `app/Tests/approved/paper-whichkey.png`, `app/Tests/approved/nightfall-whichkey.png`
Deps: a17-integration

Contract: a16's and a17's close reasons (`bd show mr-9s3 mr-5xs`).

1. In the three-hosts fixture, pane chips read ` · needs you · 2s` with an empty app name. The cause is the rows a16 synthesizes for fixtures without an `agents` list. Give every row an app: the matched program key, else the pane's program name, else "agent". Add a test proving no row has an empty app and the chip text never starts with " · ".
2. The full VM suite is 75/79: `prefix`, `whichkey`, `paper-whichkey` and `nightfall-whichkey` differ from their approved images. Rebuild the app, re-run them, and look at each new shot next to the approved one. Approve them only if the differences are the intended agent chips and session naming (and the fixed app name). Otherwise fix the cause.
Proof: `cargo test -p mmux-ffi`, clippy -D warnings; `scripts/vm-run.sh 'scripts/ui-test.sh'` must pass every state (79/79 or more).
Break: put back the empty app. The new test must fail.
