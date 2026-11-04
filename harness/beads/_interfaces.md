# interfaces: compiling seams for every bead
Owns: `<path to shared interfaces and stub packages>`
Deps:

Write every cross-bead API in `CONTRACTS.md` as compiling code: types,
interfaces, constructors that return "not implemented", and the error values.
Every later bead implements one of these in its own package. Generate any
schema code. The rest of the repo must build.

Prove: the build passes; a tiny test per package constructs the stub.
