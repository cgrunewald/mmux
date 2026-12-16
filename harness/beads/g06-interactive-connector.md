# GH #4: report connector steps with interactive = true at config load and in mmux hosts
Owns: `crates/mmux-model/src/config.rs`, `crates/mmux-model/tests/config_interactive.rs`, `crates/mmux-ffi/src/hosts.rs`, `crates/mmux-ffi/tests/hosts_interactive.rs`, `docs/hooks.md`
Deps:

GitHub issue #4 (`gh issue view 4 --repo cgrunewald/mmux`). A connector `before` step with
`interactive = true` loads silently, then every host fails at connect with `INTERACTIVE_ERROR`
(crates/mmux-ffi/src/hosts.rs ~267). Report it when the config loads, as a config diagnostic with
file:line:col like other config errors (find how other config errors carry spans in config.rs), and in
`mmux hosts` output (find where it renders; if outside Owns, `bd note` the exact change). The message
says what to write instead: a `[[hook]] on = "host-connect"` with `blocks = "connect"` and the same
`run`, with a `when` matching that connector's hosts — show a concrete snippet built from the user's
actual connector name and command. Decide whether it is an error or a warning by matching how other
"loads but can't work" config problems are reported; don't make an otherwise-valid config fail to load
if warnings exist for that. docs/hooks.md: a short migration note.

Prove: `crates/mmux-model/tests/config_interactive.rs` (diagnostic, span, suggested snippet) and
`crates/mmux-ffi/tests/hosts_interactive.rs` (hosts listing shows it), plus
`cargo nextest run -p mmux-model -p mmux-ffi --retries 0`. Break the code once and show a test fails.
