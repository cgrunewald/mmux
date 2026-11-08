#!/bin/sh
# A fake `gh` for gh-prs tests (never the real one: it would use the user's GitHub account).
# Every call appends one line to $FAKE_GH_LOG, else to calls.log next to the dir it was called
# from (the fleet test links <tmp>/bin/gh to this file: services get no FAKE_GH_* env, and this
# file is executed as is, never a fresh copy): the machine, its pid (an `exec sleep` keeps it),
# whether a token came in (yes/no, never the value) and the arguments. By repo (`-R <repo>`):
#   acme/web, acme/api   canned JSON from $FAKE_GH_DIR/<name>.json
#   acme/locked          not logged in (exit 4, gh's own words)
#   acme/limited         rate limit; `gh api rate_limit` answers the reset time
#   acme/gone            no such repo
#   acme/slow            hangs (exec sleep: the timeout's kill reaches it)
#   acme/huge            more output than the cap
real="$(readlink "$0" || echo "$0")"
log="${FAKE_GH_LOG:-$(dirname "$0")/../calls.log}"
dir="${FAKE_GH_DIR:-$(dirname "$real")/fixtures}"
tok=no
[ -n "$GH_TOKEN" ] && tok=yes
echo "node=${MMUX_NODE:-none} pid=$$ token=$tok args=$*" >> "$log"
if [ "$1" = "api" ] && [ "$2" = "rate_limit" ]; then
  echo '{"resources":{"core":{"reset":1765299000},"graphql":{"limit":5000,"remaining":0,"reset":1765300000}}}'
  exit 0
fi
repo=""
prev=""
for a in "$@"; do
  [ "$prev" = "-R" ] && repo="$a"
  prev="$a"
done
case "$repo" in
  acme/web) cat "$dir/web.json" ;;
  acme/api) cat "$dir/api.json" ;;
  acme/locked)
    echo "HTTP 401: Bad credentials (https://api.github.com/graphql)" >&2
    echo "Try authenticating with:  gh auth login" >&2
    exit 4 ;;
  acme/limited)
    echo "GraphQL: API rate limit exceeded for user ID 1. (rateLimit)" >&2
    exit 1 ;;
  acme/gone)
    echo "GraphQL: Could not resolve to a Repository with the name 'acme/gone'. (repository)" >&2
    exit 1 ;;
  acme/slow) exec sleep 30 ;;
  acme/huge) head -c 300000 /dev/zero | tr '\0' 'x' ;;
  *)
    echo "fake gh: unexpected repo [$repo] token ghp_abcdefghijklmnop1234" >&2
    exit 2 ;;
esac
