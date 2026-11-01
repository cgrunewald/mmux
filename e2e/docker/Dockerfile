# mmux e2e "machine" image: one image, every test host (atlas, forge, bastion, prod-box).
# Alpine (musl) so static aarch64/x86_64-unknown-linux-musl mmuxd binaries run natively.
# Packages here are runtime test deps installed from the distro; nothing is copied into the repo.
FROM alpine:3.20

RUN apk add --no-cache \
      openssh-server openssh-sftp-server openssh-client \
      bash zsh fish git neovim tmux zellij python3 procps nodejs \
      ncurses-terminfo-base ncurses less tzdata iptables

# herdr (R9 nested-mux e2e): its released static Linux binary, Apache-2.0
# (github.com/herdrdev/herdr releases). Only the binary; no source is used.
ARG TARGETARCH
ARG HERDR_VERSION=v0.9.5
RUN set -eux; case "${TARGETARCH:-$(uname -m)}" in arm64|aarch64) a=aarch64 ;; amd64|x86_64) a=x86_64 ;; *) exit 1 ;; esac; \
    wget -q -O /usr/local/bin/herdr "https://github.com/herdrdev/herdr/releases/download/${HERDR_VERSION}/herdr-linux-$a"; \
    chmod 755 /usr/local/bin/herdr; herdr --version || true

# User `dev`, key-auth only. Alpine's adduser leaves a locked ("!") password, which a
# PAM-less sshd treats as "account locked" even for pubkey auth, so set it to "*".
RUN adduser -D -s /bin/bash -u 1000 dev \
 && sed -i 's/^dev:!:/dev:*:/' /etc/shadow \
 && mkdir -p /home/dev/.ssh /home/dev/.local/bin /home/dev/src \
 && chown -R dev:dev /home/dev && chmod 700 /home/dev/.ssh

# Fixture repo: ~/src/mmux-fixture with a few commits, an untracked file, a dirty file
# and a linked worktree at ~/src/mmux-fixture-feature (branch `feature`).
USER dev
RUN set -eux; cd /home/dev/src; \
    git config --global user.name "mmux e2e"; git config --global user.email "e2e@mmux.invalid"; \
    git config --global init.defaultBranch main; \
    git init -q mmux-fixture; cd mmux-fixture; \
    printf '# mmux fixture\n' > README.md; git add README.md; git commit -qm "initial commit"; \
    printf 'fn main() {\n    println!("hello");\n}\n' > main.rs; git add main.rs; git commit -qm "add main.rs"; \
    printf 'line one\nline two\n' > notes.txt; git add notes.txt; git commit -qm "add notes"; \
    git worktree add -q -b feature ../mmux-fixture-feature; \
    cd ../mmux-fixture-feature; printf 'feature work\n' >> notes.txt; git commit -qam "feature: extend notes"; \
    cd ../mmux-fixture; printf 'line three (uncommitted)\n' >> notes.txt; printf 'scratch\n' > untracked.txt
USER root

COPY sshd_config /etc/ssh/sshd_config
COPY entrypoint.sh /usr/local/sbin/mmux-e2e-entrypoint
RUN chmod 755 /usr/local/sbin/mmux-e2e-entrypoint

EXPOSE 22
HEALTHCHECK --interval=2s --timeout=2s --start-period=1s --retries=30 \
  CMD sh -c 'printf "" | nc -w 2 127.0.0.1 22 | grep -q "^SSH-2.0"'
ENTRYPOINT ["/usr/local/sbin/mmux-e2e-entrypoint"]
