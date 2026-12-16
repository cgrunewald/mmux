# Contracts: mmux fleet apps (app.toml roles, supervisor, network layer, app state, client UI)

Read all of this before you start a bead. It defines the seams between beads. A seam that is
wrong: `bd note <id> "..."` and say so in your report; do not work around it. Product spec:
`harness/apps/design.html` (worked-example traces: its `EX` array; tasks: `T`; decisions: `D`).
This file wins on conflicts with the design. Code written by `f01*` beads wins on conflicts with
this file's type sketches (the compiler holds the contract); §16 records every such change.

## 0. Decisions

### Settled with the owner (do not re-ask)

1. Network logic lives in mmuxd's link layer plus a fleet-owned `network.toml`. `app.toml` only says
   `[network] needs = [...]`. Apps that need special networking ship a **link driver** (stdio
   framing, §5.4) registered at the link layer, installed with consent.
2. Hubs run anywhere: the Mac (today's relay dialing out over ssh/QUIC), a reachable box (relay in
   **accept mode**, wss listener), or hosted. The Mac can join other fabrics as a gateway/client.
3. Shared app state lives on the role's machine (queue/KV on the hosting role), never on the Mac.
4. Rules, machine roster and placement are **signed** (fleet key; machine keys at enrollment) and
   enforced by daemons and hubs without the Mac. Messages over non-Mac links are signed by the sender.
5. Placement freezes while the control plane is unreachable; `failover = "app"` is opt-in.
6. UI: declared views (exist) + sandboxed web panels (WKWebView, no network, bridge limited to its own
   app) + contributions (status item, palette, badges, notifications) + an Apps view.
7. Services: any process by default (permissions enforced at the host API = the app socket, §7);
   WASM for third-party (existing runtime, `runtime = "wasm"`).
8. Install sources: local folders and sha-pinned git URLs, consent sheet; no marketplace.
9. `plugin.toml` keeps working: it loads as a one-role app (`place = {every = true}`).

### Decided by the planner (the design left them open; owner may overturn before wave 2)

1. **CLI noun is `mmux apps …`** (plural). `mmux app <words>` already drives the Mac app over ctl
   (`crates/mmux-cli/src/app.rs`); reusing it would shadow ctl commands. Also `mmux net …`,
   `mmux fleet …`, `mmux hub run`.
2. **Services talk to mmuxd over a per-instance app socket** (`$MMUX_APP_SOCKET`, JSON-RPC 2.0 with
   Content-Length framing = the plugin framing in `crates/mmux-plugin-sdk/src/framing.rs`). The socket
   *is* the identity (app, role) and the grant boundary. stdout/stderr are logs. No token.
3. **Links carry the existing mmux framed protocol.** A link session (§5) is a resumable byte pipe; the
   dialing daemon serves `server::handle_conn` on it and the hub drives it with a `mmux_core` `Client`
   / `HostConn`. The relay router is reused unchanged as the hub; accept mode is a new `Nodes` impl.
4. **Resume is the session layer's** (seq/ack per frame, replay on reconnect, §5.2), below the bus.
   The design's envelope `seq` is the link frame seq, not a `BusMsg` field. Drivers never see resume.
5. **ring for all crypto** (already in the tree via quinn): Ed25519 signatures; sealed secrets use
   **ephemeral X25519 on both sides** (ring cannot import a static X25519 key; preflight proves the
   flow) + HKDF-SHA256 + ChaCha20-Poly1305.
6. **redb** for queue/KV (pure Rust, fsync at commit, one owner per file). The durable bus queue keeps
   its jsonl log.
7. **Fleet key**: one Ed25519 key on the control node (the Mac app: Keychain via a Swift callback;
   headless/tests: file `0600`). Daemons pin the fleet public key at enrollment (trust on first
   enroll); key rotation is out of scope (re-enroll).
8. **Failover**: per role `failover = "control" | "app" | "none"`; default `"control"` for stateless
   roles, `"none"` for roles that host a `queue` or `kv` (state does not migrate). Control failover
   commits a new placement only after **every hub of every fabric the role's peers use acked it**
   (§9.6), so a partitioned old holder is never routed to by an up-to-date hub.
9. **Reference apps**: `beads-fleet`'s server role is our own TS service whose bead store is the
   app queue (`bd` is optional: `import` from `bd list --json` when on PATH). Tests never need `bd`.
10. **Reserved topic namespace `mmux.*`** for built-in fleet services (bundles, docs, status, KV,
   queue, secrets, streams). App manifests may not declare `mmux.*` topics.

## 1. What we build

Small apps that run across machines: one bundle (`app.toml`) says which role runs where; each
daemon's supervisor keeps its role's service running; services address **roles**, never hosts; a
network layer below (links, hubs, fabrics, gateways) carries messages; state lives on the role's
machine; the Mac shows UI and is the control plane but not a required hop.

```text
 app code ── SDK ── app socket ── mmuxd bus ── link session ══ hub (relay) ══ link ── mmuxd ── service
 (roles)    (keys,   (identity,    (envelope,   (ws / relay-mac / stdio       (roles, signed policy,
            retries)  grants)       sig, keys,    driver; seq/ack/resume)      sig verify, gateways)
                                    routing)
```

| Production | Local stand-in for tests |
| --- | --- |
| mmuxd on each machine | in-process `Daemon` per node on a temp socket (`crates/mmux-fakefleet`), own temp `HOME`/`XDG_*` |
| the Mac relay (app) | `mmux_relay::Relay` + `StaticNodes` over `LocalConnector` (as `crates/mmux-relay/tests/common`) |
| a wss hub on a box (`mmux hub run`) | `mmux_relay` accept mode on `127.0.0.1:0`, rcgen self-signed cert, pinned by fingerprint |
| devbox egress / HTTP CONNECT proxy | `mmux_link::testproxy` (tiny CONNECT proxy on loopback, test-only module) |
| custom link driver | `plugins/examples/link-tcp/` (node, `net` only) and the Rust test driver bin `mmux-link-pipe` |
| Mac Keychain (fleet key, secrets) | `FileKeyProvider` / `FileSecrets` under a temp dir (`0600`) |
| real machines over ssh | Docker: `e2e/fleet/compose.yaml` (project `mmux-fleet-e2e`, image `mmux-e2e-machine`) |
| app UI | fixture `crates/mmux-ffi/fixtures/apps.json` + `scripts/vm-run.sh 'ONLY="apps-…" scripts/ui-test.sh'` |
| wall clock | queue/KV/placement/failover take `now_ms` args; daemons use `mmuxd::now_ms()` |

## 2. Local machine rules (hard, every worker)

1. `cd /Users/me/src/mmux-apps && source harness/env.sh` first in every shell.
2. **No GUI on the host.** App/ctl/screenshot runs only via `scripts/vm-run.sh '<cmd>'`. Never launch
   the mmux app on the host. Build with `scripts/build-app.sh` on the host first.
3. **Never touch the real home.** Tests never read or write `~/.config/mmux`, `~/.ssh`, `~/.claude`,
   `~/.codex`, `~/Library/Caches/mmux`, `~/Library/Application Support/mmux`: set `HOME`,
   `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`,
   `CLAUDE_CONFIG_DIR`, `CODEX_HOME` to temp dirs. **Never write anything under the real home
   directory.** A worker once clobbered `~/.ssh/config` with a mis-nested heredoc: create and edit
   files with the Write/Edit tools, not shell heredocs or `cat >`.
4. No copyleft code or deps (deny.toml, THIRD_PARTY.md). No new dependencies: ask in a bead note;
   §11 lists what is already resolved.
5. Never log bus `data`, pane output, secret values, tokens, keys or file contents above `trace`.
6. Do not `cargo clean`; do not delete or touch `target/` beyond normal builds (the disk was 100%
   full). Never touch other worktrees (`~/projects/mmux*` other than this one). Use `rg`.
7. Don't run `bd` commands that create or change beads other than your own claim/note/close.
8. Docker: only the `mmux-fleet-e2e` compose project. Never stop, remove or modify other containers
   (`mmux-e2e-*` belong to the existing e2e suite; other projects' containers aren't ours).
9. Unix socket paths ≤ ~100 bytes on macOS: temp dirs under `/tmp` with a short prefix
   (`tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp")`).
