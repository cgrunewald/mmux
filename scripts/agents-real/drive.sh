#!/usr/bin/env bash
# drive.sh: runs INSIDE the agents-real container (scripts/agents-real.sh copies it in).
# Real Claude Code, Codex and Gemini CLI in real mmuxd panes, against mockapi.py on 127.0.0.1
# (the container has no network). Every state comes from `mmux agents watch --json`, recorded
# with a timestamp per line in $OUT/watch.jsonl (the host replays it through the app's
# AgentsModel to count alerts).
#
#   claude-hooks   hooks installed: idle → working → blocked → (Enter) → working → blocked →
#                  (Enter) → working → done → (typing) idle; Esc at a prompt → idle; resize
#                  while idle stays idle; /exit → gone
#   claude-screen  no hooks, screen only: the same turn; ends idle (no done pattern for claude)
#   codex-hooks    hooks + notify installed and trusted; Codex's own OSC 7501 wins
#   codex-plain    no hooks: OSC 7501 only
#   codex-stale    the shared app-server daemon has a stale $MMUX_PANE: no phantom agent
#   gemini-screen  screen only: working → blocked (boxed "Allow execution") → … → idle
#
# Prints `== <scenario>` blocks, `  trail: …` lines and ends with `drive: PASS` or
# `drive: FAIL <scenario> (<why>)`.
set -uo pipefail
OUT=${OUT:-/tmp/real}
mkdir -p "$OUT"
export MMUX_SOCKET=/tmp/m/d.sock MMUXD_SOCKET=/tmp/m/d.sock MMUX_BOOTSTRAP=never
KEY=sk-ant-mock-0000000000000000000000
SCEN=setup

say() { printf '%s\n' "$*"; }
fail() {
  say "  screen of $SCEN:"
  mmux snapshot "local:$SCEN" --text 2>/dev/null | grep -v '^\s*$' | tail -n 14 | sed 's/^/    | /'
  say "drive: FAIL $SCEN ($*)"
  exit 1
}

# ---------------------------------------------------------------- setup
# (a re-run in a kept container starts over)
pkill -f '^mmux (daemon serve|agents watch)' 2>/dev/null
pkill -f '^python3 /tmp/agents-real/mockapi' 2>/dev/null
pkill -f '^/home/dev/[.]codex[a-z-]*/packages/' 2>/dev/null
sleep 0.5
rm -rf /tmp/m ~/.local/state/mmux && mkdir -m700 /tmp/m
mkdir -p ~/work ~/.config/mmux
: >"$OUT/mock.log"
(setsid python3 /tmp/agents-real/mockapi.py 8765 "$OUT/mock.log" >"$OUT/mock.err" 2>&1 &)
(RUST_LOG=info,mmuxd::agents=debug setsid mmux daemon serve --socket /tmp/m/d.sock >"$OUT/mmuxd.log" 2>&1 &)
for _ in $(seq 50); do [ -S /tmp/m/d.sock ] && break; sleep 0.1; done
[ -S /tmp/m/d.sock ] || fail "mmuxd did not start: $(cat "$OUT/mmuxd.log")"
(setsid sh -c 'mmux agents watch --json 2>/dev/null | jq -c --unbuffered "{t: (now*1000|floor), ev: .}"' >"$OUT/watch.jsonl" &)
sleep 1

# Claude Code: onboarding done, the mock key approved, ~/work trusted (the screens are real, but
# not what this run is about). Two config dirs: with and without hooks.
for d in claude-hooks claude-screen; do
  mkdir -p ~/.$d
  python3 - "$HOME/.$d/.claude.json" "$KEY" <<'EOF'
import json, sys
json.dump({"hasCompletedOnboarding": True, "hasSeenAutoDefaultNotice": True,
           "customApiKeyResponses": {"approved": [sys.argv[2][-20:]], "rejected": []},
           "projects": {"/home/dev/work": {"hasTrustDialogAccepted": True}}}, open(sys.argv[1], "w"))
EOF
done
CLAUDE_CONFIG_DIR=$HOME/.claude-hooks mmux agents hooks install claude >"$OUT/hooks-claude.txt" 2>&1 || fail "hooks install claude: $(cat "$OUT/hooks-claude.txt")"
# Codex: the mock as a custom provider; on-request approvals (the mock asks to run outside the
# sandbox, which needs approval); ~/work trusted.
for d in codex-hooks codex-plain codex-stale; do
  mkdir -p ~/.$d
  cat >~/.$d/config.toml <<'EOF'
model = "mock-model"
model_provider = "mock"
approval_policy = "on-request"
sandbox_mode = "read-only"

