# link-tcp: an example mmux link driver

A custom link driver (CONTRACTS §5.4) in one file, `driver.mjs`: node ≥ 22, no npm
dependencies, MIT. It carries link frames over plain TCP, each frame a 4-byte big-endian length
followed by the bytes, optionally through an HTTP CONNECT proxy. The Rust test driver
`mmux-link-pipe` (crates/mmux-link) speaks the same framing, so the two interoperate.

```text
mmuxd ⇄ newline JSON on stdin/stdout ⇄ driver.mjs ⇄ tcp [len u32 BE | bytes]… ⇄ peer driver ⇄ mmuxd
```

The driver only moves opaque frames. Sessions, resume, signatures, rules and dedupe stay in mmuxd,
so a buggy driver can drop or garble frames but cannot forge them.

## Configure

`network.toml` on the control node:

```toml
[[driver]]
name   = "link-tcp"
exec   = ["./driver.mjs"]          # exec[0] is the pinned file; it has a node shebang
sha256 = "3dd51539afea5144c53846237bb905591c3b0b97cdba0a38a63077d222d4f57d"

[[fabric]]
name     = "lab"
machines = ["box-a", "box-b"]
link     = "link-tcp"
hub      = "box-a"
```

mmuxd hashes `exec[0]` (relative paths resolve against the driver's directory, bare names on
`PATH`) before every start and refuses to run it when the hash differs (`driver_sha`). Pin the
script, not the interpreter: keep `exec[0]` = `./driver.mjs` (executable, `#!/usr/bin/env node`).

## Compute the sha256

```sh
shasum -a 256 driver.mjs        # macOS
sha256sum driver.mjs            # Linux
```

Any edit changes the hash; update `sha256` with it. `cargo test -p mmux-link --test stdio`
checks that the hash above matches the file.

## Protocol

| op | fields | from |
| --- | --- | --- |
| `hello` | `proto: 1` | mmuxd |
| `ready` | `name, caps, listen?` (the bound URL) | driver |
| `dial` | `conn, url: "tcp://host:port", peer, token?, proxy?` | mmuxd |
| `listen` | `url` | mmuxd |
| `open` / `accept` | `conn` / `conn, remote` | driver |
| `frame` | `conn, b64` | both |
| `close` / `closed` | `conn` / `conn, reason` | mmuxd / driver |
| `log` | `level, msg` | driver |

- Proxy: a dial's `proxy` (`http://host:port`, or `"env"`), else `$HTTPS_PROXY` when set and
  non-empty.
- Listen: start with `--listen tcp://127.0.0.1:0`; `ready.listen` carries the real port, and
  inbound conns are announced once mmuxd sends `listen`. Accepted conn ids start at 2³² so they
  never collide with mmuxd's dial ids.

## Try it by hand

```sh
./driver.mjs --listen tcp://127.0.0.1:0
{"op":"hello","proto":1}
{"op":"ready","name":"link-tcp","caps":["dial","listen"],"listen":"tcp://127.0.0.1:54012"}
```
