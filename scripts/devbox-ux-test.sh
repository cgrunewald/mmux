#!/usr/bin/env bash
# Build the current CLI and app on the host, then exercise the real app in the test VM.
#   scripts/build-app.sh && cargo build -p mmux-cli --bin mmux
#   cp "${CARGO_TARGET_DIR:-target}/debug/mmux" app/build/mmux
#   scripts/vm-run.sh 'scripts/devbox-ux-test.sh'
set -euo pipefail
[[ ${MMUX_IN_VM:-0} == 1 ]] || { echo "Run through scripts/vm-run.sh" >&2; exit 2; }
cd "$(dirname "$0")/.."
app=app/build/mmux.app/Contents/MacOS
cli=app/build/mmux
[[ -x $cli ]] || { echo "Stage the current CLI at $cli first" >&2; exit 2; }
out="${MMUX_SHOT_DIR:-$PWD/docs/img/devbox-ux}"
work=$(mktemp -d /tmp/mmuxux.XXXXXX)
mkdir -p "$out" "$work/config"
export MMUX_CTL="$work/ctl.sock" MMUX_CONFIG="$work/config/config.toml"
for key in {1..9} {a..z}; do
  printf '[workspaces.%s]\nname = "Machine %s"\nhost = "forge"\n' "$key" "$key"
done >"$MMUX_CONFIG"
MMUX_HERDR_OFFLINE=1 MMUX_ALERTS=log "$app/mmux" --offscreen --size 1100x680 \
  --fixture crates/mmux-ffi/fixtures/apps-real.json --config "$work/config" \
  --data "$work/data" --ctl-socket "$MMUX_CTL" >"$work/app.log" 2>&1 &
pid=$!
cleanup() {
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  if [[ $1 != 0 ]]; then tail -20 "$work/app.log"; fi
  rm -rf "$work"
}
trap 'cleanup $?' EXIT
c() { "$app/mmux-ctl" --socket "$MMUX_CTL" "$@"; }
shot() { c shot "$out/$1.png" --scale 1; }
wait_frame() {
  local i
  for i in {1..80}; do
    if [[ -S $MMUX_CTL ]] && c find "id:$1" | grep -q '"rect":{'; then
      echo "$1 ready on poll $i"
      return
    fi
    sleep .1
  done
  echo "Missing visible element $1" >&2
  return 1
}
wait_frame sheet.connect.cancel
c keys '<Esc>'
wait_frame sidebar.ws:1
c keys '<C-s>' | grep '"result":"pending"'
sleep 2 # deliberately exceed the former 1.5s deadline
shot hints
c keys '<Esc>' | grep '"result":"consumed"' | grep '"pending_prefix":null'
c scroll 100 200 0 -2000
wait_frame sidebar.ws:z
c find 'id:sidebar.ws:1' | grep '"rect":null'
shot wheel
c click --el sidebar.ws:z | grep '"workspace":"z"'
c run 'session new'
c state --path focused_pane | grep 'forge/'
shot bound
c run 'workspace 1'
wait_frame sidebar.ws:1
shot top

# Use an empty workspace so the fixture panel gets a full-width crop.
c run 'workspace y'
"$cli" app 'open app:beads-fleet/board --split down' --json
wait_frame webpane:beads-fleet/board
pane=$(c state --path focused_pane | grep -Eo 'web/[A-Za-z0-9]+')
for phase in before after; do
  if [[ $phase == after ]]; then "$cli" app web-pane reload --json; fi
  sleep 3 # allow the sandboxed board to fetch and paint its fixture data
  c state --path focused_pane | grep -F "$pane"
  c shot "$out/panel-$phase.png" --pane "$pane" --scale 1
done
cmp "$out/panel-before.png" "$out/panel-after.png"
if c shot "$out/invalid.png" --pane web/missing >"$work/invalid" 2>&1; then exit 1; fi
grep 'no pane' "$work/invalid"
c run 'web-pane dock' | grep '"inspector_tab":"Board"'
wait_frame apppanel:beads-fleet/board
shot docked
echo 'devbox-ux-test: PASS'
