import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { join } from "node:path";
import { once } from "node:events";
import { send } from "../apps/pinboard/socket.mjs";
import { setTimeout as sleep } from "node:timers/promises";
export async function until(fn, timeout = 30000) {
  const end = Date.now() + timeout;
  let error;
  do {
    try {
      const result = await fn();
      if (result) return result;
    } catch (e) {
      error = e;
    }
    await sleep(150);
  } while (Date.now() < end);
  throw error || Error("Timed out waiting for result");
}
export async function fleet() {
  const proc = spawn(join(process.env.CARGO_TARGET_DIR || "target", "debug/examples/showcase"), [], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  const finished = once(proc, "exit");
  const lines = createInterface({ input: proc.stdout })[Symbol.asyncIterator]();
  async function next() {
    for (;;) {
      const { value, done } = await lines.next();
      if (done) throw Error("Test fleet stopped");
      if (value.startsWith("{")) return JSON.parse(value);
    }
  }
  const { ready } = await next();
  let tail = Promise.resolve();
  function call(app, topic, data = {}) {
    const p = tail.then(async () => {
      proc.stdin.write(JSON.stringify({ app, topic, data }) + "\n");
      const response = await next();
      if (response.error) throw Error(response.error);
      return response.reply;
    });
    tail = p.catch(() => {});
    return p;
  }
  async function blob(id, size) {
    const chunks = [];
    for (let offset = 0; offset < size;) {
      const b = Buffer.from(await call("parcel", "blob", { id, offset }));
      if (!b.length) throw Error("Truncated blob");
      chunks.push(b);
      offset += b.length;
    }
    return Buffer.concat(chunks);
  }
  return {
    ready,
    call,
    blob,
    agent: (node, data) => send(data, ready[node].pen),
    async close() {
      proc.stdin.end();
      await finished;
    },
  };
}
