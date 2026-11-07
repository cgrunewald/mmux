#!/usr/bin/env bash
# fleet-health proof (bead f39): the pure functions under `node --test`, then the app on the fake
# fleet (design topology) via the tiny crate next to this script (built with cargo, then run under
# a temp HOME/XDG: nothing it runs touches the real home). Usage: apps/fleet-health/test/run.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"

# a real node for the services (mise shims want the real HOME); cargo keeps the real toolchain
node_bin="${FLEET_HEALTH_NODE:-$(command -v node)}"
for p in /opt/homebrew/bin/node /usr/local/bin/node /usr/bin/node; do
  if [[ -z "${FLEET_HEALTH_NODE:-}" && -x "$p" ]]; then node_bin="$p"; break; fi
done
export FLEET_HEALTH_NODE="$node_bin"

# build first, with the caller's environment (the toolchain and its compiler wrapper live there);
# same versions as the workspace (its Cargo.lock) and its target dir (reuses the workspace build)
echo "== build the fake-fleet test (cargo, target dir $repo/target)"
cp "$repo/Cargo.lock" "$here/Cargo.lock"
CARGO_TARGET_DIR="$repo/target" cargo build --quiet --manifest-path "$here/Cargo.toml"
bin="$repo/target/debug/fleet-health-test"

# everything that runs from here on gets a temp HOME/XDG
tmp="$(mktemp -d /tmp/fhXXXXXX)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/home" "$tmp/config" "$tmp/cache" "$tmp/data" "$tmp/state" "$tmp/run" "$tmp/claude" "$tmp/codex"
export HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data" \
  XDG_STATE_HOME="$tmp/state" XDG_RUNTIME_DIR="$tmp/run" CLAUDE_CONFIG_DIR="$tmp/claude" CODEX_HOME="$tmp/codex"

echo "== node --test (pure functions)"
"$node_bin" --test "$repo"/apps/fleet-health/test/*.test.mjs

echo "== fake fleet (design topology)"
"$bin"
