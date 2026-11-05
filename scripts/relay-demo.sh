#!/usr/bin/env bash
# relay-demo.sh: the relay + bus end to end with real binaries (docs/relay.html;
# bead 17-integration). Three daemons on one machine stand in for three hosts.
#
#   mac   = `mmux daemon serve` (the relay's local node: named `local`; `mac` addresses it
#           in rules, `--to mac` and bridge endpoints)
#   atlas = `mmux daemon serve`  ◄─┐ command connector `mmux daemon bridge --socket …`
#   forge = `mmux daemon serve`  ◄─┤
#                                  └── `mmux relay run --json` (headless relay, MMUX_SOCKET = mac)
#
#   1 relay.toml: rules, bridge pg atlas:<p> → forge:<pg>, [push] db+loop → atlas, loop → forge
#   2 push        db + loop hooks land on atlas, loop on forge
#   3 signal      forge deploy.done → atlas db hook → notify.migrated → `mmux listen` on mac
#   4 request     forge db.migrate --wait → the db hook's JSON reply
#   5 denied      atlas deploy.done --to forge --wait → exit 3 + relay denied line with the hint
#   6 durable     relay down, forge --durable → queued; relay up → delivered exactly once
#   7 bridge      TCP echo on forge:<pg>; client → atlas:<p>; 1 MiB round trip
#   8 plugin      bus-echo on mac serves echo.**; forge echo.hi '"x"' --to mac --wait → "x"
#   9 hop limit   loop hook atlas ⇄ forge dies: relay `dropped: more than 4 hops`
#
# Everything lives in a temp dir (sockets, HOMEs, relay.toml, config.toml); the
# real ~/.config/mmux is never read or written. Exit 0 = every step passed;
# otherwise the last line is `relay-demo: FAIL step N (...)`.
#
# Negative control: MMUX_RELAY_NEGATIVE=allow-all makes the relay's router allow
# every topic (test-only hook in crates/mmux-relay/src/router.rs). Step 5 must
# then FAIL; harness/check runs it and expects exactly that.
#
# Env: MMUX_BIN (default target/debug/mmux, built here); KEEP=1 keeps the temp dir
# (kept on failure by default; KEEP=0 removes it anyway).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
if [ -z "${MMUX_BIN:-}" ]; then
  cargo build -q -p mmux-cli --bin mmux
  MMUX_BIN="$ROOT/target/debug/mmux"
fi
MMUX=$MMUX_BIN
NEG=${MMUX_RELAY_NEGATIVE:-}
T=$(mktemp -d /tmp/mrd.XXXXXX) # short: unix socket paths are limited to ~104 bytes
HOOKS="$ROOT/plugins/examples/relay-hooks"
# The bus-echo plugin runs `node`; daemons get a fake HOME, so resolve the real binary (not a shim).
NODE_DIR=$(dirname "$(node -e 'process.stdout.write(process.execPath)')")
BASE_PATH="$NODE_DIR:/usr/bin:/bin:/usr/sbin:/sbin"
STEP=0
PIDS=()
# A pid and everything under it: `cmd &` on a shell function backgrounds a subshell whose child
# is the real program, so killing only $! would orphan it.
kill_tree() {
  local c
  for c in $(pgrep -P "$1" 2>/dev/null); do kill_tree "$c"; done
  kill "$1" 2>/dev/null || true
}
RELAY_PID=
LOG=

say() { printf '%s\n' "$*"; }
step() { STEP=$1; say ""; say "== step $1: $2"; }
# stderr: fail may run inside $(…) (wait_event); set -e then ends the script.
fail() {
  {
    say "--- relay log ($LOG, last 15 lines):"
    tail -n 15 "$LOG" 2>/dev/null || true
    say "relay-demo: FAIL step $STEP ($*)"
  } >&2
  KEEP=${KEEP:-1} # keep the evidence unless KEEP=0
  exit 1
}
cleanup() {
  local rc=$?
  for p in "${PIDS[@]}" $RELAY_PID; do kill_tree "$p"; done
  wait 2>/dev/null || true
  if [ "${KEEP:-0}" = 1 ]; then say "relay-demo: kept $T"; else rm -rf "$T"; fi
  exit $rc
}
trap cleanup EXIT
trap 'exit 130' INT TERM

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }

