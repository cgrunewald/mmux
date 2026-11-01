#!/usr/bin/env bash
# Run a command inside the macOS test VM (lume). ALL app/GUI/ctl/screenshot work goes through here; never on the host.
#   scripts/vm-run.sh 'scripts/ui-test.sh'
#   scripts/vm-run.sh 'ONLY="default palette" scripts/ui-test.sh'
# 1. One run at a time (lock e2e/.state/vm.lock) so parallel agents can't wipe each other's shots.
# 2. Boots the VM if needed (auto-login user `lume`; ssh from the same uid reaches WindowServer).
# 3. rsyncs a fresh repo copy (minus target/, app/.build, vendor/, outputs) to guest ~/mmux. The virtiofs share
#    served stale files, so it is not used.
# 4. Runs the command with MMUX_IN_VM=1, then rsyncs outputs back: docs/img/, docs/ux/compare/, app/Tests/approved/.
# Build on the host first (scripts/build-app.sh); the guest only runs the binaries. `--gui` is accepted and ignored.
# 5. MMUX_VM_E2E="atlas forge" (opt-in): reach those docker e2e hosts from the guest. Their ssh ports are bound to
#    the host's 127.0.0.1 only, so the run's ssh carries `-R <port>:127.0.0.1:<port>` and the guest gets
#    ~/.mmux-e2e/{ssh_config,id_ed25519} (the e2e harness key, test containers only).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VM="${MMUX_VM:-mmux-vm}"
ST="$ROOT/e2e/.state"; mkdir -p "$ST"
KEY="$ST/vm_key"
[[ -f "$KEY" ]] || ssh-keygen -q -t ed25519 -N '' -C mmux-vm -f "$KEY"
[[ "${1:-}" == --gui ]] && shift

LOCK="$ST/vm.lock"
until mkdir "$LOCK" 2>/dev/null; do
  [[ -n "$(find "$LOCK" -maxdepth 0 -mmin +30 2>/dev/null)" ]] && { rm -rf "$LOCK"; continue; }
  echo "vm-run: waiting for another VM run: $(cat "$LOCK/who" 2>/dev/null)" >&2; sleep 5
done
echo "$$ $*" > "$LOCK/who"
trap 'rm -rf "$LOCK"' EXIT

info() { lume get "$VM" --format json 2>/dev/null | python3 -I -c 'import json,sys;d=json.load(sys.stdin);d=d[0] if isinstance(d,list) else d;print(d.get("status","-"),d.get("ipAddress") or d.get("ip") or "-")' 2>/dev/null || echo "- -"; }
read -r STATUS IP <<<"$(info)"
[[ "$STATUS" == running ]] || lume run "$VM" --display none --detach >/dev/null
for _ in $(seq 1 90); do
  read -r STATUS IP <<<"$(info)"
  [[ "$IP" != - ]] && lume ssh "$VM" true >/dev/null 2>&1 && break; sleep 2
done
[[ "$IP" != - ]] || { echo "vm-run: VM has no IP" >&2; exit 1; }

SSHCMD="ssh -i $KEY -o UserKnownHostsFile=$ST/vm_known_hosts -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=10"
if ! $SSHCMD "lume@$IP" true 2>/dev/null; then
  PUB="$(cat "$KEY.pub")"
  lume ssh "$VM" "mkdir -p ~/.ssh && chmod 700 ~/.ssh && (grep -qF '$PUB' ~/.ssh/authorized_keys 2>/dev/null || echo '$PUB' >> ~/.ssh/authorized_keys) && chmod 600 ~/.ssh/authorized_keys" >/dev/null
fi
for _ in $(seq 1 60); do [[ "$($SSHCMD "lume@$IP" 'stat -f %Su /dev/console' 2>/dev/null)" == lume ]] && break; sleep 2; done

rsync -a --delete -e "$SSHCMD" \
  --exclude /target/ --exclude /app/.build/ --exclude /vendor/ --exclude .zig-cache/ --exclude zig-out/ \
  --exclude /e2e/.state/ --exclude '/docs/img/app*/' --exclude /docs/ux/compare/ \
  "$ROOT/" "lume@$IP:mmux/"

FWD=()
if [[ -n "${MMUX_VM_E2E:-}" ]]; then
  $SSHCMD "lume@$IP" 'mkdir -p ~/.mmux-e2e && chmod 700 ~/.mmux-e2e'
  scp -q -i "$KEY" -o UserKnownHostsFile="$ST/vm_known_hosts" -o BatchMode=yes "$ST/id_ed25519" "lume@$IP:.mmux-e2e/id_ed25519"
  cfg=""
  for h in $MMUX_VM_E2E; do
    port=$(awk -v h="$h" '$1=="Host"{m=0; for(i=2;i<=NF;i++) if($i==h) m=1} m&&$1=="Port"{print $2; exit}' "$ST/ssh_config")
    [[ -n "$port" ]] || { echo "vm-run: no e2e host $h in $ST/ssh_config" >&2; exit 1; }
    FWD+=(-R "$port:127.0.0.1:$port")
    cfg+="Host $h"$'\n'"  HostName 127.0.0.1"$'\n'"  Port $port"$'\n'
  done
  cfg+="Host *"$'\n'"  User dev"$'\n'"  IdentityFile ~/.mmux-e2e/id_ed25519"$'\n'"  IdentitiesOnly yes"$'\n'"  StrictHostKeyChecking no"$'\n'"  UserKnownHostsFile /dev/null"$'\n'"  LogLevel ERROR"$'\n'"  ConnectTimeout 5"$'\n'
  printf '%s' "$cfg" | $SSHCMD "lume@$IP" 'cat > ~/.mmux-e2e/ssh_config && chmod 600 ~/.mmux-e2e/*'
fi

rc=0
$SSHCMD ${FWD[@]+"${FWD[@]}"} -o ExitOnForwardFailure=yes "lume@$IP" "cd ~/mmux && export MMUX_IN_VM=1 && $*" || rc=$?

for d in docs/img docs/ux/compare app/Tests/approved; do
  mkdir -p "$ROOT/$d"; rsync -a -e "$SSHCMD" "lume@$IP:mmux/$d/" "$ROOT/$d/" 2>/dev/null || true
done
exit $rc
