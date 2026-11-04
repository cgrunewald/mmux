# Contracts: mmux relay + bus

Read all of this before you start a bead. It defines the seams between beads. If
a seam here is wrong, do not work around it: `bd note <id> "..."` and say so in
your report. The human-readable spec is `docs/relay.html`; this file wins on
conflicts.

## What we build

The Mac (the mmux app, or a headless `mmux relay`) already holds a connection to
every machine's `mmuxd`, always dialed **from the Mac out**. We add:

1. **Bus**: processes, hooks and plugins on any node publish signals
   (fire-and-forget) and requests (one reply) on dotted topics. Nodes never talk
   to each other: the Mac relay receives every message, checks the edge policy,
   and delivers it to the target daemon(s). The Mac's own local `mmuxd` is a
   node like any other (alias `mac` in policy).
2. **Durable delivery** (opt-in): the origin daemon keeps a durable message in
   its own queue until the relay acks it (TTL, default 1 h).
3. **Hooks**: tiny scripts installed on a node (`hook.toml`) that run per
   matching message; JSON on stdin, reply on stdout.
4. **Plugin bus**: existing process plugins subscribe (`signal:<pattern>`
   activation), serve requests, and publish (`bus.publish` permission).
5. **Bridges** (reverse port forward + splice): node A listens on its own
   `127.0.0.1:<p>`; each accepted TCP connection becomes a PORTFWD channel up to
   the Mac, which splices it to a PORTFWD channel to `127.0.0.1:<q>` on node B.
6. **Push**: the Mac installs hook/plugin bundles onto hosts listed in
   `relay.toml` `[push]`, idempotently (sha256), on every (re)connect.
7. **Policy**: deny by default; `~/.config/mmux/relay.toml` allow rules;
   `mmux relay allow|deny|list`, `mmux bridge add|rm|list`, `mmux push`.
8. **UI**: a Relay inspector tab (nodes, bridges, live feed, rules, config
   error), a status-bar item, and toasts for denials with the exact allow
   command.

Invariants (every bead):

- **Outbound only.** Nothing on the Mac listens on a network interface. Remote
  listeners bind `127.0.0.1` on the remote only. Every Mac↔node byte rides the
  connection the Mac opened.
- **The relay is authoritative for `from`.** A message's `from` is the node
  name of the connection it arrived on; whatever the origin claimed is
  overwritten.
- **Deny by default.** No rule, no delivery. Self-delivery (`from == to`) of
  topics needs no rule.

| Production | Local stand-in for tests |
| --- | --- |
| mmuxd on each host over ssh/QUIC | in-process mmuxd on a temp unix socket (`crates/mmuxd/tests/common`, `LocalConnector`) |
| the Mac app's relay (`mmux-ffi`) | `mmux_relay::Relay` with `StaticNodes` in tests; `mmux relay` headless |
| app UI | `mmux app --offscreen` fixture + `scripts/vm-run.sh` (VM only) |

## Layout and ownership

```
Cargo.toml, crates/*/Cargo.toml, Cargo.lock   orchestrator only (ask in a bead note)
harness/, docs/relay.html, docs/design.html    orchestrator only
crates/mmux-proto/src/relay.rs                 01-interfaces (then frozen; changes via orchestrator)
crates/mmux-proto/src/{methods,events,error,handshake,lib}.rs   01 adds registrations only
crates/mmuxd/src/bus.rs, buscli.rs             02-skeleton, then 03-bus-daemon
crates/mmuxd/src/busqueue.rs                   04-durable
crates/mmuxd/src/hooks.rs                      05-hooks
crates/mmuxd/src/rport.rs                      06-rport
crates/mmuxd/src/busplugins.rs, crates/mmux-plugin-host/, crates/mmux-plugin-sdk/, sdk/ts/   07-plugin-bus
crates/mmuxd/src/{daemon,server,main,lib,cli}.rs   01 adds dispatch/wiring lines only; afterwards orchestrator
crates/mmux-relay/src/policy.rs                08-policy
crates/mmux-relay/src/router.rs                02-skeleton, then 09-router
crates/mmux-relay/src/bridge.rs                11-bridges
crates/mmux-relay/src/push.rs                  12-push
crates/mmux-relay/src/{lib,nodes,feed}.rs      01-interfaces (types); orchestrator after
crates/mmux-core/src/conn/chanstream.rs        10-chanstream
crates/mmux-cli/src/relay.rs                   13-headless
crates/mmux-model/src/relay.rs                 14-app-model
crates/mmux-ffi/src/relay.rs, crates/mmux-ffi/fixtures/relay*.json   15-ffi
app/Sources/MmuxUI/RelayView.swift, app/Tests/approved/relay*.png   16-swift-ui
tests: each bead owns the test files it names (crates/<c>/tests/<bead>.rs)
```

