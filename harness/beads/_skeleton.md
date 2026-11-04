# skeleton: the thinnest path through every layer
Owns: `<entrypoint>/`, `<demo or e2e test>/`
Deps: <NN-interfaces>

One request from the UI (or client) to the deepest store and back, with
every layer present even if it does one thing: <the layers>. Wire it in the
real entrypoint, not a test harness. Later beads replace each layer's stub.

Prove: an end-to-end program or test that drives the path and exits non-zero
on failure.