10. Commits only by the orchestrator (`harness/apps/commit-bead <name>`); no push. PRs (if ever):
   ready for review, never draft, never converted to draft. Trailer:
   `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
11. Times in reports: MST (UTC-7).

## 3. Layout and ownership

Each bead owns the paths in its `Owns:` line. Edit only those. Read anything.

```text
Cargo.toml, */Cargo.toml, Cargo.lock, deny.toml, THIRD_PARTY.md, harness/     orchestrator only
crates/*/tests/preflight_*.rs                                                 orchestrator (§11)
crates/mmux-proto/src/fleet.rs (+ relay.rs BusMsg fields, lib.rs, handshake.rs caps)   f01 (frozen after)
crates/mmux-fleet/src/lib.rs, error.rs, types.rs                              f01 (frozen after)
crates/mmux-fleet/src/manifest.rs                                             f03
crates/mmux-fleet/src/{keys,signed,roster,msgsig}.rs                          f04
crates/mmux-fleet/src/{network,route}.rs                                      f05
crates/mmux-fleet/src/{placement,selector}.rs                                 f06
crates/mmux-fleet/src/{talk,consent}.rs                                       f07
crates/mmux-fleet/src/seal.rs                                                 f26
crates/mmux-link/src/lib.rs, driver.rs                                        f01 (frozen after)
crates/mmux-link/src/{frame,session,stream}.rs                                f13
crates/mmux-link/src/{ws,tls,proxy,testproxy}.rs                              f14
crates/mmux-link/src/stdio.rs, src/bin/mmux-link-pipe.rs, plugins/examples/link-tcp/   f15
crates/mmux-appstate/src/lib.rs                                               f01
crates/mmux-appstate/src/kv.rs | queue.rs                                     f11 | f12
crates/mmux-app-sdk/                                                          f01 stub → f31
crates/mmux-fleetctl/src/lib.rs, api.rs                                       f01 (frozen after)
crates/mmux-fleetctl/src/{docs,link,keys}.rs                                  f27
crates/mmux-fleetctl/src/{stage,install,push}.rs                              f28
crates/mmux-fleetctl/src/status.rs                                            f29
crates/mmux-fleetctl/src/secrets.rs                                           f26
crates/mmuxd/src/{daemon,lib,config,paths}.rs, apps/*.rs + net/*.rs stubs     f01b (then orchestrator)
crates/mmuxd/src/apps/mod.rs                                                  f02 (glue)
crates/mmuxd/src/apps/facts.rs                                                f08
crates/mmuxd/src/apps/supervisor.rs                                           f09
crates/mmuxd/src/apps/bundles.rs                                              f10
crates/mmuxd/src/apps/appsock.rs                                              f16
crates/mmuxd/src/{bus,busqueue,buskeys}.rs                                    f01b stubs → f17
crates/mmuxd/src/apps/fleetdocs.rs                                            f18
crates/mmuxd/src/apps/state.rs                                                f19
crates/mmuxd/src/net/{mod,dial}.rs                                            f22
crates/mmuxd/src/apps/streams.rs + crates/mmux-relay/src/streams.rs           f24
crates/mmuxd/src/apps/secrets.rs                                              f26
crates/mmux-relay/src/{router,fleet}.rs                                       f01b stubs → f20 → f23
crates/mmux-relay/src/accept.rs, crates/mmux-cli/src/hub.rs                   f21
crates/mmux-relay/src/gateway.rs                                              f23
crates/mmux-relay/src/exposes.rs                                              f25
crates/mmux-cli/src/{apps/,net.rs,fleet.rs} (+ main.rs arms by f01b)          f30
crates/mmux-fakefleet/ (src, fixtures, tests/{skeleton,fakefleet}.rs)          f01b stub → f02 → f38
crates/mmux-fakefleet/tests/traces.rs, scripts/fleet-demo.sh, docs/apps.md, harness/apps/check   f41
  (+ the MMUX_FLEET_NEGATIVE one-line exceptions in router.rs / bus.rs / relay fleet.rs, §10.3)
crates/mmux-model/src/apps.rs (+ store/view/element/command lines by f01c)    f33
crates/mmux-ffi/src/{apps,webpanel}.rs, fixtures/apps.json, fixtures/apps/    f34
app/Sources/MmuxUI/AppsView.swift                                             f35
app/Sources/MmuxUI/WebPanel.swift, app/Resources/mmux-app-bridge.js           f36
app/Sources/MmuxUI/{ConsentSheet,AppContrib}.swift                            f37
app/Tests/approved/{apps-*,paper-apps-view,dracula-apps-panel}.png            f35/f36/f37 (per state)
scripts/webpanel-sandbox-test.sh                                              f36
all apps Swift + bridge JS + apps PNGs + apps/*/web/ + docs/img/apps/         f43 (after f35–f37, f41)
sdk/app-ts/, sdk/link-ts/                                                     f01c stub → f32
apps/fleet-health/ | apps/beads-fleet/                                        f39 | f40
e2e/fleet/, scripts/fleet-e2e.sh                                             f42
crates/mmux-cli/src/hub.rs                                                    f21 (see accept.rs row)
```

Shared files (`daemon.rs`, `lib.rs`s, `config.rs`, `router.rs` hook lines, mmux-cli `main.rs`,
`store.rs`, `view.rs`, `element.rs`, `command.rs`, `core.rs`, `capi.rs`, `ctl.rs`, `fixture.rs`,
`Model.swift`, `CoreBridge.swift`, `CoreAdapter.swift`, `InspectorBodies.swift`, `RootView.swift`,
`scripts/ui-test.sh`): **f01b / f01c add mod lines, enum variants, dispatch arms, struct fields and
stub calls only**; afterwards orchestrator. A later bead needing one more line: bead note + name it in
the report (one-line exceptions allowed, each reported).

## 4. Conventions

- Skills: Rust beads load the Rust/testing skills you have; Swift beads load `diptych-design`
  (+ `diptych-review` for f43); TS beads none extra.
- Test: `cargo test -p <crate> --test <file>`; lint: `cargo clippy -p <crate> --all-targets -- -D warnings`.
  Workspace gate: `cargo build --workspace --all-targets`. Gate script (f41): `harness/apps/check`.
- TS: `cd sdk/app-ts && npm test` (node ≥ 22, `node --test`); no runtime npm deps in SDKs or apps.
- Swift: `scripts/build-app.sh` on the host; `scripts/vm-run.sh 'ONLY="<states>" scripts/ui-test.sh'`;
  look at every new PNG before `APPROVE=1`.
- Tests prove behavior (denial, dedupe, resume, version skew, limits, concurrency), not getters.
  Hand-written fakes; no mocking libraries. Wait on conditions (≤ 15 s), never fixed sleeps.
- Every bead breaks its code once (the spec names how) and shows the named test fails, then restores.
- Stubs left for later beads: `// stub: fNN` naming the bead that fills it.
- Errors: wire errors are `RpcError{code, message, data}`; fleet failures put
  `data = {"reason": "<reason>"}` with a reason from §13. Old peers ignore `data`.
- Version skew: every new wire field is `#[serde(default)]` + `skip_serializing_if` empty, every new
  method/topic decodes as `Call::Unknown` / `EventData::Unknown` (pattern: `crates/mmux-proto/src/agents.rs`).

## 5. Link layer (`crates/mmux-link`)

### 5.1 Drivers (f01 `driver.rs`, frozen)

```rust
pub struct LinkConn {                       // one open link, frames are opaque bytes
    pub tx: mpsc::Sender<Bytes>,            // cap 64; send = queue a frame
    pub rx: mpsc::Receiver<Bytes>,          // None = closed
    pub closed: watch::Receiver<Option<String>>, // Some(reason) once closed
    pub describe: String,                   // "ws wss://hub:8443/bus via proxy:3128"
}
pub struct DialTarget { pub url: String, pub peer: String, pub token: Option<String>,
    pub proxy: Option<String> /* "env" = $HTTPS_PROXY */, pub pin: Option<String> /* "sha256:<hex>" */,
    pub connect_timeout_ms: u64 /* default 10_000 */ }
#[async_trait] pub trait LinkDriver: Send + Sync + 'static {
    fn name(&self) -> &str;                 // "ws", "corp-proxy"
    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError>;
}
#[async_trait] pub trait LinkListener: Send + Sync + 'static {
    async fn accept(&self) -> Result<(LinkConn, String /* remote */), LinkError>;
    fn local_url(&self) -> String;          // "wss://127.0.0.1:54321/bus"
    fn fingerprint(&self) -> Option<String>;// hub cert pin "sha256:<hex>"
}
pub enum LinkError { Dial(String), Tls(String), Proxy(String), Auth(String), Closed(String), Protocol(String), TooLarge(usize) }
pub const MAX_LINK_FRAME: usize = 1 << 20;  // per frame, after session encoding
```

### 5.2 Session (f13): frames, seq/ack, resume

Every link frame is msgpack (named) `LinkMsg`, tag field `t`:

| `t` | fields | direction |
| --- | --- | --- |
| `hello` | `proto: 1, node, fabric, session: Option<String>, rx: u64, nonce: [u8;32] (bytes), token: Option<String>` | dialer → hub, first frame |
| `welcome` | `session, resumed: bool, rx: u64, hub: String, nonce: [u8;32]` | hub → dialer |
| `proof` | `sig: "ed25519:<b64>"` over `transcript()` | dialer → hub, before any `data` |
| `data` | `seq: u64, ack: u64, b: bytes (≤ 64 KiB)` | both |
| `ack` | `ack: u64` | both (every 64 frames or 200 ms of no outgoing data) |
| `ping` / `pong` | `t: u64` (sender ms) | both, every `heartbeat` (default 15 s) |
| `close` | `code: String, reason: String` | both |

1. `transcript() = "mmux-link-v1\0" + hub.nonce + dialer.nonce + node + "\0" + fabric + "\0" + session`.
   The hub verifies `proof` with the dialer's machine key from the signed roster
   (`Authenticator` trait) and, when the fabric has `auth.kind = "token"`, the bearer token
   (constant-time compare against sha256 hashes). Failure → `close{code:"auth"}`; nothing is buffered.
2. `seq` starts at 1 per direction per session. `ack` = highest contiguous `seq` received. Unacked
   frames stay in the sender's replay buffer: ≤ `MAX_UNACKED_BYTES = 8 MiB` and
   `MAX_UNACKED_FRAMES = 8192`; when full, writers **block** (back-pressure), nothing is dropped.
3. Link down (driver closed, 2 missed heartbeats + 5 s): the dialer redials with backoff
   250 ms → 30 s (×2, ±20 % jitter, reset after 60 s up) and sends `hello{session, rx}`. The hub
   keeps a detached session `RESUME_WINDOW = 120 s`. If it has it: `welcome{resumed:true, rx}` and
   both sides replay every buffered frame with `seq > peer.rx`, then continue. Duplicates
   (`seq ≤ rx`) are dropped silently. The byte stream above never sees the outage.
4. Resume impossible (hub restarted, window passed, session unknown): `welcome{resumed:false}` with a
   new session; the old stream ends with error `resume_lost`, and a **new** stream is yielded
   (`SessionClient::streams()`). Upper layers recover with durable messages + idempotency keys (§6).
5. API (f13): `SessionClient::start(driver, target, hello: HelloSpec, signer: Arc<dyn Signer>) ->
   (mpsc::Receiver<SessionStream>, SessionHandle)`; `SessionServer::new(listener, auth: Arc<dyn
   Authenticator>, resume_window)` with `accept() -> (Accepted{node, fabric, session, remote},
   SessionStream)` (new sessions only; resumes re-bind inside). `SessionStream: AsyncRead +
   AsyncWrite + Unpin + Send`. `SessionHandle::state() -> watch::Receiver<LinkState>`,
   `LinkState = Connecting | Up{since_ms, rtt_ms} | Down{reason, retry_in_ms} | Closed`.
   `trait Signer { fn node(&self) -> String; fn sign(&self, transcript: &[u8]) -> String; }`
   `trait Authenticator { fn verify(&self, a: &AuthAttempt) -> Result<(), String>; }`
   `AuthAttempt { node, fabric, token: Option<String>, transcript: Vec<u8>, sig: String, remote }`.

### 5.3 WebSocket driver (f14)

1. `WsDriver::new(WsClientConfig{ roots: Roots, user_agent })` dials `ws://` / `wss://`. `Roots =
   Native | Pem(PathBuf) | PinOnly` (pin = sha256 of the hub's leaf cert DER; with a pin, the pin is
   checked and chain validation skipped). rustls with the **explicit ring provider**
   (`builder_with_provider(ring::default_provider())`), never the process default.
2. HTTP CONNECT proxy: `proxy = "http://host:port"` or `"env"` (`HTTPS_PROXY`/`https_proxy`, honours
   `NO_PROXY`), CONNECT then TLS then the ws upgrade. Proxy auth `user:pass@` → Basic.
3. Token → `Authorization: Bearer <token>` on the upgrade (and in `hello.token`). Never logged.
4. `WsListener::bind(listen: &str, tls: ServerTls) -> WsListener`; `ServerTls = Files{cert, key} |
   SelfSigned{dir}` (rcgen, persisted `hub.crt`/`hub.key` `0600`, stable fingerprint) `| Plain`
   (`ws://`, loopback tests only). Path must match the listen URL path (`/bus`), else HTTP 404.