01 adds `mod` lines, enum variants, dispatch arms and struct fields in shared
files (`daemon.rs`, `store.rs`, `view.rs`, `core.rs`, `InspectorBodies.swift`,
CLI `main.rs`). After 01, a bead that needs another line in a shared file asks
the orchestrator (bead note + report); a one-line exception is allowed if named
in the report.

## Conventions

- `source harness/env.sh` first in every shell.
- Build/test: `cargo test -p <crate>` (add `--test <file>` while iterating);
  whole workspace `cargo test --workspace`. Lint: `cargo clippy -p <crate>
  --all-targets -- -D warnings`. Format: `cargo fmt -p <crate>` (rustfmt.toml
  at the root if present).
- Many workers share `target/`. Cargo blocks on the build lock; that is
  normal. Never `cargo clean`. Never delete `target/`.
- **Nothing GUI runs on the host.** Every app/ctl/screenshot run goes through
  `scripts/vm-run.sh '<cmd>'` (macOS VM, one run at a time; it waits for the
  lock). Build the app on the host first with `scripts/build-app.sh`.
- Tests prove behavior that matters (ACL denials, dedupe, TTL, flow control,
  reconnect, timeouts), not getters. Hand-written fakes, no mocking libraries.
  Use real in-process daemons (`crates/mmuxd/tests/common`) for anything that
  crosses the wire.
- No copyleft code (see THIRD_PARTY.md). No new dependencies: ask.
- Do not commit, push, add dependencies, or run commands that rewrite shared
  manifests.
- Never put secrets, tokens, or personal data in code, tests, logs, or beads.
  Bus `data` is user data: never log it above `trace`.
- Style: the codebase uses dense `//!` module docs with a diagram and design
  references (`docs/relay.html §N`). Match it.

## Wire protocol (mmux-proto) — code in `crates/mmux-proto/src/relay.rs`

`caps::RELAY = "relay"` in `handshake.rs`; mmuxd advertises it.
New `ErrorCode` variants: `RelayDown` (no relay attached and the message is not
durable), `Timeout` (request reply did not arrive in time). `PermissionDenied`
is the ACL denial; `NotFound` with message `no handler for <topic>` is a
request nobody serves; `Busy` is a full hook queue or rate limit.

### Limits (consts in relay.rs)

```
MAX_BUS_DATA      = 256 * 1024   // msgpack-encoded data bytes
MAX_TOPIC_LEN     = 128          // 1..=8 segments of [a-z0-9_-]{1,32}, joined by '.'
MAX_HOPS          = 4            // relay drops messages with hops > MAX_HOPS
DEFAULT_TTL_MS    = 3_600_000    // durable messages
DEFAULT_REQUEST_TIMEOUT_MS = 30_000
SIGNAL_TTL_MS     = 30_000       // non-durable signals: give up after this
MAX_BUNDLE_BYTES  = 768 * 1024   // hook.install payload (sum of file bytes)
SEEN_IDS          = 4096         // receiver dedupe window (ids)
PUBLISH_RATE      = 50/s, burst 200, per daemon connection
```

### Topics and patterns

`pub fn topic_valid(t: &str) -> bool` and
`pub fn topic_matches(pattern: &str, topic: &str) -> bool`, implemented and
tested in 01. Pattern segments are literal, `*` (exactly one segment), or a
final `**` (one or more remaining segments). `deploy.*` matches `deploy.done`,
not `deploy.a.b`; `deploy.**` matches both; `*` matches any one-segment topic.
`pub fn pattern_specificity(p: &str) -> (u32, u32)` = (literal segments,
total segments): higher wins when several request handlers match.

### Types

