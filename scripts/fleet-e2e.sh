#!/usr/bin/env bash
# The real fleet e2e (bead f42): the fake-fleet traces on real sockets, TLS, sshd and process
# boundaries. Docker Linux machines run the static musl `mmux` (CLI + mmuxd), a wss hub in accept
# mode serves fabric devboxes, a CONNECT proxy carries devbox-8's link, and this Mac runs only the
# headless controller CLI (temp HOME). beads-fleet is installed and the stories run against it.
#
#   scripts/fleet-e2e.sh up [--break-pin]   build, start compose project mmux-fleet-e2e, enroll, sign
#                                           the network doc, install apps/beads-fleet
#   scripts/fleet-e2e.sh test               the checks; one PASS/FAIL line each, a summary, exit 1 on any FAIL
#   scripts/fleet-e2e.sh down               remove the project's containers, network, volume and the state dir
#   scripts/fleet-e2e.sh test --mac-vm      not supported: see "macOS" below (exits 2)
#
#   host: mmux --headless (temp HOME, config.toml) ─ docker exec -i … mmuxd bridge ─► hub, devbox-7, devbox-8, beads-hub
#                                                  └ ssh -F <state>/ssh_config (127.0.0.1:$FLEET_E2E_HOME1_PORT) ─► home-1
#   mmux-f42-mmuxfleet: devbox-7 ─ws→ hub · devbox-8 ─CONNECT proxy→ hub · beads-hub (server, queue) ─ws→ hub
#                       home-1 (fabric home) ─lan ws→ hub         hub: wss://hub:8443/bus (127.0.0.1:$FLEET_E2E_HUB_PORT on the host)
#
# Checks (`test`): 20 beads done exactly once across devbox-7/devbox-8/home-1 · devbox-7 cut off
# the network (docker network disconnect) for 10 s while it runs a bead: it resumes, no duplicate ·
# `docker restart` of the hub while beads run: links re-establish, every durable beads.done lands
# once · devbox-8's traffic in the proxy's counter · a forged `from` (devbox-8's key claiming to be
# devbox-7, from a program inside devbox-8) denied at the hub (feed line) · `mmux net status` of devbox-7.
#
# --break-pin: the signed network doc pins a wrong hub fingerprint (one hex digit flipped). The pin
# is fleet-wide (a signed doc, no per-machine override), so every ws link stays down, devbox-8's
# included, and the 20-beads / proxy checks fail.
#
# macOS (f58): this host is the control node without the app — a host mmuxd (node `mac`) dialing the
# hub on 127.0.0.1, and the headless `mmux relay run` (loads the signed fleet docs) as fabric home's hub
# and the home<->devboxes gateway (e2e/fleet/mac-relay.sh). Checks: the Mac relay holds the docs; a
# ≥ 3 MiB beads-fleet install onto devbox-7 by a controller with no direct path (bus only, through
# the wss hub); home-1's request to the server through the Mac gateway (trace 3). The app itself runs
# only in the VM (scripts/vm-run.sh), which cannot reach 127.0.0.1-only ports: `test --mac-vm` exits 2.
#
# Hard rules: compose project mmux-fleet-e2e, every container/network/volume named mmux-f42-*,
# published ports on 127.0.0.1 only, mmux-e2e-* untouched, nothing written under the real HOME
# (the controller gets a temp HOME/XDG_*, ssh gets -F with its own key and known_hosts), TLS certs
# are the hub's throwaway self-signed pair inside its container. Env: CARGO_TARGET_DIR (builds),
# MMUX_FLEET_E2E_STATE (default /tmp/mmux-f42-fleet-e2e), FLEET_E2E_HUB_PORT (28443),
# FLEET_E2E_HOME1_PORT (22441).
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT" || exit 1
E2E="$ROOT/e2e/fleet"
PROJECT=mmux-fleet-e2e
NET=mmux-f42-mmuxfleet
STATE=${MMUX_FLEET_E2E_STATE:-/tmp/mmux-f42-fleet-e2e}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
export FLEET_E2E_HUB_PORT=${FLEET_E2E_HUB_PORT:-28443} FLEET_E2E_HOME1_PORT=${FLEET_E2E_HOME1_PORT:-22441}
export FLEET_E2E_BIN="$STATE/bin" FLEET_E2E_SEED="$STATE/seed"
export MMUX_AGENTS_TTY=0
COMPOSE=(docker compose -p "$PROJECT" -f "$E2E/compose.yaml")
NODES=(hub devbox-7 devbox-8 beads-hub home-1)
WORKERS=(devbox-7 devbox-8 home-1)
APP=beads-fleet
BUDGET=$("$ROOT/scripts/dist.sh" --print-budget)   # f56: CONTRACTS §11 budget, one source of truth in dist.sh
BUDGET_MB=$(awk "BEGIN{printf \"%g\", $BUDGET/1000000}")  # f56
C="$STATE/ctl"
# shellcheck source=e2e/fleet/mac-relay.sh disable=SC1091  # f58
. "$E2E/mac-relay.sh"  # f58: the Mac side (host mmuxd `mac` + headless relay), its checks

