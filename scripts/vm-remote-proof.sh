#!/usr/bin/env bash
# Remote-view proof in the VM (R-BOOT, R-OPEN, R-PORTFWD, R-SINGLE menu command): the real app, live mode,
# against the docker host atlas (reached through vm-run's MMUX_VM_E2E forward). Run from the host with
#   scripts/remote-view-proof.sh        (prepares atlas, then vm-run.sh this script)
# Steps, each with a shot in docs/img/remote/:
#   1. `session new rv --host atlas` on an atlas with no mmux installed: the connect sheet shows
#      "Installing mmuxd <v> on atlas… <MB>" then "Starting…" (boot-*.png, a burst)
#   2. in the atlas pane: `cd ~/rv && mmux open report.html` → page tab (page.png)
#   3. the pane appends to report.html → live reload (page-reloaded.png)
#   4. `inspector open url atlas:http://localhost:5173/` → the atlas dev server through PORTFWD, websocket echo
#      (devserver.png; sub-header `atlas · localhost:5173`)
#   5. `install-cli` (the "Install Command-Line Tool…" menu item's command) → ~/.local/bin/mmux + mmuxd link
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: GUI runs only in the macOS VM (scripts/remote-view-proof.sh)" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APPBIN="$ROOT/app/build/mmux.app/Contents/MacOS/mmux"
OUT="$ROOT/docs/img/remote"; mkdir -p "$OUT"; rm -f "$OUT"/*.png
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
CFG="$WORK/cfg"; mkdir -p "$CFG"
cat > "$CFG/config.toml" <<EOF
[hosts.atlas]
ssh_args = ["-F", "$HOME/.mmux-e2e/ssh_config"]
EOF
ssh -F "$HOME/.mmux-e2e/ssh_config" atlas 'ls -A ~/.local/bin | wc -l; ls ~/rv' || { echo "atlas not reachable from the VM" >&2; exit 1; }
rm -rf "$HOME/.local/bin/mmux" "$HOME/.local/bin/mmuxd"

j() { printf '{"cmd":"%s","args":%s}\n' "$1" "$2"; }
cmd() { printf '@intent {"intent":"command","text":"%s"}\n' "$1"; }
shot() { j shot "{\"out\":\"$OUT/$1.png\",\"scale\":2}"; }
{
  # the app connects (and bootstraps) configured hosts at launch: burst from the start
  for n in 01 02 03 04 05 06 07 08 09 10 11 12 13 14 15 16; do sleep 0.25; shot "boot-$n"; done
  sleep 3
  cmd "split right --host atlas"
  sleep 3; shot connected
  j type '{"text":"cd ~/rv && mmux open report.html\r"}'
  sleep 4; shot page
  j type '{"text":"printf \"<p class=pass>edited on atlas: live reload</p>\" >> report.html\r"}'
  sleep 3; shot page-reloaded
  cmd "inspector open url atlas:http://localhost:5173/"
  sleep 5; shot devserver
  cmd "install-cli"
  sleep 2; shot install-cli
  j events '{}'
  sleep 1
  echo quit
} | MMUX_CONFIG="$CFG/config.toml" "$APPBIN" --offscreen --drive --config "$CFG" --data "$WORK/data" > "$WORK/app.log" 2>&1
cp "$WORK/app.log" "$OUT/app-log.txt"
echo "== shots"; ls -1 "$OUT"
echo "== ctl failures"; grep '"ok":false' "$WORK/app.log" || echo none
echo "== events (pane_open, resource_reloaded, install_cli, toasts)"
grep -oE '"type":"(pane_open|resource_reloaded|install_cli|cmd_click|toast)"[^}]*' "$WORK/app.log" | sort | uniq -c | head -20
echo "== VM ~/.local/bin after install-cli"; ls -l "$HOME/.local/bin" | grep mmux; "$HOME/.local/bin/mmux" --version; "$HOME/.local/bin/mmuxd" --version
echo "== atlas ~/.local/bin"; ssh -F "$HOME/.mmux-e2e/ssh_config" atlas 'cd ~/.local/bin && ls -A && readlink mmuxd && ps -o pid,comm,args | grep "[m]muxd serve"'
