# paste ffi: upload engine to the pane's machine, local copy, path into the pane, ctl paste-image
Owns: `crates/mmux-ffi/src/paste.rs`, `crates/mmux-ffi/tests/paste.rs`, `crates/mmux-core/src/conn/fake.rs`
Deps: p02-files-daemon, p03-paste-model

Contract: §11 flow, §10 limits (4 in flight), §9 (fake daemon for `paste-progress`).

Goal: `paste_files(inner, PasteReq{pane, files, input: bool})`: resolve the pane's host; local host → copy into the local paste dir (same naming, sha checked); remote → caps check (no `files` → error toast with `mmux host test <host>`), sha256 per file, `file.put.begin` (skip on `have`), ≤ 4 chunks in flight, commit; progress intents; then `p03::decide` → `Inner::paste(pane, paste_text(paths))` (bracketed by the pane's mode) or `\x16`. Cancel when the pane/host goes away. `ctl paste-image` returns `{host, paths, sha256s, bytes}`. mmux-core FakeDaemon: accept `file.put.*` into a temp dir, optional `MMUX_FAKE_PUT_DELAY_MS` per chunk, a switch to drop the `files` cap.

Prove: `cargo test -p mmux-ffi --test paste`: core + an in-process mmuxd as a second machine (own temp HOME): a 3 MiB PNG lands with the same sha under that HOME's cache; the pane (running `cat -v`) receives `ESC[200~<path>ESC[201~` when bracketed mode is on, the raw path when off; two files → two quoted paths; local pane → no RPC, file in the local dir; old daemon (no cap) → error toast, nothing typed; pane closed mid-upload → abort sent, no text typed. Break: type the path before commit returns; the "nothing typed on failure" test must fail. Restore.

Done: green, clippy clean for mmux-ffi and mmux-core.
