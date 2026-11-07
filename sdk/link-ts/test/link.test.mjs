// The bus side of §5.4, played from JS against test/fixtures/tcp-driver.mjs (built on dist/).
// Run: npm run build && npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as net from "node:net";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import { OPS, PROTO, ACCEPT_ID_BASE, driver } from "../dist/index.js";
import { PassThrough } from "node:stream";

const here = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE = path.join(here, "fixtures/tcp-driver.mjs");

/** The bus: spawn the driver, send ops, wait for ops. */
function bus(args = []) {
  const p = spawn(process.execPath, [FIXTURE, ...args], { stdio: ["pipe", "pipe", "pipe"] });
  const ops = [];
  let out = "";
  let err = "";
  p.stdout.setEncoding("utf8");
  p.stdout.on("data", (s) => {
    out += s;
    let nl;
    while ((nl = out.indexOf("\n")) >= 0) {
      ops.push(JSON.parse(out.slice(0, nl))); // every stdout line must be a JSON op
      out = out.slice(nl + 1);
    }
  });
  p.stderr.on("data", (s) => (err += s));
  const exited = new Promise((r) => p.on("exit", (code) => r(code)));
  return {
    p,
    ops,
    stderr: () => err,
    exited,
    send: (m) => p.stdin.write((typeof m === "string" ? m : JSON.stringify(m)) + "\n"),
    async wait(pred, what, ms = 5000) {
      const end = Date.now() + ms;
      for (;;) {
        const m = ops.find(pred);
        if (m) return m;
        if (Date.now() > end) throw new Error(`timed out waiting for ${what}; got ${JSON.stringify(ops)}`);
        await new Promise((r) => setTimeout(r, 10));
      }
    },
  };
}