5. Binary messages only (a text message → `close{code:"protocol"}`); max message `MAX_LINK_FRAME`.
   ≤ 1024 concurrent connections per listener; handshake ≤ 15 s.
6. `testproxy::CONNECTProxy::start() -> (addr, counters)` for tests (test-support module, `#[doc(hidden)]`).

### 5.4 Custom drivers over stdio (f15)

A driver is a program from an app bundle or `network.toml [[driver]]`, sha256-pinned, started by
mmuxd with consent. Newline-delimited JSON on its stdin/stdout; stderr → the daemon log at `debug`
(never frames). Ops:

| op | fields | from |
| --- | --- | --- |
| `hello` | `proto: 1` | bus |
| `ready` | `name, caps: ["dial"] (+ "listen")` | driver (≤ 5 s after hello) |
| `dial` | `conn: u64, url, peer, token?, proxy?` | bus |
| `listen` | `url` | bus (only with cap `listen`) |
| `open` | `conn` | driver: dial succeeded |
| `accept` | `conn, remote` | driver: inbound (listen mode) |
| `frame` | `conn, b64` | both |
| `close` | `conn` | bus |
| `closed` | `conn, reason` | driver |
| `log` | `level, msg` | driver |

1. Limits: line ≤ 2 MiB, decoded frame ≤ `MAX_LINK_FRAME`, ≤ 64 conns per driver, `dial` → `open` or
   `closed` within `connect_timeout_ms`. Violations: the conn (or driver, for bad JSON) is closed.
2. Driver exit: every conn `closed{reason:"driver exited"}`; restart with backoff (1 s → 60 s), the
   session layer resumes on top. Resume, signatures, rules and dedupe never reach the driver: a
   buggy driver can drop or garble frames (session detects: bad msgpack → close) but cannot forge.
3. `StdioDriver::spawn(DriverSpec{name, exec, dir, env, sha256}) -> Result<StdioDriver>` verifies
   the exec file's sha256 against the pin before every start (`reason: "driver_sha"`).

### 5.5 Built-in link kinds

`relay-mac` (today's path: the Mac dials over ssh/QUIC; nothing new), `ws` (§5.3, dial out to a
fabric hub), custom (`[[driver]]`). A daemon has **one session per fabric it belongs to**.

## 6. Bus envelope additions, role targets, signatures, routing

### 6.1 `BusMsg` additions (f01, `crates/mmux-proto/src/relay.rs`, all `#[serde(default)]`, omitted when empty)

```rust
pub app: String,        // "" = not an app message. Set by the origin daemon from the app socket identity, never from params.
pub key: String,        // idempotency key ≤ 64 B [A-Za-z0-9._:-]; "" = none
pub sig: String,        // "ed25519:<base64 std, no pad>" by the `from` machine; "" = unsigned (legacy relay-mac only)
pub route: Vec<String>, // hubs + gateways traversed, appended by each; a hub/gateway seeing itself → drop (reason loop)
pub pv: u64,            // placement version the origin resolved a role target with; 0 = n/a
```
`BusPublishParams` gains `key: String`. `RelayAttachParams` gains `fabric: String` (`""` = the
legacy single relay, fabric `"default"`). `MAX_HOPS` stays 4 (a gateway hop counts).

### 6.2 Targets

