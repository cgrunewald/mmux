# clip app: answer clip.request only after an explicit Ctrl+V into that pane, rate-limited, opt-in
Owns: `crates/mmux-ffi/src/clip.rs`, `crates/mmux-ffi/tests/clip.rs`, `crates/mmux-ffi/src/core.rs`
Deps: p04-paste-ffi, p05-clip-daemon

Contract: §12 item 4 (gate), §11 item 3 (`agent_ctrl_v` staging), §10 (upload via file.put purpose Clip).

Goal: `on_clip_request(inner, host, req)`: serve iff `[paste] clipboard_bridge = true` and a Ctrl+V (byte 0x16 written by the user to that pane, or staged by an `agent_ctrl_v` paste) happened ≤ 3 s ago and ≤ 1 image per pane per 2 s; image from `PasteboardSource` (Swift provider; staged image takes priority) → `file.put` Clip → `clip.reply{ok, types, path}`; otherwise `clip.reply{ok:false}`. Record the Ctrl+V timestamp in the input path (a few lines in core.rs's input path; list them). Info toast on first serve per session: "Sent clipboard image to atlas (Ctrl+V)".

Prove: `cargo test -p mmux-ffi --test clip` (fake `PasteboardSource`, in-process daemon): no Ctrl+V → ok:false; Ctrl+V then request within 3 s → path with sha-equal bytes; at 3.5 s → ok:false; two requests 1 s apart → second ok:false; setting off → ok:false always; TARGETS gated the same way. Break: remove the time window check; the "no Ctrl+V" test must fail. Restore.

Done: green, clippy clean.
