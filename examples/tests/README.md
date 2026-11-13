# Run the example checks

From the repository root with Node 22.18+, Chrome, Rust and the [mmux build prerequisites](../../README.md#building-from-source):

```fish
cargo build -p mmux-fakefleet --example showcase
node --test examples/tests/board.test.mjs
node examples/tests/integration.mjs
npm ci --prefix examples/tests
node examples/tests/panels.mjs
```

The showcase process uses the existing fake-fleet test rig on loopback with five actual mmuxd instances, a Mac relay and a WebSocket hub. It installs all three bundles. Its test-only JSON-lines adapter on stdin issues Mac UI requests and reads blobs through the Mac daemon. No extra listening HTTP port or production API is needed. The process stops the fleet on EOF.

The UI test runs the actual panel files in isolated Chrome, forwarding requests to this rig. It uses a polling fallback for signals and the test rig's blob bytes for image URLs. It exercises the canvas, revision checks, keyboard and pointer flows, telemetry and file filters at four widths. Captures go to `target/example-shots`. The native test separately checks WebKit, real bridge delivery, and layout in the VM with captured replies.

```fish
node examples/tests/native.mjs app/build/gallery
scripts/vm-run.sh 'examples/tests/native.sh app/build/gallery'
```

For skins, use a temporary herdr home, the current CLI and the strict checker. These bundles use first-party view operations only.

```fish
set tmp (mktemp -d)
for name in atlas proof orbit
    env MMUX_CTL=$tmp/no-socket MMUX_HERDR_HOME=$tmp/home mmux herdr add ./examples/skins/$name
    env MMUX_CTL=$tmp/no-socket MMUX_HERDR_HOME=$tmp/home mmux herdr check --strict $name
end
```