`to` = node name | `mac` | `role:<app>/<role>` | `None` (broadcast, signals only). A hub resolves
`mac` to its local node for routing, policy and its feed only; the copy it delivers keeps `to: "mac"`
as signed (`to` is in the signing bytes, §6.3.1), and the receiving daemon takes `mac` as itself (#19).
1. Resolution uses the newest **verified** placement the resolver holds (§9): `resolve(placement,
   app, role, from) -> Vec<node>`: placement order, the sender's own node first if it hosts one.
2. Requests go to the **first reachable** instance; signals go to **every** instance.
3. `failover = "app"` roles resolve to the current holder (highest `epoch` announced with signal
   `mmux.role.holder{app, role, epoch}` from a node placed for that role; ties → lower node name).
4. No instance → `NotFound`, reason `no_instance`. Resolved, but the hub's placement is older than
   `msg.pv` → the hub waits ≤ 2 s for the newer doc, else `Busy` reason `stale_placement`.
5. Where it happens: the origin daemon resolves to pick a **fabric** (§6.5); every hub re-resolves with
   its own placement (authoritative); the target daemon rejects a role message for a role it no
   longer hosts per its newest placement (`NotFound` `stale_placement`) — this is the fence.

### 6.3 Signatures

1. `signing_bytes(msg) = msgpack([1, id, app, topic, kind, from, to, sha256(msgpack(data)), durable,
   ttl_ms, sent_ms, key, pv])` (f04 `msgsig.rs`). `hops` and `route` are not signed (they change).
2. The origin daemon signs every message it emits once enrolled (machine key). Unenrolled daemons
   send unsigned (legacy).
3. Hubs verify: a message arriving on a **non-`relay-mac` link** must be signed by `from`'s roster
   key (`unsigned` / `bad_signature` / `not_in_roster` → `PermissionDenied`, denial event). On
   `relay-mac` links an unsigned message is accepted and `from` is overwritten with the arrival node
   (today's rule); a signed one is verified and must match the arrival node unless it arrived from a
   gateway (§6.6).
4. Daemons verify `bus.deliver`/`bus.forward` from a non-`relay-mac` attachment the same way.
5. Forged `from` (signed by B, claims A) → denied everywhere. Replay of an old signed message → the
   receiver's id dedupe (`SEEN_IDS`) + key cache drop it; `sent_ms + ttl < now` → expired.

### 6.4 Idempotency keys (f17)

1. The **serving daemon** keeps a `KeyCache`: `(app, from, key) → stored reply`, TTL `KEY_TTL =
   10 min`, ≤ `MAX_KEYS = 16_384` (oldest evicted). A request whose key is cached returns the stored
   reply without running the handler (`BusDeliverResult{duplicate:false, reply}` + `data.dedup=true`
   in the relay feed). A request whose key is **in flight** waits for the first run's result (never
   two runs; concurrency test). Errors are not cached (a retry runs again), except `PermissionDenied`.
2. Signals with a key: delivered once per `(app, from, key)` within `KEY_TTL`.
3. SDKs mint keys (`newKey()` = ULID) and reuse them across retries.

### 6.5 Routing (daemon side, f05 pure + f22 glue)

`RouteTable::build(&Topology, &Placement, me)`; `next(&RouteTable, &BusMsg) -> Result<NextHop,
reason>` with `NextHop{fabric, via_gateway: Option<String>}`: the target's fabrics ∩ mine → that
fabric, preferring the machine's `links` order; else the fabric of mine that has a gateway path to
the target (BFS over fabrics, fewest gateways, ties by name); else `no_route`. The bus emits
`bus.outbound` on that fabric's relay attachment. Durable messages for a fabric whose link is down
wait in the queue; any attachment that becomes able to reach the target re-emits them (ack from any
relay removes them).

### 6.6 Gateways (f23)

A gateway is a daemon attached to two or more fabrics' hubs (`[[gateway]] on = "mac", fabrics = [...]`).
1. A hub whose target is not in its fabric picks a gateway node on the path and calls
   `bus.forward{msg, fabric}` on it (relay-only method, like `bus.deliver`); `route += hub`.
2. The gateway daemon re-emits `msg` unchanged except `hops + 1` and `route += gateway` as
   `bus.outbound` on its attachment for `fabric`, waits like a request (signals: until the far hub
   acks a durable one or delivers a plain one), and returns the far side's `BusDeliverResult` as the
   `bus.forward` result. The original `from`/`sig` travel end to end.
3. The far hub accepts `from ≠ arrival node` only when the arrival node is a gateway joining the two
   fabrics per the signed network doc, and the signature verifies. Both fabrics' policies must allow
   the edge (the policy is fleet-wide; the check runs at both hubs).
4. `mmux net path a b` prints `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms`.

### 6.7 Policy at hubs (f20)

Order per message: loop/hops → expiry → signature (§6.3) → resolve role targets (§6.2) → policy:
user `relay.toml` rules (unchanged) **or** signed `FleetPolicy` rules (§9.3); app-scoped rules match
only `msg.app == rule.app`; built-ins (§9.3.3). Denied → `RelayEvent::Denied` with
`allow_hint` and `reason`. The env negative control `MMUX_RELAY_NEGATIVE=allow-all` still works;
f41 adds `MMUX_FLEET_NEGATIVE=no-roles|no-sig` (§10.3).

## 7. App socket (host API for services), supervisor, SDKs

### 7.1 Instance environment (f09)

`MMUX_APP`, `MMUX_ROLE`, `MMUX_NODE`, `MMUX_APP_VERSION` (bundle sha8), `MMUX_APP_SOCKET`
(`<runtime_dir>/apps/<app>.<role>.sock`, dir `0700`, socket `0600`), `MMUX_APP_STATE`
(`<state_dir>/apps/<app>/data`, `0700`, survives upgrades/rollbacks), `MMUXD_SOCKET`, `PATH` (daemon
dir first), manifest `env`, config values as `MMUX_CONFIG_<UPPER_NAME>`. cwd = the active bundle dir.
Secrets are **never** in env.

### 7.2 App socket methods (f16 unless noted; JSON-RPC 2.0, Content-Length framing)

| method | params → result | needs |
| --- | --- | --- |
| `app.hello` | `{sdk, version}` → `{app, role, node, version, config, grants}` | — |
| `bus.request` | `{to, topic, data, timeout_ms?, key?}` → `{reply}` | talk rule |
| `bus.signal` | `{to?, topic, data, durable?, ttl_ms?, key?}` → `{id, queued}` | talk rule |
| `bus.serve` | `{patterns: [..]}` → `{}` (topics must be in the role's `serve`) | — |
| `bus.on` | `{patterns}` → `{}` (role's `on`) | — |
| `bus.respond` | `{id, ok?, err?}` → `{}` | — |
| notification `bus.request` | `{id, msg}` daemon → service; respond within the msg ttl | — |
| notification `bus.signal` | `{msg}` | — |
| `health.ok` | `{}` (for `health = "push"`) | — |
| `kv.get/put/del/list/watch` | §8.1 (f19) | — |
| `queue.put/claim/heartbeat/ack/nack/list/stats` | §8.2 (f19), on the hosting role only; others use `mmux.queue.*` | — |
| `secret.get` | `{name}` → `{value}` (f26) | `secrets:<name>` |
| `pane.spawn` | `{argv, cwd?, env?, session?}` → `{pane, address}` | `pane.spawn` |
| `pane.write` / `pane.read` | as daemon methods | `pane.write` / `pane.read` |
| `agents.list` / `agents.wait` | `{pane?}` / `{pane, states, timeout_ms}` | `agents.read` |
| `stream.open` / `stream.accept` | §7.5 (f24) | `stream` need |
| `log` | `{level, msg}` (into the instance log ring) | — |
| `blob.put/get/stat/where/pin/unpin/list` | §21 (fleet blobs) | `blobs` |

1. Every outgoing bus message gets `app`, `from = node`, signature, and the role identity; the hub/
   daemon policy decides. `bus.serve` patterns outside the role's `serve` → `InvalidParams`.
2. Inbound requests to a role are delivered only to instances of **that app** (`msg.app` = the app,
   or `msg.from == mac` with `app` set by `app.ui.request`); other apps' messages never reach it.
3. Limits: ≤ 4 connections per instance socket, 200 req/s per instance (`Busy`), in-flight inbound
   requests ≤ 256 per instance (`Busy`), message ≤ `MAX_BUS_DATA`.
4. Grants are checked per call from the signed consent (§9.4) for **this machine**; revoked → the
   call fails `PermissionDenied` reason `grant_missing` immediately (no restart needed).

### 7.3 Supervisor (f09)

`InstanceSpec{app, role, version, dir, service, env, socket, state_dir}`;
`Supervisor::ensure(spec)`, `stop(app, role)`, `restart(app, role)`, `status() ->
Vec<InstanceStatus>`, `logs(app, role, since_seq, max_bytes)`, `shutdown_all()`.

1. Restart: `always` | `on-failure` (exit ≠ 0 or signal) | `never`. Backoff 1 s → 60 s (×2), reset
   after 60 s healthy; ≥ 10 crashes in 10 min → state `failed` (reason `crash_loop`) until
   `app.restart` or a new version.
2. Health: `none` | `req:<topic>` (bus request from the daemon to the instance every 10 s, 5 s
   timeout) | `tcp:<port>` (connect 127.0.0.1) | `exec:[argv]` | `push` (`health.ok` ≤ 30 s apart).
   3 failures → `unhealthy` → restart (policy permitting). First check after 2 s grace.
3. Logs: one ring per instance, 512 KiB, lines ≤ 4 KiB, `LogLine{seq, t_ms, stream: out|err|sup,
   text}`; `sup` lines = supervisor events (start, exit code, restart in N s, health). Never shipped
   anywhere unless asked (`app.logs`).
4. Limits from the manifest: `memory_mb` (RSS watchdog every 2 s, kill → restart), `cpu_secs`
   (RLIMIT_CPU), `nofile` (RLIMIT_NOFILE); default 1024 MB / none / 4096. Containment: own process
   group (port `mmux_plugin_host::process::spawn`), SIGTERM then SIGKILL after 5 s.
5. Start on daemon boot from the newest verified placement + active bundles; stop instances whose
   role left this node's placement (newer version) within 5 s.
6. `InstanceStatus{app, role, node, version, state: starting|running|unhealthy|backoff|stopped|failed,
   pid, since_ms, restarts, last_exit: Option<i32>, reason: Option<String>, health_ms: Option<u32>}`
   → topic `app.instance` on every change, and `app.status`.
7. `runtime = "plugin"` (from plugin.toml) and `runtime = "wasm"`: handed to the existing plugin host
   (lazy activation kept); the supervisor reports them as instances, state from the host.

### 7.4 SDKs (f31 Rust `crates/mmux-app-sdk`, f32 TS `sdk/app-ts` = `@mmux/app-sdk`)

Same surface in both (TS shown, Rust snake_case):
`new App()` (env), `app.node`, `app.role`, `app.config`, `app.request(target, topic, data,
{timeout, key, durable})`, `app.signal(target, topic, data, {durable, ttl, key})`,
`app.serve(pattern, handler)`, `app.on(pattern, handler)`, `app.keepAlive(target, topic, data,
every) -> {stop()}`, `app.newKey()`, `app.kv` / `app.fleetKv`, `app.queue(name)`, `app.panes.spawn`,
`app.agents.waitDone(pane)`, `app.secrets.get(name)`, `app.streams.open/accept`, `app.loop(fn)`,
`app.sleep(ms|"10s")`, `app.blobs.put/get/getBytes/stat/pin/unpin/list/where/url` (§21). Target: `{role}` | `{node}` | `"mac"`.
Retries: `request` retries `RelayDown`/`Timeout`/`Busy` with the **same key** (default key minted
when none given), backoff 200 ms → 5 s, until `timeout`. Durations accept ms or `"30s"/"5m"`.
`@mmux/link-sdk` (`sdk/link-ts`): `driver({dial(target, conn), listen?})` with
`conn.open()/frame(bytes)/closed(reason)` speaking §5.4.

### 7.5 Streams (f24)

`stream.open{to, name}` → `{stream, path}`: a one-shot unix socket path (`0600`, accept once within 10
s) carrying the raw bytes; the other side's instance gets notification `stream.incoming{stream,
name, from, path}` (it must have `streams = [name]` in its role). The relay splices the two daemons'
channels exactly like bridges (`ChanStream` + `splice`, 512 KiB window per direction); over accept-
mode hubs the same code runs. Close: either side EOF ends both. ≤ 64 streams per instance.

## 8. App state (on the role's machine)

One redb file per app per machine: `<state_dir>/apps/<app>/state.redb` (`AppStore::open`).

### 8.1 KV (f11 store, f19 glue)

Scopes: `local` (this machine's instance) and `fleet` (hosted by the role with `kv = true`; other
roles reach it with requests `mmux.kv.<op>` to `role:<app>/<role>`). Ops: `get{key} → {value, rev,
updated_ms} | null`, `put{key, value, if_rev?} → {rev}` (`if_rev` mismatch → `InvalidParams`
reason `conflict`, `data.have`), `del{key, if_rev?}`, `list{prefix, after?, limit≤500}`,
`watch{prefix}` → notifications `kv.changed{key, rev, value|null}` (local socket only; remote watch =
signals `mmux.kv.changed` to subscribed roles). Limits: key ≤ 256 B, value ≤ 64 KiB JSON, ≤ 100 000
keys per scope. `rev` is per key, starts at 1.

### 8.2 Queue with leases (f12 store, f19 glue)

`put{data, id?, priority?, not_before_ms?, key?} → {id}` (same key → same id), `claim{worker, max ≤
64, lease_ms (1 s..1 h, default 300 000)} → [{id, data, lease, expires_ms, attempt}]`,
`heartbeat{lease, lease_ms?} → {expires_ms}` (expired/unknown → `NotFound` reason `lease_lost`),
`ack{lease, result?}`, `nack{lease, retry_in_ms?}`, `list{state?, limit} `, `stats → {ready, leased,
done, dead}`. Expiry runs every 1 s on the hosting daemon: expired lease → ready, `attempt + 1`;
`attempt > max_attempts (default 5)` → dead. Ordering: priority desc, then `not_before`, then put
order. Lease clock = the hosting machine's clock only. Remote roles: `mmux.queue.<q>.<op>` requests to
the hosting role (app-scoped, built-in rule §9.3.3). Inspector rows: `queue.list` via `mmux.app.status`.

### 8.3 Secrets (f26)

Declared `[[secrets]] name = "DB_TOKEN", roles = ["server"]`; consent grants `secrets:DB_TOKEN` per
machine. Values live only in the control node's secret store (Keychain; file stand-in). Flow:
service `secret.get{name}` → daemon checks the grant → generates an ephemeral X25519 key, sends
signed request `mmux.secret.get{app, name, epk}` to `mac` (control) → the controller checks roster +
consent + that the requester hosts a role named in `roles`, seals with its own ephemeral key (§0
planner 5), replies `{epk, nonce, ct}` → daemon opens, returns the value to the service, **never
writes it to disk** (unless the secret has `persist = true` and the machine's consent allows it:
`<state_dir>/apps/<app>/secrets/<name>` `0600`). Values never logged.

## 9. Control plane: signed docs, enrollment, install, failover

### 9.1 Signed docs (f04)

```rust
pub enum DocKind { Roster, Policy /* rules + consent */, Placement, Network }
pub struct SignedDoc { pub kind: DocKind, pub version: u64, pub issued_ms: u64,
    pub body: Vec<u8> /* msgpack(named) of the typed doc, BTreeMap only */, pub signer: String /* fleet key fp */,
    pub sig: String /* ed25519 over msgpack([1, kind, version, issued_ms, sha256(body)]) */ }
```
1. Verify with the pinned fleet public key. Accept only `version > current`, or `==` with the same
   body sha (idempotent). Older → `Stale` (rollback attack). Stored atomically at
   `<state_dir>/fleet/<kind>.signed` (`0600`), loaded at boot.
2. Fingerprint format everywhere: `sha256:<first 16 bytes hex>`.
3. Keys: `MachineKey::load_or_create(<state_dir>/fleet/machine.key)` (pkcs8, `0600`), `FleetKey` the
   same on the control node via `KeyProvider`.

### 9.2 Roster (f04) and enrollment (f18 daemon, f27 controller)

`Roster { fleet: String /*fleet pub b64*/, machines: BTreeMap<String, Machine> }`,
`Machine { sign_pub, labels: BTreeSet<String>, control: bool, hub: bool, enrolled_ms }`.
Enroll: controller calls `fleet.enroll{node, fleet_pub}` over a connection it already trusts (relay-mac
HostConn, or the operator runs `mmux fleet join <token>` on the box) → daemon pins `fleet_pub` (first
time only; a different one → `PermissionDenied` reason `fleet_mismatch`), creates its machine key,
returns `MachineIdentity{node, sign_pub, fingerprint, version, caps}` → controller adds it to the
roster, bumps the version, signs, pushes. Labels come from the Mac's `config.toml`
(`[hosts.<name>] labels = [...]`) and `mmux fleet label`.

### 9.3 FleetPolicy (f07)

1. `FleetPolicy { rules: Vec<FleetRule>, consent: BTreeMap<String /*app*/, Consent> }`;
   `FleetRule { app: Option<String>, from: End, to: End, caps: Vec<String> /* topic patterns */, text }`;
   `End = Node(String) | Role{app, role} | Mac | Any`.
2. `[talk] "worker -> server" = ["topic:beads.*"]` compiles to `FleetRule{app: Some("beads-fleet"),
   from: Role{beads-fleet, worker}, to: Role{beads-fleet, server}, caps: ["beads.*"]}`. Role ends
   match a node when the newest placement puts that role there. `mac` = the control node.
3. Built-ins (always on, listed in `mmux relay list` as `(built-in)`):
   1. `control -> * topic:mmux.**` and `* -> control topic:mmux.secret.get, topic:mmux.report.**`;
   2. within one app: `role:<a>/* -> role:<a>/<hosting role> topic:mmux.kv.**, topic:mmux.queue.**,
      topic:mmux.stream.**` (app-scoped); `role:<a>/* -> role:<a>/* topic:mmux.role.holder`;
   3. today's `* -> mac topic:agent.*, topic:notify.agent` (unchanged, still opt-out).
4. `allows(&MsgCtx, &Placement) -> Decision{allow, rule: Option<String>, reason, hint}`;
   `MsgCtx{app, from, to, topic}`.

### 9.4 Consent (f07 pure, f28 flow, f37 sheet)

`ConsentPlan{app, version, machines: BTreeMap<node, MachineConsent{roles, grants, talk, drivers,
secrets}>, warnings}` from `plan(&AppManifest, &AppPlacement, &Roster)`. Approval yields
`Consent{app, version, grants: BTreeMap<node, BTreeSet<Grant>>, revoked: BTreeSet<(node, Grant)>,
drivers: BTreeSet<sha256>}` inside the signed Policy doc. Revoke per machine: `mmux apps revoke
<app> <grant> --on <node>` → new Policy version. A new app version that adds grants/talk/drivers
needs consent again (diff shown); same or fewer → no prompt.

### 9.5 Placement (f06)

`Placement { frozen_ms: u64, apps: BTreeMap<String, AppPlacement> }`,
`AppPlacement { bundle: String /*tree sha*/, bundle_by_node: BTreeMap<String, String> /* canary rollout overrides */, roles: BTreeMap<String, RolePlacement> }`,
`RolePlacement { nodes: Vec<String>, epoch: u64, committed: bool /* default true */ }`.
1. `solve(&SolveInput) -> Result<Placement, Vec<PlaceError>>`. `count = n` roles first, then
   `every` roles. Candidates: machines matching every `where` selector, with the `apps` cap, on a
   fabric the app's `needs` work on. `count` roles keep their current holders while they still match
   (sticky); new holders by `prefer` score (number of matching prefer selectors), then fewest
   instances already placed, then name. `!role:<r>` excludes machines holding role r of this app.
2. Selectors: `label:x`, `os:linux|macos`, `arch:arm64|x86_64`, `fabric:<name>`, `node:<name>`,
   `role:<r>`, `gpu`, `power:ac`, `mem>=<GiB>`; prefix `!` negates. Unknown → parse error.
3. Facts (`Facts{os, arch, cpus, mem_bytes, disk_free_bytes, gpu: Vec<String>, power: ac|battery|
   unknown, tailscale: Option<String>, mmuxd, caps}`) from `fleet.facts` (f08).

### 9.6 Failover (f06 rule, f27 loop)

`failover_due(role, holder, down_since, now, failover_after = 120 s) -> bool`. The controller:
holder unreachable from the controller **and** from every hub that reports (`mmux.net.status`) for ≥
`failover_after` → solve with the holder excluded → sign placement v+1 with `epoch + 1` → push to
every hub of every fabric the app's roles use, with `committed: false` (fence: hubs route nothing
to the role, `Busy` reason `placement_frozen`; the old holder's daemon stops it; the new holder does
not start yet) → **only when all those hubs acked v+1**, sign v+2 with `committed: true` → the new
holder starts. An old holder that comes back sees v+1/v+2 and keeps its instance stopped (§7.3.5).
Control plane unreachable → nothing is signed → placement is frozen by construction.

### 9.7 Bundles v2 (f10 daemon, f28 push)

1. Chunks: content-addressed sha256, ≤ `CHUNK = 192 KiB` (fits `MAX_BUS_DATA` with overhead),
   stored `<data_dir>/bundles/chunks/<sha[0..2]>/<sha>` (`0600`), verified on write.
2. `bundle.have{chunks} → {missing}`, `bundle.put{sha, bytes}`, `bundle.commit{app, version, files:
   [{path, mode, size, chunks}], tree}` → verifies every chunk + `tree` (= sha256 over sorted
   `path\0mode\0size\0chunk,chunk…\n`) → materializes `<data_dir>/apps/<app>/bundles/<tree8>/`
   (paths: relative, no `..`, ≤ 256 B, depth ≤ 16; total ≤ 512 MiB; ≤ 10 000 files) →
   `bundle.activate{app, tree}` switches the active version atomically; `bundle.list`, `bundle.remove`.
   Keep the last 3 versions per app (rollback = activate an older tree).
3. Over the bus: the same calls as requests `mmux.bundle.<op>` from the control node.
4. Resume: an interrupted install re-runs `have` and sends only missing chunks.
5. Old daemons (no `bundles2` cap): plugin-only apps fall back to `hook.install` (768 KiB cap);
   multi-role apps are refused for that machine (warning in the consent plan).

### 9.8 network.toml (f05)

Path: `$XDG_CONFIG_HOME/mmux/network.toml` on the control node; distributed as the signed `Network`
doc (daemons never read a local network.toml). Schema = the design's examples:

```toml
[[fabric]]  name, machines = [selectors or names], link = "ws"|"relay-mac"|"<driver or [[link]] name>",
            hub = "wss://…" | "mac" | "<node>", auth = {kind = "none"|"token"|"mtls", env?, file?},
            heartbeat = "15s", resume = true, hub_pin = "sha256:…"?, proxy = "env"|"http://…"?
[[hub]]     fabric, on = "<node>", listen = "wss://0.0.0.0:8443/bus", tls = {cert, key} | "self-signed"
[[gateway]] on = "<node>", fabrics = ["home", "devboxes"]
[[link]]    name = "tailscale", driver = "ws", url = "wss://beads-hub.ts.net:8443/bus", fabric = "devboxes"
[[driver]]  name, exec = [...], sha256 = "…"
[machines.<node>] links = ["tailscale", "relay-mac"]   # order; wins over the fabric
```
Validation: unique names; every fabric has exactly one hub; a `[[hub]]` per non-`mac` hub;
gateway fabrics exist; token env names `[A-Z_][A-Z0-9_]*`; driver sha required. Errors →
`Diag{line, col, msg}`; a bad file never replaces the active doc.

### 9.9 fleetctl API (f01 `api.rs`, frozen)

```rust
#[async_trait] pub trait FleetLink: Send + Sync { async fn call(&self, node: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CtlError>; fn reachable(&self) -> BTreeSet<String>; }
pub trait KeyProvider: Send + Sync { fn fleet_key(&self) -> Result<FleetKey, CtlError>; }
pub trait SecretStore: Send + Sync { fn get(&self, app: &str, name: &str) -> Option<String>; fn set(&self, app: &str, name: &str, value: &str) -> Result<(), CtlError>; }
pub struct Controller { .. }   // Controller::new(link, keys, secrets, state_dir)
impl Controller {
  async fn enroll(&self, node) -> Result<MachineIdentity>;            // f27
  async fn push_docs(&self) -> Result<PushReport>;                    // f27
  async fn tick(&self, now_ms) -> Result<Vec<CtlEvent>>;              // f27: failover loop, hub acks
  async fn stage(&self, source: &str) -> Result<Staged>;              // f28
  async fn plan(&self, staged: &Staged) -> Result<InstallPlan>;       // f28
  async fn apply(&self, plan: &InstallPlan, approval: Approval) -> Result<InstallReport>; // f28
  async fn remove(&self, app) / rollback(&self, app, tree) / rollout(&self, app, nodes)    // f28
  async fn status(&self) -> Result<FleetStatus>;                      // f29
  async fn logs(&self, app, role, node, since) -> Result<AppLogsResult>; // f29
}
```
`FleetLink` impls (f27): `DirectLink` (HostConn per node: control methods directly) and `BusLink`
(requests `mmux.<method>` through the controller's own daemon, for nodes only a hub reaches).

## 10. Fake fleet and proofs

### 10.1 `crates/mmux-fakefleet` (f02 thin → f38 full)

```rust
pub struct FleetSpec { pub machines: Vec<MachineSpec>, pub network: Option<String> /* network.toml */, pub mac: bool }
pub struct MachineSpec { pub name: String, pub labels: Vec<String> }
pub struct FakeFleet { /* daemons, mac relay, hubs, controller, temp dirs */ }
impl FakeFleet {
  async fn start(spec: FleetSpec) -> FakeFleet;          // enroll everyone, push docs
  fn daemon(&self, node: &str) -> &Arc<mmuxd::Daemon>;
  async fn install(&self, dir: &Path) -> InstallReport;  // stage + plan + approve all + apply
  async fn wait_running(&self, app: &str, timeout: Duration);
  async fn request_as(&self, node, app, role, to, topic, data) -> Result<Value, RpcError>; // via that instance's app socket
  fn cut_link(&self, node: &str, fabric: &str); fn heal_link(&self, node, fabric);  // drop the driver conn (session must resume)
  fn mac_down(&self); fn mac_up(&self);                  // stop / restart the Mac relay + controller
  fn hub_url(&self, fabric: &str) -> String;
}
```
Test services: `src/bin/fake-service.rs` (Rust SDK; behaviour by env `FAKE_SERVICE=echo|queue-server|
worker|crash:<n>|slow:<ms>`). Reference apps (TS) run with the host `node`.

### 10.2 The six worked-example traces (f41, `crates/mmux-fakefleet/tests/traces.rs`)

1. `devbox_claims_a_bead`: devbox-7 worker → ws hub on beads-hub → server; envelope has app, key, sig,
   `route == ["beads-hub"]`; reply returns; queue shows one lease.
2. `same_code_at_home`: omarchy worker → Mac relay → atlas server; identical service code/config.
3. `home_worker_devbox_server`: omarchy → Mac hub → Mac gateway → ws → beads-hub; `net.path` text
   matches §6.6.4 (minus ms).
4. `ws_drops_mid_claim`: cut devbox-7's ws after the claim is sent, before the reply; resume replays;
   exactly one lease; the app saw one reply and made no retry.
5. `mac_closed`: `mac_down()`; devbox claims keep flowing; omarchy's durable `beads.done` is queued
   (`net.status` shows it); with `links = ["tailscale", …]` it goes direct; `mac_up()` → flushed, deduped.
6. `custom_link_driver`: fabric with `link = "corp-proxy"` (`plugins/examples/link-tcp/` via a CONNECT
   proxy); driver killed mid-stream → redial + resume; driver never sees resume.

### 10.3 Negative controls (f41)

`MMUX_FLEET_NEGATIVE=no-roles` (relays resolve `role:` to the first roster node, ignoring placement)
→ traces 1–3 must fail. `MMUX_FLEET_NEGATIVE=no-sig` (hubs and daemons skip signature checks) →
`forged_from_is_denied` (devbox-8 signs a claim as devbox-7) must fail. Each read in one place
(≤ 3 lines, commented `TEST-ONLY negative control`).

## 11. Shared dependencies (resolved by the orchestrator) and preflight

New crates (members via `crates/*`): `mmux-fleet`, `mmux-link`, `mmux-appstate`, `mmux-app-sdk`
(MIT), `mmux-fleetctl`, `mmux-fakefleet`. Path deps already added: mmuxd → fleet, link, appstate;
mmux-relay → fleet, link; mmux-cli → fleet, fleetctl, link; mmux-ffi → fleet, fleetctl;
mmux-fleet → mmux-plugin-host (plugin.toml compat).

| dep (workspace) | version | where |
| --- | --- | --- |
| `ring` | 0.17 | fleet (Ed25519, X25519, HKDF, ChaCha20-Poly1305, SHA-256) |
| `tokio-tungstenite` | 0.30, `default-features = false, features = ["handshake"]` | link |
| `tokio-rustls` | 0.26, ring + tls12 | link |
| `rustls` | 0.23, ring + std + logging + tls12 | link |
| `rustls-native-certs` | 0.8 | link |
| `rcgen` | 0.14, crypto + ring + pem | link, fakefleet |
| `redb` | 5 | appstate |
| `base64`, `sha2`, `async-trait` | 0.22, 0.10, 0.1 | various |

Preflight tests (orchestrator-owned, keep passing):
`cargo test -p mmux-link --test preflight_ws` (plain ws + wss round trip, unknown cert rejected,
native roots load), `cargo test -p mmux-fleet --test preflight_crypto` (Ed25519, ephemeral X25519 +
HKDF + ChaCha seal/open, SHA-256), `cargo test -p mmux-appstate --test preflight_redb` (durable
commit, reopen, reader during writer, second owner refused; ~5 ms per durable commit on this Mac).
Budget: the musl `mmux` (CLI + mmuxd) must stay ≤ 35 MB raw per target (`scripts/dist.sh`; raised 15 → 30 MB by the user on 2026-12-08 to keep herdr + panic=unwind, then 30 → 35 MB the same day when x86_64 reached 30.21 MB (30.55 MB with f64 JS) — see docs/proof/size.txt); f42 measures it.

## 12. Client UI (f01c stubs, f33 model, f34 ffi, f35–f37 Swift)

### 12.1 Model (`crates/mmux-model/src/apps.rs`)

`AppsModel { apps: Vec<AppRow> }`, `AppRow{name, version, tree8, installed_ms, instances:
Vec<InstanceRow>, panels: Vec<PanelDecl>, status_text: Option<String>, needs_consent: bool}`,
`InstanceRow{key /*"<app>/<role>@<node>"*/, node, role, state, health_ms, restarts, version,
since_ms, reason, old_daemon: bool}`. Intents: `AppsStatus{status}`, `AppInstance{node, ev}`,
`AppStatusText{app, text}`, `AppConsent{plan}`, `AppConsentAnswer{app, approved, deselected}`,
`AppPanelEvent{app, panel, json}`. Effects: `AppAction{app, action, target}` (restart, logs,
rollback, rm, open_panel), `AppConsentPrompt{plan json}`, `AppNotify{app, title, body}`,
`AppPanelReply{panel, id, json}`. `InspectorContentView::Apps(AppsView)` (tab kind `apps`, uri
`apps:`), `InspectorContentView::AppPanel{app, panel}` (uri `app:<app>/<panel>`),
`StatusView.apps: Vec<StatusItem>`, palette commands `apps open`, `apps restart <app>`,
`<app> <command title>` from `[ui] commands`, pane badges from `[ui] badges` topic.

### 12.2 Web panel bridge (f36 Swift + JS, f34 ffi handler)

Loaded from `mmux-app://<app>/<entry>` (bundle copy on the Mac, served by a `WKURLSchemeHandler`);
non-persistent data store; a `WKContentRuleList` blocks every URL that is not `mmux-app://<app>/`;
response CSP `default-src mmux-app:; script-src mmux-app: 'unsafe-inline'; connect-src 'none';
img-src mmux-app: data:; frame-src 'none'`; navigation to any other origin is cancelled. JS API
(injected at document start, `app/Resources/mmux-app-bridge.js`):