[model_providers.mock]
name = "Mock"
base_url = "http://127.0.0.1:8765/v1"
env_key = "MOCK_API_KEY"
wire_api = "responses"

[projects."/home/dev/work"]
trust_level = "trusted"
EOF
done
for d in codex-hooks codex-stale; do
  CODEX_HOME=$HOME/.$d mmux agents hooks install codex >"$OUT/hooks-$d.txt" 2>&1 || fail "hooks install codex: $(cat "$OUT/hooks-$d.txt")"
done
# Gemini CLI: API-key auth picked, ~/work trusted.
mkdir -p ~/.gemini
printf '{"security":{"auth":{"selectedType":"gemini-api-key"}}}' >~/.gemini/settings.json
printf '{"/home/dev/work":"TRUST_FOLDER"}' >~/.gemini/trustedFolders.json
say "versions: $(claude --version 2>/dev/null | head -n 1) · $(codex --version 2>/dev/null) · gemini $(gemini --version 2>/dev/null)"

# ---------------------------------------------------------------- helpers
# The watch lines of session $1 as `state/source` (gone → gone), after line $2.
trail() { tail -n +"$((${2:-0} + 1))" "$OUT/watch.jsonl" | jq -r --arg s "$1" 'select(.ev.session==$s) | .ev | if .gone then "gone" else .state+"/"+.source end' | tr '\n' ' ' | sed 's/ $//'; }
mark() { wc -l <"$OUT/watch.jsonl" | tr -d ' '; }
# The agent row of session $1 (`state/source`), or empty.
row() { mmux agents ls --json --direct 2>/dev/null | jq -r --arg s "$1" '(if type=="array" then . else .agents end)[] | select(.session==$s) | .state+"/"+.source' | head -n 1; }
# wait_row <state/source regex> [seconds]
wait_row() {
  local end=$((SECONDS + ${2:-30})) r=
  while :; do
    r=$(row "$SCEN")
    [[ "$r" =~ ^($1)$ ]] && return 0
    [ "$SECONDS" -ge "$end" ] && fail "never $1 (last ${r:-no row}; trail: $(trail "$SCEN"))"
    sleep 0.2
  done
}
wait_gone() {
  local end=$((SECONDS + ${1:-20}))
  until [ -z "$(row "$SCEN")" ] && trail "$SCEN" | grep -q 'gone$'; do
    [ "$SECONDS" -ge "$end" ] && fail "never gone (trail: $(trail "$SCEN"))"
    sleep 0.2
  done
}
# wait_screen <regex> [seconds]
wait_screen() {
  local end=$((SECONDS + ${2:-30}))
  until mmux snapshot "local:$SCEN" --text 2>/dev/null | grep -Eq -- "$1"; do
    [ "$SECONDS" -ge "$end" ] && fail "screen never showed /$1/"
    sleep 0.2
  done
}
send() { mmux send "local:$SCEN" "$1" >/dev/null; }
key() { mmux send -e "local:$SCEN" "$1" >/dev/null; }
prompt() { send "$1"; sleep 0.4; key '\r'; }
# hold <state/source regex> <seconds>: the row stays that for that long, no new watch line
hold() {
  local m r end=$((SECONDS + $2))
  m=$(mark)
  while [ "$SECONDS" -lt "$end" ]; do
    r=$(row "$SCEN")
    [[ "$r" =~ ^($1)$ ]] || fail "left $1 while holding: $r (trail since: $(trail "$SCEN" "$m"))"
    sleep 0.3
  done
  [ -z "$(trail "$SCEN" "$m")" ] || fail "changed while holding $1: $(trail "$SCEN" "$m")"
}
# resize_idle <state/source regex>: resize the pane twice while idle; it must stay idle
resize_idle() {
  python3 /tmp/agents-real/resize.py "local:$SCEN" 100x30 140x45 3 >"$OUT/$SCEN-resize.txt" 2>&1
  python3 /tmp/agents-real/resize.py "local:$SCEN" 140x45 70x20 3 >>"$OUT/$SCEN-resize.txt" 2>&1
  say "  resize: $(grep '^total' "$OUT/$SCEN-resize.txt" | tr '\n' ' ')"
  hold "$1" 6
}
# settle: until the screen hasn't changed for 6 s (≤ 40 s). Claude Code redraws its footer
# ~9 s after launch, a short screen-only "working" that isn't what a resize check is about.
settle() {
  local end=$((SECONDS + 40)) h= last= same=0
  while [ "$SECONDS" -lt "$end" ] && [ "$same" -lt 6 ]; do
    h=$(mmux snapshot "local:$SCEN" --text 2>/dev/null | md5sum)
    if [ "$h" = "$last" ]; then same=$((same + 1)); else same=0; fi
    last=$h
    sleep 1
  done
}
# Codex's "Hooks need review" dialog: "2. Trust all and continue". Codex reads keys only some
# seconds after it draws the dialog and then applies the queued ones (three Downs wrap around),
# so: one Down, wait for it to land, only then another.
trust_hooks() {
  local i j
  for i in 1 2 3; do
    key '\e[B'
    for j in $(seq 40); do
      mmux snapshot "local:$SCEN" --text | grep -q '› 2\. Trust all' && break 2
      sleep 0.5
    done
  done
  key '\r'
}
expect_trail() { # expect_trail <regex>
  local got
  got=$(trail "$SCEN")
  say "  trail: $got"
  [[ "$got" =~ ^($1)$ ]] || fail "trail: want /$1/"
}
start() { # start <scenario> <command…>
  SCEN=$1
  shift
  say ""
  say "== $SCEN"
  mmux new -d -s "$SCEN" -- bash -c "cd ~/work && exec $*" >/dev/null || fail "mmux new"
}

