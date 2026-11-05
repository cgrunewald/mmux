#!/usr/bin/env bash
# agents-demo.sh: agent tracking end to end with real binaries (docs/agents.md; bead a17).
# Two daemons on one machine stand in for two hosts; fake agents (fake-agent.py) stand in
# for Claude Code, Codex and Gemini CLI.
#
#   mac   = `mmux daemon serve` (the relay's local node)   ◄── `mmux relay run` (no rules:
#   atlas = `mmux daemon serve`  ◄─ command connector          only the built-in agent rule)
#   `mmux agents watch --json` (both machines) and `mmux listen` on mac run throughout.
#
#   1 atlas  gemini --script work:2,ask (no OSC, no hooks): Process presence, then Screen
#            working → blocked after quiet; `agents ls --json` says source screen
#   2 mac    claude --osc --script work:1,done: Osc working → done (mac: heuristics = false)
#   3 mac    `mmux agents hooks install codex` (temp CODEX_HOME) + codex --hook-cmd: Codex's
#            documented hooks + notify run `mmux agents report` → Hook working → done
#   4 atlas  OSC 7501 state=idle while the screen still shows (y/n): idle/osc, and it stays
#            idle through 2 more quiet cycles (Osc > Screen)
#   5 watch  saw every transition in order; agent-notify (on atlas) ran once, for the
#            blocked agent; atlas's agent.state reached mac's bus (built-in relay rule)
#   6 atlas  claude whose hook runs `mmux agents report` with no $MMUX_PANE (as on a machine
#            reached by ssh): OSC 7501 to the terminal → osc working → blocked
#
# Everything lives in a temp dir (sockets, HOMEs, CODEX_HOME, config.toml); real ~/.config/mmux,
# ~/.claude and ~/.codex are never read or written. Exit 0 = every step passed; otherwise the
# last line is `agents-demo: FAIL step N (...)`.
#
# Negative control: MMUX_AGENTS_NEGATIVE=flat (test-only, read by the daemons' engine.rs) makes
# every source tier equal (latest wins). Step 4 must then FAIL; harness/agents/check expects that.
#
# Env: MMUX_BIN (default target/debug/mmux, built here); KEEP=1 keeps the temp dir (kept on
# failure by default; KEEP=0 removes it anyway).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
if [ -z "${MMUX_BIN:-}" ]; then
  cargo build -q -p mmux-cli --bin mmux
  MMUX_BIN="$ROOT/target/debug/mmux"
fi
MMUX=$MMUX_BIN
NEG=${MMUX_AGENTS_NEGATIVE:-}
T=$(mktemp -d /tmp/mad.XXXXXX) # short: unix socket paths are limited to ~104 bytes
BASE_PATH="/usr/bin:/bin:/usr/sbin:/sbin"
QUIET_MS=1500
STEP=0
PIDS=()

