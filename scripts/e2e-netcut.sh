#!/usr/bin/env bash
# Cut or restore a test machine's network, to exercise mmux reconnect/resume.
#   scripts/e2e-netcut.sh <host> down|up|status [--mode disconnect|drop|pause]
# Modes (default: drop):
#   drop        iptables DROP on tcp/22 inside the container. Live ssh sessions stall
#               (no RST, like Wi-Fi loss / VPN drop) and new connects time out. Container
#               keeps running, so mmuxd and its panes survive: the resume path.
#   disconnect  docker network disconnect from every network (reconnect restores them,
#               with the compose aliases). Live TCP flows die; ports go unreachable.
#   pause       docker pause / unpause: the whole machine freezes (incl. mmuxd).
# `up` undoes whichever mode `down` used (recorded in e2e/.state/netcut-<host>).
set -euo pipefail
source "$(dirname "$0")/e2e-lib.sh"
h=${1:-}; action=${2:-status}; mode=drop
[ "${3:-}" = "--mode" ] && mode=${4:?--mode needs a value}
case " ${HOSTS[*]} " in *" $h "*) ;; *) echo "usage: $0 <${HOSTS[*]// /|}> down|up|status [--mode disconnect|drop|pause]" >&2; exit 2;; esac
c="mmux-e2e-$h"; mark="$STATE/netcut-$h"
nets_of() { "${COMPOSE[@]}" config --format json | python3 -c '
import json,sys; s=json.load(sys.stdin)["services"][sys.argv[1]]["networks"]; print(" ".join(s))' "$h"; }
aliases_of() { "${COMPOSE[@]}" config --format json | python3 -c '
import json,sys; n=(json.load(sys.stdin)["services"][sys.argv[1]]["networks"][sys.argv[2]] or {}); print(" ".join(n.get("aliases") or []))' "$h" "$1"; }

case "$action" in
  down)
    [ -f "$mark" ] && { echo "$h already cut ($(cat "$mark"))"; exit 0; }
    case "$mode" in
      drop)  docker exec "$c" sh -c 'iptables -I INPUT -p tcp --dport 22 -j DROP && iptables -I OUTPUT -p tcp --sport 22 -j DROP' ;;
      pause) docker pause "$c" >/dev/null ;;
      disconnect) for n in $(nets_of); do docker network disconnect -f "mmux-e2e_$n" "$c"; done ;;
      *) echo "unknown mode $mode" >&2; exit 2 ;;
    esac
    echo "$mode" > "$mark"; echo "$h network DOWN ($mode)" ;;
  up)
    [ -f "$mark" ] || { echo "$h not cut"; exit 0; }
    mode=$(cat "$mark")
    case "$mode" in
      drop)  docker exec "$c" sh -c 'while iptables -D INPUT -p tcp --dport 22 -j DROP 2>/dev/null; do :; done; while iptables -D OUTPUT -p tcp --sport 22 -j DROP 2>/dev/null; do :; done' ;;
      pause) docker unpause "$c" >/dev/null ;;
      disconnect)
        for n in $(nets_of); do
          a=(--alias "$h"); for x in $(aliases_of "$n"); do a+=(--alias "$x"); done
          docker network connect "${a[@]}" "mmux-e2e_$n" "$c"
        done
        # Published ports are re-bound on reconnect; nudge with a restart only if they weren't.
        if [ -n "$(docker port "$c" 2>/dev/null)" ] || [ "$h" = prod-box ]; then :; else docker restart -t 1 "$c" >/dev/null; fi ;;
    esac
    rm -f "$mark"; echo "$h network UP (was $mode)" ;;
  status) if [ -f "$mark" ]; then echo "$h cut ($(cat "$mark"))"; else echo "$h connected"; fi ;;
  *) echo "usage: $0 <host> down|up|status [--mode disconnect|drop|pause]" >&2; exit 2 ;;
esac
