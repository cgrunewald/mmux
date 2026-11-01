#!/usr/bin/env bash
# matrix case h-service (see run.sh): systemd --user registration + H1 handoff under systemd
exec "$(dirname "$0")/run.sh" h "$@"
