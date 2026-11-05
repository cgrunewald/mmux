#!/usr/bin/env bash
# paste-wayland.sh: the clipboard bridge's wl-paste shim on a real Wayland desktop (docs/paste.md §3).
# A throwaway container (debian bookworm + sway + wl-clipboard, image mmux-wl-test, built once), a
# headless compositor (sway, WLR_BACKENDS=headless) with the real wl-clipboard, aarch64 musl mmux from
# scripts/build-linux.sh, then crates/mmux-ffi/tests/paste_hard.rs `linux_clipboard_bridge_real_wayland`:
#   0 the pane's real wl-paste reads the compositor's clipboard (wl-copy)
#   1 bridge off + Ctrl+V: the shim's wl-paste = the real one
#   2 bridge on, no Ctrl+V (refused): falls through to the real wl-paste
#   3 bridge on + Ctrl+V: --list-types → image/png, then --type image/png → the Mac image (same sha)
#   4 text reads (wl-paste, -n, --type text/plain, -t text) untouched; text ⌘V types as is
# The container is removed on exit. Never touches the Mac pasteboard or real config dirs.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1
CTR="pastewl-$$"
trap 'docker rm -f "$CTR" >/dev/null 2>&1' EXIT
fail() { echo "paste-wayland: FAIL ($1)" >&2; exit 1; }
command -v docker >/dev/null 2>&1 || { echo "paste-wayland: SKIP (no docker)"; exit 0; }
if ! docker image inspect mmux-wl-test:latest >/dev/null 2>&1; then
  docker build -q -t mmux-wl-test:latest - >/dev/null <<'EOF' || fail "docker build mmux-wl-test"
FROM debian:bookworm-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends sway wl-clipboard procps ca-certificates && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 dev && mkdir -p /run/user/1000 && chown dev /run/user/1000 && chmod 700 /run/user/1000
EOF
fi
scripts/build-linux.sh -p mmux-cli >/dev/null 2>&1 || fail "scripts/build-linux.sh -p mmux-cli"
docker run -d --rm --name "$CTR" --entrypoint sleep mmux-wl-test:latest 3600 >/dev/null || fail "docker run"
docker cp target/aarch64-unknown-linux-musl/release/mmux "$CTR:/usr/local/bin/mmux" >/dev/null || fail "docker cp mmux"
OUT=$(mktemp /tmp/paste-wl.XXXXXX)
trap 'docker rm -f "$CTR" >/dev/null 2>&1; rm -f "$OUT"' EXIT
MMUX_PASTE_WL=$CTR cargo test -q -p mmux-ffi --test paste_hard linux_clipboard_bridge_real_wayland -- --nocapture >"$OUT" 2>&1
rc=$?
grep -E '^wayland:|panicked|test result' "$OUT"
[ $rc -eq 0 ] && echo "paste-wayland: PASS" || { tail -n 30 "$OUT"; fail "linux_clipboard_bridge_real_wayland"; }
