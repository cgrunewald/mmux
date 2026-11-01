# Shared paths/helpers for scripts/e2e-*.sh. Source it; don't run it.
# shellcheck shell=bash
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
E2E="$ROOT/e2e"
STATE="${MMUX_E2E_STATE:-$E2E/.state}"
COMPOSE=(docker compose -f "$E2E/compose.yaml")
HOSTS=(atlas forge bastion prod-box fishbox)  # + pwbox (password only, not probed with keys)
IMAGE=mmux-e2e-machine:latest
SSH_CFG="$STATE/ssh_config"

e2e_ssh() { ssh -F "$SSH_CFG" -o BatchMode=yes -o ConnectTimeout="${E2E_CONNECT_TIMEOUT:-4}" "$@"; }

# Probe one host: prints "ok <shell> <uname -sm>" or "FAIL <reason>"; returns ssh's status.
e2e_probe() {
  local h=$1 out rc
  out=$(e2e_ssh "$h" 'printf "%s %s" "$(basename "$SHELL")" "$(uname -sm)"' 2>&1); rc=$?
  if [ $rc -eq 0 ]; then echo "ok $out"; else echo "FAIL rc=$rc $(echo "$out" | tail -1)"; fi
  return $rc
}

ms_now() { python3 -c 'import time;print(int(time.time()*1000))'; }
