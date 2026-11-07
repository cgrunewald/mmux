# control sink (E1 over the bus): serve app.status/logs/restart/start/stop, net.status/path and fleet.identity as mmux.* bus requests so hub-only machines can be managed
Owns: `crates/mmuxd/src/apps/controlsink.rs`, `crates/mmuxd/tests/apps_controlsink.rs`, `crates/mmux-fakefleet/tests/busonly.rs`
Deps: f38-fakefleet, f44-local-policy, f22-net-daemon

Contract: CONTRACTS §7.2 (topics::APP_STATUS, APP_LOGS, APP_RESTART, APP_START, APP_STOP, NET_STATUS, NET_PATH, FLEET_IDENTITY), §6.7, §13.

Why: the controller's `BusLink` maps each daemon method to `mmux.<method>` (`topics::for_method`). Bundles (f10), fleet push/docs/get (f18), facts (f08), KV/queue (f19) have bus sinks; the topics above have none. A machine reachable only through a hub (the WebSocket-devbox case, `FakeFleet::via_bus`) can receive a bundle but `apply` fails at its wait-for-running step, and status, logs and restart don't work. f38 found it.

Goal:
1. `controlsink::serve(d)`: one `BusSink` (own source name) serving exactly the 8 topics above, each delegating to the SAME handler the local method uses (`Apps::call` / the net and identity handlers): no second implementation, identical results and errors.
2. Caller check, same as `BundleSink`: only the roster's control node (`bundles::is_control`), and never an app message (`msg.app` non-empty) → `PermissionDenied` reason `denied` naming the topic and caller. `FLEET_IDENTITY` may be answered to any roster node (it carries only public keys and the node name), never to an app message.
3. Not served over the bus, by design: `fleet.enroll` (pinning a fleet key over the bus would be trust-on-first-use; enrollment stays local or on a direct link). Requests to it keep failing closed; a test proves it.
4. One line in `apps/mod.rs` `Apps::bind` (`// f45`).

Prove:
- `cargo test -p mmuxd --test apps_controlsink`: in-process daemon with a roster; from the control node each of the 8 topics answers the same JSON as the local method (compare on identical state); from a non-control roster node → `PermissionDenied denied` (except identity); from an app message → `PermissionDenied`; `mmux.fleet.enroll` over the bus → refused and the pinned key unchanged.
- `cargo test -p mmux-fakefleet --test busonly`: design topology, `via_bus("devbox-7")`; install the jobs fixture with devbox-7 hosting the worker → `apply` completes (wait-for-running succeeds over the bus); `ctl.status()` shows devbox-7's instance `running`; `logs` returns its lines; `app.restart` restarts it (restart count +1); `net.status` for devbox-7 answers via the bus.
- Break: drop the control-node check; the non-control case must fail. Restore.
Also re-run: `cargo test -p mmux-fakefleet`, `cargo test -p mmux-fleetctl`, `cargo test -p mmuxd --test apps_bundles --test apps_fleetdocs`.

Done: green, clippy clean; close reason lists each topic and the handler it delegates to.
