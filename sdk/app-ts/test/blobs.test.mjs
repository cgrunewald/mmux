// app.blobs (docs/apps.md §16) against the fake app socket: put (bytes, string, stream, path) over the
// one-shot upload socket, get / range / getBytes, the error line mapped to code + reason, url().
// Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import { createHash } from "node:crypto";
import { Readable } from "node:stream";
import { App, RpcError, ErrorCodes } from "../dist/index.js";
import { fakeDaemon, fakeBlobs } from "./fake-daemon.mjs";

const sha = (b) => "sha256-" + createHash("sha256").update(b).digest("hex");

async function withApp(opts, fn) {
  const blobs = fakeBlobs(opts);
  const d = await fakeDaemon((m, p) => blobs.handle(m, p));
  const app = new App(d.env(), { exit: () => {} });
  try {
    await app.ready();
    await fn(app, d, blobs);
  } finally {
    app.close();
    d.close();
    blobs.close();
  }
}

test("put bytes / string / stream / path, get them back", async () => {
  await withApp({}, async (app, d) => {
    const bytes = Buffer.alloc(300 * 1024, 7);
    bytes[5] = 1;
    const a = await app.blobs.put(bytes, { type: "image/png", name: "a.png" });
    assert.equal(a.id, sha(bytes));
    assert.equal(a.size, bytes.length);
    assert.equal(a.type, "image/png");
    assert.deepEqual(d.calls("blob.put")[0].params, { type: "image/png", name: "a.png" });
    assert.ok((await app.blobs.getBytes(a.id)).equals(bytes));

    const s = await app.blobs.put("hello");
    assert.equal(s.id, sha(Buffer.from("hello")));

    const st = await app.blobs.put(Readable.from([Buffer.from("ab"), Buffer.from("cd")]), { type: "text/plain" });
    assert.equal(st.id, sha(Buffer.from("abcd")));

    const dir = fs.mkdtempSync(path.join("/tmp", "mmbf"));
    const f = path.join(dir, "shot.png");
    fs.writeFileSync(f, bytes);
    const p = await app.blobs.put({ path: f }, { type: "image/png" });
    assert.equal(p.id, a.id);
    assert.equal(d.calls("blob.put").at(-1).params.name, "shot.png", "name defaults to the file name");
    fs.rmSync(dir, { recursive: true, force: true });

    // a range, as a stream
    const r = await app.blobs.get(a.id, { offset: 4, len: 10 });
    assert.equal(r.len, 10);
    assert.equal(r.info.size, bytes.length);
    const parts = [];
    for await (const c of r.stream) parts.push(c);
    assert.ok(Buffer.concat(parts).equals(bytes.subarray(4, 14)));

    await app.blobs.pin(a.id, "feed");
    assert.deepEqual((await app.blobs.stat(a.id)).labels, ["feed"]);
    assert.equal((await app.blobs.list({ label: "feed" })).blobs.length, 1);
    await app.blobs.unpin(a.id);
    assert.deepEqual((await app.blobs.stat(a.id)).labels, []);
    assert.equal((await app.blobs.where(a.id)).holders[0].node, "forge");
  });
});

test("errors: quota line → code + reason; unknown id → not_found; url()", async () => {
  await withApp({ quota: 1000 }, async (app) => {
    await assert.rejects(app.blobs.put(Buffer.alloc(5000)), (e) => e instanceof RpcError && e.kind === "invalid_params" && e.reason === "quota");
    await assert.rejects(app.blobs.getBytes("sha256-" + "0".repeat(64)), (e) => e instanceof RpcError && e.code === ErrorCodes.NotFound);
    assert.equal(app.blobs.url("sha256-" + "a".repeat(64)), `mmux-app://beads-fleet/_blob/sha256-${"a".repeat(64)}`);
  });
});
