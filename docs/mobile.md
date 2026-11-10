# mmux on a phone: `mmux-client`

A library for a mobile app (iOS first, Android second) to pair with hosts by scanning one QR, reach
their `mmuxd` over QUIC on the tailnet, and show a pane in a **Ghostty** surface. Like moshi for herdr: roaming, background/foreground
and flaky networks are the library's job; drawing is the app's (libghostty). No renderer ships here.

```text
 phone app (Swift / Kotlin)                                   host (Mac or Linux box)
 ┌──────────────────────────────────────────────┐             ┌──────────────────────────────┐
 │ Ghostty surface (libghostty / libghostty-vt) │             │ mmuxd                        │
 │   ▲ reset + feed        │ key encoder bytes  │             │  panes: pty + headless       │
 │   │                     ▼                    │             │  Ghostty (snapshots, replies)│
 │ MmuxClient (UniFFI: Swift pkg / Kotlin)      │             │  replay ring 256 KiB / pane  │
 │   Connection ── PaneStream                   │  QUIC mTLS  │                              │
 │   mmux-client (Rust) ── HostConn ── mmux-quic ├────────────►│ quic listener :7787          │
 │   identity: key generated on device          │  ALPN mmux/1│  authorized_clients (pins)   │
 └──────────────────────────────────────────────┘  1 stream   └──────────────────────────────┘
        same framed protocol as the Mac app / ssh bridge; resume by byte seq
```

| Crate / path | What |
|---|---|
| `crates/mmux-client` | Rust facade: pairing, identity, `Connection`, `PaneStream`. Builds for `aarch64-apple-ios`, `aarch64-apple-ios-sim`, `aarch64-linux-android`, `x86_64-linux-android`, host |
| `crates/mmux-client-ffi` | UniFFI bindings (Swift module `MmuxClient`, Kotlin package `dev.mmux.client`) |
| `crates/mmux-client-ffi/swift` | Swift package; `scripts/build-mobile.sh` fills in the xcframework + generated sources |
| `crates/mmux-quic/src/qr.rs` | QR payload (shared with `mmux pair` and the app's sheet) |
| `crates/mmux-core/src/connector/pair.rs` | Mac side: tokens from each host → one QR (`pair_qr`) |
| `examples/mobile/ios` | SwiftUI sample: scan → pair → sessions → one pane |

Never linked into the shipped `mmux`/`mmuxd` binaries.

## 1. Build

```sh
scripts/build-mobile.sh                    # release: iOS device + simulator + macOS xcframework, Swift + Kotlin bindings
scripts/build-mobile.sh --debug --verify   # + swift build/test on macOS against a live local daemon
scripts/build-mobile.sh --debug --sim      # + xcodebuild test on an iOS Simulator (same live daemon)
scripts/build-mobile.sh --android          # .so per ABI via cargo-ndk (needs the NDK); else cargo check only
```

- Swift: add `crates/mmux-client-ffi/swift` as a local package, product `MmuxClient`, `import MmuxClient`.
- Kotlin: `<target>/mobile/kotlin/dev/mmux/client/mmux_client_ffi.kt` + `jniLibs/<abi>/libmmux_client_ffi.so`;
  depends on JNA (`net.java.dev.jna:jna:5.x@aar`).
- Android without the NDK: `--android` falls back to `cargo check` for both Android triples (zig stands in
  for the C compiler that `ring` needs; nothing is linked). Real `.so` files need the NDK and `cargo install cargo-ndk`.

## 2. Prerequisites: Tailscale

1. Tailscale on the **phone** (the Tailscale app, VPN on) and on every **host**, same tailnet.
2. Each host's QUIC listener binds only to its Tailscale addresses (100.64.0.0/10, fd7a:115c:a1e0::/48;
   daemon.toml `[quic] listen = "tailnet:7787"`, set up by `mmux` when it provisions the host).
   Hosts without Tailscale: `quic_bind` in the Mac's `[hosts.X]`.
