# streams (B3): duplex byte streams between app instances over the bus, flow-controlled, via the relay splice
Owns: `crates/mmuxd/src/apps/streams.rs`, `crates/mmux-relay/src/streams.rs`, `crates/mmuxd/tests/apps_streams.rs`
Deps: f16-appsock

Contract: CONTRACTS §7.5 (all), §9.3.3.2 (`mmux.stream.**` app-internal); bridge splice code `crates/mmux-relay/src/bridge.rs`, `crates/mmux-core/src/conn/chanstream.rs` (`ChanStream`, `splice`), daemon PORTFWD channels `crates/mmuxd/src/streams.rs`, `rport.rs`.

Goal: `stream.open` / `stream.incoming` for services, spliced by whichever relay routes the pair.
1. Daemon (`apps/streams.rs`): `stream.open{to, name}` → publish request `mmux.stream.open{name, stream id}` to the target role (app-scoped); on accept, the relay asks both daemons for a channel (`relay.stream` = a PORTFWD-style channel on each relay connection) and splices; each daemon bridges its channel to a one-shot unix socket at `path` (`0600`, accept once within 10 s, removed after); `stream.incoming` notification to the target instance (role must list `name` in `streams`, else `NotFound`).
2. Relay (`streams.rs`): `intercept(&inner, &msg)` for `mmux.stream.open` requests: policy check as a normal request, then open channels on both ends and `splice` with the 512 KiB window; close either side → both close; ≤ 64 streams per instance (`Busy`); stream state in the feed.
3. Works through accept-mode hubs (same relay code). v1 streams are single-hub: a cross-fabric (gateway) stream → `NotFound` reason `no_route`; say so in the close reason and in CONTRACTS §16 via a bead note.

Prove: `cargo test -p mmuxd --test apps_streams` (in-process daemons + relay, services via the Rust SDK client): 64 MiB through a stream byte-identical both directions concurrently; a slow reader holds memory ≤ 2 windows (assert the relay's splice counters); EOF from one side closes the other; unlisted name → `NotFound`; another app's role → `app_scope`; 65th stream → `Busy`; the one-shot socket refuses a second connection and disappears after 10 s unused. Break: drop the window (unbounded buffer); the slow-reader memory bound must fail. Restore.

Done: green, clippy clean.
