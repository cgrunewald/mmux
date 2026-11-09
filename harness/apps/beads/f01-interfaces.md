# interfaces: compiling seams for the pure fleet crates (proto, fleet, link, appstate, app-sdk, fleetctl types)
Owns: `crates/mmux-proto/src/fleet.rs`, `crates/mmux-proto/src/relay.rs`, `crates/mmux-proto/src/lib.rs`, `crates/mmux-proto/src/handshake.rs`, `crates/mmux-proto/tests/fleet.rs`, `crates/mmux-fleet/src/`, `crates/mmux-fleet/tests/stubs.rs`, `crates/mmux-link/src/`, `crates/mmux-link/tests/stubs.rs`, `crates/mmux-appstate/src/`, `crates/mmux-appstate/tests/stubs.rs`, `crates/mmux-app-sdk/src/`, `crates/mmux-fleetctl/src/`, `crates/mmux-fleetctl/tests/stubs.rs`
Deps:

Contract: CONTRACTS §5.1–§5.2 (API names), §6.1, §7.2 (wire names), §8, §9.1–§9.9, §12.2 (error codes), §13, §14 caps.

Goal: every seam of the pure crates compiles so later beads fill bodies and never rename. Stubs return
`Err(..NotImplemented..)` / empty values and carry `// stub: fNN`. Real (not stubs) where marked **real**.
1. **mmux-proto (real, frozen after)**: `relay.rs` `BusMsg` += `app, key, sig, route, pv` and
   `BusPublishParams.key`, `RelayAttachParams.fabric` (§6.1, serde default + skip empty; old shapes
   still decode). `fleet.rs`: every method/topic of §7.2's daemon side and §9 as typed-unknown markers
   (`m::*`, `t::*`, `decode()`, `METHODS`, `TOPICS`, pattern = `agents.rs`): `fleet.identity`,
   `fleet.enroll`, `fleet.push`, `fleet.docs`, `fleet.get`, `fleet.facts`, `app.status`, `app.logs`,
   `app.restart`, `app.start`, `app.stop`, `app.ui.request`, `bundle.have|put|commit|activate|list|remove`,
   `bus.forward`, `net.status`, `net.path`; topics `app.instance`, `net.link`, `fleet.docs`; param/result
   structs named in CONTRACTS (`MachineIdentity`, `SignedDocWire` = bytes form of `SignedDoc`,
   `FleetPushResult`, `Facts`, `InstanceStatus`, `LogLine`, `AppLogsResult`, `BundleEntry`, `BundleInfo`,
   `BusForwardParams`, `NetStatus`, `FabricStatus`, `NetPath`, `PathHop`); `pub mod reason` with every
   §13 string as a const; `pub mod topics` with the reserved `mmux.*` names (`BUNDLE_PUT = "mmux.bundle.put"`, …);
   `fn is_reserved(topic) -> bool`. Caps `FLEET`, `APPS`, `BUNDLES2`, `NET` in handshake.rs (not yet
   advertised; f01b adds them to `Daemon::caps`).
2. **mmux-fleet** `lib.rs` + `error.rs` (`FleetError`, `Diag{line, col, msg}`) + `types.rs` (real:
   `Facts` re-export, `Grant` enum with `as_str`/`FromStr` for `pane.spawn|pane.read|pane.write|agents.read|
   fs.read|net|kv|queue|stream|secrets:<name>`, `Need`, `Selector` (type only), `DocKind`, `SignedDoc`,
   `Roster`, `Machine`, `FleetPolicy`, `FleetRule`, `End`, `Consent`, `ConsentPlan`, `MachineConsent`,
   `Placement`, `AppPlacement`, `RolePlacement`, `NetworkConfig` + its section structs, `Topology` (opaque),
   `NextHop`, `PathHop`, `AppManifest` + `Role`, `Place`, `Service`, `Restart`, `Health`, `Limits`,
   `UiDecl`, `PanelDecl`, `StatusDecl`, `CommandDecl`, `ConfigField`, `SecretDecl`, `DriverDecl`,
   `Failover`), all `serde` with `BTreeMap` only. Stub modules with the exact fn signatures from the
   CONTRACTS section each later bead implements: `manifest.rs` (`AppManifest::parse`, `load`,
   `from_plugin(&mmux_plugin_host::manifest::Manifest)`), `keys.rs` (`MachineKey`, `FleetKey`,
   `PublicKey`, `load_or_create`, `sign`, `verify`, `fingerprint`), `signed.rs` (`sign_doc`, `verify_doc`,
   `DocStore::{open, accept, current, get}`), `roster.rs`, `msgsig.rs` (`signing_bytes`, `sign_msg`,
   `verify_msg`), `network.rs` (`parse`, `Topology::build`, `fabrics_of`, `hub_of`, `links_for`,
   `path`), `route.rs` (`RouteTable::build`, `next`), `placement.rs` (`solve`, `resolve`, `failover_due`),
   `selector.rs` (`Selector::parse`, `matches`), `talk.rs` (`compile_talk`, `FleetPolicy::allows`,
   `builtin_rules`), `consent.rs` (`plan`, `grants_for`), `seal.rs` (`EphemeralOpenKey::new`,
   `seal`, `open`). **Real in f01** (the skeleton needs them): `resolve()` (placement order, own node
   first) and `DocStore` storing without verifying (`// stub: f04 verify`).
