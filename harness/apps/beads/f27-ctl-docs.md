# ctl docs (N4 controller): enrollment, signing and pushing roster/policy/placement/network, hub acks, the failover loop
Owns: `crates/mmux-fleetctl/src/docs.rs`, `crates/mmux-fleetctl/src/link.rs`, `crates/mmux-fleetctl/src/keys.rs`, `crates/mmux-fleetctl/tests/docs.rs`
Deps: f04-signed, f05-network, f06-placement, f07-talk, f18-fleetdocs

Contract: CONTRACTS §9.1, §9.2, §9.6, §9.8, §9.9 (`enroll`, `push_docs`, `tick`), §0 planner 7–8.

Goal: the control plane's document side, usable headless (CLI) and from the app (ffi).
1. `keys.rs`: `FileKeyProvider{dir}` (`fleet.key` `0600`, created on first use).
2. `link.rs`: `DirectLink` (map node → `HostConn`; `call` = the typed-unknown method by name; `reachable` = connected nodes) and `BusLink` (requests `mmux.<method>` to a node via the controller's own daemon socket; used for nodes only reachable through a hub); `MultiLink` tries Direct then Bus.
3. `docs.rs`: controller state dir (`docs/` with the latest signed versions + `labels.toml`); `enroll(node)` (§9.2 flow, labels from config passed in), `set_labels`, `set_network(text)` (parse with f05; reject on any `Diag`), `push_docs()` → every reachable node and every hub node (roster `hub`), per-node result (accepted versions / reason); retries unreachable nodes on the next `tick`.
4. `tick(now_ms)`: reachability from `FleetLink::reachable` + hubs' `mmux.net.status`; failover per §9.6 using f06 `failover_due`/`fence`/`commit`: fence v+1 → wait for **every** hub of the fabrics the app's roles use to ack v+1 → v+2 committed; events `CtlEvent::{Fenced, Committed, WaitingForHubs{missing}}`; a hub that never acks → stays fenced, reported (never commits early). Controller restart resumes from its state dir.

Prove: `cargo test -p mmux-fleetctl --test docs` (in-process daemons from mmuxd's test pattern, a `DirectLink` over their sockets, test-shrunk failover_after): enroll 3 nodes → roster v3, each daemon has the docs; push is idempotent; a network.toml with an error is refused and nothing is pushed; server holder unreachable for > failover_after → fence (requests to the role now `placement_frozen` at the hubs) → all hubs ack → commit → new holder `running`, old holder's daemon reconnects and keeps it stopped; one hub unreachable → stays `WaitingForHubs{[hub]}` and never commits; controller restart mid-fence finishes the commit. Break: commit after the first hub ack; the "one hub unreachable" case must fail. Restore.

Done: green, clippy clean.
