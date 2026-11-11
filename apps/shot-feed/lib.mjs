// shot-feed pure parts: a PNG without a screen, the feed (newest first, what to unpin), one shot.
import { deflateSync } from "node:zlib";
import { execFile } from "node:child_process";
import { mkdtemp, rm, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";

const CRC = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(td));
  return Buffer.concat([len, td, crc]);
}

/** A `w`×`h` PNG of one colour `[r, g, b]` (no screen needed: Linux boxes, tests). */
export function solidPng(w, h, [r, g, b]) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // truecolour
  const row = Buffer.alloc(1 + w * 3);
  for (let x = 0; x < w; x++) row.set([r, g, b], 1 + x * 3);
  const raw = Buffer.concat(Array.from({ length: h }, () => row));
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", ihdr), chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
}

/** A colour from the time (each generated shot differs, so each is its own blob). */
export function colourOf(ts) {
  const h = Math.floor(ts / 1000) % 360;
  const f = (n) => Math.round(255 * (0.5 + 0.5 * Math.cos(((h + n) * Math.PI) / 180)));
  return [f(0), f(120), f(240)];
}

/** Capture to a PNG file in `dir`: `screencapture` on macOS, else (or if it fails) a generated PNG. */
export async function capture(dir, ts, { platform = process.platform, fake = process.env.SHOT_FEED_FAKE === "1" } = {}) {
  const file = join(dir, `shot-${ts}.png`);
  if (platform === "darwin" && !fake) {
    const ok = await new Promise((resolve) => execFile("screencapture", ["-x", "-t", "png", file], { timeout: 20_000 }, (e) => resolve(!e)));
    if (ok && (await stat(file).catch(() => null))?.size > 0) return { file, generated: false };
  }
  await writeFile(file, solidPng(64, 40, colourOf(ts)));
  return { file, generated: true };
}

/** This machine's shots, newest first; `add` returns those past `keep` (to unpin). */
export class Feed {
  constructor(keep = 20) {
    this.keep = Math.max(1, keep);
    this.shots = [];
  }
  add(shot) {
    this.shots = [shot, ...this.shots.filter((s) => s.id !== shot.id)];
    const drop = this.shots.slice(this.keep);
    this.shots = this.shots.slice(0, this.keep);
    return drop;
  }
  list(limit = this.keep) {
    return this.shots.slice(0, limit);
  }
}

/** One shot: capture → put (streamed from the file) → pin `feed` → unpin what fell off → signal the Mac. */
export async function shoot(app, feed, { dir, now = Date.now(), captureOpts } = {}) {
  const tmp = await mkdtemp(join(dir, "cap-"));
  try {
    const { file } = await capture(tmp, now, captureOpts);
    const info = await app.blobs.put({ path: file }, { type: "image/png", name: `${app.node}-${now}.png` });
    await app.blobs.pin(info.id, "feed");
    const shot = { id: info.id, node: app.node, ts: now, size: info.size };
    for (const old of feed.add(shot)) {
      await app.blobs.unpin(old.id, "feed").catch(() => {}); // gone already: fine
    }
    await app.signal("mac", "shots.new", shot);
    return shot;
  } finally {
    await rm(tmp, { recursive: true, force: true });
  }
}

/** `every_s` / `keep` from `[config]`, with the manifest's defaults. */
export function settings(config = {}) {
  const n = (v, d) => (Number.isInteger(v) && v > 0 ? v : d);
  return { everyMs: n(config.every_s, 30) * 1000, keep: n(config.keep, 20) };
}
