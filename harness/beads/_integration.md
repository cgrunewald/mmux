# integration: wire everything, end-to-end demo with a negative control
Owns: `<entrypoint>/`, `<demo>/`, `scripts/`, `harness/check`
Deps: <every other bead>

Wire every package into the entrypoint. Extend the end-to-end demo to drive
each user journey through the real client and exit non-zero on failure.
Add a negative control flag that breaks the guarantee the design depends on
(for example: make the storage fake ignore conditional writes) and confirm
the demo then fails for the expected reason. Write `harness/check`: build,
lint, all tests, frontend checks, the demo.

Prove: `harness/check` passes; the demo passes normally and with the race
detector; the negative control fails for the expected reason. Report the
real output.
