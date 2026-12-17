#!/usr/bin/env bash
# projects proof: lib.mjs under `node --test` (the file format, the hub's rules and slots, the
# desk's checks, worktrees, cwd matching, start contexts), then the app on a fake fleet
# (crates/mmux-fakefleet/tests/projects.rs: three machines and the Mac, one with 2 slots in git
# worktrees, one with 1, one off; fake-claude agents journaling over MCP and through `mmux tool`;
# nextest, no retries).
# Never a real claude: the test points MMUX_CLAUDE_BIN at fake-claude and uses temp homes.
#   usage: apps/projects/test/run.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
cd "$repo"
echo "== node --test apps/projects/test/*.test.mjs"
node --test apps/projects/test/*.test.mjs
echo "== fleet: mixed capacity, projects in worktrees (nextest, --retries 0)"
MMUX_AGENTS_TTY=0 cargo nextest run -p mmux-fakefleet --test projects --retries 0 --no-fail-fast
