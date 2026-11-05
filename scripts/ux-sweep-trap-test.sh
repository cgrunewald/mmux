#!/usr/bin/env bash
# scripts/ux-sweep.sh must not leak its offscreen app when it dies: run it against a fake app (a
# `sleep` that records its pid; ctl always fails), TERM the sweep once the app runs, and check the
# app is gone. No real app is launched, so it runs on the host. Exit 0 = no leak.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"; APP="$T/fake.app"; mkdir -p "$APP/Contents/MacOS"
trap 'rm -rf "$T"' EXIT
printf '#!/bin/sh\n[ -n "$MMUX_WARM" ] && exit 0\necho $$ >> "%s/app.pids"\nexec sleep 300\n' "$T" > "$APP/Contents/MacOS/mmux"
printf '#!/bin/sh\nexit 1\n' > "$APP/Contents/MacOS/mmux-ctl"
chmod +x "$APP/Contents/MacOS/"*
# macOS scans a new executable on its first run (seconds under load): run each once first
MMUX_WARM=1 "$APP/Contents/MacOS/mmux"; "$APP/Contents/MacOS/mmux-ctl"
MMUX_IN_VM=1 TMPDIR="$T" bash "${SWEEP:-$ROOT/scripts/ux-sweep.sh}" "$APP" </dev/null >"$T/out" 2>&1 &
S=$!
for _ in $(seq 200); do [[ -s "$T/app.pids" ]] && break; sleep 0.05; done
[[ -s "$T/app.pids" ]] || { echo "ux-sweep-trap-test: the fake app never started"; cat "$T/out"; exit 2; }
sleep 0.3; kill -TERM "$S" 2>/dev/null; wait "$S" 2>/dev/null; sleep 0.3
leaked=0
for p in $(cat "$T/app.pids"); do kill -0 "$p" 2>/dev/null && { leaked=1; kill "$p"; }; done
echo "ux-sweep-trap-test: $([[ $leaked == 0 ]] && echo "PASS: the app went with the sweep" || echo "FAIL: the offscreen app outlived the sweep")"
[[ $leaked == 0 ]]
