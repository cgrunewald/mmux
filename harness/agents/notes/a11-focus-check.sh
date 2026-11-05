# a11 focus check (run in the VM from ~/mmux): ctl click --el insp.agents.row:<blocked, unfocused pane> focuses it.
set -u
W="$(mktemp -d)"; F="$W/in"; L="$W/log"; mkfifo "$F"
APP=app/build/mmux.app/Contents/MacOS/mmux
exec 3<>"$F"
MMUX_ALERTS=log MMUX_ALERT_LOG="$W/alerts" MMUX_HERDR_OFFLINE=1 "$APP" --offscreen --fixture crates/mmux-ffi/fixtures/agents.json --drive --config "$W/cfg" --data "$W/data" <&3 >"$L" 2>&1 &
PID=$!
say() { echo "$1" >&3; sleep "${2:-0.5}"; }
sleep 2
say '@intent {"intent":"connect_cancel"}'
say '@intent {"intent":"command","text":"agents open"}' 1.5
say '{"cmd":"find","args":{"query":"id:insp.agents.row:* state:blocked"}}' 0.8
say '{"cmd":"panes","args":{}}' 0.8
ROW="$(grep -o '"id":"insp.agents.row:[^"]*"' "$L" | tail -1 | sed 's/"id":"//;s/"$//')"
KEY="${ROW#insp.agents.row:}"
BEFORE="$(grep -o '"focused":true,[^}]*"id":"[^"]*"\|"id":"[^"]*"[^}]*"focused":true' "$L" | grep -o '"id":"[^"]*"' | head -1)"
echo "row=$ROW before_focused=$BEFORE"
say "{\"cmd\":\"click\",\"args\":{\"el\":\"$ROW\"}}" 1.2
say '{"cmd":"panes","args":{}}' 0.8
say '{"cmd":"find","args":{"query":"id:pane:* state:focused"}}' 0.8
say quit 1; kill $PID 2>/dev/null
AFTER="$(grep '"focused":true' "$L" | tail -1 | grep -o '{[^{}]*"focused":true[^{}]*}' | grep -o '"id":"[^"]*"')"
echo "after_focused=$AFTER"
TREE="$(grep -o '"id":"pane:[^"]*"' "$L" | tail -1)"; echo "tree focused pane: $TREE"
if [[ -n "$KEY" && "$AFTER" == "\"id\":\"$KEY\"" && "$BEFORE" != "$AFTER" && "$TREE" == *"${KEY#*/}"* ]]; then echo "FOCUS-CHECK PASS: $KEY focused after ctl click"; else echo "FOCUS-CHECK FAIL: want $KEY, got ${AFTER:-none}"; tail -5 "$L"; exit 1; fi
