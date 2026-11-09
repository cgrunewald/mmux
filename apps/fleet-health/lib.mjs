// fleet-health: the pure parts (keys, staleness, summary text), shared by reporter.mjs and
// board.mjs and tested by test/lib.test.mjs. No I/O here.
import { createHash } from "node:crypto";
import { parseDuration } from "./vendor/mmux-app-sdk.mjs";

/** A minute: the alert key's window. */
export const MINUTE_MS = 60_000;
/** The board re-sends a stale node's alert on every check for this long (same key: the Mac shows one). */
export const ALERT_RESEND_MS = 5 * MINUTE_MS;
/** Bus idempotency keys: ≤ 64 bytes of [A-Za-z0-9._:-] (CONTRACTS §6.1). */
const KEY_MAX = 64;

/** `"15s"` / `"500ms"` / 1500 → ms; anything unparsable or ≤ 0 → `fallback`. */
export function ms(d, fallback) {
  const v = d === undefined || d === null || d === "" ? undefined : parseDuration(d);
  return v !== undefined && v > 0 ? v : fallback;
}

/** The service's timings from `[config]` (app.toml has the defaults). */
export function timings(config = {}) {
  const stale = Number(config.stale_after_s);
  return {
    reportMs: ms(config.report_every, 15_000),
    checkMs: ms(config.check_every, 10_000),
    staleMs: (Number.isFinite(stale) && stale > 0 ? stale : 60) * 1000,
  };
}

/**
 * One idempotency key per (`kind`, `node`, window of `windowMs` that `t` falls in): every send in
 * the same window carries the same key, so the receiving daemon keeps the first and drops the rest.
 */
export function windowKey(kind, node, t, windowMs) {
  const k = `${kind}:${String(node).replace(/[^A-Za-z0-9._-]/g, "_")}:${Math.floor(t / windowMs)}`;
  if (k.length <= KEY_MAX) return k;
  return `${kind}:${createHash("sha256").update(k).digest("hex").slice(0, KEY_MAX - kind.length - 1)}`;
}

/** The reporter's key: one per (node, report interval). */
export function reportKey(node, t, reportMs) {
  return windowKey("r", node, t, reportMs);
}

/** The board's alert key: one per (node, minute the node went stale) — constant while it stays stale. */
export function alertKey(node, staleSinceMs) {
  return windowKey("a", node, staleSinceMs, MINUTE_MS);
}

/** No report for longer than `staleMs` (by the board's clock: `seen_ms` is when the board got it). */
export function isStale(row, now, staleMs) {
  return now - row.seen_ms > staleMs;
}

/** `{up, stale, text}`; text: `"7 up · 1 stale"`, `"5 up"`, or `"no reports yet"`. */
export function summary(rows, now, staleMs) {
  let up = 0;
  let stale = 0;
  for (const r of rows) {
    if (isStale(r, now, staleMs)) stale += 1;
    else up += 1;
  }
  const text = rows.length === 0 ? "no reports yet" : stale === 0 ? `${up} up` : `${up} up · ${stale} stale`;
  return { up, stale, text };
}

/**
 * The alerts to (re-)send now: one per stale node that went stale less than `resendMs` ago. Each
 * carries the same key for the whole episode, so re-sending is safe (the Mac's daemon keeps one).
 */
export function staleAlerts(rows, now, staleMs, resendMs = ALERT_RESEND_MS) {
  const out = [];
  for (const r of rows) {
    if (!isStale(r, now, staleMs)) continue;
    const since = r.seen_ms + staleMs;
    if (now - since >= resendMs) continue;
    const age = Math.round((now - r.seen_ms) / 1000);
    out.push({
      node: r.node,
      key: alertKey(r.node, since),
      data: { node: r.node, title: `${r.node} stopped reporting`, body: `No health report for ${age} s.`, last_seen_ms: r.seen_ms, stale_since_ms: since },
    });
  }
  return out;
}

const num = (v) => (typeof v === "number" && Number.isFinite(v) ? v : null);

/**
 * The board's row for a report: the node is the bus `from` (the signed sender), never the
 * payload's claim; numbers that are not numbers become null.
 */
export function toRow(data, from, now) {
  const d = data && typeof data === "object" ? data : {};
  const load = Array.isArray(d.load) ? d.load.slice(0, 3).map(num) : [null, null, null];
  return {
    node: from,
    t: num(d.t),
    seen_ms: now,
    load,
    cpus: num(d.cpus),
    mem_total: num(d.mem_total),
    mem_free: num(d.mem_free),
    disk_total: num(d.disk_total),
    disk_free: num(d.disk_free),
    platform: typeof d.platform === "string" ? d.platform.slice(0, 32) : null,
    uptime_s: num(d.uptime_s),
  };
}

/** `health.get`'s reply: every row (by node name) with its age and stale flag, and the summary. */
export function board(rows, now, staleMs) {
  const sorted = [...rows].sort((a, b) => (a.node < b.node ? -1 : a.node > b.node ? 1 : 0));
  return {
    now,
    stale_after_ms: staleMs,
    summary: summary(sorted, now, staleMs).text,
    rows: sorted.map((r) => ({ ...r, age_ms: Math.max(0, now - r.seen_ms), stale: isStale(r, now, staleMs) })),
  };
}
