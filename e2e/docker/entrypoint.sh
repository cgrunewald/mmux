#!/bin/sh
# Seed keys from the read-only mount, set dev's login shell, run sshd in the foreground.
#   /run/mmux-e2e/authorized_keys          client pubkey (from e2e/.state)
#   /run/mmux-e2e/ssh_host_ed25519_key     stable host key, so known_hosts survives rebuilds
#   DEV_SHELL=bash|zsh|fish|sh             login shell for dev
#   DEV_PASSWORD=…                         R-SSHPASS: password auth only (no keys), like omarchy
set -eu
SEED=/run/mmux-e2e

if [ -f "$SEED/ssh_host_ed25519_key" ]; then
  cp "$SEED/ssh_host_ed25519_key" /etc/ssh/ssh_host_ed25519_key
  cp "$SEED/ssh_host_ed25519_key.pub" /etc/ssh/ssh_host_ed25519_key.pub
  chmod 600 /etc/ssh/ssh_host_ed25519_key; chmod 644 /etc/ssh/ssh_host_ed25519_key.pub
elif [ ! -f /etc/ssh/ssh_host_ed25519_key ]; then
  ssh-keygen -q -t ed25519 -N '' -f /etc/ssh/ssh_host_ed25519_key
fi

if [ -n "${DEV_PASSWORD:-}" ]; then
  echo "dev:$DEV_PASSWORD" | chpasswd >/dev/null
  rm -f /home/dev/.ssh/authorized_keys
  sed -i -e 's/^PasswordAuthentication no/PasswordAuthentication yes/' -e 's/^PubkeyAuthentication yes/PubkeyAuthentication no/' /etc/ssh/sshd_config
elif [ -f "$SEED/authorized_keys" ]; then
  cp "$SEED/authorized_keys" /home/dev/.ssh/authorized_keys
  chown dev:dev /home/dev/.ssh/authorized_keys; chmod 600 /home/dev/.ssh/authorized_keys
else
  echo "mmux-e2e: WARNING no $SEED/authorized_keys; nobody can log in" >&2
fi

shell_path=$(command -v "${DEV_SHELL:-bash}" || echo /bin/bash)
sed -i "s#^\(dev:[^:]*:[^:]*:[^:]*:[^:]*:[^:]*:\).*#\1${shell_path}#" /etc/passwd
grep -qx "$shell_path" /etc/shells || echo "$shell_path" >> /etc/shells

echo "mmux-e2e: $(hostname) up, dev shell=$shell_path" >&2
exec /usr/sbin/sshd -D -e -f /etc/ssh/sshd_config
