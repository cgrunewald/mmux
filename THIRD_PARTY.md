# Third-party code policy

mmux uses **no copyleft code** (GPL, LGPL, AGPL, MPL-style file copyleft excluded too unless approved).
Anything we need that only exists under a copyleft license is **clean-roomed**: re-specified from behaviour
and public specs, then implemented without reading the copyleft source.

| Component | License | Use |
|---|---|---|
| vendor/ghostty (rev in vendor/ghostty/MMUX_PINNED_REV) | MIT | libghostty-vt only (`zig build -Demit-lib-vt`) |
| ghostty shell-integration scripts | GPLv3 | **removed** from vendor; mmux ships its own clean-room OSC 7 / OSC 133 integration |
| ghostty pkg/libintl | LGPL | **removed** from vendor (unused by libghostty-vt) |
| herdr | AGPL | **never read or linked**; only executed as an external program in nested-mux e2e tests |

| wasmtime / wasmtime-wasi 48 + cranelift (H4, `mmux-plugin-host` feature `wasm`, off by default) | Apache-2.0 WITH LLVM-exception | WASM plugin host; already on the deny.toml allow list. All 221 normal deps of `mmux-plugin-host --features wasm` are on the allow list (cargo metadata scan, 2026-11-30) |
| wit-bindgen 0.63 (test guest only, `crates/mmux-plugin-wit/guest-example`) | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | not linked into mmux binaries |
| boa_engine / boa_gc 0.22 (`mmux-herdr`) | MIT OR Unlicense | JS engine for herdr mods (one realm). Default features (float16, xsum, temporal); pulls icu_* (Unicode-3.0), temporal_rs, regress |
| boa_ast 0.22.0, vendored at `third_party/boa/boa_ast` (`[patch.crates-io]` in root Cargo.toml) | MIT OR Unlicense (LICENSE-MIT, LICENSE-UNLICENSE kept) | crates.io 0.22.0 source + a 27-line fix: `this` in an arrow nested in an arrow was `undefined`. See third_party/boa/PATCHES.md; drop when a Boa release has boa-dev/boa#5691 |
| taffy 0.16 (`mmux-herdr`) | MIT | flexbox layout for herdr layouts and gpui-kit element trees |
| serde, serde_json, thiserror, tokio (sync), tracing, sha2 (`mmux-herdr`) | MIT OR Apache-2.0 / MIT | already workspace deps. All 156 normal deps of `mmux-herdr` are on the allow list (cargo metadata scan + `cargo deny check licenses`, 2026-12-04): MIT/Apache-2.0 (dual), MIT, Unicode-3.0, Unlicense OR MIT, Zlib, BSD-3-Clause OR MIT, Apache-2.0 OR BSL-1.0 |
| herdr-app default mods `files`, `changes`, `menu`, `new-menu`, `machine-add`, `picker`, `worktree`, `prompt`, `confirm`, `toast`, `pane`, `spaces`, `tabs`, `workspace-chrome`, `workspace-status` + `programs.json`, `keys.json`, `keys.macos.json` (`crates/mmux-herdr/defaults/`, h15) | Apache-2.0 | vendored unmodified, embedded in `mmux` and seeded into the herdr home with `LICENSE` + `NOTICE` (`licenses/herdr-app/`). `layouts/mmux.json` there is mmux's own |
| herdr-app program icons `defaults/icons/*.svg` (`crates/mmux-herdr/defaults/icons/`, h15) | CC0-1.0 (Simple Icons), ISC + MIT (Lucide, Feather-derived), MIT (LobeHub icons), MIT (oh-my-pi `omp.svg`) | vendored unmodified with `LICENSES.md` + `LICENSE-{Lucide,LobeHub,oh-my-pi}.txt`, embedded in `mmux` and seeded into the herdr home's `icons/`. Brands are their owners' trademarks |
| herdr-app shipped JSON + all shipped mods, herdr-layout-examples (`crates/mmux-herdr/tests/fixtures/ref/{app/defaults,ex}`) | Apache-2.0 | test fixtures only (not in binaries), with LICENSE |
| Pixel HQ (github.com/bnhan2710/pixel-hq; `crates/mmux-herdr/tests/fixtures/ref/px`, `px-home`) | MIT | test fixtures only (not in binaries), with LICENSE |
| tokio-tungstenite / tungstenite 0.30 (`mmux-link`, fleet apps) | MIT | WebSocket framing only (`handshake` feature); TCP, HTTP CONNECT and TLS are mmux-link's. Pulls http, httparse, sha1, data-encoding, utf-8 (MIT / MIT OR Apache-2.0) |
| tokio-rustls 0.26, rustls-native-certs 0.8 (`mmux-link`) | MIT OR Apache-2.0 (native-certs: Apache-2.0 OR ISC OR MIT) | wss with the `ring` provider (no aws-lc); system roots via security-framework (macOS) / openssl-probe (Linux: file paths only, no OpenSSL linked) |
| redb 5 (`mmux-appstate`) | MIT OR Apache-2.0 | app KV + queue store on the role's machine; pure Rust, fsync at commit |
| ring 0.17 (`mmux-fleet`; already via quinn) | Apache-2.0 AND ISC | Ed25519 fleet/machine signatures, X25519 + HKDF + ChaCha20-Poly1305 sealed secrets. `cargo deny check licenses` ok after adding all of the above (2026-12-06) |
| uniffi 0.29 + uniffi_core/macros/internal_macros/meta/pipeline (bindgen CLI: uniffi_bindgen, uniffi_udl; feature `cli`) (`mmux-client-ffi`) | MPL-2.0 (file-level copyleft) | **needs approval** (policy: MPL excluded unless approved). Swift/Kotlin bindings for the phone library only: never linked into `mmux`, `mmuxd` or the Mac app; used unmodified (MPL obligations attach to modified MPL files only). Scoped exceptions in deny.toml. Alternative if refused: hand-written C ABI + Swift/Kotlin wrappers (as `mmux-ffi` does) |
| qrcodegen 1.8 (`mmux-cli`, `mmux pair --qr`) | MIT | terminal QR codes; no dependencies |

Rust crate licenses are checked with `cargo deny check licenses` (deny.toml).