```js
mmux.app.name / .panel / .theme           // theme = CSS variable map, updates on theme change ("mmux:theme" event)
mmux.app.request(role, topic, data, {timeout, key}) -> Promise   // only roles/topics this app declares in serve or [ui]
mmux.app.subscribe(pattern, cb) -> unsubscribe  // signals of this app delivered to mac (talk "x -> mac")
mmux.app.status() -> Promise<{instances}>
mmux.app.focusPane({node, pane})          // only panes on nodes running this app
mmux.app.openExpose(name)                 // B4, opens in the Mac browser
mmux.app.notify(title, body)
mmux.app.context() -> Promise<{workspace: {id, index, name}, pane: {node, pane} | null,
                              worktree: {node, path, branch?} | null, panel: {app, panel}}>
mmux.app.onContext(cb) -> unsubscribe     // cb(context) now and on every change
```
Transport: `webkit.messageHandlers.mmuxApp.postMessage({id, op, args})`; replies
`window.__mmuxAppReply(id, ok, value)`; events `window.__mmuxAppEvent(sub, msg)`. Errors:
`{code: "denied"|"timeout"|"not_found"|"relay_down"|"invalid"|"busy"|"internal", message}`. Limits:
100 calls/s per panel (`busy`), 64 subscriptions, message ≤ 256 KiB. The ffi handler
(`webpanel.rs`) is the enforcement point: it ignores whatever app name the page claims and uses the
panel's.

