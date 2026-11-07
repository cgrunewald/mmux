#!/bin/sh
# prints which bundle it runs, then idles until stopped
echo "demo $(cat VERSION) $MMUX_ROLE $MMUX_APP_VERSION"
exec /bin/sleep 600
