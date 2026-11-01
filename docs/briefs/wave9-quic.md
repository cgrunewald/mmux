# Wave 9 — H2 QUIC transport (+ small plugin policy item)
Spec: docs/design.html task H2 ("quinn + mTLS over Tailscale; connection migration; same protocol") + §7 Transport, §16 Security.
Own: new crate crates/mmux-quic; in crates/mmuxd only a new `quic` listener module + its CLI flag/config; in crates/mmux-core
only a new connector module under src/connector/ (kind = "quic") + its registration line; crates/mmux-plugin-host/src/policy.rs.
Others are editing mmux-model/core/ffi (UX) and mmuxd upgrade/e2e (infra): keep edits minimal, additive.
1. mmux-quic: quinn (check license: MIT/Apache only — see THIRD_PARTY.md, deny.toml) + rustls. mTLS with per-host
   self-signed certs: `mmuxd quic-pair` prints a pairing blob (cert fingerprint); client pins it; client cert pinned on
   the daemon side. One bidirectional stream carries exactly the same framed protocol as the ssh bridge.
2. mmuxd: `serve --quic <addr>` (off by default; config [quic] listen=...). Same session/auth semantics as unix socket.
3. Core connector kind="quic" {addr, fingerprint}; reconnect/resume reuses the existing resume_seq logic.
4. Connection migration: test in docker — client in one container, daemon on atlas; change client IP / netcut
   (scripts/e2e-netcut.sh) and show the pane stream continues without resync (QUIC migration) or resumes via resume_seq.
5. Security tests: wrong fingerprint rejected, unpaired client cert rejected, plaintext rejected.
6. policy.rs: nvim.buffer/nvim.cursor/nvim.diagnostics events → require pane.read; git.discard method → git.write. Tests.
Proof docs/proof/H2.txt (+ append to REVIEW-2-fixes.txt for policy). Follow common.md HOST SAFETY.