```rust
#[serde(rename_all = "snake_case")]
pub enum BusKind { #[default] Signal, Request }

pub struct BusMsg {
    pub id: String,          // ULID string, minted by the origin daemon
    pub topic: String,
    pub kind: BusKind,
    pub from: String,        // relay overwrites with the arrival node's name
    pub to: Option<String>,  // None = broadcast (signals only); requests need Some
    pub data: Value,         // msgpack value; JSON-compatible
    pub durable: bool,       // signals only
    pub ttl_ms: u64,         // 0 → default (DEFAULT_TTL_MS durable, SIGNAL_TTL_MS else, request timeout for requests)
    pub sent_ms: u64,        // unix ms at origin
    pub hops: u8,            // relay increments on each delivery
}

pub struct BusPublishParams { pub topic, pub kind: BusKind, pub to: Option<String>, pub data: Value,
                              pub durable: bool, pub ttl_ms: u64, pub timeout_ms: u64 /* requests; 0 → default */ }
pub struct BusPublishResult { pub id: String, pub queued: bool, pub reply: Option<Value> }
pub struct BusDeliverParams { pub msg: BusMsg }
pub struct BusDeliverResult { pub handlers: u32, pub duplicate: bool, pub reply: Option<Value> }
pub struct BusReplyParams { pub id: String, pub ok: Option<Value>, pub err: Option<RpcError> }
pub struct BusAckParams { pub ids: Vec<String> }
pub struct BusListenParams { pub patterns: Vec<String> }   // replaces this connection's set; [] = stop
pub struct RelayAttachParams { pub relay: String /* relay's own name, e.g. "mac" */, pub node: String /* this daemon's node name as the relay knows it */ }
pub struct RelayAttachResult { pub queued: u32 }
pub struct RelayListenParams { pub id: String, pub port: u16 /* 0 = any free */ }
pub struct RelayListenResult { pub port: u16 }
pub struct RelayUnlistenParams { pub id: String }
pub struct BundleFile { pub path: String /* relative, no '..', no leading '/' */, pub mode: u32, #[serde(with="serde_bytes")] pub bytes: Vec<u8> }
#[serde(rename_all = "snake_case")] pub enum BundleKind { #[default] Hook, Plugin }
pub struct HookInstallParams { pub name: String, pub kind: BundleKind, pub sha256: String, pub files: Vec<BundleFile> }
pub struct HookInfo { pub name: String, pub kind: BundleKind, pub sha256: String, pub on: Vec<String>, pub serve: Vec<String> }
pub struct HookListResult { pub hooks: Vec<HookInfo> }
pub struct HookRemoveParams { pub name: String }
pub fn bundle_sha256(files: &[BundleFile]) -> String   // hex; sort by path; for each: path \0 mode(dec) \0 len(dec) \0 bytes
// events
pub struct RelayAccepted { pub listener: String, pub channel: ChannelId, pub port: u16 }
pub struct RelayDetached { pub by: String }
```

All structs `#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]`
and `#[serde(default)]`, like the rest of mmux-proto.

### Methods (client → daemon) registered in `methods!`

| Method | Params → Result | Who calls | Semantics |
| --- | --- | --- | --- |
| `bus.publish` | BusPublishParams → BusPublishResult | local processes, hooks, plugins | Validate topic/size/rate. Mint id, `sent_ms`, `from` = own node name (or `""` before attach). `to == own node` → deliver locally only. Else if a relay is attached → emit `bus.outbound` to it; signals return at once (`queued:false`); requests wait for `bus.reply` up to `timeout_ms` (→ `Timeout`). No relay: durable → queue, `queued:true`; else `RelayDown`. |
| `bus.deliver` | BusDeliverParams → BusDeliverResult | the relay | Dedupe by id (SEEN_IDS). Signal: fan out to every matching sink + listener; `handlers` = count; returns once dispatched (not after hooks finish). Request: pick the single most specific serving sink; await its reply (up to ttl/timeout); none → `NotFound`. |
| `bus.reply` | BusReplyParams → Empty | the relay | Completes the waiting `bus.publish` request with ok/err. Unknown id → Ok (late). |
| `bus.ack` | BusAckParams → Empty | the relay | Durable ids delivered or terminally refused: drop from queue. |
| `bus.listen` | BusListenParams → Empty | `mmux listen`, tests | This connection receives `bus.inbound` events for matching delivered messages. |
| `relay.attach` | RelayAttachParams → RelayAttachResult | the relay | This connection becomes the daemon's relay (last wins; the old one gets `relay.detached`). Stores node name. Then emits `bus.outbound` for every queued durable message. Redelivers unacked durable messages every 30 s while attached. |
| `relay.listen` | RelayListenParams → RelayListenResult | the relay (else `PermissionDenied`) | Bind `127.0.0.1:port`. Idempotent per id (same port → same result). Listeners die with the relay connection. |
| `relay.unlisten` | RelayUnlistenParams → Empty | the relay | Close the listener (open channels keep running). |
| `hook.list` | Empty → HookListResult | the relay (push) | Installed bundles. |
| `hook.install` | HookInstallParams → HookInfo | the relay (push) | Verify `bundle_sha256` and MAX_BUNDLE_BYTES, reject unsafe paths, write atomically to `<data_dir>/hooks/<name>/` or `<data_dir>/plugins/<name>/` (+ register/reload with the plugin host), record sha. Same sha → no-op. |
| `hook.remove` | HookRemoveParams → Empty | the relay | Remove the bundle (and disable the plugin). |

