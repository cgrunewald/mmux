import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { openBoard, revise } from "../apps/pinboard/model.mjs";
test("simultaneous clients, mentions, stale writes and restart", async (t) => {
  const path = await mkdtemp(join(tmpdir(), "pins-"));
  t.after(() => rm(path, { recursive: true, force: true }));
  const notices = [];
  const board = await openBoard(path, (version, tags) => notices.push(tags));
  const [a, b] = await Promise.all(
    ["Ship @Dee, cc @dee", "Review @Sam"].map((text, i) => board.edit({ op: "add", text }, "node-" + i)),
  );
  assert.equal(a.version, 1);
  assert.equal(b.version, 2);
  const { id, rev } = a.card;
  const results = await Promise.allSettled(
    [true, false].map((done) => board.edit({ op: "check", id, rev, done }, "worker")),
  );
  assert.deepEqual(
    results.map((x) => x.status),
    ["fulfilled", "rejected"],
  );
  assert.deepEqual(notices, [["dee"], ["sam"], []]);
  const copy = await openBoard(path);
  assert.deepEqual(copy.list(), board.list());
  await copy.edit({ op: "delete", id, rev: 2 }, "owner");
  assert.equal(copy.list().cards.length, 1);
});
test("validation and note semantics", () => {
  const initial = { version: 0, cards: [] };
  for (const input of [
    { text: "" },
    { text: "too long".repeat(130) },
    { text: "oops", x: Infinity, y: 0 },
    { text: "oops", color: "bad" },
  ])
    assert.throws(() => revise(initial, { op: "add", ...input }, "mac"));
  const board = revise(initial, { op: "add", kind: "note", text: "@eli fix on atlas" }, "atlas");
  assert.throws(() => revise(board, { op: "check", id: board.cards[0].id, rev: 1, done: true }, "mac"));
  assert.equal(initial.cards.length, 0);
});
