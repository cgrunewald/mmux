# clip daemon: clip.get from the shim, clip.request to the app, reply streamed back
Owns: `crates/mmuxd/src/clip.rs`, `crates/mmuxd/tests/clip.rs`
Deps: p01-paste-interfaces, p02-files-daemon

Contract: §12 items 1, 3; §10 `ClipGet*`, `ClipRequest`, `ClipReply`, `CLIP_TIMEOUT_MS`.

Goal: `clip.get{pane, mime, list}` parks a waiter, emits `clip.request{id,…}` to subscribed clients, first `clip.reply` wins (later ones ignored), returns `{types, path}` where path = a `file.put` (purpose Clip) file; timeout → `Timeout`; no subscribed client → `NotFound "no app attached"`. Linux only: create `$XDG_DATA_HOME/mmux/shim/bin/{xclip,wl-paste}` → links to the current `mmux` executable at start, `shim_dir()` returns it (so p01's env line activates). Clip files are deleted after 60 s. Flip `IMPLEMENTED` → `caps::CLIP`.

Prove: `cargo test -p mmuxd --test clip`: a client subscribed to `clip.request` replies with an uploaded PNG → the `clip.get` caller gets its path and sha-equal bytes; two replies → first wins; no reply → `Timeout` after 5 s (use a short test override); no client → `NotFound`; shim dir + links exist on Linux and are absent on macOS; pane env PATH starts with the shim dir on Linux. Break: let a late reply overwrite the first; the first-wins test must fail. Restore.

Done: green, clippy clean; close reason says which OS the shim tests ran on.
