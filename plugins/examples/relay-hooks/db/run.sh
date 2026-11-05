#!/bin/sh
# stdin = the message data as JSON; env MMUX_BUS_{ID,TOPIC,FROM,KIND,HOPS}, MMUX_NODE.
# stdout = the reply (requests). `mmux` is on PATH (the daemon's own dir comes first).
data=$(cat)
case "$MMUX_BUS_KIND" in
request)
  printf '{"migrated":true,"node":"%s","asked_by":"%s"}\n' "$MMUX_NODE" "$MMUX_BUS_FROM"
  ;;
*)
  # The headless relay names the Mac's own daemon `local` (policy alias `mac`).
  # MMUX_BUS_HOPS is inherited, so this republish counts toward MAX_HOPS.
  exec mmux signal notify.migrated "{\"node\":\"$MMUX_NODE\",\"deploy\":$data}" --to local
  ;;
esac
