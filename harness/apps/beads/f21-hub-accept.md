# hub accept mode (N2): the relay accepting wss links from daemons, roster-authenticated; `mmux hub run` headless on any box
Owns: `crates/mmux-relay/src/accept.rs`, `crates/mmux-relay/tests/accept.rs`, `crates/mmux-cli/src/hub.rs`
Deps: f01b-daemon-interfaces, f04-signed, f13-link-session, f14-link-ws

Contract: CONTRACTS §5.2 (handshake, auth), §5.3, §0 planner 3, §9.8 `[[hub]]`; `crates/mmux-relay/src/nodes.rs` (`Nodes`), `crates/mmuxd/src/quic.rs` (the "serve a transport like a socket" precedent).

Goal: a hub is a `Relay` whose `Nodes` come from accepted link sessions.
1. `AcceptNodes: Nodes` — on each `SessionServer::accept()` (authenticated node): create (or reuse) a `HostConn` for that node whose connector (`AcceptedConnector: mmux_core::connector::Connector`, `remote() = false`, no bootstrap) yields the session stream; a resume-lost new session for the same node replaces the stream (HostConn reconnects onto it); `link_kind(node) = Ws` (or `Driver`); `local()` = the hub box's own daemon (unix socket `LocalConnector`) as node `<hub node name>`.
2. `RosterAuth: Authenticator` — node must be in the roster and a member of the hub's fabric (topology), proof verifies with its key; token fabrics: constant-time compare of sha256(token) with the hashes in `MMUX_HUB_TOKENS_FILE` (one hex per line) — never log tokens.
3. `Hub::start(HubConfig{fabric, listen, tls, local_socket, state_dir}) -> Hub` = `WsListener` + `SessionServer` + `AcceptNodes` + `Relay::start(.., name = hub node)`; fleet docs fetched from the local daemon (`fleet.get` for all kinds) and refreshed on its `fleet.docs` events → `Relay::set_fleet`.
4. `mmux hub run --fabric devboxes --listen wss://0.0.0.0:8443/bus [--tls-cert F --tls-key F | --self-signed DIR] [--json]`: prints the listen URL and the cert fingerprint, then one line per relay event (like `mmux relay run`); SIGTERM → close sessions, exit 0.

Prove: `cargo test -p mmux-relay --test accept`: a hub on `wss://127.0.0.1:0` (self-signed, pinned) + 2 in-process daemons that dial it with `SessionClient` and serve `handle_conn` on the stream (test glue; f22 makes the daemon do it) → both attached as nodes; a signal between them is routed with rules; a daemon not in the roster → refused at proof, never attached; wrong token → refused; cut one daemon's link mid-request → session resumes, the request completes once; hub restart (resume lost) → the daemon redials, the node re-attaches, durable messages flush; 50 dial/cut cycles leave no leaked HostConn/task (count via `Relay::state().nodes` and a task counter). `cargo test -p mmux-cli hub` (arg parsing unit tests). Break: accept a proof signed by any key in the roster (not the claimed node's); the impersonation case (daemon B claims to be A) must fail. Restore.

Done: green, clippy clean.
