# skeleton: a two-role app on two in-process daemons + the Mac relay; a worker's request to role:server is answered
Owns: `crates/mmuxd/src/apps/mod.rs`, `crates/mmux-fakefleet/src/lib.rs`, `crates/mmux-fakefleet/src/bin/fake-service.rs`, `crates/mmux-fakefleet/tests/skeleton.rs`, `crates/mmux-fakefleet/tests/fixtures/echo-app/`
Deps: f01b-daemon-interfaces

Contract: §6.1–§6.2, §7.1–§7.2, §9.5, §9.7 (thin), §10.1.

Goal: the thinnest real path through every layer, wired in the real entrypoints (daemon methods, relay
router, app socket), so every later bead plugs into a running path. Layers: manifest (minimal parse
through f01 types, or hand-built `AppManifest`) → bundle (`bundle.put` + `bundle.commit` + `activate`)
→ placement doc (`fleet.push`, unsigned stand-in) → `Apps::reconcile` → supervisor start → app socket
→ `bus.request{to: role:echo/server}` → daemon bus (`app` set) → Mac relay (`resolve_target`) →
target daemon → app sink → service handler → reply back.
1. `apps/mod.rs` glue (real): method routing for the f01 method set to each module; `reconcile()`
   = for each app in the newest placement whose role list contains this node and whose bundle is
   active → `supervisor.ensure(InstanceSpec)` with an app socket bound per instance; instances not
   placed any more → `stop`; an **app bus sink** per instance that receives `serve`/`on` topics only for
   `msg.app == app` and forwards them to the instance's app socket (`bus.request` notification) and
   returns its `bus.respond`.
2. `mmux-fakefleet` thin `FakeFleet::start` (N daemons + Mac relay with `StaticNodes` + `LocalConnector`,
   per-node temp HOME/XDG), `install(dir)` (chunks, commit, activate on placed nodes; placement built
   by hand from `[roles.*].place` = `node:` selectors), `request_as`.
3. `fake-service` bin (uses the f01 SDK `client.rs`): `FAKE_SERVICE=echo` serves `echo.*` returning
   `{node, role, data}`; `worker` mode sends one request to `role:<app>/server` at start and prints the reply.
4. Fixture app `tests/fixtures/echo-app/app.toml`: `[roles.server] place = {count = 1, where =
   ["node:atlas"]}`, `serve = ["echo.*"]`; `[roles.worker] place = {every = true, where = ["node:forge"]}`;
   `[talk] "worker -> server" = ["topic:echo.*"]`.

Prove: `cargo test -p mmux-fakefleet --test skeleton` (≤ 30 s): atlas + forge + Mac relay; install;
both instances `running` within 10 s (`app.status`); the worker instance on forge requests
`role:echo/server` `echo.hi` → reply `{node:"atlas", role:"server"}`; the relay feed shows `Routed`
with `to == "atlas"`; a plain `mmux signal`-style `bus.publish` (no app identity) of `echo.hi` to atlas
is **not** delivered to the app sink (`no handler`); removing atlas from the placement (`fleet.push`
v2) stops the server instance within 5 s and the next request fails `NotFound` reason
`no_instance`. Other beads may replace stubs while you work: wait on conditions, never fixed sleeps.
Break: deliver every message to the app sink regardless of `msg.app`; the "no app identity" assertion
must fail. Restore.

Done: green, clippy clean for the touched crates, close reason lists the exact event order observed.
