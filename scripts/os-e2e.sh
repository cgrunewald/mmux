#!/usr/bin/env bash
# Z10 e2e: `mmux ctl --os` posts REAL system-wide CGEvents (cursor moves, clicks, keys) at the app's
# on-screen window. VM ONLY (scripts/vm-run.sh 'scripts/os-e2e.sh') — never on the host Mac.
# 1. grants the Accessibility permission to mmux.app inside the guest (system TCC.db; ssh has FDA there)
# 2. launches the app on screen via LaunchServices (so the app, not sshd, is the TCC-responsible process)
# 3. --os without `[ctl] os_input` is refused; with it, clicks/keys by element id and checks state_after
# 4. paste (p10, CONTRACTS §11): real ⌘V into the focused pane: text-only → the text (never through
#    PasteBridge); an image → PasteBridge → upload to the pane's (fake) machine → its path typed, same sha.
#    OS_E2E_ONLY=paste|agents|fields|notify|webpane|webtype runs only that part.
# 5. agents: the Agents tab with a real keyboard and wheel. 6. fields: ⌘V into palette / picker / code, drops.
# 7. notify: the notification permission prompt answered with real clicks (Don't Allow, then Allow), a needs-you
#    notification delivered and clicked (focuses its pane), the Dock badge read back (NSApp.dockTile via ctl
#    state .native, the Dock's own AX badge, a Dock screenshot); denied: the in-app toast and the drawn badge.
# 8. webpane: an app panel as a pane; real ⌃S keys and clicks move focus in and out of it (docs/apps.md §8).
# 9. webtype: real typing into a web pane's <input>/<textarea> (shift, symbols, ⌫, arrows, j/k, ⌘V, Enter) reaches
#    the page (read back through the fixture fleet's request log) and never the terminal; ⌘A/⌘C/⌘Z work; ⌃S still leaves.
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: --os posts real input; run it in the VM: scripts/vm-run.sh '$0'" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="${OS_E2E_APP:-$ROOT/app/build/mmux.app}"   # OS_E2E_APP=/Applications/mmux.app: the signed DMG build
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
# parts other than 7 never ask for notification permission (its banner would sit over the inspector's tabs)
ALERT_ENV=(--env MMUX_ALERTS=log --env "MMUX_ALERT_LOG=$W/alerts.log")
start_app() {  # $1 = config.toml body
  mkdir -p "$W/cfg"; printf '%s\n' "$1" > "$W/cfg/config.toml"; rm -f "$SOCK"
  open -n "$APP" --stdout "$W/app.log" --stderr "$W/app.log" --env "MMUX_CONFIG=$W/cfg/config.toml" ${ALERT_ENV[@]+"${ALERT_ENV[@]}"} ${START_ENV[@]+"${START_ENV[@]}"} --args --size 900x620 --fixture "$FIX" --config "$W/cfg" --data "$W/data" --ctl-socket "$SOCK"
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
  APPPID="$(pgrep -n -f "$APP/Contents/MacOS/mmux --size")"   # (was `mmux --fixture`: never matched, every app leaked)
  sleep 1.5
}
stop_app() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; for _ in $(seq 1 50); do kill -0 "$APPPID" 2>/dev/null || break; sleep 0.1; done
  [[ -n "$APPPID" ]] && kill -0 "$APPPID" 2>/dev/null && { echo "  app $APPPID ignored SIGTERM: killed"; kill -9 "$APPPID"; }; APPPID=""; }
ctl() { MMUX_CTL="$SOCK" "$CTL" --agent os-e2e "$@" 2>&1; }
# JSON field from a ctl reply (`a.b.c`; the guest has no python): JXA
jget() { local k="$1" j; j="$(cat)"; osascript -l JavaScript -e 'function run(a){var d;try{d=JSON.parse(a[1])}catch(e){return "null"};var r=(d&&d.result!==undefined)?d.result:d;a[0].split(".").forEach(function(k){r=(r&&typeof r==="object")?r[k]:undefined});return JSON.stringify(r===undefined?null:r)}' "$k" "$j" 2>/dev/null; }

if [[ -z "${OS_E2E_ONLY:-}" ]]; then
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
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == paste ]]; then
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
fi

