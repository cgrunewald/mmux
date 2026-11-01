#!/usr/bin/env bash
# matrix case k-sshpass (see run.sh): R-SSHPASS, pwbox (password only): askpass, one prompt, remembered, wrong stored, cancel
exec "$(dirname "$0")/run.sh" k "$@"
