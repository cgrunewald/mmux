# GH #9: TS SDK app.request accepts a string role
Owns: `sdk/app-ts/`, `apps/fleet-health/vendor/`, `examples/apps/sonar/vendor/`, `examples/apps/pinboard/vendor/`, `examples/apps/parcel/vendor/`
Deps:

GitHub issue #9 (`gh issue view 9 --repo cgrunewald/mmux`). `app.request("hub", topic, data)` throws
`TypeError: Cannot use 'in' operator...` (sdk/app-ts/src/index.ts ~706). Accept a string as a role name
(same as the panel bridge); `"mac"` keeps whatever meaning it has today (check the panel bridge and
the Rust SDK for the canonical target grammar and match it); anything else invalid throws `RpcError`
`invalid_params` with `target must be {role}, {node} or "mac"`. Apply to every method that takes a target.
Rebuild the SDK bundle the way the repo does (find the build script; vendored copies under apps/ and
examples/ must be regenerated from it, not hand-edited, and any sha256/integrity pins that cover them
updated — grep for them and note pins in files you don't own).

Prove: the SDK's own test command (find it in sdk/app-ts/package.json) with new tests for a string
role, `{role}`, `{node}`, `"mac"`, and invalid targets (number, null, `{}`). Break the code once and
show a test fails.
