# Wave 11 — H4 WASM plugins (optional task, build it)
Spec: docs/design.html task H4 ("wasmtime component-model host for sandboxed plugins") + the plugin sections (§ plugins:
manifest, permissions, events, methods, declared UI). Existing host: crates/mmux-plugin-host (process plugins over stdio,
policy.rs permission gating, bounded per-plugin queues).
Own: crates/mmux-plugin-host (new wasm module + manifest field `runtime = "wasm"`), new crates/mmux-plugin-wit (WIT +
a tiny guest example plugin built to wasm32-wasip2 in tests). Don't touch mmuxd except one registration line if needed.
1. wasmtime (license Apache-2.0 WITH LLVM-exception — verify against deny.toml/THIRD_PARTY.md; add to allow list only if
   permissive, and record it) behind a cargo feature `wasm` (default on for mmuxd if binary stays < 15 MB; else off and
   documented). Measure the dist size impact.
2. WIT world: events in, methods out (same names/permissions as process plugins), declared UI views.
3. Sandbox: no WASI fs/net unless the manifest's permissions grant it (pre-opened dirs only); fuel/epoch limits so a
   spinning plugin is interrupted; memory limit. Same policy.rs gating as process plugins.
4. Tests: example guest receives gated events, calls a permitted method, is denied an unpermitted one, infinite loop is
   interrupted, memory bomb is stopped, declared UI round-trips.
Proof docs/proof/H4.txt. Follow common.md HOST SAFETY.