# A daemon in $T/<name> with its own HOME (state, data, hooks, plugins all inside).
daemon() {
  local n=$1 d="$T/$1"
  mkdir -p "$d/home/.local/bin"
  ln -s "$MMUX" "$d/home/.local/bin/mmuxd" # "installed", so the connect probe finds it
  env -i HOME="$d/home" PATH="$BASE_PATH" TMPDIR="$T" "$MMUX" daemon serve --socket "$d/d.sock" >"$d/mmuxd.log" 2>&1 &
  PIDS+=($!)
}
# `on <node> <mmux args…>`: run the mmux CLI on that node (MMUXD_SOCKET = its daemon).
on() {
  local n=$1
  shift
  env -i HOME="$T/cli" PATH="$BASE_PATH" MMUXD_SOCKET="$T/$n/d.sock" "$MMUX" "$@"
}
relay_start() {
  LOG=$1
  env -i HOME="$T/relay" PATH="$BASE_PATH" TMPDIR="$T" XDG_CONFIG_HOME="$T/relay/cfg" \
    MMUX_RELAY_CONFIG="$T/relay.toml" MMUX_CONFIG="$T/config.toml" MMUX_BOOTSTRAP=never \
    MMUX_SOCKET="$T/mac/d.sock" ${NEG:+MMUX_RELAY_NEGATIVE="$NEG"} \
    "$MMUX" relay run --json >"$LOG" 2>"$LOG.err" &
  RELAY_PID=$!
}
relay_stop() {
  kill -TERM "$RELAY_PID"
  local rc=0
  wait "$RELAY_PID" || rc=$?
  RELAY_PID=
  [ "$rc" = 0 ] || fail "relay exited $rc on SIGTERM"
}
# Relay JSON lines matching a jq filter.
events() { jq -cR "fromjson? | select($1)" <"$LOG"; }
# wait_event <jq filter> <what> [seconds]: the first matching relay line.
wait_event() {
  local end=$((SECONDS + ${3:-20})) got
  while :; do
    got=$(events "$1" | head -n 1)
    [ -n "$got" ] && { printf '%s\n' "$got"; return 0; }
    [ "$SECONDS" -ge "$end" ] && fail "relay never printed $2"
    sleep 0.1
  done
}
# No relay log may show a bridge reported down by a listen that lost a race
# (`relay.listen` twice at attach → AddrInUse while the listener is live).
no_listen_race() {
  local d
  d=$(cat "$T"/relay*.log 2>/dev/null | jq -cR 'fromjson? | select(.type=="bridge_down" and (.reason | test("Address already in use")))' | head -n 3)
  [ -z "$d" ] || fail "spurious bridge_down (listen race): $d"
}
# wait_file <file> <what> [seconds]: until the file is non-empty.
wait_file() {
  local end=$((SECONDS + ${3:-20}))
  until [ -s "$1" ]; do
    [ "$SECONDS" -ge "$end" ] && fail "$2"
    sleep 0.1
  done
}

say "relay-demo: $T${NEG:+  (NEGATIVE CONTROL: MMUX_RELAY_NEGATIVE=$NEG)}"
mkdir -p "$T/cli" "$T/relay/cfg"
# bus-echo on mac: the example plugin, enabled with the permission it declares
# (before the daemon starts: it scans its plugins dir once at startup).
P="$T/mac/home/.local/share/mmux/plugins"
mkdir -p "$P/bus-echo/dist"
cp plugins/examples/bus-echo/plugin.toml "$P/bus-echo/"
cp plugins/examples/bus-echo/dist/main.mjs plugins/examples/bus-echo/dist/mmux-sdk.mjs "$P/bus-echo/dist/"
printf '{"plugins":{"bus-echo":{"enabled":true,"grants":["bus.publish"]}}}\n' >"$P/.state.json"
for n in mac atlas forge; do daemon "$n"; done
for n in mac atlas forge; do
  end=$((SECONDS + 20))
  until [ -S "$T/$n/d.sock" ]; do
    [ "$SECONDS" -ge "$end" ] && fail "mmuxd $n did not start: $(cat "$T/$n/mmuxd.log")"
    sleep 0.1
  done
done
# config.toml: atlas and forge are hosts behind a command connector (as ssh would be).
for n in atlas forge; do
  cat >>"$T/config.toml" <<EOF