Context (`op: "context"`, args `[]` or `[{watch: bool}]`): computed by the core from the model
(`mmux_model::apps::panel_context`) for the window showing the panel (focused window if it shows
it, else the first that does, else the focused one): its workspace, the active tab's focused pane
and that pane's worktree; nothing else (no cwd, command line, env, other apps' data). After
`watch: true` the core pushes changes as `app_panel_reply` `{panel, event: {context}}` →
`window.__mmuxAppContext(context)`: only when the value differs from the last one the page got,
at most one push per 150 ms (`CONTEXT_DEBOUNCE`, apps.rs). The JS bridge sends `watch: true` on
the first `onContext` and keeps it for the page's life (`watch: false` exists for ctl/tests).

### 12.3 Element ids (ctl + ui-test)

| id | role |
| --- | --- |
| `insp.apps.row:<app>` | row (state `running`/`degraded`/`failed`/`consent`) |
| `insp.apps.instance:<app>/<role>@<node>` | row (state = instance state, `old-daemon`) |
| `insp.apps.action:<restart\|logs\|rollback\|rm\|panel>:<app>[/<role>@<node>]` | button |
| `insp.apps.logs:<app>/<role>@<node>` | log view |
| `insp.apps.empty` | empty state |
| `apppanel:<app>/<panel>` | web panel |
| `status.app:<app>` | status-bar item (label = `[ui] status` reply text) |
| `sheet.consent`, `sheet.consent.grant:<node>:<grant>`, `sheet.consent.approve`, `sheet.consent.cancel` | consent sheet |
| `pane.appbadge:<app>/<host>/<pane>` | pane badge |

### 12.4 UI states (f01c adds them to `scripts/ui-test.sh` as `APPS=`; beads own their PNGs)

On `MMUX_FIXTURE=crates/mmux-ffi/fixtures/apps.json`: `apps-view`, `apps-view-logs`,
`apps-view-failed`, `apps-panel` (the fixture board panel rendering fixture data via the bridge),
`apps-consent`, `apps-status-item`, `apps-old-daemon`, `paper-apps-view`, `dracula-apps-panel`.
Run: `scripts/vm-run.sh 'ONLY="apps-view apps-panel" scripts/ui-test.sh'`.

## 13. Error reasons (`data.reason`, `mmux_proto::fleet::reason`)

`no_instance`, `stale_placement`, `placement_frozen`, `no_route`, `loop`, `unsigned`,
`bad_signature`, `not_in_roster`, `fleet_mismatch`, `denied` (policy), `app_scope`,
`grant_missing`, `conflict` (KV rev), `lease_lost`, `crash_loop`, `bundle_sha`, `bundle_missing`,
`driver_sha`, `resume_lost`, `auth`, `old_daemon`, `consent_required`, `too_large`, `rate`, `quota`, `verify_failed` (blobs, §21).
Codes stay the existing `ErrorCode`s: denials `PermissionDenied`, missing things `NotFound`, bad input
`InvalidParams`, overload `Busy`, link/hub down `RelayDown`, waits `Timeout`. CLI exit codes extend
`mmux signal`'s: `0` ok, `2` usage, `3` denied, `4` relay/hub down, `5` timeout, `6` no handler /
no instance, `7` consent declined, `8` verification failed (sig/sha).

## 14. Versioning / old peers

| peer | behaviour |
| --- | --- |
| daemon without `fleet` cap | not enrolled; no roles placed there; consent plan warns `old_daemon`; its plugin.toml plugins keep working via `hook.install` |
| daemon with `fleet` but no `bundles2` | plugin-only apps via `hook.install`, multi-role refused |
| relay without fleet (old Mac app) | messages with `role:` targets → `NotFound` from the old relay; new fields ignored |
| daemon, unsigned msg on relay-mac | accepted, `from` overwritten (today) |
| unsigned msg on ws / custom link | denied `unsigned` |
| `RelayAttachParams.fabric` absent | fabric `default` (relay-mac), last-wins as today |
Caps (f01): `fleet`, `apps`, `bundles2`, `net`.

## 15. Proof style

Each spec's `Prove:` names exact commands. Hard cases are named per bead; every bead also runs
`cargo clippy -p <crate> --all-targets -- -D warnings` for crates it touched and
`cargo build --workspace --all-targets`. Close reason: exported API, files, commands + real results,
the deliberate break and what failed, deviations, gaps (≤ 25 lines).

## 16. Changes since the plan

(Orchestrator appends deviations from closed beads here.)

## 17. Agent sessions, harness adapters, injected MCP tools (f49–f54)

"Agent session" = one coding-agent run (Claude Code, Codex, …) in a daemon PTY. Distinct from the mmux
Session (Workspace › Session › Pane). Id: `AgentSessionId` = `as-<ULID>`. Humans can always type into the
pane; programs control it through the same record.

### 17.1 Record (`mmux_proto::agent_session::AgentSession`, JSON)
`{id, node, pane, address, harness: "claude"|"codex"|"generic"|<detected>, harness_session?: string
 (the harness's own id, for resume), cwd, argv_hint, started_by: {kind:"app"|"human"|"detected", app?, role?},
 controller?: {app, role, node} | null, mode: "auto"|"paused"|"human", state: AgentState (working|blocked|
 idle|done) , exited?: {code}, tags: {k: v}, created_ms, updated_ms, seq}`
