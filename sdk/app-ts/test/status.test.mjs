// GH #3: `[ui] status` replies. A plain string still works; statusReply(text, attention) builds the
// `{text, attention: true}` shape that marks the status item and the panel's sidebar rows.
// Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { statusReply } from "../dist/index.js";

test("statusReply: {text} without attention, {text, attention: true} with it", () => {
  assert.deepEqual(statusReply("3 in flight"), { text: "3 in flight" });
  assert.deepEqual(statusReply("0 need you", false), { text: "0 need you" });
  assert.deepEqual(statusReply("2 need you", true), { text: "2 need you", attention: true });
  assert.equal(JSON.stringify(statusReply("2 need you", true)), '{"text":"2 need you","attention":true}');
  assert.throws(() => statusReply(5), TypeError);
});