say() { printf 'fleet-e2e: %s\n' "$*" >&2; }
die() { say "ERROR: $*"; exit 1; }
now() { date +%s; }
c_of() { echo "mmux-f42-$1"; }

# ------------------------------------------------------------------ build

# cargo zigbuild with a zig it can drive (as scripts/build-linux.sh picks one)
zigbuild() {
  local c err rc
  for c in ${MMUX_ZIG:-} zig@0.16.0 path zig@0.15.2; do
    if [ "$c" = path ]; then command -v zig >/dev/null || continue; Z=()
    else command -v mise >/dev/null || continue; Z=(mise exec "$c" --); fi
    err=$(mktemp); rc=0
    ${Z[@]+"${Z[@]}"} cargo zigbuild "$@" 2>"$err" || rc=$?
    if [ $rc -ne 0 ] && grep -q 'Failed to find zig' "$err"; then rm -f "$err"; continue; fi
    cat "$err" >&2; rm -f "$err"; return $rc
  done
  say "no usable zig for cargo-zigbuild"; return 1
}

triple() {
  case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in
    aarch64|arm64) echo aarch64-unknown-linux-musl ;;
    x86_64|amd64) echo x86_64-unknown-linux-musl ;;
    *) die "unknown docker architecture" ;;
  esac
}

build() {
  local t; t=$(triple)
  # 1. the musl `mmux` (R-SINGLE: CLI + daemon), dist profile `ship` as scripts/dist.sh builds it.
  #    (dist.sh stages from ./target only; with CARGO_TARGET_DIR elsewhere we call its builder.)
  say "build: mmux -> $t (profile ship)"
  local bin="$CARGO_TARGET_DIR/$t/ship/mmux" sz mark="$STATE/build-start"
  touch "$mark"
  # build-linux.sh exits 1 after a good build when CARGO_TARGET_DIR is not ./target (its size
  # listing looks in ./target): judge by the binary being rebuilt or up to date, not by its rc
  scripts/build-linux.sh --target "$t" -p mmux-cli --profile ship >&2
  [ -f "$bin" ] || die "musl build failed: no $bin"
  [ "$bin" -nt "$mark" ] || [ -z "$(find crates Cargo.lock -newer "$bin" -print -quit 2>/dev/null)" ] || die "musl build failed: $bin is older than the sources"
  sz=$(stat -f %z "$bin" 2>/dev/null || stat -c %s "$bin")
  file "$bin" | grep -q 'statically linked' || die "$bin is not static: $(file -b "$bin")"
  say "musl mmuxd (mmux, R-SINGLE): $sz bytes ($(awk "BEGIN{printf \"%.2f\", $sz/1000000}") MB), budget ≤ $BUDGET_MB MB"  # f56
  echo "$sz" >"$STATE/musl-size"
  if [ "$sz" -gt "$BUDGET" ]; then  # f56
    [ "${FLEET_E2E_OVER_BUDGET:-}" = 1 ] || die "musl mmux is $sz bytes: over the $BUDGET_MB MB budget (CONTRACTS §11). FLEET_E2E_OVER_BUDGET=1 runs the rest anyway; test then reports the budget as FAIL"
    say "WARNING: over the $BUDGET_MB MB budget; continuing because FLEET_E2E_OVER_BUDGET=1"
  fi
  # 2. the e2e tools (CONNECT proxy, forger): outside the workspace, the workspace lock copied in
  say "build: fleet-proxy, fleet-forge -> $t"
  cp Cargo.lock "$E2E/tools/Cargo.lock"
  zigbuild --manifest-path "$E2E/tools/Cargo.toml" --target "$t" >&2 || die "tools build failed"
  # 3. the host controller CLI
  say "build: mmux (host controller)"
  cargo build -p mmux-cli --bin mmux >&2 || die "host build failed"
  mkdir -p "$STATE/bin"
  for f in "$bin" "$CARGO_TARGET_DIR/$t/debug/fleet-proxy" "$CARGO_TARGET_DIR/$t/debug/fleet-forge"; do
    cp -f "$f" "$STATE/bin/" || die "stage $f"
  done
}