- Every agent the existing engine detects gets a record (`started_by.kind = "detected"`), so `ls` shows
  hand-started sessions too. Records persist in the daemon's state store (redb); tags survive restarts.
  Exited sessions are kept 24 h (config `agents.keep_exited_ms`).

### 17.2 Tags
- Keys `[a-z0-9_.-/]{1,64}`, values ≤ 256 bytes, ≤ 32 tags per session.
- An app writes only `<app>/<key>` (its own namespace, prefix added by the daemon). Users (CLI/app UI,
  local control socket) write bare keys and may delete any tag. Apps never delete another app's tags.
- Filter syntax (SDK, CLI, `agents.sessions.list`): `{tags: {k: v | "*"}, harness?, state?, node?,
  started_by?, controller_app?}`; AND across fields.

### 17.3 Events (`agent.event`, per session, in order, `seq` per session)
`{session, seq, at, kind, source: "hook"|"mcp"|"osc"|"heuristic"|"daemon", ...}` with kinds:
`started{harness_session?}`, `prompt{text_len}`, `tool{name, phase: "pre"|"post", ok?, ms?}`,
`permission{id, tool, detail}`, `permission_resolved{id, decision, by: "app"|"human"}`, `message{role, len}`,
`state{state, detail?}`, `human_input{}`, `mode{mode}`, `tagged{set, removed}`, `exited{code}`.
Payload text (prompts, tool args/results, messages) is never in events above trace: lengths only, except
`tool.name`, `permission.tool/detail` (≤ MAX_DETAIL). Subscribers get a replay from `since_seq` (ring of
1000 per session) then live events.

### 17.4 Harness adapters (daemon, `mmuxd::agents::harness`)
Trait: `launch(opts) -> {argv, env, files}` (interactive mode only; never print/`-p` mode), `send_prompt`,
`approve(id)`, `deny(id)`, `interrupt`, `resume(harness_session)` as PTY key sequences, `capabilities()`.
- Hooks and MCP are injected per session through flags/env and temp files under the session's runtime dir
  (0700): Claude `--settings <file>` (hooks → `mmuxd agent-hook --session <id> --event <name>`) and
  `--mcp-config <file>`; Codex `-c notify=[…]`, `-c mcp_servers.mmux.command=…`. NEVER write to the user's
  `~/.claude`, `~/.codex` or any harness config file. The user's own config/MCP servers still load.
- Event sources merge with priority hook > mcp > osc > heuristic; a lower source never overrides a higher
  one's state within 2 s.

### 17.5 Daemon methods (app socket + control socket + `mmux.agents.*` bus topics)
| method | params → result | grant (apps) |
|---|---|---|
| `agents.start` | `{harness, prompt?, cwd?, env?, model?, args?, session?, tags?, tools?, yield?: "pause"\|"continue"}` → `AgentSession` | `agents.spawn` (+ `agents.tools` if tools) |
| `agents.attach` | `{session \| pane}` → `AgentSession` (becomes controller) | `agents.control` |
| `agents.detach` | `{session}` → `{}` | `agents.control` |
| `agents.sessions.list` | filter (§17.2) → `[AgentSession]` | `agents.read` |
| `agents.sessions.get` | `{session}` → `AgentSession` | `agents.read` |
| `agents.events` | `{session, since_seq?}` → stream of `agent.event` (subscription) | `agents.read` |
| `agents.watch` | filter → stream of `{session record changes}` | `agents.read` |
| `agents.send` | `{session, text}` → `{}` | `agents.control` |
| `agents.approve` / `agents.deny` | `{session, id}` → `{}` | `agents.approve` |
| `agents.interrupt` / `agents.stop` | `{session}` → `{}` | `agents.control` |
| `agents.resume` | `{session}` (exited, has harness_session) → new `AgentSession` | `agents.spawn` |
| `agents.tag` | `{session, set?: {k:v}, remove?: [k]}` → `AgentSession` | `agents.tag` (apps); users always |
| `agents.tools.add` / `.remove` | `{session, tools: [ToolDecl]}` / `{session, names}` → `{}` | `agents.tools` |
Control verbs require the caller to be the session's controller (apps) or a local user; others →
`PermissionDenied reason "not_controller"`. `mode = "paused"|"human"`: control verbs from apps → `Busy
reason "human_has_control"` until `agents.resume_control` (user) or the yield policy allows.

### 17.6 Human takeover
Keyboard input from a human client into the pane emits `human_input` and sets `mode = "human"`; with
`yield = "pause"` (default) app control verbs are refused until the user releases control (UI button /
`mmux agents release <id>`) or the session is idle for `agents.human_idle_ms` (default 30 s) — then
`mode = "auto"`. `yield = "continue"`: mode is reported but apps keep control.

### 17.7 Injected MCP tools (f54)
`ToolDecl {name [a-z0-9_]{1,48}, description ≤ 1 KiB, input_schema (JSON Schema object)}`. Exposed to the
harness as `mmux__<app>__<name>` via the bridge `mmuxd mcp-bridge --session <id>` (MCP over stdio,
protocol revision pinned in the code; `tools/list`, `tools/call`, `notifications/tools/list_changed`).
A call routes as a bus request `{topic: "agent.tool.<name>", app, data: {session, args}}` to the app
instance that registered it (local or remote; talk rules apply, the daemon adds an implicit
`agent -> <role> topic:agent.tool.*` only for the registering role). Limits: handler timeout 60 s (per-tool
`timeout_ms` ≤ 600 s), result ≤ 256 KiB, ≤ 10 calls/s per session; errors map to MCP `isError` results.
Tools exist only in sessions their app started or attached; removing the app (or detach) removes them.
Pre-allowing the app's tools in the harness's permission settings needs `agents.approve`.

### 17.8 Grants (consent sheet shows each, with tool names for `agents.tools`)
`agents.read`, `agents.spawn`, `agents.control`, `agents.approve`, `agents.tag`, `agents.tools`.
`agents.read` keeps its meaning (state of agents) and now includes listing sessions.

## 18. Design principle: every SDK command can target any machine (f55; applies to all methods)

1. Location transparency. Every app-socket method that acts on machine state (panes, agents and agent
   sessions §17, logs, status, facts, and every future method) can run on another node. SDK:
   `app.machine(node)` -> same API, scoped to that node; `app.machines(selector)` (`"*"`, `{label}`,
   `{nodes: [...]}`, `{role}` = nodes hosting the role) -> fan-out returning `[{node, ok, value | error}]`
   with a per-node timeout; unreachable nodes are reported (`unreachable`), never dropped. Default: local.
   App-scoped fleet services (kv, queue, bus requests to roles, secrets) are already location-free and are
   not affected.
2. One wire. Local = the app-socket method. Remote = bus request topic `mmux.call` to `node:<b>`
   `{method, params}` -> the same result/error shape; subscriptions (`agents.events`, `agents.watch`,
   log follow) are carried as §7.5 streams. No per-method remote code: every method registered in the
   daemon's method table is remotely callable unless marked `local_only` (`bus.serve`, `bus.respond`,
   `health.ok`, `log`, `secret.get` (stays on §9.7)).
3. Authorization at the target, fail closed. B's daemon verifies the signed `from` + `app` (§6.7), then
   that the app holds the method's grant ON B in the signed Policy's `Consent.grants[B]` (§9.4, not
   revoked), then policy. Holding a grant on B implies `<role> -> node:<b> topic:mmux.call` for methods
   covered by that grant; nothing else. Errors: `PermissionDenied` reasons `grant_missing_on_target`,
   `denied`; `NotFound` `unknown_method`; `Unavailable` `unreachable`. A's daemon never decides for B.
4. Controller identity includes the node: a session/pane started from an instance on A against B records
   `controller = {app, role, node: A}`; control checks (§17.5) compare all three.
5. CLI and app follow the same rule: `--node <b>` / `--all-nodes` on every command.
6. Old daemons without `mmux.call` -> `Unavailable reason old_daemon` per node (§14).


## 19. Everything is a command; apps and JS run and register commands (f62–f64)

Principle (user, 2026-12-08): every user-reachable action — each Swift control, key, sheet button, CLI
verb that changes UI/app state — dispatches a typed `Command` (crates/mmux-model/src/command.rs), so it
can be bound to a key, listed in the palette/which-key, chained, run from `mmux ctl run`, from apps
and from JS. Intents stay as the transport; an Intent that *is* a user action carries a Command.

19.1 Registry. `REGISTRY` becomes the single source for names, usage, args (typed: string|int|dir|
     ref|enum), group, description, examples — plus a runtime layer for app/plugin/user commands:
     `CommandSpec{name, source: builtin|app:<name>|plugin:<id>|user, args, description, when?}`.
     Palette, which-key, `mmux keys --list`, SKILL.md and `mmux commands [--json]` read it.
19.2 Coverage. A test enumerates every element-id prefix the click router handles and every
     `native_field_key`/Swift key intercept, and fails when one lacks a Command (allowlist only for
     pure text editing and pointer-position-dependent drags, each with a stated reason; drag-resize
     still maps to `resize`). Which-key items run their binding on click.
19.3 Apps run commands. Method `ui.commands.run {commands: string|[string], context?}` →
     `{ok, results[]}`; grant `ui.commands` (powerful; optional allowlist
     `ui.commands = ["split", "focus", "inspector"]` by command name). Target = the node with the UI
     (the Mac); §18 applies (`machine("mac").commands.run(…)`); the target checks the grant. Panels get
     `mmux.app.commands.run` through the bridge with the same grant. Never: `install-cli`,
     `exec-and-forget`, `apps consent` answers, `ui.commands` cannot approve its own grants.
19.4 Apps register commands. Manifest `[[commands]] name, title, description?, role, topic, args?,
     when?` (supersedes the unwired `[ui] commands`, which stays readable as an alias). Names are
     namespaced `<app>.<name>`; running one = a bus request to `role` `topic` with the parsed args;
     shown in palette/which-key/`mmux commands`, bindable (`map <key> "gh-prs.refresh"`). Plugins'
     `[[contributes.commands]]` are fetched and registered the same way (`<plugin>.<id>`).
19.5 JS (Boa; user choice 2026-12-08). Bindings `js "<snippet>"` or `js-file <path>` (path under the
     config dir only) and `[[keys.command]] type = "js"`. One warm Boa context per UI process
     (mmux-core), re-created on config reload. Global `mmux` = the SDK surface:
     `mmux.commands.run/list`, `mmux.machine(n)`/`mmux.machines(sel)` → `.request/.signal/
     .agents.*/.panes.*/.apps.*` (§18 rules, identity = the user, i.e. user-level authority on the
     user's own fleet as `mmux` CLI has), `mmux.notify`, `mmux.state()` (read-only focus/pane/
     workspace snapshot), `mmux.prompt(title)` (palette input), `await`/Promises supported.
     No fs, no process, no network beyond the SDK; 2 s CPU budget per run (configurable
     `[js] budget_ms`), cancel on Esc; errors → toast + log (no snippet text above trace).
     `mmux js "<snippet>"` / `mmux js -f file` runs the same runtime headless (Linux too).
     Size: Boa is already linked via herdr; the x86_64 musl binary must stay ≤ 35 MB (dist.sh --print-budget).

