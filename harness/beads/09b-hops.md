# hops: carry the hop count through republish so hook/plugin loops die; long requests
Owns: `crates/mmux-proto/src/relay.rs`, `crates/mmuxd/src/bus.rs`, `crates/mmuxd/src/buscli.rs`, `crates/mmuxd/src/hooks.rs`, `crates/mmux-plugin-sdk/`, `sdk/ts/`, `crates/mmuxd/tests/hops.rs`, `crates/mmux-core/src/conn/client.rs`
Deps: 03-bus-daemon, 05-hooks, 07-plugin-bus, 09-router

Found by 09: `bus.publish` resets `hops` to 0, so a hook that answers `a.x` by publishing `a.x` again loops forever across nodes.
- Proto: `BusPublishParams.hops: u8` (serde default 0, old clients fine). The daemon stamps `msg.hops = params.hops` (capped at MAX_HOPS; > MAX_HOPS → InvalidParams).
- Causality: hooks get `MMUX_BUS_HOPS=<msg.hops>`; `mmux signal` reads `MMUX_BUS_HOPS` from env and sends it; plugin SDKs (Rust `Ctx::publish`, TS `publish`) inside a handler pass the incoming message's hops automatically.
- Requests over 30 s: the client call timeout (client.rs / TestClient path used by `mmux signal --wait`) must honour the request's timeout + 5 s instead of a fixed 30 s.
Prove: `cargo test -p mmuxd --test hops`: a real hook on node A that republishes its own topic through a real relay (2 in-process daemons + Relay with allow-all) stops after MAX_HOPS with a `Routed{ok:false}`; env var visible to the hook; a 45 s-timeout request with a handler replying at 35 s succeeds; old-client publish without hops still works. Plus `cargo test -p mmux-plugin-sdk`, `cd sdk/ts && npm test`. Break the hop stamping once and show the loop test fails.
