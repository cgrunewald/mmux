# GH #10: Mac app roles find node from mise/nvm/fnm (login-shell PATH)
Owns: `crates/mmuxd/src/apps/supervisor.rs`, `crates/mmuxd/src/apps/loginpath.rs`, `crates/mmuxd/src/apps/mod.rs`, `crates/mmuxd/tests/apps_login_path.rs`, `docs/apps.md`
Deps:

GitHub issue #10 (`gh issue view 10 --repo cgrunewald/mmux`). On macOS, start app services (and jobs)
with the user's login-shell PATH, captured once per daemon (e.g. `$SHELL -l -c 'printf %s "$PATH"'` with
a short timeout and a clean env, falling back to the current PATH on failure/timeout; never let a broken
shell rc hang or crash the daemon; strip anything but the PATH line). Merge: login PATH first, then the
daemon's own entries not already present. Only on macOS (Linux keeps today's behavior). When the exec
program isn't found on that PATH, `mmux apps status` shows `exec: <prog> not found on PATH` instead of a
crash loop (find where status text comes from; if that's outside Owns, `bd note` it).
docs/apps.md: say which PATH Mac roles get, and how to override.

Prove: `crates/mmuxd/tests/apps_login_path.rs`: a fake $SHELL script that prints a PATH containing a temp
dir with a fake `node` -> the service starts; a shell that hangs -> falls back within the timeout; a
shell that prints junk/rc noise -> only PATH is used; missing program -> status says not found. Plus
`cargo nextest run -p mmuxd --retries 0`. Break the code once and show a test fails.