CLAUDE_ENV="ANTHROPIC_BASE_URL=http://127.0.0.1:8765 ANTHROPIC_API_KEY=$KEY DISABLE_AUTOUPDATER=1 DISABLE_TELEMETRY=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"

# ---------------------------------------------------------------- claude, hooks
start claude-hooks env CLAUDE_CONFIG_DIR=\$HOME/.claude-hooks "$CLAUDE_ENV" claude --permission-mode default
wait_screen 'manual mode|for shortcuts'
wait_row 'idle/hook'
resize_idle 'idle/hook'
prompt "create the files"
wait_row 'working/hook|blocked/hook'
wait_row 'blocked/hook'
wait_screen 'Do you want to proceed'
key '\r' # 1. Yes
wait_row 'working/hook|blocked/hook'
wait_screen 'mmux-real-2'
wait_row 'blocked/hook'
key '\r'
wait_row 'done/hook'
send "x" # typing in a done pane: idle
wait_row 'idle/hook'
key '\x7f'
# Esc at a prompt: Claude runs no hook (no Stop on interrupts); the screen settles it
prompt "and once more"
wait_row 'blocked/hook'
wait_screen 'Do you want to proceed'
key '\e'
wait_screen 'Interrupted'
wait_row 'idle/hook' 20
prompt "/exit"
wait_gone
expect_trail 'idle/hook working/hook blocked/hook working/hook blocked/hook working/hook done/hook idle/hook working/hook blocked/hook idle/hook gone'

# ---------------------------------------------------------------- claude, screen only
start claude-screen env CLAUDE_CONFIG_DIR=\$HOME/.claude-screen "$CLAUDE_ENV" claude --permission-mode default
wait_screen 'manual mode|for shortcuts'
wait_row 'idle/(process|screen)' 20 # the launch's first draw is not work
settle
wait_row 'idle/(process|screen)' 20
resize_idle 'idle/(process|screen)'
prompt "create the files"
wait_row 'working/screen'
wait_row 'blocked/screen'
sleep 6 # a person reads it: screen-sourced alerts wait heuristic_confirm_ms (5 s)
key '\r'
wait_screen 'mmux-real-2'
wait_row 'blocked/screen' 30
sleep 6
key '\r'
wait_screen 'Done: created the files'
wait_row 'idle/screen' 30 # claude has no done pattern: quiet with no pattern → idle
prompt "and once more"
wait_row 'blocked/screen'
sleep 6
key '\e'
wait_row 'idle/screen' 20
prompt "/exit"
wait_gone
expect_trail '(idle/process )?(working/screen idle/screen )*working/screen blocked/screen working/screen blocked/screen working/screen idle/screen working/screen blocked/screen (working/screen )?idle/screen gone'

# ---------------------------------------------------------------- codex, hooks + notify
start codex-hooks env CODEX_HOME=\$HOME/.codex-hooks MOCK_API_KEY=mock codex
# new hooks: Codex asks to trust them (it draws its composer first, then the dialog)
wait_screen 'Hooks need review' 40
wait_row 'blocked/osc' # Codex says so itself (OSC 7501 blocked) while its trust dialog shows
trust_hooks
wait_screen 'Ask Codex'
wait_row 'idle/osc'
resize_idle 'idle/osc'
prompt "create the files"
wait_row 'blocked/osc'
wait_screen 'Would you like to run'
send "y"
wait_screen 'mmux-real-2'
wait_row 'blocked/osc'
send "y"
wait_row 'done/osc'
send "x"
wait_row 'idle/osc'
key '\x7f'
prompt "and once more"
wait_row 'blocked/osc'
key '\e'
wait_row 'idle/osc'
key '\x03'
sleep 0.3
key '\x03'
wait_gone
expect_trail '(idle/process )?((working|idle)/screen )*(blocked/osc )?idle/osc working/osc blocked/osc working/osc blocked/osc working/osc done/osc idle/osc working/osc blocked/osc (working/osc )?idle/osc gone'

