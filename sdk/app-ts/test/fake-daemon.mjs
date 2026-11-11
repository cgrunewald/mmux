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

/**
 * A fake daemon blob store (docs/apps.md §16) for `fakeDaemon(handle)`: answers `blob.put` / `blob.get`
 * with one-shot unix sockets the way mmuxd does (put: bytes until EOF, then one JSON line `{ok}` /
 * `{error}`; get: the bytes of the range, then EOF). `quota` bytes: a bigger put is refused.
 */
export function fakeBlobs({ quota = Infinity } = {}) {
  const store = new Map(); // id → {bytes, type, name}
  const dir = fs.mkdtempSync(path.join("/tmp", "mmb"));
  let n = 0;
  const oneShot = (onConn) => {
    const p = path.join(dir, `s${++n}.sock`);
    const srv = net.createServer({ allowHalfOpen: true }, (c) => {
      srv.close();
      fs.rmSync(p, { force: true });
      onConn(c);
    });
    return new Promise((r) => srv.listen(p, () => r(p)));
  };
  const blobs = {
    store,
    dir,
    close: () => fs.rmSync(dir, { recursive: true, force: true }),
    async handle(method, p) {
      if (method === "blob.put") {
        const path_ = await oneShot((c) => {
          const parts = [];
          let size = 0;
          let refused = false;
          c.on("data", (b) => {
            size += b.length;
            if (size > quota && !refused) {
              refused = true;
              c.end(JSON.stringify({ error: rpcErr(-32602, "invalid_params", `quota: ${size} > ${quota}`, "quota") }) + "\n");
              return;
            }
            parts.push(b);
          });
          c.on("end", async () => {
            if (refused) return;
            const bytes = Buffer.concat(parts);
            const { createHash } = await import("node:crypto");
            const id = "sha256-" + createHash("sha256").update(bytes).digest("hex");
            store.set(id, { bytes, type: p.type ?? "application/octet-stream", name: p.name ?? null });
            c.end(JSON.stringify({ ok: { id, size: bytes.length, type: p.type ?? "application/octet-stream", name: p.name ?? null, labels: [], cached: false } }) + "\n");
          });
          c.on("error", () => {});
        });
        return { upload: `up${n}`, path: path_ };
      }
      if (method === "blob.get") {
        const b = store.get(p.id);
        if (!b) throw rpcErr(-32003, "not_found", `no blob ${p.id}`);
        const off = Math.min(p.offset ?? 0, b.bytes.length);
        const len = Math.min(p.len ?? Infinity, b.bytes.length - off);
        const path_ = await oneShot((c) => c.end(b.bytes.subarray(off, off + len)));
        return { path: path_, id: p.id, size: b.bytes.length, type: b.type, name: b.name, offset: off, len };
      }
      if (method === "blob.stat") {
        const b = store.get(p.id);
        if (!b) throw rpcErr(-32003, "not_found", `no blob ${p.id}`);
        return { id: p.id, size: b.bytes.length, type: b.type, name: b.name, labels: b.labels ?? [], local: true };
      }
      if (method === "blob.pin" || method === "blob.unpin") {
        const b = store.get(p.id);
        if (!b) throw rpcErr(-32003, "not_found", `no blob ${p.id}`);
        const labels = new Set(b.labels ?? []);
        if (method === "blob.pin") labels.add(p.label);
        else if (p.label) labels.delete(p.label);
        else labels.clear();
        b.labels = [...labels].sort();
        return { id: p.id, size: b.bytes.length, type: b.type, labels: b.labels };
      }
      if (method === "blob.list") {
        const all = [...store.entries()].filter(([, b]) => !p.label || (b.labels ?? []).includes(p.label));
        return { blobs: all.map(([id, b]) => ({ id, size: b.bytes.length, type: b.type, labels: b.labels ?? [] })), used: all.reduce((a, [, b]) => a + b.bytes.length, 0), quota: 1 << 20, ttl_ms: 3_600_000, max_bytes: 1 << 30 };
      }
      if (method === "blob.where") return { id: p.id, holders: store.has(p.id) ? [{ node: "forge", size: store.get(p.id).bytes.length, type: store.get(p.id).type }] : [], unreachable: [] };
      return undefined;
    },
  };
  return blobs;
}