# ------------------------------------------------------------------ controller (host, temp HOME)

ctl() {
  env -i PATH="$PATH" DOCKER_HOST="$(cat "$C/docker-host")" TERM=dumb MMUX_AGENTS_TTY=0 MMUX_SSH_ASKPASS=0 \
    HOME="$C/home" XDG_CONFIG_HOME="$C/home/.config" XDG_DATA_HOME="$C/home/.local/share" \
    XDG_CACHE_HOME="$C/home/.cache" XDG_STATE_HOME="$C/home/.local/state" XDG_RUNTIME_DIR="$C/run" \
    CLAUDE_CONFIG_DIR="$C/claude" CODEX_HOME="$C/codex" MMUX_CONFIG="$C/config.toml" \
    MMUX_SOCKET="$F58_SOCK" MMUX_CTL="$C/run/no-app.sock" MMUX_FLEET_CONTROL=mac \
    "$CARGO_TARGET_DIR/debug/mmux" "$@" --headless
}

write_ctl_config() {
  mkdir -p "$C/home/.config" "$C/home/.local/share" "$C/home/.cache" "$C/home/.local/state" "$C/run" "$C/claude" "$C/codex"
  chmod 700 "$C/run"
  docker context inspect --format '{{.Endpoints.docker.Host}}' >"$C/docker-host" 2>/dev/null || die "docker context"
  local labels n
  {
    echo "# the e2e controller's hosts (bead f42): docker exec bridges, home-1 over ssh"
    for n in hub devbox-7 devbox-8 beads-hub; do
      case "$n" in devbox-*) labels='["devbox", "worker"]' ;; beads-hub) labels='["beads-hub"]' ;; *) labels='[]' ;; esac
      printf '[hosts.%s]\nconnect = "dx-%s"\nlabels = %s\n' "$n" "$n" "$labels"
      printf '[connectors.dx-%s]\nkind = "command"\n' "$n"
      printf 'stream = "docker exec -i -u dev -e HOME=/home/dev %s /home/dev/.local/bin/mmuxd bridge"\n' "$(c_of "$n")"
      printf 'exec = "docker exec -i -u dev -e HOME=/home/dev %s sh -c {cmd}"\n\n' "$(c_of "$n")"
    done
    printf '[hosts.home-1]\ntarget = "home-1"\nssh_args = ["-F", "%s"]\nlabels = ["worker"]\n' "$C/ssh_config"
  } >"$C/config.toml"
  {
    echo "Host home-1"
    echo "  HostName 127.0.0.1"
    echo "  Port $FLEET_E2E_HOME1_PORT"
    echo "  User dev"
    echo "  IdentityFile $STATE/ssh/id_ed25519"
    echo "  IdentitiesOnly yes"
    echo "  UserKnownHostsFile $STATE/ssh/known_hosts"
    echo "  GlobalKnownHostsFile /dev/null"
    echo "  StrictHostKeyChecking accept-new"
    echo "  BatchMode yes"
    echo "  ControlMaster no"
    echo "  ControlPath none"
  } >"$C/ssh_config"
}

# ------------------------------------------------------------------ in-container helpers

in_node() { docker exec -u dev -e HOME=/home/dev "$(c_of "$1")" sh -c "$2"; }

SDK_GLOB='/home/dev/.local/share/mmux/apps/beads-fleet/bundles/*/vendor/mmux-app-sdk.mjs'
WSOCK=/home/dev/.local/state/mmux/apps/beads-fleet.worker.sock
# ask <node> <topic> [json] [timeout]: a request to role:beads-fleet/server as <node>'s worker instance
ask() {
  local n=$1 topic=$2 data=${3:-'{}'} t=${4:-15s}
  docker exec -u dev -e HOME=/home/dev -e MMUX_APP=$APP -e MMUX_ROLE=worker -e MMUX_NODE="$n" -e MMUX_APP_SOCKET="$WSOCK" "$(c_of "$n")" \
    sh -c 'sdk=$(ls -d '"$SDK_GLOB"' 2>/dev/null | head -1); [ -n "$sdk" ] || { echo "no beads-fleet bundle" >&2; exit 1; }; exec node /opt/mmux-e2e/ask.mjs "$sdk" "$@"' ask "$topic" "$data" "$t"
}

# board [via]: beads.list → {beads: [{id, state, prompt, node, attempt}], stats}
board() { ask "${1:-devbox-7}" beads.list '{}' 10s 2>/dev/null; }

