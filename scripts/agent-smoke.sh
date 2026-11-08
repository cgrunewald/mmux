#!/usr/bin/env bash
# OPT-IN real smoke of beads-fleet on agent sessions (bead f53). Runs ONE real `claude` (Claude
# Code) and ONE real `codex` session, each on a tiny bead in a temp git repo, on a one-node fake
# fleet, and prints every session's event log. It USES YOUR CLAUDE AND CODEX ACCOUNTS (and their
# quota): never in CI, never run by agents/workers; you run it.
#
#   MMUX_AGENT_SMOKE=1 scripts/agent-smoke.sh
#
#   temp dir ── repo/ (git init, README)          the beads' cwd (`beads.add {repo}`)
#            └─ bin/claude, bin/codex             wrappers: your real HOME back (the fleet gives
#                                                 panes a temp one), then exec the real binary
#   cargo nextest run -p mmux-fakefleet --test agent_fleet --run-ignored only -E 'test(real_harness_smoke)'
#     the worker starts each session interactively with the injected MCP tools; the test approves
#     each permission prompt as the user would, prints the events, waits for both beads (≤ 20 min)
#
# Nothing is written under your home by this script; the agents themselves read and update their
# own config (~/.claude, ~/.codex) as in any session you start by hand.
set -euo pipefail
if [ "${MMUX_AGENT_SMOKE:-}" != 1 ]; then
  echo "agent-smoke: refused. This runs a real claude and a real codex session on your accounts." >&2
  echo "             Run it yourself with MMUX_AGENT_SMOKE=1 scripts/agent-smoke.sh" >&2
  exit 2
fi
if [ -n "${CI:-}" ]; then
  echo "agent-smoke: refused in CI (\$CI is set)" >&2
  exit 2
fi
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
claude_bin="$(command -v claude || true)"
codex_bin="$(command -v codex || true)"
[ -n "$claude_bin" ] || { echo "agent-smoke: claude is not on PATH" >&2; exit 1; }
[ -n "$codex_bin" ] || { echo "agent-smoke: codex is not on PATH" >&2; exit 1; }
command -v cargo-nextest >/dev/null || { echo "agent-smoke: cargo nextest is required" >&2; exit 1; }

tmp="$(mktemp -d /tmp/mmux-smoke.XXXXXX)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/repo"
(cd "$tmp/repo" && git init -q && printf '# smoke\n' >README.md && git add README.md && git -c user.name=smoke -c user.email=smoke@example.invalid commit -qm init)

# wrappers: the fleet's panes get a temp HOME / CLAUDE_CONFIG_DIR / CODEX_HOME; the real agents
# need yours to find their logins
wrap() {
  local name="$1" real="$2"
  printf '#!/bin/sh\nexport HOME=%q\nunset CLAUDE_CONFIG_DIR CODEX_HOME XDG_CONFIG_HOME XDG_CACHE_HOME XDG_DATA_HOME XDG_STATE_HOME\nexec %q "$@"\n' "$HOME" "$real" >"$tmp/bin/$name"
  chmod 755 "$tmp/bin/$name"
}
wrap claude "$claude_bin"
wrap codex "$codex_bin"
echo "agent-smoke: claude $("$claude_bin" --version 2>/dev/null | head -1), codex $("$codex_bin" --version 2>/dev/null | head -1)"
echo "agent-smoke: repo $tmp/repo"

cd "$repo_root"
MMUX_AGENT_SMOKE=1 MMUX_SMOKE_CLAUDE="$tmp/bin/claude" MMUX_SMOKE_CODEX="$tmp/bin/codex" MMUX_SMOKE_REPO="$tmp/repo" \
  cargo nextest run -p mmux-fakefleet --test agent_fleet --run-ignored only -E 'test(real_harness_smoke)' --no-capture --retries 0
echo "agent-smoke: repo after the run:"
(cd "$tmp/repo" && git status --short && for f in smoke-*.txt; do [ -e "$f" ] && echo "$f: $(cat "$f")"; done) || true
