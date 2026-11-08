# secret serve (C3 in production): the control node's mmuxd answers mmux.secret.get from the fleet's shared secret store, whether or not the app or CLI is running
Owns: `crates/mmuxd/src/apps/secretserve.rs`, `crates/mmuxd/tests/apps_secretserve.rs`, `crates/mmux-fleet/src/secretfile.rs`
Deps: f26-secrets, f34-ffi-apps, f45-control-sink

Contract: CONTRACTS §9.7 (secrets), §6.7, §13. Design §"Secrets" (values only on the control node; sealed per request; never on disk elsewhere).

Why: f26 built sealing and `authorize`; f28 added `Controller::serve_secret_get`; f38 registered it in the fake fleet's Mac. In production nothing serves `mmux.secret.get`: the app's FFI has no relay hook for requests to the Mac (f34 gap 1), and the headless CLI is not a long-running process. A service calling `secret.get` gets "no handler" in a real fleet.

Goal:
1. Move the pure file store (`FileSecrets`: 0600 JSON in a 0700 dir; refuses group/other-readable files) into `mmux_fleet::secretfile` and re-export it from `mmux_fleetctl` unchanged (one `pub use` line there, `// f46`), so mmuxd can read the same file without depending on the controller crate.
2. `secretserve::serve(d)`: a bus sink for `topics::SECRET_GET`, registered only when this node is the roster's control node (re-check on every docs change; stop serving if the node stops being control). It reads `$XDG_CONFIG_HOME/mmux/fleet/secrets.json` (the CLI's and app's shared path; honour the same override the app uses for tests), runs `mmux_fleet::seal::authorize` against the daemon's verified docs and the app's `[[secrets]]` declarations, seals to the requester's one-time key, and replies. Same outputs and errors as `Controller::serve_secret_get` on identical inputs: delegate, don't reimplement.
3. Never log or return a value unsealed; never cache values in memory beyond one request.
4. One line in `apps/mod.rs` `Apps::bind` (`// f46`).

Prove: `cargo test -p mmuxd --test apps_secretserve` (temp HOME/XDG):
- a control-node daemon with secrets.json and signed docs: a granted role on another node gets the value end to end through the relay (requester opens the seal); the same request against `Controller::serve_secret_get` on identical inputs gives an equivalent reply.
- no grant → `grant_missing`; wrong role → `denied`; another app → denied; a non-roster requester → `denied`.
- a non-control daemon does NOT serve the topic (request → no handler / NotFound); flip the roster so it becomes control → it serves without restart; flip back → stops.
- secrets.json mode 0644 → refused, value never read; missing file → `NotFound`.
- scan every log line (all levels) and every file the daemon wrote: the value never appears.
- `cargo test -p mmux-fakefleet` stays green with the fake fleet's Mac served by this sink instead of its test-only one (switch it with a `// f46` line, or prove both paths).
Break: skip the control-node check; the non-control case must fail. Restore.

Done: green, clippy clean; close reason lists the shared-file lines.
