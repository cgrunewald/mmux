// shot-feed cam: on every machine labelled `cam`. Every `every_s` seconds: a screenshot (a
// generated PNG where there is no screen) into a fleet blob, pinned `feed` while it is among the
// newest `keep`, announced to the Mac as `shots.new {id, node, ts}`. Serves `shots.list` (this
// machine's newest shots) so a panel that opens later can fill in.
import os from "node:os";
import { App } from "./vendor/mmux-app-sdk.mjs";
import { Feed, settings, shoot } from "./lib.mjs";

const app = new App();
await app.ready();
const { everyMs, keep } = settings(app.config);
const feed = new Feed(keep);
const dir = process.env.MMUX_APP_STATE || os.tmpdir();

await app.serve("shots.list", (m) => feed.list(Math.min(Number(m.data?.limit) || keep, keep)));
console.log(`cam on ${app.node}: a shot every ${everyMs} ms, keeping ${keep}`);

await app.loop(async () => {
  try {
    const s = await shoot(app, feed, { dir });
    console.log(`shot ${s.id} (${s.size} bytes)`);
  } catch (e) {
    await app.log("warn", `shot: ${e.message}`); // quota full, the Mac away: the next one tries again
  }
  await app.sleep(everyMs);
});
