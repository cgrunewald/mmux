// @mmux/link-sdk: write a custom mmux link driver in TypeScript (harness/apps/CONTRACTS.md §5.4).
// mmuxd starts the driver (sha256-pinned, with consent) and speaks newline-delimited JSON on its
// stdin/stdout; stderr goes to the daemon log. The driver only moves frames: resume, signatures,
// rules and dedupe stay in the daemon's session layer.
//
//   import { driver } from "@mmux/link-sdk";
//   driver({ name: "tcp", async dial(target, conn) { ...; conn.open(); sock.on("data", (b) => conn.frame(b)); } });
//
// f01c: the op types and the `driver()` signature; `driver()` throws `not implemented` until f32.
/** Protocol version sent in `hello`. */
export const PROTO = 1;
/** Max line (bytes) and frame limits (§5.4.1). */
export const MAX_LINE = 2 * 1024 * 1024;
export const MAX_CONNS = 64;
/** Every op name (§5.4 table order). */
export const OPS = ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"];
/** Run a driver on stdin/stdout. */
export function driver(spec, opts = {}) {
    void [spec, opts];
    throw new Error("not implemented (f32)"); // stub: f32
}
