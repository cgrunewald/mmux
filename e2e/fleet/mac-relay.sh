# shellcheck shell=bash
# The Mac side of the real fleet e2e (bead f58), sourced by scripts/fleet-e2e.sh: this host is
# the fleet's control node WITHOUT the app — a host mmuxd (node `mac`, temp HOME) plus the
# headless `mmux relay run` loading the signed fleet docs the controller wrote.
#
#   host (temp HOME = $C/home):
#     mmux daemon serve (node mac, $C/run/mmux/mmuxd.sock) ─ws "mac-lan"→ wss://127.0.0.1:$FLEET_E2E_HUB_PORT/bus
#     mmux relay run --hosts home-1 --json   (fabric home's hub `mac`: local node mac + home-1 over ssh)
#     [[gateway]] on = "mac", fabrics = ["home", "devboxes"]
#
#   f58_bus_install   beads-fleet + a ≥ 3 MiB file, installed by a controller that can reach NO machine
#                     directly (every host's connector fails): every call is a bus request from the mac
#                     daemon, through the wss hub (devboxes) and the Mac relay (home-1)
#   f58_gateway       the network doc re-signed with home-1 on relay-mac only: home-1's worker asks the
#                     server on beads-hub ─relay-mac→ Mac relay ─gateway→ mac ─ws→ hub → beads-hub
#                     (the six traces' cross-fabric trace 3); then the original doc is signed back
#
# Every process here is a child of this script's host side, recorded in $STATE/*.pid and stopped
# by f58_down (scripts/fleet-e2e.sh down) before the state dir goes; nothing listens on a port.

F58_SOCK="$C/run/mmux/mmuxd.sock"
F58_FEED="$STATE/mac-relay.jsonl"
F58_ERR="$STATE/mac-relay.err"

# f58_env <cmd…>: the controller's env (as ctl() in fleet-e2e.sh) without the trailing --headless
# (F58_EXEC=exec: replace the calling subshell, so `$!` of `( F58_EXEC="exec" f58_env … ) &` is the program)
f58_env() {
  ${F58_EXEC:-} env -i PATH="$PATH" DOCKER_HOST="$(cat "$C/docker-host")" TERM=dumb MMUX_AGENTS_TTY=0 MMUX_SSH_ASKPASS=0 \
    HOME="$C/home" XDG_CONFIG_HOME="$C/home/.config" XDG_DATA_HOME="$C/home/.local/share" \
    XDG_CACHE_HOME="$C/home/.cache" XDG_STATE_HOME="$C/home/.local/state" XDG_RUNTIME_DIR="$C/run" \
    CLAUDE_CONFIG_DIR="$C/claude" CODEX_HOME="$C/codex" MMUX_CONFIG="${F58_CONFIG:-$C/config.toml}" \
    MMUX_SOCKET="$F58_SOCK" MMUX_CTL="$C/run/no-app.sock" MMUX_FLEET_CONTROL=mac \
    "$@"
}

f58_alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

# config.toml: the mac daemon is host `mac` (connect = local)
f58_config() { printf '\n# f58: this host'"'"'s daemon (the control node)\n[hosts.mac]\nconnect = "local"\n' >>"$C/config.toml"; }

# the network doc: mac joins devboxes through the published hub port and is the home<->devboxes gateway
f58_network() {
  cat >>"$1" <<EOF

# f58: the control node (this host) — fabric home's hub (the Mac relay) and a gateway onto devboxes
[[gateway]]
on      = "mac"
fabrics = ["home", "devboxes"]

[[link]]
name   = "mac-lan"
driver = "ws"
url    = "wss://127.0.0.1:$FLEET_E2E_HUB_PORT/bus"
fabric = "devboxes"

[machines.mac]
links = ["mac-lan"]
EOF
}

f58_daemon_up() {
  f58_alive "$STATE/mac-daemon.pid" && return 0
  mkdir -p "$C/run/mmux" && chmod 700 "$C/run" "$C/run/mmux"
  ( F58_EXEC="exec" f58_env "$CARGO_TARGET_DIR/debug/mmux" daemon serve >"$STATE/mac-daemon.log" 2>&1 ) &
  echo $! >"$STATE/mac-daemon.pid"
  local end=$(( $(now) + 30 ))
  until [ -S "$F58_SOCK" ]; do [ "$(now)" -ge "$end" ] && die "mac daemon did not start: $(tail -5 "$STATE/mac-daemon.log")"; sleep 0.2; done
  say "mac daemon up (pid $(cat "$STATE/mac-daemon.pid"), $F58_SOCK)"
}

