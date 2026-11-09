# link ws (N1): WebSocket client and server drivers with TLS (ring), pinning, bearer tokens and HTTP CONNECT proxies
Owns: `crates/mmux-link/src/ws.rs`, `crates/mmux-link/src/tls.rs`, `crates/mmux-link/src/proxy.rs`, `crates/mmux-link/src/testproxy.rs`, `crates/mmux-link/tests/ws.rs`
Deps: f01-interfaces

Contract: CONTRACTS §5.1, §5.3 (all); preflight `crates/mmux-link/tests/preflight_ws.rs` shows the tungstenite/tokio-rustls/rcgen calls that work here.

Goal: `WsDriver: LinkDriver` and `WsListener: LinkListener` per §5.3.
1. `tls.rs`: client configs for `Roots::{Native, Pem, PinOnly}` (pin = custom `ServerCertVerifier` checking sha256 of the leaf DER, signatures still verified with the ring provider's algorithms); server config from files or `SelfSigned{dir}` (rcgen, persisted `0600`, SAN = hostname + `localhost` + listen IP); `fingerprint(der) -> "sha256:<hex>"` consistent with `mmux-fleet` §9.1.2.
2. `proxy.rs`: CONNECT with optional Basic auth, `env` resolution (`HTTPS_PROXY`, `https_proxy`, `NO_PROXY` suffix/host/IP rules), 10 s timeout, non-200 → `LinkError::Proxy("<status line>")`.
3. `ws.rs`: dial = TCP (or proxy tunnel) → TLS for `wss` → upgrade with `Authorization: Bearer` when a token is set, `User-Agent`; frames ↔ binary messages; text → close protocol; message > `MAX_LINK_FRAME` → close `too_large`; pings at the ws level disabled (the session does heartbeats); `LinkConn.closed` gets the close reason. Listener: path check (404), ≤ 1024 conns (503 beyond), handshake ≤ 15 s, the bearer token surfaced to the session layer (`hello.token` is authoritative; the header is for proxies/hubs that check it early).
4. `testproxy.rs`: CONNECT proxy for tests with counters (`connects`, `bytes`) and a `deny` switch.

Prove: `cargo test -p mmux-link --test ws`: ws and wss round trips through `LinkConn` (1 B .. 1 MiB frames); pin mismatch → `Tls` error; `PinOnly` with the right pin works without roots; self-signed listener restarts with the same fingerprint; through `testproxy` (counters prove the tunnel was used) with and without Basic auth; proxy denies → `Proxy` error; `NO_PROXY` bypass; 404 on a wrong path; token visible to the listener side, never in `describe` or logs (assert the `tracing` capture contains no token); 1025th connection refused; a text message closes the link. Break: skip the pin comparison in the verifier; the pin-mismatch case must fail. Restore.

Done: green, clippy clean.
