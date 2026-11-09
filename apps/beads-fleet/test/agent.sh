#!/bin/sh
# The test agent (config.agent_cmd in the fleet tests): `sh agent.sh <shared dir> "$BEAD"`.
# Says working / done with OSC 7501 (what mmux's agent tracking reads, docs/agents.md), appends
# {"bead": <prompt>} to $HOME/seen.jsonl (the node's own temp home) when its work is finished.
#   hold-<x>: the first run anywhere (mkdir is the fleet-wide once) writes $HOME to
#             <shared>/started-<x>, then waits for <shared>/release-<x> (≤ 120 s).
shared="$1"
p="$2"
printf '\033]7501;state=working:app=claude\007'
echo "working on $p"
case "$p" in
hold-*)
  if mkdir "$shared/once-$p" 2>/dev/null; then
    echo "$HOME" >"$shared/started-$p"
    i=0
    while [ ! -e "$shared/release-$p" ] && [ "$i" -lt 1200 ]; do
      sleep 0.1
      i=$((i + 1))
      # like an agent's hooks on every tool call: still working
      [ $((i % 5)) -eq 0 ] && printf '\033]7501;state=working:app=claude\007'
    done
  fi
  ;;
esac
sleep 0.2
printf '{"bead":"%s"}\n' "$p" >>"$HOME/seen.jsonl"
echo "done $p"
printf '\033]7501;state=done:app=claude\007'
# stay up a moment so the pane's agent reads `done` before the foreground process changes
# (f47: 1 s; the worker's agents.wait sees the state change within milliseconds)
sleep 1
