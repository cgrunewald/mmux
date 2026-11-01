#!/usr/bin/env bash
# R-AUTOCONNECT VM proof: the real app launched through LaunchServices (`open`, like a Finder/Dock
# launch: launchd's env, not this ssh session's) connects to the docker host atlas with no click,
# using SSH_AUTH_SOCK + PATH that exist ONLY in the guest user's login-shell profile.
#   MMUX_VM_E2E=atlas scripts/vm-run.sh scripts/vm-autoconnect-proof.sh
# atlas is reached with an agent-only key (no IdentityFile) through a ProxyCommand that lives only on
# the login PATH, so a connect proves both variables reached ssh.
#   1. agent has the key → atlas connects at launch (connected.png)
#   2. relaunch with an empty agent → auth fails → row "retrying in …" (retrying.png); key added,
#      `system wake` (what NSWorkspace didWake posts) → connected, still no click (reconnected.png)
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: GUI runs only in the macOS VM: MMUX_VM_E2E=atlas scripts/vm-run.sh $0" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/app/build/mmux.app"
CTL="$APP/Contents/MacOS/mmux-ctl"
OUT="$ROOT/docs/img/autoconnect"; mkdir -p "$OUT"; rm -f "$OUT"/*
E2E="$HOME/.mmux-e2e"
W="$(mktemp -d /tmp/acx.XXXX)"; SOCK="$W/c.sock"
AGENT="$E2E/agent.sock"; LBIN="$E2E/loginbin"; MARK="$W/proxy-used"
pass=0; fail=0
ok()  { echo "PASS $*"; pass=$((pass+1)); }
bad() { echo "FAIL $*"; fail=$((fail+1)); }

shell="$(dscl . -read "/Users/$USER" UserShell | awk '{print $2}')"
case "$shell" in */zsh) RC="$HOME/.zprofile" ;; */bash) RC="$HOME/.bash_profile" ;; *) RC="$HOME/.profile" ;; esac
[[ -f "$RC" ]] && cp "$RC" "$W/rc.bak"
APPPID="" AGENTPID=""
cleanup() {
  [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null
  [[ -n "$AGENTPID" ]] && kill "$AGENTPID" 2>/dev/null
  if [[ -f "$W/rc.bak" ]]; then cp "$W/rc.bak" "$RC"; else rm -f "$RC"; fi
  rm -rf "$W" "$LBIN" "$AGENT"
}
trap cleanup EXIT

# agent at a fixed socket; a proxy only on the login PATH; an ssh_config without any IdentityFile
rm -f "$AGENT"; eval "$(ssh-agent -a "$AGENT")" >/dev/null; AGENTPID="$SSH_AGENT_PID"
mkdir -p "$LBIN"
printf '#!/bin/sh\necho "$(date +%%s) $*" >> %s\nexec /usr/bin/nc "$1" "$2"\n' "$MARK" > "$LBIN/mmux-e2e-proxy"; chmod 755 "$LBIN/mmux-e2e-proxy"
port=$(awk '$1=="Port"{print $2; exit}' "$E2E/ssh_config")
cat > "$W/ssh_config" <<EOF
Host atlas
  HostName 127.0.0.1
  Port $port
  User dev
  ProxyCommand mmux-e2e-proxy %h %p
  StrictHostKeyChecking no
  UserKnownHostsFile /dev/null
  LogLevel ERROR
  ConnectTimeout 5
EOF
mkdir -p "$W/cfg"
cat > "$W/cfg/config.toml" <<EOF
[ui]
auto_connect_retry = "20s"

[hosts.atlas]
ssh_args = ["-F", "$W/ssh_config"]
EOF
# the ONLY place these two variables exist: the login shell's profile
cat >> "$RC" <<EOF

# mmux R-AUTOCONNECT proof (temporary, restored by scripts/vm-autoconnect-proof.sh)
export SSH_AUTH_SOCK="$AGENT"
export PATH="$LBIN:\$PATH"
EOF
echo "login shell $shell, profile $RC"
echo "launchd env: SSH_AUTH_SOCK=$(launchctl getenv SSH_AUTH_SOCK) PATH=$(launchctl getenv PATH)"
"$shell" -l -c 'echo "login env:  SSH_AUTH_SOCK=$SSH_AUTH_SOCK"; command -v mmux-e2e-proxy'

ctl() { MMUX_CTL="$SOCK" "$CTL" --agent autoconnect-proof "$@" 2>&1; }
atlas_state() { ctl state --path hosts.atlas.state; }
start_app() {  # $1: extra `open --env` (control run)
  rm -f "$SOCK"
  open -n "$APP" --stdout "$W/app.log" --stderr "$W/app.log" --env "MMUX_CONFIG=$W/cfg/config.toml" ${1:+--env "$1"} \
    --args --size 1100x700 --config "$W/cfg" --data "$W/data" --ctl-socket "$SOCK"
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
  APPPID="$(pgrep -n -f "$APP/Contents/MacOS/mmux --size")"
}
stop_app() { [[ -n "$APPPID" ]] && kill "$APPPID" 2>/dev/null; for _ in $(seq 1 50); do kill -0 "$APPPID" 2>/dev/null || break; sleep 0.1; done; APPPID=""; }
wait_state() { local want="$1" secs="$2" st=""; for _ in $(seq 1 $((secs * 4))); do st="$(atlas_state)"; [[ "$st" == *"\"$want\""* ]] && return 0; sleep 0.25; done; echo "  last: $st"; return 1; }
row() { ctl state --path hosts.atlas.label; }

nohup caffeinate -u -t 300 >/dev/null 2>&1 &

SSH_AUTH_SOCK="$AGENT" ssh-add -q "$E2E/id_ed25519"
# 0. control: the same launch without the capture (launchd's env) cannot reach atlas
start_app MMUX_LOGIN_ENV=0
if wait_state failed 60; then ok "control: without the login env atlas fails ($(ctl events | grep -o '"error":"[^"]*"' | head -1))"; else bad "control run connected?"; fi
stop_app; : > "$MARK"

# 1. key in the agent → connects at launch, no click
start_app
[[ -S "$SOCK" ]] || { echo "app did not start"; cat "$W/app.log"; exit 1; }
t0=$(date +%s)
if wait_state connected 60; then ok "launched via LaunchServices: atlas connected without a click ($(( $(date +%s) - t0 ))s)"; else bad "atlas not connected"; fi
sleep 1; ctl shot "$OUT/connected.png" >/dev/null; screencapture -x "$OUT/connected-screen.png" 2>/dev/null
ev="$(ctl events)"
le="$(grep -o '{[^{}]*"type":"login_env"[^{}]*}' <<<"$ev" | head -1)"; echo "  $le"
[[ "$le" == *'"ok":true'* ]] && ok "login env captured: $le" || bad "no login_env ok event"
[[ -s "$MARK" ]] && ok "ssh ran the ProxyCommand found only on the login PATH ($(wc -l < "$MARK" | tr -d ' ') ssh processes)" || bad "proxy marker missing"
grep -o '{[^{}]*"host":"atlas"[^{}]*}' <<<"$ev" | grep -v connector | sed 's/^/  event /'
stop_app

# 2. empty agent → auth fails → retrying; key back + wake → connected, no click
SSH_AUTH_SOCK="$AGENT" ssh-add -q -D
start_app
if wait_state failed 60; then ok "empty agent: atlas failed at launch"; else bad "atlas did not fail"; fi
for _ in $(seq 1 20); do [[ "$(row)" == *retrying* ]] && break; sleep 0.25; done
r="$(row)"; echo "  row: $r"
[[ "$r" == *'retrying in'* ]] && ok "host row shows $r" || bad "row: $r"
sleep 1; ctl shot "$OUT/retrying.png" >/dev/null
SSH_AUTH_SOCK="$AGENT" ssh-add -q "$E2E/id_ed25519"
sleep 5.2   # past the nudge gap since the launch attempt
ctl run "system wake" >/dev/null
t0=$(date +%s)
if wait_state connected 15; then ok "key added + system wake → atlas connected ($(( $(date +%s) - t0 ))s, row $(row))"; else bad "not reconnected after wake"; fi
sleep 1; ctl shot "$OUT/reconnected.png" >/dev/null
ctl events | grep -o '{[^{}]*"\(host\|nudge\)":"\(atlas\|wake\)"[^{}]*}' | grep -v connector | sed 's/^/  event /'
stop_app
tail -3 "$W/app.log" | sed 's/^/  app: /'
ls -1 "$OUT"
echo "vm-autoconnect-proof: $pass passed, $fail failed"
exit $(( fail > 0 ))