# seen_lines <kind>: "<node> <bead>" per run (kind = seen | start), from the shared volume
runs() {
  docker exec "$(c_of hub)" sh -c "cd /shared && for f in $1-*.jsonl; do [ -f \"\$f\" ] || continue; n=\${f#$1-}; n=\${n%.jsonl}; sed \"s/^{\\\"bead\\\":\\\"\\(.*\\)\\\"}\$/\$n \\1/\" \"\$f\"; done" 2>/dev/null
}

# wait_board <prefix> <n> <timeout-s>: until n beads whose prompt starts with prefix are done
wait_board() {
  local pre=$1 want=$2 end=$(( $(now) + $3 )) got=0
  while :; do
    got=$(board | jq --arg p "$pre" '[.beads[] | select((.prompt | startswith($p)) and .state == "done")] | length' 2>/dev/null || echo 0)
    [ "${got:-0}" -ge "$want" ] && return 0
    [ "$(now)" -ge "$end" ] && { say "wait_board $pre: $got/$want done after $3 s"; return 1; }
    sleep 0.5
  done
}

# netstatus <node…>: `mmux net status --json --on …` from the controller
netjson() { local IFS=,; ctl net status --json --on "$*" 2>/dev/null; }

# links_up <timeout-s> <node…>: until every node's devboxes fabric is up
links_up() {
  local t=$1; shift
  local end=$(( $(now) + t )) want=$# got
  while :; do
    got=$(netjson "$@" | jq '[.[] | select(any(.fabrics[]; .fabric == "devboxes" and .state == "up"))] | length' 2>/dev/null || echo 0)
    [ "${got:-0}" -ge "$want" ] && return 0
    [ "$(now)" -ge "$end" ] && return 1
    sleep 0.5
  done
}

hub_feed() { docker logs "$(c_of hub)" 2>/dev/null | grep '^{' ; }

hub_pin() {
  local end=$(( $(now) + ${1:-60} )) fp
  while :; do
    fp=$(hub_feed | jq -r 'select(.fingerprint != null) | .fingerprint' 2>/dev/null | tail -1)
    [ -n "$fp" ] && { echo "$fp"; return 0; }
    [ "$(now)" -ge "$end" ] && return 1
    sleep 0.5
  done
}

# the hub's leaf cert as seen on the host's published port: sha256:<first 16 bytes hex>
host_pin() {
  local der
  der=$(openssl s_client -connect "127.0.0.1:$FLEET_E2E_HUB_PORT" </dev/null 2>/dev/null | openssl x509 -outform DER 2>/dev/null | shasum -a 256 | cut -c1-32)
  [ -n "$der" ] && echo "sha256:$der"
}

# ------------------------------------------------------------------ up

stage_app() {
  local dir="$STATE/app" toml
  rm -rf "$dir"; mkdir -p "$dir"
  (cd apps/beads-fleet && tar --exclude ./test -cf - .) | (cd "$dir" && tar -xf -)
  toml="$dir/app.toml"
  # the test agent + timers that fit the stories (production defaults asserted first):
  #   lease 30 s outlives the 10 s partition and a hub restart; renew 2 s; idle 1 s; retry backoff ≤ 1 s
  python3 - "$toml" <<'PY' || die "stage app.toml"
import re, sys
p = sys.argv[1]; t = open(p).read()
subs = [("agent_cmd", 'claude -p \\"$BEAD\\"', 'sh /opt/mmux-e2e/agent.sh \\"$BEAD\\"'),
        ("lease", "5m", "30s"), ("renew", "60s", "2s"), ("idle", "10s", "1s"), ("retry_max", "5s", "1s")]
for key, prod, test in subs:
    m = re.search(r'^%s\s*=\s*\{[^\n]*default = "%s"' % (re.escape(key), re.escape(prod)), t, re.M)
    if not m:
        sys.exit("app.toml: config %s: production default is not %s" % (key, prod))
    line = m.group(0)
    t = t.replace(line, line.replace('default = "%s"' % prod, 'default = "%s"' % test), 1)
open(p, "w").write(t)
PY
}

