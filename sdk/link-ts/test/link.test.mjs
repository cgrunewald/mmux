// Tests for the built SDK (dist/). Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { OPS, PROTO, driver } from "../dist/index.js";

test("§5.4 op names and proto; driver() is a stub until f32", () => {
  assert.equal(PROTO, 1);
  assert.deepEqual([...OPS], ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"]);
  assert.throws(() => driver({ name: "x", dial() {} }), /not implemented/);
});
