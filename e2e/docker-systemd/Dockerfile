# mmux e2e "sysd" machine: Debian with systemd as PID 1, so `systemctl --user`
# registration (R3) and `mmuxd upgrade` under a service manager (H1) run for real.
# Started by scripts/e2e-systemd.sh (privileged, own cgroup namespace); not part of compose.
FROM debian:bookworm-slim
ENV container=docker
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv dbus dbus-user-session libpam-systemd openssh-server procps bash ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && rm -f /lib/systemd/system/multi-user.target.wants/getty* /etc/systemd/system/getty.target.wants/*
RUN useradd -m -s /bin/bash -u 1000 dev && passwd -d dev >/dev/null && usermod -p '*' dev \
 && mkdir -p /home/dev/.ssh /home/dev/.local/bin && chown -R dev:dev /home/dev && chmod 700 /home/dev/.ssh \
 && mkdir -p /var/lib/systemd/linger && touch /var/lib/systemd/linger/dev
COPY sshd_config /etc/ssh/sshd_config.d/mmux.conf
COPY mmux-seed.service /etc/systemd/system/mmux-seed.service
COPY seed.sh /usr/local/sbin/mmux-seed
RUN chmod 755 /usr/local/sbin/mmux-seed && systemctl enable mmux-seed.service ssh.service
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
