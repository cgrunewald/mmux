#!/usr/bin/env bash
# matrix case j-fish (see run.sh): R-FISH, fishbox (login shell fish): bootstrap, connect, mmux open, worktree, diff
exec "$(dirname "$0")/run.sh" j "$@"