### Events (daemon → client)

| Topic | Data | Sent to |
| --- | --- | --- |
| `bus.outbound` | BusMsg | the attached relay connection only, regardless of `host.subscribe` |
| `bus.inbound` | BusMsg | connections whose `bus.listen` patterns match |
| `relay.accepted` | RelayAccepted | the relay connection; the channel is already open daemon-side |
| `relay.detached` | RelayDetached | the replaced relay connection |

### Bridge channels

A `relay.accepted` channel is a PORTFWD channel (frame kind 7) allocated by
the daemon on the relay connection. Flow control is exactly
`resource.portfwd.open`'s: the client may send `PORTFWD_WINDOW` (512 KiB) at
once and then per the daemon's CREDIT; the daemon sends only against the
client's CREDIT (the client grants its window when it opens the channel, as
`Client::open_channel` does). Either side's CLOSE ends the TCP connection.

## Mac-side relay (crate `mmux-relay`)

```rust
// nodes.rs (01)
pub trait Nodes: Send + Sync + 'static {
    fn get(&self, name: &str) -> Option<HostConn>;
    fn names(&self) -> Vec<String>;
    fn local(&self) -> Option<String>;              // the Mac's own node; policy alias "mac"
    fn changed(&self) -> tokio::sync::watch::Receiver<u64>; // bumps when the set changes
}
pub struct StaticNodes { .. }  // test/headless impl: insert(name, HostConn), remove(name), set_local(name)

// feed.rs (01): what the relay reports
pub enum RelayEvent {
    Routed { id: String, topic: String, kind: BusKind, from: String, to: String, ok: bool, ms: u32, error: Option<String> },
    Denied { id: String, from: String, to: String, what: String /* "topic:deploy.done" | "port:5432" */, allow_hint: String /* `mmux relay allow 'atlas -> forge topic:deploy.done'` */ },
    NodeAttached { node: String, queued: u32 },
    NodeDetached { node: String },
    BridgeUp { id: String }, BridgeDown { id: String, reason: String },
    Pushed { node: String, name: String, sha256: String }, PushFailed { node: String, name: String, error: String },
    ConfigLoaded { rules: usize, bridges: usize }, ConfigError { message: String },
}
pub struct RelayState { pub nodes: Vec<NodeState>, pub bridges: Vec<BridgeState>, pub feed: Vec<FeedEntry>, pub rules: Vec<String>, pub config_error: Option<String> }
pub struct NodeState { pub name: String, pub attached: bool, pub queued: u32, pub local: bool }
pub struct BridgeState { pub id: String, pub from: String /* "atlas:5432" */, pub to: String, pub up: bool, pub active: u32, pub total: u64, pub bytes_up: u64, pub bytes_down: u64, pub error: Option<String> }
pub struct FeedEntry { pub t_ms: u64, pub event: RelayEvent }   // ring of the last FEED_LEN = 200
// all derive Debug, Clone, PartialEq, Serialize, Deserialize (serde tag = "type", snake_case for the enum)

// policy.rs (08)
pub struct RelayConfig { pub allow: Vec<Rule>, pub bridges: Vec<BridgeSpec>, pub push: BTreeMap<String, Vec<PathBuf>> , pub source: String }
pub struct Rule { pub src: NodePat, pub dst: NodePat, pub caps: Vec<Cap>, pub text: String }
pub enum NodePat { Any, Name(String) }    // "mac" resolves via Nodes::local()
pub enum Cap { Topic(String /*pattern*/), Port(Option<u16> /* None = any */) }
pub struct BridgeSpec { pub id: String, pub from_node: String, pub from_port: u16, pub to_node: String, pub to_port: u16 }
pub struct Policy { .. }
impl Policy {
    pub fn new(cfg: &RelayConfig, local: Option<&str>) -> Policy;
    pub fn allows_topic(&self, from: &str, to: &str, topic: &str) -> bool;  // from == to → true
    pub fn allows_port(&self, from: &str, to: &str, port: u16) -> bool;
    pub fn allow_hint_topic(from: &str, to: &str, topic: &str) -> String;
    pub fn allow_hint_port(from: &str, to: &str, port: u16) -> String;
}
pub fn parse(text: &str) -> Result<RelayConfig, PolicyError>;     // PolicyError { line: usize, message: String }
pub fn default_path() -> PathBuf;                                  // $MMUX_RELAY_CONFIG or $XDG_CONFIG_HOME/mmux/relay.toml or ~/.config/mmux/relay.toml
pub fn load(path: &Path) -> Result<RelayConfig, PolicyError>;      // missing file → empty config (deny all)
pub fn edit_allow(path: &Path, rule: &str, add: bool) -> Result<bool, PolicyError>;   // preserve comments (toml_edit); true = changed
pub fn edit_bridge(path: &Path, spec: Option<&BridgeSpec>, remove_id: Option<&str>) -> Result<bool, PolicyError>;

// router.rs (02 → 09): the public face
pub struct Relay { .. }   // Clone
impl Relay {
    pub fn start(nodes: Arc<dyn Nodes>, cfg: RelayConfig, name: &str) -> Relay;
    pub fn set_config(&self, cfg: RelayConfig);
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<RelayEvent>;
    pub fn state(&self) -> RelayState;
    pub fn kill_bridge(&self, id: &str);   // closes active conns; the bridge stays configured but down until set_config/restart
    pub async fn stop(&self);
}

// bridge.rs (11), push.rs (12): internal, driven by the router
pub(crate) struct Bridges { .. }   // fn new(nodes, policy, events_tx), fn configure(&[BridgeSpec]), fn on_accepted(node, RelayAccepted), fn on_node_attached(node), fn on_node_detached(node), fn kill(id), fn state() -> Vec<BridgeState>
pub(crate) struct Push { .. }      // fn new(events_tx), async fn sync(node: &str, conn: &HostConn, bundles: &[PathBuf])
pub fn read_bundle(dir: &Path) -> Result<(String /*name*/, BundleKind, Vec<BundleFile>), String>  // push.rs; name from hook.toml/plugin.toml
```