up() {
  local brk=0
  for a in "$@"; do case "$a" in --break-pin) brk=1 ;; *) die "up: unknown arg $a" ;; esac; done
  docker info >/dev/null 2>&1 || die "Docker is not running"
  docker image inspect mmux-e2e-machine:latest >/dev/null 2>&1 || die "image mmux-e2e-machine:latest missing (scripts/e2e-up.sh builds it)"
  command -v jq >/dev/null || die "jq is required"
  [ -n "$(docker ps -aq --filter "label=com.docker.compose.project=$PROJECT")" ] && die "project $PROJECT exists: scripts/fleet-e2e.sh down first"
  rm -rf "$STATE"; mkdir -p "$STATE/bin" "$STATE/seed" "$STATE/ssh" "$C"
  build
  ssh-keygen -q -t ed25519 -N '' -C mmux-fleet-e2e -f "$STATE/ssh/id_ed25519" || die "ssh-keygen"
  cp "$STATE/ssh/id_ed25519.pub" "$STATE/seed/authorized_keys"
  write_ctl_config

  say "compose up ($PROJECT)"
  "${COMPOSE[@]}" up -d --wait --wait-timeout 90 >&2 || { "${COMPOSE[@]}" ps >&2; die "compose up"; }
  local pin hp
  pin=$(hub_pin 60) || die "the hub printed no fingerprint: $(docker logs --tail 20 "$(c_of hub)" 2>&1)"
  hp=$(host_pin)
  say "hub cert pin $pin (host 127.0.0.1:$FLEET_E2E_HUB_PORT sees ${hp:-nothing})"
  echo "$pin" >"$STATE/hub-pin"
  echo "${hp:-}" >"$STATE/host-pin"
  if [ $brk = 1 ]; then
    local last=${pin: -1} flip=0; [ "$last" = 0 ] && flip=1
    pin="${pin%?}$flip"
    say "BREAK: the network doc pins $pin (not the hub's cert)"
    echo "$pin" >"$STATE/broken-pin"
  fi
  sed "s/@HUB_PIN@/$pin/" "$E2E/network.toml.in" >"$STATE/network.toml"
  f58_network "$STATE/network.toml"  # f58: mac = gateway, its link to the hub on 127.0.0.1
  f58_config; f58_daemon_up  # f58: the host's daemon is node mac (the control node)

  say "enroll ${NODES[*]}"
  ctl fleet enroll "${NODES[@]}" >&2 || die "fleet enroll"
  ctl fleet enroll mac >&2 || die "fleet enroll mac"  # f58
  ctl fleet network "$STATE/network.toml" >&2 || die "fleet network"
  if [ $brk = 0 ]; then
    links_up 60 hub devbox-7 devbox-8 beads-hub home-1 >/dev/null 2>&1 || true
    links_up 30 devbox-7 devbox-8 beads-hub home-1 || { netjson devbox-7 devbox-8 beads-hub home-1 | jq -c '.[] | {node, fabrics: [.fabrics[] | {fabric, state, last_error}]}' >&2; die "links not up"; }
    say "links up: devbox-7 devbox-8 beads-hub home-1 -> hub"
  fi
  stage_app
  say "install $APP"
  ctl apps install "$STATE/app" --yes >&2 || die "apps install"
  ctl apps status "$APP" >&2 || true
  [ $brk = 1 ] || f58_up  # f58: mac's devboxes link + the headless Mac relay
  say "up: ok (state $STATE)"
}

# ------------------------------------------------------------------ test

PASS=0 FAIL=0 SUMMARY=()
ok()  { PASS=$((PASS + 1)); SUMMARY+=("PASS  $1"); printf 'PASS  %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); SUMMARY+=("FAIL  $1"); printf 'FAIL  %s\n' "$1"; }

# dup_runs <prefix>: beads with that prefix that ran (finished) more than once anywhere
dup_runs() { runs seen | awk -v p="$1" 'index($2, p) == 1 { c[$2]++ } END { for (b in c) if (c[b] > 1) printf "%s×%d ", b, c[b] }'; }
per_node() { runs seen | awk -v p="$1" 'index($2, p) == 1 { c[$1]++ } END { for (n in c) printf "%s=%d ", n, c[n] }'; }

t_twenty() {
  local i t0 per d n
  t0=$(now)
  for i in $(seq -w 1 20); do ask devbox-7 beads.add "{\"prompt\": \"b-$RUN-$i\"}" >/dev/null || { bad "20 beads: beads.add b-$RUN-$i via devbox-7 failed"; return; }; done  # f58: per-run names
  if ! wait_board "b-$RUN-" 20 90; then bad "20 beads: not all done within 90 s (per node: $(per_node "b-$RUN-"))"; return; fi  # f58
  per=$(per_node "b-$RUN-"); d=$(dup_runs "b-$RUN-")  # f58
  n=$(runs seen | awk -v p="b-$RUN-" 'index($2, p) == 1' | wc -l | tr -d ' ')  # f58
  local missing=""
  for w in "${WORKERS[@]}"; do grep -q "$w=" <<<"$per" || missing+="$w "; done
  if [ -n "$d" ] || [ "$n" != 20 ]; then bad "20 beads: $n runs, duplicates: ${d:-none} ($per)"
  elif [ -n "$missing" ]; then bad "20 beads: done once each but no bead ran on: $missing($per)"
  else ok "20 beads done exactly once in $(( $(now) - t0 )) s across ${WORKERS[*]} ($per)"; fi
}

t_proxy() {
  local st ip8 ip7 c8 c7 d8
  st=$(docker exec "$(c_of proxy)" wget -qO- http://127.0.0.1:3128/stats 2>/dev/null)
  ip8=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "$(c_of devbox-8)" 2>/dev/null)
  ip7=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "$(c_of devbox-7)" 2>/dev/null)
  c8=$(jq -r --arg ip "$ip8" '.clients[$ip] // 0' <<<"$st" 2>/dev/null || echo 0)
  c7=$(jq -r --arg ip "$ip7" '.clients[$ip] // 0' <<<"$st" 2>/dev/null || echo 0)
  d8=$(runs seen | awk '$1 == "devbox-8"' | wc -l | tr -d ' ')
  if [ "${c8:-0}" -gt 0 ] && [ "${d8:-0}" -gt 0 ] && [ "${c7:-0}" = 0 ]; then
    ok "proxy: devbox-8 ($ip8) tunneled ${c8} CONNECT(s), $(jq -r .bytes <<<"$st") bytes; devbox-8 did $d8 bead(s); devbox-7 not proxied"
  else bad "proxy: counter for devbox-8 ($ip8) = ${c8:-?}, beads done by devbox-8 = ${d8:-0}, devbox-7 CONNECTs = ${c7:-?} (stats ${st:-none})"; fi
}

