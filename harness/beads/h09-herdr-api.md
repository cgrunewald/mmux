# herdr module: live data, shared state, run/commands, exec/files, invalidation
Owns: `crates/mmux-herdr/src/api/`, `crates/mmux-herdr/tests/api.rs`
Deps: h05-runtime, h02-formats

Register the `herdr` native module per CONTRACTS "The herdr module": every P0/P1 export with herdr.d.ts shapes; P2 stubs.
Command table (`commands.rs`): herdr command name + args (INVENTORY §3b, P0 + P0-keys + P1) → mmux command string + JSON args;
each row has a test. `prompt`/`confirm` routing: commands needing a name/confirmation return a `NeedsInput` the overlay bead uses.
`theme()` = derived tokens (h03 output passed in), `layout()`, `layouts()`, `settings()`, `keys()`, `knownAgents()` from programs.json.
Coarse invalidation + coalescing. `exec`/`hc` through HerdrData. `watchFolder` (notify-free: poll mtime every 500 ms on the tick).
Prove: `cargo test -p mmux-herdr --test api`: every P0 export callable from JS returns the d.ts shape against a fake snapshot;
setShared re-renders all copies once; command table rows; exec timeout + cap; CAS write conflict. Break coalescing once.
