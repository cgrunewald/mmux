#!/usr/bin/env bash
# Start (or stop) the systemd-capable e2e machine `sysd` (e2e/docker-systemd): Debian with
# systemd as PID 1, user dev lingering, sshd on 127.0.0.1:2204. Needs scripts/e2e-up.sh's keys.
#   scripts/e2e-systemd.sh [up|down|status]
set -euo pipefail
source "$(dirname "$0")/e2e-lib.sh"
NAME=mmux-e2e-sysd IMG=mmux-e2e-systemd:latest PORT=2204
cmd=${1:-up}
case "$cmd" in
  down) docker rm -f "$NAME" >/dev/null 2>&1 || true; echo "sysd: removed"; exit 0 ;;
  status) docker ps --filter "name=^$NAME$" --format '{{.Names}} {{.Status}}'; exit 0 ;;
  up) ;;
  *) echo "usage: $0 [up|down|status]" >&2; exit 2 ;;
esac
[ -f "$STATE/id_ed25519.pub" ] || { echo "sysd: run scripts/e2e-up.sh first (keys)" >&2; exit 1; }
d="$STATE/seed/sysd"; mkdir -p "$d"
[ -f "$d/ssh_host_ed25519_key" ] || ssh-keygen -q -t ed25519 -N '' -C sysd -f "$d/ssh_host_ed25519_key"
cp "$STATE/id_ed25519.pub" "$d/authorized_keys"
grep -q '^Host sysd$' "$SSH_CFG" 2>/dev/null || {
  # prepend: the generated config ends with `Host *`
  tmp=$(mktemp); printf 'Host sysd\n  HostName 127.0.0.1\n  Port %s\n' "$PORT" > "$tmp"; cat "$SSH_CFG" >> "$tmp"; mv "$tmp" "$SSH_CFG"; }
docker build -q --provenance=false -t "$IMG" "$E2E/docker-systemd" >/dev/null
if [ -z "$(docker ps -q --filter "name=^$NAME$")" ]; then
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  # systemd as PID 1: privileged + private cgroup namespace (cgroup v2) + tmpfs /run
  docker run -d --name "$NAME" --hostname sysd --privileged --cgroupns=private \
    --tmpfs /run --tmpfs /run/lock --tmpfs /tmp:exec \
    -v "$d:/mnt/mmux-e2e:ro" -p "127.0.0.1:$PORT:22" "$IMG" >/dev/null
fi
for i in $(seq 1 80); do
  if out=$(e2e_ssh sysd 'systemctl --user is-system-running 2>/dev/null; echo "$XDG_RUNTIME_DIR $(uname -sm)"' 2>&1); then
    echo "sysd: up (user manager: $(echo "$out" | head -1); $(echo "$out" | tail -1))"; exit 0
  fi
  sleep 0.5
done
echo "sysd: not reachable: $out" >&2; docker logs --tail 30 "$NAME" >&2; exit 1
