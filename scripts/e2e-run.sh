#!/usr/bin/env bash
# Run the mmux docker e2e suite (crates/mmux-cli/tests/e2e.rs):
#   1. scripts/e2e-up.sh                       (idempotent)
#   2. scripts/dist.sh --target <container triple>   stages target/dist/<triple>/mmuxd
#   3. cargo test -p mmux-cli --test e2e -- --ignored --test-threads=1 [filter]
#   scripts/e2e-run.sh [test-name-filter] [--no-dist]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
filter=() dist=1
for a in "$@"; do case "$a" in --no-dist) dist=0 ;; *) filter+=("$a") ;; esac; done
scripts/e2e-up.sh
arch=$(docker exec mmux-e2e-atlas uname -m)
case "$arch" in aarch64|arm64) triple=aarch64-unknown-linux-musl ;; x86_64) triple=x86_64-unknown-linux-musl ;; *) echo "e2e-run: unknown arch $arch" >&2; exit 1 ;; esac
[ "$dist" = 1 ] && scripts/dist.sh --target "$triple"
[ -f "${MMUX_DIST:-target/dist}/$triple/mmuxd" ] || { echo "e2e-run: no ${MMUX_DIST:-target/dist}/$triple/mmuxd" >&2; exit 1; }
cleanup() { e2e/bin/corp-vpn down 2>/dev/null || true; rm -f e2e/.state/token-expired; scripts/e2e-netcut.sh atlas up >/dev/null 2>&1 || true; }
trap cleanup EXIT
cargo test -p mmux-cli --test e2e -- --ignored --test-threads=1 --nocapture ${filter[@]+"${filter[@]}"}
