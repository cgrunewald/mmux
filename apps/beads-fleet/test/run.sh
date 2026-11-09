#!/usr/bin/env bash
# beads-fleet proof: node unit tests, the design-diff of the worker loop, the fleet tests
# (test/beads_fleet.rs on mmux-fakefleet: real daemons, Mac relay, wss hub, controller, the app's
# node services, a scripted agent), then f53's agent-session fleet tests
# (crates/mmux-fakefleet/tests/agent_fleet.rs: fake-claude / fake-codex sessions, MCP bead_done,
# human takeover, killed agents and workers; nextest, no retries). Temp HOME/XDG for everything
# that runs the app; never the real home, never a real `bd`, never a real claude / codex.
# Afterwards no app service, pane, fake agent or bridge may be left (pgrep).
#   usage: apps/beads-fleet/test/run.sh [cargo test filter for beads_fleet]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
cd "$repo"

tmp="$(mktemp -d /tmp/bfrun.XXXXXX)"
cleanup() { rm -rf "$tmp"; }
trap cleanup EXIT

# 1. build with the caller's environment (the toolchain and its rustc wrapper read the real
#    home); nothing of the app or the fleet runs here
echo "== build the fleet test"
cp Cargo.lock "$here/Cargo.lock"
bin="$(CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}" cargo test --manifest-path "$here/Cargo.toml" --test beads_fleet --no-run --message-format=json 2>/dev/null |
  node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{for(const l of s.split("\n")){try{const m=JSON.parse(l);if(m.reason==="compiler-artifact"&&m.target?.name==="beads_fleet"&&m.executable)console.log(m.executable)}catch{}}})')"
[ -x "$bin" ] || { echo "run.sh: build failed; rerun: cargo test --manifest-path $here/Cargo.toml --no-run" >&2; exit 1; }
echo "== build the agent-session fleet test (f53)"
(cd "$repo" && cargo nextest run -p mmux-fakefleet --test agent_fleet --no-run 2>&1 | tail -3)

# f53: the agent-session fleet tests run under nextest with the caller's toolchain env (nextest
# itself needs it); the test gives every node a temp HOME / CLAUDE_CONFIG_DIR / CODEX_HOME, sets
# its own temp CLAUDE_CONFIG_DIR / CODEX_HOME and runs only the fakes
agent_status=0
caller_unset=()
caller_set=()
for v in HOME XDG_CONFIG_HOME XDG_CACHE_HOME XDG_DATA_HOME XDG_STATE_HOME XDG_RUNTIME_DIR CLAUDE_CONFIG_DIR CODEX_HOME BEADS_DIR; do
  if [ -n "${!v+x}" ]; then caller_set+=("$v=${!v}"); else caller_unset+=("-u" "$v"); fi
done
agent_fleet() {
  echo "== agent-session fleet tests (nextest, --retries 0)"
  (cd "$repo" && env ${caller_unset[@]+"${caller_unset[@]}"} "${caller_set[@]}" MMUX_AGENTS_TTY=0 cargo nextest run -p mmux-fakefleet --test agent_fleet --retries 0 --no-fail-fast 2>&1) | tee "$tmp/agent_fleet.out" | grep -E '^\s+(PASS|FAIL|FLAKY|SIGKILL|TIMEOUT|SLOW)|Summary|error' || true
  grep -q 'FLAKY' "$tmp/agent_fleet.out" && { echo "run.sh: FLAKY in the agent fleet tests" >&2; agent_status=1; }
  grep -qE 'Summary .* [0-9]+ tests? run: [0-9]+ passed' "$tmp/agent_fleet.out" || agent_status=1
  grep -qE 'Summary .*(failed|timed out|flaky|leaky)' "$tmp/agent_fleet.out" && agent_status=1
  [ "$agent_status" = 0 ] || tail -60 "$tmp/agent_fleet.out" >&2
}

# 2. everything that runs gets a temp home
export HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/xdg/config" XDG_CACHE_HOME="$tmp/xdg/cache" \
  XDG_DATA_HOME="$tmp/xdg/data" XDG_STATE_HOME="$tmp/xdg/state" XDG_RUNTIME_DIR="$tmp/xdg/run" \
  CLAUDE_CONFIG_DIR="$tmp/claude" CODEX_HOME="$tmp/codex" BEADS_DIR="$tmp/beads"
mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR" "$CLAUDE_CONFIG_DIR" "$CODEX_HOME"

# this app's services (cwd = a fake fleet's beads-fleet bundle) and test agents (/tmp/bft*/agent.sh)
# that no running test binary owns: the fleet's daemons run inside the test binary, so whatever
# ours started and left behind has no test binary (`…/deps/<name>-<hash>`) among its ancestors
# once it exits. Processes under another test binary still running (another worker's run of a
# fake fleet with this app) are not ours. Other projects' `node server.mjs` are left alone.
orphan() {
  local p="$1" i=0
  while [ -n "$p" ] && [ "$p" != 1 ] && [ "$p" != 0 ] && [ "$i" -lt 32 ]; do
    p="$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' ')"
    [ -n "$p" ] && [ "$p" != 1 ] && ps -o command= -p "$p" 2>/dev/null | grep -q '/deps/[A-Za-z0-9_]*-[0-9a-f]\{16\}' && return 1
    i=$((i + 1))
  done
  return 0
}
leftovers() {
  local p cwd
  for p in $(pgrep -f 'node (server|worker)\.mjs' || true); do
    orphan "$p" || continue
    cwd="$(lsof -a -p "$p" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p')"
    case "$cwd" in */mmf*/apps/beads-fleet/bundles/*) echo "$p node $cwd" ;; esac
  done
  for p in $(pgrep -f '/tmp/bft[^ ]*/agent\.sh' || true); do
    orphan "$p" && ps -o pid=,command= -p "$p"
  done
  # f53: fake agents and MCP bridges of a fake fleet (/tmp/mmf*) that no test binary owns
  for p in $(pgrep -f '(fake-claude|fake-codex|mcp-bridge|agent-hook).*/tmp/mmf' || true); do
    orphan "$p" && ps -o pid=,command= -p "$p"
  done
  true
}
before="$(leftovers)"
if [ -n "$before" ]; then
  echo "run.sh: beads-fleet processes already running before the test:" >&2
  echo "$before" >&2
  exit 1
fi

echo "== node --test apps/beads-fleet/test/*.test.mjs"
node --test apps/beads-fleet/test/*.test.mjs

echo "== design-diff"
"$here/design-diff.sh"

agent_fleet

echo "== fleet tests"
t0=$(date +%s)
status=0
"$bin" --test-threads=1 --nocapture "$@" || status=$?
echo "fleet tests: $(( $(date +%s) - t0 )) s, exit $status"

left="$(leftovers)"
if [ -n "$left" ]; then
  echo "run.sh: processes left after the fleet tests:" >&2
  echo "$left" >&2
  exit 1
fi
echo "no beads-fleet service, pane, fake agent or bridge left"
[ "$agent_status" = 0 ] || { echo "run.sh: the agent fleet tests failed" >&2; exit 1; }
exit "$status"
