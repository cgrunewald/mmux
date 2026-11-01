#!/usr/bin/env bash
# R-SSHPASS VM proof: the real app connects to the docker host pwbox (fish, password auth only, like
# omarchy) through ssh's SSH_ASKPASS → `mmux askpass` → the connect sheet's secure field.
#   MMUX_VM_E2E=pwbox scripts/vm-run.sh scripts/vm-sshpass-proof.sh
#   1. launch → sheet "Connecting to pwbox" with ssh's password prompt (password-1-prompt.png)
#   2. type the password (dots only, password-2-typed.png), tick "Remember password" (password-3-remember.png)
#   3. Verify → bootstrap + connect with this one prompt (password-4-connected.png); the Keychain holds
#      "mmux ssh" / dev@pwbox; the password is in no event, log or screenshot text
#   4. relaunch with the ControlMaster gone → connected from the Keychain, no sheet prompt
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: GUI runs only in the macOS VM: MMUX_VM_E2E=pwbox scripts/vm-run.sh $0" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/app/build/mmux.app"
CTL="$APP/Contents/MacOS/mmux-ctl"
OUT="$ROOT/docs/img/sshpass"; mkdir -p "$OUT"; rm -f "$OUT"/*
E2E="$HOME/.mmux-e2e"
W="$(mktemp -d /tmp/spx.XXXX)"; SOCK="$W/c.sock"
PW="mmux-e2e-pw"
pass=0; fail=0
ok()  { echo "PASS $*"; pass=$((pass+1)); }
bad() { echo "FAIL $*"; fail=$((fail+1)); }
APPPID=""
CFG="$E2E/ssh_config"
master_exit() { ssh -F "$CFG" -o ControlPath="/tmp/mmux-$(id -u)/cm-%C" -O exit pwbox >/dev/null 2>&1; true; }
cleanup() {
  [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null
  master_exit
  security delete-generic-password -s "mmux ssh" -a dev@pwbox >/dev/null 2>&1
  rm -rf "$W"
}
trap cleanup EXIT
security delete-generic-password -s "mmux ssh" -a dev@pwbox >/dev/null 2>&1
master_exit

mkdir -p "$W/cfg"
cat > "$W/cfg/config.toml" <<EOF
[hosts.pwbox]
ssh_args = ["-F", "$CFG"]
EOF

ctl() { MMUX_CTL="$SOCK" "$CTL" --agent sshpass-proof "$@" 2>&1; }
st() { ctl state --path hosts.pwbox.state; }
prompt() { ctl state --path connect.prompt; }
start_app() {
  rm -f "$SOCK"
  open -n "$APP" --stdout "$W/app.log" --stderr "$W/app.log" --env "MMUX_CONFIG=$W/cfg/config.toml" \
    --args --size 1100x700 --config "$W/cfg" --data "$W/data" --ctl-socket "$SOCK"
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
  APPPID="$(pgrep -n -f "$APP/Contents/MacOS/mmux --size")"
}
stop_app() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; for _ in $(seq 1 50); do kill -0 "$APPPID" 2>/dev/null || break; sleep 0.1; done; APPPID=""; }
wait_for() { local what="$1" secs="$2"; shift 2; for _ in $(seq 1 $((secs * 4))); do "$@" && return 0; sleep 0.25; done; echo "  timed out: $what"; return 1; }
has_prompt() { [[ "$(prompt)" == *password* ]]; }
is_connected() { [[ "$(st)" == *'"connected"'* ]]; }

nohup caffeinate -u -t 300 >/dev/null 2>&1 &
start_app
[[ -S "$SOCK" ]] || { echo "app did not start"; cat "$W/app.log"; exit 1; }
if wait_for "password prompt" 60 has_prompt; then ok "sheet asks: $(prompt)"; else bad "no password prompt ($(ctl state --path connect))"; fi
sleep 0.5; ctl shot "$OUT/password-1-prompt.png" >/dev/null
ctl state --path connect | tr -d '\n' | head -c 600; echo
ctl type "$PW" >/dev/null
sleep 0.4; ctl shot "$OUT/password-2-typed.png" >/dev/null
ctl click --el sheet.connect.remember | head -c 300; echo
sleep 0.4
[[ "$(ctl state --path connect.remember)" == *true* ]] && ok "Remember password ticked" || bad "remember: $(ctl state --path connect.remember)"
ctl shot "$OUT/password-3-remember.png" >/dev/null
ctl click --el sheet.connect.submit | head -c 600; echo
t0=$(date +%s)
if wait_for connected 90 is_connected; then ok "one prompt → bootstrapped + connected ($(( $(date +%s) - t0 ))s)"; else
  bad "not connected: $(st)"; ctl events | grep -o '{[^{}]*"host":"pwbox"[^{}]*}' | grep -v '"steps"' | tail -8 | sed 's/^/  event /'; ctl state --path connect | head -c 400; echo; cat "$W/app.log" | tail -20 | sed 's/^/  app: /'; fi
sleep 1; ctl shot "$OUT/password-4-connected.png" >/dev/null
n=$(ctl events | grep -o '"type":"connector"[^}]*' | grep -c password || true)
echo "  connector events with the prompt: $n"
if security find-generic-password -s "mmux ssh" -a dev@pwbox >/dev/null 2>&1; then ok "Keychain item \"mmux ssh\" / dev@pwbox"; else bad "no Keychain item"; fi
dump="$(ctl events; ctl state; cat "$W/app.log"; ctl elements 2>/dev/null)"
if grep -qF "$PW" <<<"$dump"; then bad "password leaked into events/state/log"; else ok "password in no ctl event, state, element or app log"; fi
stop_app
master_exit

# relaunch: master gone → answered from the Keychain, no prompt
start_app
saw_prompt=0
for _ in $(seq 1 240); do has_prompt && saw_prompt=1; is_connected && break; sleep 0.25; done
if is_connected && [[ $saw_prompt == 0 ]]; then ok "relaunch: connected from the Keychain, no prompt"; else bad "relaunch: state $(st), prompt seen=$saw_prompt"; fi
ctl shot "$OUT/password-5-keychain-reconnect.png" >/dev/null
stop_app
tail -3 "$W/app.log" | sed 's/^/  app: /'
ls -1 "$OUT"
echo "vm-sshpass-proof: $pass passed, $fail failed"
exit $(( fail > 0 ))