# ---------------------------------------------------------------- codex, no hooks
start codex-plain env CODEX_HOME=\$HOME/.codex-plain MOCK_API_KEY=mock codex
wait_screen 'Ask Codex'
wait_row 'idle/(osc|process)' # Codex's first OSC may wait for its first turn
prompt "create the files"
wait_row 'blocked/osc'
send "y"
wait_screen 'mmux-real-2'
wait_row 'blocked/osc'
send "y"
wait_row 'done/osc'
key '\x03'
sleep 0.3
key '\x03'
wait_gone
expect_trail '(idle/process )?((working|idle)/screen )*(idle/osc )?working/osc blocked/osc working/osc blocked/osc working/osc done/osc (idle/osc )?gone'

# ---------------------------------------------------------------- codex, stale app-server env
# Codex runs hooks and notify from a shared app-server daemon that the first Codex started; its
# $MMUX_PANE is that first pane's. Start it from a shell pane, quit Codex (the shell stays), then
# run Codex with hooks in another pane: the shell pane must never get an agent.
pkill -f '^/home/dev/[.]codex[a-z-]*/packages/' 2>/dev/null
SCEN=codex-stale-shell
say ""
say "== $SCEN + codex-stale"
mmux new -d -s codex-stale-shell -- bash >/dev/null
sleep 0.5
prompt "cd ~/work && CODEX_HOME=\$HOME/.codex-stale MOCK_API_KEY=mock codex"
wait_screen 'Hooks need review' 40
trust_hooks
wait_screen 'Ask Codex'
key '\x03'
sleep 0.3
key '\x03'
wait_screen '\$ *$'
wait_gone # the first Codex left the shell pane
pgrep -f '^/home/dev/[.]codex[a-z-]*/packages/.*app-server' >/dev/null && say "  app-server daemon outlives the first Codex: $(tr '\0' '\n' </proc/"$(pgrep -f '^/home/dev/[.]codex[a-z-]*/packages/.*app-server' | head -n 1)"/environ | grep '^MMUX_PANE=')"
m0=$(mark)
start codex-stale env CODEX_HOME=\$HOME/.codex-stale MOCK_API_KEY=mock codex
wait_screen 'Ask Codex'
wait_row 'idle/(osc|process)' # Codex's first OSC may wait for its first turn
prompt "create the files"
wait_row 'blocked/osc'
send "y"
wait_screen 'mmux-real-2'
wait_row 'blocked/osc'
send "y"
wait_row 'done/osc'
sleep 2 # Stop hook + notify land by now
shell_trail=$(trail codex-stale-shell "$m0")
say "  shell pane after the first Codex left: '${shell_trail}'"
[ -z "$shell_trail" ] || { SCEN=codex-stale-shell; fail "a phantom agent in the shell pane: $shell_trail"; }
key '\x03'
sleep 0.3
key '\x03'
wait_gone
expect_trail '(idle/process )?((working|idle)/screen )*(idle/osc )?working/osc blocked/osc working/osc blocked/osc working/osc done/osc (idle/osc )?gone'

# ---------------------------------------------------------------- gemini, screen only
start gemini-screen env GEMINI_API_KEY=mock GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:8765 gemini
wait_screen 'Type your message'
wait_row 'idle/(process|screen)' 20
settle
wait_row 'idle/(process|screen)' 20
resize_idle 'idle/(process|screen)'
prompt "create the files"
wait_row 'working/screen'
wait_screen 'Allow execution'
wait_row 'blocked/screen'
sleep 6
key '\r' # 1. Allow once
wait_screen 'mmux-real-2'
wait_row 'blocked/screen' 30
sleep 6
key '\r'
wait_screen 'Done: created the files'
wait_row 'idle/screen' 30
key '\x03'
sleep 0.3
key '\x03'
wait_gone
expect_trail '(idle/process )?(working/screen idle/screen )*working/screen blocked/screen working/screen blocked/screen working/screen idle/screen gone'

say ""
say "mock: $(grep -c ' -> tool' "$OUT/mock.log") tool calls, $(grep -c ' -> text' "$OUT/mock.log") texts, $(grep -c unknown "$OUT/mock.log") unknown requests"
say "drive: PASS"
