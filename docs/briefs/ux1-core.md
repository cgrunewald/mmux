# UX-1 core/data fixes (Rust) — resume
Own: crates/mmux-model, crates/mmux-core, crates/mmux-ffi (incl. fixtures/three-hosts.json). Do NOT touch app/.
Read docs/ux/UX-1.md (items tagged [C] or [S/C]: 10,12,13,14,16,17-dedupe) and docs/ux/compare/*.png (left=app, right=mock),
mock source docs/mocks.html. Some work was started last session (git-less repo: check current code/tests first).
1. #10 Inspector "Changes" diff view model + fixture data matching the mock exactly (files, hunks, +/- rows, line numbers,
   "2 files · +14 −3", Stage all). Expose through the FFI view model; document in docs/ffi-api.md.
2. #12 Sidebar grouping by repo: mmux{pty fan-out, keymap engine, proto codec}, ledger-api{migrate invoices, main}, dotfiles{shell}.
3. #13 Host order mbp, atlas, forge, prod-box (spec order, not id sort); colors mbp=blue, atlas=orange, forge=green, prod-box=pink;
   right labels: "local", "18 ms", "41 ms", "corp · signed out".
4. #14 per-session pane machine dots + attention text ("needs …"). #16 status bar right: host dot+branch+"↑2"; left: mode.
5. #17 palette section dedupe.
Unit tests for each in Rust. Proof: docs/proof/UX1-core.txt. Never launch the app, never post input events.
