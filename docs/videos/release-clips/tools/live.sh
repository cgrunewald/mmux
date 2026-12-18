#!/bin/bash
# Guest only (scripts/vm-run.sh). The real mmux app, on screen, as the controller of a local test fleet:
# one `mmux daemon serve` per machine (mac is the app's own daemon; the others sit behind command
# connectors, as ssh hosts would). The app under test is installed for real and its panel opens in a pane.
#   scripts/vm-run.sh 'bash docs/videos/release-clips/tools/live.sh <pinboard|sonar|parcel|projects> [up|take]'
#   up:   bring the fleet up, install, open the panel, screenshot (a check run)
#   take: up, then the film's timed beats with a frame capture loop (docs/img/raw/live-<app>/)
set -Eeuo pipefail
[[ ${MMUX_IN_VM:-} == 1 ]] || { echo "guest only" >&2; exit 2; }
APPNAME=${1:?app}; MODE=${2:-up}
ROOT=$PWD
APP=$ROOT/app/build/mmux.app
CTL=$APP/Contents/MacOS/mmux-ctl
MMUX=$APP/Contents/Resources/bin/mmux
PW=${VM_PASSWORD:-lume}
NODES=(atlas omarchy beads-hub devbox-7)
APPDIR=$ROOT/examples/apps/$APPNAME; [[ $APPNAME == projects ]] && APPDIR=$ROOT/apps/projects
TOOLS=$ROOT/docs/videos/release-clips/tools
T=$(mktemp -d /tmp/film.XXXX); SOCK=$T/ctl.sock
OUT=$ROOT/docs/img/raw/live-$APPNAME; rm -rf "$OUT"; mkdir -p "$OUT"
BASE_PATH="$HOME/node/bin:/usr/bin:/bin:/usr/sbin:/sbin"
PIDS=(); APPPID=; OLDHOST=$(hostname)
log() { echo "[$(date +%T)] $*"; }
REC=
cleanup() {
  set +eE; trap - ERR
  if [[ -n "$REC" ]]; then kill -INT "$REC" 2>/dev/null; wait "$REC" 2>/dev/null; fi
  [[ -S "$SOCK" ]] && MMUX_CTL="$SOCK" "$CTL" shot "$OUT/zz-exit.png" --scale 2 >/dev/null 2>&1 || true
  [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null || true
  for p in ${PIDS[@]+"${PIDS[@]}"}; do kill "$p" 2>/dev/null || true; done
  echo "$PW" | sudo -S -p '' hostname "$OLDHOST" 2>/dev/null || true
  cp "$T"/*.log "$T"/*/*.log "$OUT/" 2>/dev/null || true
}
trap cleanup EXIT
trap 'echo "ERR line $LINENO: $BASH_COMMAND"' ERR
ctl() { MMUX_CTL="$SOCK" "$CTL" --agent film "$@" 2>&1; }
jget() { local k="$1" j; j="$(cat)"; osascript -l JavaScript -e 'function run(a){var d;try{d=JSON.parse(a[1])}catch(e){return "null"};var r=(d&&d.result!==undefined)?d.result:d;a[0].split(".").forEach(function(k){r=(r&&typeof r==="object")?r[k]:undefined});return JSON.stringify(r===undefined?null:r)}' "$k" "$j" 2>/dev/null; }

# Accessibility for real (--os) input, the display awake, the Mac named "mac"
TCC="/Library/Application Support/com.apple.TCC/TCC.db"
for svc in kTCCServiceAccessibility kTCCServicePostEvent; do
  for c in "dev.mmux.app|0" "$APP/Contents/MacOS/mmux|1"; do
    echo "$PW" | sudo -S -p '' sqlite3 "$TCC" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$svc','${c%|*}',${c#*|},2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));"
  done
done
nohup caffeinate -u -t 1200 >/dev/null 2>&1 &
echo "$PW" | sudo -S -p '' hostname mac
pkill -f "$APP/Contents/MacOS/mmux" 2>/dev/null || true

daemon() {  # <name>: its own HOME, node on PATH for app services
  local extra=(); [[ $APPNAME == projects && $1 == devbox-7 ]] && extra=("MMUX_CLAUDE_BIN=$TOOLS/bin/fake-claude" "FAKE_LOG=$T/fake-claude.log" "FAKE_SCRIPT=$STEPS")
  local d="$T/$1"; mkdir -p "$d/home/.local/bin"; ln -sf "$MMUX" "$d/home/.local/bin/mmuxd"; ln -sf "$MMUX" "$d/home/.local/bin/mmux"
  env -i HOME="$d/home" PATH="$d/home/.local/bin:$BASE_PATH" TMPDIR="$T" ${extra[@]+"${extra[@]}"} "$MMUX" daemon serve --socket "$d/d.sock" >"$d/mmuxd.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 1 200); do [[ -S "$d/d.sock" ]] && return 0; sleep 0.1; done
  echo "daemon $1 did not start: $(cat "$d/mmuxd.log")"; exit 1
}
# projects: the agent a desk starts is fake-claude (tools/bin, a scripted stand-in for Claude Code:
# it calls the project tools over MCP as the steps say, and draws each call)
STEPS=
if [[ $APPNAME == projects ]]; then
  enc() { sed 's/%/%25/g; s/,/%2C/g; s/ /%20/g'; }
  j1=$(enc <<<'{"kind":"update","text":"Apple Pay button wired to the payments API; tested in Safari and on an iPhone."}')
  j2=$(enc <<<'{"done":"t2","add":["Google Pay button"]}')
  j3=$(enc <<<'{"kind":"followup","text":"Maya: Apple Pay above the card form, or below it?"}')
  j4=$(enc <<<'{"summary":"Apple Pay done; Google Pay next"}')
  STEPS="sleep:1500,mcp:project_brief,sleep:2200,mcp:project_journal:$j1,sleep:2200,mcp:project_todo:$j2,sleep:2200,mcp:project_journal:$j3,sleep:1500,mcp:project_status:$j4,msg:Apple Pay is in; Google Pay is next."
fi
# REAL=1 (projects): the four machines are this film's host Mac (tools/real-fleet.sh up there first), reached
# over ssh with ~/.mmux-film/vm_key; their agents are real Claude Code sessions. HOST_BASE = real-fleet's base.
REAL=${REAL:-0}; HOST=${REAL_HOST:-192.168.64.1}; HOST_USER=${REAL_USER:-}
log "daemons"
if [[ $REAL == 1 ]]; then daemon mac; else for n in mac "${NODES[@]}"; do daemon "$n"; done; fi

mkdir -p "$T/cfg" "$T/keys"
{
  printf '[ctl]\nos_input = true\n\n'
  for n in "${NODES[@]}"; do
    if [[ $REAL == 1 ]]; then
      # exec (bootstrap, uploads) is refused by the key's forced command: the daemons already run there
      ssh_="ssh -i $HOME/.mmux-film/vm_key -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=15 $HOST_USER@$HOST"
      printf '[hosts.%s]\nconnect = "%s"\n[connectors.%s]\nkind = "command"\nstream = "%s bridge %s"\nexec = "%s exec {cmd}"\n\n' \
        "$n" "$n" "$n" "$ssh_" "$n" "$ssh_"
    else
      printf '[hosts.%s]\nconnect = "%s"\n[connectors.%s]\nkind = "command"\nstream = "%s daemon bridge --socket %s"\nexec = "HOME=%s sh -c {cmd}"\n\n' \
        "$n" "$n" "$n" "'$MMUX'" "'$T/$n/d.sock'" "'$T/$n/home'"
    fi
  done
} > "$T/cfg/config.toml"

log "app"
DBG=(); [[ -n ${MMUX_DEBUG_INPUT:-} ]] && DBG=(--env MMUX_DEBUG_INPUT=1)   # the app logs each click (app.log)
open -n "$APP" --stdout "$T/app.log" --stderr "$T/app.log" ${DBG[@]+"${DBG[@]}"} \
  --env "MMUX_CONFIG=$T/cfg/config.toml" --env "MMUX_SOCKET=$T/mac/d.sock" --env "HOME=$T/mac/home" \
  --env "MMUX_KEYS=file:$T/keys" --env MMUX_ALERTS=log --env "MMUX_ALERT_LOG=$T/alerts.log" --env MMUX_WEBPANEL_LOG=1 \
  --env "PATH=$BASE_PATH" \
  --args --size ${WIN:-1600x900} --config "$T/cfg" --data "$T/data" --ctl-socket "$SOCK"
for _ in $(seq 1 150); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
[[ -S "$SOCK" ]] || { echo "app did not start"; cat "$T/app.log"; exit 1; }
APPPID=$(pgrep -n -f "$APP/Contents/MacOS/mmux --size")
log "hosts"
for _ in $(seq 1 120); do
  st=$(ctl state --path hosts)
  up=$(grep -o '"connected"' <<<"$st" | wc -l | tr -d ' ' || true)
  [[ "$up" -ge 5 ]] && break; sleep 0.5
done
echo "$st" | head -c 1500; echo
ctl shot "$OUT/00-hosts.png" --scale 2 >/dev/null

log "enroll"
# Sonar's film enrolls devbox-7 on camera
ENROLL=(atlas omarchy beads-hub devbox-7); [[ $APPNAME == sonar ]] && ENROLL=(atlas omarchy beads-hub)
# a machine whose link has just come up can refuse for a moment: enrolling again is harmless
for try in 1 2 3 4 5 6 7 8 9 10; do
  r=$(printf '%s\n' "{\"cmd\":\"apps.fleet.enroll\",\"args\":{\"hosts\":[$(printf '"%s",' "${ENROLL[@]}" | sed 's/,$//')]}}" | ctl call) && break
  log "enroll try $try: $(echo "$r" | head -c 300)"; sleep 2
done; echo "$r" | head -c 600; echo
printf '%s\n' '{"cmd":"apps.fleet.label","args":{"host":"beads-hub","labels":["always-on","projects-hub"]}}' | ctl call; echo

log "install $APPNAME"
# ctl gives up waiting after 30 s; a bigger app is still installing then: wait for it to run
ctl apps install "$APPDIR" --yes || log "install still going after ctl's 30 s"; echo
for _ in $(seq 1 240); do
  a=$(ctl apps || true); grep -q '"running"' <<<"$a" && break; sleep 0.5
done
echo "$a" | head -c 2000; echo

case $APPNAME in pinboard) panel=canvas;; sonar) panel=map;; parcel) panel=inbox;; projects) panel=project;; esac
FIND=$ROOT/docs/videos/release-clips/tools/bin/find
# on <node> <cmd…>: run a command as that machine (its HOME, so the app's state dir is that node's)
on() { local n=$1; shift; env -i HOME="$T/$n/home" PATH="$T/$n/home/.local/bin:$BASE_PATH" TMPDIR="$T" "$@"; }
# window shot → OCR → centre of the first match, in window points (shot is --scale 2)
PAGE=${PAGE:-1}   # 1: OCR matches only inside the web pane (x >= WEB_X); 0: anywhere
WEB_X=0
match() { ctl shot "$T/w.png" --scale 2 >/dev/null; "$FIND" "$T/w.png" "$1" | osascript -l JavaScript -e 'function run(a){var d=JSON.parse(a[0]).filter(function(b){return b.x/2>=+a[1]});if(!d.length)return "";var b=d[0];return [b.x/2,b.y/2,(b.x+b.w)/2,(b.y+b.h)/2].map(Math.round).join(" ")}' "$(cat)" "$([[ $PAGE == 1 ]] && echo "$WEB_X" || echo 0)"; }
at() { local b; b=($(match "$1")); [[ ${#b[@]} == 4 ]] && echo "$(((b[0] + b[2]) / 2)) $(((b[1] + b[3]) / 2))"; }
click_text() { local p r; p=$(at "$1"); [[ -n "$p" ]] || { echo "no '$1' on screen"; return 1; }; r=$(ctl --os click $p) || { echo "click on '$1' at $p failed: $r"; return 1; }; }
# type like a person: one key at a time
human() { local s=$1 i c r; for ((i=0;i<${#s};i+=3)); do c=${s:i:3}; r=$(ctl --os keys "$c") || { echo "keys '$c' failed: $r"; return 1; }; done; }

# every machine's shell says where it is
for n in mac "${NODES[@]}"; do [[ -d $T/$n/home ]] || continue; printf 'PROMPT="%%F{244}%s%%f %%F{39}%%1~%%f %%# "\ncd %s\n' "$n" "$APPDIR" > "$T/$n/home/.zshrc"; done
# Parcel: each machine's outbox (the drop role's state dir) as $OUT, a renders folder in devbox-7's home
outbox() { local d; for _ in $(seq 1 60); do d=$(find "$T/$1/home" -type d -name outbox -path '*parcel*' 2>/dev/null | head -1); [[ -n "$d" ]] && { echo "$d"; return; }; sleep 0.5; done; echo "no outbox on $1" >&2; return 1; }
if [[ $APPNAME == parcel ]]; then
  for n in devbox-7; do d=$(outbox "$n") && printf 'OUT=%s\n' "$d" >> "$T/$n/home/.zshrc"; done
  mkdir -p "$T/devbox-7/home/renders"; cp "$ROOT/docs/videos/release-clips/tools/live-assets/hero-render-v7.png" "$T/devbox-7/home/renders/"
  sed -i '' "s|^cd .*|cd $T/devbox-7/home/renders|" "$T/devbox-7/home/.zshrc"
fi

log "screen: $(osascript -e 'tell application "Finder" to get bounds of window of desktop' 2>&1)"

# ---- Pinboard: the board lives on beads-hub; a pen on every machine. Seed four cards from four machines.
seed_pinboard() {
  local P="$ROOT/examples/apps/pinboard/pin.mjs"
  on atlas    node "$P" '{"op":"add","text":"Render queue drained on atlas","kind":"note","x":-420,"y":-150,"color":"sky"}'
  on mac      node "$P" '{"op":"add","text":"Ship notes for 0.6 @leo","kind":"task","x":-60,"y":-190,"color":"lemon"}'
  on omarchy  node "$P" '{"op":"add","text":"Linux build green on omarchy","kind":"note","x":300,"y":-140,"color":"mint"}'
  on beads-hub node "$P" '{"op":"add","text":"Rotate the hub key Friday","kind":"task","x":-300,"y":140,"color":"rose"}'
}

LEFT=devbox-7; [[ $APPNAME == sonar ]] && LEFT=mac
# the (first) web pane's left edge: OCR matches right of it are the page's
web_x() { WEB_X=$(ctl find 'id:webpane:*' | osascript -l JavaScript -e 'function run(a){var d=JSON.parse(a[0]);d=d.result||d;return String(Math.round(d[0].rect.x))}' "$(cat)"); }
layout() {  # a terminal on $LEFT (left), the app's panel (right)
  if [[ $LEFT == mac ]]; then ctl run "pane new"; else ctl run "pane new --host $LEFT"; fi; echo
  sleep 1.5
  TERM_PANE=$(ctl state --path focused_pane | tr -d '"')
  ctl run "open app:$APPNAME/$panel --split right"; echo
  for _ in $(seq 1 50); do [[ "$(ctl state --path focused_pane)" == *web/* ]] && break; sleep 0.1; done
  WEB_PANE=$(ctl state --path focused_pane | tr -d '"')
  ctl run "resize left ${GROW:-22}" >/dev/null
  sleep 0.5
  web_x
  log "panes: term=$TERM_PANE web=$WEB_PANE (page from x=$WEB_X)"
}

# ---- Parcel: two proofs already in the inbox, from atlas and omarchy
seed_parcel() {
  cp "$ROOT/docs/videos/release-clips/tools/live-assets/shot-0142.png" "$(outbox atlas)/"
  cp "$ROOT/docs/videos/release-clips/tools/live-assets/sim-frame-0088.png" "$(outbox omarchy)/"
  for _ in $(seq 1 60); do [[ $(ls "$(outbox atlas)" "$(outbox omarchy)" | grep -c '\.sent$' || true) -ge 2 ]] && return 0; sleep 0.5; done
  echo "seed proofs not sent"; ls -la "$(outbox atlas)" "$(outbox omarchy)"; return 1
}
# ---- Projects: five project files on the hub (atlas works on Search relevance); Checkout v2's repo on
# devbox-7, where its terminal opens. devbox-7 is not a project machine yet: the film turns it on.
seed_projects() {
  if [[ $REAL == 1 ]]; then   # the files are on the host (real-fleet's base, seeded there): point the hub at them
    on mac env MMUX_CTL="$SOCK" mmux apps config projects "dir=$HOST_BASE/projects-data"; echo
    for _ in $(seq 1 120); do
      on mac env MMUX_CTL="$SOCK" mmux apps logs projects/hub 2>/dev/null | grep -q "projects in $HOST_BASE/projects-data" && return 0; sleep 0.5
    done
    echo "the hub never loaded the seed"; on mac env MMUX_CTL="$SOCK" mmux apps logs projects/hub 2>&1 | tail -20; return 1
  fi
  local repo="$T/devbox-7/home/src/checkout"
  mkdir -p "$repo/src"; printf '# checkout\n' > "$repo/README.md"; printf 'export const pay = () => {};\n' > "$repo/src/pay.js"   # no git in the VM: one slot works in the repo dir
  sed -i '' "s|^cd .*|cd $repo|" "$T/devbox-7/home/.zshrc"
  on mac node "$TOOLS/live-assets/projects-seed.mjs" "$T/projects-data" "$repo"
  on mac env MMUX_CTL="$SOCK" mmux apps config projects "dir=$T/projects-data"; echo
  for _ in $(seq 1 120); do
    on mac env MMUX_CTL="$SOCK" mmux apps logs projects/hub 2>/dev/null | grep -q "5 projects in $T/projects-data" && return 0; sleep 0.5
  done
  echo "the hub never loaded the seed"; on mac env MMUX_CTL="$SOCK" mmux apps logs projects/hub 2>&1 | tail -20; return 1
}
[[ $APPNAME == pinboard ]] && { log "seed"; seed_pinboard; }
[[ $APPNAME == projects ]] && { log "seed"; seed_projects; }
[[ $APPNAME == parcel ]] && { log "seed"; seed_parcel; }
layout
sleep 4
ctl shot "$OUT/01-layout.png" --scale 2 >/dev/null
if [[ $MODE == probe && $APPNAME != pinboard ]]; then
  PAGE=0; log "ocr: $("$FIND" "$OUT/01-layout.png" | head -c 3000)"
  sleep 12; ctl shot "$OUT/p1.png" --scale 2 >/dev/null
  log "status: $(on mac env MMUX_CTL="$SOCK" mmux apps status $APPNAME 2>&1 | head -40)"
  log "done (probe)"; exit 0
fi
if [[ $MODE == probe ]]; then
  ctl --os click --el "pane:$TERM_PANE" >/dev/null; sleep 0.6
  P=$(at "Find text"); log "search at $P"; ctl --os click $P >/dev/null; sleep 0.8
  log "focused after click: $(ctl state --path focused_pane) fr"
  ctl --os keys '@ma' ; echo; sleep 0.5; ctl --os keys 'ya'; echo; sleep 1
  ctl shot "$OUT/p1.png" --scale 2 >/dev/null; log "ocr: $("$FIND" "$OUT/p1.png" maya | head -c 400)"
  ctl --os click $P >/dev/null; sleep 0.5; ctl --os keys 'xy'; sleep 1
  ctl shot "$OUT/p2.png" --scale 2 >/dev/null; log "ocr2: $("$FIND" "$OUT/p2.png" xy | head -c 300)"
  log "done (probe)"; exit 0
fi
# hold: keep the app up for driving by hand (MMUX_CTL=<T>/ctl.sock; T is in /tmp/film-current) until
# /tmp/film-current/release appears or 45 min pass
if [[ $MODE == hold ]]; then
  ln -sfn "$T" /tmp/film-current; log "holding: $T (touch $T/release to stop)"
  for _ in $(seq 1 2700); do [[ -e $T/release ]] && break; sleep 1; done
  log "done (hold)"; exit 0
fi
[[ $MODE == take ]] || { log "done (up)"; exit 0; }

# ---- the take: a real screen recording of the real app (real cursor, real keys)
# box <needle>: "left top right bottom" in window points of the first OCR match
box() { match "$1"; }
# checkbox_of <card text>: the task card's checkbox, on the row of its TASK label, 159 pt right of it at 81 %
# (the toolbar's zoom; cards scale with it)
checkbox_of() {
  ctl shot "$T/w.png" --scale 2 >/dev/null
  osascript -l JavaScript -e 'function run(a){var all=JSON.parse(a[0]);
    var zm=null;all.forEach(function(b){var m=/(\d{2,3})\s*%/.exec(b.text);if(m&&!zm)zm=+m[1]});var z=zm||81;
    var t=all.filter(function(b){return b.x/2>=+a[1] && b.text.indexOf(a[2])>=0})[0];if(!t)return "";
    var k=all.filter(function(b){return b.x/2>=+a[1] && /^TASK$/.test(b.text.trim()) && Math.abs(b.x-t.x)<40 && b.y<t.y})
      .sort(function(p,q){return q.y-p.y})[0];if(!k)return "";
    return Math.round(k.x/2+159*z/81)+" "+Math.round((k.y+k.h/2)/2)+" "+z}' \
    "$("$FIND" "$T/w.png")" "$WEB_X" "$1"
}
wait_text() { local i; for i in $(seq 1 60); do [[ -n "$(box "$1")" ]] && return 0; sleep 0.25; done; echo "never saw '$1'"; cp "$T/w.png" "$OUT/never-saw.png"; return 1; }
T0=
beat() { echo "$(osascript -l JavaScript -e "($(perl -MTime::HiRes=time -e 'printf "%.3f",time')-$T0).toFixed(2)")	$*" >> "$OUT/beats.tsv"; log "beat: $*"; }
hold() { sleep "$1"; }
start_rec() {
  # inside the GUI login session: started straight from ssh, screencapture waits forever for a consent
  # it can't show (sudo passes the INT from stop_rec on to it)
  echo "$PW" | sudo -S -p '' launchctl asuser "$(id -u)" sudo -u "$(id -un)" screencapture -v -V $([[ $REAL == 1 ]] && echo 300 || echo 120) -x "$OUT/take.mov" >"$T/rec.log" 2>&1 & REC=$!
  sleep 1.2; T0=$(perl -MTime::HiRes=time -e 'printf "%.3f",time'); : > "$OUT/beats.tsv"; beat start
}
stop_rec() { beat end; kill -INT "$REC" 2>/dev/null; wait "$REC" 2>/dev/null || true; REC=; }
web_click() { ctl --os click $((WEB_X + 90)) 12 >/dev/null; sleep 0.4; }   # the pane's title bar: focus the page
term_click() { ctl --os click --el "pane:$TERM_PANE" >/dev/null; sleep 0.4; }

take_pinboard() {
  local P b x y
  start_rec; hold 2.5
  beat "devbox-7: an agent adds a task for @maya"
  term_click
  human "node pin.mjs add 'Review the final renders @maya'"; hold 0.4; ctl --os keys '<CR>' >/dev/null
  wait_text "Review the final"; hold 2.5
  beat "Mac: filter the board to @maya"
  web_click; SEARCH=$(at "Find text"); ctl --os click $SEARCH >/dev/null; hold 0.4; human "@maya"; hold 2.6
  beat "Mac: complete the task"
  b=($(checkbox_of "Review the final")); [[ ${#b[@]} == 3 ]] || { echo "no checkbox"; return 1; }; log "checkbox ${b[*]} (x y zoom)"
  ctl --os move ${b[0]} ${b[1]} >/dev/null; hold 0.5; ctl --os click ${b[0]} ${b[1]} >/dev/null; hold 2.2
  beat "Mac: clear the filter, move the card"
  ctl --os click $SEARCH >/dev/null; ctl --os keys '<D-a><BS>' >/dev/null; hold 1.4
  b=($(box "Review the final")); x=$(((b[0] + b[2]) / 2)); y=$((b[3] + 20))
  ctl --os drag $x $y $((x + 60)) $((y + 170)) >/dev/null; hold 2.2
  beat "devbox-7: read the board back"
  term_click
  human "node pin.mjs list @maya"; hold 0.4; ctl --os keys '<CR>' >/dev/null; hold 4.5
  stop_rec
  log "check from atlas: $(on atlas node "$ROOT/examples/apps/pinboard/pin.mjs" list @maya)"
}
take_sonar() {
  local SWEEP
  start_rec; hold 3
  beat "Mac: four machines report round trips to the station on beads-hub"
  hold 3.5
  beat "Mac: enroll devbox-7 in the fleet"
  term_click
  human "mmux fleet enroll devbox-7"; hold 0.4; ctl --os keys '<CR>' >/dev/null; hold 3
  beat "Mac: install again, Sonar places a probe on devbox-7"
  human "mmux apps install . --yes"; hold 0.4; ctl --os keys '<CR>' >/dev/null
  wait_text "devbox-7"; hold 2
  beat "devbox-7: its probe reports in"
  web_click; click_text "devbox-7"; hold 3
  beat "Mac: sweep, every probe reports now"
  SWEEP=$(at "Sweep"); ctl --os move $SWEEP >/dev/null; hold 0.4
  ctl --os click $SWEEP >/dev/null; hold 3.2; ctl --os click $SWEEP >/dev/null; hold 3.2; ctl --os click $SWEEP >/dev/null; hold 4
  stop_rec
}
take_parcel() {
  start_rec; hold 3
  beat "devbox-7: a build drops a render into the outbox"
  term_click
  human 'cp hero-render-v7.png $OUT/'; hold 0.4; ctl --os keys '<CR>' >/dev/null
  wait_text "hero-render"; hold 2.2
  beat "Mac: open the new proof, from devbox-7, and its content ID"
  web_click; click_text "hero-render"; hold 1.8; click_text "Content ID"; hold 3.5
  beat "devbox-7: the same digest on disk"
  term_click
  human 'shasum -a 256 $OUT/hero*'; hold 0.4; ctl --os keys '<CR>' >/dev/null; hold 5
  stop_rec
}
take_projects() {
  start_rec; hold 2.5
  beat "Mac: this workspace's project page follows devbox-7's terminal"
  hold 3
  beat "Mac: turn devbox-7 on for projects, point it at Checkout v2"
  web_click; click_text "Use devbox-7 for projects"; wait_text "Pick a project"; hold 1.6
  click_text "Checkout v2"; wait_text "Start agent"; hold 2.5
  beat "Mac: start an agent there; it gets the project's brief and tools"
  click_text "Start agent"; hold 1.5
  if [[ $REAL == 1 ]]; then take_projects_real; return; fi
  beat "devbox-7: the agent (a scripted stand-in for Claude Code) calls the project's tools"
  hold 7
  beat "Mac: back to the project's tab: its update, a todo done, a follow-up"
  ctl --os click --el 'sidebar.session:main' >/dev/null; hold 1.2
  if ! ctl find 'id:webpane:*' | grep -q rect; then
    log "the click left no web pane on screen (state in state-after-attach.json)"; ctl state > "$OUT/state-after-attach.json"; return 1
  fi
  web_x; log "page from x=$WEB_X"
  wait_text "Google Pay next"; hold 2.5
  # down to the journal: click on the page's plain text (the notes), then Page Down
  click_text "old checkout drops"; hold 0.4
  ctl --os keys '<PageDown>' >/dev/null; hold 1
  wait_text "card form, or"; hold 4
  beat "Mac: the overview: atlas and devbox-7 each on a project"
  ctl run "open app:projects/overview --split down"; echo
  wait_text "Machines"; hold 5
  stop_rec
  log "checkout.md: $(sed -n '/## Journal/,$p' "$T/projects-data/checkout.md" | head -20)"
}
# REAL=1: real Claude Code on the host's devbox-7 (tools/real-fleet.sh). Its first run in a folder asks to trust
# it: answered on the page's card. The work itself takes a minute or two: one beat marked "(sped up)", which
# live-cut.py plays at 8x. Done when its card on the page goes from Working back to Idle.
# on the page itself (left of the agent's pane beside it): the web pane's rect from ctl find
page_has() {
  local r; r=$(ctl find 'id:webpane:*' | osascript -l JavaScript -e 'function run(a){var d=JSON.parse(a[0]);d=(d.result||d)[0].rect;return [d.x,d.x+d.w].map(Math.round).join(" ")}' "$(cat)") || return 1
  ctl shot "$T/w.png" --scale 2 >/dev/null
  "$FIND" "$T/w.png" "$1" | osascript -l JavaScript -e 'function run(a){var d=JSON.parse(a[0]).filter(function(b){return b.x/2>=+a[1]&&(b.x+b.w)/2<=+a[2]});return d.length?"y":""}' "$(cat)" $r
}
wait_long() { local i; for i in $(seq 1 $(($2 * 2))); do [[ -n "$(box "$1")" ]] && return 0; sleep 0.5; done; echo "never saw '$1' in $2 s"; cp "$T/w.png" "$OUT/never-saw.png"; return 1; }
take_projects_real() {
  local i
  for i in $(seq 1 60); do [[ -n "$(page_has "Trust folder")" || -n "$(page_has Working)" ]] && break; sleep 0.5; done
  if [[ -n "$(page_has "Trust folder")" ]]; then
    beat "devbox-7: Claude Code asks to trust the folder; the page asks you"
    hold 3; click_text "Trust folder"; hold 1.5
  fi
  beat "devbox-7: Claude Code (real) reads the brief, fixes the failing test, journals (sped up)"
  # its card on the page: Working while it runs (one turn), Idle when the turn is over
  for i in $(seq 1 240); do [[ -n "$(page_has Working)" ]] && break; sleep 0.5; done
  for i in $(seq 1 600); do [[ -z "$(page_has Working)" && -n "$(page_has Idle)" ]] && break; sleep 0.5; done
  beat "Mac: the page: its status, the todo done, the journal entry"
  hold 4
  # down the page to the todos and the journal: give the page the keys (its title bar), then PageDown
  web_click; ctl --os keys '<PageDown>' >/dev/null; hold 2.5; ctl --os keys '<PageDown>' >/dev/null
  hold 4
  beat "Mac: the overview: devbox-7 and atlas each on a project"
  # its own pane, zoomed to the whole window: every project and both machines, not a corner under the agent
  ctl run "open app:projects/overview --split down"; echo
  sleep 1; ctl run zoom; echo; WEB_X=0   # zoomed: the page starts at the sidebar now
  wait_text "Search relevance"; hold 4
  ctl --os keys '<PageDown>' >/dev/null; hold 4
  stop_rec
}
take_$APPNAME
ctl shot "$OUT/02-end.png" --scale 2 >/dev/null
cat "$OUT/beats.tsv"
log "done (take)"
