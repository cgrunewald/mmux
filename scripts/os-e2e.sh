#!/usr/bin/env bash
# Z10 e2e: `mmux ctl --os` posts REAL system-wide CGEvents (cursor moves, clicks, keys) at the app's
# on-screen window. VM ONLY (scripts/vm-run.sh 'scripts/os-e2e.sh') — never on the host Mac.
# 1. grants the Accessibility permission to mmux.app inside the guest (system TCC.db; ssh has FDA there)
# 2. launches the app on screen via LaunchServices (so the app, not sshd, is the TCC-responsible process)
# 3. --os without `[ctl] os_input` is refused; with it, clicks/keys by element id and checks state_after
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: --os posts real input; run it in the VM: scripts/vm-run.sh '$0'" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/app/build/mmux.app"
CTL="$APP/Contents/MacOS/mmux-ctl"
FIX="$ROOT/crates/mmux-ffi/fixtures/three-hosts.json"
W="$(mktemp -d /tmp/osx.XXXX)"; SOCK="$W/c.sock"
PW="${VM_PASSWORD:-lume}"
pass=0; fail=0
ok()  { echo "PASS $*"; pass=$((pass+1)); }
bad() { echo "FAIL $*"; fail=$((fail+1)); }
APPPID=""
cleanup() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; rm -rf "$W"; }
trap cleanup EXIT

# 1. Accessibility for dev.mmux.app (bundle id) and the binary path, guest only
TCC="/Library/Application Support/com.apple.TCC/TCC.db"
for svc in kTCCServiceAccessibility kTCCServicePostEvent; do
  for c in "dev.mmux.app|0" "$APP/Contents/MacOS/mmux|1"; do
    echo "$PW" | sudo -S -p '' sqlite3 "$TCC" \
      "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$svc','${c%|*}',${c#*|},2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));" \
      || { echo "could not write TCC.db"; exit 1; }
  done
done
echo "$PW" | sudo -S -p '' sqlite3 "$TCC" "SELECT service,client,auth_value FROM access WHERE service IN ('kTCCServiceAccessibility','kTCCServicePostEvent')" | sed 's/^/  tcc: /'

# keep the guest display awake and unlocked-session usable (a locked / sleeping screen eats OS events)
nohup caffeinate -u -t 300 >/dev/null 2>&1 &
osascript -e 'quit app "System Settings"' >/dev/null 2>&1 || true
start_app() {  # $1 = config.toml body
  mkdir -p "$W/cfg"; printf '%s\n' "$1" > "$W/cfg/config.toml"; rm -f "$SOCK"
  open -n "$APP" --stdout "$W/app.log" --stderr "$W/app.log" --env "MMUX_CONFIG=$W/cfg/config.toml" --args --size 900x620 --fixture "$FIX" --config "$W/cfg" --data "$W/data" --ctl-socket "$SOCK"
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
  APPPID="$(pgrep -n -f "$APP/Contents/MacOS/mmux --fixture")"
  sleep 1.5
}
stop_app() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; for _ in $(seq 1 50); do kill -0 "$APPPID" 2>/dev/null || break; sleep 0.1; done; APPPID=""; }
ctl() { MMUX_CTL="$SOCK" "$CTL" --agent os-e2e "$@" 2>&1; }
# JSON field from a ctl reply (`a.b.c`; the guest has no python): JXA
jget() { local k="$1" j; j="$(cat)"; osascript -l JavaScript -e 'function run(a){var d;try{d=JSON.parse(a[1])}catch(e){return "null"};var r=(d&&d.result!==undefined)?d.result:d;a[0].split(".").forEach(function(k){r=(r&&typeof r==="object")?r[k]:undefined});return JSON.stringify(r===undefined?null:r)}' "$k" "$j" 2>/dev/null; }

# 2. off by default: --os is refused without [ctl] os_input
start_app ''
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
r="$(ctl --os click --el insp.tab:doc)"
[[ "$r" == *"os_input"* ]] && ok "--os refused while [ctl] os_input is off" || bad "--os not gated: $r"
stop_app

# 3. enabled: real events by element id
start_app $'[ctl]\nos_input = true'
mkdir -p "$ROOT/docs/img/os-e2e"; screencapture -x "$ROOT/docs/img/os-e2e/before.png" 2>/dev/null
r="$(ctl --os click --el sheet.connect.otp)"; echo "  $r"
[[ "$(jget os <<<"$r")" == true && "$(jget hit <<<"$r")" == '"sheet.connect.otp"' ]] && ok "os click hit sheet.connect.otp" || bad "os click otp: $r"
r="$(ctl --os type 482913)"; echo "  $r"
r="$(ctl --os keys '<CR>')"; echo "  $r"
for _ in $(seq 1 30); do
  st="$(ctl state --path hosts.prod-box.state)"
  [[ "$st" == *'"connected"'* ]] && break; sleep 0.2
done
echo "  hosts after OTP: $st"
[[ "$st" == *'"connected"'* ]] && ok "OTP typed + ⏎ as OS key events connected prod-box" || bad "prod-box not connected: $st"
r="$(ctl --os click --el insp.tab:doc)"; echo "  $r"
[[ "$(jget hit <<<"$r")" == '"insp.tab:doc"' ]] && ok "os click hit insp.tab:doc (rect $(jget rect <<<"$r"))" || bad "hit: $r"
[[ "$(jget state_after.inspector_tab <<<"$r")" == '"design.html"' ]] && ok "state_after.inspector_tab = design.html" || bad "state_after: $r"
r="$(ctl --os keys '<D-k>')"; echo "  $r"
[[ "$(jget state_after.palette_open <<<"$r")" == true ]] && ok "os ⌘K opened the palette (state_after.palette_open)" || bad "palette: $r"
r="$(ctl --os keys '<Esc>')"
[[ "$(jget state_after.palette_open <<<"$r")" == false ]] && ok "os Esc closed it" || bad "esc: $r"
screencapture -x "$ROOT/docs/img/os-e2e/after.png" 2>/dev/null
stop_app
tail -5 "$W/app.log" | sed 's/^/  app: /'
echo "os-e2e: $pass passed, $fail failed"
exit $(( fail > 0 ))