# inflight <node> <prefix>: beads that node started but has not finished
inflight() { comm -23 <(runs start | awk -v n="$1" -v p="$2" '$1 == n && index($2, p) == 1 { print $2 }' | sort) <(runs seen | awk -v n="$1" -v p="$2" '$1 == n && index($2, p) == 1 { print $2 }' | sort); }

t_partition() {
  local i end b t0 d per back
  for i in $(seq 1 9); do ask devbox-8 beads.add "{\"prompt\": \"slow-cut-$RUN-$i\"}" >/dev/null || { bad "partition: beads.add failed"; return; }; done  # f58: per-run names
  end=$(( $(now) + 60 )); b=""
  while [ -z "$b" ]; do b=$(inflight devbox-7 "slow-cut-$RUN-" | head -1); [ -n "$b" ] && break; [ "$(now)" -ge "$end" ] && { bad "partition: devbox-7 never started a slow bead"; return; }; sleep 0.2; done  # f58
  docker network disconnect "$NET" "$(c_of devbox-7)" || { bad "partition: docker network disconnect failed"; return; }
  say "partition: devbox-7 off the network for 10 s while it runs $b"
  sleep 10   # the outage itself (the story's duration), not a wait for a condition
  docker network connect --alias devbox-7 "$NET" "$(c_of devbox-7)" || { bad "partition: docker network connect failed"; return; }
  t0=$(now)
  links_up 60 devbox-7 && back=$(( $(now) - t0 )) || back=never
  if ! wait_board "slow-cut-$RUN-" 9 120; then bad "partition: slow-cut beads not all done (per node: $(per_node "slow-cut-$RUN-"), link back: $back s)"; return; fi  # f58
  d=$(dup_runs "slow-cut-$RUN-"); per=$(per_node "slow-cut-$RUN-")  # f58
  local by7; by7=$(runs seen | awk -v b="$b" '$2 == b { print $1 }' | tr '\n' ' ')
  if [ -n "$d" ]; then bad "partition: duplicates ${d} ($per)"
  elif [ "$by7" != "devbox-7 " ]; then bad "partition: $b finished by '${by7}' (want devbox-7 once: it resumes)"
  else ok "partition: devbox-7 cut 10 s mid-bead ($b); link up again ${back} s after reconnect; $b finished once by devbox-7; 9 slow-cut beads each once ($per)"; fi
}

