#!/bin/sh
# The test agent of the real fleet e2e (beads-fleet `agent_cmd` = `sh /opt/mmux-e2e/agent.sh "$BEAD"`),
# after apps/beads-fleet/test/agent.sh: says working / done with OSC 7501 (mmux's agent tracking)
# and records the run in the shared volume, one file per machine:
#   /shared/start-<host>.jsonl  {"bead": p}  when it starts
#   /shared/seen-<host>.jsonl   {"bead": p}  when its work is finished (a bead run twice shows twice)
# Prompts `slow-*` work for 3 s (the failure stories cut links while they run); others 0.2 s.
p="$1"
h=$(hostname)
printf '\033]7501;state=working:app=claude\007'
echo "working on $p"
printf '{"bead":"%s"}\n' "$p" >>"/shared/start-$h.jsonl"
case "$p" in
slow-*) i=0; while [ "$i" -lt 6 ]; do sleep 0.5; i=$((i + 1)); printf '\033]7501;state=working:app=claude\007'; done ;;
*) sleep 0.2 ;;
esac
printf '{"bead":"%s"}\n' "$p" >>"/shared/seen-$h.jsonl"
echo "done $p"
printf '\033]7501;state=done:app=claude\007'
# stay up a moment so the pane's agent reads `done` before the foreground process changes
sleep 1