3. The library does **not** embed Tailscale: it dials the addresses in the QR (MagicDNS name, then
   Tailscale IPs) through the OS, i.e. through the Tailscale VPN. If none answers: `Unreachable`
   "cannot reach atlas on the tailnet (…): is Tailscale connected on this phone?". That is distinct from
   `Auth` (reached, but the pin or the authorization failed) and `Claim` (token refused).
4. Tailscale gets packets there; **mTLS pinning still authenticates** on top (§7).

## 3. Pairing: scan and done

```text
 Mac: "Pair a phone…" (palette / app menu)          phone                               each host's mmuxd
      or  mmux pair --qr [--host H|--all-hosts] --label iPhone
 ─────────────────────────────────────────          ─────                               ─────────────────
 per host: create_pair_token ───────────────────────────────────────────────────────►  one-time token (10 min)
 QR = mmux://pair?p=<base64url JSON>                Pairing.fromQr(qr)                  stores sha256(token)
   {"v":1,"label":"iPhone","hosts":[                Identity.loadOrCreate / withKeyStore
     {"name":"atlas",                                 (key made on the device)
      "addr":["atlas.tail1.ts.net:7787",            pair(pairing, identity) — all hosts at once:
              "100.101.1.2:7787"],                    QUIC, pin fp, present own cert ─────►  pre-auth (live token)
      "fp":["sha256:…"], "token":"…",                 pair.claim{token, label} ──────────►  valid? authorize cert
      "exp":1765400000000}, …]}                       ◄──── {fingerprint, label} ─────────
 sheet: countdown, Regenerate                        hello … same connection carries on
                                                    per host: .paired(host, connection) | .failed(host, error)
```

1. **The QR holds no private key and no long-lived secret**: per host, its name, tailnet addresses,
   daemon certificate fingerprint, a **one-time token** and its expiry. A photographed QR is useless
   after 10 minutes or after the phone used it; the host stores only `sha256(token)`.
2. **Versioned**: `v` is checked first (a newer format fails as "update the app"). Malformed
   fingerprints, addresses or tokens, no hosts, > 16 hosts, oversized payloads are refused.
   `Pairing.fromQr` also takes one host's `mmux quic pair-token` link (`mmux://pair?v=1&host=…`).
3. **The phone makes its own key** (ECDSA P-256) on the device; only its certificate is presented.
4. **Per host**, concurrently: QUIC to the addresses (raced), daemon pinned by `fp`, first request
   `pair.claim{token, label}` → the daemon authorizes the phone's certificate → `hello` on the **same**
   connection. Outcomes are reported per host: one expired/used token or offline host does not fail the rest.
5. Errors: `Claim` "invalid, expired or already used token" (scan a fresh QR: **Regenerate** on the Mac),
   `Claim` rate limited (5 failed claims/min/IP), `Unreachable` (Tailscale?), `Auth` (pin mismatch).
6. Keep `host` (name, addrs, fingerprints) from each `.paired` outcome; later: `connect(host:identity:)`.

Mac side: `mmux_core::connector::pair::pair_qr` (used by the CLI and the app sheet) asks each host's
daemon for a token over its connector (`transport::create_pair_token`: `mmuxd quic-provision --pair-token`). `--json` prints the payload.

## 4. Connecting, roaming, background

```swift
let pairing  = try Pairing.fromQr(payload: scannedText)
let identity = try Identity.loadOrCreate(dir: appSupport + "/mmux-id", deviceName: UIDevice.current.name)
for outcome in await pair(pairing: pairing, identity: identity, label: nil, config: ConnectConfig(clientName: "iPhone")) {
    switch outcome {
    case let .paired(host, connection, _, _): save(host); show(connection)     // persist `host` for later
    case let .failed(host, error):            report(host.name, error)       // per host
    }
}
// next launch: let conn = try await connect(host: saved, identity: identity, config: ConnectConfig(clientName: "iPhone"))
```

