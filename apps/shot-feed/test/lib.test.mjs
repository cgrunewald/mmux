// shot-feed: the PNG, the feed's keep/unpin rule, and one shot against the SDK's fake app socket
// (put streamed from the file, pin, unpin past keep, shots.new to the Mac). No screen, no daemon.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { inflateSync } from "node:zlib";
import { join } from "node:path";
import { after, test } from "node:test";
import { App } from "../vendor/mmux-app-sdk.mjs";
import { fakeDaemon, fakeBlobs } from "../../../sdk/app-ts/test/fake-daemon.mjs";
import { Feed, colourOf, settings, shoot, solidPng } from "../lib.mjs";

const tmp = mkdtempSync(join("/tmp", "shotfeed-"));
after(() => rmSync(tmp, { recursive: true, force: true }));

test("solidPng is a valid PNG of the colour", () => {
  const png = solidPng(3, 2, [10, 20, 30]);
  assert.deepEqual([...png.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  assert.equal(png.readUInt32BE(16), 3);
  assert.equal(png.readUInt32BE(20), 2);
  const idatLen = png.readUInt32BE(33);
  const raw = inflateSync(png.subarray(41, 41 + idatLen));
  assert.equal(raw.length, 2 * (1 + 3 * 3));
  assert.deepEqual([...raw.subarray(1, 4)], [10, 20, 30]);
  assert.notDeepEqual(colourOf(0), colourOf(60_000), "shots a minute apart differ");
});

test("feed: newest first, past keep is returned to unpin, a repeat id moves to the front", () => {
  const f = new Feed(2);
  assert.deepEqual(f.add({ id: "a", ts: 1 }), []);
  assert.deepEqual(f.add({ id: "b", ts: 2 }), []);
  assert.deepEqual(f.add({ id: "c", ts: 3 }).map((s) => s.id), ["a"]);
  assert.deepEqual(f.list().map((s) => s.id), ["c", "b"]);
  assert.deepEqual(f.add({ id: "b", ts: 4 }), []);
  assert.deepEqual(f.list().map((s) => s.id), ["b", "c"]);
  assert.deepEqual(settings({}), { everyMs: 30_000, keep: 20 });
  assert.deepEqual(settings({ every_s: 5, keep: 3 }), { everyMs: 5_000, keep: 3 });
});

test("shoot: put the PNG, pin feed, unpin past keep, signal the Mac", async () => {
  const blobs = fakeBlobs();
  const d = await fakeDaemon((m, p) => blobs.handle(m, p) ?? (m === "bus.signal" ? { id: "s", queued: false } : undefined));
  const app = new App(d.env({ MMUX_APP: "shot-feed", MMUX_ROLE: "cam", MMUX_NODE: "forge" }), { exit: () => {} });
  try {
    await app.ready();
    const feed = new Feed(2);
    const shots = [];
    for (const now of [1_000, 61_000, 121_000]) shots.push(await shoot(app, feed, { dir: tmp, now, captureOpts: { fake: true } }));
    assert.equal(blobs.store.size, 3, "three distinct PNGs stored");
    for (const s of shots) assert.match(s.id, /^sha256-[0-9a-f]{64}$/);
    const put = d.calls("blob.put")[0].params;
    assert.equal(put.type, "image/png");
    assert.equal(d.calls("blob.pin").length, 3);
    const unpins = d.calls("blob.unpin").map((c) => c.params);
    assert.deepEqual(unpins, [{ id: shots[0].id, label: "feed" }], "the oldest fell off");
    const sig = d.calls("bus.signal").map((c) => c.params);
    assert.equal(sig.length, 3);
    assert.equal(sig[2].topic, "shots.new");
    assert.equal(sig[2].to, "mac");
    assert.deepEqual(sig[2].data, { id: shots[2].id, node: app.node, ts: 121_000, size: shots[2].size });
  } finally {
    app.close();
    d.close();
    blobs.close();
  }
});