# 5. the Agents tab with a real keyboard and wheel (fixtures/agents.json + 32 more agents so the list scrolls):
#    ↑/↓ move the selection (AppKit offers arrows to performKeyEquivalent first: they used to reach core and the
#    selection never moved), Enter focuses that row's pane, Esc gives the keyboard back to the pane, a selection
#    past the bottom scrolls into view, and the wheel scrolls the list (no view took real wheel events).
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == agents ]]; then
MANY="$W/agents-many.json"
{ printf '{"base": "%s", "panes": {' "$ROOT/crates/mmux-ffi/fixtures/agents.json"
  for i in $(seq 0 31); do printf '%s"many%02d": {"host": "atlas", "session": "main", "program": "claude", "output": "$ "}' "$([[ $i == 0 ]] || echo ,)" "$i"; done
  printf '}, "agents": ['
  for i in $(seq 0 31); do printf '%s{"pane": "many%02d", "app": "claude", "state": "idle", "source": "process", "age_ms": %d}' "$([[ $i == 0 ]] || echo ,)" "$i" $((900000 + i * 1000)); done
  printf ']}\n'; } > "$MANY"
# the fixture's `agents` replace the base's: keep the base rows too (blocked / working / done first)
osascript -l JavaScript -e 'function run(a){var fm=$.NSFileManager.defaultManager;function rd(p){return JSON.parse($.NSString.stringWithContentsOfFileEncodingError(p,4,null).js)}
  var m=rd(a[0]),b=rd(a[1]);m.agents=b.agents.concat(m.agents);$(JSON.stringify(m)).writeToFileAtomicallyEncodingError(a[0],true,4,null)}' "$MANY" "$ROOT/crates/mmux-ffi/fixtures/agents.json"
FIX_SAVE="$FIX"; FIX="$MANY"
start_app $'[ctl]\nos_input = true'
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
ctl click --el sheet.connect.cancel >/dev/null; sleep 0.5
rows() { ctl find 'id:insp.agents.row:*' | grep -o '"id":"insp.agents.row:[^"]*"' | cut -d'"' -f4; }
focused() { ctl panes | perl -ne 'for (split /\},\{/) { print "$1\n" if /"focused":true/ && /"id":"([^"]*)"/ }' | head -1; }
ctl run 'agents open' >/dev/null; sleep 1
want="$(rows | sed -n 2p)"; want="${want#insp.agents.row:}"
ctl --os keys '<Down>' >/dev/null; ctl --os keys '<Down>' >/dev/null; sleep 0.3
ctl --os keys '<CR>' >/dev/null; sleep 0.8
got="$(focused)"
[[ -n "$want" && "$got" == "$want" ]] && ok "↓ ↓ ⏎ in the Agents tab focused the 2nd row's pane" || bad "↓↓⏎ focused ${got:-none}, want the 2nd row ${want:-?}"
ctl run 'agents open' >/dev/null; sleep 0.6
r="$(ctl --os keys '<Esc>')"
[[ "$(jget state_after.focus <<<"$r")" == '"pane"' ]] && ok "Esc in the Agents tab gives the keyboard back to the pane" || bad "Esc: focus $(jget state_after.focus <<<"$r")"
# keyboard past the bottom: the selected last row is on screen (rows scrolled out have no rect in find), ⏎ focuses it
ctl run 'agents open' >/dev/null; sleep 0.6
for _ in $(seq 1 40); do ctl --os keys '<Down>' >/dev/null; done; sleep 0.4   # 38 rows: clamps at the last
last="$(rows | tail -1)"; last="${last#insp.agents.row:}"
screencapture -x "$ROOT/docs/img/os-e2e/agents-scrolled.png" 2>/dev/null
ctl find 'id:insp.agents.row:*' | grep -q "\"id\":\"insp.agents.row:$last\"[^{}]*\"rect\":{" && ok "the selection past the bottom scrolled into view" || bad "selected last row $last is not on screen"
ctl --os keys '<CR>' >/dev/null; sleep 0.8
[[ "$(focused)" == "$last" ]] && ok "⏎ on the scrolled-to row focused its pane" || bad "⏎ after scrolling focused $(focused), want $last"
# the wheel: the first row moves up
ctl run 'agents open' >/dev/null; sleep 0.6
sx="$(ctl find 'id:insp.agents.row:*' | grep -o '"x":[0-9.]*' | head -1 | cut -d: -f2)"; sx="${sx%.*}"; sx=$(( ${sx:-600} + 60 ))
# the first row on screen (rows scrolled out have no rect) and its y
top() { ctl find 'id:insp.agents.row:*' | perl -ne 'while (/"id":"(insp\.agents\.row:[^"]*)"[^{}]*"rect":\{[^}]*"y":([0-9.]+)/g) { print "$1 $2"; exit }'; }
y0="$(top)"; ctl --os scroll "$sx" 300 0 -400 >/dev/null; sleep 0.6
y1="$(top)"; ctl --os scroll "$sx" 300 0 800 >/dev/null; sleep 0.6
y2="$(top)"
[[ -n "$y0" && ( "$y0" != "$y1" || "$y1" != "$y2" ) ]] && ok "a real wheel scrolls the Agents list (${y0##* } → ${y1##* } → ${y2##* })" || bad "the wheel did not scroll the Agents list (${y0##* } → ${y1##* } → ${y2##* })"
stop_app
FIX="$FIX_SAVE"
fi

