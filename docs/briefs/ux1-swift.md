# UX-1 Swift rendering fixes — resume
Own: app/ (Swift), scripts/ux-compare.sh, scripts/ui-test.sh, scripts/vm-*.sh (if you need to adjust them).
Read docs/ux/UX-1.md (all [S] items) and docs/ux/compare/*.png (left=app, right=mock; latest pass shows density
improved, but inspector empty, palette/connect-sheet/overlays still off). Mock source: docs/mocks.html.
A parallel Rust agent fixes [C] data (diff view model, sidebar grouping, host order/colors, status bar data, palette dedupe);
render whatever the FFI exposes; coordinate via docs/ffi-api.md.
CRITICAL: running the app on the host crashed the user's terminal multiplexer (herdr). You may `swift build` /
scripts/build-app.sh on the host, but launching mmux.app, ui-test.sh, ux-compare.sh, ctl drive, screenshots, ANY input
event synthesis must run inside the macOS VM via scripts/vm-run.sh (being set up by the orchestrator; if it does not exist
yet, do code work first and poll for it — check `ls scripts/vm-run.sh` between edits, never fall back to the host).
Loop: fix → build → vm capture → compare montage in docs/ux/compare/ → repeat until app≈mock for every state
(default palette picker resize prefix focus connect agent + 4 themes). Do not APPROVE images that don't match the mock.
Proof: docs/proof/UX1-swift.txt with the final montages listed.