3. **mmux-link** `lib.rs` + `driver.rs` (real, frozen: §5.1 types and traits, `LinkError`, consts) +
   stubs `frame.rs` (`LinkMsg`), `session.rs` (`SessionClient`, `SessionServer`, `SessionStream`,
   `SessionHandle`, `LinkState`, `Signer`, `Authenticator`, `AuthAttempt`, `HelloSpec`, `Accepted`),
   `stream.rs`, `ws.rs` (`WsDriver`, `WsClientConfig`, `Roots`, `WsListener`, `ServerTls`), `tls.rs`,
   `proxy.rs`, `testproxy.rs`, `stdio.rs` (`StdioDriver`, `DriverSpec`). Plus **real** `mem.rs`:
   `MemDriver`/`MemListener` (in-memory pairs via mpsc, with `cut()` to drop a conn) — every link test uses it.
4. **mmux-appstate** `lib.rs` (`AppStore::open(dir) -> Result<AppStore>`, `.kv(KvScope) -> &KvStore`,
   `.queue(name) -> Result<Queue>`), stubs `kv.rs` (`KvStore`, `KvEntry`, `KvEvent`, `KvError`),
   `queue.rs` (`Queue`, `QueueItem`, `Lease`, `ItemView`, `QueueStats`, `QueueError`) with §8 signatures
   (`now_ms` args).
5. **mmux-app-sdk** stubs with §7.4 names (`App`, `Target`, `ReqOpts`, `KeepAlive`, `AppError`), and
   **real** `client.rs`: connect to `$MMUX_APP_SOCKET`, Content-Length JSON-RPC (reuse
   `mmux_plugin_sdk::framing`), `call(method, params)`, notifications pump — enough for the skeleton.
6. **mmux-fleetctl** `lib.rs` + `api.rs` (real, frozen: §9.9 traits/structs, `CtlError`, `CtlEvent`,
   `Staged`, `InstallPlan`, `Approval`, `InstallReport`, `PushReport`, `FleetStatus`) + stub files
   `docs.rs`, `link.rs`, `keys.rs` (`FileKeyProvider`), `stage.rs`, `install.rs`, `push.rs`, `status.rs`,
   `secrets.rs` (`FileSecrets`).

Prove:
- `cargo build --workspace --all-targets`; `cargo clippy -p mmux-proto -p mmux-fleet -p mmux-link -p mmux-appstate -p mmux-app-sdk -p mmux-fleetctl --all-targets -- -D warnings`.
- `cargo test -p mmux-proto --test fleet`: msgpack + JSON round trip of every new type; a `BusMsg` without the new fields (old shape) decodes and re-encodes byte-identical to before (no empty fields emitted); new methods decode as `Call::Unknown`; `reason::*` and `topics::*` lists are unique.
- `cargo test -p mmux-fleet --test stubs`, `-p mmux-link --test stubs` (MemDriver pair: frames both ways, `cut()` closes both ends with a reason), `-p mmux-appstate --test stubs`, `-p mmux-fleetctl --test stubs`: each constructs its stubs; `resolve()` puts the own node first.
- Preflights still pass (`--test preflight_ws`, `preflight_crypto`, `preflight_redb`).
- `cargo test --workspace`: no new failures vs. before (record both counts).
- Break: emit `app: ""` on the wire (drop `skip_serializing_if`); the old-shape byte-identical test must fail. Restore.

Done: all green; every stub has `// stub: fNN`; close reason lists each module and which bead fills it.
