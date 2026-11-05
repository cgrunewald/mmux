#!/usr/bin/env bash
# paste-demo.sh: paste end to end with real binaries (docs/paste.md; bead p10). Each step is one test in
# crates/mmux-ffi/tests/paste_e2e.rs: a live core and two real mmuxd daemons, mac (the local host) and
# atlas (command connector), each with its own temp HOME.
#
#   1 a 4 MiB PNG + a TIFF (→ PNG) pasted into a claude pane on atlas: atlas's paste dir has both, same
#     sha; the pane got ONE bracketed paste with both quoted paths; a mac pane gets a local copy and
#     mac's mmuxd no file.put
#     (+ text ⌘V's core paste: bracketed in the claude pane, raw in a pane without mode 2004)
#   2 an old daemon (no `files` cap): error toast naming `mmux host test`, no file.put, nothing typed
#   3 the clipboard bridge on a real Linux mmuxd (a fresh mmux-e2e-machine docker container, aarch64
#     musl mmux from scripts/build-linux.sh): Ctrl+V then `xclip -selection clipboard -t image/png -o`
#     in the pane = the Mac image's sha; without Ctrl+V exit 1. No docker → SKIP with the reason.
#   4 herdr `terminal.paste_image` → focus + the paste_image effect → the same upload, path typed
#   5 VM: scripts/vm-run.sh 'ONLY="paste-progress paste-old-daemon" scripts/ui-test.sh' (PASTE_DEMO_VM=0 skips)
#
# Exit 0 = every step passed; otherwise the last line is `paste-demo: FAIL step N (...)`.
# Negative control: MMUX_PASTE_NEGATIVE=corrupt (read by crates/mmux-ffi/src/paste.rs) flips one byte of
# the last chunk; step 1 must then FAIL with `sha256 mismatch` and nothing typed (harness/agents/check).
# Real ~/.config/mmux, ~/.claude, ~/.codex, ~/Library/Caches/mmux and the Mac pasteboard are never touched.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1
NEG=${MMUX_PASTE_NEGATIVE:-}
LOG=$(mktemp -d /tmp/paste-demo.XXXXXX)
CTR=""
say() { printf '%s\n' "$*"; }
fail() {
  say "paste-demo: FAIL step $1 ($2)" >&2
  exit 1
}
cleanup() { [ -n "$CTR" ] && docker rm -f "$CTR" >/dev/null 2>&1; rm -rf "$LOG"; }
trap cleanup EXIT

say "paste-demo: logs $LOG${NEG:+  (NEGATIVE CONTROL: MMUX_PASTE_NEGATIVE=$NEG)}"
cargo test -q -p mmux-ffi --test paste_e2e --no-run >"$LOG/build.log" 2>&1 || { tail -n 20 "$LOG/build.log"; fail 0 "build of tests/paste_e2e.rs"; }

# step <n> <test fn prefix> <title>: run it, show its `step n:` lines, FAIL with its panic message
step() {
  local n=$1 t=$2
  say ""
  say "== step $n: $3"
  if cargo test -q -p mmux-ffi --test paste_e2e "$t" -- --exact --nocapture --test-threads=1 >"$LOG/step$n.log" 2>&1 &&
    grep -q '^test result: ok. 1 passed' "$LOG/step$n.log"; then
    grep -E "^(step $n|text): " "$LOG/step$n.log" | sed 's/^/  /'
  else
    local why
    why=$(grep -A1 "panicked at" "$LOG/step$n.log" | grep -v "panicked at" | head -n 1)
    tail -n 25 "$LOG/step$n.log" >&2
    fail "$n" "${why:-see $LOG/step$n.log}"
  fi
}

step 1 step1_png_and_tiff_land_on_atlas_with_the_same_sha "PNG + TIFF into a claude pane on atlas; a mac pane copies locally"
step 1 text_paste_is_bracketed_only_when_the_pane_asks "text ⌘V's core paste: bracketed only when the pane asks"
step 2 step2_old_daemon_toast_and_nothing_typed "old daemon: toast, no file.put, nothing typed"

# step 3 needs a Linux mmuxd: a fresh container from the e2e image, mmux cross-built for it
if [ "$(uname -s)" = Linux ]; then
  say ""; say "== step 3: SKIP: on a Linux host run step3 against a local container the same way (not wired here)"
elif command -v docker >/dev/null 2>&1 && docker image inspect mmux-e2e-machine:latest >/dev/null 2>&1; then
  scripts/build-linux.sh -p mmux-cli >"$LOG/linux-build.log" 2>&1 || { tail -n 20 "$LOG/linux-build.log"; fail 3 "scripts/build-linux.sh -p mmux-cli"; }
  CTR="mmux-paste-demo-$$"
  docker run -d --rm --name "$CTR" --entrypoint sleep mmux-e2e-machine:latest 3600 >/dev/null || fail 3 "docker run mmux-e2e-machine"
  docker cp target/aarch64-unknown-linux-musl/release/mmux "$CTR:/usr/local/bin/mmux" >/dev/null || fail 3 "docker cp mmux"
  MMUX_PASTE_LINUX=$CTR step 3 step3_clipboard_bridge_on_linux "clipboard bridge on Linux ($CTR): Ctrl+V → xclip reads the Mac image"
else
  say ""; say "== step 3: SKIP: no docker or no mmux-e2e-machine image (scripts/e2e-up.sh builds it); the bridge is Linux-only"
fi

step 4 step4_herdr_paste_image_drives_the_same_path "herdr terminal.paste_image → the same upload"

if [ "${PASTE_DEMO_VM:-1}" = 0 ]; then
  say ""; say "== step 5: SKIP (PASTE_DEMO_VM=0)"
else
  say ""; say "== step 5: VM ui-test paste-progress paste-old-daemon"
  scripts/vm-run.sh 'ONLY="paste-progress paste-old-daemon" scripts/ui-test.sh' >"$LOG/vm.log" 2>&1
  grep -E '^(PASS|FAIL)' "$LOG/vm.log" | sed 's/^/  /'
  grep -q '^FAIL' "$LOG/vm.log" && fail 5 "$(grep '^FAIL' "$LOG/vm.log" | head -n 1)"
  [ "$(grep -c '^PASS' "$LOG/vm.log")" -ge 2 ] || { tail -n 20 "$LOG/vm.log"; fail 5 "no PASS lines from ui-test"; }
fi

say ""
say "paste-demo: PASS (5 steps)"
