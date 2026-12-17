#!/usr/bin/env bash
# projects proof: lib.mjs under `node --test` (the file format, the hub's rules, the desk's checks),
# then the app on a fake fleet (crates/mmux-fakefleet/tests/projects.rs: three machines and the Mac,
# two enabled, fake-claude agents journaling over MCP and through `mmux tool`; nextest, no retries).
# Never a real claude: the test points MMUX_CLAUDE_BIN at fake-claude and uses temp homes.
#   usage: apps/projects/test/run.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
cd "$repo"
echo "== node --test apps/projects/test/*.test.mjs"
node --test apps/projects/test/*.test.mjs
echo "== fleet: three machines, two enabled (nextest, --retries 0)"
MMUX_AGENTS_TTY=0 cargo nextest run -p mmux-fakefleet --test projects --retries 0 --no-fail-fast
