#!/bin/bash
# Host side of the real-agent runs: one `mmux daemon serve` per test machine on THIS Mac, with the real
# HOME (so `claude` / `codex` use your own login) and every mmux dir of its own (XDG_*, socket), for
# the VM app to reach over ssh as remote machines. The VM's key can only bridge to these sockets: its
# authorized_keys line has a forced command (bridge.sh) that accepts `bridge <node>` and nothing else.
#   real-fleet.sh up   <base> [nodes…]   start the daemons (default: atlas omarchy beads-hub devbox-7)
#   real-fleet.sh down <base>            stop them
#   real-fleet.sh reset <base>           down, wipe each machine's mmux state (a VM run enrolls a new fleet),
#                                        reseed the projects (live-assets/projects-seed-real.mjs), up
#   real-fleet.sh key  <base>            make the VM's key + print the authorized_keys line to add
#   real-fleet.sh unkey                  remove that line from ~/.ssh/authorized_keys
# The mmux binary is copied into <base>/bin from the app bundle (the same build the VM app runs).
set -euo pipefail
cmd=${1:?up|down|key|unkey}; B=${2:-}
ROOT=$(cd "$(dirname "$0")/../../../.." && pwd)
MARK="mmux-real-fleet"
case $cmd in
up)
  [[ -n $B ]] || { echo "base dir?" >&2; exit 2; }
  shift 2; NODES=("${@:-}"); [[ ${#NODES[@]} -gt 0 && -n ${NODES[0]} ]] || NODES=(atlas omarchy beads-hub devbox-7)
  # the repo each machine's shells start in (<base>/repos/<name>)
  repo_of() { case $1 in devbox-7) echo "$B/repos/checkout" ;; atlas) echo "$B/repos/search" ;; *) echo "$HOME" ;; esac; }
  mkdir -p "$B/bin"
  # the payload the app would install on a Mac (bootstrap picks universal first): the probe below reports
  # its hash, so the app finds it up to date and never installs anything
  # (as bootstrap picks: universal, else this Mac's arch)
  D="$ROOT/app/build/mmux.app/Contents/Resources/dist"; P="$D/universal-apple-darwin/mmux"; [[ -f $P ]] || P="$D/aarch64-apple-darwin/mmux"
  rm -f "$B/bin/mmux"; cp "$P" "$B/bin/mmux"   # a new inode: overwriting a signed binary in place gets it killed
  ln -sf mmux "$B/bin/mmuxd"
  for n in "${NODES[@]}"; do
    d="$B/$n"; mkdir -p "$d"/{state,data,config,run,tmp,zdot}
    # its shells: a neutral prompt naming the machine (not your own zsh config), starting in the repo
    printf 'PROMPT="%%F{244}%s%%f %%F{39}%%1~%%f %%# "\n[ -d "%s" ] && cd "%s"\n' "$n" "$(repo_of "$n")" "$(repo_of "$n")" > "$d/zdot/.zshrc"
    [[ -S $d/d.sock ]] && { echo "$n: already up"; continue; }
    env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" SHELL=/bin/zsh TERM=xterm-256color LANG=en_US.UTF-8 \
      PATH="$B/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
      XDG_STATE_HOME="$d/state" XDG_DATA_HOME="$d/data" XDG_CONFIG_HOME="$d/config" XDG_RUNTIME_DIR="$d/run" \
      MMUX_SOCKET="$d/d.sock" TMPDIR="$d/tmp/" ZDOTDIR="$d/zdot" \
      nohup "$B/bin/mmux" daemon serve --socket "$d/d.sock" >"$d/mmuxd.log" 2>&1 &
    echo $! > "$d/pid"
    for _ in $(seq 1 100); do [[ -S $d/d.sock ]] && break; sleep 0.1; done
    [[ -S $d/d.sock ]] && echo "$n: up (pid $(cat "$d/pid"))" || { echo "$n: did not start"; tail -5 "$d/mmuxd.log"; exit 1; }
  done
  cat > "$B/bridge.sh" <<EOF
#!/bin/sh
# forced command of the VM's key: \`bridge <node>\` → that node's daemon; anything else is refused
set -- \$SSH_ORIGINAL_COMMAND
# the app's bootstrap probe (any \`exec …\`): only facts about this fleet's own binary, nothing runs
if [ "\$1" = exec ]; then
  echo "uname=\$(uname -sm)"; echo "version=\$("$B/bin/mmux" --version)"
  echo "sha256=\$(shasum -a 256 "$B/bin/mmux" | cut -d' ' -f1)"; echo "launchd=1"; exit 0
fi
[ "\$1" = bridge ] && [ \$# -eq 2 ] || { echo "refused: \$SSH_ORIGINAL_COMMAND" >&2; exit 1; }
case \$2 in *[!a-z0-9-]*|'') echo "refused node" >&2; exit 1;; esac
[ -S "$B/\$2/d.sock" ] || { echo "no node \$2" >&2; exit 1; }
exec "$B/bin/mmux" daemon bridge --socket "$B/\$2/d.sock"
EOF
  chmod 755 "$B/bridge.sh"
  ;;
down)
  [[ -n $B ]] || { echo "base dir?" >&2; exit 2; }
  pids=(); for p in "$B"/*/pid; do [[ -f $p ]] && { pids+=("$(cat "$p")"); rm -f "$p"; }; done
  if [[ ${#pids[@]} -gt 0 ]]; then
    kill "${pids[@]}" 2>/dev/null || true
    # wait for them to exit: a daemon on its way out removes its socket path, by then maybe a new one's
    for _ in $(seq 1 100); do kill -0 "${pids[@]}" 2>/dev/null || break; sleep 0.1; done
  fi
  rm -f "$B"/*/d.sock; echo down
  ;;
reset)
  [[ -n $B ]] || { echo "base dir?" >&2; exit 2; }
  "$0" down "$B" >/dev/null
  for n in atlas omarchy beads-hub devbox-7; do rm -rf "${B:?}/$n"; done
  rm -rf "$B/projects-data"; git -C "$B/repos/checkout" reset -q --hard seed; git -C "$B/repos/checkout" clean -qfd
  git -C "$B/repos/search" reset -q --hard seed; git -C "$B/repos/search" clean -qfd
  node "$ROOT/docs/videos/release-clips/tools/live-assets/projects-seed-real.mjs" "$B"
  "$0" up "$B"
  ;;
key)
  [[ -n $B ]] || { echo "base dir?" >&2; exit 2; }
  [[ -f $B/vm_key ]] || ssh-keygen -q -t ed25519 -N '' -C "$MARK" -f "$B/vm_key"
  echo "restrict,from=\"192.168.64.0/24\",command=\"$B/bridge.sh\" $(cat "$B/vm_key.pub")"
  ;;
unkey)
  f=~/.ssh/authorized_keys; [[ -f $f ]] && { grep -v "$MARK" "$f" > "$f.tmp" || true; mv "$f.tmp" "$f"; chmod 600 "$f"; }; echo "removed $MARK lines"
  ;;
*) echo "up|down|key|unkey" >&2; exit 2 ;;
esac
