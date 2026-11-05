# paste interfaces: file.put / clip wire types, stubs, shared-file wiring, ui-test states
Owns: `crates/mmux-proto/src/files.rs`, `crates/mmux-proto/src/lib.rs`, `crates/mmux-proto/src/handshake.rs`, `crates/mmux-proto/tests/files.rs`, `crates/mmuxd/src/files.rs`, `crates/mmuxd/src/clip.rs`, `crates/mmuxd/src/lib.rs`, `crates/mmuxd/src/daemon.rs`, `crates/mmuxd/src/config.rs`, `crates/mmux-model/src/paste.rs`, `crates/mmux-model/src/lib.rs`, `crates/mmux-model/src/store.rs`, `crates/mmux-model/src/config.rs`, `crates/mmux-model/src/command.rs`, `crates/mmux-ffi/src/paste.rs`, `crates/mmux-ffi/src/clip.rs`, `crates/mmux-ffi/src/lib.rs`, `crates/mmux-ffi/src/core.rs`, `crates/mmux-ffi/src/capi.rs`, `crates/mmux-ffi/src/ctl.rs`, `crates/mmux-ffi/src/hosts.rs`, `crates/mmux-cli/src/main.rs`, `crates/mmux-cli/src/clipshim.rs`, `app/Sources/MmuxUI/PasteBridge.swift`, `app/Sources/mmux/CoreBridge.swift`, `scripts/ui-test.sh`
Deps: a01-interfaces

Contract: §10 (wire, limits), §11 (flow), §12 (bridge), §2 shared-file rule, §9 paste states.

Goal: every paste seam compiles; stubs marked `// stub: pNN`.
1. **mmux-proto (real, frozen)**: `files.rs` per §10 (`m::{FilePutBegin,FilePutChunk,FilePutCommit,FilePutAbort,ClipGet,ClipReply}`, `t::ClipRequest` = `"clip.request"`, `decode()`), `caps::{FILES, CLIP}`, limits.
2. **mmuxd**: `files.rs` (`Files` + `call` → `Internal "not implemented"`), `clip.rs` (same), dispatch arms, caps advertised only when the module is real (a `const IMPLEMENTED: bool` per module, false in stubs), config.rs: `paste: PasteDaemonSection{keep_days: 7}` (`[paste]` in daemon.toml); pane env: `MMUX_SHIM_DIR` + PATH prepend line calling `clip::shim_dir()` (stub → None, so nothing changes yet).
3. **mmux-model**: `paste.rs` stubs (`PasteConfig` + `parse`, `quote_path`, `paste_text(paths)`, `decide(target) -> PasteMode`), `[paste]` call in config.rs, `Intent::PasteProgress{id, text, pct, done, error}` → toast plumbing, commands `paste image`, `paste clipboard-bridge on|off`.
4. **mmux-ffi**: `paste.rs` (`paste_files(&Arc<Inner>, PasteReq) -> Result<PasteResult,String>` stub Err), `clip.rs` (`on_clip_request` stub replying ok:false; `PasteboardSource` trait: `image_png() -> Option<Vec<u8>>`, `types() -> Vec<String>`), C ABI `mmux_paste(json)` + `mmux_set_pasteboard_provider(cb)` in capi.rs, ctl verb `paste-image --file F… [--pane K] [--no-input]`, hosts.rs routes `clip.request`.
5. **mmux-cli**: `multi_call` arms for argv[0] `xclip` / `wl-paste` → `clipshim::run(name, args)` stub (exit 1).
6. **Swift**: `PasteBridge.swift` stub type; CoreBridge binding for `mmux_paste` and the provider callback.
7. `scripts/ui-test.sh`: states `paste-progress`, `paste-old-daemon` (steps: `ctl paste-image --file <repo fixture png>`; old-daemon via a fixture switch that drops the `files` cap) in a `PASTE=` list.

Prove: `cargo build --workspace --all-targets`; `cargo test -p mmux-proto --test files` (round trips incl. a 256 KiB chunk as msgpack bin, not an array; `Unknown` decode); clippy clean; `cargo test --workspace` no new failures (counts before/after); `scripts/build-app.sh` builds. Break: drop `serde_bytes` on `data`; the "encodes as bin" test must fail. Restore.

Done: green; close reason lists every shared-file line added.