## 20. Scheduled jobs (`schedule` + `run`)

Docs: docs/apps.md §15. User ask 2026-12-09.

20.1 Manifest. `[roles.<r>]` has `service` XOR (`schedule` + `run`). `schedule = {cron, tz?, jitter?,
     catch_up = once|skip, overlap = skip|queue|kill, timeout?}`, `run = {exec, env?, limits?}`
     (`mmux_fleet::{Schedule, RunDecl, CatchUp, Overlap}`). Cron: `mmux_fleet::schedule` (5 fields,
     names, `@hourly…@yearly`, `@every <dur>` ≥ 1m; DOM+DOW both set = either). tz `local` | IANA
     (jiff; DST `compatible`: gap → later, fold → earlier). Jitter ≤ min period,
     `jitter_offset_ms(app, role, node)` = sha256 → u64 mod (max+1) s. Job roles may not use
     `serve on queue kv streams exposes`. Errors carry `roles.<r>.schedule.<key>`.
20.2 Consent. `ConsentPlan.schedules[] {role, text, detail, nodes}` (`consent::schedule_words`,
     `place_words`): text `every day at 03:00 local on machines labelled devbox (3 now)`. Model
     `ConsentView.schedules[]` → Swift rows `sheet.consent.schedule:<role>`; CLI prints them.
20.3 Daemon. `mmuxd::apps::jobs::Jobs` (`Apps.jobs`): reconcile `ensure`s job roles instead of
     the supervisor; new version → `stop` (state kept), left placement / `app.stop` / rm →
     `remove` (slot resets). State `<state>/apps/<app>/jobs/<role>.json` (tmp + rename).
     One loop: ≤ 30 s or next fire; due slots in (last_slot, now − jitter]; >1 due, > 90 s late or
     wall−mono jump > 60 s → `catch_up`. Runs via `supervisor::spawn_contained` (same env/sandbox),
     own process group; timeout → SIGTERM group, SIGKILL after grace; group SIGKILLed after the
     leader exits. Shutdown/handoff: runs end `interrupted`, schedules stay.
20.3a State file `<state>/apps/<app>/jobs/<role>.json` (serde, all fields default):
     `{cron, tz, last_slot_ms?, tick_ms, last?: JobRun, last_skip?: JobRun, runs, queued, removed_ms?}`.
     Fresh (no file, `removed_ms` set, or cron/tz differ) → `last_slot_ms = now` (nothing caught up);
     else resumed: slots after `last_slot_ms` are due (first late look after load words the reason
     "mmuxd was not running (last checked … before)"). `tick_ms` persisted ≤ every 10 min.
     Upgrade / handoff (execv) / restart: `shutdown_all` ends runs (`interrupted`), keeps files; the
     next daemon resumes them. rollout / rollback (new bundle version): `stop` + `ensure` (state
     carried; same cron/tz → resumes). Placement leaves this node, `app.stop`, `apps rm` → `remove`
     (`removed_ms` set; a later placement starts from then). Placement moves = remove here + fresh there.
20.3b Run history + output (user decision 2026-12-09). `mmuxd::apps::jobruns`:
     `<app>/jobs/<role>.runs.jsonl` (JobRun per line, runs and skips; append, rotate newest 500 /
     1 MB via tmp + rename), `<app>/jobs/<role>/runs/<run-id>.log` (`<t_ms> out|err|sup <text>`;
     cap 1 MB per run = head 512 KB + `… N bytes dropped …` + tail 512 KB; newest 50 / 20 MB per
     job). 0600 / 0700. Redaction: `Secrets::handed()` values per app → `***` in stored + live job
     output (≥ 4 bytes). Kept across restart / upgrade / rollback; `bundle.remove{app}` (rm) →
     `Jobs::purge` deletes `<app>/jobs/`. `Retention` fixed for now (configurable later).
20.4 Wire. `InstanceState::Scheduled`; `InstanceStatus.job: Option<Box<JobStatus>>` (`{cron, tz, text,
     next_ms, jitter_ms, queued, last, last_skip, runs}`); `JobRun{id, slot_ms, started_ms,
     finished_ms, duration_ms, exit, signal?, result: running|ok|failed|timeout|killed|interrupted|skipped,
     trigger: scheduled|caught_up|manual|queued, reason, role, node, version, log?, log_bytes,
     truncated}`. `app.job_runs {app, role?, limit}` → `{runs}` (topic `mmux.app.job_runs`);
     `app.logs {…, run: id|last}` → the stored output + `run` record. Method `app.run {app, role}` →
     `AppRunResult{node, outcome: started|skipped|queued|restarted, run, reason}`; bus topic
     `mmux.app.run` (controlsink). `app.status`/`app.logs` include jobs. Install / health treat
     `scheduled` as up.
20.5 CLI. `mmux apps jobs [app] [--node N] [--json]` (`status::format_jobs_at`), `mmux apps run
     <app>.<role> [--on N]` (`Controller::run_job`; ctl verb `apps.run`), `apps jobs <app>
     --history [--role R] [--on N] [-n 20] [--json]` (`Controller::job_history`,
     `format_history_at`; ctl `apps.jobs.history`), `apps jobs <app>.<role> --log [id|last]`
     (`Controller::job_run_log`, `format_run_log`; ctl `apps.jobs.log`), `apps new --template job`.
20.6 Proof. Clock seam `jobs::Clock` (`SystemClock`, `FakeClock{advance, advance_to, suspend}`),
     `FakeFleet::fake_clock`, `Jobs::looks()` for condition waits. Tests: mmux-fleet
     `schedule` unit + `tests/{manifest,schedule}.rs`; mmuxd `apps::jobs::tests`; fakefleet
     `tests/schedules.rs`; fleetctl `tests/jobs_table.rs`; model `tests/apps.rs`
     (`consent_sheet_shows_schedules…`); ui-test state `apps-consent-schedule`.

## 21. Fleet blobs (`blob.*`, `mmux.blob.*`, `blobs.*`)

User docs: docs/apps.md §16. Code: `crates/mmux-appstate/src/blobs.rs` (CAS),
`crates/mmuxd/src/apps/blobs.rs` (daemon), SDKs `crates/mmux-app-sdk/src/blobs.rs`,
`sdk/app-ts` `app.blobs`; CLI `crates/mmux-cli/src/blobs.rs`; panel URLs
`crates/mmux-ffi/src/apps.rs` `mmux_app_panel_blob` + `WebPanel.swift` `AppSchemeHandler`.

1. **Id**: `sha256-<64 lowercase hex>` of the bytes, everywhere (wire, URLs, CLI). Anything else
   is `InvalidParams`.
2. **Store** (per machine, `<data_dir>/blobs/`): files `sha256/<hex[0..2]>/<hex>` (0600, dirs
   0700), written to `tmp/` then renamed after the hash matched; refs in `refs.redb` table
   `blob_refs`, key `"<app>/<hex>"` → `BlobRef{id, size, type, name, labels, created_ms,
   touched_ms, origin, cached}`. A file is deleted when no ref names it.
3. **Manifest**: grant `blobs` (not powerful); optional `[blobs] quota_mb` (1..=2^20, default 256),
   `ttl` (1m..=365d, default 7d); strict keys; `[blobs]` needs a role with the grant. Host
   `[apps]` ceilings: `blob_max_bytes` (2 GiB), `blob_quota_ceiling_mb` (10240),
   `blob_ttl_ceiling_ms` (30 d), `blob_gc_ms` (600000). `ConsentPlan.blobs` = the plain-words line.
4. **App socket** (grant `blobs`, this app's refs only): `blob.put{type?, name?}` → `{upload,
   path}` (one-shot socket: bytes to EOF, then one JSON line `{ok: ref}` | `{error}`);
   `blob.get{id, offset?, len?, from?}` → `{path, id, size, type, name, offset, len}` (one-shot
   socket serves the range; fetched first if not here); `blob.stat{id}`, `blob.where{id}` →
   `{id, holders, unreachable}`, `blob.pin{id, label?="pinned"}`, `blob.unpin{id, label?}`,
   `blob.list{label?, after?, limit?}` → `{blobs, used, quota, ttl_ms, max_bytes}`. Services may
   not send `mmux.blob.*` topics (`InvalidParams`).
5. **Between daemons** (signed app bus requests, `to` = the holder's node, built-in talk allow
   between nodes with a role of the app or the control node): `mmux.blob.stat{id}` →
   `{id, size, type, name, origin, pinned, cached}`; `mmux.blob.read{id, offset, len ≤ CHUNK}` →
   `{bytes}`; `mmux.blob.verify{id}` (holder re-hashes, drops a bad copy). The holder accepts only
   a message signed by a roster node that is the control node or holds the `blobs` grant for
   `msg.app`. CHUNK = 192 KiB, 4 reads in flight.
6. **Holder discovery**: no index. `stat` fan-out to the hint (`from`), the app's placement nodes
   and the control node; holders tried in that order; the fetched bytes must hash to the id
   before they are kept (as `cached`, `origin` = holder) or served. Per-id lock: one fetch per
   blob per machine.
7. **Control socket** (user / Mac only; the app must hold `blobs` somewhere): `blobs.ls`,
   `blobs.stat`, `blobs.where`, `blobs.pin`, `blobs.unpin`, `blobs.gc`, `blobs.read{app, id,
   offset, len ≤ CHUNK, from?}` → `{id, size, type, name, offset, bytes}`, `blobs.put.begin{app,
   type?, name?}` → `{upload}`, `blobs.put.chunk{upload, bytes}`, `blobs.put.end{upload}` → ref.
8. **Panel**: `mmux-app://<app>/_blob/<id>` → `mmux_app_panel_blob(app, id, start, end, …)` →
   `blobs.read` on the Mac's daemon as the panel's own app; 200 (≤ 64 MB) or 206 with
   `Content-Range` (≤ 8 MB per request), `Accept-Ranges: bytes`; fixture mode serves the file in
   the app's `blobs` dir that hashes to the id. ctl: `apps file <app> _blob/<id> [bytes=a-b]`.
9. **GC**: every `blob_gc_ms`, unpinned refs older than the app's ttl since `touched_ms` (put, get,
   read, pin) are dropped, then unreferenced files and stale temp files. `apps rm` purges the app.
10. **Errors**: `NotFound` (no holder), `PermissionDenied` `grant_missing` / `denied`,
    `InvalidParams` `quota` / `too_large`, `verify_failed` (every copy bad; CLI exit 8).

