# <component>: <what it does>
Owns: `<path>/`
Deps: <NN-name>, <NN-name>

<What to build, in a few bullets: the API (point at the interface file), the
behavior to port and where it lives today, the limits and error codes.>

Prove: <the exact test command>, covering <the hard cases: concurrency,
conflicts, limits, authorization, the failure path>. Break the code once and
show a test fails.