[hosts.$n]
connect = "$n"
[connectors.$n]
kind = "command"
stream = "'$MMUX' daemon bridge --socket '$T/$n/d.sock'"
exec = "HOME='$T/$n/home' sh -c {cmd}"
EOF
done

# ---------------------------------------------------------------------------
step 1 "relay.toml"
PG=$(free_port)
BP=$(free_port)
cat >"$T/relay.toml" <<EOF
allow = [
  "forge -> atlas topic:deploy.**",
  "forge -> atlas topic:db.*",
  "atlas -> forge port:$PG",
  "* -> mac topic:notify.*",
  "forge -> mac topic:echo.**",
  "atlas -> forge topic:loop.*",
  "forge -> atlas topic:loop.*",
]

[[bridge]]
id = "pg"
from = "atlas:$BP"
to = "forge:$PG"

[push]
atlas = ["$HOOKS/db", "$HOOKS/loop"]
forge = ["$HOOKS/loop"]
EOF
on mac relay list --config "$T/relay.toml" | sed 's/^/  /'
relay_start "$T/relay1.log"
for n in local atlas forge; do wait_event ".type==\"node_attached\" and .node==\"$n\"" "$n attached" 60 >/dev/null; done
wait_event '.type=="config_loaded" and .rules==7 and .bridges==1' "config_loaded rules=7 bridges=1" >/dev/null
say "  relay: local, atlas, forge attached; 7 rules, 1 bridge"

# ---------------------------------------------------------------------------
step 2 "push: hooks land on their hosts"
for nh in atlas:db atlas:loop forge:loop; do
  n=${nh%%:*} h=${nh#*:}
  e=$(wait_event ".type==\"pushed\" and .node==\"$n\" and .name==\"$h\"" "pushed $h -> $n")
  say "  $e"
done
[ -z "$(events '.type=="push_failed"')" ] || fail "push_failed: $(events '.type=="push_failed"')"
[ -d "$T/atlas/home/.local/share/mmux/hooks/db" ] || fail "db hook not installed on atlas"
[ ! -d "$T/forge/home/.local/share/mmux/hooks/db" ] || fail "db hook leaked onto forge"

# ---------------------------------------------------------------------------
step 3 "forge deploy.done → atlas db hook → notify.migrated on mac"
on mac listen 'notify.*' --once --json >"$T/notify.out" 2>"$T/notify.err" &
LISTEN=$!
PIDS+=("$LISTEN")
sleep 0.5
on forge signal deploy.done '{"sha":"abc"}' --to atlas || fail "signal exit $?"
wait_file "$T/notify.out" "mac never got notify.* ($(cat "$T/notify.err"))" 60
got=$(head -n 1 "$T/notify.out")
say "  mac listen: $got"
[ "$(jq -r '[.topic, .from, .data.node, .data.deploy.sha] | join(" ")' <<<"$got")" = "notify.migrated atlas atlas abc" ] ||
  fail "expected notify.migrated from atlas carrying sha abc: $got"

# ---------------------------------------------------------------------------
step 4 "forge db.migrate --wait → the hook's reply"
rc=0
reply=$(on forge signal db.migrate '{}' --to atlas --wait --timeout 30s 2>"$T/req.err") || rc=$?
say "  exit $rc: $reply"
[ "$rc" = 0 ] || fail "db.migrate exit $rc: $(cat "$T/req.err")"
[ "$(jq -r '[.migrated, .node, .asked_by] | map(tostring) | join(" ")' <<<"$reply")" = "true atlas forge" ] || fail "reply $reply"

# ---------------------------------------------------------------------------
step 5 "denied: atlas deploy.done --to forge (no rule)"
rc=0
out=$(on atlas signal deploy.done '{"sha":"nope"}' --to forge --wait --timeout 10s 2>&1) || rc=$?
say "  exit $rc: $out"
d=$(events '.type=="denied" and .from=="atlas" and .to=="forge" and .what=="topic:deploy.done"' | head -n 1)
say "  relay: ${d:-<no denied line>}"
[ "$rc" = 3 ] || fail "expected exit 3 (denied), got $rc: $out"
[ "$(jq -r .allow_hint <<<"$d")" = "mmux relay allow 'atlas -> forge topic:deploy.done'" ] || fail "no denied line with the allow hint"

# ---------------------------------------------------------------------------
step 6 "durable: queued while the relay is down, delivered once"
on atlas listen 'deploy.*' --json >"$T/durable.out" 2>/dev/null &
PIDS+=($!)
relay_stop
sleep 0.5
rc=0
out=$(on forge signal deploy.done '{"sha":"durable-1"}' --durable --to atlas 2>&1) || rc=$?
say "  relay down: exit $rc: $out"
[ "$rc" = 0 ] || fail "durable signal exit $rc"
id=$(sed -n 's/.*queued \([0-9A-Z]*\) .*/\1/p' <<<"$out")
[ -n "$id" ] || fail "not queued: $out"
relay_start "$T/relay2.log"
e=$(wait_event ".type==\"routed\" and .id==\"$id\"" "routed $id" 60)
say "  relay up: $e"
[ "$(jq -r .ok <<<"$e")" = true ] || fail "durable delivery failed: $e"
sleep 3 # a second delivery (origin redelivery, relay replay) would show up here
n=$(grep -c '"durable-1"' "$T/durable.out" || true)
say "  atlas received it $n time(s)"
[ "$n" = 1 ] || fail "durable message delivered $n times"

# ---------------------------------------------------------------------------
step 7 "bridge: atlas:$BP → forge:$PG, 1 MiB round trip"
wait_event '.type=="bridge_up" and .id=="pg"' "bridge pg up" >/dev/null
python3 - "$PG" >"$T/echo.log" 2>&1 <<'EOF' &
import socket, sys, threading
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1]))); s.listen(8)
def serve(c):
    while (b := c.recv(65536)):
        c.sendall(b)
    c.close()
