#!/usr/bin/env bash
# fleet-demo: the design topology on the fake fleet (mac, omarchy, atlas on the Mac relay;
# beads-hub's wss hub with devbox-7) with beads-fleet installed, held until Ctrl-C. It prints
# each node's MMUX_SOCKET and the env + commands (`mmux net status`, `mmux apps status
# --headless`) to look at it from another terminal. Everything lives in /tmp/mmf*; Ctrl-C stops
# the fleet and reaps every process it started (bead f41).
#   usage: scripts/fleet-demo.sh
set -euo pipefail
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cargo build -p mmux-cli --bin mmux
exec cargo test -p mmux-fakefleet --test traces demo -- --ignored --nocapture
