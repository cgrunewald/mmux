# integration: Pixel HQ end to end, perf, docs
Owns: `crates/mmux-herdr/tests/pixel_hq.rs`, `docs/herdr.md`, `docs/herdr.html`
Deps: h11-hc, h13-ffi, h14-swift, h15-defaults

End-to-end proof that Pixel HQ works: headless engine with px fixture + real in-process mmuxd (2 sessions, panes running a
script that emits OSC 7501 + `hc label agent.context=…`): agents appear as desks, HP bars follow labels, status changes re-render,
company-spaces lists machines via `hc machine ls --json`, overlays (agents dialog, music) open/close, no JS errors over 2,000
frames; release perf p95 < 8 ms. VM screenshots via `scripts/vm-run.sh` of Pixel HQ and herdr default layout with 2 agents.
`docs/herdr.md`: user guide (install a gallery layout, import, themes, hc, what's unsupported). Update docs/herdr.html bead board.
Prove: `cargo test -p mmux-herdr --test pixel_hq` + the release bench + the VM screenshots exist and are reviewed.
