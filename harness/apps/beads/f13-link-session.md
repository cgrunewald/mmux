# link session (N1 core): authenticated, resumable byte stream over any frame driver (seq/ack, replay, heartbeat)
Owns: `crates/mmux-link/src/frame.rs`, `crates/mmux-link/src/session.rs`, `crates/mmux-link/src/stream.rs`, `crates/mmux-link/tests/session.rs`
Deps: f01-interfaces

Contract: CONTRACTS §5.1, §5.2 (all), §0 planner 3–4; the design's "WebSocket drops mid-claim" trace.

Goal: `SessionClient` / `SessionServer` / `SessionStream` exactly per §5.2, tested over f01's `MemDriver`.
1. `frame.rs`: `LinkMsg` encode/decode (msgpack named, tag `t`), size checks (`MAX_LINK_FRAME`), unknown `t` → `Protocol` close.
2. Handshake: hello → welcome → proof (dialer) / verify via `Authenticator` (server); 10 s handshake deadline; `data` before `proof` → close `auth`; the server never yields a stream for an unauthenticated session.
3. Data path: writes chunked into `data` frames ≤ 64 KiB; seq/ack per §5.2.2; standalone `ack` every 64 frames or 200 ms idle; replay buffer limits with blocking writers; heartbeat `ping`/`pong` with RTT into `LinkState::Up{rtt_ms}`.
4. Reconnect + resume per §5.2.3–4: dialer redials with backoff (jitter; injectable `SessionOpts{backoff, heartbeat_ms, resume_window_ms}` for tests), server keeps detached sessions `resume_window`, replays `seq > rx` both ways, drops duplicates; resume impossible → old stream errors `resume_lost` and a new stream is yielded; a second dialer resuming a session that is still attached → the old transport is closed (last wins), stream continues.
5. `SessionStream` implements `AsyncRead + AsyncWrite` (`poll_shutdown` sends `close`), so `mmuxd::server::handle_conn` and `mmux_core::conn::Client` run on it unchanged.

Prove: `cargo test -p mmux-link --test session` (MemDriver, test-shrunk timers): 10 MiB echoed byte-identical; `cut()` mid-transfer at 50 random points (fixed seeds) → stream completes byte-identical with no duplicate or missing byte, the reader never sees an error; resume after the server's window → `resume_lost` + new stream; bad proof (wrong key) → no stream, close `auth`; replay buffer full → writer blocks until acks, memory bounded (assert buffered ≤ 8 MiB); two missed heartbeats → `Down` then `Up` after redial; dup frames (driver delivers a frame twice) ignored; **mmux protocol on top**: an in-process `mmuxd` `handle_conn` on the dialer side, a `mmux_core::Client` on the server side, `host.info` works, `cut()` → a call in flight during the cut completes. Break: replay from `rx` instead of `rx + 1`; the byte-identical cut test must fail (duplicate bytes). Restore.

Done: green, clippy clean; close reason gives resume latency observed.
