#!/usr/bin/env bash
# Stop and remove the e2e containers + networks. Keeps e2e/.state (keys) unless --purge.
set -euo pipefail
source "$(dirname "$0")/e2e-lib.sh"
"${COMPOSE[@]}" down --remove-orphans -t 2 2>&1 | grep -v '^\s*$' || true
rm -f "$STATE"/netcut-* "$STATE/vpn-up" "$STATE/token-expired"
if [ "${1:-}" = "--purge" ]; then
  docker image rm -f "$IMAGE" >/dev/null 2>&1 || true
  rm -rf "$STATE"; echo "purged image and $STATE"
fi
