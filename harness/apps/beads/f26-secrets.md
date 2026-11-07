# secrets (C3): values only on the control node, sealed to one instance on request, never on disk elsewhere
Owns: `crates/mmux-fleet/src/seal.rs`, `crates/mmuxd/src/apps/secrets.rs`, `crates/mmux-fleetctl/src/secrets.rs`, `crates/mmux-fleet/tests/seal.rs`, `crates/mmuxd/tests/apps_secrets.rs`
Deps: f04-signed, f16-appsock

Contract: CONTRACTS §8.3 (all), §0 planner 5; preflight `crates/mmux-fleet/tests/preflight_crypto.rs` (`x25519_hkdf_chacha_seal_open` is the exact flow).

Goal: `secret.get` end to end with forward secrecy.
1. `seal.rs`: `EphemeralOpenKey::new() -> (EphemeralOpenKey, epk_b64)` (wraps ring's `EphemeralPrivateKey`, single use), `seal(recipient_epk, aad, plaintext) -> Sealed{epk, nonce, ct}` (sender ephemeral, HKDF-SHA256 salt `mmux-seal-v1`, info = aad, ChaCha20-Poly1305, random 96-bit nonce), `open(EphemeralOpenKey, &Sealed, aad) -> Result<Vec<u8>>`. aad = `"<app>/<node>/<name>"`.
2. Daemon `secrets.rs`: socket `secret.get{name}` → grant `secrets:<name>` for this node (consent) else `grant_missing` → request `mmux.secret.get{app, name, epk}` to `mac` (control, signed) with a 10 s timeout → open → return; `persist = true` + consent → write `0600` under the app state dir and serve from it later; else memory only (no cache across calls).
3. Controller `fleetctl/src/secrets.rs`: `FileSecrets: SecretStore` (`0600` JSON under its dir) and the `mmux.secret.get` handler: requester in roster, hosts a role listed in the secret's `roles` per placement, consent grant present, then `seal` with aad; refusals `PermissionDenied` reasons `grant_missing` / `denied`. (The ffi Keychain store is f34's.)

Prove: `cargo test -p mmux-fleet --test seal` (round trip; wrong aad → error; tampered ct → error; open key used twice impossible by type); `cargo test -p mmuxd --test apps_secrets` (daemon + relay + a controller handler task): service gets the value; the bytes on the wire (`bus.outbound` capture) never contain the plaintext; a node without the grant → `grant_missing`; a node with the grant but not hosting the role → denied; `find <state_dir> -type f` content scan after the call has no plaintext; `persist = true` writes a `0600` file; logs (tracing capture at trace off) contain no value. Break: seal with a fixed nonce of zeros and reuse; the "two seals of the same value differ" assertion must fail. Restore.

Done: green, clippy clean.