# 6. ⌘V into the palette, the resource picker and the connect sheet's code: the text goes into the field
#    (the palette used to close, the picker and the code boxes stayed empty); a drag from another app
#    (app/build/os-e2e-dragsrc.app: a file with a space and an image, then raw PNG data) uploads and types the paths.
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == fields ]]; then
START_ENV=(--env MMUX_DEBUG_PASTE=1)
start_app $'[ctl]\nos_input = true'
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
printf '48 29 13\n' | pbcopy
ctl --os click --el sheet.connect.otp >/dev/null; sleep 0.3
ctl --os keys '<D-v>' >/dev/null; sleep 0.3
screencapture -x "$ROOT/docs/img/os-e2e/otp-paste.png" 2>/dev/null
ctl --os keys '<CR>' >/dev/null
for _ in $(seq 1 30); do st="$(ctl state --path hosts.prod-box.state)"; [[ "$st" == *'"connected"'* ]] && break; sleep 0.2; done
[[ "$st" == *'"connected"'* ]] && ok "⌘V of a code (\"48 29 13\") filled the connect sheet's boxes; ⏎ connected" || bad "OTP ⌘V: prod-box $st"
printf 'agents open' | pbcopy
ctl --os keys '<D-k>' >/dev/null; sleep 0.4
r="$(ctl --os keys '<D-v>')"
q="$(ctl state | grep -o '"query":"[^"]*"' | head -1)"
[[ "$(jget state_after.palette_open <<<"$r")" == true && "$q" == '"query":"agents open"' ]] && ok "⌘V in the palette typed into its field ($q)" || bad "palette ⌘V: open=$(jget state_after.palette_open <<<"$r") $q"
ctl --os keys '<Esc>' >/dev/null; sleep 0.3
printf 'design' | pbcopy
ctl --os keys '<C-s>o' >/dev/null; sleep 0.5
ctl --os keys '<D-v>' >/dev/null; sleep 0.5
screencapture -x "$ROOT/docs/img/os-e2e/picker-paste.png" 2>/dev/null
pq="$(ctl state | grep -o '"picker":{"query":"[^"]*"\|"query":"design"' | head -1)"
[[ "$pq" == *design* ]] && ok "⌘V in the resource picker typed into its query" || bad "picker ⌘V: no 'design' query in state"
ctl --os keys '<Esc>' >/dev/null; sleep 0.3
DRAG="$ROOT/app/build/os-e2e-dragsrc.app"
if [[ -x "$DRAG/Contents/MacOS/dragsrc" ]]; then
  for svc in kTCCServiceAccessibility kTCCServicePostEvent; do
    for c in "$DRAG/Contents/MacOS/dragsrc|1" "dev.mmux.os-e2e.dragsrc|0"; do
      echo "$PW" | sudo -S -p '' sqlite3 "$TCC" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$svc','${c%|*}',${c#*|},2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));"
    done
  done
  drag() { rm -f "$W/drag.log"; open -n -W "$DRAG" --stdout "$W/drag.log" --stderr "$W/drag.log" --args "$@"; cat "$W/drag.log"; }
  fp="$(ctl find 'id:pane:* state:focused' | grep -o '"id":"pane:[^"]*"' | head -1 | cut -d'"' -f4)"
  cp "$ROOT/app/Resources/brand/icon-1024.png" "$W/drop me.png"; printf 'notes\n' > "$W/notes.txt"
  ctl --os move --el "$fp" >/dev/null; sleep 0.3
  d="$(drag "$W/drop me.png" "$W/notes.txt")"; echo "  dragsrc: $(tr '\n' ' ' <<<"$d")"
  t="$(wait_pane 'notes.txt' 40)"
  [[ "$d" == *"operation=1"* && "$t" == *dropme.png* && "$t" == *notes.txt* ]] && ok "a Finder-style drag of 2 files onto the pane typed both uploaded paths" || bad "file drop: ${t: -300}"
  ctl --os move --el "$fp" >/dev/null; sleep 0.3
  n0="$(grep -o 'pasted.png' <<<"$t" | wc -l | tr -d ' ')"
  d="$(drag --png "$ROOT/app/Resources/brand/icon-1024.png")"
  sleep 2; t="$(pane_text)"
  [[ "$d" == *"operation=1"* && "$(grep -o 'pasted.png' <<<"$t" | wc -l | tr -d ' ')" -gt "$n0" ]] && ok "a drag of PNG data (browser image) uploaded it and typed its path" || bad "png drop: $d ${t: -200}"
  screencapture -x "$ROOT/docs/img/os-e2e/drop.png" 2>/dev/null
else
  bad "no app/build/os-e2e-dragsrc.app (scripts/build-app.sh builds it)"
fi
stop_app
fi
# 7. notifications (VM only: resets the guest's notification record for dev.mmux.app in usernoted's prefs, so
#    every run starts at "not determined" like a first launch). The banner and the Dock are other processes:
#    app/build/os-e2e-axprobe reads their AX trees (where to click, the Dock's badge); the clicks are `ctl --os`
#    (real events; ctl reports "did not receive" because the click lands in Notification Center, not mmux).
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == notify ]]; then
AXP="$ROOT/app/build/os-e2e-axprobe"
NCUI=com.apple.notificationcenterui
UNP="$HOME/Library/Group Containers/group.com.apple.usernoted/Library/Preferences/group.com.apple.usernoted.plist"
SHOTS="$ROOT/docs/img/os-e2e"; mkdir -p "$SHOTS"
R=/usr/libexec/sshd-keygen-wrapper   # the ssh session's TCC-responsible process: AX reads + screenshots
for svc in kTCCServiceAccessibility kTCCServiceScreenCapture; do
  echo "$PW" | sudo -S -p '' sqlite3 "$TCC" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$svc','$R',1,2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));"
  echo "$PW" | sudo -S -p '' sqlite3 "$TCC" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$svc','com.apple.sshd-session',0,2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));"
done
echo "$PW" | sudo -S -p '' killall tccd 2>/dev/null; killall tccd 2>/dev/null; sleep 1
nc_forget() {  # drop usernoted's record of dev.mmux.app: the next request is a first-launch prompt. Written through
  # cfprefsd (NSUserDefaults on the plist's path), never the file: cfprefsd's cache would put the old record back
  killall usernoted 2>/dev/null; sleep 0.5
  osascript -l JavaScript -e 'function run(a){var u=$.NSUserDefaults.alloc.initWithSuiteName(a[0]);var apps=u.arrayForKey("apps");if(!apps.js)return "no apps";var keep=$.NSMutableArray.array;for(var i=0;i<apps.count;i++){var x=apps.objectAtIndex(i);if(x.objectForKey("bundle-id").js!="dev.mmux.app")keep.addObject(x)};u.setObjectForKey(keep,"apps");u.synchronize;return apps.count+" -> "+keep.count}' "${UNP%.plist}"
  killall usernoted 2>/dev/null; sleep 2
}
ax_wait() { local r=""; for _ in $(seq 1 "${3:-40}"); do r="$("$AXP" find "$1" "$2" 2>/dev/null)" && break; sleep 0.25; done; printf '%s' "$r"; }
osclick() {  # <x y w h> global AX rect: a real click at its center (window coordinates for ctl)
  local wx wy _w _h; read -r wx wy _w _h <<<"$("$AXP" window "$APPPID")"
  ctl --os click $(( $1 + $3 / 2 - wx )) $(( $2 + $4 / 2 - wy )) >/dev/null
}
oshover() {  # <x y w h>: the pointer glides in from the left (one jump into a banner doesn't always show its buttons)
  local wx wy _w _h i; read -r wx wy _w _h <<<"$("$AXP" window "$APPPID")"
  for i in 0 1 2 3 4 5 6; do ctl --os move $(( $1 - 120 + i * ($3 / 2 + 120) / 6 - wx )) $(( $2 + $4 / 2 - wy )) >/dev/null; sleep 0.05; done
}
answer() {  # Allow | Don’t Allow [shot]: the permission banner's Options menu, with real clicks
  local b o m; b="$(ax_wait $NCUI 'Notifications may include' 60)"
  [[ -n "$b" ]] || { echo "  no permission banner"; return 1; }
  sleep 1.5   # it slides in from the right edge: read its rect again once it's still
  [[ -n "${2:-}" ]] && screencapture -x "$SHOTS/$2.png" 2>/dev/null
  for _ in 1 2 3; do   # Options shows while the pointer is over the banner
    b="$("$AXP" find $NCUI 'Notifications may include')" || { echo "  the permission banner went away"; return 1; }
    oshover $b; sleep 0.8
    o="$(ax_wait $NCUI Options 8)"; [[ -n "$o" ]] && break
    ctl --os move 20 300 >/dev/null; sleep 0.3
  done
  [[ -n "$o" ]] || { echo "  no Options button"; "$AXP" tree $NCUI | sed -n 1,12p; return 1; }
  osclick $o; sleep 0.8
  m="$("$AXP" find $NCUI "$1" AXMenuItem)"; [[ -n "$m" ]] || { echo "  no menu item $1"; return 1; }
  osclick $m; sleep 1.5
}
native() { ctl state --path "native.$1" | tr -d '"'; }
dock_shot() {  # <name>: the Dock's right end, where the running mmux sits
  screencapture -x "$W/full.png" 2>/dev/null && sips -c 120 520 --cropOffset 1320 1400 "$W/full.png" --out "$SHOTS/$1.png" >/dev/null 2>&1
}
alert_key() { perl -MJSON::PP -ne 'print decode_json($1)->{key}, "\n" if /agent alert (\{.*\})$/' "$W/app.log" | tail -1; }
[[ -x "$AXP" ]] || bad "no $AXP (scripts/build-app.sh builds it)"
ALERT_ENV=(); START_ENV=(--env MMUX_DEBUG_AGENTS=1)
FIX_SAVE="$FIX"; FIX="$ROOT/crates/mmux-ffi/fixtures/agents.json"   # its script flips ledger (atlas) to blocked at 0.8 s
# other copies of dev.mmux.app (the DMG install, the dev build): a notification click opens the bundle id, and
# LaunchServices may pick (and launch) one of them instead of activating this one. Unregistered for part 7.
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
OTHERS=(); for p in /Applications/mmux.app "$ROOT/app/build/mmux.app"; do [[ -d "$p" && "$p" != "$APP" ]] && OTHERS+=("$p"); done
for p in ${OTHERS[@]+"${OTHERS[@]}"}; do "$LSREG" -u "$p" 2>/dev/null; done
"$LSREG" -f "$APP"

# 7a. first launch, Don't Allow: no banner for needs-you; the toast says how to turn them on; the Dock still badges
pkill -x mmux 2>/dev/null; sleep 0.5   # a leftover mmux would share the bundle's notifications and Dock tile
nc_forget
start_app $'[ctl]\nos_input = true'
ax_wait $NCUI 'Notifications may include' 60 >/dev/null   # (the first settings read can take seconds after usernoted restarts)
for _ in $(seq 1 40); do [[ "$(native notifications)" != off && -n "$(native notifications)" ]] && break; sleep 0.25; done
[[ "$(native notifications)" == not-determined ]] && ok "first launch asks: native.notifications = not-determined" || { bad "first launch: native $(ctl state --path native)"; grep 'notifications:' "$W/app.log"; }
answer 'Don’t Allow' || bad "could not answer the permission banner (Don’t Allow)"
for _ in $(seq 1 20); do [[ "$(native notifications)" == denied ]] && break; sleep 0.25; done
[[ "$(native notifications)" == denied ]] && ok "Don’t Allow (real clicks) → native.notifications = denied" || bad "after Don’t Allow: $(ctl state --path native)"
grep -q 'alert not shown' "$W/app.log" && ok "the needs-you alert waiting on the prompt was dropped, and logged" || bad "no dropped-alert log line"
ctl state --path toasts | grep -q 'Notifications are off for mmux' && ok "denied: the in-app toast says notifications are off and where to turn them on" || bad "denied: no toast: $(ctl state --path toasts)"
want="$(ctl agents | grep -o '"badge":"[^"]*"' | cut -d'"' -f4)"
[[ -n "$want" && "$(native dock_badge)" == "$want" && "$(native dock_badge_drawn)" == true ]] \
  && ok "denied: the Dock badge \"$want\" (= ctl agents .badge) is drawn into the tile (native.dock_badge_drawn)" || bad "denied badge: want $want, native $(ctl state --path native)"
sleep 1; dock_shot notify-dock-denied
"$AXP" find $NCUI 'needs you' >/dev/null && bad "denied: a needs-you banner was shown" || ok "denied: no notification banner"
stop_app

# 7b. Allow: the alert that waited on the prompt is delivered; the Dock badge is macOS's own
nc_forget
start_app $'[ctl]\nos_input = true'
answer Allow notify-prompt || bad "could not answer the permission banner (Allow)"
for _ in $(seq 1 20); do [[ "$(native notifications)" == authorized ]] && break; sleep 0.25; done
[[ "$(native notifications)" == authorized ]] && ok "Allow (real clicks) → native.notifications = authorized" || bad "after Allow: $(ctl state --path native)"
n="$(ax_wait $NCUI 'Codex needs you' 40)"
[[ -n "$n" ]] && ok "the needs-you notification was delivered (banner \"Codex needs you\" at $n)" || bad "no needs-you banner after Allow"
t="$("$AXP" tree $NCUI)"   # (not piped into grep -q: pipefail + SIGPIPE)
[[ "$t" == *'main · atlas · approval: apply patch'* ]] && ok "its body names session · machine · detail" || bad "banner body: $(grep -i 'needs you' <<<"$t" | head -2)"
screencapture -x "$SHOTS/notify-banner.png" 2>/dev/null
want="$(ctl agents | grep -o '"badge":"[^"]*"' | cut -d'"' -f4)"
for _ in $(seq 1 20); do got="$("$AXP" dock mmux)"; [[ -n "$got" ]] && break; sleep 0.25; done
[[ -n "$want" && "$(native dock_badge)" == "$want" && "$(native dock_badge_drawn)" == false ]] && ok "NSApp.dockTile.badgeLabel = \"$want\" = ctl agents .badge (not drawn)" || bad "badgeLabel: want $want, native $(ctl state --path native)"
[[ "$got" == "$want" ]] && ok "the Dock shows badge \"$got\" on mmux (Dock AX)" || bad "Dock AX badge \"$got\", want \"$want\""
dock_shot notify-dock
stop_app

# 7c. click: a fresh launch (permission kept) posts the needs-you again; a real click on the banner focuses the
#     pane (ledger, on atlas, in workspace 2 while 1 is shown) and brings mmux forward
start_app $'[ctl]\nos_input = true'
n="$(ax_wait $NCUI 'Codex needs you' 60)"
key="$(alert_key)"
before="$(ctl state --path focused_pane | tr -d '"')"
if [[ -n "$n" && -n "$key" ]]; then
  sleep 1   # sliding in
  for _ in 1 2; do   # one retry when the banner moved under the click
    n="$("$AXP" find $NCUI 'Codex needs you')" || break
    osclick $n; sleep 1.5
    grep -q 'notifications: clicked' "$W/app.log" && break
  done
  fp="$(ctl state --path focused_pane | tr -d '"')"
  [[ "${fp##*/}" == "${key##*/}" && "$fp" == atlas/* && "$before" != "$fp" ]] && ok "clicking the notification focused its pane ($fp, was $before)" || bad "click focused $fp (was $before), want pane ${key##*/} on atlas"
  [[ "$(ctl state --path current_workspace | tr -d '"')" == 2 ]] && ok "…in its workspace (2)" || bad "workspace $(ctl state --path current_workspace)"
  grep -q 'notifications: clicked' "$W/app.log" && ok "the click reached mmux's notification delegate" || bad "no delegate click in app.log"
  [[ "$(pgrep -x mmux | wc -l | tr -d ' ')" == 1 ]] && ok "the click activated this mmux (no second instance)" || bad "the click launched another mmux: $(pgrep -fl 'MacOS/mmux( |$)')"
  screencapture -x "$SHOTS/notify-clicked.png" 2>/dev/null
else
  bad "7c: no banner ($n) or no alert key ($key)"
fi
stop_app
pkill -x mmux 2>/dev/null
for p in ${OTHERS[@]+"${OTHERS[@]}"}; do "$LSREG" -f "$p"; done
FIX="$FIX_SAVE"; ALERT_ENV=(--env MMUX_ALERTS=log --env "MMUX_ALERT_LOG=$W/alerts.log"); START_ENV=()
fi
# 8. web panes (docs/apps.md §8): beads-fleet's board as a pane next to a terminal (fixtures/apps-real.json), on
#    screen with real keys: the page has the keyboard, a real ⌃S k / ⌃S j still moves focus out of and back into
#    the web pane (the prefix goes to mmux first), and a real click on the unfocused web pane focuses it.
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == webpane ]]; then
FIX_SAVE="$FIX"; FIX="$ROOT/crates/mmux-ffi/fixtures/apps-real.json"
start_app $'[ctl]\nos_input = true'
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
ctl click --el sheet.connect.cancel >/dev/null; sleep 0.5
fp() { ctl state --path focused_pane | tr -d '"'; }
term="$(fp)"
r="$(ctl run 'open app:beads-fleet/board --split down')"; echo "  $r"   # down: the 900-wide window has no room right
for _ in $(seq 1 50); do [[ "$(fp)" == web/* ]] && break; sleep 0.1; done
web="$(fp)"
[[ "$web" == web/* ]] && ok "open app:beads-fleet/board --split down focused a web pane ($web)" || bad "focused $web after open, want web/*"
r="$(ctl find 'id:webpane:*')"
[[ "$r" == *'"id":"webpane:beads-fleet/board"'* ]] && ok "the web pane's page is in the element tree" || bad "no webpane:beads-fleet/board: $r"
sleep 2.5   # the board's first bridge replies
mkdir -p "$ROOT/docs/img/os-e2e"; screencapture -x "$ROOT/docs/img/os-e2e/web-pane.png" 2>/dev/null
# keys the page does not use (no field focused) come back up from WebKit; they used to bounce between the root
# view and the page until the stack overflowed and the app crashed (first seen typing `@` into Pinboard)
ctl --os keys '@`' >/dev/null; sleep 0.8
[[ "$(fp)" == "$web" ]] && ok "keys the page does not use leave the app running, the web pane focused" || bad "after unused keys: focused $(fp)"
ctl --os keys '<C-s>k' >/dev/null; sleep 0.6
[[ "$(fp)" == "$term" ]] && ok "real ⌃S k with the page focused moved focus to the terminal ($term)" || bad "⌃S h from the web pane: focused $(fp), want $term"
screencapture -x "$ROOT/docs/img/os-e2e/web-pane-left.png" 2>/dev/null
ctl --os keys '<C-s>j' >/dev/null; sleep 0.6
[[ "$(fp)" == "$web" ]] && ok "real ⌃S j moved focus back into the web pane" || bad "⌃S j: focused $(fp), want $web"
ctl --os keys '<C-s>k' >/dev/null; sleep 0.6
ctl --os click --el "pane:$web" >/dev/null; sleep 0.6
[[ "$(fp)" == "$web" ]] && ok "a real click on the unfocused web pane focused it" || bad "click on pane:$web: focused $(fp)"
ctl --os keys '<C-s>k' >/dev/null; sleep 0.6
[[ "$(fp)" == "$term" ]] && ok "…and ⌃S k after the click (the page had the keyboard) left it again" || bad "⌃S k after the click: focused $(fp), want $term"
ctl run 'web-pane dock' >/dev/null 2>&1   # (focused is the terminal: a toast, nothing moves)
ctl --os keys '<C-s>j' >/dev/null; sleep 0.4
ctl run 'web-pane dock' >/dev/null; sleep 0.6
r="$(ctl find 'id:apppanel:*')"
[[ "$r" == *'"id":"apppanel:beads-fleet/board"'* && "$(fp)" == "$term" ]] && ok "web-pane dock moved the board back into the inspector" || bad "dock: $(fp) / $r"
screencapture -x "$ROOT/docs/img/os-e2e/web-pane-docked.png" 2>/dev/null
stop_app
FIX="$FIX_SAVE"
fi
# 9. webtype: real keystrokes into a web pane's fields (fixtures/apps-typer.json, fixtures/apps/typer/). The page
#    sends every edit over the bridge (`echo typed {field, value}`); the fixture fleet records it and
#    `ctl apps requests typer` reads it back, so this checks what the page's field really holds.
if [[ -z "${OS_E2E_ONLY:-}" || "${OS_E2E_ONLY:-}" == webtype ]]; then
FIX_SAVE="$FIX"; FIX="$ROOT/crates/mmux-ffi/fixtures/apps-typer.json"
START_ENV=()
start_app $'[ctl]\nos_input = true'
[[ -S "$SOCK" ]] || { echo "app did not start"; exit 1; }
ctl click --el sheet.connect.cancel >/dev/null; sleep 0.5
fp() { ctl state --path focused_pane | tr -d '"'; }
# the last value the page reported for field $1 ("" if none yet)
typed() { ctl apps requests typer | osascript -l JavaScript -e 'function run(a){var d;try{d=JSON.parse(a[1])}catch(e){return ""};var r=(d&&d.result!==undefined)?d.result:d;var v="";(r||[]).forEach(function(x){if(x.data&&x.data.field===a[0])v=x.data.value});return v}' "$1" "$(cat)" 2>/dev/null; }
want() { # <field> <value> <what>: wait for the page to report it
  local v=""; for _ in $(seq 1 60); do v="$(typed "$1")"; [[ "$v" == "$2" ]] && break; sleep 0.1; done
  [[ "$v" == "$2" ]] && ok "$3: $1 = $(printf %q "$2")" || { bad "$3: $1 = $(printf %q "$v"), want $(printf %q "$2")"; echo "  requests: $(ctl apps requests typer | head -c 600)"; }
}
term="$(fp)"
term_before="$(ctl read-pane focused | tr -d '\n')"
ctl run 'open app:typer/form --split down' >/dev/null
for _ in $(seq 1 50); do [[ "$(fp)" == web/* ]] && break; sleep 0.1; done
web="$(fp)"
[[ "$web" == web/* ]] && ok "typer opened as a web pane ($web)" || bad "focused $web, want web/*"
sleep 1.5   # page loaded, #title focused (autofocus + load handler)
ctl --os keys 'Buy milk 42!' >/dev/null
want title 'Buy milk 42!' "plain text with shift and symbols"
ctl --os keys '<BS><BS>' >/dev/null
want title 'Buy milk 4' "backspace edits the field"
ctl --os keys '<Left><Left>Xjk' >/dev/null
want title 'Buy milkXjk 4' "arrows move the caret; j and k (mmux keys after the prefix) are plain text here"
printf 'pasted!' | pbcopy
ctl --os keys '<D-v>' >/dev/null
want title 'Buy milkXjkpasted! 4' "⌘V pastes into the page's field"
ctl --os keys '<D-a><D-c>' >/dev/null; sleep 0.3
[[ "$(pbpaste)" == 'Buy milkXjkpasted! 4' ]] && ok "⌘A ⌘C copies the page's field" || bad "⌘A ⌘C: pasteboard = $(printf %q "$(pbpaste)")"
ctl --os keys 'done' >/dev/null
want title 'done' "typing over a ⌘A selection replaces it"
ctl --os keys '<D-z>' >/dev/null
v=""; for _ in $(seq 1 30); do v="$(typed title)"; [[ "$v" != done ]] && break; sleep 0.1; done
[[ "$v" != done ]] && ok "⌘Z undoes in the page ($(printf %q "$v"))" || bad "⌘Z: title still done"
ctl --os keys '<CR>line1<CR>line2' >/dev/null
want notes $'line1\nline2' "Enter reaches the page (moves to the textarea) and types newlines there"
screencapture -x "$ROOT/docs/img/os-e2e/web-pane-typing.png" 2>/dev/null
[[ "$(fp)" == "$web" ]] && ok "focus stayed in the web pane while typing" || bad "typing moved focus to $(fp)"
ctl --os keys '<C-s>k' >/dev/null; sleep 0.6
[[ "$(fp)" == "$term" ]] && ok "⌃S k after typing left the web pane" || bad "⌃S k after typing: focused $(fp), want $term"
term_after="$(ctl read-pane focused | tr -d '\n')"
[[ "$term_after" != *milk* && "$term_after" != *line1* && "$term_after" != *pasted* ]] && ok "nothing typed into the page reached the terminal" || bad "terminal got page keys: ${term_after: -200}"
[[ "$term_after" == "$term_before" ]] || echo "  (terminal text changed for another reason: ${term_after: -120})"
stop_app
FIX="$FIX_SAVE"
fi
echo "os-e2e: $pass passed, $fail failed"
exit $(( fail > 0 ))
