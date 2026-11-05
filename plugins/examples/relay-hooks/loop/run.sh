#!/bin/sh
# Republish our own topic to the other node. `mmux signal` carries MMUX_BUS_HOPS on.
cat > /dev/null
case "$MMUX_NODE" in
atlas) peer=forge ;;
*) peer=atlas ;;
esac
exec mmux signal "$MMUX_BUS_TOPIC" "{\"from\":\"$MMUX_NODE\",\"hops\":$MMUX_BUS_HOPS}" --to "$peer"
