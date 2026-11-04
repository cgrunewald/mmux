# skeleton: one signal from a process on node A to a listener on node B through the relay
Owns: `crates/mmuxd/src/bus.rs`, `crates/mmuxd/src/buscli.rs`, `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/tests/skeleton.rs`, `crates/mmux-relay/tests/common/`
Deps: 01-interfaces

The thinnest real path, every layer present:

`mmux signal demo.ping '{"n":1}' --to beta` (buscli on node alpha, via its `$MMUXD_SOCKET`) → `bus.publish` on alpha's daemon → `bus.outbound` event to the attached relay → `Relay` (router.rs: attach every node in `StaticNodes`, pump events, **allow-all placeholder policy**, `from` overwritten) → `bus.deliver` on beta → `bus.inbound` to a connection that called `bus.listen ["demo.*"]` (`mmux listen demo.*` via buscli).

- bus.rs: thin `publish` (signals only, no durable, no requests yet), `deliver` (listeners only, no sinks yet), `listen`, `relay.attach` (store relay conn + node name, emit to that conn only). Push `bus.outbound`/`bus.inbound` straight to the target `ConnOut` (see how `pane.open` events are emitted; these bypass `host.subscribe`).
- router.rs: `Relay::start` spawns one task per node: wait client, `relay.attach`, read `conn.events()`, on `bus.outbound` call `bus.deliver` on `to`; emit `Routed` on the events channel; re-attach after reconnect.
- tests/common: start N in-process daemons on temp sockets (reuse what `crates/mmuxd/tests/common` does; copy, do not path-include), connect each with `HostConn` + `LocalConnector`, build `StaticNodes`.
- tests/skeleton.rs: two daemons (alpha, beta) + relay; run the real `mmux` binary (`env!("CARGO_BIN_EXE_...")` is not available cross-crate: build/locate `target/debug/mmux` via `escargot`-free approach: `std::process::Command::new(env::var("CARGO")).args(["build","-p","mmux-cli","--bin","mmux"])` once, then exec `target/debug/mmux`) with `MMUXD_SOCKET` set for `signal` on alpha and `listen --once` on beta; assert the listener prints `from":"alpha"` and the data; plus an in-process variant without the binary.

Prove: `cargo test -p mmux-relay --test skeleton` passes 3 times in a row; break the router once (deliver to the wrong node, or skip the `from` overwrite while attaching with a wrong node name) and show the test fails for the right reason.
