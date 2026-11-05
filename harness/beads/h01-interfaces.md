# interfaces: mmux-herdr crate, core types, compiling seams
Owns: `crates/mmux-herdr/`, `Cargo.toml`, `Cargo.lock`, `deny.toml`, `THIRD_PARTY.md`

Create `crates/mmux-herdr` with every module file in CONTRACTS "Crate layout" and every type/signature in "Core types"
(bodies `todo!()` or minimal defaults so the workspace builds). Add deps: `boa_engine` 0.22 (+ `boa_gc`), `taffy` 0.16,
`serde`, `serde_json`, `thiserror`, `tokio` (sync), `tracing`. Add the crate to the workspace.
- `Rgba::parse`, `Rect`, `MonoMeasure` and `Diag` fully implemented (tiny).
- A Boa smoke: `js::runtime::eval_module_smoke()` evaluates an ES module using `class`, `?.`, `??=`, async/await, and returns a value.
- License: `cargo deny check licenses` passes with the new deps (Boa is `MIT OR Unlicense`; add nothing to the allow list
  unless every new license is permissive, and record each new dep in THIRD_PARTY.md).

Prove: `cargo build --workspace --all-targets`; `cargo test -p mmux-herdr` (Rgba parse table, Boa smoke incl. a promise
resolved via the job queue); `cargo deny check licenses`; clippy clean. Break `Rgba::parse` for `#rgb` and show a test fails.
