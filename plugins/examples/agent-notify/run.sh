#!/bin/sh
# stdin = the agent.state event as JSON (compact):
#   {"agent":{"address":"t3","app":"claude","label":"Claude Code","state":"blocked",...},"prev":"working","gone":false}
# `mmux` is on PATH (the daemon's own dir comes first).
data=$(cat)
case "$data" in
*'"gone":true'*) exit 0 ;; # the agent went away; nothing to answer
esac
case "$data" in
*'"state":"blocked"'*) exec mmux signal notify.agent "$data" --to mac ;;
esac
exit 0
