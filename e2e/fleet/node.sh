#!/bin/sh
# Entrypoint of every mmux machine in e2e/fleet/compose.yaml (bead f42). Runs as root (tini is
# PID 1), then drops to user `dev` for mmuxd and the hub.
#   /opt/mmux/mmux          the static musl `mmux` (CLI + daemon), mounted read-only
#   ~dev/.local/bin/mmuxd   symlink to it (argv0 mmuxd = the daemon; the ssh connector's default path)
#   SSHD=1                  also run sshd (home-1: the host's controller reaches it over ssh)
#   ROLE=hub                also run `mmux hub run` for fabric devboxes (restarted if it exits)
#   HTTPS_PROXY             passed to mmuxd (devbox-8 dials the hub through the CONNECT proxy)
# The daemon logs to the container log (docker logs); the hub's event feed too: one JSON line
# per relay event (banner {hub, fingerprint}, Routed / Denied with reason; never message data).
set -eu
B=/opt/mmux/mmux
ln -sf "$B" /usr/local/bin/mmux
install -d -o dev -g dev -m 755 /home/dev/.local /home/dev/.local/bin
ln -sf "$B" /home/dev/.local/bin/mmuxd
chown -h dev:dev /home/dev/.local/bin/mmuxd
[ -d /shared ] && chmod 1777 /shared

if [ "${SSHD:-0}" = 1 ]; then
  [ -f /etc/ssh/ssh_host_ed25519_key ] || ssh-keygen -q -t ed25519 -N '' -f /etc/ssh/ssh_host_ed25519_key
  install -o dev -g dev -m 600 /run/mmux-seed/authorized_keys /home/dev/.ssh/authorized_keys
  /usr/sbin/sshd -e -f /etc/ssh/sshd_config
fi

# as dev, with a clean env: HOME, PATH and (devbox-8) the proxy; nothing else from root's env
as_dev() {
  su dev -s /bin/sh -c "export HOME=/home/dev PATH=/home/dev/.local/bin:/usr/local/bin:/usr/bin:/bin HTTPS_PROXY='${HTTPS_PROXY:-}' MMUX_AGENTS_TTY=0; [ -n \"\$HTTPS_PROXY\" ] || unset HTTPS_PROXY; $1"
}

if [ "${ROLE:-}" = hub ]; then
  install -d -o dev -g dev -m 700 /state /state/tls
  as_dev 'exec mmuxd serve' &
  while :; do
    as_dev 'exec mmux hub run --fabric devboxes --listen wss://0.0.0.0:8443/bus --self-signed /state/tls --node hub --json' || true
    echo "fleet-e2e: hub exited; restarting in 1 s" >&2
    sleep 1
  done
fi
exec su dev -s /bin/sh -c "export HOME=/home/dev PATH=/home/dev/.local/bin:/usr/local/bin:/usr/bin:/bin HTTPS_PROXY='${HTTPS_PROXY:-}' MMUX_AGENTS_TTY=0; [ -n \"\$HTTPS_PROXY\" ] || unset HTTPS_PROXY; exec mmuxd serve"