while True:
    c, _ = s.accept(); threading.Thread(target=serve, args=(c,), daemon=True).start()
EOF
PIDS+=($!)
sleep 0.5
out=$(python3 - "$BP" <<'EOF' 2>&1
import os, socket, sys, threading, time
data = os.urandom(1 << 20); got = bytearray(); t = time.time()
c = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=20)
w = threading.Thread(target=c.sendall, args=(data,)); w.start()
while len(got) < len(data):
    b = c.recv(65536)
    if not b: break
    got += b
w.join(); c.close()
print(f"{len(got)} bytes back in {time.time() - t:.2f}s, {'identical' if bytes(got) == data else 'DIFFERENT'}")
sys.exit(0 if bytes(got) == data else 1)
EOF
) || fail "bridge round trip: $out"
say "  $out"
no_listen_race

# ---------------------------------------------------------------------------
step 8 "plugin: bus-echo on mac serves echo.**"
rc=1
for _ in 1 2 3; do # the first request starts node; give it a second chance
  rc=0
  out=$(on forge signal echo.hi '"x"' --to mac --wait --timeout 20s 2>&1) || rc=$?
  [ "$rc" = 0 ] && break
  sleep 1
done
say "  exit $rc: $out"
[ "$rc" = 0 ] && [ "$out" = '"x"' ] || fail "echo.hi: exit $rc: $out"

# ---------------------------------------------------------------------------
step 9 "hop limit: the loop hook (atlas ⇄ forge) dies"
on forge signal loop.ping '{}' --to atlas || fail "loop.ping exit $?"
e=$(wait_event '.type=="routed" and .topic=="loop.ping" and .ok==false' "a dropped loop.ping" 90)
say "  relay: $e"
[ "$(jq -r .error <<<"$e")" = "dropped: more than 4 hops" ] || fail "loop not cut at the hop limit: $e"
sleep 3
hops=$(events '.type=="routed" and .topic=="loop.ping"' | jq -r '"\(.from)->\(.to) \(.ok)"' | tr '\n' ' ')
say "  loop.ping routes: $hops"
[ "$(events '.type=="routed" and .topic=="loop.ping" and .ok==true' | wc -l | tr -d ' ')" = 4 ] || fail "expected 4 deliveries before the drop: $hops"
[ "$(events '.type=="routed" and .topic=="loop.ping"' | wc -l | tr -d ' ')" = 5 ] || fail "the loop kept going: $hops"

relay_stop
no_listen_race
say ""
say "relay-demo: PASS (9 steps)"
