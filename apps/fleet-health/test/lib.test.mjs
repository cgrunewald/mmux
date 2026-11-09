// fleet-health pure functions (lib.mjs): keys, staleness, summary text, alerts, rows.
import assert from "node:assert/strict";
import { test } from "node:test";
import { alertKey, board, isStale, MINUTE_MS, ms, reportKey, staleAlerts, summary, timings, toRow, windowKey } from "../lib.mjs";

const row = (node, seen_ms) => ({ node, seen_ms });

test("summary text: up, stale, none", () => {
  const now = 1_000_000;
  const rows = [row("a", now - 1000), row("b", now - 59_000), row("c", now - 61_000)];
  assert.deepEqual(summary(rows, now, 60_000), { up: 2, stale: 1, text: "2 up · 1 stale" });
  assert.equal(summary(rows.slice(0, 2), now, 60_000).text, "2 up");
  assert.equal(summary([], now, 60_000).text, "no reports yet");
  const eight = [...Array(7)].map((_, i) => row(`n${i}`, now)).concat([row("x", now - 120_000)]);
  assert.equal(summary(eight, now, 60_000).text, "7 up · 1 stale");
});

test("staleness: strictly older than stale_after, by the board's clock", () => {
  assert.equal(isStale(row("a", 0), 60_000, 60_000), false);
  assert.equal(isStale(row("a", 0), 60_001, 60_000), true);
});

test("report key: one per (node, interval)", () => {
  const k = (t) => reportKey("devbox-7", t, 15_000);
  assert.equal(k(30_000), k(44_999), "same interval, same key");
  assert.notEqual(k(44_999), k(45_000), "next interval, new key");
  assert.notEqual(reportKey("atlas", 30_000, 15_000), k(30_000), "per node");
  assert.match(k(Date.now()), /^[A-Za-z0-9._:-]{1,64}$/);
});

test("keys stay valid for odd and long node names", () => {
  assert.match(windowKey("r", "a b/c", 0, 1000), /^[A-Za-z0-9._:-]+$/);
  const long = windowKey("r", "n".repeat(200), 0, 1000);
  assert.ok(long.length <= 64, long);
  assert.notEqual(long, windowKey("r", "m".repeat(200), 0, 1000));
});

test("alerts: one key per stale episode, re-sent for 5 min, none for fresh rows", () => {
  const staleMs = 4_000;
  const r = [row("devbox-7", 100_000), row("atlas", 200_000)];
  const at = (now) => staleAlerts(r, now, staleMs);
  assert.deepEqual(at(104_000), [], "not stale yet");
  const first = at(104_001);
  assert.equal(first.length, 1);
  assert.equal(first[0].node, "devbox-7");
  assert.equal(first[0].key, alertKey("devbox-7", 104_000));
  assert.equal(first[0].data.title, "devbox-7 stopped reporting");
  // every later check of the same episode carries the same key
  for (const now of [104_500, 130_000, 104_000 + 5 * MINUTE_MS - 1]) {
    const a = at(now).filter((x) => x.node === "devbox-7");
    assert.equal(a.length, 1);
    assert.equal(a[0].key, first[0].key, `key at ${now}`);
  }
  assert.deepEqual(at(104_000 + 5 * MINUTE_MS).filter((x) => x.node === "devbox-7"), [], "no re-send after 5 min");
  // a new episode (it reported again, then stopped) in a later minute: a new key
  const later = staleAlerts([row("devbox-7", 400_000)], 404_001, staleMs);
  assert.notEqual(later[0].key, first[0].key);
});

test("rows: the node is the bus sender, junk numbers become null", () => {
  const r = toRow({ node: "liar", t: 5, load: [1, "x", 3, 4], cpus: 8, mem_total: 16, mem_free: "lots", platform: "linux" }, "atlas", 42);
  assert.equal(r.node, "atlas");
  assert.equal(r.seen_ms, 42);
  assert.deepEqual(r.load, [1, null, 3]);
  assert.equal(r.mem_free, null);
  assert.equal(r.disk_free, null);
  assert.equal(toRow(null, "x", 1).node, "x");
});

test("health.get: rows by node with age and stale flag", () => {
  const g = board([row("omarchy", 9_000), row("atlas", 1_000)], 10_000, 5_000);
  assert.deepEqual(g.rows.map((r) => [r.node, r.age_ms, r.stale]), [["atlas", 9_000, true], ["omarchy", 1_000, false]]);
  assert.equal(g.summary, "1 up · 1 stale");
});

test("timings from [config], with defaults", () => {
  assert.deepEqual(timings({}), { reportMs: 15_000, checkMs: 10_000, staleMs: 60_000 });
  assert.deepEqual(timings({ report_every: "1s", check_every: "500ms", stale_after_s: 4 }), { reportMs: 1000, checkMs: 500, staleMs: 4000 });
  assert.equal(ms("bogus", 7), 7);
  assert.equal(ms(0, 7), 7);
});