Routing rules (router):

1. On each node's (re)connect: `relay.attach{relay: name, node}`; then pump
   that connection's events. On disconnect: `NodeDetached`.
2. `bus.outbound` from node F: set `msg.from = F`, `hops += 1` (drop if
   > MAX_HOPS); targets = `[to]` or, for a broadcast signal, every attached
   node except F whose edge allows it (F itself is included only via
   explicit `to`). For each target: `Policy::allows_topic` else `Denied`
   (requests: `bus.reply{err: PermissionDenied}` to F). Deliver with
   `bus.deliver`; requests: forward the result as `bus.reply` to F. Durable:
   `bus.ack{[id]}` to F only after every allowed target accepted (or the TTL
   passed / the target refused terminally). A target node that is not
   connected: requests fail fast `RelayDown`; durable signals stay unacked
   (the origin redelivers); plain signals are dropped with `Routed{ok:false}`.
3. Each delivery emits `Routed` (or `Denied`). `ms` = relay-measured latency.
4. In-flight dedupe: the same id is not routed twice concurrently.

## App (mmux-model / mmux-ffi / Swift)

- `mmux-model/src/relay.rs` (14) owns `RelaySnapshot` (a serde mirror of
  `RelayState`, defined in mmux-model because mmux-model cannot depend on
  mmux-relay; field names identical so `serde_json` converts), `RelayView`,
  and the store logic. 01 adds:
  - `Intent::Relay { snapshot: RelaySnapshot }` and
    `Intent::RelayEvent { event: serde_json::Value }` (a `RelayEvent` as JSON; the
    model decides toasts).
  - `Effect::RelayKillBridge { id: String }` and `Effect::RelayOpenConfig`.
  - `InspectorContentView::Relay(RelayView)`; inspector tab kind `"relay"`,
    uri `"relay:"`, host = the local host.
  - `StatusView.relay: Option<String>` (e.g. `⇄ 2 bridges · 14 msgs`; None when
    the relay has no rules, bridges or traffic).
  - Commands `relay open` (palette title "Relay: open"), `relay kill-bridge <id>`,
    `relay config` (opens relay.toml).
