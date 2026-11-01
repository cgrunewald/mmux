# Wave 10 — ssh throughput + matrix case b flake
1. Throughput over the ssh bridge in the docker matrix (m_g_perf) is ~3 MiB/s vs 78 MB/s local. Find the bottleneck
   with measurements (not guesses): bridge splice buffer sizes / flushes in `mmuxd bridge`, credit window (512 KiB
   initial CREDIT, refill cadence/RTT), per-frame syscalls, client read loop, ssh itself (compare raw `ssh atlas cat
   /dev/zero | pv`-style baseline inside docker). Fix it; target ≥ 50% of the raw ssh baseline. Record before/after +
   the baseline in docs/proof/H3.txt.
2. Matrix case b reauth flake: the 4 s session refresh can delete the expired-token marker before reconnect → no reauth.
   Root-cause it (rca: mechanism before patch) and make the test deterministic without weakening what it proves.
   Run case b 10× in a row green.
Own: mmuxd bridge + pane flow-control code, mmux-core src/conn/**, e2e/matrix. A QUIC agent is adding crates/mmux-quic,
an mmuxd quic module and a core quic connector — stay out of those. Follow common.md HOST SAFETY. Proof docs/proof/W10.txt.