/** A local echo server (echoes raw bytes, so length-prefixed frames come back as the same frames). */
async function echoServer() {
  const socks = [];
  const srv = net.createServer((s) => {
    socks.push(s);
    s.on("data", (b) => s.write(b));
    s.on("error", () => {});
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  return { url: `tcp://127.0.0.1:${srv.address().port}`, socks, close: () => (socks.forEach((s) => s.destroy()), srv.close()) };
}

const b64 = (s) => Buffer.from(s).toString("base64");
const unb64 = (s) => Buffer.from(s, "base64").toString();

test("§5.4 op names and proto", () => {
  assert.equal(PROTO, 1);
  assert.deepEqual([...OPS], ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"]);
});

test("hello/ready, dial → open, frames both ways through an echo server, close, closed, bad lines", async () => {
  const echo = await echoServer();
  const b = bus();
  try {
    b.send({ op: "hello", proto: 1 });
    const ready = await b.wait((m) => m.op === "ready", "ready");
    assert.deepEqual(ready, { op: "ready", name: "tcp-test", caps: ["dial"] });
    await b.wait((m) => m.op === "log" && m.msg === "tcp-test driver up", "log op");
    assert.match(b.stderr(), /stray console output/);

    // dial → open, frames both ways
    b.send({ op: "dial", conn: 1, url: echo.url, peer: "beads-hub" });
    await b.wait((m) => m.op === "open" && m.conn === 1, "open 1");
    b.send({ op: "frame", conn: 1, b64: b64("hello") });
    b.send({ op: "frame", conn: 1, b64: b64("world") });
    await b.wait((m) => m.op === "frame" && m.conn === 1 && unb64(m.b64) === "world", "echoed frames");
    assert.deepEqual(b.ops.filter((m) => m.op === "frame").map((m) => unb64(m.b64)), ["hello", "world"]);
    const big = Buffer.alloc(256 * 1024, 7).toString("base64");
    b.send({ op: "frame", conn: 1, b64: big });
    await b.wait((m) => m.op === "frame" && m.b64 === big, "a 256 KiB frame back");

    // bus close → the socket ends at the server; no `closed` back for a bus close
    b.send({ op: "close", conn: 1 });
    await new Promise((r) => (echo.socks[0].destroyed || echo.socks[0].readableEnded ? r() : echo.socks[0].once("end", r)));

    // the far side goes away → closed{conn, reason}
    b.send({ op: "dial", conn: 2, url: echo.url, peer: "beads-hub" });
    await b.wait((m) => m.op === "open" && m.conn === 2, "open 2");
    echo.socks[1].destroy();
    const c2 = await b.wait((m) => m.op === "closed" && m.conn === 2, "closed 2");
    assert.equal(typeof c2.reason, "string");

    // dial to nothing → closed with the error, never open
    const dead = await echoServer();
    const deadUrl = dead.url;
    dead.close();
    b.send({ op: "dial", conn: 3, url: deadUrl, peer: "x" });
    const c3 = await b.wait((m) => m.op === "closed" && m.conn === 3, "closed 3");
    assert.match(c3.reason, /ECONNREFUSED/);
    assert.ok(!b.ops.some((m) => m.op === "open" && m.conn === 3));

    // bad lines close the conn they name; others keep working
    b.send({ op: "dial", conn: 4, url: echo.url, peer: "p" });
    b.send({ op: "dial", conn: 5, url: echo.url, peer: "p" });
    b.send({ op: "dial", conn: 6, url: echo.url, peer: "p" });
    await b.wait((m) => m.op === "open" && m.conn === 6, "open 6");
    await b.wait((m) => m.op === "open" && m.conn === 5, "open 5");
    await b.wait((m) => m.op === "open" && m.conn === 4, "open 4");
    b.send({ op: "frame", conn: 4, b64: "%%% not base64" });
    b.send('{"op":"frame","conn":5,"b64":"aGk=" garbage');
    b.send("not json at all");
    const c4 = await b.wait((m) => m.op === "closed" && m.conn === 4, "closed 4 (bad b64)");
    assert.match(c4.reason, /bad b64/);
    const c5 = await b.wait((m) => m.op === "closed" && m.conn === 5, "closed 5 (bad json)");
    assert.match(c5.reason, /bad line/);
    await b.wait((m) => m.op === "log" && /bad line/.test(m.msg), "a bad line naming no conn is logged");
    b.send({ op: "frame", conn: 6, b64: b64("still here") });
    await b.wait((m) => m.op === "frame" && m.conn === 6 && unb64(m.b64) === "still here", "conn 6 unaffected");
    assert.ok(!b.ops.some((m) => m.op === "closed" && m.conn === 6));

    // stdin closes → the driver exits 0
    b.p.stdin.end();
    assert.equal(await b.exited, 0);
  } finally {
    b.p.kill();
    echo.close();
  }
});

test("listen mode: ready carries the bound URL; inbound conns get ids ≥ 2^32 and carry frames", async () => {
  const b = bus(["--listen", "tcp://127.0.0.1:0"]);
  try {
    b.send({ op: "hello", proto: 1 });
    const ready = await b.wait((m) => m.op === "ready", "ready");
    assert.deepEqual(ready.caps, ["dial", "listen"]);
    const { port } = new URL(ready.listen);
    b.send({ op: "listen", url: "tcp://127.0.0.1:0" });
    await new Promise((r) => setTimeout(r, 50));
    const s = net.connect(Number(port), "127.0.0.1");
    const acc = await b.wait((m) => m.op === "accept", "accept");
    assert.ok(acc.conn >= ACCEPT_ID_BASE, `conn ${acc.conn}`);
    assert.match(acc.remote, /^127\.0\.0\.1:\d+$/);
    const frame = Buffer.from("from-peer");
    const len = Buffer.alloc(4);
    len.writeUInt32BE(frame.length);
    s.write(Buffer.concat([len, frame]));
    await b.wait((m) => m.op === "frame" && m.conn === acc.conn && unb64(m.b64) === "from-peer", "inbound frame");
    let got = Buffer.alloc(0);
    s.on("data", (d) => (got = Buffer.concat([got, d])));
    b.send({ op: "frame", conn: acc.conn, b64: b64("to-peer") });
    const end = Date.now() + 5000;
    while (got.length < 4 + 7 && Date.now() < end) await new Promise((r) => setTimeout(r, 10));
    assert.equal(got.subarray(4).toString(), "to-peer");
    s.destroy();
    await b.wait((m) => m.op === "closed" && m.conn === acc.conn, "closed inbound");
  } finally {
    b.p.kill();
  }
});

test("in-process: a frame from the driver over MAX_FRAME closes the conn; dial throw → closed", async () => {
  const input = new PassThrough();
  const output = new PassThrough();
  const lines = [];
  output.setEncoding("utf8");
  let rest = "";
  output.on("data", (s) => {
    rest += s;
    let nl;
    while ((nl = rest.indexOf("\n")) >= 0) {
      lines.push(JSON.parse(rest.slice(0, nl)));
      rest = rest.slice(nl + 1);
    }
  });
  let closedByDriver = 0;
  const d = driver(
    {
      name: "mem",
      dial(target, conn) {
        if (target.url === "bad://") throw new Error("no route");
        conn.open();
        return {
          send: (bytes) => conn.frame(bytes.length === 1 ? new Uint8Array((1 << 20) + 1) : bytes),
          close: () => (closedByDriver += 1),
        };
      },
    },
    { input, output },
  );
  const send = (m) => input.write(JSON.stringify(m) + "\n");
  const wait = async (pred) => {
    const end = Date.now() + 3000;
    while (!lines.some(pred)) {
      if (Date.now() > end) throw new Error(JSON.stringify(lines));
      await new Promise((r) => setTimeout(r, 5));
    }
    return lines.find(pred);
  };
  send({ op: "dial", conn: 9, url: "bad://", peer: "p", token: "t" });
  assert.equal((await wait((m) => m.op === "closed" && m.conn === 9)).reason, "no route");
  send({ op: "dial", conn: 10, url: "mem://", peer: "p" });
  await wait((m) => m.op === "open" && m.conn === 10);
  send({ op: "frame", conn: 10, b64: b64("x") });
  assert.match((await wait((m) => m.op === "closed" && m.conn === 10)).reason, /too large/);
  assert.equal(closedByDriver, 1);
  assert.deepEqual(d.conns(), []);
  input.end();
  await d.done;
});