say() { printf '%s\n' "$*"; }
step() { STEP=$1; say ""; say "== step $1: $2"; }
fail() {
  {
    say "--- watch (last 12 lines):"
    tail -n 12 "$T/watch.jsonl" 2>/dev/null || true
    say "agents-demo: FAIL step $STEP ($*)"
  } >&2
  KEEP=${KEEP:-1}
  exit 1
}
# A pid and everything under it: `cmd &` on a shell function backgrounds a subshell whose child
# is the real program, so killing only $! orphans it (a reconnecting `agents watch` ran for days).
kill_tree() {
  local c
  for c in $(pgrep -P "$1" 2>/dev/null); do kill_tree "$c"; done
  kill "$1" 2>/dev/null || true
}
cleanup() {
  local rc=$?
  for p in "${PIDS[@]}"; do kill_tree "$p"; done
  wait 2>/dev/null || true
  if [ "${KEEP:-0}" = 1 ]; then say "agents-demo: kept $T"; else rm -rf "$T"; fi
  exit $rc
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# A daemon in $T/<name> with its own HOME and fast agent timing.
daemon() {
  local n=$1 d="$T/$1"
  mkdir -p "$d/home/.local/bin" "$d/home/.config/mmux" "$d/home/.local/share/mmux/hooks" "$d/codex" "$d/claude"
  ln -s "$MMUX" "$d/home/.local/bin/mmuxd" # "installed", so the connect probe finds it
  # mac runs only agents that report (OSC, hooks): no screen heuristics there (daemon.toml [agents])
  cat >"$d/home/.config/mmux/daemon.toml" <<EOF
[agents]
heuristics = $([ "$n" = mac ] && echo false || echo true)

[agents.timing]
appear_ms = 300
gone_ms = 600
scan_ms = 200
active_window_ms = 1000
quiet_ms = $QUIET_MS
min_work_ms = 500
coalesce_ms = 100
EOF
  # agent-notify on the remote node only (its README): on mac it would also see atlas's agent.state
  # copies (built-in rule) and signal notify.agent a second time
  [ "$n" = mac ] || cp -R plugins/examples/agent-notify "$d/home/.local/share/mmux/hooks/agent-notify"
  env -i HOME="$d/home" PATH="$BASE_PATH" TMPDIR="$T" CODEX_HOME="$d/codex" CLAUDE_CONFIG_DIR="$d/claude" \
    ${NEG:+MMUX_AGENTS_NEGATIVE="$NEG"} "$MMUX" daemon serve --socket "$d/d.sock" >"$d/mmuxd.log" 2>&1 &
  PIDS+=($!)
}
# `on <node> <mmux args…>`: the mmux CLI on that node (MMUXD_SOCKET = its daemon).
on() {
  local n=$1
  shift
  env -i HOME="$T/cli" PATH="$BASE_PATH" MMUXD_SOCKET="$T/$n/d.sock" CODEX_HOME="$T/$n/codex" CLAUDE_CONFIG_DIR="$T/$n/claude" "$MMUX" "$@"
}
# The CLI as the user on the Mac: both machines from config.toml, no app aggregate.
cli() {
  env -i HOME="$T/cli" PATH="$BASE_PATH" MMUX_CONFIG="$T/config.toml" MMUX_CTL="$T/no-app.sock" MMUX_SOCKET="$T/no-local.sock" \
    MMUX_BOOTSTRAP=never XDG_CONFIG_HOME="$T/cli/cfg" "$MMUX" "$@"
}
# `ls --json` rows for `<machine> <app>` (jq, one compact object or empty).
row() { cli agents ls --json --direct 2>/dev/null | jq -c --arg m "$1" --arg a "$2" '(if type=="array" then . else .agents end)[] | select(.machine==$m and .app==$a)' | head -n 1; }
# wait_row <machine> <app> <state> <source> [seconds]: until ls shows it; prints the row.
wait_row() {
  local end=$((SECONDS + ${5:-20})) r=
  while :; do
    r=$(row "$1" "$2")
    if [ -n "$r" ] && [ "$(jq -r '.state+"/"+.source' <<<"$r")" = "$3/$4" ]; then printf '%s\n' "$r"; return 0; fi
    [ "$SECONDS" -ge "$end" ] && fail "$1 $2 never reached $3/$4 in agents ls (last: ${r:-no row})"
    sleep 0.2
  done
}
# The watch transitions of `<machine> <app>` as `state/source` words (gone → gone).
trail() { jq -r --arg m "$1" --arg a "$2" 'select(.machine==$m and .app==$a) | if .gone then "gone" else .state+"/"+.source end' "$T/watch.jsonl" | tr '\n' ' ' | sed 's/ $//'; }
# expect_trail <machine> <app> <regex>: the whole trail matches (ERE).
expect_trail() {
  local got
  got=$(trail "$1" "$2")
  [[ "$got" =~ ^$3$ ]] || fail "watch trail for $1 $2: want /$3/, got '$got'"
  say "  watch $1 $2: $got"
}
wait_file() {
  local end=$((SECONDS + ${3:-20}))
  until [ -s "$1" ]; do
    [ "$SECONDS" -ge "$end" ] && fail "$2"
    sleep 0.1
  done
}

say "agents-demo: $T${NEG:+  (NEGATIVE CONTROL: MMUX_AGENTS_NEGATIVE=$NEG)}"
mkdir -p "$T/cli/cfg" "$T/bin" "$T/relay"
for a in claude codex gemini; do
  cp crates/mmuxd/tests/fixtures/agents/fake-agent.py "$T/bin/$a"
  chmod +x "$T/bin/$a"
done
# What Codex does at a step (public docs: developers.openai.com/codex hooks + config `notify`): run
# every [[hooks.<Event>]] command in $CODEX_HOME/config.toml with the event JSON on stdin, and at a
# turn's end the `notify` argv with the JSON as its last argument.
cat >"$T/bin/codex-hooks" <<'EOF'
#!/bin/sh
''''exec python3 -I "$0" "$@" #'''
# (the system python3 may predate tomllib: read the two shapes `hooks install` writes)
import json, os, re, subprocess, sys
ev = {"working": "UserPromptSubmit", "blocked": "PermissionRequest", "done": "Stop", "idle": "SessionStart"}[sys.argv[1]]
hooks, notify, sect = {}, None, ""
for line in open(os.path.join(os.environ["CODEX_HOME"], "config.toml")):
    m = re.match(r"\s*\[\[hooks\.(\w+)(\.hooks)?\]\]", line)
    if m:
        sect = m.group(1)
        continue
    m = re.match(r"\s*(command|notify)\s*=\s*(.+)$", line)
    if m and m.group(1) == "notify":
        notify = json.loads(m.group(2))
    elif m:
        hooks.setdefault(sect, []).append(json.loads(m.group(2)))
payload = {"hook_event_name": ev, "session_id": "demo", "cwd": os.getcwd()}
if ev == "PermissionRequest":
    payload["tool_name"] = "Bash"
for cmd in hooks.get(ev, []):
    subprocess.run(cmd, shell=True, input=json.dumps(payload).encode(), check=False)
if ev == "Stop" and notify:
    subprocess.run(notify + [json.dumps({"type": "agent-turn-complete", "turn-id": "1"})], check=False)
EOF
chmod +x "$T/bin/codex-hooks"

for n in mac atlas; do daemon "$n"; done
for n in mac atlas; do
  end=$((SECONDS + 20))
  until [ -S "$T/$n/d.sock" ]; do
    [ "$SECONDS" -ge "$end" ] && fail "mmuxd $n did not start: $(cat "$T/$n/mmuxd.log")"
    sleep 0.1
  done
done
for n in mac atlas; do
  cat >>"$T/config.toml" <<EOF
[hosts.$n]
connect = "$n"
[connectors.$n]
kind = "command"
stream = "'$MMUX' daemon bridge --socket '$T/$n/d.sock'"
exec = "HOME='$T/$n/home' sh -c {cmd}"
EOF
done
# the relay: mac is its local node, atlas a host; relay.toml has no rules (built-ins only)
sed -n '/^\[hosts.atlas\]/,$p' "$T/config.toml" >"$T/relay-config.toml"
: >"$T/relay.toml"
env -i HOME="$T/relay" PATH="$BASE_PATH" TMPDIR="$T" XDG_CONFIG_HOME="$T/relay/cfg" MMUX_RELAY_CONFIG="$T/relay.toml" \
  MMUX_CONFIG="$T/relay-config.toml" MMUX_BOOTSTRAP=never MMUX_SOCKET="$T/mac/d.sock" \
  "$MMUX" relay run --json >"$T/relay.log" 2>"$T/relay.err" &
PIDS+=($!)
on mac listen 'notify.agent' --json >"$T/notify.jsonl" 2>"$T/notify.err" &
PIDS+=($!)
on mac listen 'agent.*' --json >"$T/bus.jsonl" 2>"$T/bus.err" &
PIDS+=($!)
cli agents watch --json >"$T/watch.jsonl" 2>"$T/watch.err" &
PIDS+=($!)
end=$((SECONDS + 30))
until grep -q 'watching 2 of 2' "$T/watch.err" 2>/dev/null; do
  [ "$SECONDS" -ge "$end" ] && fail "agents watch never connected to both machines: $(cat "$T/watch.err")"
  sleep 0.1
done
end=$((SECONDS + 60))
until jq -e 'select(.type=="node_attached" and .node=="atlas")' "$T/relay.log" >/dev/null 2>&1; do
  [ "$SECONDS" -ge "$end" ] && fail "relay never attached atlas: $(tail -n 5 "$T/relay.err")"
  sleep 0.1
done
say "  mac + atlas up; watch on both; relay attached atlas (built-in rule only)"

# ---------------------------------------------------------------------------
step 1 "atlas: gemini, no OSC, no hooks -> process, screen working -> blocked"
# The pane: gemini in front; a background helper sends OSC 7501 idle to the pane's tty once
# $T/go-idle exists (step 4; what an agent hook writing to /dev/tty does).
cli new atlas -d -s gem -- /bin/sh -c "(while [ ! -e '$T/go-idle' ]; do sleep 0.1; done; printf '\\033]7501;state=idle:app=gemini\\007') & exec '$T/bin/gemini' --script work:2,ask" >/dev/null
r=$(wait_row atlas gemini blocked screen 30)
say "  ls: $(jq -c '{machine,app,state,source,detail}' <<<"$r")"
expect_trail atlas gemini '(idle/process )?working/screen blocked/screen'

# ---------------------------------------------------------------------------
step 2 "mac: claude --osc -> osc working -> done"
cli new mac -d -s cl -- "$T/bin/claude" --osc --script work:1,done >/dev/null
r=$(wait_row mac claude done osc)
say "  ls: $(jq -c '{machine,app,state,source}' <<<"$r")"
expect_trail mac claude '(idle/process )?working/osc done/osc'

# ---------------------------------------------------------------------------
step 3 "mac: hooks install codex + codex --hook-cmd -> hook working -> done"
out=$(on mac agents hooks install codex)
say "  hooks install: $(tr '\n' ' ' <<<"$out" | cut -c1-110)"
grep -q 'agents report --from codex' "$T/mac/codex/config.toml" || fail "no mmux hook in CODEX_HOME/config.toml"
st=$(on mac agents hooks status codex)
[[ "$st" == *installed* && "$st" != *"not installed"* && "$st" != *partly* ]] || fail "hooks status codex: $st"
cli new mac -d -s cx -- "$T/bin/codex" --hook-cmd "$T/bin/codex-hooks 2>>$T/codex-hooks.err" --script work:1,done >/dev/null
r=$(wait_row mac codex done hook)
say "  ls: $(jq -c '{machine,app,state,source,detail}' <<<"$r")"
[ "$(jq -r .detail <<<"$r")" = "turn complete" ] || fail "codex detail: $(jq -r .detail <<<"$r")"
expect_trail mac codex '(idle/process )?(idle/hook )?working/hook done/hook'

# ---------------------------------------------------------------------------
step 4 "precedence: OSC idle on atlas while the screen still shows (y/n)"
touch "$T/go-idle"
r=$(wait_row atlas gemini idle osc)
say "  ls: $(jq -c '{state,source}' <<<"$r")"
cli snapshot atlas:gem --text 2>/dev/null | grep -q '(y/n)' || fail "atlas screen no longer shows (y/n)"
n0=$(trail atlas gemini | wc -w)
sleep "$(awk "BEGIN{print 2*$QUIET_MS/1000+1}")" # two more quiet cycles (+1 s)
r=$(row atlas gemini)
[ "$(jq -r '.state+"/"+.source' <<<"$r")" = "idle/osc" ] || fail "after 2 quiet cycles atlas gemini is $(jq -r '.state+"/"+.source' <<<"$r"), want idle/osc (a lower tier overrode OSC)"
[ "$(trail atlas gemini | wc -w)" = "$n0" ] || fail "atlas gemini changed after OSC idle: $(trail atlas gemini)"
say "  still idle/osc after $((2 * QUIET_MS)) ms + 1 s; screen still shows (y/n)"

# ---------------------------------------------------------------------------
step 5 "watch order, agent-notify once, bus copy on mac"
expect_trail atlas gemini '(idle/process )?working/screen blocked/screen idle/osc'
expect_trail mac claude '(idle/process )?working/osc done/osc'
expect_trail mac codex '(idle/process )?(idle/hook )?working/hook done/hook'
wait_file "$T/notify.jsonl" "agent-notify never signalled notify.agent to mac"
sleep 1 # a second line would arrive by now
nn=$(grep -c . "$T/notify.jsonl")
[ "$nn" = 1 ] || fail "agent-notify ran $nn times, want 1: $(cat "$T/notify.jsonl")"
jq -e '.from=="atlas" and .data.agent.app=="gemini" and .data.agent.state=="blocked"' "$T/notify.jsonl" >/dev/null || fail "notify.agent is not atlas gemini blocked: $(cat "$T/notify.jsonl")"
say "  agent-notify: 1 notify.agent on mac (atlas gemini blocked)"
nb=$(jq -c 'select(.from=="atlas" and .topic=="agent.state" and .data.agent.app=="gemini" and .data.agent.state=="blocked")' "$T/bus.jsonl" 2>/dev/null | grep -c . || true)
[ "$nb" -ge 1 ] || fail "atlas agent.state blocked never reached mac's bus (built-in rule): $(head -c 400 "$T/bus.jsonl")"
say "  bus: atlas agent.state blocked on mac's bus via the built-in rule"

# ---------------------------------------------------------------------------
step 6 "atlas: hook with no mmux pane (as across ssh) -> OSC to the terminal -> osc working -> blocked"
# `mmux agents report` with $MMUX_PANE unset: what a hook on a machine reached by ssh sees. It can't
# tell a daemon, so it writes OSC 7501 to the agent's terminal; this pane's mmuxd reads it.
cli new atlas -d -s tty -- "$T/bin/claude" --hook-cmd "env -u MMUX_PANE '$MMUX' agents report --from claude --state" --script work:1,ask >/dev/null
r=$(wait_row atlas claude blocked osc)
say "  ls: $(jq -c '{machine,app,state,source}' <<<"$r")"
expect_trail atlas claude '(idle/process )?(idle/osc )?working/osc blocked/osc'

ls=$(cli agents ls --direct)
say "$ls" | sed 's/^/  /'

say ""
say "agents-demo: PASS (6 steps)"
