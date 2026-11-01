#!/bin/sh
# Copy the client pubkey + stable host key from the read-only seed mount.
SEED=/mnt/mmux-e2e
if [ -f "$SEED/ssh_host_ed25519_key" ]; then
  cp "$SEED/ssh_host_ed25519_key" "$SEED/ssh_host_ed25519_key.pub" /etc/ssh/
  chmod 600 /etc/ssh/ssh_host_ed25519_key
fi
[ -f "$SEED/authorized_keys" ] && install -o dev -g dev -m 600 "$SEED/authorized_keys" /home/dev/.ssh/authorized_keys
exit 0