# the headless relay: the docs line on stderr, home-1 and mac attached
f58_relay_up() {
  f58_alive "$STATE/mac-relay.pid" && return 0
  ( F58_EXEC="exec" f58_env "$CARGO_TARGET_DIR/debug/mmux" relay run --hosts home-1 --json >"$F58_FEED" 2>"$F58_ERR" ) &
  echo $! >"$STATE/mac-relay.pid"
  local end=$(( $(now) + 60 ))
  until jq -se '[.[] | select(.type == "node_attached") | .node] | (index("home-1") != null and index("mac") != null)' "$F58_FEED" >/dev/null 2>&1; do
    f58_alive "$STATE/mac-relay.pid" || die "mac relay exited: $(cat "$F58_ERR")"
    [ "$(now)" -ge "$end" ] && die "mac relay: home-1 / mac not attached in 60 s: $(cat "$F58_ERR") $(tail -5 "$F58_FEED")"
    sleep 0.3
  done
  grep -q '^mmux relay: fleet sha256:' "$F58_ERR" || die "mac relay loaded no fleet docs: $(cat "$F58_ERR")"
  say "mac relay up (pid $(cat "$STATE/mac-relay.pid")): $(grep -m1 '^mmux relay: fleet' "$F58_ERR" | sed 's/^mmux relay: //')"
}

f58_up() {
  f58_daemon_up
  links_up 60 mac || { netjson mac | jq -c '.[] | {node, fabrics}' >&2; die "mac: devboxes link (mac-lan) not up"; }
  say "mac: devboxes link up through 127.0.0.1:$FLEET_E2E_HUB_PORT"
  f58_relay_up
}