t_hub_restart() {
  local i end fl t0 back d per since feeds
  for i in $(seq 1 9); do ask devbox-7 beads.add "{\"prompt\": \"slow-hub-$RUN-$i\"}" >/dev/null || { bad "hub restart: beads.add failed"; return; }; done  # f58: per-run names
  end=$(( $(now) + 60 ))
  while :; do
    fl=$(for w in "${WORKERS[@]}"; do inflight "$w" "slow-hub-$RUN-" | sed "s/^/$w:/"; done | tr '\n' ' ')  # f58
    [ "$(wc -w <<<"$fl")" -ge 2 ] && break
    [ "$(now)" -ge "$end" ] && { bad "hub restart: fewer than 2 beads in flight"; return; }
    sleep 0.2
  done
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  say "hub restart: docker restart hub while running: $fl"
  docker restart -t 2 "$(c_of hub)" >/dev/null || { bad "hub restart: docker restart failed"; return; }
  t0=$(now)
  links_up 90 devbox-7 devbox-8 beads-hub home-1 && back=$(( $(now) - t0 )) || back=never
  if ! wait_board "slow-hub-$RUN-" 9 150; then bad "hub restart: slow-hub beads not all done (per node: $(per_node "slow-hub-$RUN-"), links back: $back s)"; return; fi  # f58
  d=$(dup_runs "slow-hub-$RUN-"); per=$(per_node "slow-hub-$RUN-")  # f58
  local notonce=""
  for x in $fl; do local w=${x%%:*} b=${x#*:} by; by=$(runs seen | awk -v b="$b" '$2 == b { print $1 }' | tr '\n' ' ')
    [ "$by" = "$w " ] || notonce+="$b(started on $w, finished by '${by}') "; done
  feeds=$(docker logs --since "$since" "$(c_of hub)" 2>/dev/null | grep -c '"node_attached"' || true)
  if [ -n "$d" ]; then bad "hub restart: duplicates ${d} ($per)"
  elif [ -n "$notonce" ]; then bad "hub restart: in-flight beads not finished once by their worker: $notonce"
  elif [ "$back" = never ]; then bad "hub restart: links did not come back"
  else ok "hub restart: links re-established ${back} s after docker restart (hub feed: $feeds node attach line(s)); in flight ${fl}each done once by its worker, durable beads.done landed once; 9 slow-hub beads each once ($per)"; fi
}

t_forged() {
  local since out rc denied pid
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  # devbox-8's own daemon steps aside (the hub keeps one session per node); the forger takes its identity
  pid=$(docker exec "$(c_of devbox-8)" pgrep -f 'mmuxd serve' | head -1)
  [ -n "$pid" ] || { bad "forged from: devbox-8's mmuxd not found"; return; }
  docker exec "$(c_of devbox-8)" kill -STOP "$pid"
  out=$(docker exec -u dev -e HOME=/tmp/forge-home -e HTTPS_PROXY=http://proxy:3128 "$(c_of devbox-8)" \
    sh -c 'mkdir -p "$HOME" && exec /opt/mmux/fleet-forge --fleet-dir /home/dev/.local/state/mmux/fleet --as devbox-7 --timeout-s 30' 2>"$STATE/forge.err"); rc=$?
  docker exec "$(c_of devbox-8)" kill -CONT "$pid"
  docker exec "$(c_of devbox-8)" rm -rf /tmp/forge-home
  denied=$(docker logs --since "$since" "$(c_of hub)" 2>/dev/null | grep '^{' | jq -c 'select(.type == "denied" and .reason == "bad_signature" and .from == "devbox-8") | {from, to, what, reason, allow_hint}' 2>/dev/null | head -1)
  # devbox-8's own daemon takes its place back at the hub: its worker's requests are answered again
  local t0 back=never end
  t0=$(now); end=$(( t0 + 45 ))
  while [ "$(now)" -lt "$end" ]; do ask devbox-8 beads.list '{}' 5s >/dev/null 2>&1 && { back=$(( $(now) - t0 )); break; }; sleep 0.5; done
  if [ $rc = 0 ] && [ -n "$denied" ] && [ "$back" != never ]; then ok "forged from: claim signed by devbox-8 as devbox-7 refused ($(jq -c .forged <<<"$out")); hub feed: $denied; the same program signing honestly was answered; devbox-8's own daemon served again ${back} s later"
  else bad "forged from: forge rc=$rc out=${out:-none} err=$(tail -2 "$STATE/forge.err" | tr '\n' ' ') hub Denied line: ${denied:-none}; devbox-8 answered again after: $back"; fi
}

t_netstatus() {
  local text
  text=$(ctl net status --on devbox-7 2>&1)
  printf '%s\n' "$text" | sed 's/^/      /'
  if grep -q '^devbox-7 · network v' <<<"$text" && grep -Eq 'devboxes: hub hub up' <<<"$text"; then ok "net status from devbox-7: $(grep -m1 'devboxes:' <<<"$text" | sed 's/^ *//')"
  else bad "net status from devbox-7: $(tr '\n' ' ' <<<"$text")"; fi
}

t_budget() {
  local sz; sz=$(cat "$STATE/musl-size" 2>/dev/null || echo 0)
  if [ "$sz" -gt 0 ] && [ "$sz" -le "$BUDGET" ]; then ok "musl mmuxd (mmux) $sz bytes ≤ $BUDGET_MB MB"  # f56
  else bad "musl mmuxd (mmux) $sz bytes: over the $BUDGET_MB MB budget (CONTRACTS §11)"; fi  # f56
}

t_pin() {
  local hp pin
  pin=$(cat "$STATE/hub-pin" 2>/dev/null); hp=$(host_pin)
  if [ -f "$STATE/broken-pin" ]; then bad "hub pin: the network doc pins $(cat "$STATE/broken-pin") but the hub serves $pin (--break-pin)"
  elif [ -n "$pin" ] && [ "$pin" = "$hp" ]; then ok "hub TLS: the pin the hub printed ($pin) is the leaf cert served on 127.0.0.1:$FLEET_E2E_HUB_PORT"
  else bad "hub TLS: hub printed ${pin:-nothing}, host sees ${hp:-nothing}"; fi
}

t_links() {
  local j
  j=$(netjson devbox-7 devbox-8 beads-hub home-1)
  local lines; lines=$(jq -r '.[] | .node as $n | .fabrics[] | select(.fabric == "devboxes") | "\($n):\(.state):\(.describe)"' <<<"$j" 2>/dev/null | tr '\n' ' ')
  local down; down=$(jq -r '.[] | select(all(.fabrics[]; .fabric != "devboxes" or .state != "up")) | .node' <<<"$j" 2>/dev/null | tr '\n' ' ')
  if [ -n "$j" ] && [ -z "$down" ]; then ok "links: every machine's devboxes link is up ($lines)"
  else bad "links: down on ${down:-?} ($lines)"; fi
}

test_() {
  for a in "$@"; do
    case "$a" in
      --mac-vm) say "--mac-vm: not run. The Mac side runs on this host headless (mmux relay run, f58 checks in 'test'); the app runs only in the VM, and the hub is published on 127.0.0.1 only, which the VM cannot reach. Run: scripts/fleet-e2e.sh test"; exit 2 ;;  # f58
      *) die "test: unknown arg $a" ;;
    esac
  done
  [ -f "$C/config.toml" ] || die "not up: scripts/fleet-e2e.sh up first"
  local t0; t0=$(now)
  RUN=$(date +%H%M%S)  # f58: bead names are per run (b-$RUN-01, slow-cut-$RUN-1 …), so `test` re-runs on one `up`
  echo "== fleet-e2e test ($(date '+%H:%M:%S %Z'), run $RUN)"  # f58
  t_budget
  t_pin
  t_links
  t_twenty
  t_proxy
  t_partition
  t_hub_restart
  t_forged
  t_netstatus
  t_mac_relay; t_bus_install; t_gateway  # f58
  echo
  echo "== summary ($(( $(now) - t0 )) s)"
  printf '%s\n' "${SUMMARY[@]}"
  echo "fleet-e2e: $PASS passed, $FAIL failed"
  [ "$FAIL" = 0 ]
}