| Situation | Library behavior | App calls |
|---|---|---|
| Several addresses | raced, 250 ms apart, last good first; first authenticated stream wins | — |
| Network changes (Wi-Fi ↔ cellular) | live connection: rebind to a new UDP socket → **QUIC migration**, same stream, no resync. Reconnecting: dial now (backoff cut short) | `networkChanged()` from `NWPathMonitor` / `ConnectivityManager.NetworkCallback` |
| Drop (idle 20 s, NAT gone) | reconnect with backoff 0.2 s → 5 s, forever; every attached pane re-attaches with `resume_seq` | — |
| App → background | close the socket, hold dials (state `.suspended`) | `suspend()` on `scenePhase == .background` |
| App → foreground | dial now; panes resume from their seq: replayed bytes (`reconnected(resumed: true)`), or, past the host's 256 KiB replay ring, a fresh `snapshot` then `reconnected(resumed: false)` | `resume()` on `.active` |
| Typing while reconnecting | kept (≤ 64 KiB, oldest dropped → `inputDropped`) and sent once back | — |
| Tailscale off on the phone | `MmuxError.Unreachable` "…is Tailscale connected on this phone?" (connect); retries while attached | prompt to open Tailscale |
| Not authorized / revoked / wrong daemon | fails fast, no retry loop: `MmuxError.Auth` (connect) or `failed` (stream) | re-pair |

## 5. Panes: the event contract

```text
attach(paneId, cols, rows) → PaneStream
  snapshot{bytes, seq, cols, rows}  → reset the terminal at cols×rows, feed bytes (screen, scrollback, modes, cursor)
  data{bytes, seq}                  → feed; seq == previous seq + previous length (each byte once, in order)
  reconnecting{reason} / reconnected{resumed}
  inputDropped{bytes}
  exited{code, signal} | detached{reason} | failed{reason}   → last event; nextEvent() then returns nil
```

- The first event is always a `snapshot` (an empty one for a pane created by `createSession`).
- `attach` resizes the pane to `cols×rows` first, so the snapshot is at the phone's size (re-fetched once
  if the daemon had not applied it yet).
- Lists: `sessions()`, `panes()` (title, cwd, program, size, exit, `agent` with `needsYou` = blocked on a
  permission prompt). Live updates: `hostEvents` (state, list changed, titles, cwd, exits, agent badges, bell).

## 6. Ghostty integration recipe

Rules (they keep the phone's screen identical to the host's, which `crates/mmux-client/tests/e2e.rs` proves
by feeding the stream into libghostty-vt and comparing with the daemon's own view):

1. `snapshot` → **reset** (or recreate) the Ghostty terminal at `cols×rows`, then write the bytes.
2. `data` → write the bytes. Never reorder, never skip.
3. Input = **Ghostty's key encoder** output (it follows the modes the program set: kitty keyboard, cursor
   keys, bracketed paste) → `input(bytes)`. Paste: wrap in `ESC[200~ … ESC[201~` when bracketed paste is on.
4. Surface grid changed (rotation, keyboard, font size) → `resize(cols, rows)`.
5. **Do not forward the terminal's query replies** (DA1, CPR, DECRQM…) to `input`: the host's daemon
   answers them from its own headless Ghostty; a second answer would reach the program twice.

### Swift (libghostty-vt C API)

```swift
import MmuxClient
// GhosttyVt: module for libghostty-vt's include/ghostty/vt.h (build it from Ghostty's source for iOS)

final class RemoteTerminal {
    var term: GhosttyTerminal?
    var encoder: GhosttyKeyEncoder?
    let pane: PaneStream

    init(pane: PaneStream) { self.pane = pane; ghostty_key_encoder_new(nil, &encoder) }

    func run() async {
        for await event in pane.events {
            switch event {
            case let .snapshot(bytes, _, cols, rows):
                if let t = term { ghostty_terminal_free(t) }
                ghostty_terminal_new(nil, &term, cols, rows)             // fresh = reset
                write(bytes)
            case let .data(bytes, _):
                write(bytes)
            case .reconnecting:  showBanner("Reconnecting…")
            case .reconnected:   hideBanner()
            case .exited, .detached, .failed: close()
            case .inputDropped: break
            }
            redraw()                                                     // render-state API → your renderer
        }
    }

    func write(_ bytes: Data) {
        bytes.withUnsafeBytes { ghostty_terminal_vt_write(term, $0.bindMemory(to: UInt8.self).baseAddress, bytes.count) }
        ghostty_key_encoder_setopt_from_terminal(encoder, term)          // keep key encoding in sync with modes
    }

    func key(_ event: GhosttyKeyEvent) {                                 // from UIKey / hardware keyboard
        var buf = [CChar](repeating: 0, count: 128); var n = 0
        if ghostty_key_encoder_encode(encoder, event, &buf, buf.count, &n) == GHOSTTY_SUCCESS, n > 0 {
            let bytes = Data(bytes: buf, count: n)
            Task { try? await pane.input(bytes: bytes) }
        }
    }

    func gridChanged(cols: UInt16, rows: UInt16, cellW: UInt32, cellH: UInt32) {
        ghostty_terminal_resize(term, cols, rows, cellW, cellH)
        Task { try? await pane.resize(cols: cols, rows: rows) }
    }
}
```

