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

Rust crate licenses are checked with `cargo deny check licenses` (deny.toml).