- `mmux-ffi/src/relay.rs` (15): run `Relay` inside the app with a `Nodes`
  impl over the live hosts, watch `relay.toml` (same polling as
  `config_watch.rs`), feed `Intent::Relay`/`Intent::RelayEvent`, execute the
  effects. Fixture mode: `fixtures/relay.json` drives a scripted snapshot for UI
  tests.
- Swift (16): `RelayView.swift` draws `InspectorContentView.relay`, one `case`
  in `InspectorBodies.swift` (added by 01), status item in `StatusBarView` (01
  adds the field read; 16 draws).

## CLI

On any node (talks to `$MMUXD_SOCKET`; argv[0] `mmux` / `mmuxd`; dispatch added
by 01 in `crates/mmuxd/src/main.rs` and `crates/mmux-cli/src/main.rs`):

```
mmux signal <topic> [<json> | -] [--to NODE] [--durable] [--ttl 10m] [--wait [--timeout 30s]]
    exit 0 ok; prints the reply JSON with --wait; exit 3 denied, 4 relay down, 5 timeout, 6 no handler, 2 usage
mmux listen <pattern>... [--once] [--json]     # JSON lines: {"id","topic","from","kind","data"}
```

On the Mac (13, `crates/mmux-cli/src/relay.rs`):

```
mmux relay [run] [--hosts a,b] [--config PATH]   # headless relay (foreground), connects via the app's config.toml hosts
mmux relay allow '<rule>' | deny '<rule>' | list | check <from> <to> <topic|port:N>
mmux bridge add <from-node>:<port> <to-node>:<port> [--id ID] | rm <id> | list
mmux push <dir> --hosts a,b      # adds to [push] and, if a relay runs, it syncs on next connect
```

## relay.toml

```toml
allow = [
  "forge -> atlas topic:deploy.**",
  "atlas -> forge port:5432",
  "* -> mac topic:notify.*",
]

[[bridge]]
id = "pg"              # optional; default "<from>-<to>" e.g. "atlas-5432-forge-5432"
from = "atlas:5432"    # listen on atlas 127.0.0.1:5432
to = "forge:5432"      # connect to forge 127.0.0.1:5432

[push]
atlas = ["~/mmux-hooks/db"]   # each dir holds hook.toml or plugin.toml
```

Rule grammar: `<src> -> <dst> <cap>[, <cap>...]`; `src`/`dst` = node name,
`mac`, or `*`; cap = `topic:<pattern>` | `port:<n>` | `port:*`. A bridge needs
`<from> -> <to> port:<to_port>`. Any error rejects the whole file (the previous
config stays active; `ConfigError` is reported).

## hook.toml

```toml
name = "notify"
on = ["deploy.**"]        # signal patterns this hook runs for
serve = []                # request patterns this hook answers (stdout = reply)
run = ["./notify.sh"]     # bundle-relative argv[0] allowed
timeout_ms = 10000        # ≤ 60000
```

Run: cwd = the bundle dir; env `MMUX_BUS_ID`, `MMUX_BUS_TOPIC`,
`MMUX_BUS_FROM`, `MMUX_BUS_KIND`, `MMUX_NODE`, `MMUXD_SOCKET`, `PATH` with the
daemon's dir first (so `mmux signal` works); stdin = `data` as JSON; stdout ≤
256 KiB → reply (JSON if it parses, else a string); exit ≠ 0 → error with the
last 2 KiB of stderr. Timeout kills the process group. ≤ 4 concurrent runs per
hook, ≤ 64 queued, then `Busy`.

## Daemon-side seams (mmuxd)

