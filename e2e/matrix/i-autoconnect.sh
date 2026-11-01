#!/usr/bin/env bash
# matrix case i-autoconnect (see run.sh): R-AUTOCONNECT, a live app core retries atlas on its own (sshd down, auth restored + wake)
exec "$(dirname "$0")/run.sh" i "$@"
