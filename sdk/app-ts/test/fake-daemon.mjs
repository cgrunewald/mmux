// A fake mmuxd app socket for the SDK tests: a unix socket speaking Content-Length JSON-RPC.
// `handle(method, params, conn)` answers each call: return a result, throw `{code, message, data}`
// for an error reply, or return NO_REPLY to leave it unanswered. Everything is recorded in `seen`.
import * as net from "node:net";
import * as fs from "node:fs";
import * as path from "node:path";
import { Decoder, encode } from "../dist/index.js";

export const NO_REPLY = Symbol("no reply");

export const HELLO = { app: "beads-fleet", role: "worker", node: "forge", version: "5f2c9a1e", config: {}, grants: [] };

/** f16's JSON-RPC error shape. */
export function rpcErr(code, kind, message, reason) {
  return { code, message, data: reason ? { code: kind, reason } : { code: kind } };
}

export async function fakeDaemon(handle = () => undefined) {
  const dir = fs.mkdtempSync(path.join("/tmp", "mmf"));
  const sock = path.join(dir, "app.sock");
  const seen = []; // {conn, method, params}
  const conns = [];
  let nextConn = 1;
  const d = {
    sock,
    seen,
    conns,
    handle,
    /** Calls of `method` so far. */
    calls: (method) => seen.filter((s) => s.method === method),
    /** Push a notification on the newest live connection (or `conn`). */
    push(method, params, conn) {
      const c = conn ?? conns.filter((x) => !x.destroyed).at(-1);
      c.write(encode({ jsonrpc: "2.0", method, params }));
    },
    /** Drop every connection (a daemon restart). */
    kick() {
      for (const c of conns) c.destroy();
    },
    live: () => conns.filter((c) => !c.destroyed).length,
    env(extra = {}) {
      return { MMUX_APP: "beads-fleet", MMUX_ROLE: "worker", MMUX_NODE: "forge", MMUX_APP_VERSION: "5f2c9a1e", MMUX_APP_SOCKET: sock, ...extra };
    },
    close() {
      d.kick();
      server.close();
      fs.rmSync(dir, { recursive: true, force: true });
    },
  };
  const server = net.createServer((c) => {
    c.connId = nextConn++;
    conns.push(c);
    const dec = new Decoder();
    c.on("error", () => {});
    c.on("data", (chunk) => {
      for (const m of dec.push(chunk)) {
        if (m.id === undefined || m.id === null) continue;
        seen.push({ conn: c.connId, method: m.method, params: m.params });
        Promise.resolve()
          .then(() => d.handle(m.method, m.params, c))
          .then((r) => (r === undefined && m.method === "app.hello" ? HELLO : r))
          .then(
            (r) => {
              if (r === NO_REPLY || c.destroyed) return;
              c.write(encode({ jsonrpc: "2.0", id: m.id, result: r === undefined ? {} : r }));
            },
            (e) => {
              if (c.destroyed) return;
              c.write(encode({ jsonrpc: "2.0", id: m.id, error: e }));
            },
          );
      }
    });
  });
  await new Promise((r) => server.listen(sock, r));
  return d;
}

/** Wait until `cond()` is truthy (≤ `ms`), polling every 10 ms. */
export async function until(cond, ms = 5000, what = "condition") {
  const end = Date.now() + ms;
  for (;;) {
    const v = await cond();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 10));
  }
}