```rust
// bus.rs (02 → 03)
pub struct Bus { .. }
impl Bus {
    pub fn new(state_dir: &Path) -> Arc<Bus>;
    pub fn set_sinks(&self, source: &str, sinks: Vec<Arc<dyn BusSink>>); // replaces every sink from `source` ("hooks", "plugins"); order kept
    pub async fn call(self: &Arc<Self>, daemon: &Arc<Daemon>, conn: &Arc<ConnCtx>, call: Call) -> Result<Value, RpcError>; // bus.* + relay.attach
    pub fn conn_gone(&self, conn_id: u64);
    pub fn node(&self) -> String;
    pub fn relay_conn(&self) -> Option<u64>;
}
#[async_trait] pub trait BusSink: Send + Sync {
    fn name(&self) -> String;
    fn on(&self) -> Vec<String>;      // signal patterns
    fn serve(&self) -> Vec<String>;   // request patterns
    async fn signal(&self, msg: &BusMsg);
    async fn request(&self, msg: &BusMsg) -> Result<Value, RpcError>;
}
// busqueue.rs (04)
pub struct BusQueue { .. }  // open(dir) -> io::Result<BusQueue>; push(&BusMsg) -> io::Result<()>; ack(&[String]); pending(now_ms) -> Vec<BusMsg> (expired dropped); len() -> usize
// hooks.rs (05)
pub struct Hooks { .. }     // load(data_dir) -> Arc<Hooks>; sinks() -> Vec<Arc<dyn BusSink>>; call(call) for hook.*; reload()
// rport.rs (06)
pub struct RPorts { .. }    // new() -> Arc<RPorts>; async listen(daemon, conn, params) -> Result<RelayListenResult, RpcError>; unlisten(id); conn_gone(conn_id)
// busplugins.rs (07)
pub fn plugin_sinks(host: &PluginHost) -> Vec<Arc<dyn BusSink>>;
```

`Daemon` gets fields `pub bus: Arc<Bus>`, `pub hooks: Arc<Hooks>`, `pub rports:
Arc<RPorts>` (01). Hook bundles live in `<data_dir>/hooks/`, plugins in the
existing plugins dir.

## Local machine rules

- GUI/app/ctl/screenshots: VM only (`scripts/vm-run.sh`). herdr crashed when
  app tests ran on the host.
- Disk: `target/` is large; do not create extra target dirs
  (`CARGO_TARGET_DIR`), do not copy the repo.
- Use `rg` for search.
- Linux cross builds (only if a bead says so): `mise exec zig@0.16.0 -- cargo
  zigbuild --target aarch64-unknown-linux-musl`.
- Do not touch `~/.config/mmux/` on the host in tests; use temp dirs and
  `MMUX_RELAY_CONFIG` / `XDG_CONFIG_HOME`.

## Changes since the plan (read these)

From 01-interfaces (mr-a4s):
- The old daemon broadcast field `Daemon.bus` is now `Daemon.events`; `Daemon.bus` is `Arc<bus::Bus>`.
- `bundle_sha256` uses a self-contained SHA-256 in `mmux-proto/src/relay.rs` (mmux-proto has no sha2).
- `Hooks::call(&self, daemon, call)` also takes the daemon (to refresh bus sinks after install).
- `BusQueue::{push, ack, pending}` take `&mut self`.
- `StaticNodes::set_local(&str)` (`""` = none). `mmux_cli relay::run(&args[1..])`: first arg is the verb (`relay|bridge|push`).
- Extras: `pattern_valid`, `BusMsg::effective_ttl_ms`, `PUBLISH_BURST`, `Bus::sinks()`, `RelayModel::is_empty`.
- `relay.unlisten` from a non-relay connection → PermissionDenied.
- Model hooks: `Intent::Relay`/`RelayEvent` handled in `reduce`; relay tab body from `inspector_content` when kind = `relay`; `Command::Relay` in command.rs; palette "Relay: open", "Relay: edit relay.toml". ffi: `relay::start` in core.rs live startup; effects routed to `relay::kill_bridge`/`relay::open_config`. Swift: `"relay"` case in CoreAdapter.swift and InspectorView.swift; `layoutRelay` in InspectorBodies.swift; `RelayView.swift` is an AppKit drawer; `status.relay` is read in `Model.swift` (the generated MmuxCore framework has no relay field).
- `insp.relay.*` element ids are NOT registered in element.rs yet (14 asks the orchestrator).
- `cargo clippy --workspace --all-targets -- -D warnings` is clean as of f75b4c1: keep it clean.
- Known flake: mmuxd `review2::plugin_pane_write_and_attach_stream` can time out under heavy parallel builds; rerun alone before blaming your change.