# ------------------------------------------------------------------ down

down() {
  local f58_left=""; f58_down || f58_left=1  # f58: the host's mac daemon + relay first
  "${COMPOSE[@]}" down -v --remove-orphans -t 2 >&2 2>/dev/null || true
  # anything of ours compose did not know about (a half-made project)
  local left
  left=$(docker ps -aq --filter name=mmux-f42-); [ -n "$left" ] && docker rm -f $left >/dev/null
  docker network rm "$NET" >/dev/null 2>&1 || true
  docker volume rm mmux-f42-shared >/dev/null 2>&1 || true
  rm -rf "$STATE"
  rm -f "$E2E/tools/Cargo.lock"
  local c n v
  c=$(docker ps -aq --filter "label=com.docker.compose.project=$PROJECT" --filter name=mmux-f42-)
  n=$(docker network ls -q --filter name=mmux-f42-)
  v=$(docker volume ls -q --filter name=mmux-f42- ; docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT")
  if [ -n "$c$n$v" ]; then die "down: left: containers=[$c] networks=[$n] volumes=[$v]"; fi
  [ -z "$f58_left" ] || die "down: host processes of the Mac side were left (see above)"  # f58
  say "down: no mmux-f42-* / $PROJECT containers, networks or volumes left; no host mac daemon / relay"  # f58
}

case "${1:-}" in
  up) shift; up "$@" ;;
  test) shift; test_ "$@" ;;
  down) down ;;
  *) sed -n '2,16p' "$0"; exit 2 ;;
esac
