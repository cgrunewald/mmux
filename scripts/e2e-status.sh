#!/usr/bin/env bash
# One line per host: container state, health, ssh login result, login shell, uname.
set -uo pipefail
source "$(dirname "$0")/e2e-lib.sh"
[ -f "$SSH_CFG" ] || { echo "no $SSH_CFG; run scripts/e2e-up.sh" >&2; exit 1; }
rc=0
for h in "${HOSTS[@]}"; do
  st=$(docker inspect -f '{{.State.Status}}/{{if .State.Health}}{{.State.Health.Status}}{{else}}-{{end}}' "mmux-e2e-$h" 2>/dev/null || echo "absent/-")
  via=$(awk -v h="$h" '$1=="Host"&&$2==h{f=1;next} $1=="Host"{f=0} f&&$1=="Port"{p=$2} f&&$1=="ProxyJump"{j=$2} END{if(j)print "via "j; else print "127.0.0.1:"p}' "$SSH_CFG")
  probe=$(E2E_CONNECT_TIMEOUT=3 e2e_probe "$h") || rc=1
  [ -f "$STATE/netcut-$h" ] && probe="$probe [netcut: $(cat "$STATE/netcut-$h")]"
  printf '%-9s %-18s %-16s %s\n' "$h" "$st" "$via" "$probe"
done
vpn=down; [ -f "$STATE/vpn-up" ] && vpn=up
tok=valid; [ -f "$STATE/token-expired" ] && tok=expired
echo "corp: vpn=$vpn token=$tok otp-file=$STATE/otp"
exit $rc