With the full libghostty surface (GhosttyKit) instead of libghostty-vt: use a surface whose IO is driven
by the app (no local pty), write `snapshot`/`data` bytes into it, take its encoded key output for
`input`, and drop its replies (rule 5).

### Kotlin

```kotlin
import dev.mmux.client.*

val pairing  = Pairing.fromQr(scanned)
val identity = Identity.loadOrCreate(context.noBackupFilesDir.path + "/mmux-id", Build.MODEL)
val conn     = pair(pairing, identity, null, ConnectConfig("Pixel", null, null))   // suspend; per host
    .filterIsInstance<PairOutcome.Paired>().first().also { save(it.host) }.connection
val pane     = conn.attach(paneId, cols.toUShort(), rows.toUShort())

scope.launch {
    while (true) {
        when (val e = pane.nextEvent() ?: break) {
            is PaneEvent.Snapshot -> { terminal.reset(e.cols.toInt(), e.rows.toInt()); terminal.write(e.bytes) }
            is PaneEvent.Data     -> terminal.write(e.bytes)
            is PaneEvent.Exited, is PaneEvent.Detached, is PaneEvent.Failed -> break
            else -> {}
        }
    }
}
terminal.onKeyBytes { bytes -> scope.launch { pane.input(bytes) } }          // Ghostty key encoder output
terminal.onGridChanged { c, r -> scope.launch { pane.resize(c.toUShort(), r.toUShort()) } }
connectivityManager.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
    override fun onAvailable(n: Network) = conn.networkChanged()
})
// ProcessLifecycleOwner: ON_STOP → conn.suspend(), ON_START → conn.resume()
```

## 7. Security model

- **Network**: Tailscale (WireGuard) carries the packets; the daemon listens only on tailnet addresses.
- **Authentication on top: mutual certificate pinning, no CA.** The phone pins each daemon's certificate
  fingerprint from the QR (a token is only ever sent to the daemon that issued it); the daemon pins the
  phone's certificate (`authorized_clients`, re-read on every handshake). TLS 1.3, ALPN `mmux/1`, no 0-RTT.
- **Pairing tokens**: 32 random bytes, single use, 10 min (max 24 h), stored hashed on the host, never
  logged; unpaired certificates are admitted only while a token is live, and may only send `pair.claim`;
  5 failed claims/min/IP, then refused. The same error for invalid/expired/used (no oracle).
- **Keys stay on the device.** The phone generates an ECDSA P-256 key pair; only the certificate is
  presented. Storage: `Identity.loadOrCreate(dir:)` (0700 dir, 0600 key; use an app-container dir excluded
  from backup) or `Identity.withKeyStore(store:)` with a Keychain / Android Keystore-backed `KeyStore`
  (store the two blobs with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`). rustls needs the PKCS#8
  bytes in memory while connecting, so a Secure-Enclave-only key is not possible today.
- **Revocation**: `mmux quic revoke <fp|label> [--host H | --all-hosts]` (list: `mmux quic clients`). The
  next handshake (or `hello`) fails; the app sees `failed` / `MmuxError.Auth` and must pair again. An open
  connection lasts until it drops.
- QUIC connection migration keeps the TLS session; a new path must be validated by the server.