f58_down() {
  local f pid left=""
  for f in mac-relay mac-daemon; do
    [ -f "$STATE/$f.pid" ] || continue
    pid=$(cat "$STATE/$f.pid")
    kill -TERM "$pid" 2>/dev/null
    for _ in $(seq 1 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    kill -KILL "$pid" 2>/dev/null
    kill -0 "$pid" 2>/dev/null && left+="$f($pid) "
  done
  # the relay's ssh to home-1 and anything else started with the controller's files
  pgrep -f "$C/ssh_config" >/dev/null 2>&1 && { pkill -f "$C/ssh_config"; sleep 0.5; }
  pgrep -f "$C/ssh_config" >/dev/null 2>&1 && left+="ssh "
  [ -z "$left" ] || { say "down: host processes left: $left"; return 1; }
}

# ------------------------------------------------------------------ checks

t_mac_relay() {
  local line att
  line=$(grep -m1 '^mmux relay: fleet' "$F58_ERR" 2>/dev/null | sed 's/^mmux relay: //')
  att=$(jq -r 'select(.type == "node_attached") | .node' "$F58_FEED" 2>/dev/null | sort -u | tr '\n' ' ')
  if f58_alive "$STATE/mac-relay.pid" && [ -n "$line" ] && ! grep -q REFUSED "$F58_ERR" && grep -q 'mac ' <<<"$att" && grep -q 'home-1' <<<"$att"; then
    ok "mac relay (headless, no app): $line; attached: $att"
  else bad "mac relay: alive=$(f58_alive "$STATE/mac-relay.pid" && echo yes || echo no) docs='${line:-none}' attached='${att}' err: $(tail -3 "$F58_ERR" | tr '\n' ' ')"; fi
}

# devbox-7's active beads-fleet bundle tree dir
f58_tree() { in_node "$1" 'readlink /home/dev/.local/share/mmux/apps/beads-fleet/active 2>/dev/null || ls -td /home/dev/.local/share/mmux/apps/beads-fleet/bundles/*/ | head -1'; }

t_bus_install() {
  local dir="$STATE/app-big" sha cfg="$STATE/bus-config.toml" t0 out rc n got puts direct
  rm -rf "$dir"; cp -R "$STATE/app" "$dir"
  head -c 3300000 /dev/urandom >"$dir/big.bin"
  sha=$(shasum -a 256 "$dir/big.bin" | cut -d' ' -f1)
  sed -i.bak 's/^version = "\(.*\)"/version = "\1-f58r'"${RUN:-0}"'"/' "$dir/app.toml" && rm -f "$dir/app.toml.bak"
  # a controller that reaches no machine directly: every host's connector fails at once
  {
    echo '# f58: no direct path to any machine (bus only, through the mac daemon)'
    printf '[hosts.mac]\nconnect = "local"\n'
    for n in hub devbox-7 devbox-8 beads-hub home-1; do printf '[hosts.%s]\nconnect = "nope"\n' "$n"; done
    printf '[connectors.nope]\nkind = "command"\nstream = "false"\nexec = "false {cmd}"\n'
  } >"$cfg"
  local since; since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  t0=$(now)
  out=$(F58_CONFIG="$cfg" f58_env "$CARGO_TARGET_DIR/debug/mmux" apps install "$dir" --yes --headless 2>&1); rc=$?
  n=$(( $(now) - t0 ))
  got=$(in_node devbox-7 "sha256sum /home/dev/.local/share/mmux/apps/beads-fleet/bundles/*/big.bin 2>/dev/null" | awk '{print $1}' | sort -u | tr '\n' ' ')
  puts=$(docker logs --since "$since" "$(c_of hub)" 2>/dev/null | grep '^{' | jq -c 'select(.type == "routed" and .topic == "mmux.bundle.put" and .from == "mac" and .to == "devbox-7" and .ok == true)' 2>/dev/null | wc -l | tr -d ' ')
  direct=$(grep -c 'docker exec' "$cfg")
  if [ $rc = 0 ] && grep -q "$sha" <<<"$got" && [ "${puts:-0}" -ge 16 ] && [ "$direct" = 0 ]; then
    ok "bus install: beads-fleet + 3.3 MB big.bin onto devbox-7 through the wss hub in ${n} s with no direct connection (hub feed: $puts mmux.bundle.put mac -> devbox-7; sha256 ${sha:0:12} on devbox-7)"
  else bad "bus install: rc=$rc in ${n} s; devbox-7 big.bin sha [${got}] want ${sha:0:12}; hub bundle.put mac->devbox-7: ${puts:-0}; out: $(tail -5 <<<"$out" | tr '\n' ' ')"; fi
}

# f58_deadline <s> <cmd…>: run cmd (a shell function is fine) for at most s seconds, then kill it and
# its children; 124 on timeout (a controller blocked on a dead bridge must not stall `test` for hours)
f58_deadline() {
  local s=$1 p i=0; shift
  "$@" & p=$!
  while kill -0 "$p" 2>/dev/null; do
    if [ "$i" -ge $(( s * 2 )) ]; then pkill -P "$p" 2>/dev/null; kill "$p" 2>/dev/null; wait "$p" 2>/dev/null; return 124; fi
    sleep 0.5; i=$(( i + 1 ))
  done
  wait "$p"
}

t_gateway() {
  local net2="$STATE/network-gw.toml" since end r line hubl back=never from
  from=$(( $(wc -l <"$F58_FEED" 2>/dev/null || echo 0) + 1 ))  # only this run's relay lines (test re-runs on one up)
  # home-1 on relay-mac only: its requests to devboxes must go through the Mac gateway
  sed 's/^links = \["lan", "relay-mac"\]/links = ["relay-mac"]/' "$STATE/network.toml" >"$net2"
  grep -q '^links = \["relay-mac"\]' "$net2" || { bad "gateway: could not rewrite home-1's links"; return; }
  f58_deadline 60 ctl fleet network "$net2" >/dev/null 2>&1 || { bad "gateway: signing the network doc failed (or took > 60 s)"; return; }
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  end=$(( $(now) + 60 ))
  while [ "$(now)" -lt "$end" ]; do
    r=$(ask home-1 beads.list '{}' 5s 2>/dev/null) && line=$(jq -c 'select(.type == "routed" and .topic == "beads.list" and .from == "home-1" and .via == "mac" and .ok == true)' < <(tail -n +"$from" "$F58_FEED") 2>/dev/null | tail -1) && [ -n "$line" ] && { back=ok; break; }
    sleep 0.5
  done
  hubl=$(docker logs --since "$since" "$(c_of hub)" 2>/dev/null | grep '^{' | jq -c 'select(.type == "routed" and .topic == "beads.list" and .from == "home-1" and .to == "beads-hub" and .ok == true) | {from, to, resolved}' 2>/dev/null | tail -1)
  local path; path=$(f58_deadline 30 ctl net path home-1 beads-hub 2>/dev/null | head -1)
  # the original doc back (home-1 prefers its lan link again)
  f58_deadline 60 ctl fleet network "$STATE/network.toml" >/dev/null 2>&1 || say "gateway: could not sign the original network doc back (or took > 60 s)"
  # …and home-1's devboxes link up again before the next check (or the next `test` run) starts
  local relinked=ok; links_up 90 home-1 || relinked=never
  if [ "$back" = ok ] && [ -n "$hubl" ] && [ "$relinked" = ok ]; then
    ok "gateway: home-1 worker -> role:beads-fleet/server answered ($(jq -c '.stats // {} | keys' <<<"$r" 2>/dev/null)) via the Mac relay (feed: $(jq -c '{from, to, resolved, via}' <<<"$line")) and the hub ($hubl); net path: ${path:-?}"
  else bad "gateway: home-1 relinked after restore: $relinked; reply=${r:-none} mac relay line=${line:-none} hub line=${hubl:-none} net path: ${path:-?}; relay err: $(tail -2 "$F58_ERR" | tr '\n' ' ')"; fi
}
