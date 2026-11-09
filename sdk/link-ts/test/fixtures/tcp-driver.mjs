#!/usr/bin/env node
// A TCP link driver built on @mmux/link-sdk (the test's version of plugins/examples/link-tcp):
// frames travel as a 4-byte big-endian length + payload. `--listen tcp://127.0.0.1:0` adds listen
// mode; `ready.listen` reports the bound URL.
import net from "node:net";
import { driver, MAX_FRAME } from "../../dist/index.js";

const args = process.argv.slice(2);
const listenUrl = args.includes("--listen") ? args[args.indexOf("--listen") + 1] : undefined;

function hostPort(url) {
  const u = new URL(url);
  if (u.protocol !== "tcp:" || !u.port) throw new Error(`${url}: want tcp://host:port`);
  return { host: u.hostname, port: Number(u.port) };
}

/** Wire a socket to a conn: length-prefixed frames in, `conn.frame` out. */
function wire(sock, conn) {
  let buf = Buffer.alloc(0);
  let reason = "eof";
  sock.on("data", (d) => {
    buf = Buffer.concat([buf, d]);
    while (buf.length >= 4) {
      const len = buf.readUInt32BE(0);
      if (len > MAX_FRAME) {
        reason = "frame too large";
        return sock.destroy();
      }
      if (buf.length < 4 + len) return;
      conn.frame(buf.subarray(4, 4 + len));
      buf = buf.subarray(4 + len);
    }
  });
  sock.on("error", (e) => (reason = e.message));
  sock.on("close", () => conn.closed(reason));
}

function handler(sock) {
  return {
    send(bytes) {
      const len = Buffer.alloc(4);
      len.writeUInt32BE(bytes.length);
      sock.write(Buffer.concat([len, bytes]));
    },
    close() {
      sock.end();
    },
  };
}

let server = null;
const d = driver({
  name: "tcp-test",
  async start() {
    if (!listenUrl) return;
    const { host, port } = hostPort(listenUrl);
    server = net.createServer({ pauseOnConnect: true });
    await new Promise((r, j) => server.once("error", j).listen(port, host, r));
    return `tcp://127.0.0.1:${server.address().port}`;
  },
  dial(target, conn) {
    const { host, port } = hostPort(target.url);
    return new Promise((resolve, reject) => {
      const sock = net.connect(port, host);
      sock.once("error", reject);
      sock.once("connect", () => {
        sock.off("error", reject);
        conn.open();
        wire(sock, conn);
        resolve(handler(sock));
      });
    });
  },
  listen: listenUrl
    ? (_url, accept) => {
        server.on("connection", (sock) => {
          const conn = accept(`${sock.remoteAddress}:${sock.remotePort}`, handler(sock));
          wire(sock, conn);
          sock.resume();
        });
      }
    : undefined,
});
console.log("stray console output goes to stderr, not the protocol");
d.log("info", "tcp-test driver up");
