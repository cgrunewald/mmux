#!/usr/bin/env bash
# Z10 e2e: `mmux ctl --os` posts REAL system-wide CGEvents (cursor moves, clicks, keys) at the app's
# on-screen window. VM ONLY (scripts/vm-run.sh 'scripts/os-e2e.sh') — never on the host Mac.
# 1. grants the Accessibility permission to mmux.app inside the guest (system TCC.db; ssh has FDA there)
# 2. launches the app on screen via LaunchServices (so the app, not sshd, is the TCC-responsible process)
# 3. --os without `[ctl] os_input` is refused; with it, clicks/keys by element id and checks state_after
# 4. paste (p10, CONTRACTS §11): real ⌘V into the focused pane: text-only → the text (never through
#    PasteBridge); an image → PasteBridge → upload to the pane's (fake) machine → its path typed, same sha.
#    OS_E2E_ONLY=paste runs only this part.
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
START_ENV=()   # extra `--env K=V` for open(1)
start_app() {  # $1 = config.toml body
  mkdir -p "$W/cfg"; printf '%s\n' "$1" > "$W/cfg/config.toml"; rm -f "$SOCK"
  open -n "$APP" --stdout "$W/app.log" --stderr "$W/app.log" --env "MMUX_CONFIG=$W/cfg/config.toml" ${START_ENV[@]+"${START_ENV[@]}"} --args --size 900x620 --fixture "$FIX" --config "$W/cfg" --data "$W/data" --ctl-socket "$SOCK"
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
  APPPID="$(pgrep -n -f "$APP/Contents/MacOS/mmux --fixture")"
  sleep 1.5
}
stop_app() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; for _ in $(seq 1 50); do kill -0 "$APPPID" 2>/dev/null || break; sleep 0.1; done; APPPID=""; }
ctl() { MMUX_CTL="$SOCK" "$CTL" --agent os-e2e "$@" 2>&1; }
# JSON field from a ctl reply (`a.b.c`; the guest has no python): JXA
jget() { local k="$1" j; j="$(cat)"; osascript -l JavaScript -e 'function run(a){var d;try{d=JSON.parse(a[1])}catch(e){return "null"};var r=(d&&d.result!==undefined)?d.result:d;a[0].split(".").forEach(function(k){r=(r&&typeof r==="object")?r[k]:undefined});return JSON.stringify(r===undefined?null:r)}' "$k" "$j" 2>/dev/null; }

if [[ "${OS_E2E_ONLY:-}" != paste ]]; then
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
fi

# 4. paste: real ⌘V (CGEvents) into the fixture's focused pane (a fake host's echo shell): text, then an
#    image. The pasteboard written here is the guest's (VM only). Bracketing (mode 2004) can't be seen in a
#    fixture pane (the echo shell's ESC[200~ is swallowed by the terminal): `core.paste`, which text ⌘V calls,
#    is checked bracketed/raw against a real mmuxd pane in crates/mmux-ffi/tests/paste_e2e.rs.
pane_text() { ctl read-pane focused | tr -d '\n' | perl -pe 's/\\n//g'; }
wait_pane() { # <needle> [tries]: until the focused pane shows it (prints the pane text)
  local t=""; for _ in $(seq 1 "${2:-40}"); do t="$(pane_text)"; [[ "$t" == *"$1"* ]] && break; sleep 0.25; done; printf '%s' "$t"
}
START_ENV=(--env MMUX_DEBUG_PASTE=1)
start_app $'[ctl]\nos_input = true'
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
ctl click --el sheet.connect.cancel >/dev/null; sleep 0.5
n_bridge() { grep -c 'paste: [0-9]* item' "$W/app.log" 2>/dev/null || true; }
# 4a. text-only ⌘V: the text is typed into the focused pane, once, and never goes through PasteBridge
printf 'mmuxTextPaste42' | pbcopy
n0="$(n_bridge)"
r="$(ctl --os keys '<D-v>')"; echo "  ⌘V text: ${r:0:100}"
t="$(wait_pane 'mmuxTextPaste42')"
[[ "$(grep -o 'mmuxTextPaste42' <<<"$t" | wc -l | tr -d ' ')" == 1 ]] && ok "text ⌘V typed the pasteboard text into the focused pane (once)" || bad "text ⌘V: pane: ${t: -200}"
[[ "$(n_bridge)" == "$n0" ]] && ok "text ⌘V did not go through PasteBridge" || bad "text ⌘V went through PasteBridge"
# 4b. an image → PasteBridge → upload to the pane's (fake) machine → its path typed; same bytes
osascript -e "set the clipboard to (read (POSIX file \"$ROOT/app/Resources/brand/icon-1024.png\") as «class PNGf»)"
n0="$(n_bridge)"
r="$(ctl --os keys '<D-v>')"; echo "  ⌘V image: ${r:0:100}"
t="$(wait_pane 'pasted.png' 60)"
[[ "$(n_bridge)" -gt "$n0" ]] && ok "image ⌘V went through PasteBridge ($(grep 'paste: [0-9]* item' "$W/app.log" | tail -1))" || bad "image ⌘V: no PasteBridge paste in app.log"
p="$(grep -o '/[^ ]*mmux-fake-paste-[^ ]*pasted\.png' <<<"$t" | tail -1)"
[[ -n "$p" && -f "$p" ]] && ok "the pane got the uploaded path: $p" || bad "image ⌘V: no uploaded path in the pane: ${t: -300}"
[[ -n "$p" && -f "$p" && "$(shasum -a 256 < "$p" | cut -d' ' -f1)" == "$(shasum -a 256 < "$ROOT/app/Resources/brand/icon-1024.png" | cut -d' ' -f1)" ]] \
  && ok "uploaded bytes have the pasteboard image's sha256" || bad "uploaded file sha differs from the pasteboard PNG"
[[ "$(grep -o 'mmuxTextPaste42' <<<"$t" | wc -l | tr -d ' ')" == 1 ]] && ok "the image ⌘V typed no text" || bad "image ⌘V also typed the old text"
screencapture -x "$ROOT/docs/img/os-e2e/paste.png" 2>/dev/null
stop_app
echo "os-e2e: $pass passed, $fail failed"
exit $(( fail > 0 ))
