# bus v2: one relay attachment per fabric, routed emits, signatures in and out, idempotency keys, bus.forward for gateways
Owns: `crates/mmuxd/src/bus.rs`, `crates/mmuxd/src/busqueue.rs`, `crates/mmuxd/src/buskeys.rs`, `crates/mmuxd/tests/bus_v2.rs`
Deps: f01b-daemon-interfaces, f04-signed

Contract: CONTRACTS §6 (all), §14; docs/relay.md §6–§7 (durable delivery, hops: keep every promise there).

Goal: the daemon end of the new bus. Every existing test in `crates/mmuxd/tests/{bus,busqueue,hops,hooks,busplugins,agents_bus}.rs` stays green unchanged.
1. **Attachments**: `relay.attach{fabric}` → `relays[fabric]` (last wins per fabric; `""` = `default`); `relay.detached` only to the replaced conn of the same fabric; `bus.reply`/`bus.ack`/`bus.forward` accepted only from an attached relay conn; redelivery tick per attachment.
2. **Emit**: `BusRouter::next(msg)` picks the fabric (default router = the only/`default` attachment); not attached → durable: queued; else `RelayDown` reason `no_route`. Durable pending messages are re-emitted on **every** attachment whose router choice accepts them; an ack from any relay removes them; receivers dedupe by id.
3. **Sign / verify**: `MsgSigner` signs every outbound message once (before queueing, so redeliveries carry the same sig); `MsgVerifier` checks `bus.deliver`/`bus.forward` from attachments whose fabric is not `relay-mac`/`default` (unsigned/bad → `PermissionDenied` with reason, nothing dispatched); on `default` a present sig must verify.
4. **Keys** (`buskeys.rs`): `KeyCache` per §6.4 (TTL, cap, in-flight wait via a shared future, errors not cached except `PermissionDenied`), keyed `(app, from, key)`; applied in `deliver` before dispatch for requests and signals.
5. **bus.forward{msg, fabric}** (gateway side, §6.6.2): check this node is a gateway for (arrival fabric, `fabric`) via a `GatewayCheck` trait set by `net` (default: refuse), `hops + 1` (> `MAX_HOPS` → drop), `route += node`, own name already in `route` → `loop`; emit on `fabric`'s attachment and await: requests → the far reply; signals → durable: the far ack, plain: delivered; result = `BusDeliverResult`.
6. **Role targets at the target**: a delivered message for `role:<app>/<role>` that this node does not host per its newest placement → `NotFound` reason `stale_placement` (the fence, §6.2.5).

Prove: `cargo test -p mmuxd --test bus_v2` (in-process daemons + in-process relays as in `crates/mmuxd/tests/bus.rs`; signers from f04 with test keys): two attachments `home` + `devboxes`, a router choosing by target → each message leaves on the right one; durable queued while `devboxes` is down is flushed when it attaches, delivered once; same key twice → handler runs once, second gets the stored reply; 8 concurrent requests with one key → handler runs once, all 8 get the reply; key TTL passes (test clock) → runs again; unsigned delivery on `devboxes` → `PermissionDenied` `unsigned`, on `default` → accepted (legacy); tampered sig → `bad_signature`; `bus.forward` from a non-relay conn → `PermissionDenied`; forward loop (route contains self) → dropped `loop`; forward hop limit; stale-placement fence; every pre-existing bus test file green. Break: run the handler before registering the key as in flight; the 8-concurrent case must fail. Restore.

Done: green, clippy clean; close reason lists the pre-existing tests run and their counts.
